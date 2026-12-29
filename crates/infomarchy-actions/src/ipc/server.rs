//! Daemon side. Each connection: read one JSON line (≤64 KiB, bounded timeout),
//! forward to the daemon via an mpsc channel with a oneshot reply, write one
//! JSON line. Transient `accept()` errors (such as `EMFILE`) are logged and
//! backed off rather than terminating the server.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use infomarchy_core::ipc::{IpcCommand, IpcResponse, MAX_REQUEST_BYTES};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;
use tokio::sync::{mpsc, oneshot, Semaphore};

/// Maximum simultaneous in-flight IPC client handlers.
pub const MAX_CONCURRENT_CONNS: usize = 32;
/// Deadline for a connected client to finish sending its newline-terminated command.
pub const CLIENT_READ_TIMEOUT: Duration = Duration::from_secs(2);
/// Deadline for writing the response line back to a client.
pub const CLIENT_WRITE_TIMEOUT: Duration = Duration::from_secs(5);
/// Backoff after a transient `accept()` error (e.g. `EMFILE` / `ENFILE`).
const ACCEPT_ERROR_BACKOFF: Duration = Duration::from_millis(50);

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
/// Never terminates on transient `accept()` errors; enforces bounded concurrency
/// and per-client read/write timeouts.
pub async fn serve_bound(listener: UnixListener, tx: mpsc::Sender<IpcRequest>) -> std::io::Result<()> {
    let sem = Arc::new(Semaphore::new(MAX_CONCURRENT_CONNS));
    loop {
        let permit = tokio::select! {
            _ = tx.closed() => return Ok(()),
            res = Arc::clone(&sem).acquire_owned() => match res {
                Ok(p) => p,
                Err(_) => return Ok(()),
            },
        };
        let stream = tokio::select! {
            _ = tx.closed() => return Ok(()),
            res = listener.accept() => match res {
                Ok((stream, _)) => stream,
                Err(e) => {
                    drop(permit);
                    tracing::warn!("IPC accept error (backing off): {e}");
                    tokio::time::sleep(ACCEPT_ERROR_BACKOFF).await;
                    continue;
                }
            },
        };
        if tx.is_closed() {
            return Ok(());
        }
        let tx = tx.clone();
        tokio::spawn(async move {
            let _permit = permit;
            let (read, mut write) = stream.into_split();
            let mut line = String::new();
            let mut reader = BufReader::new(read.take(MAX_REQUEST_BYTES as u64));
            let resp = match tokio::time::timeout(CLIENT_READ_TIMEOUT, reader.read_line(&mut line)).await {
                Ok(Ok(_)) => match serde_json::from_str::<IpcCommand>(line.trim()) {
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
                Ok(Err(e)) => IpcResponse::err(format!("read: {e}")),
                Err(_) => IpcResponse::err("read timed out"),
            };
            let mut out = serde_json::to_string(&resp).unwrap_or_else(|_| "{\"ok\":false}".into());
            out.push('\n');
            let _ = tokio::time::timeout(CLIENT_WRITE_TIMEOUT, async {
                let _ = write.write_all(out.as_bytes()).await;
                let _ = write.shutdown().await;
            })
            .await;
        });
    }
}

/// Bind `path` (replacing a stale socket, refusing a live one), chmod 0600,
/// and serve until the receiver side of `tx` is dropped.
pub async fn serve(path: &Path, tx: mpsc::Sender<IpcRequest>) -> std::io::Result<()> {
    let listener = bind(path).await?;
    serve_bound(listener, tx).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncBufReadExt;

    #[tokio::test]
    async fn slow_client_times_out_without_blocking_others() {
        let d = tempfile::tempdir().unwrap();
        let sock = d.path().join("slow.sock");
        let listener = bind(&sock).await.unwrap();
        let (tx, mut rx) = mpsc::channel::<IpcRequest>(8);
        let srv = tokio::spawn(serve_bound(listener, tx));
        let responder = tokio::spawn(async move {
            while let Some(req) = rx.recv().await {
                let _ = req.reply.send(IpcResponse::ok());
            }
        });

        // Connect a stalled client that never sends a newline.
        let stalled = tokio::net::UnixStream::connect(&sock).await.unwrap();
        // A healthy client still gets answered immediately.
        let resp = crate::ipc::send(&sock, &IpcCommand::Ping).await.unwrap();
        assert!(resp.ok);

        // Wait for the stalled client to receive its timeout reply and close.
        let mut line = String::new();
        let n = tokio::time::timeout(
            CLIENT_READ_TIMEOUT + Duration::from_secs(2),
            BufReader::new(stalled).read_line(&mut line),
        )
        .await
        .expect("stalled client should time out")
        .unwrap();
        assert!(n > 0 && line.contains("timed out"), "unexpected line: {line}");

        responder.abort();
        let _ = responder.await;
        // Dropping rx terminates serve_bound cleanly.
        tokio::time::timeout(Duration::from_secs(2), srv)
            .await
            .expect("server exits when rx dropped")
            .unwrap()
            .unwrap();
    }
}
