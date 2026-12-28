//! Daemon side. Each connection: read one JSON line (≤64 KiB), forward to
//! the daemon via an mpsc channel with a oneshot reply, write one JSON line.

use std::path::Path;

use infomarchy_core::ipc::{IpcCommand, IpcResponse, MAX_REQUEST_BYTES};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;
use tokio::sync::{mpsc, oneshot};

/// A command plus the channel to answer it on.
#[derive(Debug)]
pub struct IpcRequest {
    pub command: IpcCommand,
    pub reply: oneshot::Sender<IpcResponse>,
}

/// Bind `path` (replacing a stale socket, refusing a live one) and chmod 0600.
/// Call this before launching the UI so duplicate daemons fail fast.
pub async fn bind(path: &Path) -> std::io::Result<UnixListener> {
    if std::fs::symlink_metadata(path).is_ok() {
        if tokio::net::UnixStream::connect(path).await.is_ok() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AddrInUse,
                "infomarchy daemon already running",
            ));
        }
        std::fs::remove_file(path)?;
    }
    let listener = UnixListener::bind(path)?;
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(listener)
}

/// Serve requests on an already-bound listener until `tx` is closed.
pub async fn serve_bound(listener: UnixListener, tx: mpsc::Sender<IpcRequest>) -> std::io::Result<()> {
    loop {
        let (stream, _) = listener.accept().await?;
        if tx.is_closed() {
            return Ok(());
        }
        let tx = tx.clone();
        tokio::spawn(async move {
            let (read, mut write) = stream.into_split();
            let mut line = String::new();
            let mut reader = BufReader::new(read.take(MAX_REQUEST_BYTES as u64));
            let resp = match reader.read_line(&mut line).await {
                Ok(_) => match serde_json::from_str::<IpcCommand>(line.trim()) {
                    Ok(command) => {
                        let (reply, rx) = oneshot::channel();
                        if tx.send(IpcRequest { command, reply }).await.is_err() {
                            IpcResponse::err("daemon shutting down")
                        } else {
                            rx.await.unwrap_or_else(|_| IpcResponse::err("no reply"))
                        }
                    }
                    Err(e) => IpcResponse::err(format!("bad request: {e}")),
                },
                Err(e) => IpcResponse::err(format!("read: {e}")),
            };
            let mut out = serde_json::to_string(&resp).unwrap_or_else(|_| "{\"ok\":false}".into());
            out.push('\n');
            let _ = write.write_all(out.as_bytes()).await;
            let _ = write.shutdown().await;
        });
    }
}

/// Bind `path` (replacing a stale socket, refusing a live one), chmod 0600,
/// and serve until the receiver side of `tx` is dropped.
pub async fn serve(path: &Path, tx: mpsc::Sender<IpcRequest>) -> std::io::Result<()> {
    let listener = bind(path).await?;
    serve_bound(listener, tx).await
}
