//! # Shell — owned by the **ui-shell** worker.
//!
//! `iced_layershell` daemon host: multi-monitor desk (`Layer::Background` or
//! `--layer bottom`) + on-demand fullscreen `Overlay` (`Layer::Overlay`,
//! exclusive keyboard on the focused monitor), live Omarchy dark theme engine,
//! static wallpaper with 300 ms fade + pre-scaled RGBA cache, keyboard
//! shortcuts, settings persistence, notification claim/dispatch, IPC handling,
//! and demand-driven 30 fps animation clock (~0 % idle CPU).

pub mod bridge;
pub mod keys;
pub mod layout;
pub mod strip;
pub mod style;
pub mod surfaces;
pub mod wallpaper;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use chrono::Timelike;
use iced::event;
use iced::widget::{center, container, image, mouse_area, responsive, stack};
use iced::window::{self, Id};
use iced::{Color, Element, Event, Length, Subscription, Task, Theme};
use iced_layershell::build_pattern::daemon;
use iced_layershell::reexport::{Anchor, KeyboardInteractivity, Layer};
use iced_layershell::settings::{LayerShellSettings, Settings, StartMode};
use iced_layershell::to_layer_message;
use infomarchy_actions::settings_store::SettingsStore;
use infomarchy_actions::theme_watch::ThemeEvent;
use infomarchy_core::ipc::{IpcCommand, IpcResponse, Toggle};
use infomarchy_core::settings::{EXTENSION_SECTIONS, SECTION_DEFINITIONS};
use infomarchy_core::{paths, ActionRequest, ActionResult, DashboardSettings, OmarchyTheme, Snapshot};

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
        Self {
            layer: DeskLayer::Background,
            namespace: "omarchy-background".into(),
            wallpaper_opacity: 0.32,
        }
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
    let fonts = style::load_system_mono_fonts();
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
            fonts,
            default_font: crate::widgets::MONO,
            antialiasing: true,
            ..Default::default()
        })
        .run()
}

/// Filter iced runtime events so we only wake `App::update` on keyboard
/// presses and window lifecycle/resize events (zero wakeups on idle mouse moves).
fn filter_event(event: Event, status: event::Status, id: Id) -> Option<Message> {
    match event {
        Event::Keyboard(iced::keyboard::Event::KeyPressed { key, modifiers, repeat: false, .. }) => {
            Some(Message::KeyPressed { id, key, modifiers, captured: status == event::Status::Captured })
        }
        Event::Window(window::Event::Opened { size, .. } | window::Event::Resized(size)) => {
            Some(Message::SurfaceResized { id, width: size.width, height: size.height })
        }
        Event::Window(window::Event::Closed) => Some(Message::SurfaceClosed(id)),
        _ => None,
    }
}

/// Two-tier animation cadence so idle/ambient pulses don't burn CPU (`P1 #4`):
/// * `None`: zero timer subscription (~0 % idle CPU).
/// * `Slow` (125 ms / 8 fps): gentle ambient busy-dot pulses, breathing glows,
///   and confirm/preview/privacy countdowns.
/// * `Fast` (33 ms / 30 fps): short 300 ms wallpaper opacity fades only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnimationCadence {
    None,
    Slow,
    Fast,
}

/// True only for known built-in (`SECTION_DEFINITIONS`) or extension
/// (`EXTENSION_SECTIONS`) section IDs (`P2 #3`).
pub fn is_valid_section_id(id: &str) -> bool {
    SECTION_DEFINITIONS.iter().any(|(s, _)| *s == id)
        || EXTENSION_SECTIONS.iter().any(|(s, _, _)| *s == id)
}

#[to_layer_message(multi)]
#[derive(Debug, Clone)]
pub enum Message {
    Snapshot(Arc<Snapshot>),
    Ipc(IpcTicket),
    ThemeChanged(ThemeEvent),
    KeyPressed {
        id: Id,
        key: iced::keyboard::Key,
        modifiers: iced::keyboard::Modifiers,
        captured: bool,
    },
    SurfaceResized {
        id: Id,
        width: f32,
        height: f32,
    },
    SurfaceClosed(Id),
    AnimTick,
    ActionDone(ActionResult),
    PreviewCaptured {
        address: String,
        result: ActionResult,
    },
    ToggleSection(String),
    TogglePrivacy,
    ClearProjectFilter,
    ReorderRight {
        id: String,
        delta: i32,
    },
    ReorderOps {
        id: String,
        delta: i32,
    },
    OpenAbout,
    CloseAbout,
    OpenAboutUrl(&'static str),
    BackdropClick,
    DismissModal,
    EmptyDeskBgSwitch,
    RoundingLoaded(Option<i64>),
    MonitorsLoaded(surfaces::MonitorSnapshot),
    OverlayMonitorsReady(surfaces::MonitorSnapshot),
    DisplayPowerPoll,
    HymissionPoll,
    HymissionLoaded(Option<HashMap<String, f32>>),
    ForceExit,
    WallpaperDecoded {
        path: PathBuf,
        width: u32,
        height: u32,
        handle: Option<image::Handle>,
    },
    Cards(cards::Msg),
    Charts(charts::Msg),
}

pub struct App {
    pub opts: UiOptions,
    pub snapshot: Arc<Snapshot>,
    pub settings: DashboardSettings,
    pub store: SettingsStore,
    pub settings_mtime: Option<SystemTime>,
    pub theme: OmarchyTheme,
    pub iced_theme: Theme,
    pub wallpaper_cache: wallpaper::WallpaperCache,
    pub wallpaper_fade: wallpaper::WallpaperFade,
    pub wallpaper_opacity: f32,
    pub surfaces: surfaces::Surfaces,
    pub overlay_opening: bool,
    pub quitting: bool,
    pub hymission_active: bool,
    pub cards: cards::State,
    pub charts: charts::State,
    pub anim_epoch: Instant,
    pub anim_now: Instant,
    pub project_filter: Option<String>,
    pub selected_pid: Option<i32>,
    pub privacy_unlock: keys::PrivacyUnlockTracker,
    pub about_open: bool,
    pub demo: bool,
}

impl App {
    fn boot(opts: UiOptions) -> (Self, Task<Message>) {
        let store = SettingsStore::default();
        let settings = store.load();
        let settings_mtime = std::fs::metadata(&store.path).and_then(|m| m.modified()).ok();
        let theme = OmarchyTheme::load(&paths::omarchy_current(), Some(&paths::omarchy_user_shell_toml()))
            .unwrap_or_default();
        let bg_path = infomarchy_actions::theme_watch::current_background();
        let initial_opacity = if settings.dashboard_visible { opts.wallpaper_opacity } else { 1.0 };
        let now = Instant::now();
        let app = Self {
            wallpaper_opacity: opts.wallpaper_opacity,
            opts,
            snapshot: bridge::current_snapshot(),
            settings,
            store,
            settings_mtime,
            iced_theme: style::iced_theme(&theme),
            theme,
            wallpaper_cache: wallpaper::WallpaperCache::new(bg_path),
            wallpaper_fade: wallpaper::WallpaperFade::settled(initial_opacity),
            surfaces: surfaces::Surfaces::default(),
            overlay_opening: false,
            quitting: false,
            hymission_active: false,
            cards: cards::State::default(),
            charts: charts::State::default(),
            anim_epoch: now,
            anim_now: now,
            project_filter: None,
            selected_pid: None,
            privacy_unlock: keys::PrivacyUnlockTracker::default(),
            about_open: false,
            demo: paths::demo_marker().exists(),
        };
        app.push_visibility();
        let startup = Task::batch([
            Task::perform(fetch_hypr_rounding(), Message::RoundingLoaded),
            Task::perform(surfaces::query_monitor_snapshot(), Message::MonitorsLoaded),
            Task::perform(surfaces::query_hymission_stage(), Message::HymissionLoaded),
        ]);
        (app, startup)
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
        let overlay_open = self.surfaces.overlay_open() || self.overlay_opening;
        // When all displays are DPMS-off or session-locked (and no overlay is open),
        // tell the collector the desk isn't visible so it slows to 16 s / pauses.
        let effective_visible = self.settings.dashboard_visible && (!self.surfaces.display_suspended() || overlay_open);
        bridge::control(CollectorControl::Visibility {
            dashboard_visible: effective_visible,
            overlay_open,
            alerts_enabled: self.settings.notifications_enabled,
        });
    }

