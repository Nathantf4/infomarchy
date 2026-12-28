//! Daemon ⇄ UI channels. `iced::Subscription::run` takes plain `fn` pointers,
//! so the channel ends are parked in a process-global installed once by
//! [`super::run`]. Owned by **ui-shell**.

use std::sync::{Arc, Mutex, OnceLock};

use futures::stream::{self, BoxStream, StreamExt};
use infomarchy_actions::ipc::IpcRequest;
use infomarchy_actions::theme_watch::ThemeEvent;
use infomarchy_core::Snapshot;
use tokio::sync::{mpsc, oneshot, watch};

use super::Message;

/// Commands from the UI to the collector loop (owned by the binary).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CollectorControl {
    /// Collect now.
    Refresh,
    /// Demo data on/off (runtime only).
    Demo(bool),
    /// Cadence inputs (3 s visible / 16 s hidden+alerts / paused).
    Visibility { dashboard_visible: bool, overlay_open: bool, alerts_enabled: bool },
    /// Stop the loop (daemon exit).
    Shutdown,
}

/// Channel ends handed to [`super::run`] by the daemon.
#[derive(Debug)]
pub struct DaemonHandles {
    pub snapshot: watch::Receiver<Arc<Snapshot>>,
    pub ipc: mpsc::Receiver<IpcRequest>,
    pub theme: mpsc::Receiver<ThemeEvent>,
    pub control: mpsc::Sender<CollectorControl>,
}

struct Bridge {
    snapshot: watch::Receiver<Arc<Snapshot>>,
    ipc: Mutex<Option<mpsc::Receiver<IpcRequest>>>,
    theme: Mutex<Option<mpsc::Receiver<ThemeEvent>>>,
    control: mpsc::Sender<CollectorControl>,
}

static BRIDGE: OnceLock<Bridge> = OnceLock::new();

pub(crate) fn install(h: DaemonHandles) {
    let _ = BRIDGE.set(Bridge {
        snapshot: h.snapshot,
        ipc: Mutex::new(Some(h.ipc)),
        theme: Mutex::new(Some(h.theme)),
        control: h.control,
    });
}

/// Latest snapshot at boot.
pub(crate) fn current_snapshot() -> Arc<Snapshot> {
    BRIDGE.get().map(|b| b.snapshot.borrow().clone()).unwrap_or_default()
}

/// Fire-and-forget control message.
pub(crate) fn control(c: CollectorControl) {
    if let Some(b) = BRIDGE.get() {
        let _ = b.control.try_send(c);
    }
}

/// A one-shot IPC reply handle that fits in a `Clone` message.
#[derive(Debug, Clone)]
pub struct IpcTicket {
    pub command: infomarchy_core::IpcCommand,
    reply: Arc<Mutex<Option<oneshot::Sender<infomarchy_core::IpcResponse>>>>,
}

impl IpcTicket {
    pub fn reply(&self, resp: infomarchy_core::IpcResponse) {
        if let Some(tx) = self.reply.lock().ok().and_then(|mut g| g.take()) {
            let _ = tx.send(resp);
        }
    }
}

pub(crate) fn snapshot_stream() -> BoxStream<'static, Message> {
    let Some(b) = BRIDGE.get() else { return stream::empty().boxed() };
    stream::unfold(b.snapshot.clone(), |mut rx| async move {
        rx.changed().await.ok()?;
        let s = rx.borrow_and_update().clone();
        Some((Message::Snapshot(s), rx))
    })
    .boxed()
}

pub(crate) fn ipc_stream() -> BoxStream<'static, Message> {
    let Some(rx) = BRIDGE.get().and_then(|b| b.ipc.lock().ok()?.take()) else { return stream::empty().boxed() };
    stream::unfold(rx, |mut rx| async move {
        let req = rx.recv().await?;
        let t = IpcTicket { command: req.command, reply: Arc::new(Mutex::new(Some(req.reply))) };
        Some((Message::Ipc(t), rx))
    })
    .boxed()
}

pub(crate) fn theme_stream() -> BoxStream<'static, Message> {
    let Some(rx) = BRIDGE.get().and_then(|b| b.theme.lock().ok()?.take()) else { return stream::empty().boxed() };
    stream::unfold(rx, |mut rx| async move { Some((Message::ThemeChanged(rx.recv().await?), rx)) }).boxed()
}
