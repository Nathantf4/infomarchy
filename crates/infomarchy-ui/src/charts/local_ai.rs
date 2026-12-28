//! LOCAL AI (UI_SPEC §5.8): Ollama up/down status, loaded models + VRAM +
//! per-row `UNLOAD`, GPU/VRAM/temp strip, installed model arrow selector
//! (params / quant / size), `LOAD` button with 8 GiB / free-memory second-click
//! `CONFIRM` gate, and wrapping provider-history chips.

use std::time::{Duration, Instant};

use iced::alignment::Horizontal;
use iced::widget::{column, container, row, space, text, Row};
use iced::{Alignment, Border, Element, Length};
use infomarchy_core::providers::OllamaModel;
use infomarchy_core::theme::{font, spacing};
use infomarchy_core::{ActionRequest, ActionResult, MachineStats};

use crate::charts::{
    chip_tag, elided_meter, fmt_bytes, resolved_gpus, short_gpu_name, temp_text,
};
use crate::common::{color, Effect, SettingsChange, ViewCtx};
use crate::widgets::{card, elide_left, elide_right, status_dot, MONO, MONO_BOLD};

/// Threshold at or above which loading an Ollama model requires a second-click `CONFIRM`.
pub const LARGE_MODEL_CONFIRM_BYTES: u64 = 8 * 1024 * 1024 * 1024; // 8 GiB

#[derive(Debug, Default)]
pub struct LocalAiUi {
    pub busy: bool,
    pub busy_model: Option<String>,
    pub busy_is_load: bool,
    pub busy_since: Option<Instant>,
    pub pending_large_model: Option<String>,
    pub load_notice: String,
    pub status: String,
    pub error: String,
}

impl LocalAiUi {
    /// Update busy/status/error state when an `OllamaLoad`/`OllamaUnload` finishes.
    pub fn on_action_done(&mut self, result: &ActionResult) {
        if !self.busy {
            return;
        }
        self.busy = false;
        self.busy_model = None;
        self.busy_since = None;
        if result.ok {
            self.status = result.message.clone();
            self.error.clear();
        } else {
            self.error = result.message.clone();
            self.status.clear();
        }
    }

    fn effective_busy(&self, ctx: &ViewCtx<'_>) -> bool {
        if !self.busy {
            return false;
        }
        if let Some(since) = self.busy_since
            && since.elapsed() > Duration::from_secs(60)
        {
            return false;
        }
        if let Some(m) = self.busy_model.as_deref() {
            let loaded = ctx
                .snapshot
                .ai
                .providers
                .ollama
                .loaded
                .iter()
                .any(|l| l.name == m);
            if self.busy_is_load && loaded {
                return false;
            }
            if !self.busy_is_load && !loaded {
                return false;
            }
        }
        true
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Msg {
    Select(String),
    Step(i32),
    Load(String),
    Unload(String),
}

/// Pure 8 GiB / free-VRAM / 65% free-RAM confirmation rule (`InfoView.needsConfirmation`).
pub fn needs_confirmation(model: &OllamaModel, machine: &MachineStats) -> bool {
    let size = model.size;
    if size == 0 {
        return false;
    }
    if size >= LARGE_MODEL_CONFIRM_BYTES {
        return true;
    }
    let gpus = resolved_gpus(machine);
    if let Some(gpu) = gpus.first().filter(|g| g.mem_total > 0) {
        let gpu_free = gpu.mem_total.saturating_sub(gpu.mem_used);
        return size > gpu_free;
    }
    let ram_free = machine.mem.total.saturating_sub(machine.mem.used);
    ram_free > 0 && (size as f64) > (ram_free as f64) * 0.65
}

fn resolve_selected_model<'a>(models: &'a [OllamaModel], wanted: &str) -> Option<&'a OllamaModel> {
    if !wanted.is_empty()
        && let Some(m) = models.iter().find(|m| m.name == wanted)
    {
        return Some(m);
    }
    models.first()
}

