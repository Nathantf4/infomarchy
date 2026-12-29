//! Daemon wiring: a tokio runtime on a background thread runs the collector
//! loop, the IPC server and the theme watcher; the iced_layershell UI owns
//! the main thread (Wayland requirement).

use std::sync::Arc;

use infomarchy_collect::data::scheduler::{tick_interval, Visibility};
use infomarchy_core::{paths, Snapshot};
use infomarchy_ui::shell::{CollectorControl, DeskLayer};
use infomarchy_ui::{DaemonHandles, UiOptions};
use tokio::sync::{mpsc, watch};

use crate::cli::{DaemonArgs, LayerArg};

pub fn run(args: DaemonArgs) -> anyhow::Result<()> {
    let (snap_tx, snap_rx) = watch::channel(Arc::new(Snapshot::default()));
    let (ipc_tx, ipc_rx) = mpsc::channel(32);
    let (ctl_tx, ctl_rx) = mpsc::channel(32);
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<std::io::Result<mpsc::Receiver<infomarchy_actions::theme_watch::ThemeEvent>>>();

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("infomarchy-rt")
        .build()?;
    let sock = paths::socket_path();
    let demo = args.demo;

    let runtime_thread = std::thread::Builder::new()
        .name("infomarchy-daemon".into())
        .spawn(move || {
            rt.block_on(async move {
                let listener = match infomarchy_actions::ipc::bind(&sock).await {
                    Ok(l) => l,
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                        return;
                    }
                };
                set_demo_marker(demo);
                let theme_rx = infomarchy_actions::theme_watch::spawn();
                let _ = ready_tx.send(Ok(theme_rx));

                let server = tokio::spawn(async move {
                    if let Err(e) = infomarchy_actions::ipc::serve_bound(listener, ipc_tx).await {
                        tracing::error!("IPC server: {e}");
                    }
                });
                collector_loop(snap_tx, ctl_rx, demo).await;
                server.abort();
                cleanup_runtime(&sock);
            });
        })?;

    let theme = match ready_rx.recv()? {
        Ok(rx) => rx,
        Err(e) => {
            let _ = runtime_thread.join();
            return Err(anyhow::anyhow!("failed to start infomarchy daemon: {e}"));
        }
    };

    let handles = DaemonHandles {
        snapshot: snap_rx,
        ipc: ipc_rx,
        theme,
        control: ctl_tx.clone(),
    };

    if args.headless {
        run_headless(handles, ctl_tx, args.demo)?;
    } else {
        let opts = UiOptions {
            layer: match args.layer {
                LayerArg::Background => DeskLayer::Background,
                LayerArg::Bottom => DeskLayer::Bottom,
            },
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

fn run_headless(
    handles: DaemonHandles,
    ctl_tx: mpsc::Sender<CollectorControl>,
    initial_demo: bool,
) -> anyhow::Result<()> {
    let mut ipc = handles.ipc;
    let snap = handles.snapshot;
    let store = infomarchy_actions::settings_store::SettingsStore::default();
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    rt.block_on(async move {
        let mut demo = initial_demo;
        let mut sigterm = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
        loop {
            let term = async {
                match sigterm.as_mut() {
                    Some(s) => {
                        let _ = s.recv().await;
                    }
                    None => std::future::pending::<()>().await,
                }
            };
            tokio::select! {
                _ = tokio::signal::ctrl_c() => break,
                _ = term => break,
                req = ipc.recv() => {
                    let Some(req) = req else { break };
                    use infomarchy_core::ipc::{IpcCommand, IpcResponse, Toggle};
                    let resp = match req.command {
                        IpcCommand::Ping => IpcResponse::ok(),
                        IpcCommand::Snapshot => {
                            IpcResponse::with_data(serde_json::to_value(&**snap.borrow()).unwrap_or_default())
                        }
                        IpcCommand::SessionsSnapshot => {
                            let settings = store.load();
                            let payload = infomarchy_collect::engine::sessions_snapshot(&snap.borrow(), &settings);
                            IpcResponse::with_data(payload)
                        }
                        IpcCommand::Refresh => {
                            let _ = ctl_tx.send(CollectorControl::Refresh).await;
                            IpcResponse::ok()
                        }
                        IpcCommand::Demo { op } => {
                            let next = op.apply(demo);
                            if op != Toggle::Get {
                                demo = next;
                                set_demo_marker(demo);
                                let _ = ctl_tx.send(CollectorControl::Demo(demo)).await;
                            }
                            IpcResponse::with_data(demo.into())
                        }
                        IpcCommand::Quit => {
                            let _ = req.reply.send(IpcResponse::ok());
                            break;
                        }
                        _ => IpcResponse::err("headless daemon: UI verbs unavailable"),
                    };
                    let _ = req.reply.send(resp);
                }
            }
        }
        let _ = ctl_tx.send(CollectorControl::Shutdown).await;
    });
    Ok(())
}

fn set_demo_marker(enabled: bool) {
    let marker = paths::demo_marker();
    if !enabled {
        let _ = std::fs::remove_file(&marker);
        return;
    }
    use std::os::unix::fs::OpenOptionsExt;
    let _ = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&marker);
}

fn cleanup_runtime(sock: &std::path::Path) {
    let _ = std::fs::remove_file(sock);
    let _ = std::fs::remove_file(paths::demo_marker());
    let _ = infomarchy_actions::preview::reap_preview_directories(
        &paths::runtime_dir(),
        0,
        u64::MAX,
        infomarchy_actions::preview::MAX_SWEEP_REMOVALS,
    );
}

/// Run one collector tick inside an isolated task so a panic in any collector
/// logs an error and resets `Engine` instead of killing the daemon.
async fn run_isolated_tick<F, Fut>(
    engine: Option<infomarchy_collect::Engine>,
    tick: F,
) -> (infomarchy_collect::Engine, Option<Snapshot>)
where
    F: FnOnce(infomarchy_collect::Engine) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = (infomarchy_collect::Engine, Snapshot)> + Send + 'static,
{
    let eng = engine.unwrap_or_default();
    match tokio::spawn(async move { tick(eng).await }).await {
        Ok((eng, snap)) => (eng, Some(snap)),
        Err(e) => {
            tracing::error!("collector tick failed (isolated, continuing): {e}");
            (infomarchy_collect::Engine::new(), None)
        }
    }
}

/// Tick on the scheduler cadence; `Refresh` collects immediately.
async fn collector_loop(
    tx: watch::Sender<Arc<Snapshot>>,
    mut ctl: mpsc::Receiver<CollectorControl>,
    mut demo: bool,
) {
    let store = infomarchy_actions::settings_store::SettingsStore::default();
    let mut engine = Some(infomarchy_collect::Engine::new());
    let initial = store.load();
    let mut vis = Visibility {
        dashboard_visible: initial.dashboard_visible,
        overlay_open: false,
        alerts_enabled: initial.notifications_enabled,
    };
    loop {
        let settings = Arc::new(store.load());
        let is_demo = demo;
        let (next_engine, maybe_snap) = run_isolated_tick(engine.take(), move |mut eng| async move {
            let snap = if is_demo {
                infomarchy_collect::data::demo::demo_snapshot(infomarchy_core::now_ms())
            } else {
                eng.tick_user(settings).await
            };
            (eng, snap)
        })
        .await;
        engine = Some(next_engine);
        if let Some(snap) = maybe_snap {
            let _ = tx.send(Arc::new(snap));
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn isolated_tick_survives_panic_and_continues() {
        let (eng, first) = run_isolated_tick(None, |_eng| async move {
            panic!("simulated bad collector input");
        })
        .await;
        assert!(first.is_none(), "panicking tick must be caught");

        let (_eng, second) = run_isolated_tick(Some(eng), |eng| async move {
            (eng, Snapshot { ts: 1234, ..Default::default() })
        })
        .await;
        assert_eq!(second.expect("subsequent tick succeeds").ts, 1234);
    }
}
