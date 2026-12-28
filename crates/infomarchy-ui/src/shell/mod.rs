//! # Shell — owned by the **ui-shell** worker.
//!
//! `iced_layershell` daemon host: desk (Background) + overlay surfaces,
//! theme engine, wallpaper, keyboard, settings persistence, IPC handling,
//! animation clock. Cards/charts plug in via `crate::common`.

pub mod bridge;
pub mod keys;
pub mod layout;
pub mod strip;
pub mod style;
pub mod surfaces;
pub mod wallpaper;

use std::sync::Arc;
use std::time::{Duration, Instant};

use iced::widget::{image, responsive, stack};
use iced::window::Id;
use iced::{Color, Element, Event, Subscription, Task, Theme};
use iced_layershell::build_pattern::daemon;
use iced_layershell::reexport::{Anchor, KeyboardInteractivity, Layer};
use iced_layershell::settings::{LayerShellSettings, Settings, StartMode};
use iced_layershell::to_layer_message;
use infomarchy_actions::settings_store::SettingsStore;
use infomarchy_actions::theme_watch::ThemeEvent;
use infomarchy_core::ipc::{IpcCommand, IpcResponse};
use infomarchy_core::{paths, ActionResult, DashboardSettings, OmarchyTheme, Snapshot};

pub use bridge::{CollectorControl, DaemonHandles, IpcTicket};

use crate::common::{color, Effect, SettingsChange, ViewCtx};
use crate::{cards, charts};

/// Which layer the desk lives on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DeskLayer {
    /// Production: Rust owns the wallpaper (omarchy-shell background plugin disabled).
    #[default]
    Background,
    /// Development next to the live QML plugin: draw above its wallpaper.
    Bottom,
}

#[derive(Debug, Clone)]
pub struct UiOptions {
    pub layer: DeskLayer,
    /// Layer-shell namespace for desk surfaces.
    pub namespace: String,
    /// Default wallpaper opacity under the cards (QML 0.32).
    pub wallpaper_opacity: f32,
}

impl Default for UiOptions {
    fn default() -> Self {
        Self { layer: DeskLayer::Background, namespace: "omarchy-background".into(), wallpaper_opacity: 0.32 }
    }
}

/// Run the UI on the current thread (blocks until exit). Install the daemon
/// channels first; requires a Wayland session.
pub fn run(opts: UiOptions, handles: DaemonHandles) -> Result<(), iced_layershell::Error> {
    bridge::install(handles);
    let namespace = opts.namespace.clone();
    let layer = match opts.layer {
        DeskLayer::Background => Layer::Background,
        DeskLayer::Bottom => Layer::Bottom,
    };
    daemon(move || App::boot(opts.clone()), move || namespace.clone(), App::update, App::view)
        .style(App::style)
        .theme(App::theme)
        .subscription(App::subscription)
        .settings(Settings {
            layer_settings: LayerShellSettings {
                anchor: Anchor::Top | Anchor::Bottom | Anchor::Left | Anchor::Right,
                layer,
                exclusive_zone: -1,
                keyboard_interactivity: KeyboardInteractivity::None,
                start_mode: StartMode::AllScreens,
                // daemon() asserts a size unless StartMode::Background; (0,0) with all
                // four anchors = fill the output (wlr-layer-shell semantics).
                size: Some((0, 0)),
                ..Default::default()
            },
            default_font: crate::widgets::MONO,
            antialiasing: true,
            ..Default::default()
        })
        .run()
}

#[to_layer_message(multi)]
#[derive(Debug, Clone)]
pub enum Message {
    Snapshot(Arc<Snapshot>),
    Ipc(IpcTicket),
    ThemeChanged(ThemeEvent),
    Event(Event),
    AnimTick,
    ActionDone(ActionResult),
    ToggleSection(String),
    TogglePrivacy,
    Cards(cards::Msg),
    Charts(charts::Msg),
}

pub struct App {
    pub opts: UiOptions,
    pub snapshot: Arc<Snapshot>,
    pub settings: DashboardSettings,
    pub store: SettingsStore,
    pub theme: OmarchyTheme,
    pub iced_theme: Theme,
    pub wallpaper: Option<image::Handle>,
    pub wallpaper_opacity: f32,
    pub surfaces: surfaces::Surfaces,
    pub cards: cards::State,
    pub charts: charts::State,
    pub anim_epoch: Instant,
    pub project_filter: Option<String>,
    pub selected_pid: Option<i32>,
    pub privacy_presses: Vec<Instant>,
    pub demo: bool,
}