    fn persist(&mut self) {
        match self.store.save(&self.settings) {
            Ok(()) => {
                self.settings_mtime = std::fs::metadata(&self.store.path).and_then(|m| m.modified()).ok();
            }
            Err(e) => tracing::warn!("saving dashboard.json failed: {e}"),
        }
    }

    /// Re-read `dashboard.json` if an external writer (e.g. another process or
    /// manual edit) modified it since our last save (UI_SPEC §7).
    fn sync_external_settings(&mut self) {
        let Ok(mtime) = std::fs::metadata(&self.store.path).and_then(|m| m.modified()) else {
            return;
        };
        if self.settings_mtime == Some(mtime) {
            return;
        }
        self.settings_mtime = Some(mtime);
        let loaded = self.store.load();
        if loaded != self.settings {
            let vis_changed = loaded.dashboard_visible != self.settings.dashboard_visible;
            let privacy_turned_on = !self.settings.privacy_mode && loaded.privacy_mode;
            self.settings = loaded;
            if privacy_turned_on {
                self.on_privacy_enabled();
            }
            if vis_changed {
                self.retarget_wallpaper_fade();
            }
            self.push_visibility();
        }
    }

    fn retarget_wallpaper_fade(&mut self) {
        let now = Instant::now();
        self.anim_now = now;
        let target = if self.settings.dashboard_visible { self.wallpaper_opacity } else { 1.0 };
        self.wallpaper_fade.set_target(target, now);
    }

    /// Clear any cached hover/preview text that could leak unmasked messages or
    /// thumbnails when privacy mode turns on (via hotkey, strip click, IPC, or
    /// external `dashboard.json` reload).
    fn on_privacy_enabled(&mut self) {
        let now_ms = infomarchy_core::now_ms();
        self.cards.swarm.clear_hover();
        self.cards.sessions.hovered = None;
        self.cards.sessions.hovered_key = None;
        self.cards.sessions.hovered_provider_toggle = None;
        self.cards.sessions.hovered_member = None;
        self.cards.preview.set_hover(None, now_ms, true);
        self.cards.sync_snapshot(&self.snapshot, true, now_ms);
        self.charts.invalidate();
    }

    fn set_dashboard_visible(&mut self, visible: bool) {
        if self.settings.dashboard_visible == visible {
            return;
        }
        self.settings.dashboard_visible = visible;
        self.retarget_wallpaper_fade();
        self.persist();
        self.push_visibility();
        if visible {
            bridge::control(CollectorControl::Refresh);
        }
    }

    fn apply_settings(&mut self, change: SettingsChange) {
        match change {
            SettingsChange::ToggleSection(id) => {
                if !is_valid_section_id(&id) {
                    return;
                }
                let on = self.settings.section_enabled(&id);
                self.settings.sections.insert(id, !on);
            }
            SettingsChange::SetSection(id, v) => {
                if !is_valid_section_id(&id) {
                    return;
                }
                self.settings.sections.insert(id, v);
            }
            SettingsChange::MuteAttention { key, until } => match until {
                Some(u) => {
                    self.settings.attention_muted.insert(key, u);
                }
                None => {
                    self.settings.attention_muted.shift_remove(&key);
                }
            },
            SettingsChange::PinPrompt { key, pinned } => {
                if pinned {
                    self.settings.pinned_prompts.insert(key, true);
                } else {
                    self.settings.pinned_prompts.shift_remove(&key);
                }
            }
            SettingsChange::MarkChangesSeen { repo, fingerprint } => {
                self.settings.seen_changes.shift_remove(&repo);
                self.settings.seen_changes.insert(repo, fingerprint);
            }
            SettingsChange::SessionGroupCollapsed { id, collapsed } => {
                self.settings.session_groups.insert(id, collapsed);
            }
            SettingsChange::MoveRight { id, delta } => {
                let sections = &self.settings.sections;
                if !layout::move_enabled(&mut self.settings.right_order, &id, delta, |k| {
                    sections.get(k).copied().unwrap_or(true)
                }) {
                    return;
                }
            }
            SettingsChange::MoveOps { id, delta } => {
                let sections = &self.settings.sections;
                if !layout::move_enabled(&mut self.settings.ops_order, &id, delta, |k| {
                    sections.get(k).copied().unwrap_or(true)
                }) {
                    return;
                }
            }
            SettingsChange::SelectOllamaModel(m) => self.settings.selected_ollama_model = m,
            SettingsChange::NotificationProvider { provider, enabled } => {
                self.settings.notification_providers.insert(provider, enabled);
            }
            SettingsChange::NotificationsEnabled(v) => self.settings.notifications_enabled = v,
            SettingsChange::QuietHoursEnabled(v) => self.settings.quiet_hours_enabled = v,
            SettingsChange::HideQuietSessions(v) => self.settings.hide_quiet_sessions = v,
            SettingsChange::SessionQuietMinutes(v) => self.settings.session_quiet_minutes = v.min(10080),
            SettingsChange::Privacy(v) => {
                self.privacy_unlock.reset();
                self.settings.privacy_mode = v;
                if v {
                    self.on_privacy_enabled();
                } else {
                    self.cards.sync_snapshot(&self.snapshot, false, infomarchy_core::now_ms());
                    self.charts.invalidate();
                }
            }
        }
        self.persist();
        self.push_visibility();
    }

