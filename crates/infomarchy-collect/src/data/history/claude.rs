//! `claude` history reader (`claudeHistory()` in `collector.ts`).
//! Reads `$CLAUDE_CONFIG_DIR/history.jsonl` (default `~/.claude/history.jsonl`)
//! via bounded tail read.

use std::path::{Path, PathBuf};

use infomarchy_core::providers::ProviderHistory;
use infomarchy_core::redact::safe_prompt;
use infomarchy_core::RecentTask;

use crate::context::CollectContext;
use crate::data::heatmap;

use super::{
    bump_and_count, json_f64, parse_json_bounded_depth, read_history_tail, use_process_env,
    HistoryOutput, HistoryState, MAX_FILE_BYTES,
};

pub fn claude_base_dir(ctx: &CollectContext) -> PathBuf {
    if use_process_env(ctx)
        && let Ok(dir) = std::env::var("CLAUDE_CONFIG_DIR")
        && !dir.is_empty()
    {
        return PathBuf::from(dir);
    }
    ctx.home.join(".claude")
}

/// Read Claude Code `history.jsonl` from `base` and fold into `out`.
pub fn read_from(base: &Path, ctx: &CollectContext, out: &mut HistoryOutput) {
    let path = base.join("history.jsonl");
    let Some(txt) = read_history_tail(&path, MAX_FILE_BYTES) else {
        out.providers.claude = ProviderHistory { present: false, ..Default::default() };
        return;
    };

    let mut line_count = 0_u64;
    for line in txt.split('\n').filter(|l| !l.is_empty()) {
        line_count += 1;
        let Some(e) = parse_json_bounded_depth(line, 2048, 12) else {
            continue;
        };
        let Some(ts_f) = json_f64(e.get("timestamp")) else {
            continue;
        };
        let ts = ts_f as i64;
        if ts <= 0 {
            continue;
        }
        bump_and_count(out, ctx.now, "claude", ts);
        if heatmap::plausible_timestamp(ts, ctx.now) {
            let project_raw = e.get("project").and_then(|v| v.as_str()).unwrap_or("");
            let display = e.get("display").and_then(|v| v.as_str()).unwrap_or("");
            let session = e.get("sessionId").and_then(|v| v.as_str()).unwrap_or("");
            out.recent.push(RecentTask {
                provider: "claude".into(),
                ts,
                project: ctx.tilde(project_raw),
                text: safe_prompt(display),
                session: session.to_owned(),
                activity_cell: -1,
                live: false,
                window: None,
                pid: None,
            });
        }
    }

    out.providers.claude = ProviderHistory {
        present: true,
        prompts: Some(line_count),
        ..Default::default()
    };
}

/// Read new history for this tick and fold it into `out`.
pub fn read(ctx: &CollectContext, _state: &mut HistoryState, out: &mut HistoryOutput) {
    read_from(&claude_base_dir(ctx), ctx, out);
}

#[cfg(test)]
mod tests {
    use super::*;

    // D8 & 0.5
    #[test]
    fn reads_claude_history_redacts_and_counts() {
        let dir = tempfile::tempdir().unwrap();
        let now = 1_788_500_000_000_i64;
        let ctx = CollectContext::for_home(dir.path().to_path_buf(), now);
        let claude_dir = dir.path().join(".claude");
        std::fs::create_dir_all(&claude_dir).unwrap();
        let proj = dir.path().join("Work/app");
        let lines = [
            serde_json::json!({
                "timestamp": now - 60_000,
                "display": "check sk-ant-abcdefghijklmnop12345",
                "project": proj.to_string_lossy(),
                "sessionId": "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"
            })
            .to_string(),
            serde_json::json!({
                "timestamp": 4_093_200_000_000_i64, // implausible 2099
                "display": "future prompt",
                "project": "/tmp",
                "sessionId": "bbbbbbbb-bbbb-cccc-dddd-eeeeeeeeeeee"
            })
            .to_string(),
        ];
        std::fs::write(claude_dir.join("history.jsonl"), lines.join("\n") + "\n").unwrap();

        let mut state = HistoryState::default();
        let out = super::super::collect_history(&ctx, &mut state);
        assert!(out.providers.claude.present);
        assert_eq!(out.providers.claude.prompts, Some(2));
        assert_eq!(out.counts["claude"].today, 1);
        assert_eq!(out.recent.len(), 1);
        assert_eq!(out.recent[0].project, "~/Work/app");
        assert!(out.recent[0].text.contains("sk-ant-[redacted]"));
        assert!(out.recent[0].activity_cell >= 0);
    }
}