impl App {
    fn boot(opts: UiOptions) -> (Self, Task<Message>) {
        let store = SettingsStore::default();
        let settings = store.load();
        let theme = OmarchyTheme::load(&paths::omarchy_current(), Some(&paths::omarchy_user_shell_toml())).unwrap_or_default();
        let wallpaper = infomarchy_actions::theme_watch::current_background().map(image::Handle::from_path);
        let app = Self {
            wallpaper_opacity: opts.wallpaper_opacity,
            opts,
            snapshot: bridge::current_snapshot(),
            settings,
            store,
            iced_theme: style::iced_theme(&theme),
            theme,
            wallpaper,
            surfaces: surfaces::Surfaces::default(),
            cards: cards::State::default(),
            charts: charts::State::default(),
            anim_epoch: Instant::now(),
            project_filter: None,
            selected_pid: None,
            privacy_presses: Vec::new(),
            demo: false,
        };
        app.push_visibility();
        (app, Task::none())
    }

    fn ctx(&self, width: f32, keyboard: bool) -> ViewCtx<'_> {
        ViewCtx {
            snapshot: &self.snapshot,
            settings: &self.settings,
            theme: &self.theme,
            privacy: self.settings.privacy_mode,
            keyboard_available: keyboard,
            now_ms: infomarchy_core::now_ms(),
            anim: self.anim_epoch,
            width,
            project_filter: self.project_filter.as_deref(),
            selected_pid: self.selected_pid,
        }
    }

    fn push_visibility(&self) {
        bridge::control(CollectorControl::Visibility {
            dashboard_visible: self.settings.dashboard_visible,
            overlay_open: self.surfaces.overlay_open(),
            alerts_enabled: self.settings.notifications_enabled,
        });
    }

    fn persist(&self) {
        if let Err(e) = self.store.save(&self.settings) {
            tracing::warn!("saving dashboard.json failed: {e}");
        }
    }

    fn apply_settings(&mut self, change: SettingsChange) {
        let s = &mut self.settings;
        match change {
            SettingsChange::ToggleSection(id) => {
                let on = s.section_enabled(&id);
                s.sections.insert(id, !on);
            }
            SettingsChange::SetSection(id, v) => {
                s.sections.insert(id, v);
            }
            SettingsChange::MuteAttention { key, until } => match until {
                Some(u) => {
                    s.attention_muted.insert(key, u);
                }
                None => {
                    s.attention_muted.shift_remove(&key);
                }
            },
            SettingsChange::PinPrompt { key, pinned } => {
                if pinned {
                    s.pinned_prompts.insert(key, true);
                } else {
                    s.pinned_prompts.shift_remove(&key);
                }
            }
            SettingsChange::MarkChangesSeen { repo, fingerprint } => {
                s.seen_changes.shift_remove(&repo);
                s.seen_changes.insert(repo, fingerprint);
            }
            SettingsChange::SessionGroupCollapsed { id, collapsed } => {
                s.session_groups.insert(id, collapsed);
            }
            SettingsChange::MoveRight { id, delta } => move_in(&mut s.right_order, &id, delta),
            SettingsChange::MoveOps { id, delta } => move_in(&mut s.ops_order, &id, delta),
            SettingsChange::SelectOllamaModel(m) => s.selected_ollama_model = m,
            SettingsChange::NotificationProvider { provider, enabled } => {
                s.notification_providers.insert(provider, enabled);
            }
            SettingsChange::NotificationsEnabled(v) => s.notifications_enabled = v,
            SettingsChange::QuietHoursEnabled(v) => s.quiet_hours_enabled = v,
            SettingsChange::HideQuietSessions(v) => s.hide_quiet_sessions = v,
            SettingsChange::SessionQuietMinutes(v) => s.session_quiet_minutes = v.min(10080),
            SettingsChange::Privacy(v) => s.privacy_mode = v,
        }
        self.persist();
        self.push_visibility();
    }

    fn apply_effect(&mut self, effect: Effect) -> Task<Message> {
        match effect {
            Effect::None => Task::none(),
            Effect::Action(req) => Task::perform(infomarchy_actions::execute(req), Message::ActionDone),
            Effect::Settings(c) => {
                self.apply_settings(c);
                Task::none()
            }
            Effect::ProjectFilter(f) => {
                self.project_filter = f;
                Task::none()
            }
            Effect::Refresh => {
                bridge::control(CollectorControl::Refresh);
                Task::none()
            }
            Effect::CloseOverlay => self.close_overlay(),
            Effect::Batch(v) => Task::batch(v.into_iter().map(|e| self.apply_effect(e)).collect::<Vec<_>>()),
        }
    }

    fn open_overlay(&mut self) -> Task<Message> {
        if self.surfaces.overlay_open() {
            return Task::none();
        }
        let id = Id::unique();
        self.surfaces.overlays.insert(id);
        self.push_visibility();
        bridge::control(CollectorControl::Refresh);
        Task::done(Message::NewLayerShell { settings: surfaces::overlay_settings(), id })
    }

    fn close_overlay(&mut self) -> Task<Message> {
        let ids: Vec<Id> = self.surfaces.overlays.drain().collect();
        self.push_visibility();
        Task::batch(ids.into_iter().map(|id| Task::done(Message::RemoveWindow(id))).collect::<Vec<_>>())
    }

    fn handle_ipc(&mut self, t: IpcTicket) -> Task<Message> {
        use infomarchy_core::ipc::Toggle;
        let mut task = Task::none();
        let resp = match t.command.clone() {
            IpcCommand::Ping => IpcResponse::ok(),
            IpcCommand::Overlay { op } => {
                let open = op.apply(self.surfaces.overlay_open());
                if op != Toggle::Get {
                    task = if open { self.open_overlay() } else { self.close_overlay() };
                }
                IpcResponse::with_data(open.into())
            }
            IpcCommand::Dashboard { op } => {
                let v = op.apply(self.settings.dashboard_visible);
                if op != Toggle::Get && v != self.settings.dashboard_visible {
                    self.settings.dashboard_visible = v;
                    self.persist();
                    self.push_visibility();
                }
                IpcResponse::with_data(v.into())
            }
            IpcCommand::Privacy { op } => {
                let v = op.apply(self.settings.privacy_mode);
                if op != Toggle::Get {
                    self.apply_settings(SettingsChange::Privacy(v));
                }
                IpcResponse::with_data(v.into())
            }
            IpcCommand::Section { id, op } => {
                let v = op.apply(self.settings.section_enabled(&id));
                if op != Toggle::Get {
                    self.apply_settings(SettingsChange::SetSection(id, v));
                }
                IpcResponse::with_data(v.into())
            }
            IpcCommand::Notifications { op } => {
                let v = op.apply(self.settings.notifications_enabled);
                if op != Toggle::Get {
                    self.apply_settings(SettingsChange::NotificationsEnabled(v));
                }
                IpcResponse::with_data(v.into())
            }
            IpcCommand::QuietHours { op } => {
                let v = op.apply(self.settings.quiet_hours_enabled);
                if op != Toggle::Get {
                    self.apply_settings(SettingsChange::QuietHoursEnabled(v));
                }
                IpcResponse::with_data(v.into())
            }
            IpcCommand::HideQuiet { op } => {
                let v = op.apply(self.settings.hide_quiet_sessions);
                if op != Toggle::Get {
                    self.apply_settings(SettingsChange::HideQuietSessions(v));
                }
                IpcResponse::with_data(v.into())
            }
            IpcCommand::QuietMinutes { value } => {
                if let Some(v) = value {
                    self.apply_settings(SettingsChange::SessionQuietMinutes(v));
                }
                IpcResponse::with_data(self.settings.session_quiet_minutes.into())
            }
            IpcCommand::OllamaHost { value } => {
                if let Some(v) = value {
                    self.settings.ollama_host = infomarchy_core::settings::normalize_ollama_host(&v);
                    self.persist();
                }
                IpcResponse::with_data(self.settings.ollama_host.clone().into())
            }
            IpcCommand::Refresh => {
                bridge::control(CollectorControl::Refresh);
                IpcResponse::ok()
            }
            IpcCommand::Demo { op } => {
                self.demo = op.apply(self.demo);
                if op != Toggle::Get {
                    bridge::control(CollectorControl::Demo(self.demo));
                }
                IpcResponse::with_data(self.demo.into())
            }
            IpcCommand::ThemeReload => {
                self.reload_theme();
                self.reload_background();
                IpcResponse::ok()
            }
            IpcCommand::WallpaperOpacity { value } => {
                self.opts.wallpaper_opacity = value.clamp(0.0, 1.0);
                self.wallpaper_opacity = self.opts.wallpaper_opacity;
                IpcResponse::ok()
            }
            IpcCommand::BackgroundRefresh => {
                self.reload_background();
                IpcResponse::ok()
            }
            IpcCommand::BackgroundSet { path } => {
                self.wallpaper = Some(image::Handle::from_path(path));
                IpcResponse::ok()
            }
            IpcCommand::BackgroundSelector => {
                task = self.apply_effect(Effect::Action(infomarchy_core::ActionRequest::WallpaperSelector));
                IpcResponse::ok()
            }
            IpcCommand::Snapshot => IpcResponse::with_data(serde_json::to_value(&*self.snapshot).unwrap_or_default()),
            IpcCommand::SessionsSnapshot => IpcResponse::with_data(serde_json::json!({
                "ts": self.snapshot.ts,
                "sessions": self.snapshot.ai.sessions,
                "visibleSessions": cards::quiet::partition(&self.snapshot.ai.sessions, &self.settings, infomarchy_core::now_ms()).0,
                "swarms": self.snapshot.ai.swarms,
                "quietMinutes": self.settings.session_quiet_minutes,
                "upstairs": self.snapshot.upstairs,
            })),
            IpcCommand::Geometry => IpcResponse::with_data(serde_json::json!({ "overlays": self.surfaces.overlays.len() })),
            IpcCommand::Action { request } => {
                task = self.apply_effect(Effect::Action(request));
                IpcResponse::ok()
            }
            IpcCommand::Quit => {
                bridge::control(CollectorControl::Shutdown);
                task = iced::exit();
                IpcResponse::ok()
            }
        };
        t.reply(resp);
        task
    }

    fn reload_theme(&mut self) {
        if let Ok(t) = OmarchyTheme::load(&paths::omarchy_current(), Some(&paths::omarchy_user_shell_toml())) {
            self.iced_theme = style::iced_theme(&t);
            self.theme = t;
            self.charts.invalidate();
        }
    }

    fn reload_background(&mut self) {
        self.wallpaper = infomarchy_actions::theme_watch::current_background().map(image::Handle::from_path);
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Snapshot(s) => {
                self.snapshot = s;
                self.charts.invalidate();
                Task::none()
            }
            Message::Ipc(t) => self.handle_ipc(t),
            Message::ThemeChanged(ThemeEvent::Theme) => {
                self.reload_theme();
                Task::none()
            }
            Message::ThemeChanged(ThemeEvent::Background(p)) => {
                self.wallpaper = Some(image::Handle::from_path(p));
                Task::none()
            }
            Message::Event(Event::Keyboard(iced::keyboard::Event::KeyPressed { key, modifiers, repeat: false, .. })) => {
                if !self.surfaces.overlay_open() {
                    return Task::none();
                }
                match keys::map_key(&key, modifiers) {
                    Some(keys::KeyAction::Escape) => {
                        if self.cards.close_top_modal() { Task::none() } else { self.close_overlay() }
                    }
                    Some(keys::KeyAction::ToggleDashboard) => {
                        self.settings.dashboard_visible = !self.settings.dashboard_visible;
                        self.persist();
                        self.push_visibility();
                        Task::none()
                    }
                    Some(keys::KeyAction::PrivacyPress) => {
                        self.privacy_press();
                        Task::none()
                    }
                    Some(keys::KeyAction::ToggleSectionIndex(i)) => {
                        if let Some((id, _)) = infomarchy_core::settings::SECTION_DEFINITIONS.get(i) {
                            self.apply_settings(SettingsChange::ToggleSection((*id).to_owned()));
                        }
                        Task::none()
                    }
                    Some(keys::KeyAction::ClearFilters) => {
                        self.charts.clear_heat_filters();
                        Task::none()
                    }
                    Some(keys::KeyAction::Refresh) => self.apply_effect(Effect::Refresh),
                    Some(keys::KeyAction::RingNext | keys::KeyAction::RingPrev | keys::KeyAction::FocusSelected) | None => {
                        Task::none()
                    }
                }
            }
            Message::Event(_) | Message::AnimTick => Task::none(),
            Message::ActionDone(r) => {
                if !r.ok {
                    tracing::info!("action: {}", r.message);
                }
                if r.ok && r.navigated { self.close_overlay() } else { Task::none() }
            }
            Message::ToggleSection(id) => {
                self.apply_settings(SettingsChange::ToggleSection(id));
                Task::none()
            }
            Message::TogglePrivacy => {
                self.privacy_press();
                Task::none()
            }
            Message::Cards(m) => {
                let snapshot = Arc::clone(&self.snapshot);
                let settings = self.settings.clone();
                let theme = self.theme.clone();
                let ctx = ViewCtx {
                    snapshot: &snapshot,
                    settings: &settings,
                    theme: &theme,
                    privacy: settings.privacy_mode,
                    keyboard_available: self.surfaces.overlay_open(),
                    now_ms: infomarchy_core::now_ms(),
                    anim: self.anim_epoch,
                    width: 0.0,
                    project_filter: None,
                    selected_pid: self.selected_pid,
                };
                let effect = cards::update(&mut self.cards, m, &ctx);
                self.apply_effect(effect)
            }
            Message::Charts(m) => {
                let snapshot = Arc::clone(&self.snapshot);
                let settings = self.settings.clone();
                let theme = self.theme.clone();
                let ctx = ViewCtx {
                    snapshot: &snapshot,
                    settings: &settings,
                    theme: &theme,
                    privacy: settings.privacy_mode,
                    keyboard_available: self.surfaces.overlay_open(),
                    now_ms: infomarchy_core::now_ms(),
                    anim: self.anim_epoch,
                    width: 0.0,
                    project_filter: None,
                    selected_pid: self.selected_pid,
                };
                let effect = charts::update(&mut self.charts, m, &ctx);
                self.apply_effect(effect)
            }
            _ => Task::none(),
        }
    }

    /// UI_SPEC §6.4: one press turns privacy on; three presses within 2 s turn it off.
    fn privacy_press(&mut self) {
        let now = Instant::now();
        if !self.settings.privacy_mode {
            self.privacy_presses.clear();
            self.apply_settings(SettingsChange::Privacy(true));
            return;
        }
        self.privacy_presses.retain(|t| now.duration_since(*t) < Duration::from_millis(2000));
        self.privacy_presses.push(now);
        if self.privacy_presses.len() as u32 >= infomarchy_core::settings::PRIVACY_UNLOCK_NEEDED {
            self.privacy_presses.clear();
            self.apply_settings(SettingsChange::Privacy(false));
        }
    }

    fn view(&self, id: Id) -> Element<'_, Message> {
        let overlay = self.surfaces.is_overlay(id);
        let visible = self.settings.dashboard_visible;
        let opacity = if visible { self.wallpaper_opacity } else { 1.0 };
        let content: Element<'_, Message> = if visible {
            let desk = responsive(move |size| layout::desk(self, self.ctx(size.width, overlay)));
            match cards::view_modal(&self.cards, self.ctx(0.0, overlay)) {
                Some(modal) => stack![desk, iced::widget::center(modal.map(Message::Cards))].into(),
                None => desk.into(),
            }
        } else {
            iced::widget::space().into()
        };
        wallpaper::view(color(self.theme.background), self.wallpaper.as_ref(), opacity, content)
    }

    fn style(&self, theme: &Theme) -> iced::theme::Style {
        iced::theme::Style { background_color: Color::TRANSPARENT, text_color: theme.palette().text }
    }

    fn theme(&self, _id: Id) -> Option<Theme> {
        Some(self.iced_theme.clone())
    }

    fn subscription(&self) -> Subscription<Message> {
        let mut subs = vec![
            Subscription::run(bridge::snapshot_stream),
            Subscription::run(bridge::ipc_stream),
            Subscription::run(bridge::theme_stream),
            iced::event::listen().map(Message::Event),
        ];
        if self.animating() {
            subs.push(iced::time::every(Duration::from_millis(33)).map(|_| Message::AnimTick));
        }
        Subscription::batch(subs)
    }

    /// True while anything animates (busy dots, glows, fades, tweens).
    /// ui-shell: track tweens; keep false when idle for ≈0 % CPU.
    fn animating(&self) -> bool {
        self.settings.dashboard_visible && self.snapshot.ai.sessions.iter().any(|s| s.busy)
    }
}

/// Move `id` by `delta` within `order` (adjacent slot; enabled-skip is ui-shell's job).
fn move_in(order: &mut [String], id: &str, delta: i32) {
    let Some(from) = order.iter().position(|x| x == id) else { return };
    let to = (from as i64 + i64::from(delta)).clamp(0, order.len() as i64 - 1) as usize;
    order.swap(from, to);
}
