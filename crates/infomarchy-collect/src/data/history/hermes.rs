//! `hermes` history reader (`hermesHistory()` in `collector.ts`).
//! Reads `$HERMES_HOME/state.db` (default `~/.hermes/state.db`) read-only via
//! `rusqlite`, rejecting symlinks/FIFOs.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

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

pub fn hermes_base_dir(ctx: &CollectContext) -> PathBuf {
    if use_process_env(ctx)
        && let Ok(dir) = std::env::var("HERMES_HOME")
        && !dir.is_empty()
    {
        return PathBuf::from(dir);
    }
    ctx.home.join(".hermes")
}

/// Normalize Hermes timestamps: `< 1e12` are Unix seconds, otherwise epoch ms.
pub fn hermes_timestamp_ms(n: f64) -> i64 {
    if !n.is_finite() || n <= 0.0 {
        return 0;
    }
    if n < 1e12 {
        (n * 1000.0).floor() as i64
    } else {
        n.floor() as i64
    }
}

fn replay_hermes(cached: &CachedSqliteHistory, ctx: &CollectContext, out: &mut HistoryOutput) {
    for &ts in &cached.count_timestamps {
        bump_and_count(out, ctx.now, "hermes", ts);
    }
    for row in &cached.recent {
        if heatmap::plausible_timestamp(row.ts, ctx.now) {
            out.recent.push(RecentTask {
                provider: "hermes".into(),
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
    out.providers.hermes = ProviderHistory {
        present: true,
        prompts: Some(cached.prompts),
        sessions: Some(cached.sessions),
        ..Default::default()
    };
}

fn query_hermes_db(
    path: &Path,
    ctx: &CollectContext,
) -> rusqlite::Result<(Vec<i64>, Vec<CachedPrompt>, u64, u64)> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let db = Connection::open_with_flags(path, flags)?;
    let _ = db.busy_timeout(Duration::from_millis(250));

    let mut count_timestamps = Vec::new();
    {
        let mut stmt = db.prepare(
            "SELECT m.timestamp AS timestamp FROM messages m
               JOIN sessions s ON s.id = m.session_id
              WHERE m.role = 'user' AND ifnull(m.active, 1) = 1 AND m.timestamp IS NOT NULL
                AND ifnull(s.archived, 0) = 0 AND ifnull(s.hidden, 0) = 0
                AND ifnull(s.source, '') NOT IN ('cron')
              ORDER BY m.id DESC LIMIT 4000",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let Ok(raw) = row.get::<_, f64>(0) else {
                continue;
            };
            let ts = hermes_timestamp_ms(raw);
            if ts > 0 {
                count_timestamps.push(ts);
            }
        }
    }

    let mut prompts = 0_u64;
    let mut session_ids = HashSet::new();
    let mut recent = Vec::new();
    {
        let mut stmt = db.prepare(
            "SELECT m.timestamp AS ts, substr(m.content, 1, 280) AS text,
                    s.id AS session, s.cwd AS project
               FROM messages m
               JOIN sessions s ON s.id = m.session_id
              WHERE m.role = 'user' AND ifnull(m.active, 1) = 1
                AND ifnull(s.archived, 0) = 0 AND ifnull(s.hidden, 0) = 0
                AND ifnull(s.source, '') NOT IN ('cron')
              ORDER BY m.id DESC
              LIMIT 2000",
        )?;
        let mut rows = stmt.query([])?;
        // P1-6: skip individual undecodable rows instead of aborting the loop,
        // while propagating SQLite lock/step errors via `rows.next()?`.
        while let Some(row) = rows.next()? {
            let Ok(raw_ts) = row.get::<_, f64>(0) else {
                continue;
            };
            let Ok(raw_text_opt) = row.get::<_, Option<String>>(1) else {
                continue;
            };
            let Ok(raw_session_opt) = row.get::<_, Option<String>>(2) else {
                continue;
            };
            let Ok(raw_project_opt) = row.get::<_, Option<String>>(3) else {
                continue;
            };
            let ts = hermes_timestamp_ms(raw_ts);
            let session = clean_session_id(raw_session_opt.as_deref().unwrap_or(""));
            let text = safe_prompt(raw_text_opt.as_deref().unwrap_or(""));
            if ts <= 0 || text.is_empty() {
                continue;
            }
            prompts += 1;
            if !session.is_empty() {
                session_ids.insert(session.clone());
            }
            recent.push(CachedPrompt {
                ts,
                project: ctx.tilde(raw_project_opt.as_deref().unwrap_or("")),
                text,
                session,
            });
        }
    }

    Ok((count_timestamps, recent, prompts, session_ids.len() as u64))
}

/// Read Hermes SQLite `state.db` from `base` and fold into `out` (uncached).
pub fn read_from(base: &Path, ctx: &CollectContext, out: &mut HistoryOutput) {
    let path = base.join("state.db");
    if !is_real_file(&path) {
        out.providers.hermes = ProviderHistory { present: false, ..Default::default() };
        return;
    }
    let Ok((count_timestamps, recent, prompts, sessions)) = query_hermes_db(&path, ctx) else {
        out.providers.hermes = ProviderHistory {
            present: true,
            prompts: Some(0),
            sessions: Some(0),
            ..Default::default()
        };
        return;
    };
    let tmp = CachedSqliteHistory {
        path,
        sig: match sqlite_sig(&base.join("state.db")) {
            Some(s) => s,
            None => return,
        },
        start7: 0,
        count_timestamps,
        recent,
        prompts,
        sessions,
    };
    replay_hermes(&tmp, ctx, out);
}

/// Read Hermes history for this tick (cached by DB + WAL `(mtime, len, ino)` in `state`).
pub fn read(ctx: &CollectContext, state: &mut HistoryState, out: &mut HistoryOutput) {
    let path = hermes_base_dir(ctx).join("state.db");
    let Some(sig) = sqlite_sig(&path) else {
        state.hermes = None;
        out.providers.hermes = ProviderHistory { present: false, ..Default::default() };
        return;
    };
    if let Some(ref cached) = state.hermes
        && cached.path == path
        && cached.sig == sig
    {
        replay_hermes(cached, ctx, out);
        return;
    }
    match query_hermes_db(&path, ctx) {
        Ok((count_timestamps, recent, prompts, sessions)) => {
            let entry = CachedSqliteHistory {
                path,
                sig,
                start7: 0,
                count_timestamps,
                recent,
                prompts,
                sessions,
            };
            replay_hermes(&entry, ctx, out);
            state.hermes = Some(entry);
        }
        Err(_) => {
            // Do NOT cache failed/locked reads; preserve prior cached entry (with
            // its old sig) so the next tick retries once the lock clears.
            if let Some(ref cached) = state.hermes
                && cached.path == path
            {
                replay_hermes(cached, ctx, out);
            } else {
                out.providers.hermes = ProviderHistory {
                    present: true,
                    prompts: Some(0),
                    sessions: Some(0),
                    ..Default::default()
                };
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // D3
    #[test]
    fn hermes_sqlite_skips_cron_and_hidden_and_returns_newest_first() {
        let dir = tempfile::tempdir().unwrap();
        let now = 1_788_500_000_000_i64;
        let ctx = CollectContext::for_home(dir.path().to_path_buf(), now);
        let hdir = dir.path().join(".hermes");
        std::fs::create_dir_all(&hdir).unwrap();
        let db = Connection::open(hdir.join("state.db")).unwrap();
        db.execute_batch(
            "CREATE TABLE sessions (id TEXT, source TEXT, title TEXT, cwd TEXT, last_activity_at REAL, archived INT, hidden INT);
             CREATE TABLE messages (id INTEGER PRIMARY KEY, session_id TEXT, role TEXT, content TEXT, timestamp REAL, active INT);",
        )
        .unwrap();
        let t1 = (now - 120_000) as f64 / 1000.0;
        let t2 = (now - 60_000) as f64 / 1000.0;
        db.execute(
            "INSERT INTO sessions VALUES (?1, 'cli', 's1', '/tmp/proj', ?2, 0, 0)",
            rusqlite::params!["hermes_sess_0001", t2],
        )
        .unwrap();
        db.execute(
            "INSERT INTO sessions VALUES (?1, 'cron', 'c1', '/tmp/cron', ?2, 0, 0)",
            rusqlite::params!["hermes_cron_0001", t2],
        )
        .unwrap();
        db.execute(
            "INSERT INTO sessions VALUES (?1, 'cli', 'h1', '/tmp/hide', ?2, 0, 1)",
            rusqlite::params!["hermes_hide_0001", t2],
        )
        .unwrap();
        db.execute(
            "INSERT INTO messages VALUES (1, 'hermes_sess_0001', 'user', 'first prompt', ?1, 1)",
            rusqlite::params![t1],
        )
        .unwrap();
        db.execute(
            "INSERT INTO messages VALUES (2, 'hermes_sess_0001', 'user', 'second prompt', ?1, 1)",
            rusqlite::params![t2],
        )
        .unwrap();
        db.execute(
            "INSERT INTO messages VALUES (3, 'hermes_cron_0001', 'user', 'cron prompt', ?1, 1)",
            rusqlite::params![t2],
        )
        .unwrap();
        db.execute(
            "INSERT INTO messages VALUES (4, 'hermes_hide_0001', 'user', 'hidden prompt', ?1, 1)",
            rusqlite::params![t2],
        )
        .unwrap();
        drop(db);

        let mut state = HistoryState::default();
        let out = super::super::collect_history(&ctx, &mut state);
        assert!(out.providers.hermes.present);
        assert_eq!(out.providers.hermes.sessions, Some(1));
        assert_eq!(out.providers.hermes.prompts, Some(2));
        assert_eq!(out.recent.len(), 2);
        assert_eq!(out.recent[0].text, "second prompt");
        assert_eq!(out.recent[1].text, "first prompt");
        assert_eq!(out.recent[0].project, "/tmp/proj");
    }

    // P1-6 & P1-4: undecodable BLOB row is skipped without hiding remaining prompts; cache works
    #[test]
    fn hermes_skips_undecodable_blob_row_and_caches_unchanged_db() {
        let dir = tempfile::tempdir().unwrap();
        let now = 1_788_500_000_000_i64;
        let ctx = CollectContext::for_home(dir.path().to_path_buf(), now);
        let hdir = dir.path().join(".hermes");
        std::fs::create_dir_all(&hdir).unwrap();
        let db = Connection::open(hdir.join("state.db")).unwrap();
        db.execute_batch(
            "CREATE TABLE sessions (id TEXT, source TEXT, title TEXT, cwd TEXT, last_activity_at REAL, archived INT, hidden INT);
             CREATE TABLE messages (id INTEGER PRIMARY KEY, session_id TEXT, role TEXT, content BLOB, timestamp REAL, active INT);",
        )
        .unwrap();
        let t1 = (now - 120_000) as f64 / 1000.0;
        let t2 = (now - 60_000) as f64 / 1000.0;
        db.execute(
            "INSERT INTO sessions VALUES ('hermes_sess_0001', 'cli', 's1', '/tmp/proj', ?1, 0, 0)",
            rusqlite::params![t2],
        )
        .unwrap();
        db.execute(
            "INSERT INTO messages VALUES (1, 'hermes_sess_0001', 'user', 'good prompt', ?1, 1)",
            rusqlite::params![t1],
        )
        .unwrap();
        // Newest row (ordered first by m.id DESC) has raw BLOB content -> would abort loop if `?` used
        db.execute(
            "INSERT INTO messages VALUES (2, 'hermes_sess_0001', 'user', X'deadbeef', ?1, 1)",
            rusqlite::params![t2],
        )
        .unwrap();
        drop(db);

        let mut state = HistoryState::default();
        let out = super::super::collect_history(&ctx, &mut state);
        assert_eq!(out.recent.len(), 1);
        assert_eq!(out.recent[0].text, "good prompt");
        assert!(state.hermes.is_some());

        // Second tick hits cache cleanly
        let out2 = super::super::collect_history(&ctx, &mut state);
        assert_eq!(out2.recent.len(), 1);
        assert_eq!(out2.recent[0].text, "good prompt");
    }

    // Round 2 P1: locked SQLite DB must not cache empty/partial results and must
    // preserve prior cached entries until unlocked.
    #[test]
    fn hermes_locked_db_does_not_cache_empty_and_recovers_on_unlock() {
        let dir = tempfile::tempdir().unwrap();
        let now = 1_788_500_000_000_i64;
        let ctx = CollectContext::for_home(dir.path().to_path_buf(), now);
        let hdir = dir.path().join(".hermes");
        std::fs::create_dir_all(&hdir).unwrap();
        let db_path = hdir.join("state.db");
        let t1 = (now - 120_000) as f64 / 1000.0;
        let t2 = (now - 60_000) as f64 / 1000.0;

        let db = Connection::open(&db_path).unwrap();
        db.execute_batch(
            "CREATE TABLE sessions (id TEXT, source TEXT, title TEXT, cwd TEXT, last_activity_at REAL, archived INT, hidden INT);
             CREATE TABLE messages (id INTEGER PRIMARY KEY, session_id TEXT, role TEXT, content TEXT, timestamp REAL, active INT);",
        )
        .unwrap();
        db.execute(
            "INSERT INTO sessions VALUES ('hermes_sess_0001', 'cli', 's1', '/tmp/proj', ?1, 0, 0)",
            rusqlite::params![t1],
        )
        .unwrap();
        db.execute(
            "INSERT INTO messages VALUES (1, 'hermes_sess_0001', 'user', 'first prompt', ?1, 1)",
            rusqlite::params![t1],
        )
        .unwrap();

        // Hold an exclusive lock on the DB so read queries fail with SQLITE_BUSY.
        db.execute_batch("BEGIN EXCLUSIVE;").unwrap();

        let mut state = HistoryState::default();
        let locked_out = super::super::collect_history(&ctx, &mut state);
        assert!(locked_out.providers.hermes.present);
        assert_eq!(locked_out.recent.len(), 0);
        assert!(state.hermes.is_none(), "locked read must not cache empty rows");

        // Unlock without modifying the DB file (FileSig unchanged) -> next tick must recover!
        db.execute_batch("ROLLBACK;").unwrap();
        let recovered = super::super::collect_history(&ctx, &mut state);
        assert_eq!(recovered.providers.hermes.prompts, Some(1));
        assert_eq!(recovered.recent.len(), 1);
        assert_eq!(recovered.recent[0].text, "first prompt");
        assert!(state.hermes.is_some());

        // Commit a second row (changes DB sig), then re-lock before next tick.
        db.execute(
            "INSERT INTO messages VALUES (2, 'hermes_sess_0001', 'user', 'second prompt', ?1, 1)",
            rusqlite::params![t2],
        )
        .unwrap();
        db.execute_batch("BEGIN EXCLUSIVE;").unwrap();

        let locked_warm = super::super::collect_history(&ctx, &mut state);
        assert_eq!(locked_warm.recent.len(), 1, "prior cached rows must be preserved on lock");
        assert_eq!(locked_warm.recent[0].text, "first prompt");

        db.execute_batch("ROLLBACK;").unwrap();
        drop(db);
        let final_out = super::super::collect_history(&ctx, &mut state);
        assert_eq!(final_out.providers.hermes.prompts, Some(2));
        assert_eq!(final_out.recent.len(), 2);
        assert_eq!(final_out.recent[0].text, "second prompt");
    }
}
