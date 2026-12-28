//! Hover window preview (`window-preview.ts`): `grim` capture of a client
//! region into an exclusive `O_CREAT|O_EXCL|O_NOFOLLOW` 0600 temp file under
//! `$XDG_RUNTIME_DIR`, downscale + blur (privacy), cached per address,
//! 600 ms debounce in the UI.

use infomarchy_core::ActionResult;

pub async fn capture(address: &str) -> ActionResult {
    let _ = address;
    crate::todo_result("window preview")
}