    fn apply_effect(&mut self, effect: Effect) -> Task<Message> {
        match effect {
            Effect::None => Task::none(),
            Effect::Action(req) => match req {
                ActionRequest::CaptureWindowPreview { address } => {
                    let addr_for_msg = address.clone();
                    Task::perform(
                        infomarchy_actions::execute(ActionRequest::CaptureWindowPreview { address }),
                        move |result| Message::PreviewCaptured { address: addr_for_msg, result },
                    )
                }
                other => Task::perform(infomarchy_actions::execute(other), Message::ActionDone),
            },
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

    fn sync_activity_filter(&mut self) {
        let (cell, provider) = self.charts.activity_filter();
        self.cards.set_activity_filter(cell, provider.map(str::to_owned));
    }

    fn schedule_wallpaper_decodes(&mut self) -> Task<Message> {
        let sizes = self.surfaces.unique_sizes();
        let jobs = self.wallpaper_cache.pending_decodes(&sizes);
        if jobs.is_empty() {
            return Task::none();
        }
        Task::batch(jobs.into_iter().map(|(path, width, height)| {
            Task::perform(decode_wallpaper_cover(path.clone(), width, height), move |handle| {
                Message::WallpaperDecoded { path, width, height, handle }
            })
        }))
    }

    fn open_overlay(&mut self) -> Task<Message> {
        if self.surfaces.overlay_open() || self.overlay_opening {
            return Task::none();
        }
        self.overlay_opening = true;
        self.selected_pid = None;
        self.demo = paths::demo_marker().exists();
        let bg_task = self.reload_background();
        self.push_visibility();
        bridge::control(CollectorControl::Refresh);
        // P1 #8: refresh Hyprland monitors FIRST so Exclusive keyboard focus
        // lands on the currently focused output (including after focus change or hotplug).
        Task::batch([
            bg_task,
            Task::perform(surfaces::query_monitor_snapshot(), Message::OverlayMonitorsReady),
        ])
    }

    fn finish_open_overlay(&mut self, snap: surfaces::MonitorSnapshot) -> Task<Message> {
        if !self.overlay_opening {
            return Task::none();
        }
        self.overlay_opening = false;
        self.surfaces.apply_monitor_snapshot(snap);
        let specs = self.surfaces.build_overlay_specs();
        let mut tasks = Vec::with_capacity(specs.len());
        for settings in specs {
            let id = Id::unique();
            self.surfaces.overlays.insert(id);
            tasks.push(Task::done(Message::NewLayerShell { settings, id }));
        }
        self.push_visibility();
        Task::batch(tasks)
    }

    fn close_overlay(&mut self) -> Task<Message> {
        self.overlay_opening = false;
        self.about_open = false;
        self.selected_pid = None;
        let ids: Vec<Id> = self.surfaces.overlays.drain().collect();
        for id in &ids {
            self.surfaces.sizes.remove(id);
        }
        self.push_visibility();
        Task::batch(ids.into_iter().map(|id| Task::done(Message::RemoveWindow(id))).collect::<Vec<_>>())
    }

    /// Explicitly close every layer surface before exiting so Hyprland doesn't
    /// retain a stranded fade-out layer on asleep outputs (`#51` DP-2 finding).
    fn initiate_quit(&mut self) -> Task<Message> {
        bridge::control(CollectorControl::Shutdown);
        self.quitting = true;
        self.overlay_opening = false;
        let ids = self.surfaces.all_window_ids();
        if ids.is_empty() {
            return iced::exit();
        }
        let mut tasks: Vec<Task<Message>> = ids
            .into_iter()
            .map(|id| Task::done(Message::RemoveWindow(id)))
            .collect();
        tasks.push(Task::perform(
            async { tokio::time::sleep(Duration::from_millis(150)).await },
            |()| Message::ForceExit,
        ));
        Task::batch(tasks)
    }

    /// Dispatch desktop notifications for newly eligible events (`Infomarchy.qml`
    /// `dispatchNotifications` + `InfoSettings.claimNotificationEvent` parity).
    fn dispatch_notifications(&mut self) -> Task<Message> {
        if self.demo || !self.settings.notifications_enabled || self.snapshot.ai.events.is_empty() {
            return Task::none();
        }
        let now_ms = if self.snapshot.ts > 0 { self.snapshot.ts } else { infomarchy_core::now_ms() };
        let local_hour = chrono::Local::now().hour() as u8;
        let events = self.snapshot.ai.events.clone();
        let to_send = claim_deliverable_notifications(&events, &mut self.settings, now_ms, local_hour);
        if to_send.is_empty() {
            return Task::none();
        }
        self.persist();
        Task::batch(to_send.into_iter().map(|ev| {
            let req = ActionRequest::Notify {
                title: ev.title,
                body: ev.body,
                urgency: ev.urgency,
            };
            Task::perform(infomarchy_actions::execute(req), Message::ActionDone)
        }))
    }

    fn handle_ipc_command(&mut self, cmd: IpcCommand) -> (IpcResponse, Task<Message>) {
        let mut task = Task::none();
        let resp = match cmd {
            IpcCommand::Ping => IpcResponse::ok(),
            IpcCommand::Overlay { op } => {
                let currently_open = self.surfaces.overlay_open() || self.overlay_opening;
                let open = op.apply(currently_open);
                if op != Toggle::Get {
                    task = if open { self.open_overlay() } else { self.close_overlay() };
                }
                IpcResponse::with_data(open.into())
            }
            IpcCommand::Dashboard { op } => {
                let v = op.apply(self.settings.dashboard_visible);
                if op != Toggle::Get {
                    self.set_dashboard_visible(v);
                }
                IpcResponse::with_data(v.into())
            }
            IpcCommand::Privacy { op } => {
                match op {
                    Toggle::Get => {}
                    Toggle::Set(v) => self.apply_settings(SettingsChange::Privacy(v)),
                    Toggle::Toggle => self.privacy_press(),
                }
                IpcResponse::with_data(self.settings.privacy_mode.into())
            }
            IpcCommand::Section { id, op } => {
                if !is_valid_section_id(&id) {
                    IpcResponse::err(format!("unknown section: {id}"))
                } else {
                    let v = op.apply(self.settings.section_enabled(&id));
                    if op != Toggle::Get {
                        self.apply_settings(SettingsChange::SetSection(id, v));
                    }
                    IpcResponse::with_data(v.into())
                }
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
                    let trimmed = v.trim();
                    let norm = infomarchy_core::settings::normalize_ollama_host(trimmed);
                    if trimmed.is_empty() || !norm.is_empty() {
                        self.settings.ollama_host = norm;
                        self.persist();
                    }
                }
                IpcResponse::with_data(self.settings.ollama_host.clone().into())
            }
            IpcCommand::Refresh => {
                bridge::control(CollectorControl::Refresh);
                IpcResponse::ok()
            }
            IpcCommand::Demo { op } => {
                let next = op.apply(self.demo);
                if op != Toggle::Get {
                    self.demo = next;
                    publish_demo_marker(next);
                    bridge::control(CollectorControl::Demo(next));
                }
                IpcResponse::with_data(self.demo.into())
            }
            IpcCommand::ThemeReload => {
                let t1 = self.reload_theme();
                let t2 = self.reload_background();
                task = Task::batch([t1, t2]);
                IpcResponse::ok()
            }
            IpcCommand::WallpaperOpacity { value } => {
                let clamped = if value.is_finite() { value.clamp(0.0, 1.0) } else { self.wallpaper_opacity };
                self.opts.wallpaper_opacity = clamped;
                self.wallpaper_opacity = clamped;
                self.retarget_wallpaper_fade();
                IpcResponse::with_data(serde_json::json!(clamped))
            }
            IpcCommand::BackgroundRefresh => {
                task = self.reload_background();
                IpcResponse::ok()
            }
            IpcCommand::BackgroundSet { path } => {
                let p = PathBuf::from(path.trim());
                if !p.as_os_str().is_empty() && self.wallpaper_cache.set_path(Some(p)) {
                    task = self.schedule_wallpaper_decodes();
                }
                IpcResponse::ok()
            }
            IpcCommand::BackgroundSelector => {
                task = self.apply_effect(Effect::Action(ActionRequest::WallpaperSelector));
                IpcResponse::ok()
            }
            IpcCommand::Snapshot => IpcResponse::with_data(serde_json::to_value(&*self.snapshot).unwrap_or_default()),
            IpcCommand::SessionsSnapshot => IpcResponse::with_data(serde_json::json!({
                "ts": self.snapshot.ts,
                "sessions": self.snapshot.ai.sessions,
                "visibleSessions": cards::quiet::partition(
                    &self.snapshot.ai.sessions,
                    &self.settings,
                    infomarchy_core::now_ms(),
                ).0,
                "swarms": self.snapshot.ai.swarms,
                "quietMinutes": self.settings.session_quiet_minutes,
                "upstairs": self.snapshot.upstairs,
            })),
            IpcCommand::Geometry => IpcResponse::with_data(self.geometry_report()),
            IpcCommand::Action { request } => {
                task = self.apply_effect(Effect::Action(request));
                IpcResponse::ok()
            }
            IpcCommand::Quit => {
                task = self.initiate_quit();
                IpcResponse::ok()
            }
        };
        (resp, task)
    }

    fn handle_ipc(&mut self, t: IpcTicket) -> Task<Message> {
        let (resp, task) = self.handle_ipc_command(t.command.clone());
        t.reply(resp);
        task
    }

    fn geometry_report(&self) -> serde_json::Value {
        let gap = (infomarchy_core::theme::spacing::LG * self.theme.spacing_scale * self.theme.font_scale).round();
        let pad = (infomarchy_core::theme::spacing::XL * self.theme.spacing_scale * self.theme.font_scale).round();
        let sizes: Vec<(u32, u32)> = self.surfaces.sizes.values().copied().collect();
        let primary_size = surfaces::select_primary_size(&sizes);
        let g = layout::compute_geometry(
            primary_size.0 as f32,
            primary_size.1 as f32,
            gap,
            self.theme.font_scale,
            0.0,
            &self.settings,
        );
        serde_json::json!({
            "view": g.view_width,
            "height": g.view_height,
            "gap": gap,
            "pad": pad,
            "fontScale": self.theme.font_scale,
            "rightColumnWidth": g.right_width,
            "leftColumn": g.left_width,
            "heatmaps": { "columns": g.heat_columns },
            "stackedNarrow": g.stacked_narrow,
            "overlays": self.surfaces.overlays.len(),
            "surfaces": self.surfaces.sizes.len(),
        })
    }

    fn reload_theme(&mut self) -> Task<Message> {
        if let Ok(mut t) = OmarchyTheme::load(&paths::omarchy_current(), Some(&paths::omarchy_user_shell_toml())) {
            t.radius = self.theme.radius;
            self.iced_theme = style::iced_theme(&t);
            self.theme = t;
            self.charts.invalidate();
        }
        Task::perform(fetch_hypr_rounding(), Message::RoundingLoaded)
    }

    fn reload_background(&mut self) -> Task<Message> {
        let path = infomarchy_actions::theme_watch::current_background();
        if self.wallpaper_cache.set_path(path) {
            self.schedule_wallpaper_decodes()
        } else {
            Task::none()
        }
    }

    fn visible_session_pids(&self) -> Vec<i32> {
        let filtered: Vec<_> = self
            .snapshot
            .ai
            .sessions
            .iter()
            .filter(|s| layout::project_matches(layout::session_project_key(s), self.project_filter.as_deref()))
            .cloned()
            .collect();
        let (vis, _) = cards::quiet::partition(&filtered, &self.settings, infomarchy_core::now_ms());
        vis.into_iter().map(|s| s.pid).collect()
    }

    fn focus_selected_session(&mut self) -> Task<Message> {
        let Some(pid) = self.selected_pid else {
            return Task::none();
        };
        let Some(sess) = self.snapshot.ai.sessions.iter().find(|s| s.pid == pid) else {
            return Task::none();
        };
        let req = if let Some(w) = &sess.window
            && !w.address.is_empty()
        {
            ActionRequest::FocusWindow { address: w.address.clone() }
        } else {
            ActionRequest::FocusSession {
                provider: sess.provider.clone(),
                pid: sess.pid,
                started_at: sess.started_at,
            }
        };
        self.apply_effect(Effect::Action(req))
    }

    fn handle_key(&mut self, action: keys::KeyAction, captured: bool) -> Task<Message> {
        if captured && !action.overrides_text_input() {
            return Task::none();
        }
        match action {
            keys::KeyAction::Escape => {
                if self.about_open {
                    self.about_open = false;
                    Task::none()
                } else if self.cards.close_top_modal() {
                    Task::none()
                } else {
                    self.close_overlay()
                }
            }
            keys::KeyAction::ToggleDashboard => {
                self.set_dashboard_visible(!self.settings.dashboard_visible);
                Task::none()
            }
            keys::KeyAction::PrivacyPress => {
                self.privacy_press();
                Task::none()
            }
            keys::KeyAction::ToggleSectionIndex(i) => {
                if let Some((id, _)) = infomarchy_core::settings::SECTION_DEFINITIONS.get(i) {
                    self.apply_settings(SettingsChange::ToggleSection((*id).to_owned()));
                }
                Task::none()
            }
            keys::KeyAction::RingNext => {
                let pids = self.visible_session_pids();
                self.selected_pid = keys::step_ring(&pids, self.selected_pid, 1);
                Task::none()
            }
            keys::KeyAction::RingPrev => {
                let pids = self.visible_session_pids();
                self.selected_pid = keys::step_ring(&pids, self.selected_pid, -1);
                Task::none()
            }
            keys::KeyAction::FocusSelected => self.focus_selected_session(),
            keys::KeyAction::ClearFilters => {
                self.charts.clear_heat_filters();
                self.sync_activity_filter();
                Task::none()
            }
            keys::KeyAction::Refresh => self.apply_effect(Effect::Refresh),
        }
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Snapshot(s) => {
                self.snapshot = s;
                // Avoid forcing GPU canvas redraws while displays are asleep/locked & no overlay open.
                if !self.surfaces.display_suspended() || self.surfaces.overlay_open() {
                    self.charts.invalidate();
                }
                self.sync_external_settings();
                self.cards.sync_snapshot(
                    &self.snapshot,
                    self.settings.privacy_mode,
                    infomarchy_core::now_ms(),
                );
                let notify_task = self.dispatch_notifications();
                let mon_task = Task::perform(surfaces::query_monitor_snapshot(), Message::MonitorsLoaded);
                Task::batch([notify_task, mon_task])
            }
            Message::Ipc(t) => self.handle_ipc(t),
            Message::ThemeChanged(ThemeEvent::Theme) => self.reload_theme(),
            Message::ThemeChanged(ThemeEvent::Background(p)) => {
                if self.wallpaper_cache.set_path(Some(p)) {
                    self.schedule_wallpaper_decodes()
                } else {
                    Task::none()
                }
            }
            Message::KeyPressed { key, modifiers, captured, .. } => {
                if !self.surfaces.overlay_open() {
                    return Task::none();
                }
                match keys::map_key(&key, modifiers) {
                    Some(action) => self.handle_key(action, captured),
                    None => Task::none(),
                }
            }
            Message::SurfaceResized { id, width, height } => {
                self.surfaces.record_size(id, width, height);
                self.schedule_wallpaper_decodes()
            }
            Message::SurfaceClosed(id) => {
                self.surfaces.remove_window(id);
                if self.quitting && self.surfaces.all_window_ids().is_empty() {
                    return iced::exit();
                }
                if !self.surfaces.overlay_open() {
                    self.push_visibility();
                }
                Task::none()
            }
            Message::ForceExit => {
                if self.quitting { iced::exit() } else { Task::none() }
            }
            Message::AnimTick => {
                let now = Instant::now();
                self.anim_now = now;
                self.privacy_unlock.expire(now);
                if let Some(req) = self
                    .cards
                    .preview
                    .poll_capture(infomarchy_core::now_ms(), self.settings.privacy_mode)
                {
                    return self.apply_effect(Effect::Action(req));
                }
                Task::none()
            }
            Message::ActionDone(r) => {
                self.charts.on_action_done(&r);
                if !r.ok {
                    tracing::info!("action: {}", r.message);
                }
                if r.ok && r.navigated {
                    self.close_overlay()
                } else {
                    Task::none()
                }
            }
            Message::PreviewCaptured { address, result } => {
                let path = if result.ok {
                    result
                        .data
                        .as_ref()
                        .and_then(|d| d.get("path").and_then(|p| p.as_str()).or_else(|| d.as_str()))
                        .map(str::to_owned)
                        .or_else(|| (!result.message.is_empty() && result.message.starts_with('/')).then(|| result.message.clone()))
                } else {
                    None
                };
                let ctx_snap = Arc::clone(&self.snapshot);
                let ctx_settings = self.settings.clone();
                let ctx_theme = self.theme.clone();
                let pf = self.project_filter.clone();
                let ctx = ViewCtx {
                    snapshot: &ctx_snap,
                    settings: &ctx_settings,
                    theme: &ctx_theme,
                    privacy: ctx_settings.privacy_mode,
                    keyboard_available: self.surfaces.overlay_open(),
                    now_ms: infomarchy_core::now_ms(),
                    anim: self.anim_epoch,
                    width: 0.0,
                    project_filter: pf.as_deref(),
                    selected_pid: self.selected_pid,
                };
                let eff = cards::update(
                    &mut self.cards,
                    cards::Msg::Preview(cards::preview::Msg::Captured { address, path }),
                    &ctx,
                );
                self.apply_effect(eff)
            }
            Message::ToggleSection(id) => {
                self.apply_settings(SettingsChange::ToggleSection(id));
                Task::none()
            }
            Message::TogglePrivacy => {
                self.privacy_press();
                Task::none()
            }
            Message::ClearProjectFilter => {
                self.project_filter = None;
                Task::none()
            }
            Message::ReorderRight { id, delta } => {
                self.apply_settings(SettingsChange::MoveRight { id, delta });
                Task::none()
            }
            Message::ReorderOps { id, delta } => {
                self.apply_settings(SettingsChange::MoveOps { id, delta });
                Task::none()
            }
            Message::OpenAbout => {
                self.about_open = true;
                Task::none()
            }
            Message::CloseAbout => {
                self.about_open = false;
                Task::none()
            }
            Message::OpenAboutUrl(url) => {
                if url == strip::REPO_URL || url == strip::AUTHOR_URL {
                    self.apply_effect(Effect::Action(ActionRequest::OpenUrl { url: url.to_owned() }))
                } else {
                    Task::none()
                }
            }
            Message::DismissModal => {
                if self.about_open {
                    self.about_open = false;
                } else {
                    self.cards.close_top_modal();
                }
                Task::none()
            }
            Message::BackdropClick => {
                if self.about_open {
                    self.about_open = false;
                    Task::none()
                } else if self.cards.close_top_modal() {
                    Task::none()
                } else {
                    self.close_overlay()
                }
            }
            Message::EmptyDeskBgSwitch => {
                self.apply_effect(Effect::Action(ActionRequest::WallpaperSelector))
            }
            Message::RoundingLoaded(opt) => {
                if let Some(r) = opt
                    && r >= 0
                {
                    let next = r as f32;
                    if (self.theme.radius - next).abs() > 0.01 {
                        self.theme.radius = next;
                        self.charts.invalidate();
                    }
                }
                Task::none()
            }
            Message::MonitorsLoaded(snap) => {
                let was_suspended = self.surfaces.display_suspended();
                self.surfaces.apply_monitor_snapshot(snap);
                let now_suspended = self.surfaces.display_suspended();
                if was_suspended != now_suspended {
                    self.push_visibility();
                    if !now_suspended {
                        self.charts.invalidate();
                        bridge::control(CollectorControl::Refresh);
                    }
                }
                Task::none()
            }
            Message::OverlayMonitorsReady(snap) => self.finish_open_overlay(snap),
            Message::DisplayPowerPoll => {
                Task::perform(surfaces::query_monitor_snapshot(), Message::MonitorsLoaded)
            }
            Message::HymissionPoll => {
                Task::perform(surfaces::query_hymission_stage(), Message::HymissionLoaded)
            }
            Message::HymissionLoaded(res) => {
                match res {
                    Some(map) => {
                        self.hymission_active = true;
                        self.surfaces.stage_reservations = map;
                    }
                    None => {
                        self.hymission_active = false;
                        self.surfaces.stage_reservations.clear();
                    }
                }
                Task::none()
            }
            Message::WallpaperDecoded { path, width, height, handle } => {
                match handle {
                    Some(h) => self.wallpaper_cache.insert_scaled(&path, width, height, h),
                    None => self.wallpaper_cache.mark_failed(&path, width, height),
                }
                Task::none()
            }
            Message::Cards(m) => {
                let snapshot = Arc::clone(&self.snapshot);
                let settings = self.settings.clone();
                let theme = self.theme.clone();
                let project_filter = self.project_filter.clone();
                let ctx = ViewCtx {
                    snapshot: &snapshot,
                    settings: &settings,
                    theme: &theme,
                    privacy: settings.privacy_mode,
                    keyboard_available: self.surfaces.overlay_open(),
                    now_ms: infomarchy_core::now_ms(),
                    anim: self.anim_epoch,
                    width: 0.0,
                    project_filter: project_filter.as_deref(),
                    selected_pid: self.selected_pid,
                };
                let effect = cards::update(&mut self.cards, m, &ctx);
                self.apply_effect(effect)
            }
            Message::Charts(m) => {
                let snapshot = Arc::clone(&self.snapshot);
                let settings = self.settings.clone();
                let theme = self.theme.clone();
                let project_filter = self.project_filter.clone();
                let ctx = ViewCtx {
                    snapshot: &snapshot,
                    settings: &settings,
                    theme: &theme,
                    privacy: settings.privacy_mode,
                    keyboard_available: self.surfaces.overlay_open(),
                    now_ms: infomarchy_core::now_ms(),
                    anim: self.anim_epoch,
                    width: 0.0,
                    project_filter: project_filter.as_deref(),
                    selected_pid: self.selected_pid,
                };
                let effect = charts::update(&mut self.charts, m, &ctx);
                self.sync_activity_filter();
                self.apply_effect(effect)
            }
            _ => Task::none(),
        }
    }

