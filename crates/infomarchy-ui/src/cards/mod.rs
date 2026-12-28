//! # Cards — owned by the **ui-cards** worker.
//!
//! LIVE AI SESSIONS (session cards, quiet grouping, keyboard ring), session
//! INSPECTOR modal, hover window PREVIEW, NEXT ACTIONS (needs-you strip),
//! SWARM BOARD (Nathan's), RECENT TASKS (+ prompt drawer), MEDIA, optional
//! HEADLESS LANES (Rust extension, section `lanes`, default off).
//!
//! Contract with the shell: `view_*` render from [`ViewCtx`]; [`update`]
//! returns an [`Effect`]. Never import `crate::shell`.

pub mod inspector;
pub mod lanes;
pub mod media;
pub mod needs_you;
pub mod preview;
pub mod quiet;
pub mod recent_tasks;
pub mod sessions;
pub mod swarm_board;

use iced::Element;

use crate::common::{Effect, ViewCtx};

/// Card-local UI state (hover, expanded groups, open modals, search text).
#[derive(Debug, Default, Clone)]
pub struct State {
    pub sessions: sessions::SessionsUi,
    pub inspector: inspector::InspectorUi,
    pub preview: preview::PreviewUi,
    pub swarm: swarm_board::SwarmUi,
    pub recent: recent_tasks::RecentUi,
}

impl State {
    /// A modal is open (Esc closes the topmost first: prompt → inspector).
    pub fn has_modal(&self) -> bool {
        self.inspector.open.is_some() || self.recent.drawer.is_some()
    }
    /// Close the topmost modal; returns false if none was open.
    pub fn close_top_modal(&mut self) -> bool {
        if self.recent.drawer.take().is_some() {
            return true;
        }
        self.inspector.open.take().is_some()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Msg {
    Sessions(sessions::Msg),
    Inspector(inspector::Msg),
    Preview(preview::Msg),
    NeedsYou(needs_you::Msg),
    Swarm(swarm_board::Msg),
    Recent(recent_tasks::Msg),
    Media(media::Msg),
    Lanes(lanes::Msg),
}

pub fn update(state: &mut State, msg: Msg, ctx: &ViewCtx<'_>) -> Effect {
    match msg {
        Msg::Sessions(m) => sessions::update(&mut state.sessions, &mut state.inspector, m, ctx),
        Msg::Inspector(m) => inspector::update(&mut state.inspector, m, ctx),
        Msg::Preview(m) => preview::update(&mut state.preview, m, ctx),
        Msg::NeedsYou(m) => needs_you::update(m, ctx),
        Msg::Swarm(m) => swarm_board::update(&mut state.swarm, m, ctx),
        Msg::Recent(m) => recent_tasks::update(&mut state.recent, m, ctx),
        Msg::Media(m) => media::update(m, ctx),
        Msg::Lanes(m) => lanes::update(m, ctx),
    }
}

pub fn view_sessions<'a>(state: &'a State, ctx: ViewCtx<'a>) -> Element<'a, Msg> {
    sessions::view(&state.sessions, ctx).map(Msg::Sessions)
}
pub fn view_swarm_board<'a>(state: &'a State, ctx: ViewCtx<'a>) -> Element<'a, Msg> {
    swarm_board::view(&state.swarm, ctx).map(Msg::Swarm)
}
pub fn view_needs_you<'a>(ctx: ViewCtx<'a>) -> Element<'a, Msg> {
    needs_you::view(ctx).map(Msg::NeedsYou)
}
pub fn view_recent<'a>(state: &'a State, ctx: ViewCtx<'a>) -> Element<'a, Msg> {
    recent_tasks::view(&state.recent, ctx).map(Msg::Recent)
}
pub fn view_media<'a>(ctx: ViewCtx<'a>) -> Element<'a, Msg> {
    media::view(ctx).map(Msg::Media)
}
pub fn view_lanes<'a>(ctx: ViewCtx<'a>) -> Element<'a, Msg> {
    lanes::view(ctx).map(Msg::Lanes)
}
/// Modal layer (inspector / prompt drawer), `None` when closed.
pub fn view_modal<'a>(state: &'a State, ctx: ViewCtx<'a>) -> Option<Element<'a, Msg>> {
    if let Some(e) = recent_tasks::view_drawer(&state.recent, ctx) {
        return Some(e.map(Msg::Recent));
    }
    inspector::view(&state.inspector, ctx).map(|e| e.map(Msg::Inspector))
}
