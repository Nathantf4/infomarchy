//! `opencode` history & usage row reader (`opencodeHistory()` + `opencodeUsage()`
//! SQLite queries in `collector.ts`).
//! Reads `$XDG_DATA_HOME/opencode/opencode.db` (default `~/.local/share/...`)
//! read-only via `rusqlite`, refusing symlinks/FIFOs.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use infomarchy_core::providers::ProviderHistory;
use infomarchy_core::redact::safe_prompt;
use infomarchy_core::RecentTask;
use rusqlite::{Connection, OpenFlags};

use crate::context::CollectContext;
use crate::data::heatmap;

use super::{
    bump_and_count, clean_session_id, is_real_file, sqlite_sig, use_process_env, CachedPrompt,
    CachedSqliteHistory, HistoryOutput, HistoryState,
};

/// One assistant message token row from `opencode.db`, feeding `usage.rs`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct OpencodeUsageRow {
    pub provider: String,
    pub model: String,
    pub ts: i64,
    pub session: String,
    pub input: u64,
    pub output: u64,
    pub reasoning: u64,
    pub cache_read: u64,
    pub cache_write: u64,
}

pub fn opencode_db_path(ctx: &CollectContext) -> PathBuf {
    let data_root = if use_process_env(ctx)
        && let Ok(dir) = std::env::var("XDG_DATA_HOME")
        && !dir.is_empty()
    {
        PathBuf::from(dir)
    } else {
        ctx.home.join(".local/share")
    };
    data_root.join("opencode/opencode.db")
}

fn replay_opencode(cached: &CachedSqliteHistory, ctx: &CollectContext, out: &mut HistoryOutput) {
    for &ts in &cached.count_timestamps {
        bump_and_count(out, ctx.now, "opencode", ts);
    }
    for row in &cached.recent {
        if heatmap::plausible_timestamp(row.ts, ctx.now) {
            out.recent.push(RecentTask {
                provider: "opencode".into(),
                ts: row.ts,
                project: row.project.clone(),
                text: row.text.clone(),
                session: row.session.clone(),
                activity_cell: -1,
                live: false,
                window: None,
                pid: None,
            });
        }
    }
    out.providers.opencode = ProviderHistory {
        present: true,
        prompts: Some(cached.prompts),
        sessions: Some(cached.sessions),
        ..Default::default()
    };
}

/// Read OpenCode prompt history from `db_path` (cached by DB + WAL `(mtime, len, ino)` + `start7`).
pub fn read_from(
    db_path: &Path,
    ctx: &CollectContext,
    state: &mut HistoryState,
    out: &mut HistoryOutput,
) {
    let Some(sig) = sqlite_sig(db_path) else {
        state.opencode = None;
        out.providers.opencode = ProviderHistory { present: false, ..Default::default() };
        return;
    };
    let start7 = out.heatmap.start;
    if let Some(ref cached) = state.opencode
        && cached.path == db_path
        && cached.sig == sig
        && cached.start7 == start7
    {
        replay_opencode(cached, ctx, out);
        return;
    }

    let Ok(meta) = std::fs::symlink_metadata(db_path) else {
        out.providers.opencode = ProviderHistory { present: false, ..Default::default() };
        return;
    };
    let mtime_ms = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    let identity = format!("{}:{mtime_ms}", meta.len());

    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let Ok(db) = Connection::open_with_flags(db_path, flags) else {
        out.providers.opencode = ProviderHistory {
            present: true,
            prompts: Some(0),
            sessions: Some(0),
            ..Default::default()
        };
        return;
    };
    let _ = db.busy_timeout(Duration::from_millis(250));

    // 1. Heatmap + counts over last 7 days
    let mut count_timestamps = Vec::new();
    if let Ok(mut stmt) = db.prepare(
        "SELECT time_created AS ts FROM message
          WHERE time_created >= ?1 AND json_valid(data)
            AND json_extract(data, '$.role') = 'user'",
    ) && let Ok(mut rows) = stmt.query([start7])
    {
        while let Ok(Some(row)) = rows.next() {
            let Ok(ts) = row.get::<_, i64>(0) else {
                continue;
            };
            if ts > 0 {
                count_timestamps.push(ts);
            }
        }
    }

    // 2. Recent prompt rows (up to 2000). P1-6: skip individual undecodable rows.
    let mut prompts = 0_u64;
    let mut sessions = HashSet::new();
    let mut recent = Vec::new();
    if let Ok(mut stmt) = db.prepare(
        "SELECT m.session_id AS session, m.time_created AS ts, s.directory AS project,
           (SELECT json_extract(p.data, '$.text')
              FROM part p
             WHERE p.message_id = m.id AND json_valid(p.data)
               AND json_extract(p.data, '$.type') = 'text'
             ORDER BY p.time_created, p.id LIMIT 1) AS text
           FROM message m
           JOIN session s ON s.id = m.session_id
          WHERE m.time_created >= ?1 AND json_valid(m.data)
            AND json_extract(m.data, '$.role') = 'user'
          ORDER BY m.time_created DESC, m.id DESC
          LIMIT 2000",
    ) && let Ok(mut rows) = stmt.query([start7])
    {
        while let Ok(Some(row)) = rows.next() {
            let Ok(raw_session_opt) = row.get::<_, Option<String>>(0) else {
                continue;
            };
            let Ok(ts) = row.get::<_, i64>(1) else {
                continue;
            };
            let Ok(raw_project_opt) = row.get::<_, Option<String>>(2) else {
                continue;
            };
            let Ok(raw_text) = row.get::<_, Option<String>>(3) else {
                continue;
            };
            let Some(text_s) = raw_text.filter(|t| !t.is_empty()) else {
                continue;
            };
            if ts <= 0 {
                continue;
            }
            prompts += 1;
            let session = clean_session_id(raw_session_opt.as_deref().unwrap_or(""));
            if !session.is_empty() {
                sessions.insert(session.clone());
            }
            recent.push(CachedPrompt {
                ts,
                project: ctx.tilde(raw_project_opt.as_deref().unwrap_or("")),
                text: safe_prompt(&text_s),
                session,
            });
        }
    }

    // 3. Lifetime totals cached by file size:mtime
    let (total_prompts, total_sessions) = match &state.opencode_totals {
        Some((cached_id, p, s)) if cached_id == &identity => (*p, *s),
        _ => {
            let (p, s) = db
                .query_row(
                    "SELECT COUNT(*) AS prompts, COUNT(DISTINCT session_id) AS sessions
                       FROM message WHERE json_valid(data) AND json_extract(data, '$.role') = 'user'",
                    [],
                    |r| Ok((r.get::<_, i64>(0).unwrap_or(0), r.get::<_, i64>(1).unwrap_or(0))),
                )
                .unwrap_or((0, 0));
            let p = p.max(0) as u64;
            let s = s.max(0) as u64;
            state.opencode_totals = Some((identity, p, s));
            (p, s)
        }
    };

    let entry = CachedSqliteHistory {
        path: db_path.to_path_buf(),
        sig,
        start7,
        count_timestamps,
        recent,
        prompts: prompts.max(total_prompts),
        sessions: (sessions.len() as u64).max(total_sessions),
    };
    replay_opencode(&entry, ctx, out);
    state.opencode = Some(entry);
}

