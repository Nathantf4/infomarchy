//! Daemon wiring: a tokio runtime on a background thread runs the collector
//! loop, the IPC server and the theme watcher; the iced_layershell UI owns
//! the main thread (Wayland requirement).

use std::sync::Arc;

use infomarchy_collect::data::scheduler::{tick_interval, Visibility};
use infomarchy_core::Snapshot;
use infomarchy_ui::shell::{CollectorControl, DeskLayer};
use infomarchy_ui::{DaemonHandles, UiOptions};
use tokio::sync::{mpsc, watch};

use crate::cli::{DaemonArgs, LayerArg};

pub fn run(args: DaemonArgs) -> anyhow::Result<()> {
    let _ = std::fs::remove_file(infomarchy_core::paths::demo_marker());
    let (snap_tx, snap_rx) = watch::channel(Arc::new(Snapshot::default()));
    let (ipc_tx, ipc_rx) = mpsc::channel(32);
    let (ctl_tx, ctl_rx) = mpsc::channel(32);
    let (theme_rx_tx, theme_rx_rx) = std::sync::mpsc::channel();

    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().thread_name("infomarchy-rt").build()?;
    let demo = args.demo;
    let runtime_thread = std::thread::Builder::new().name("infomarchy-daemon".into()).spawn(move || {
        rt.block_on(async move {
            let _ = theme_rx_tx.send(infomarchy_actions::theme_watch::spawn());
            let sock = infomarchy_core::paths::socket_path();
            let server = tokio::spawn(async move {
                if let Err(e) = infomarchy_actions::ipc::serve(&sock, ipc_tx).await {
                    tracing::error!("IPC server: {e}");
                }
            });
            collector_loop(snap_tx, ctl_rx, demo).await;
            server.abort();
            let _ = std::fs::remove_file(infomarchy_core::paths::socket_path());
        });
    })?;

    let theme = theme_rx_rx.recv()?;
    let handles = DaemonHandles { snapshot: snap_rx, ipc: ipc_rx, theme, control: ctl_tx.clone() };
    if args.headless {
        // No UI: answer IPC minimally so CLI verbs work for testing.
        let mut ipc = handles.ipc;
        let snap = handles.snapshot;
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
        rt.block_on(async move {
            while let Some(req) = ipc.recv().await {
                use infomarchy_core::ipc::{IpcCommand, IpcResponse};
                let resp = match req.command {
                    IpcCommand::Snapshot => IpcResponse::with_data(serde_json::to_value(&**snap.borrow()).unwrap_or_default()),
                    IpcCommand::Refresh => { let _ = ctl_tx.send(CollectorControl::Refresh).await; IpcResponse::ok() }
                    IpcCommand::Quit => { let _ = req.reply.send(IpcResponse::ok()); break; }
                    IpcCommand::Ping => IpcResponse::ok(),
                    _ => IpcResponse::err("headless daemon: UI verbs unavailable"),
                };
                let _ = req.reply.send(resp);
            }
            let _ = ctl_tx.send(CollectorControl::Shutdown).await;
        });
    } else {
        let opts = UiOptions {
            layer: match args.layer { LayerArg::Background => DeskLayer::Background, LayerArg::Bottom => DeskLayer::Bottom },
            namespace: args.namespace.unwrap_or_else(|| match args.layer {
                LayerArg::Background => "omarchy-background".into(),
                LayerArg::Bottom => "infomarchy-desk".into(),
            }),
            ..Default::default()
        };
        let res = infomarchy_ui::run(opts, handles);
        let _ = ctl_tx.blocking_send(CollectorControl::Shutdown);
        res.map_err(|e| anyhow::anyhow!("UI: {e}"))?;
    }
    let _ = runtime_thread.join();
    Ok(())
}

/// Tick on the scheduler cadence; `Refresh` collects immediately.
async fn collector_loop(tx: watch::Sender<Arc<Snapshot>>, mut ctl: mpsc::Receiver<CollectorControl>, mut demo: bool) {
    let store = infomarchy_actions::settings_store::SettingsStore::default();
    let mut engine = infomarchy_collect::Engine::new();
    let mut vis = Visibility { dashboard_visible: true, overlay_open: false, alerts_enabled: true };
    loop {
        let snap = if demo {
            infomarchy_collect::data::demo::demo_snapshot(infomarchy_core::now_ms())
        } else {
            engine.tick_user(Arc::new(store.load())).await
        };
        let _ = tx.send(Arc::new(snap));
        let deadline = tick_interval(vis).map(|d| tokio::time::Instant::now() + d);
        loop {
            let sleep = async {
                match deadline {
                    Some(d) => tokio::time::sleep_until(d).await,
                    None => std::future::pending::<()>().await,
                }
            };
            tokio::select! {
                _ = sleep => break,
                msg = ctl.recv() => match msg {
                    None | Some(CollectorControl::Shutdown) => return,
                    Some(CollectorControl::Refresh) => break,
                    Some(CollectorControl::Demo(d)) => { demo = d; break; }
                    Some(CollectorControl::Visibility { dashboard_visible, overlay_open, alerts_enabled }) => {
                        let was_paused = deadline.is_none();
                        vis = Visibility { dashboard_visible, overlay_open, alerts_enabled };
                        if was_paused && tick_interval(vis).is_some() { break; }
                    }
                },
            }
        }
    }
}
