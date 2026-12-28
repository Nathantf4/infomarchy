//! LOCAL AI (`ollamaState()`): read-only status from `/api/ps`, `/api/tags`,
//! and `/api/version` on the configured Ollama host (`settings.ollama_host` or
//! `OLLAMA_HOST` or `http://127.0.0.1:11434`). Never pulls or auto-loads models.

use std::time::Duration;

use infomarchy_core::providers::{LoadedModel, LocalAiState, OllamaModel};
use infomarchy_core::redact::ui_string;
use infomarchy_core::settings::normalize_ollama_host;

use crate::context::CollectContext;

pub const DEFAULT_OLLAMA_HOST: &str = "http://127.0.0.1:11434";
const OLLAMA_TIMEOUT: Duration = Duration::from_millis(600);
const MAX_HTTP_BYTES: usize = 1024 * 1024;
const MAX_MODELS: usize = 128;

/// Resolve the effective Ollama base URL (never empty, no trailing slash).
pub fn resolve_ollama_host(settings_host: &str, env_host: Option<&str>) -> String {
    let raw = if !settings_host.trim().is_empty() {
        settings_host.trim()
    } else if let Some(e) = env_host.map(str::trim).filter(|s| !s.is_empty()) {
        e
    } else {
        DEFAULT_OLLAMA_HOST
    };
    let normalized = normalize_ollama_host(raw);
    if !normalized.is_empty() {
        normalized
    } else if raw.starts_with("http://") || raw.starts_with("https://") {
        raw.trim_end_matches('/').to_owned()
    } else {
        format!("http://{}", raw.trim_end_matches('/'))
    }
}

/// Query configured Ollama host for loaded models (`/api/ps`), installed models
/// (`/api/tags`), and server liveness (`/api/version`). Never pulls or loads.
pub async fn collect_ollama(ctx: &CollectContext) -> LocalAiState {
    let env_host = std::env::var("OLLAMA_HOST").ok();
    let base = resolve_ollama_host(&ctx.settings.ollama_host, env_host.as_deref());
    collect_ollama_from_base(&base).await
}

/// Query a specific Ollama base URL (testable with a local mock server).
pub async fn collect_ollama_from_base(base: &str) -> LocalAiState {
    let client = match reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(OLLAMA_TIMEOUT)
        .build()
    {
        Ok(c) => c,
        Err(_) => return LocalAiState::default(),
    };

    let ps_url = format!("{base}/api/ps");
    let tags_url = format!("{base}/api/tags");
    let version_url = format!("{base}/api/version");
    let (ps, tags, version) = tokio::join!(
        fetch_json_object(&client, &ps_url),
        fetch_json_object(&client, &tags_url),
        fetch_json_object(&client, &version_url),
    );

    parse_ollama_responses(base, ps.as_ref(), tags.as_ref(), version.as_ref())
}

/// Pure parser combining `/api/ps`, `/api/tags`, and `/api/version` JSON objects.
pub fn parse_ollama_responses(
    base: &str,
    ps: Option<&serde_json::Value>,
    tags: Option<&serde_json::Value>,
    version: Option<&serde_json::Value>,
) -> LocalAiState {
    if ps.is_none() && tags.is_none() && version.is_none() {
        return LocalAiState { present: false, up: false, ..Default::default() };
    }

    let raw_loaded = ps
        .and_then(|v| v.get("models"))
        .and_then(|v| v.as_array())
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let raw_models = tags
        .and_then(|v| v.get("models"))
        .and_then(|v| v.as_array())
        .map(Vec::as_slice)
        .unwrap_or(&[]);

    let loaded: Vec<LoadedModel> = raw_loaded
        .iter()
        .take(MAX_MODELS)
        .filter_map(|m| m.as_object())
        .filter_map(|m| {
            let name = json_ui_str(m.get("name"), 256);
            if name.is_empty() {
                return None;
            }
            let vram = finite_size(m.get("size_vram"));
            let size = m.get("size").map(|v| finite_size(Some(v)));
            let expires = json_ui_str(m.get("expires_at"), 64);
            Some(LoadedModel {
                name,
                vram,
                size,
                expires_at: (!expires.is_empty()).then_some(expires),
            })
        })
        .collect();

    let models: Vec<OllamaModel> = raw_models
        .iter()
        .take(MAX_MODELS)
        .filter_map(|m| m.as_object())
        .filter_map(|m| {
            let primary = json_ui_str(m.get("name"), 256);
            let name = if primary.is_empty() { json_ui_str(m.get("model"), 256) } else { primary };
            if name.is_empty() {
                return None;
            }
            let details = m.get("details").and_then(|d| d.as_object());
            Some(OllamaModel {
                name,
                size: finite_size(m.get("size")),
                parameter_size: details.map(|d| json_ui_str(d.get("parameter_size"), 32)).unwrap_or_default(),
                quantization: details.map(|d| json_ui_str(d.get("quantization_level"), 32)).unwrap_or_default(),
            })
        })
        .collect();

    LocalAiState {
        present: true,
        up: true,
        loaded,
        models,
        model_count: raw_models.len().min(MAX_MODELS) as u32,
        host: Some(ui_string(base, 256)),
        error: None,
    }
}

