//! Hover window preview (600 ms debounce → `ActionRequest::CaptureWindowPreview`,
//! cached per address; forced off in privacy mode).

use crate::common::{Effect, ViewCtx};

#[derive(Debug, Default, Clone)]
pub struct PreviewUi {
    pub address: Option<String>,
    pub png: Option<std::path::PathBuf>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Msg {
    Hover(Option<String>),
    Captured { address: String, path: Option<String> },
}

pub fn update(ui: &mut PreviewUi, msg: Msg, ctx: &ViewCtx<'_>) -> Effect {
    if ctx.privacy {
        ui.address = None;
        ui.png = None;
        return Effect::None;
    }
    match msg {
        Msg::Hover(a) => { ui.address = a; Effect::None }
        Msg::Captured { address, path } => {
            if ui.address.as_deref() == Some(address.as_str()) {
                ui.png = path.map(Into::into);
            }
            Effect::None
        }
    }
}
