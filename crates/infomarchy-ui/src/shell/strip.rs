//! Top module strip (UI_SPEC §4.2), bottom-right footer legend (UI_SPEC §5.9),
//! and ABOUT modal (`InfoView.qml` L3353-3397). Owned by **ui-shell**.

use iced::widget::{button, column, container, row, space, text};
use iced::{Alignment, Element, Length};
use infomarchy_core::settings::{EXTENSION_SECTIONS, PRIVACY_UNLOCK_NEEDED, SECTION_DEFINITIONS};
use infomarchy_core::theme::{font, spacing};

use super::{style, Message};
use crate::common::{color, ViewCtx};
use crate::widgets::{breathe_alpha, elide_right, faint_tag, modal_panel, tag_button, MONO, MONO_BOLD};

/// Plugin / dashboard version reported in footer and ABOUT modal.
pub const APP_VERSION: &str = "1.4.1";
pub const REPO_URL: &str = "https://github.com/nixfred/infomarchy";
pub const AUTHOR_URL: &str = "https://nixfred.com";

/// Render the top module strip matching Nathan's golden screenshot:
/// 14 SectionChips (`●`/`○`), optional enabled extension chip (`lanes`),
/// optional cyan `PROJECT · <basename> ×` filter chip, `PRIVACY` / `PRIVACY ON · n/3`
/// toggle pill, and passive `SUPER+I / SUPER+D` (+ overlay keyboard shortcuts) pills.
pub fn view<'a>(
    ctx: ViewCtx<'a>,
    visible_attention: usize,
    privacy_unlock_count: u32,
) -> Element<'a, Message> {
    let t = ctx.theme;
    let fs_caption = ctx.px(font::CAPTION);
    let pad_y = ctx.sp(spacing::XS);
    let pad_x = ctx.sp(spacing::LG);

    let mut chips = row![].spacing(ctx.sp(spacing::SM)).align_y(Alignment::Center);

    for (id, label) in SECTION_DEFINITIONS {
        let on = ctx.settings.section_enabled(id);
        let opacity_mult = if *id == "needs" && visible_attention > 0 {
            breathe_alpha(ctx.anim, 1200.0, 0.72, 1.0)
        } else {
            1.0
        };
        let txt_color = if on { t.text_dim() } else { t.text_faint() };
        let txt = text(format!("{} {}", if on { "●" } else { "○" }, label))
            .font(if on { MONO_BOLD } else { MONO })
            .size(fs_caption)
            .color(color(txt_color.alpha(txt_color.a * opacity_mult)));
        chips = chips.push(
            button(txt)
                .padding([pad_y, pad_x])
                .on_press(Message::ToggleSection((*id).to_owned()))
                .style(style::section_chip_style(t, on, opacity_mult)),
        );
    }

    // Extension sections (e.g. `lanes`) only appear in the strip if explicitly
    // enabled so Nathan's default 14-chip strip stays 1:1 with the screenshot.
    for (id, label, _) in EXTENSION_SECTIONS {
        if !ctx.settings.section_enabled(id) {
            continue;
        }
        let txt = text(format!("● {label}"))
            .font(MONO_BOLD)
            .size(fs_caption)
            .color(color(t.text_dim()));
        chips = chips.push(
            button(txt)
                .padding([pad_y, pad_x])
                .on_press(Message::ToggleSection((*id).to_owned()))
                .style(style::section_chip_style(t, true, 1.0)),
        );
    }

    if let Some(proj) = ctx.project_filter
        && !proj.is_empty()
    {
        let base = proj.rsplit('/').next().unwrap_or(proj);
        chips = chips.push(tag_button(
            t,
            &format!("PROJECT · {base} ×"),
            t.cyan,
            Some(Message::ClearProjectFilter),
        ));
    }

    let privacy_label = if !ctx.privacy {
        "PRIVACY".to_owned()
    } else if privacy_unlock_count > 0 {
        format!("PRIVACY ON · {privacy_unlock_count}/{PRIVACY_UNLOCK_NEEDED}")
    } else {
        "PRIVACY ON".to_owned()
    };
    let privacy_txt = text(privacy_label)
        .font(MONO_BOLD)
        .size(fs_caption)
        .color(color(if ctx.privacy { t.yellow } else { t.text_faint() }));
    chips = chips.push(
        button(privacy_txt)
            .padding([ctx.sp(spacing::XS), ctx.sp(spacing::MD)])
            .on_press(Message::TogglePrivacy)
            .style(style::privacy_chip_style(t, ctx.privacy)),
    );

    let desk_hint = if ctx.keyboard_available {
        "SUPER+I HIDE DESK · SUPER+D / ESC CLOSE"
    } else {
        "SUPER+I HIDE DESK · SUPER+D SHOW OVER WINDOWS"
    };
    chips = chips.push(faint_tag(t, desk_hint));

    if ctx.keyboard_available {
        chips = chips.push(faint_tag(t, "1–9, 0 MODULES · J/K SESSION · ENTER FOCUS · A CLEAR"));
    }

    chips.wrap().into()
}