async fn fetch_json_object(client: &reqwest::Client, url: &str) -> Option<serde_json::Value> {
    let mut resp = client.get(url).send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = resp.chunk().await.ok()? {
        if bytes.len().saturating_add(chunk.len()) > MAX_HTTP_BYTES {
            return None;
        }
        bytes.extend_from_slice(&chunk);
    }
    let val: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    val.is_object().then_some(val)
}

fn json_ui_str(v: Option<&serde_json::Value>, limit: usize) -> String {
    match v {
        Some(serde_json::Value::String(s)) => ui_string(s, limit),
        Some(serde_json::Value::Number(n)) => ui_string(&n.to_string(), limit),
        Some(serde_json::Value::Bool(b)) => ui_string(&b.to_string(), limit),
        _ => String::new(),
    }
}

fn finite_size(v: Option<&serde_json::Value>) -> u64 {
    match v {
        Some(serde_json::Value::Number(n)) => {
            if let Some(u) = n.as_u64() {
                u
            } else if let Some(f) = n.as_f64() {
                if f.is_finite() && f >= 0.0 { f as u64 } else { 0 }
            } else {
                0
            }
        }
        Some(serde_json::Value::String(s)) => s
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|f| f.is_finite() && *f >= 0.0)
            .map(|f| f as u64)
            .unwrap_or(0),
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn host_resolution_precedence() {
        assert_eq!(resolve_ollama_host("", None), DEFAULT_OLLAMA_HOST);
        assert_eq!(resolve_ollama_host("", Some("10.0.0.5:11434")), "http://10.0.0.5:11434");
        assert_eq!(
            resolve_ollama_host("https://ollama.local:8443", Some("127.0.0.1:11434")),
            "https://ollama.local:8443"
        );
    }

    #[test]
    fn parses_ps_and_tags_responses() {
        let ps = serde_json::json!({
            "models": [
                { "name": "qwen3:8b", "size_vram": 6442450944u64, "size": 5200000000u64, "expires_at": "2026-12-28T23:00:00Z" },
                { "name": "", "size_vram": 100 }
            ]
        });
        let tags = serde_json::json!({
            "models": [
                {
                    "name": "qwen3:8b",
                    "size": 5200000000u64,
                    "details": { "parameter_size": "8.2B", "quantization_level": "Q4_K_M", "family": "qwen3" }
                },
                {
                    "model": "gemma3:4b",
                    "size": 3300000000u64,
                    "details": { "parameter_size": "4.3B", "quantization_level": "Q4_K_M" }
                }
            ]
        });
        let st = parse_ollama_responses(DEFAULT_OLLAMA_HOST, Some(&ps), Some(&tags), None);
        assert!(st.present && st.up);
        assert_eq!(st.loaded.len(), 1);
        assert_eq!(st.loaded[0].name, "qwen3:8b");
        assert_eq!(st.loaded[0].vram, 6_442_450_944);
        assert_eq!(st.loaded[0].size, Some(5_200_000_000));
        assert_eq!(st.loaded[0].expires_at.as_deref(), Some("2026-12-28T23:00:00Z"));
        assert_eq!(st.models.len(), 2);
        assert_eq!(st.models[0].parameter_size, "8.2B");
        assert_eq!(st.models[0].quantization, "Q4_K_M");
        assert_eq!(st.models[1].name, "gemma3:4b");
        assert_eq!(st.model_count, 2);
    }

    #[test]
    fn down_when_all_endpoints_fail() {
        let st = parse_ollama_responses(DEFAULT_OLLAMA_HOST, None, None, None);
        assert!(!st.present && !st.up);
        assert!(st.loaded.is_empty() && st.models.is_empty());
    }

    #[tokio::test]
    async fn live_mock_server_and_closed_port() {
        // Closed port -> down, never errors
        let down = collect_ollama_from_base("http://127.0.0.1:9").await;
        assert!(!down.present && !down.up);

        // Local mock server
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            for _ in 0..3 {
                let Ok((mut sock, _)) = listener.accept().await else { break };
                let mut buf = [0u8; 1024];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let body = if req.contains("GET /api/ps ") {
                    r#"{"models":[{"name":"llama3:8b","size_vram":4294967296,"size":4600000000}]}"#
                } else if req.contains("GET /api/tags ") {
                    r#"{"models":[{"name":"llama3:8b","size":4600000000,"details":{"parameter_size":"8B","quantization_level":"Q4_0"}}]}"#
                } else {
                    r#"{"version":"0.6.0"}"#
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        let state = collect_ollama_from_base(&format!("http://{addr}")).await;
        srv.await.unwrap();
        assert!(state.present && state.up);
        assert_eq!(state.loaded.len(), 1);
        assert_eq!(state.loaded[0].name, "llama3:8b");
        assert_eq!(state.models.len(), 1);
        assert_eq!(state.models[0].quantization, "Q4_0");
        assert_eq!(state.model_count, 1);
    }
}
