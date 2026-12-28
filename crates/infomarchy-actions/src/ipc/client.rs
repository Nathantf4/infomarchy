//! CLI side: connect, send one command, read one response line.

use std::path::Path;
use std::time::Duration;

use infomarchy_core::ipc::{IpcCommand, IpcResponse};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

/// Hard cap on a single IPC reply line (easily holds a full snapshot JSON).
const MAX_RESPONSE_BYTES: u64 = 16 * 1024 * 1024;

/// Send `cmd` to the daemon at `path` (5 s deadline; snapshots may be large).
pub async fn send(path: &Path, cmd: &IpcCommand) -> std::io::Result<IpcResponse> {
    let fut = async {
        let stream = tokio::net::UnixStream::connect(path).await?;
        let (read, mut write) = stream.into_split();
        let mut req = serde_json::to_string(cmd)?;
        req.push('\n');
        write.write_all(req.as_bytes()).await?;
        let mut line = String::new();
        BufReader::new(read.take(MAX_RESPONSE_BYTES)).read_line(&mut line).await?;
        Ok::<_, std::io::Error>(serde_json::from_str(line.trim())?)
    };
    tokio::time::timeout(Duration::from_secs(5), fut)
        .await
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "daemon did not answer"))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc::{serve, IpcRequest};
    use infomarchy_core::ipc::Toggle;

    #[tokio::test]
    async fn request_reply_roundtrip() {
        let d = tempfile::tempdir().unwrap();
        let sock = d.path().join("t.sock");
        let (tx, mut rx) = tokio::sync::mpsc::channel::<IpcRequest>(4);
        let p = sock.clone();
        tokio::spawn(async move { serve(&p, tx).await });
        tokio::spawn(async move {
            while let Some(r) = rx.recv().await {
                let _ = r.reply.send(IpcResponse::with_data(serde_json::to_value(&r.command).unwrap()));
            }
        });
        for _ in 0..50 {
            if sock.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let resp = send(&sock, &IpcCommand::Overlay { op: Toggle::Toggle }).await.unwrap();
        assert!(resp.ok);
        assert_eq!(resp.data.unwrap()["cmd"], "overlay");
    }
}
