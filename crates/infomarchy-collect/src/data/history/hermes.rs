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
    bump_and_count, clean_session_id, is_real_file, use_process_env, HistoryOutput, HistoryState,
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

/// Read Hermes SQLite `state.db` from `base` and fold into `out`.
pub fn read_from(base: &Path, ctx: &CollectContext, out: &mut HistoryOutput) {
    let path = base.join("state.db");
    if !is_real_file(&path) {
        out.providers.hermes = ProviderHistory { present: false, ..Default::default() };
        return;
    }

    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let Ok(db) = Connection::open_with_flags(&path, flags) else {
        out.providers.hermes = ProviderHistory {
            present: true,
            prompts: Some(0),
            sessions: Some(0),
            ..Default::default()
        };
        return;
    };
    let _ = db.busy_timeout(Duration::from_millis(250));

    let res: rusqlite::Result<(u64, u64)> = (|| {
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
                let raw: f64 = row.get(0).unwrap_or(0.0);
                let ts = hermes_timestamp_ms(raw);
                if ts > 0 {
                    bump_and_count(out, ctx.now, "hermes", ts);
                }
            }
        }

        let mut prompts = 0_u64;
        let mut session_ids = HashSet::new();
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
            while let Some(row) = rows.next()? {
                let raw_ts: f64 = row.get(0).unwrap_or(0.0);
                let ts = hermes_timestamp_ms(raw_ts);
                let raw_text: String = row.get::<_, Option<String>>(1)?.unwrap_or_default();
                let raw_session: String = row.get::<_, Option<String>>(2)?.unwrap_or_default();
                let raw_project: String = row.get::<_, Option<String>>(3)?.unwrap_or_default();
                let session = clean_session_id(&raw_session);
                let text = safe_prompt(&raw_text);
                if ts <= 0 || text.is_empty() {
                    continue;
                }
                prompts += 1;
                if !session.is_empty() {
                    session_ids.insert(session.clone());
                }
                if heatmap::plausible_timestamp(ts, ctx.now) {
                    out.recent.push(RecentTask {
                        provider: "hermes".into(),
                        ts,
                        project: ctx.tilde(&raw_project),
                        text,
                        session,
                        activity_cell: -1,
                        live: false,
                        window: None,
                        pid: None,
                    });
                }
            }
        }
        Ok((prompts, session_ids.len() as u64))
    })();

    let (prompts, sessions) = res.unwrap_or((0, 0));
    out.providers.hermes = ProviderHistory {
        present: true,
        prompts: Some(prompts),
        sessions: Some(sessions),
        ..Default::default()
    };
}

/// Read Hermes history for this tick.
pub fn read(ctx: &CollectContext, _state: &mut HistoryState, out: &mut HistoryOutput) {
    read_from(&hermes_base_dir(ctx), ctx, out);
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
}