/// Bottom-right footer legend row (`InfoView.qml` L3320-3347):
/// left-aligned elided shortcuts legend + right-aligned `Infomarchy v1.4.1 · ABOUT`.
pub fn footer<'a>(ctx: ViewCtx<'a>, version: &str) -> Element<'a, Message> {
    let t = ctx.theme;
    let fs_caption = ctx.px(font::CAPTION);
    let ver_str = format!("Infomarchy v{version}  ·  ABOUT");
    // Extra safety margin on monospace advance so `ABOUT` is never wrapped or clipped.
    let ver_w = crate::widgets::measure_width(&ver_str, fs_caption) * 1.06 + ctx.sp(spacing::MD) + 6.0;
    let legend_raw = if ctx.keyboard_available {
        "SUPER+I hide desk  ·  SUPER+D / ESC close  ·  SUPER+SHIFT+I privacy ×3 off  ·  right-click a card to inspect"
    } else {
        "SUPER+I hide desk  ·  SUPER+D show desktop  ·  SUPER+SHIFT+I privacy ×3 off  ·  right-click a card to inspect"
    };
    let avail = (ctx.width - ver_w).max(0.0);
    let legend = elide_right(legend_raw, avail, fs_caption);

    let about_btn = button(
        text(ver_str)
            .font(MONO)
            .size(fs_caption)
            .wrapping(text::Wrapping::None),
    )
    .padding(0)
    .on_press(Message::OpenAbout)
    .style(style::ghost_text_button_style(t.text_faint(), t.foreground));

    let mut r = row![].spacing(ctx.sp(spacing::MD)).width(Length::Fill).align_y(Alignment::Center);
    if !legend.is_empty() {
        r = r.push(
            text(legend)
                .font(MONO)
                .size(fs_caption)
                .color(color(t.text_dim()))
                .wrapping(text::Wrapping::None),
        );
    }
    r.push(space::horizontal()).push(about_btn).into()
}

/// Centered ABOUT modal (`InfoView.qml` L3353-3397):
/// width `min(W - 4*gap, 420*fs)`, allowlisted repository + author links.
pub fn about_modal<'a>(ctx: ViewCtx<'a>, version: &str) -> Element<'a, Message> {
    let t = ctx.theme;
    let gap = ctx.sp(spacing::LG);
    let modal_w = (420.0 * t.font_scale).round().min((ctx.width - gap * 4.0).max(260.0));

    let header = row![
        text("INFOMARCHY")
            .font(MONO_BOLD)
            .size(ctx.px(font::SUBTITLE))
            .color(color(t.foreground)),
        space::horizontal(),
        text(format!("v{version}"))
            .font(MONO_BOLD)
            .size(ctx.px(font::SUBTITLE))
            .color(color(t.green)),
    ]
    .align_y(Alignment::Center);

    let tagline = text("Your wallpaper, promoted to information desk.")
        .font(MONO)
        .size(ctx.px(font::CAPTION))
        .color(color(t.text_dim()));

    let repo_row = about_link_row(ctx, "REPOSITORY", "github.com/nixfred/infomarchy", REPO_URL);
    let author_row = about_link_row(ctx, "AUTHOR", "nixfred.com", AUTHOR_URL);

    let bottom = row![
        text("MIT licensed")
            .font(MONO)
            .size(ctx.px(font::CAPTION))
            .color(color(t.text_faint())),
        space::horizontal(),
        tag_button(t, "CLOSE", t.foreground, Some(Message::CloseAbout)),
    ]
    .align_y(Alignment::Center);

    let body = column![header, tagline, repo_row, author_row, bottom]
        .spacing(ctx.sp(spacing::MD))
        .width(Length::Fill);

    modal_panel(t, t.foreground, modal_w, body.into())
}

fn about_link_row<'a>(
    ctx: ViewCtx<'a>,
    label: &str,
    caption: &str,
    url: &'static str,
) -> Element<'a, Message> {
    let t = ctx.theme;
    let fs_caption = ctx.px(font::CAPTION);
    let content = row![
        container(
            text(label.to_owned())
                .font(MONO_BOLD)
                .size(fs_caption)
                .color(color(t.text_faint())),
        )
        .width(Length::Fixed((90.0 * t.font_scale).round())),
        text(caption.to_owned())
            .font(MONO)
            .size(fs_caption)
            .color(color(t.blue))
            .width(Length::Fill),
        text("↗").font(MONO).size(fs_caption).color(color(t.text_faint())),
    ]
    .spacing(ctx.sp(spacing::MD))
    .align_y(Alignment::Center);

    button(content)
        .width(Length::Fill)
        .padding([ctx.sp(spacing::SM), ctx.sp(spacing::MD)])
        .on_press(Message::OpenAboutUrl(url))
        .style(style::about_link_style(t))
        .into()
}