    /// UI_SPEC §6.4: one press turns privacy on; three presses within 2 s turn it off.
    fn privacy_press(&mut self) {
        let now = Instant::now();
        self.anim_now = now;
        let next = self.privacy_unlock.press(self.settings.privacy_mode, now);
        if next != self.settings.privacy_mode {
            self.settings.privacy_mode = next;
            if next {
                self.on_privacy_enabled();
            } else {
                self.cards.sync_snapshot(&self.snapshot, false, infomarchy_core::now_ms());
                self.charts.invalidate();
            }
            self.persist();
            self.push_visibility();
        }
    }

    fn view(&self, id: Id) -> Element<'_, Message> {
        let overlay = self.surfaces.is_overlay(id);
        let visible = self.settings.dashboard_visible;
        let opacity = self.wallpaper_fade.opacity_at(self.anim_now);
        let stage_res = self.surfaces.stage_reservation_for(id, overlay);
        let wp_handle = self.wallpaper_cache.handle_for(self.surfaces.size_of(id));

        let content: Element<'_, Message> = if visible {
            let desk = responsive(move |size| {
                let ctx = self.ctx(size.width, overlay);
                let base = layout::desk(self, ctx, size.height, stage_res);

                // Modal stack (no scrim, UI_SPEC §3 & §8): click outside modal dismisses
                // ONLY the modal first via a transparent click catcher underneath it.
                let modal_el: Option<Element<'_, Message>> = if self.about_open {
                    Some(strip::about_modal(ctx, strip::APP_VERSION))
                } else {
                    cards::view_modal(&self.cards, ctx).map(|e| e.map(Message::Cards))
                };

                match modal_el {
                    Some(modal) => {
                        let dismiss_catcher = mouse_area(
                            container(iced::widget::space()).width(Length::Fill).height(Length::Fill),
                        )
                        .on_press(Message::DismissModal);
                        stack![base, dismiss_catcher, center(crate::widgets::swallow_clicks(modal))].into()
                    }
                    None => base,
                }
            });
            desk.into()
        } else {
            iced::widget::space().width(Length::Fill).height(Length::Fill).into()
        };

        wallpaper::view(color(self.theme.background), wp_handle, opacity, overlay, content)
    }

    fn style(&self, theme: &Theme) -> iced::theme::Style {
        iced::theme::Style {
            background_color: Color::TRANSPARENT,
            text_color: theme.palette().text,
        }
    }

    fn theme(&self, _id: Id) -> Option<Theme> {
        Some(self.iced_theme.clone())
    }

    fn subscription(&self) -> Subscription<Message> {
        let mut subs = vec![
            Subscription::run(bridge::snapshot_stream),
            Subscription::run(bridge::ipc_stream),
            Subscription::run(bridge::theme_stream),
            event::listen_with(filter_event),
        ];
        match self.animation_cadence() {
            AnimationCadence::Fast => {
                subs.push(iced::time::every(Duration::from_millis(33)).map(|_| Message::AnimTick));
            }
            AnimationCadence::Slow => {
                subs.push(iced::time::every(Duration::from_millis(125)).map(|_| Message::AnimTick));
            }
            AnimationCadence::None => {}
        }
        // While asleep/locked, collector may be paused (e.g. notifications off);
        // keep one light 3 s monitor power poll so waking displays resumes the desk immediately.
        if self.surfaces.display_suspended() && !self.surfaces.overlay_open() {
            subs.push(iced::time::every(Duration::from_secs(3)).map(|_| Message::DisplayPowerPoll));
        }
        if self.hymission_active && !self.surfaces.display_suspended() {
            subs.push(iced::time::every(Duration::from_millis(1500)).map(|_| Message::HymissionPoll));
        }
        Subscription::batch(subs)
    }

    /// Required animation timer cadence (`P1 #4`):
    /// * `Fast` (33 ms / 30 fps) ONLY for short 300 ms wallpaper opacity fades.
    /// * `Slow` (125 ms / 8 fps) for ambient busy-dot pulses, breathing glows,
    ///   privacy countdown, and preview/confirm timers.
    /// * `None` (0 wakeups/sec) when idle, hidden, all monitors fullscreen
    ///   (no overlay), or displays are DPMS-off / session-locked (no overlay).
    pub fn animation_cadence(&self) -> AnimationCadence {
        let now = self.anim_now;
        let overlay_open = self.surfaces.overlay_open();

        if self.surfaces.display_suspended() && !overlay_open {
            return AnimationCadence::None;
        }
        if self.wallpaper_fade.is_animating(now) {
            return AnimationCadence::Fast;
        }
        if self.privacy_unlock.is_active(now) {
            return AnimationCadence::Slow;
        }
        if !self.settings.dashboard_visible {
            return AnimationCadence::None;
        }
        if !overlay_open && self.surfaces.all_monitors_fullscreen() {
            return AnimationCadence::None;
        }
        let s = &self.settings;
        let now_ms = infomarchy_core::now_ms();
        let pf = self.project_filter.as_deref();
        let ctx = self.ctx(0.0, overlay_open);

        if self.cards.animating(&ctx) {
            return AnimationCadence::Slow;
        }
        if layout::visible_attention_count(&self.snapshot, s, pf, now_ms) > 0 {
            return AnimationCadence::Slow;
        }
        if s.section_enabled("changes") && layout::has_unseen_changes(&self.snapshot, s, pf) {
            return AnimationCadence::Slow;
        }
        if s.section_enabled("projects") && layout::has_blocked_project(&self.snapshot) {
            return AnimationCadence::Slow;
        }
        AnimationCadence::None
    }

    /// Convenience predicate for tests & callers (`animation_cadence() != None`).
    pub fn animating(&self) -> bool {
        self.animation_cadence() != AnimationCadence::None
    }
}

