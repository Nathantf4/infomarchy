//! MEDIA CONTROLS (UI_SPEC §5.12, `InfoView.qml:3229-3315`, section off on Nathan's desk):
//! MPRIS player selection (prefer playing player, skip `playerctld` when another
//! player exists), track title + `artist · album` byline, `PREV` / `PAUSE|PLAY`
//! / `NEXT` controls emitting `ActionRequest::MediaControl`, plus demo mode parity.

use iced::widget::{column, row, text};
use iced::{Alignment, Element, Length};
use infomarchy_core::action::MediaOp;
use infomarchy_core::theme::{font, spacing};
use infomarchy_core::ActionRequest;

use super::{action_tag, plain_text};
use crate::common::{color, Effect, ViewCtx};
use crate::widgets::elide::elide_right;
use crate::widgets::{card, MONO};

/// Snapshot of one MPRIS player exposed over D-Bus (`org.mpris.MediaPlayer2.*`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MprisPlayer {
    pub dbus_name: String,
    pub identity: String,
    pub is_playing: bool,
    pub can_go_previous: bool,
    pub can_go_next: bool,
    pub can_play: bool,
    pub can_pause: bool,
    pub can_toggle_playing: bool,
    pub track_title: String,
    pub track_artist: String,
    pub track_album: String,
}

impl MprisPlayer {
    pub fn can_toggle(&self) -> bool {
        self.can_toggle_playing || self.can_play || self.can_pause
    }
}

#[derive(Debug, Default, Clone)]
pub struct MediaUi {
    pub players: Vec<MprisPlayer>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Msg {
    PlayPause,
    Next,
    Prev,
}

/// True for the `playerctld` proxy player (`InfoView.mediaIsProxy`).
pub fn is_proxy(p: &MprisPlayer) -> bool {
    p.dbus_name.to_ascii_lowercase().contains("playerctld")
        || p.identity.to_ascii_lowercase().contains("playerctld")
}

/// Prefer a playing non-proxy player, else any non-proxy player, else the proxy.
pub fn select_player(players: &[MprisPlayer]) -> Option<&MprisPlayer> {
    let mut proxy: Option<&MprisPlayer> = None;
    let mut any: Option<&MprisPlayer> = None;
    let mut playing: Option<&MprisPlayer> = None;
    for p in players {
        if is_proxy(p) {
            if proxy.is_none() {
                proxy = Some(p);
            }
            continue;
        }
        if any.is_none() {
            any = Some(p);
        }
        if p.is_playing && playing.is_none() {
            playing = Some(p);
        }
    }
    playing.or(any).or(proxy)
}

pub fn update(ui: &mut MediaUi, msg: Msg, ctx: &ViewCtx<'_>) -> Effect {
    if ctx.snapshot.demo {
        return Effect::None;
    }
    let op = match msg {
        Msg::Prev => {
            if select_player(&ui.players).is_some_and(|p| !p.can_go_previous) {
                return Effect::None;
            }
            MediaOp::Previous
        }
        Msg::PlayPause => {
            if select_player(&ui.players).is_some_and(|p| !p.can_toggle()) {
                return Effect::None;
            }
            MediaOp::PlayPause
        }
        Msg::Next => {
            if select_player(&ui.players).is_some_and(|p| !p.can_go_next) {
                return Effect::None;
            }
            MediaOp::Next
        }
    };
    Effect::Action(ActionRequest::MediaControl { op })
}

pub fn view<'a>(ctx: ViewCtx<'a>) -> Element<'a, Msg> {
    render_media(None, ctx)
}

pub fn view_with<'a>(ui: &'a MediaUi, ctx: ViewCtx<'a>) -> Element<'a, Msg> {
    render_media(select_player(&ui.players), ctx)
}

