//! Ollama load/unload (`ollama-control.ts`): model name validated
//! `^[A-Za-z0-9][A-Za-z0-9._:/-]{0,255}$`, host normalized via
//! `infomarchy_core::settings::normalize_ollama_host`, verified against live
//! `/api/tags` (load) or `/api/ps` (unload), bounded 1 MiB bodies, 8 GiB /
//! available-memory confirmation gate. Never pulls or deletes models.

use std::collections::HashSet;
use std::time::Duration;

use infomarchy_core::ActionResult;
use tokio::io::{AsyncRead, AsyncReadExt};

pub const DEFAULT_OLLAMA_HOST: &str = "http://127.0.0.1:11434";
pub const MAX_INPUT_BYTES: usize = 4096;
pub const MAX_RESPONSE_BYTES: usize = 1024 * 1024;
pub const INVENTORY_TIMEOUT: Duration = Duration::from_secs(3);
pub const GENERATE_TIMEOUT: Duration = Duration::from_secs(120);
pub const CONFIRM_SIZE_BYTES: u64 = 8 * 1024 * 1024 * 1024;
const MAX_INVENTORY_MODELS: usize = 256;

/// The only two Ollama operations Infomarchy ever performs (never pull/delete).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OllamaAction {
    Load,
    Unload,
}

impl OllamaAction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Load => "load",
            Self::Unload => "unload",
        }
    }
}

/// Validated Ollama control frame (`ollama-control.ts`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OllamaControlRequest {
    pub action: OllamaAction,
    pub model: String,
}

/// Validate Ollama model name against `^[A-Za-z0-9][A-Za-z0-9._:/-]{0,255}$`.
pub fn valid_model_name(model: &str) -> bool {
    let bytes = model.as_bytes();
    if bytes.is_empty() || bytes.len() > 256 {
        return false;
    }
    bytes[0].is_ascii_alphanumeric()
        && bytes[1..]
            .iter()
            .all(|&b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'/' | b'-'))
}

/// Parse and validate a JSON control request object (rejects non-objects,
/// unsupported actions such as `delete`/`pull`, and malformed model names).
pub fn parse_control_request(value: &serde_json::Value) -> Option<OllamaControlRequest> {
    let obj = value.as_object()?;
    let action = match obj.get("action").and_then(|v| v.as_str())? {
        "load" => OllamaAction::Load,
        "unload" => OllamaAction::Unload,
        _ => return None,
    };
    let model = obj.get("model").and_then(|v| v.as_str())?;
    if !valid_model_name(model) {
        return None;
    }
    Some(OllamaControlRequest { action, model: model.to_owned() })
}

/// Normalize `OLLAMA_HOST` (`None`/empty → `http://127.0.0.1:11434`).
/// Rejects non-http(s) schemes, credentials, query/fragment, or non-root paths.
pub fn normalize_ollama_host(raw: Option<&str>) -> Option<String> {
    let trimmed = raw.unwrap_or("").trim();
    if trimmed.is_empty() {
        return Some(DEFAULT_OLLAMA_HOST.to_owned());
    }
    let normalized = infomarchy_core::settings::normalize_ollama_host(trimmed);
    (!normalized.is_empty()).then_some(normalized)
}

/// Large-model confirmation gate (`InfoView.qml` `needsConfirmation`, test #84):
/// - `size == 0` → `false`
/// - `size >= 8 GiB` → `true`
/// - GPU present (`gpu_mem_total > 0`) → `size > gpu_free`
/// - No GPU → `ram_free > 0 && size > 0.65 * ram_free`
pub fn needs_confirmation(
    model_size_bytes: u64,
    gpu_mem_total: Option<u64>,
    gpu_mem_used: Option<u64>,
    ram_free_bytes: u64,
) -> bool {
    if model_size_bytes == 0 {
        return false;
    }
    if model_size_bytes >= CONFIRM_SIZE_BYTES {
        return true;
    }
    if let Some(total) = gpu_mem_total.filter(|&t| t > 0) {
        let gpu_free = total.saturating_sub(gpu_mem_used.unwrap_or(0));
        return model_size_bytes > gpu_free;
    }
    ram_free_bytes > 0 && (model_size_bytes as f64) > (ram_free_bytes as f64) * 0.65
}