/// Claim newly deliverable notification events with 7-day / 256-entry window
/// pruning (`InfoSettings.claimNotificationEvent` + `Infomarchy.dispatchNotifications`).
/// Muted or quiet-hour events are skipped WITHOUT claiming them.
pub fn claim_deliverable_notifications(
    events: &[infomarchy_core::NotificationEvent],
    settings: &mut DashboardSettings,
    now_ms: i64,
    local_hour: u8,
) -> Vec<infomarchy_core::NotificationEvent> {
    if !settings.notifications_enabled || settings.in_quiet_hours(local_hour) {
        return Vec::new();
    }
    let cutoff = now_ms.saturating_sub(7 * 86_400_000);
    let mut delivered = Vec::new();

    for ev in events.iter().take(64) {
        if ev.key.is_empty() || ev.key.len() > 512 {
            continue;
        }
        if let Some(akey) = &ev.attention_key
            && !layout::attention_visible(settings, akey, now_ms)
        {
            continue;
        }
        let prov = ev.provider.to_ascii_lowercase();
        if !settings.notification_providers.get(&prov).copied().unwrap_or(true) {
            continue;
        }
        let seen_at = settings.notification_events.get(&ev.key).copied().unwrap_or(0);
        if seen_at > 0 && seen_at >= cutoff && seen_at <= now_ms {
            continue;
        }

        // Prune to ≤ 255 newest within 7-day window, then insert new claim.
        let mut recent: Vec<(String, i64)> = settings
            .notification_events
            .iter()
            .filter(|(k, v)| k.len() <= 512 && **v >= cutoff && **v <= now_ms)
            .map(|(k, v)| (k.clone(), *v))
            .collect();
        recent.sort_by_key(|a| std::cmp::Reverse(a.1));
        recent.truncate(255);
        settings.notification_events.clear();
        for (k, v) in recent {
            settings.notification_events.insert(k, v);
        }
        settings.notification_events.insert(ev.key.clone(), now_ms);
        delivered.push(ev.clone());
    }
    delivered
}