pub fn update(ui: &mut LocalAiUi, msg: Msg, ctx: &ViewCtx<'_>) -> Effect {
    let ol = &ctx.snapshot.ai.providers.ollama;
    let host = (!ctx.settings.ollama_host.is_empty()).then(|| ctx.settings.ollama_host.clone());
    match msg {
        Msg::Select(m) => {
            ui.pending_large_model = None;
            ui.load_notice.clear();
            Effect::Settings(SettingsChange::SelectOllamaModel(m))
        }
        Msg::Step(delta) => {
            if ol.models.is_empty() || ui.effective_busy(ctx) {
                return Effect::None;
            }
            let cur = ol
                .models
                .iter()
                .position(|m| m.name == ctx.settings.selected_ollama_model)
                .unwrap_or(0) as isize;
            let len = ol.models.len() as isize;
            let next = ((cur + delta as isize) % len + len) % len;
            ui.pending_large_model = None;
            ui.load_notice.clear();
            Effect::Settings(SettingsChange::SelectOllamaModel(
                ol.models[next as usize].name.clone(),
            ))
        }
        Msg::Load(model) => {
            if model.is_empty() || ui.effective_busy(ctx) {
                return Effect::None;
            }
            if ol.loaded.iter().any(|l| l.name == model) {
                return Effect::None;
            }
            let meta = ol.models.iter().find(|m| m.name == model);
            if let Some(m) = meta
                && needs_confirmation(m, &ctx.snapshot.machine)
                && ui.pending_large_model.as_deref() != Some(model.as_str())
            {
                ui.pending_large_model = Some(model);
                ui.load_notice = "large model · press confirm to pin in memory".to_owned();
                return Effect::None;
            }
            ui.pending_large_model = None;
            ui.load_notice.clear();
            ui.error.clear();
            ui.busy = true;
            ui.busy_model = Some(model.clone());
            ui.busy_is_load = true;
            ui.busy_since = Some(Instant::now());
            Effect::Action(ActionRequest::OllamaLoad { model, host })
        }
        Msg::Unload(model) => {
            if model.is_empty() || ui.effective_busy(ctx) {
                return Effect::None;
            }
            ui.pending_large_model = None;
            ui.load_notice.clear();
            ui.error.clear();
            ui.busy = true;
            ui.busy_model = Some(model.clone());
            ui.busy_is_load = false;
            ui.busy_since = Some(Instant::now());
            Effect::Action(ActionRequest::OllamaUnload { model, host })
        }
    }
}