fn render_media<'a>(player: Option<&'a MprisPlayer>, ctx: ViewCtx<'a>) -> Element<'a, Msg> {
    let demo = ctx.snapshot.demo;
    let playing = if demo { true } else { player.is_some_and(|p| p.is_playing) };
    let can_prev = if demo { true } else { player.is_some_and(|p| p.can_go_previous) };
    let can_next = if demo { true } else { player.is_some_and(|p| p.can_go_next) };
    let can_toggle = if demo { true } else { player.is_some_and(MprisPlayer::can_toggle) };

    let identity = if demo {
        "demo".to_owned()
    } else {
        player.map_or_else(String::new, |p| plain_text(&p.identity, 64))
    };
    let raw_title = if demo {
        "Hardening atomic state persistence".to_owned()
    } else {
        player.map_or_else(String::new, |p| plain_text(&p.track_title, 160))
    };
    let raw_artist = if demo {
        "Infomarchy".to_owned()
    } else {
        player.map_or_else(String::new, |p| plain_text(&p.track_artist, 120))
    };
    let raw_album = if demo {
        String::new()
    } else {
        player.map_or_else(String::new, |p| plain_text(&p.track_album, 120))
    };

    let display_title = if !raw_title.is_empty() {
        raw_title
    } else if player.is_some() || demo {
        "no title".into()
    } else {
        "no media player".into()
    };
    let display_byline = [raw_artist, raw_album]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" · ");

    let hint = if player.is_none() && !demo {
        "no player".into()
    } else {
        let state = if playing { "playing" } else { "paused" };
        if identity.is_empty() { state.into() } else { format!("{state} · {identity}") }
    };

    let pad = ctx.sp(spacing::XL);
    let xs = ctx.sp(spacing::XS);
    let inner_w = (ctx.width - 2.0 * pad - 2.0).max(160.0);
    let body_small_px = ctx.px(font::BODY_SMALL);
    let caption_px = ctx.px(font::CAPTION);

    let mut body = column![
        text(elide_right(&display_title, inner_w, body_small_px))
            .font(MONO)
            .size(body_small_px)
            .color(color(ctx.theme.foreground)),
    ]
    .spacing(xs)
    .width(Length::Fill);

    if !display_byline.is_empty() {
        body = body.push(
            text(elide_right(&display_byline, inner_w, caption_px))
                .font(MONO)
                .size(caption_px)
                .color(color(ctx.theme.text_dim())),
        );
    }

    let prev_btn = action_tag(
        ctx.theme,
        "PREV",
        if can_prev { ctx.theme.cyan } else { ctx.theme.text_faint() },
        if can_prev { 1.0 } else { 0.4 },
        None,
        false,
        can_prev.then_some(Msg::Prev),
    );
    let toggle_lbl = if playing { "PAUSE" } else { "PLAY" };
    let toggle_tone = if can_toggle {
        if playing { ctx.theme.yellow } else { ctx.theme.green }
    } else {
        ctx.theme.text_faint()
    };
    let toggle_btn = action_tag(
        ctx.theme,
        toggle_lbl,
        toggle_tone,
        if can_toggle { 1.0 } else { 0.4 },
        None,
        true,
        can_toggle.then_some(Msg::PlayPause),
    );
    let next_btn = action_tag(
        ctx.theme,
        "NEXT",
        if can_next { ctx.theme.cyan } else { ctx.theme.text_faint() },
        if can_next { 1.0 } else { 0.4 },
        None,
        false,
        can_next.then_some(Msg::Next),
    );

    let controls = row![prev_btn, toggle_btn, next_btn]
        .spacing(xs)
        .width(Length::Fill)
        .align_y(Alignment::Center);
    body = body.push(controls);

    card(ctx.theme, "MEDIA CONTROLS", &hint, body.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;
    use infomarchy_core::{DashboardSettings, OmarchyTheme, Snapshot};

    #[test]
    fn select_player_prefers_playing_and_skips_playerctld_when_another_exists() {
        let proxy = MprisPlayer {
            dbus_name: "org.mpris.MediaPlayer2.playerctld".into(),
            is_playing: true,
            ..Default::default()
        };
        let paused = MprisPlayer {
            dbus_name: "org.mpris.MediaPlayer2.test".into(),
            is_playing: false,
            ..Default::default()
        };
        let playing = MprisPlayer {
            dbus_name: "org.mpris.MediaPlayer2.music".into(),
            is_playing: true,
            ..Default::default()
        };

        assert_eq!(select_player(&[proxy.clone(), paused.clone(), playing.clone()]), Some(&playing));
        assert_eq!(select_player(&[proxy.clone(), paused.clone()]), Some(&paused));
        assert_eq!(select_player(std::slice::from_ref(&proxy)), Some(&proxy));
        assert_eq!(select_player(&[]), None);
    }

    #[test]
    fn media_update_emits_media_control_action_and_noop_in_demo() {
        let mut ui = MediaUi::default();
        let settings = DashboardSettings::default();
        let theme = OmarchyTheme::default();
        let live_snap = Snapshot::default();
        let ctx = ViewCtx {
            snapshot: &live_snap,
            settings: &settings,
            theme: &theme,
            privacy: false,
            keyboard_available: true,
            now_ms: 1000,
            anim: Instant::now(),
            width: 400.0,
            project_filter: None,
            selected_pid: None,
        };
        assert_eq!(
            update(&mut ui, Msg::PlayPause, &ctx),
            Effect::Action(ActionRequest::MediaControl { op: MediaOp::PlayPause })
        );
        assert_eq!(
            update(&mut ui, Msg::Prev, &ctx),
            Effect::Action(ActionRequest::MediaControl { op: MediaOp::Previous })
        );
        assert_eq!(
            update(&mut ui, Msg::Next, &ctx),
            Effect::Action(ActionRequest::MediaControl { op: MediaOp::Next })
        );

        let demo_snap = Snapshot { demo: true, ..Default::default() };
        let demo_ctx = ViewCtx { snapshot: &demo_snap, ..ctx };
        assert_eq!(update(&mut ui, Msg::PlayPause, &demo_ctx), Effect::None);
    }
}