fn publish_demo_marker(on: bool) {
    let p = paths::demo_marker();
    if on {
        let _ = std::fs::write(&p, b"");
    } else {
        let _ = std::fs::remove_file(&p);
    }
}

async fn decode_wallpaper_cover(path: PathBuf, width: u32, height: u32) -> Option<image::Handle> {
    tokio::task::spawn_blocking(move || infomarchy_actions::wallpaper::load_cover(&path, width, height).ok())
        .await
        .ok()
        .flatten()
        .map(|wp| image::Handle::from_rgba(wp.width, wp.height, wp.rgba))
}

async fn fetch_hypr_rounding() -> Option<i64> {
    if let Some(r) = infomarchy_actions::hyprland::rounding().await {
        return Some(r);
    }
    let mut cmd = tokio::process::Command::new("hyprctl");
    cmd.args(["-j", "getoption", "decoration:rounding"]).kill_on_drop(true);
    let out = tokio::time::timeout(surfaces::HYPRCTL_TIMEOUT, cmd.output()).await.ok()?.ok()?;
    if !out.status.success() {
        return None;
    }
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    v.get("int").and_then(|n| n.as_i64())
}

#[cfg(test)]
mod tests {
    use super::*;
    use infomarchy_core::notification::Urgency;
    use infomarchy_core::{AiSession, NotificationEvent};
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TestDir(PathBuf);
    impl TestDir {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(1);
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let p = std::env::temp_dir().join(format!("infomarchy-ui-test-{}-{n}", std::process::id()));
            let _ = std::fs::create_dir_all(&p);
            Self(p)
        }
        fn path(&self) -> &std::path::Path {
            &self.0
        }
    }
    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn test_app(dir: &TestDir) -> App {
        let store = SettingsStore::at(dir.path().join("dashboard.json"));
        let settings = store.load();
        let theme = OmarchyTheme::default();
        let now = Instant::now();
        App {
            opts: UiOptions::default(),
            snapshot: Arc::new(Snapshot::default()),
            settings,
            store,
            settings_mtime: None,
            iced_theme: style::iced_theme(&theme),
            theme,
            wallpaper_cache: wallpaper::WallpaperCache::default(),
            wallpaper_fade: wallpaper::WallpaperFade::settled(0.32),
            wallpaper_opacity: 0.32,
            surfaces: surfaces::Surfaces::default(),
            overlay_opening: false,
            quitting: false,
            hymission_active: false,
            cards: cards::State::default(),
            charts: charts::State::default(),
            anim_epoch: now,
            anim_now: now,
            project_filter: None,
            selected_pid: None,
            privacy_unlock: keys::PrivacyUnlockTracker::default(),
            about_open: false,
            demo: false,
        }
    }

    #[test]
    fn ipc_commands_update_state_and_persist() {
        let d = TestDir::new();
        let mut app = test_app(&d);

        // Ping
        let (r, _) = app.handle_ipc_command(IpcCommand::Ping);
        assert!(r.ok);

        // Dashboard toggle fades wallpaper toward 1.0 and persists false
        let (r, _) = app.handle_ipc_command(IpcCommand::Dashboard { op: Toggle::Toggle });
        assert_eq!(r.data, Some(serde_json::json!(false)));
        assert!(!app.settings.dashboard_visible);
        assert_eq!(app.wallpaper_fade.target(), 1.0);
        assert!(!app.store.load().dashboard_visible);

        // Section toggle persists; unknown section is rejected and never saved (P2 #3)
        let (r, _) = app.handle_ipc_command(IpcCommand::Section { id: "procs".into(), op: Toggle::Set(false) });
        assert_eq!(r.data, Some(serde_json::json!(false)));
        assert!(!app.settings.section_enabled("procs"));

        let (bad, _) = app.handle_ipc_command(IpcCommand::Section { id: "nosuch".into(), op: Toggle::Toggle });
        assert!(!bad.ok);
        assert!(bad.error.as_deref().unwrap_or("").contains("unknown section"));
        assert!(!app.settings.sections.contains_key("nosuch"));
        assert!(!app.store.load().sections.contains_key("nosuch"));

        // Extension section `lanes` IS valid
        let (ext, _) = app.handle_ipc_command(IpcCommand::Section { id: "lanes".into(), op: Toggle::Set(true) });
        assert!(ext.ok);
        assert!(app.settings.section_enabled("lanes"));

        // Privacy Toggle uses 1x on / 3x off; Set(false) turns off immediately
        let (r, _) = app.handle_ipc_command(IpcCommand::Privacy { op: Toggle::Toggle });
        assert_eq!(r.data, Some(serde_json::json!(true)));
        let (r, _) = app.handle_ipc_command(IpcCommand::Privacy { op: Toggle::Toggle });
        assert_eq!(r.data, Some(serde_json::json!(true)), "1st unlock press keeps privacy on");
        let (r, _) = app.handle_ipc_command(IpcCommand::Privacy { op: Toggle::Set(false) });
        assert_eq!(r.data, Some(serde_json::json!(false)), "explicit Set(false) turns off at once");

        // Wallpaper opacity clamps 0..1
        let (r, _) = app.handle_ipc_command(IpcCommand::WallpaperOpacity { value: 2.5 });
        assert_eq!(r.data, Some(serde_json::json!(1.0)));
        assert_eq!(app.wallpaper_opacity, 1.0);

        // Ollama host normalizes and rejects credentials
        let (r, _) = app.handle_ipc_command(IpcCommand::OllamaHost { value: Some("localhost:11434".into()) });
        assert_eq!(r.data, Some(serde_json::json!("http://localhost:11434")));
        let (r, _) = app.handle_ipc_command(IpcCommand::OllamaHost { value: Some("user:pw@evil".into()) });
        assert_eq!(r.data, Some(serde_json::json!("http://localhost:11434")), "invalid host rejected");

        // Geometry tie-breaks landscape DP-3 (2560x1440) over portrait DP-1 (1440x2560) (P2 #7)
        app.surfaces.record_size(Id::unique(), 1440.0, 2560.0);
        app.surfaces.record_size(Id::unique(), 2560.0, 1440.0);
        app.surfaces.record_size(Id::unique(), 640.0, 480.0);
        let (g, _) = app.handle_ipc_command(IpcCommand::Geometry);
        assert_eq!(g.data.as_ref().unwrap().get("view"), Some(&serde_json::json!(2560.0)));
        assert_eq!(g.data.as_ref().unwrap().get("rightColumnWidth"), Some(&serde_json::json!(560.0)));
        let (ss, _) = app.handle_ipc_command(IpcCommand::SessionsSnapshot);
        assert!(ss.data.as_ref().unwrap().get("swarms").is_some());
    }

    #[test]
    fn key_handling_respects_text_capture_and_esc_cascade() {
        let d = TestDir::new();
        let mut app = test_app(&d);
        app.surfaces.overlays.insert(Id::unique());
        app.about_open = true;
        app.cards.inspector.open = Some(42);

        // Captured bare digit should NOT toggle a module while typing in search
        assert!(app.settings.section_enabled("needs"));
        let _ = app.handle_key(keys::KeyAction::ToggleSectionIndex(0), true);
        assert!(app.settings.section_enabled("needs"));

        // Uncaptured digit toggles module 0 (`needs`)
        let _ = app.handle_key(keys::KeyAction::ToggleSectionIndex(0), false);
        assert!(!app.settings.section_enabled("needs"));

        // Esc cascade: about → card modal → overlay
        let _ = app.handle_key(keys::KeyAction::Escape, true);
        assert!(!app.about_open);
        assert!(app.cards.has_modal());
        assert!(app.surfaces.overlay_open());

        let _ = app.handle_key(keys::KeyAction::Escape, false);
        assert!(!app.cards.has_modal());
        assert!(app.surfaces.overlay_open());

        let _ = app.handle_key(keys::KeyAction::Escape, false);
        assert!(!app.surfaces.overlay_open());
    }

    #[test]
    fn animation_cadence_throttles_pulses_and_suspends_when_asleep_or_locked() {
        let d = TestDir::new();
        let mut app = test_app(&d);
        assert_eq!(app.animation_cadence(), AnimationCadence::None, "idle desk runs 0 ticks");

        // Busy session uses Slow (8 fps) cadence, NOT Fast (30 fps)
        let mut snap = Snapshot::default();
        snap.ai.sessions.push(AiSession { provider: "claude".into(), pid: 1, busy: true, ..Default::default() });
        app.snapshot = Arc::new(snap);
        assert_eq!(app.animation_cadence(), AnimationCadence::Slow);

        // Short wallpaper fade uses Fast (30 fps) cadence
        app.retarget_wallpaper_fade();
        app.wallpaper_fade.set_target(1.0, app.anim_now);
        assert_eq!(app.animation_cadence(), AnimationCadence::Fast);
        app.wallpaper_fade.jump(0.32);
        assert_eq!(app.animation_cadence(), AnimationCadence::Slow);

        // DPMS-off suspends animations completely when no overlay is open
        app.surfaces.all_monitors_asleep = true;
        assert_eq!(app.animation_cadence(), AnimationCadence::None);
        app.surfaces.all_monitors_asleep = false;

        // Session lock suspends animations completely when no overlay is open
        app.surfaces.session_locked = true;
        assert_eq!(app.animation_cadence(), AnimationCadence::None);
        app.surfaces.session_locked = false;

        // Fullscreen on all monitors suspends desk animation when overlay closed
        app.surfaces.monitors = vec![infomarchy_actions::hyprland::Monitor { name: "DP-3".into(), ..Default::default() }];
        app.surfaces.fullscreen_monitors.insert("DP-3".into());
        assert_eq!(app.animation_cadence(), AnimationCadence::None);

        // Opening overlay resumes Slow cadence
        app.surfaces.overlays.insert(Id::unique());
        assert_eq!(app.animation_cadence(), AnimationCadence::Slow);
    }

    #[test]
    fn open_overlay_waits_for_fresh_monitor_snapshot_before_spawning() {
        let d = TestDir::new();
        let mut app = test_app(&d);
        let _ = app.open_overlay();
        assert!(app.overlay_opening);
        assert!(!app.surfaces.overlay_open(), "defers NewLayerShell until fresh monitor snapshot arrives");

        let snap = surfaces::MonitorSnapshot {
            monitors: vec![
                infomarchy_actions::hyprland::Monitor { name: "DP-1".into(), width: 2560, height: 1440, transform: 3, focused: true, ..Default::default() },
                infomarchy_actions::hyprland::Monitor { name: "DP-3".into(), width: 2560, height: 1440, transform: 0, focused: false, ..Default::default() },
            ],
            ..Default::default()
        };
        let _ = app.finish_open_overlay(snap);
        assert!(!app.overlay_opening);
        assert_eq!(app.surfaces.overlays.len(), 2);
        assert!(app.surfaces.monitors[0].focused, "uses freshly queried focused output");
    }

    #[test]
    fn notifications_skip_quiet_without_claiming_and_dedup_within_7d() {
        let mut settings = DashboardSettings {
            notifications_enabled: true,
            quiet_hours_enabled: true,
            quiet_start_hour: 22,
            quiet_end_hour: 8,
            ..Default::default()
        };
        let ev = NotificationEvent {
            key: "attention:claude:1:waiting:ask:1".into(),
            provider: "claude".into(),
            title: "Claude".into(),
            body: "needs answer".into(),
            urgency: Urgency::Normal,
            attention_key: Some("claude:1:waiting:ask".into()),
        };
        let t0 = 1_700_000_000_000i64;

        // Quiet hour (23:00): skipped and NOT claimed
        let out = claim_deliverable_notifications(std::slice::from_ref(&ev), &mut settings, t0, 23);
        assert!(out.is_empty());
        assert!(!settings.notification_events.contains_key(&ev.key));

        // Daytime (10:00): delivered and claimed
        let out = claim_deliverable_notifications(std::slice::from_ref(&ev), &mut settings, t0, 10);
        assert_eq!(out.len(), 1);
        assert!(settings.notification_events.contains_key(&ev.key));

        // Same key 1 hour later: deduped
        let out = claim_deliverable_notifications(std::slice::from_ref(&ev), &mut settings, t0 + 3_600_000, 11);
        assert!(out.is_empty());

        // 8 days later: expired and deliverable again
        let out = claim_deliverable_notifications(
            std::slice::from_ref(&ev),
            &mut settings,
            t0 + 8 * 86_400_000,
            11,
        );
        assert_eq!(out.len(), 1);
    }

    #[test]
    fn enabling_privacy_via_hotkey_or_ipc_clears_swarm_hover_and_previews() {
        let d = TestDir::new();
        let mut app = test_app(&d);

        // Seed unmasked swarm post hover + hovered session + active preview
        app.cards.swarm.hovered_detail = Some(("s1".into(), "#12 alice: secret payload".into()));
        app.cards.swarm.hovered_source = Some(("s1".into(), cards::swarm_board::HoverSource::Post(12)));
        app.cards.sessions.hovered = Some(99);
        app.cards.preview.set_hover(Some("0xabc".into()), 1000, false);

        // 1. Hotkey / strip toggle turns privacy on and clears all hover/preview state
        app.privacy_press();
        assert!(app.settings.privacy_mode);
        assert!(app.cards.swarm.hovered_detail.is_none());
        assert!(app.cards.swarm.hovered_source.is_none());
        assert!(app.cards.sessions.hovered.is_none());
        assert!(!app.cards.preview.enabled);
        assert!(app.cards.preview.address.is_none());

        // Turn privacy back off and re-seed hover
        let _ = app.handle_ipc_command(IpcCommand::Privacy { op: Toggle::Set(false) });
        app.cards.swarm.hovered_detail = Some(("s2".into(), "#45 bob: confidential".into()));
        app.cards.swarm.hovered_source = Some(("s2".into(), cards::swarm_board::HoverSource::Post(45)));

        // 2. IPC `privacy on` clears swarm hover immediately
        let (resp, _) = app.handle_ipc_command(IpcCommand::Privacy { op: Toggle::Set(true) });
        assert_eq!(resp.data, Some(serde_json::json!(true)));
        assert!(app.cards.swarm.hovered_detail.is_none());
        assert!(app.cards.swarm.hovered_source.is_none());
    }
}