/// Read one newline-terminated control frame without waiting for EOF and without
/// pulling any further chunks after `\n` (`ollama-control.ts` `readBoundedInput`).
pub async fn read_bounded_input<R: AsyncRead + Unpin>(
    mut reader: R,
    limit: usize,
) -> Option<String> {
    let mut out = Vec::new();
    let mut buf = [0u8; 1024];
    loop {
        let n = reader.read(&mut buf).await.ok()?;
        if n == 0 {
            break;
        }
        let slice = &buf[..n];
        if let Some(nl) = slice.iter().position(|&b| b == b'\n') {
            if out.len() + nl > limit {
                return None;
            }
            out.extend_from_slice(&slice[..nl]);
            break;
        }
        if out.len() + n > limit {
            return None;
        }
        out.extend_from_slice(slice);
    }
    Some(String::from_utf8_lossy(&out).into_owned())
}

async fn read_bounded_json_object(mut resp: reqwest::Response) -> Option<serde_json::Value> {
    let mut bytes = Vec::new();
    while let Some(chunk) = resp.chunk().await.ok()? {
        if bytes.len() + chunk.len() > MAX_RESPONSE_BYTES {
            return None;
        }
        bytes.extend_from_slice(&chunk);
    }
    let val: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    val.is_object().then_some(val)
}

fn names_from_inventory(payload: &serde_json::Value) -> HashSet<String> {
    let mut out = HashSet::new();
    let Some(models) = payload.get("models").and_then(|v| v.as_array()) else {
        return out;
    };
    for item in models.iter().take(MAX_INVENTORY_MODELS) {
        let name = item
            .get("name")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .or_else(|| item.get("model").and_then(|v| v.as_str()))
            .unwrap_or("");
        if valid_model_name(name) {
            out.insert(name.to_owned());
        }
    }
    out
}

fn resolve_host(host: Option<&str>) -> Option<String> {
    match host.map(str::trim).filter(|s| !s.is_empty()) {
        Some(h) => normalize_ollama_host(Some(h)),
        None => {
            let env_host = std::env::var("OLLAMA_HOST").ok();
            normalize_ollama_host(env_host.as_deref())
        }
    }
}

/// Core Ollama load/unload flow matching `ollama-control.ts` `controlOllama`.
pub async fn control(action: OllamaAction, model: &str, host: Option<&str>) -> ActionResult {
    if !valid_model_name(model) {
        return ActionResult::err("Invalid Ollama control request");
    }
    let Some(base_url) = resolve_host(host) else {
        return ActionResult::err("Invalid OLLAMA_HOST");
    };

    let client = match reqwest::Client::builder().no_proxy().build() {
        Ok(c) => c,
        Err(_) => return ActionResult::err("Ollama request timed out or failed"),
    };

    let inventory_path = match action {
        OllamaAction::Load => "/api/tags",
        OllamaAction::Unload => "/api/ps",
    };

    let inv_resp = match client
        .get(format!("{base_url}{inventory_path}"))
        .timeout(INVENTORY_TIMEOUT)
        .send()
        .await
    {
        Ok(r) => r,
        Err(_) => return ActionResult::err("Ollama request timed out or failed"),
    };

    let inventory = if inv_resp.status().is_success() {
        read_bounded_json_object(inv_resp).await
    } else {
        None
    };
    let Some(inventory) = inventory else {
        return ActionResult::err("Ollama inventory is unavailable");
    };

    let names = names_from_inventory(&inventory);
    if !names.contains(model) {
        let msg = match action {
            OllamaAction::Load => "Model is not installed",
            OllamaAction::Unload => "Model is not loaded",
        };
        return ActionResult::err(msg);
    }

    let keep_alive = match action {
        OllamaAction::Load => -1,
        OllamaAction::Unload => 0,
    };
    let body = serde_json::json!({
        "model": model,
        "prompt": "",
        "stream": false,
        "keep_alive": keep_alive,
    });

    let gen_resp = match client
        .post(format!("{base_url}/api/generate"))
        .timeout(GENERATE_TIMEOUT)
        .json(&body)
        .send()
        .await
    {
        Ok(r) => r,
        Err(_) => return ActionResult::err("Ollama request timed out or failed"),
    };

    let status = gen_resp.status();
    let payload = if status.is_success() {
        read_bounded_json_object(gen_resp).await
    } else {
        None
    };
    if !status.is_success() || payload.is_none() {
        return ActionResult::err(format!(
            "Ollama {} failed (HTTP {})",
            action.as_str(),
            status.as_u16()
        ));
    }

    let msg = match action {
        OllamaAction::Load => "Model loaded and pinned",
        OllamaAction::Unload => "Model unloaded",
    };
    ActionResult {
        ok: true,
        message: msg.into(),
        navigated: false,
        data: Some(serde_json::json!({ "action": action.as_str(), "model": model })),
    }
}

/// Load and pin `model` (`keep_alive: -1`) after checking `/api/tags`.
pub async fn load(model: &str, host: Option<&str>) -> ActionResult {
    control(OllamaAction::Load, model, host).await
}

