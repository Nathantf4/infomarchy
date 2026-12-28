//! Ollama load/unload (`ollama-control.ts`): model name validated
//! `^[A-Za-z0-9][A-Za-z0-9._:/-]{0,255}$`, host normalized via
//! `infomarchy_core::settings::normalize_ollama_host`, bounded bodies.

use infomarchy_core::ActionResult;

pub async fn load(model: &str, host: Option<&str>) -> ActionResult {
    let _ = (model, host);
    crate::todo_result("ollama load")
}

pub async fn unload(model: &str, host: Option<&str>) -> ActionResult {
    let _ = (model, host);
    crate::todo_result("ollama unload")
}