pub fn view<'a>(ui: &'a LocalAiUi, ctx: ViewCtx<'a>) -> Element<'a, Msg> {
    let t = ctx.theme;
    let fs = t.font_scale;
    let cap_px = ctx.px(font::CAPTION);
    let body_sm_px = ctx.px(font::BODY_SMALL);
    let sp_xs = ctx.sp(spacing::XS);
    let sp_sm = ctx.sp(spacing::SM);
    let inner_w = (ctx.width - ctx.sp(spacing::XL) * 2.0).max(240.0);

    let ps = &ctx.snapshot.ai.providers;
    let ol = &ps.ollama;
    let busy = ui.effective_busy(&ctx);

    let action_w = (66.0 * fs).round();
    let arrow_w = (20.0 * fs).round();
    let meta_w = (130.0 * fs).round();
    let arrows_slot_w = arrow_w * 2.0 + sp_xs;
    let name_avail = (inner_w - action_w - arrows_slot_w - meta_w - 8.0 - sp_sm * 4.0).max(60.0);

    let hint = if ol.up {
        let host_tail = if !ctx.settings.ollama_host.is_empty() {
            let clean = ctx
                .settings
                .ollama_host
                .trim_start_matches("https://")
                .trim_start_matches("http://");
            format!(" · {clean}")
        } else {
            String::new()
        };
        format!("ollama up · {} models{host_tail}", ol.model_count)
    } else {
        "ollama down".to_owned()
    };

    let mut content = column![].spacing(sp_sm).width(Length::Fill);

    // ---- Loaded models ----
    if ol.loaded.is_empty() {
        content = content.push(
            text("no model loaded")
                .font(MONO)
                .size(body_sm_px)
                .color(color(t.text_faint())),
        );
    } else {
        for lm in &ol.loaded {
            let is_working = busy && ui.busy_model.as_deref() == Some(lm.name.as_str());
            let btn_lbl = if is_working { "WORKING" } else { "UNLOAD" };
            let btn_tone = if busy { t.text_faint() } else { t.red };
            let vram_str = format!("vram {}", fmt_bytes(lm.vram));
            let r = row![
                status_dot(t.green, 8.0),
                text(elide_right(&lm.name, name_avail, body_sm_px))
                    .font(MONO)
                    .size(body_sm_px)
                    .color(color(t.foreground))
                    .width(Length::Fill),
                text(elide_left(&vram_str, meta_w, cap_px))
                    .font(MONO)
                    .size(cap_px)
                    .color(color(t.text_dim()))
                    .align_x(Horizontal::Right),
                space().width(Length::Fixed(arrows_slot_w)),
                chip_tag(
                    t,
                    btn_lbl,
                    btn_tone,
                    1.0,
                    Some(action_w),
                    (!busy).then(|| Msg::Unload(lm.name.clone())),
                ),
            ]
            .spacing(sp_sm)
            .align_y(Alignment::Center)
            .width(Length::Fill);
            content = content.push(r);
        }
    }

    // ---- Installed model selector row ----
    if ol.up
        && let Some(sel) = resolve_selected_model(&ol.models, &ctx.settings.selected_ollama_model)
    {
        let is_loaded = ol.loaded.iter().any(|l| l.name == sel.name);
        let is_pending = ui.pending_large_model.as_deref() == Some(sel.name.as_str());
        let can_step = !busy && ol.models.len() > 1;

        let mut meta_parts = Vec::new();
        if !sel.parameter_size.is_empty() {
            meta_parts.push(sel.parameter_size.clone());
        }
        if !sel.quantization.is_empty() {
            meta_parts.push(sel.quantization.clone());
        }
        if sel.size > 0 {
            meta_parts.push(fmt_bytes(sel.size));
        }
        let meta_str = meta_parts.join(" · ");

        let (btn_lbl, btn_tone) = if is_loaded {
            ("LOADED", t.green)
        } else if is_pending {
            ("CONFIRM", t.yellow)
        } else if busy {
            ("WORKING", t.text_faint())
        } else {
            ("LOAD", t.cyan)
        };
        let can_load = !busy && !is_loaded;

        let hollow_dot = container(space().width(8.0).height(8.0)).style({
            let edge = color(t.text_faint());
            move |_t| container::Style {
                border: Border { color: edge, width: 1.0, radius: 4.0.into() },
                ..Default::default()
            }
        });

        let arrows = row![
            chip_tag(
                t,
                "‹",
                t.text_dim(),
                if can_step { 1.0 } else { 0.4 },
                Some(arrow_w),
                can_step.then_some(Msg::Step(-1)),
            ),
            chip_tag(
                t,
                "›",
                t.text_dim(),
                if can_step { 1.0 } else { 0.4 },
                Some(arrow_w),
                can_step.then_some(Msg::Step(1)),
            ),
        ]
        .spacing(sp_xs);

        let sel_row = row![
            hollow_dot,
            text(elide_right(&sel.name, name_avail, body_sm_px))
                .font(MONO_BOLD)
                .size(body_sm_px)
                .color(color(t.foreground))
                .width(Length::Fill),
            text(elide_left(&meta_str, meta_w, cap_px))
                .font(MONO)
                .size(cap_px)
                .color(color(t.text_dim()))
                .align_x(Horizontal::Right),
            arrows,
            chip_tag(
                t,
                btn_lbl,
                btn_tone,
                1.0,
                Some(action_w),
                can_load.then(|| Msg::Load(sel.name.clone())),
            ),
        ]
        .spacing(sp_sm)
        .align_y(Alignment::Center)
        .width(Length::Fill);
        content = content.push(sel_row);
    }

    // ---- Confirm notice / status / error ----
    if !ui.load_notice.is_empty() {
        content = content.push(
            text(ui.load_notice.clone())
                .font(MONO)
                .size(cap_px)
                .color(color(t.yellow)),
        );
    }
    if !ui.status.is_empty() {
        content = content.push(
            text(ui.status.clone())
                .font(MONO)
                .size(cap_px)
                .color(color(t.green)),
        );
    }
    let err_line = if !ui.error.is_empty() {
        Some(ui.error.as_str())
    } else {
        ol.error.as_deref().filter(|e| !e.is_empty())
    };
    if let Some(err) = err_line {
        content = content.push(text(err.to_owned()).font(MONO).size(cap_px).color(color(t.red)));
    }

    // ---- GPU VRAM / util / temp meter ----
    if let Some(gpu) = resolved_gpus(&ctx.snapshot.machine).first() {
        let short = short_gpu_name(&gpu.name, false);
        let lbl = if short.is_empty() {
            "GPU".to_owned()
        } else {
            format!("GPU {short}")
        };
        let val = format!(
            "{:.0}% · {}/{} · {}",
            gpu.util.round(),
            fmt_bytes(gpu.mem_used),
            fmt_bytes(gpu.mem_total),
            temp_text(gpu.temp),
        );
        let frac = if gpu.mem_total > 0 {
            (gpu.mem_used as f64 / gpu.mem_total as f64).clamp(0.0, 1.0) as f32
        } else {
            0.0
        };
        content = content.push(elided_meter(t, &lbl, &val, frac, t.green, inner_w));
    }

    // ---- Provider history chips (wrapping Flow) ----
    let mut prov_chips: Vec<Element<'a, Msg>> = Vec::new();
    if ps.claude.present {
        prov_chips.push(chip_tag(
            t,
            &format!("claude {}p", ps.claude.prompts.unwrap_or(0)),
            t.provider_color("claude"),
            1.0,
            None,
            None,
        ));
    }
    if ps.codex.present {
        prov_chips.push(chip_tag(
            t,
            &format!("codex {} threads", ps.codex.thread_count.unwrap_or(0)),
            t.provider_color("codex"),
            1.0,
            None,
            None,
        ));
    }
    if ps.grok.present {
        prov_chips.push(chip_tag(
            t,
            &format!("grok {} sess", ps.grok.sessions.unwrap_or(0)),
            t.provider_color("grok"),
            1.0,
            None,
            None,
        ));
    }
    if ps.grok_bot.present {
        let label = if ps.grok_bot.unread > 0 {
            format!("grok bot {} bots · {} unread", ps.grok_bot.sessions, ps.grok_bot.unread)
        } else {
            format!("grok bot {} bots", ps.grok_bot.sessions)
        };
        prov_chips.push(chip_tag(t, &label, t.provider_color("grok-bot"), 1.0, None, None));
    }
    if ps.opencode.present {
        prov_chips.push(chip_tag(
            t,
            &format!("opencode {} sess", ps.opencode.sessions.unwrap_or(0)),
            t.provider_color("opencode"),
            1.0,
            None,
            None,
        ));
    }
    if ps.pi.present {
        prov_chips.push(chip_tag(
            t,
            &format!("pi {} sess", ps.pi.sessions.unwrap_or(0)),
            t.provider_color("pi"),
            1.0,
            None,
            None,
        ));
    }
    if ps.cursor.present {
        prov_chips.push(chip_tag(
            t,
            &format!("cursor {} chats", ps.cursor.sessions.unwrap_or(0)),
            t.provider_color("cursor"),
            1.0,
            None,
            None,
        ));
    }
    if !prov_chips.is_empty() {
        content = content.push(
            Row::with_children(prov_chips)
                .spacing(sp_sm)
                .wrap()
                .vertical_spacing(sp_xs),
        );
    }

    card(t, "LOCAL AI", &hint, content.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use infomarchy_core::machine::{GpuSummary, MemStats};
    use infomarchy_core::{DashboardSettings, OmarchyTheme, Snapshot};

    const GIB: u64 = 1024 * 1024 * 1024;

    fn model(name: &str, size_gib: u64) -> OllamaModel {
        OllamaModel {
            name: name.into(),
            size: size_gib * GIB,
            parameter_size: "8B".into(),
            quantization: "Q4_K_M".into(),
        }
    }

    #[test]
    fn confirm_gate_8gib_and_vram_and_ram() {
        let gpu_machine = MachineStats {
            gpu: Some(GpuSummary {
                name: "RTX 4070".into(),
                mem_used: 4 * GIB,
                mem_total: 12 * GIB, // 8 GiB free
                ..Default::default()
            }),
            ..Default::default()
        };
        // 5 GiB fits in 8 GiB free VRAM -> no confirm
        assert!(!needs_confirmation(&model("qwen:7b", 5), &gpu_machine));
        // 8 GiB hits the 8 GiB threshold -> confirm even though it equals free VRAM
        assert!(needs_confirmation(&model("qwen:14b", 8), &gpu_machine));

        let tight_gpu = MachineStats {
            gpu: Some(GpuSummary {
                name: "RTX 2070".into(),
                mem_used: 6 * GIB,
                mem_total: 8 * GIB, // 2 GiB free
                ..Default::default()
            }),
            ..Default::default()
        };
        // 4 GiB > 2 GiB free VRAM -> confirm
        assert!(needs_confirmation(&model("gemma:4b", 4), &tight_gpu));

        let cpu_only = MachineStats {
            mem: MemStats { total: 16 * GIB, used: 6 * GIB, ..Default::default() }, // 10 GiB free
            ..Default::default()
        };
        // 6 GiB <= 6.5 GiB (65% of 10 GiB) -> no confirm
        assert!(!needs_confirmation(&model("phi:4b", 6), &cpu_only));
        // 7 GiB > 6.5 GiB -> confirm
        assert!(needs_confirmation(&model("llama:8b", 7), &cpu_only));
    }

    #[test]
    fn two_click_confirm_flow_and_step_resets_confirm() {
        let mut snap = Snapshot::default();
        snap.ai.providers.ollama.up = true;
        snap.ai.providers.ollama.models = vec![model("big:14b", 10), model("tiny:3b", 2)];
        snap.machine.gpu = Some(GpuSummary {
            mem_used: 0,
            mem_total: 16 * GIB,
            ..Default::default()
        });
        let settings = DashboardSettings::default();
        let theme = OmarchyTheme::default();
        let ctx = ViewCtx {
            snapshot: &snap,
            settings: &settings,
            theme: &theme,
            privacy: false,
            keyboard_available: false,
            now_ms: 0,
            anim: Instant::now(),
            width: 400.0,
            project_filter: None,
            selected_pid: None,
        };

        let mut ui = LocalAiUi::default();
        // First click arms confirm, does NOT dispatch load
        assert_eq!(update(&mut ui, Msg::Load("big:14b".into()), &ctx), Effect::None);
        assert_eq!(ui.pending_large_model.as_deref(), Some("big:14b"));
        assert!(ui.load_notice.contains("confirm"));

        // Stepping to another model clears pending confirm
        let step_eff = update(&mut ui, Msg::Step(1), &ctx);
        assert_eq!(
            step_eff,
            Effect::Settings(SettingsChange::SelectOllamaModel("tiny:3b".into()))
        );
        assert_eq!(ui.pending_large_model, None);

        // Re-arm and confirm on second click -> dispatches OllamaLoad
        assert_eq!(update(&mut ui, Msg::Load("big:14b".into()), &ctx), Effect::None);
        let eff = update(&mut ui, Msg::Load("big:14b".into()), &ctx);
        assert_eq!(
            eff,
            Effect::Action(ActionRequest::OllamaLoad { model: "big:14b".into(), host: None })
        );
        assert!(ui.busy);

        // Action completion clears busy
        ui.on_action_done(&ActionResult::ok("loaded big:14b"));
        assert!(!ui.busy);
        assert_eq!(ui.status, "loaded big:14b");
    }
}