/// Load `model` only when [`needs_confirmation`] is false or `confirmed` is true.
pub async fn load_checked(
    model: &str,
    host: Option<&str>,
    confirmed: bool,
    model_size_bytes: u64,
    gpu_mem_total: Option<u64>,
    gpu_mem_used: Option<u64>,
    ram_free_bytes: u64,
) -> ActionResult {
    if !confirmed && needs_confirmation(model_size_bytes, gpu_mem_total, gpu_mem_used, ram_free_bytes)
    {
        return ActionResult::err("large model · press confirm to pin in memory");
    }
    load(model, host).await
}

/// Unload `model` (`keep_alive: 0`) after checking `/api/ps`.
pub async fn unload(model: &str, host: Option<&str>) -> ActionResult {
    control(OllamaAction::Unload, model, host).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::pin::Pin;
    use std::sync::{Arc, Mutex};
    use std::task::{Context, Poll};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, ReadBuf};
    use tokio::net::TcpListener;

    #[test]
    fn request_and_host_validation() {
        // Test invariants #29-#34
        let ok = parse_control_request(&serde_json::json!({
            "action": "load",
            "model": "library/qwen3:8b-q4_K_M"
        }))
        .unwrap();
        assert_eq!(ok.action, OllamaAction::Load);
        assert_eq!(ok.model, "library/qwen3:8b-q4_K_M");

        assert_eq!(
            parse_control_request(&serde_json::json!({"action": "delete", "model": "qwen3:8b"})),
            None
        );
        assert_eq!(
            parse_control_request(&serde_json::json!({"action": "pull", "model": "qwen3:8b"})),
            None
        );
        assert_eq!(
            parse_control_request(&serde_json::json!({"action": "load", "model": "../../bad model"})),
            None
        );
        assert_eq!(
            normalize_ollama_host(Some("127.0.0.1:11434")).as_deref(),
            Some("http://127.0.0.1:11434")
        );
        assert_eq!(normalize_ollama_host(None).as_deref(), Some("http://127.0.0.1:11434"));
        assert_eq!(normalize_ollama_host(Some("file:///tmp/socket")), None);
        assert_eq!(normalize_ollama_host(Some("http://user:secret@host:11434")), None);
    }

    #[test]
    fn large_model_confirmation_gate() {
        // Test invariant #84
        const GIB: u64 = 1024 * 1024 * 1024;
        assert!(!needs_confirmation(0, None, None, 0));
        // >= 8 GiB always confirms even with abundant VRAM/RAM
        assert!(needs_confirmation(8 * GIB, Some(24 * GIB), Some(0), 64 * GIB));
        assert!(needs_confirmation(9 * GIB, Some(24 * GIB), Some(0), 64 * GIB));
        // GPU present: confirms iff size > gpuFree
        assert!(!needs_confirmation(4 * GIB, Some(12 * GIB), Some(6 * GIB), GIB));
        assert!(needs_confirmation(7 * GIB, Some(12 * GIB), Some(6 * GIB), 64 * GIB));
        // No GPU: confirms iff ramFree > 0 && size > 0.65 * ramFree
        assert!(!needs_confirmation(6 * GIB, None, None, 10 * GIB));
        assert!(needs_confirmation(7 * GIB, None, None, 10 * GIB));
        assert!(!needs_confirmation(4 * GIB, None, None, 0));
    }

    async fn spawn_fake_ollama(
        inventory_models: Vec<String>,
        posts: Arc<Mutex<Vec<serde_json::Value>>>,
    ) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let models = inventory_models.clone();
                let posts = Arc::clone(&posts);
                tokio::spawn(async move {
                    let (read_half, mut write_half) = stream.into_split();
                    let mut reader = BufReader::new(read_half);
                    let mut req_line = String::new();
                    if reader.read_line(&mut req_line).await.unwrap_or(0) == 0 {
                        return;
                    }
                    let mut content_len = 0usize;
                    loop {
                        let mut hdr = String::new();
                        if reader.read_line(&mut hdr).await.unwrap_or(0) == 0 {
                            break;
                        }
                        if hdr == "\r\n" || hdr == "\n" {
                            break;
                        }
                        if let Some((k, v)) = hdr.split_once(':')
                            && k.eq_ignore_ascii_case("content-length")
                        {
                            content_len = v.trim().parse().unwrap_or(0);
                        }
                    }
                    let mut body = vec![0u8; content_len];
                    if content_len > 0 {
                        let _ = reader.read_exact(&mut body).await;
                    }
                    let path = req_line.split_whitespace().nth(1).unwrap_or("/");
                    let resp_body = if path == "/api/tags" || path == "/api/ps" {
                        let items: Vec<_> =
                            models.iter().map(|m| serde_json::json!({ "name": m })).collect();
                        serde_json::json!({ "models": items }).to_string()
                    } else if path == "/api/generate" {
                        if let Ok(val) = serde_json::from_slice::<serde_json::Value>(&body) {
                            posts.lock().unwrap().push(val);
                        }
                        serde_json::json!({ "done": true }).to_string()
                    } else {
                        "{}".to_owned()
                    };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        resp_body.len(),
                        resp_body
                    );
                    let _ = write_half.write_all(resp.as_bytes()).await;
                    let _ = write_half.shutdown().await;
                });
            }
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn refuses_model_outside_live_inventory_without_posting() {
        // Test invariant #35
        let posts = Arc::new(Mutex::new(Vec::new()));
        let host = spawn_fake_ollama(vec!["gemma3:4b".into()], Arc::clone(&posts)).await;
        let res = load("qwen3:8b", Some(&host)).await;
        assert!(!res.ok);
        assert_eq!(res.message, "Model is not installed");
        let res_u = unload("qwen3:8b", Some(&host)).await;
        assert!(!res_u.ok);
        assert_eq!(res_u.message, "Model is not loaded");
        assert!(posts.lock().unwrap().is_empty(), "must not POST when model not in inventory");
    }

    #[tokio::test]
    async fn loads_and_unloads_with_exact_keep_alive_bodies() {
        // Test invariant #36
        let posts = Arc::new(Mutex::new(Vec::new()));
        let host = spawn_fake_ollama(vec!["qwen3:8b".into()], Arc::clone(&posts)).await;

        let r_load = load("qwen3:8b", Some(&host)).await;
        assert!(r_load.ok, "load failed: {}", r_load.message);
        assert_eq!(r_load.message, "Model loaded and pinned");

        let r_unload = unload("qwen3:8b", Some(&host)).await;
        assert!(r_unload.ok, "unload failed: {}", r_unload.message);
        assert_eq!(r_unload.message, "Model unloaded");

        let recorded = posts.lock().unwrap().clone();
        assert_eq!(
            recorded,
            vec![
                serde_json::json!({"model": "qwen3:8b", "prompt": "", "stream": false, "keep_alive": -1}),
                serde_json::json!({"model": "qwen3:8b", "prompt": "", "stream": false, "keep_alive": 0}),
            ]
        );
    }

    #[tokio::test]
    async fn unreachable_host_fails_promptly() {
        // Test invariant #39 (port 9 / discard or refused local port returns promptly)
        let started = std::time::Instant::now();
        let res = unload("x:y", Some("http://127.0.0.1:9")).await;
        assert!(!res.ok);
        assert!(started.elapsed() < Duration::from_millis(3500));
    }

    struct EndlessChunks {
        idx: usize,
        extra_pulls: Arc<Mutex<usize>>,
    }

    impl AsyncRead for EndlessChunks {
        fn poll_read(
            mut self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            buf: &mut ReadBuf<'_>,
        ) -> Poll<std::io::Result<()>> {
            let chunk: &[u8] = match self.idx {
                0 => b"{\"action\":\"unload\",",
                1 => b"\"model\":\"x:y\"}\ntrailing garbage that must never be read",
                _ => {
                    *self.extra_pulls.lock().unwrap() += 1;
                    b"x"
                }
            };
            self.idx += 1;
            buf.put_slice(chunk);
            Poll::Ready(Ok(()))
        }
    }

    #[tokio::test]
    async fn read_bounded_input_bounds_and_stops_at_newline() {
        // Test invariants #37 & #38
        let over = b"12345";
        assert_eq!(read_bounded_input(&over[..], 4).await, None);

        let extra_pulls = Arc::new(Mutex::new(0usize));
        let stream = EndlessChunks { idx: 0, extra_pulls: Arc::clone(&extra_pulls) };
        let got = read_bounded_input(stream, MAX_INPUT_BYTES).await;
        assert_eq!(got.as_deref(), Some(r#"{"action":"unload","model":"x:y"}"#));
        assert_eq!(*extra_pulls.lock().unwrap(), 0, "must not pull after newline");
    }

    #[tokio::test]
    async fn load_checked_blocks_large_model_until_confirmed() {
        const GIB: u64 = 1024 * 1024 * 1024;
        let res = load_checked("qwen3:8b", Some("http://127.0.0.1:9"), false, 8 * GIB, None, None, 64 * GIB).await;
        assert!(!res.ok);
        assert!(res.message.contains("confirm"));
    }
}