/// Read up to 20,000 assistant token rows from `opencode.db` for `usage.rs`.
pub fn read_usage_rows(db_path: &Path) -> Option<Vec<OpencodeUsageRow>> {
    if !is_real_file(db_path) {
        return None;
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let db = Connection::open_with_flags(db_path, flags).ok()?;
    let _ = db.busy_timeout(Duration::from_millis(250));

    let mut stmt = db
        .prepare(
            "SELECT json_extract(data, '$.providerID') AS provider,
                    json_extract(data, '$.modelID')    AS model,
                    time_created                       AS ts,
                    session_id                         AS session,
                    json_extract(data, '$.tokens.input')       AS input,
                    json_extract(data, '$.tokens.output')      AS output,
                    json_extract(data, '$.tokens.reasoning')   AS reasoning,
                    json_extract(data, '$.tokens.cache.read')  AS cacheRead,
                    json_extract(data, '$.tokens.cache.write') AS cacheWrite
               FROM message
              WHERE json_valid(data) AND json_extract(data, '$.role') = 'assistant'
              ORDER BY time_created DESC
              LIMIT 20000",
        )
        .ok()?;
    let rows_iter = stmt
        .query_map([], |row| {
            let non_neg = |idx: usize| -> u64 {
                row.get::<_, Option<f64>>(idx)
                    .ok()
                    .flatten()
                    .filter(|n| n.is_finite() && *n >= 0.0)
                    .map(|n| n as u64)
                    .unwrap_or(0)
            };
            Ok(OpencodeUsageRow {
                provider: row.get::<_, Option<String>>(0)?.unwrap_or_default(),
                model: row.get::<_, Option<String>>(1)?.unwrap_or_default(),
                ts: row.get::<_, Option<i64>>(2)?.unwrap_or(0),
                session: row.get::<_, Option<String>>(3)?.unwrap_or_default(),
                input: non_neg(4),
                output: non_neg(5),
                reasoning: non_neg(6),
                cache_read: non_neg(7),
                cache_write: non_neg(8),
            })
        })
        .ok()?;

    let mut out = Vec::new();
    for r in rows_iter.flatten() {
        out.push(r);
    }
    Some(out)
}

/// Read OpenCode history for this tick.
pub fn read(ctx: &CollectContext, state: &mut HistoryState, out: &mut HistoryOutput) {
    read_from(&opencode_db_path(ctx), ctx, state, out);
}

#[cfg(test)]
mod tests {
    use super::*;

    // D5
    #[test]
    fn opencode_sqlite_reads_user_prompts_and_redacts() {
        let dir = tempfile::tempdir().unwrap();
        let now = 1_788_500_000_000_i64;
        let ctx = CollectContext::for_home(dir.path().to_path_buf(), now);
        let oc_dir = dir.path().join(".local/share/opencode");
        std::fs::create_dir_all(&oc_dir).unwrap();
        let db = Connection::open(oc_dir.join("opencode.db")).unwrap();
        db.execute_batch(
            "CREATE TABLE session (id TEXT PRIMARY KEY, directory TEXT);
             CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER, data TEXT);
             CREATE TABLE part (id TEXT PRIMARY KEY, message_id TEXT, session_id TEXT, time_created INTEGER, data TEXT);",
        )
        .unwrap();
        let proj = dir.path().join("project");
        db.execute(
            "INSERT INTO session VALUES ('ses_test12345', ?1)",
            [proj.to_string_lossy().as_ref()],
        )
        .unwrap();
        db.execute(
            "INSERT INTO message VALUES ('m1', 'ses_test12345', ?1, '{\"role\":\"user\"}')",
            [now - 30_000],
        )
        .unwrap();
        db.execute(
            "INSERT INTO part VALUES ('p1', 'm1', 'ses_test12345', ?1, '{\"type\":\"text\",\"text\":\"use ghp_ABCDEFGHIJKLMNOP12345\"}')",
            [now - 30_000],
        )
        .unwrap();
        // Corrupt row should not break anything
        db.execute(
            "INSERT INTO message VALUES ('m_bad', 'ses_test12345', ?1, '{not-json')",
            [now - 20_000],
        )
        .unwrap();
        drop(db);

        let mut state = HistoryState::default();
        let out = super::super::collect_history(&ctx, &mut state);
        assert_eq!(
            out.providers.opencode,
            ProviderHistory { present: true, prompts: Some(1), sessions: Some(1), ..Default::default() }
        );
        assert_eq!(out.recent.len(), 1);
        assert_eq!(out.recent[0].session, "ses_test12345");
        assert_eq!(out.recent[0].project, "~/project");
        assert_eq!(out.recent[0].text, "use ghp_[redacted]");
    }

    // P1-6 & P1-4: undecodable row (non-text JSON text field / blob directory) skipped without losing good rows
    #[test]
    fn opencode_skips_undecodable_row_and_caches_unchanged_db() {
        let dir = tempfile::tempdir().unwrap();
        let now = 1_788_500_000_000_i64;
        let ctx = CollectContext::for_home(dir.path().to_path_buf(), now);
        let oc_dir = dir.path().join(".local/share/opencode");
        std::fs::create_dir_all(&oc_dir).unwrap();
        let db = Connection::open(oc_dir.join("opencode.db")).unwrap();
        db.execute_batch(
            "CREATE TABLE session (id TEXT PRIMARY KEY, directory BLOB);
             CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER, data TEXT);
             CREATE TABLE part (id TEXT PRIMARY KEY, message_id TEXT, session_id TEXT, time_created INTEGER, data TEXT);",
        )
        .unwrap();
        db.execute("INSERT INTO session VALUES ('ses_bad_1234', X'deadbeef')", []).unwrap();
        db.execute("INSERT INTO session VALUES ('ses_ok_12345', '/tmp/ok')", []).unwrap();
        // Newer row has BLOB directory -> row.get::<_, Option<String>>(2) fails; must skip, not abort!
        db.execute(
            "INSERT INTO message VALUES ('m_bad', 'ses_bad_1234', ?1, '{\"role\":\"user\"}')",
            [now - 10_000],
        )
        .unwrap();
        db.execute(
            "INSERT INTO part VALUES ('p_bad', 'm_bad', 'ses_bad_1234', ?1, '{\"type\":\"text\",\"text\":\"bad\"}')",
            [now - 10_000],
        )
        .unwrap();
        db.execute(
            "INSERT INTO message VALUES ('m_ok', 'ses_ok_12345', ?1, '{\"role\":\"user\"}')",
            [now - 30_000],
        )
        .unwrap();
        db.execute(
            "INSERT INTO part VALUES ('p_ok', 'm_ok', 'ses_ok_12345', ?1, '{\"type\":\"text\",\"text\":\"valid prompt\"}')",
            [now - 30_000],
        )
        .unwrap();
        drop(db);

        let mut state = HistoryState::default();
        let out = super::super::collect_history(&ctx, &mut state);
        assert_eq!(out.recent.len(), 1);
        assert_eq!(out.recent[0].text, "valid prompt");
        assert!(state.opencode.is_some());

        // Second tick hits cache cleanly
        let out2 = super::super::collect_history(&ctx, &mut state);
        assert_eq!(out2.recent.len(), 1);
        assert_eq!(out2.recent[0].text, "valid prompt");
    }
}
