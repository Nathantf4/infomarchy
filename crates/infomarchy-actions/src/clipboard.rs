//! `copy-text.ts`: `wl-copy` with bounded stdin (no argv exposure).

use infomarchy_core::ActionResult;

pub const MAX_COPY_BYTES: usize = 256 * 1024;

pub async fn copy_text(text: &str) -> ActionResult {
    let _ = text;
    crate::todo_result("copy text")
}
