//! Stop / end / resume / attach sessions and open paths/URLs
//! (`stop-session.ts`, `resume-session.ts`, `session-actions.ts`). Every
//! pid action goes through `pidcheck::same_process` first; no shell is ever
//! spawned with user-controlled strings.

use infomarchy_core::ActionResult;

pub async fn stop(provider: &str, pid: i32, started_at: i64) -> ActionResult {
    let _ = (provider, pid, started_at);
    crate::todo_result("stop session")
}

pub async fn end(provider: &str, pid: i32, started_at: i64) -> ActionResult {
    let _ = (provider, pid, started_at);
    crate::todo_result("end session")
}

pub async fn resume(provider: &str, session: &str, cwd: &str) -> ActionResult {
    let _ = (provider, session, cwd);
    crate::todo_result("resume session")
}

pub async fn attach(attach_id: &str) -> ActionResult {
    let _ = attach_id;
    crate::todo_result("attach session")
}

pub async fn open_path(path: &str) -> ActionResult {
    let _ = path;
    crate::todo_result("open path")
}

pub async fn open_url(url: &str) -> ActionResult {
    let _ = url;
    crate::todo_result("open url")
}
