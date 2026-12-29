//! Glass card (`bg@0.62`, 1 px `fg@0.14`, radius, pad 10), click-swallowing
//! chrome (so overlay backdrop click-outside-to-close only fires outside cards),
//! optional breathing glow outline, modal panel wrapper, and header-strip
//! drag-to-reorder widget.

use std::time::{Duration, Instant};

use iced::advanced::layout::{self, Layout};
use iced::advanced::renderer;
use iced::advanced::widget::{self, tree, Tree};
use iced::advanced::{Clipboard, Renderer as _, Shell, Widget};
use iced::widget::{column, container, row, space, text};
use iced::{mouse, window, Alignment, Border, Element, Event, Length, Point, Rectangle, Size, Theme, Vector};
use infomarchy_core::theme::{font, spacing, Rgba};
use infomarchy_core::OmarchyTheme;

use crate::common::color;
use crate::widgets::meter::ease_out_back;
use crate::widgets::{MONO, MONO_BOLD};

const SNAP_BACK_DURATION: Duration = Duration::from_millis(170);

/// Options for [`card_with_opts`].
#[derive(Debug, Clone, Copy, Default)]
pub struct CardOpts {
    /// Override drag-grip (`⋮⋮`) display. `None` uses [`is_reorderable_title`].
    pub draggable: Option<bool>,
    /// Highlight the `⋮⋮` grip in cyan while dragging.
    pub dragging: bool,
    /// Optional fixed height constraint (`Length::Fill` for flexible bottom cards).
    pub fill_height: bool,
    /// Optional available card width for proactive header-hint elision.
    pub max_width: Option<f32>,
}

/// True for the 8 reorderable cards in `InfoView.qml` (`opsOrder` + `rightOrder`),
/// matching the faint `⋮⋮` header grips in Nathan's live screenshot.
pub fn is_reorderable_title(title: &str) -> bool {
    matches!(
        title.trim().to_ascii_uppercase().as_str(),
        "USAGE & LIMITS"
            | "LOCAL AI"
            | "MACHINE"
            | "UPSTAIRS MACHINE"
            | "MEDIA CONTROLS"
            | "MEDIA"
            | "WHAT CHANGED"
            | "NEXT ACTIONS"
            | "PROJECT HEALTH"
    )
}

/// Standard matte-dark glass card. Keeps full backward compatibility with
/// Wave 2 `cards/` and `charts/` callers while automatically rendering the
/// `⋮⋮` grip on reorderable cards and swallowing chrome clicks.
pub fn card<'a, M: 'a>(theme: &OmarchyTheme, title: &str, hint: &str, body: Element<'a, M>) -> Element<'a, M> {
    card_with_opts(theme, title, hint, CardOpts::default(), body)
}

/// Glass card with explicit [`CardOpts`].
pub fn card_with_opts<'a, M: 'a>(
    theme: &OmarchyTheme,
    title: &str,
    hint: &str,
    opts: CardOpts,
    body: Element<'a, M>,
) -> Element<'a, M> {
    let s = theme.spacing_scale * theme.font_scale;
    let show_grip = opts.draggable.unwrap_or_else(|| is_reorderable_title(title));
    let mut col = column![].spacing(spacing::MD * s);
    if !title.is_empty() {
        let cap_px = theme.font_px(font::CAPTION);
        let upper_title = title.to_uppercase();
        let mut hdr = row![].spacing(spacing::SM * s).align_y(Alignment::Center);
        if show_grip {
            let grip_tone = if opts.dragging { theme.cyan } else { theme.text_faint() };
            hdr = hdr.push(
                text("⋮⋮")
                    .font(MONO)
                    .size(theme.font_px(font::BODY_SMALL))
                    .color(color(grip_tone))
                    .wrapping(text::Wrapping::None),
            );
        }
        hdr = hdr.push(
            text(upper_title.clone())
                .font(MONO_BOLD)
                .size(cap_px)
                .color(color(theme.text_dim()))
                .wrapping(text::Wrapping::None),
        );
        hdr = hdr.push(space::horizontal());
        if !hint.is_empty() {
            let shown_hint = match opts.max_width {
                Some(w) => {
                    let grip_w = if show_grip { 18.0 * theme.font_scale } else { 0.0 };
                    let title_w = crate::widgets::elide::measure_width(&upper_title, cap_px);
                    let avail = (w - spacing::XL * s * 2.0 - grip_w - title_w - spacing::MD * s).max(0.0);
                    crate::widgets::elide::elide_right(hint, avail, cap_px)
                }
                None => hint.to_owned(),
            };
            if !shown_hint.is_empty() {
                hdr = hdr.push(
                    text(shown_hint)
                        .font(MONO)
                        .size(cap_px)
                        .color(color(theme.text_faint()))
                        .wrapping(text::Wrapping::None),
                );
            }
        }
        col = col.push(container(hdr).width(Length::Fill).clip(true));
    }
    col = col.push(body);

    let bg = color(theme.card_bg());
    let border = color(theme.card_border());
    let radius = theme.radius;
    let mut c = container(col)
        .padding(spacing::XL * s)
        .width(Length::Fill)
        .clip(true)
        .style(move |_t| container::Style {
            background: Some(bg.into()),
            border: Border { color: border, width: 1.0, radius: radius.into() },
            ..Default::default()
        });
    if opts.fill_height {
        c = c.height(Length::Fill);
    }
    swallow_clicks(c.into())
}

/// Centered modal panel (`bg@0.97`, 1 px `accent@0.8`, radius, pad 10,
/// swallows clicks so clicking inside never dismisses the modal).
pub fn modal_panel<'a, M: 'a>(
    theme: &OmarchyTheme,
    accent: Rgba,
    width: f32,
    body: Element<'a, M>,
) -> Element<'a, M> {
    let s = theme.spacing_scale * theme.font_scale;
    let bg = color(theme.modal_bg());
    let edge = color(accent.alpha(0.80));
    let radius = theme.radius;
    let panel = container(body)
        .padding(spacing::XL * s)
        .width(Length::Fixed(width.max(160.0)))
        .clip(true)
        .style(move |_t| container::Style {
            background: Some(bg.into()),
            border: Border { color: edge, width: 1.0, radius: radius.into() },
            ..Default::default()
        });
    swallow_clicks(panel.into())
}

/// Breathing outline wrapper (UI_SPEC §3: 2 px border in `tone@alpha`,
/// radius + 3, 1 px padding around the wrapped card).
pub fn glow_outline<'a, M: 'a>(
    content: Element<'a, M>,
    tone: Rgba,
    alpha: f32,
    radius: f32,
) -> Element<'a, M> {
    let edge = color(tone.alpha(alpha.clamp(0.0, 1.0)));
    let r = (radius + 3.0).max(0.0);
    container(content)
        .padding(1)
        .width(Length::Fill)
        .style(move |_t| container::Style {
            background: None,
            border: Border { color: edge, width: 2.0, radius: r.into() },
            ..Default::default()
        })
        .into()
}

/// Wrap any element so unhandled mouse button presses inside its bounds are
/// captured (never falling through to overlay backdrop / empty-desk gestures).
pub fn swallow_clicks<'a, M: 'a>(content: Element<'a, M>) -> Element<'a, M> {
    Element::new(SwallowClick { content })
}

struct SwallowClick<'a, M> {
    content: Element<'a, M>,
}

impl<M> Widget<M, Theme, iced::Renderer> for SwallowClick<'_, M> {
    fn size(&self) -> Size<Length> {
        self.content.as_widget().size()
    }

    fn size_hint(&self) -> Size<Length> {
        self.content.as_widget().size_hint()
    }

    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(&self.content)]
    }

    fn diff(&self, tree: &mut Tree) {
        tree.diff_children(std::slice::from_ref(&self.content));
    }

    fn layout(&mut self, tree: &mut Tree, renderer: &iced::Renderer, limits: &layout::Limits) -> layout::Node {
        self.content.as_widget_mut().layout(&mut tree.children[0], renderer, limits)
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &iced::Renderer,
        operation: &mut dyn widget::Operation,
    ) {
        self.content.as_widget_mut().operate(&mut tree.children[0], layout, renderer, operation);
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &iced::Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, M>,
        viewport: &Rectangle,
    ) {
        self.content.as_widget_mut().update(
            &mut tree.children[0],
            event,
            layout,
            cursor,
            renderer,
            clipboard,
            shell,
            viewport,
        );
        if !shell.is_event_captured()
            && matches!(event, Event::Mouse(mouse::Event::ButtonPressed(_)))
            && cursor.is_over(layout.bounds())
        {
            shell.capture_event();
        }
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        self.content.as_widget().mouse_interaction(&tree.children[0], layout, cursor, viewport, renderer)
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut iced::Renderer,
        theme: &Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        self.content.as_widget().draw(&tree.children[0], renderer, theme, style, layout, cursor, viewport);
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: Layout<'b>,
        renderer: &iced::Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<iced::advanced::overlay::Element<'b, M, Theme, iced::Renderer>> {
        self.content
            .as_widget_mut()
            .overlay(&mut tree.children[0], layout, renderer, viewport, translation)
    }
}

/// Axis for header-bar drag-to-reorder (UI_SPEC §4.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DragAxis {
    Horizontal,
    Vertical,
}

/// Wrap a reorderable card so dragging its header band (`<= header_height` px
/// from top) translates the card live and emits `on_prev` or `on_next` on
/// release when displacement exceeds `min(0.24 * extent, 46 * font_scale)`.
pub fn drag_reorder<'a, M: Clone + 'a>(
    content: Element<'a, M>,
    axis: DragAxis,
    header_height: f32,
    font_scale: f32,
    on_prev: M,
    on_next: M,
) -> Element<'a, M> {
    Element::new(DragReorder { content, axis, header_height, font_scale, on_prev, on_next })
}

#[derive(Debug, Default)]
struct DragState {
    dragging: bool,
    origin: Point,
    offset: f32,
    snap_from: f32,
    snap_started: Option<Instant>,
}

impl DragState {
    fn visual_offset(&self, now: Instant) -> f32 {
        if self.dragging {
            return self.offset;
        }
        if let Some(started) = self.snap_started {
            let elapsed = now.saturating_duration_since(started).as_secs_f32();
            let dur = SNAP_BACK_DURATION.as_secs_f32();
            if elapsed < dur {
                let eased = ease_out_back(elapsed / dur);
                return self.snap_from * (1.0 - eased);
            }
        }
        0.0
    }
}

struct DragReorder<'a, M> {
    content: Element<'a, M>,
    axis: DragAxis,
    header_height: f32,
    font_scale: f32,
    on_prev: M,
    on_next: M,
}

impl<M: Clone> DragReorder<'_, M> {
    fn header_rect(&self, bounds: Rectangle) -> Rectangle {
        Rectangle { height: self.header_height.min(bounds.height), ..bounds }
    }

    fn extent(&self, bounds: Rectangle) -> f32 {
        match self.axis {
            DragAxis::Horizontal => bounds.width,
            DragAxis::Vertical => bounds.height,
        }
    }
}

/// Compute drag threshold per QML (`min(0.24 * extent, 46 * font_scale)`).
pub fn drag_threshold(extent: f32, font_scale: f32) -> f32 {
    (extent * 0.24).min((46.0 * font_scale).round()).max(8.0)
}

impl<M: Clone> Widget<M, Theme, iced::Renderer> for DragReorder<'_, M> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<DragState>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(DragState::default())
    }

    fn size(&self) -> Size<Length> {
        self.content.as_widget().size()
    }

    fn size_hint(&self) -> Size<Length> {
        self.content.as_widget().size_hint()
    }

    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(&self.content)]
    }

    fn diff(&self, tree: &mut Tree) {
        tree.diff_children(std::slice::from_ref(&self.content));
    }

    fn layout(&mut self, tree: &mut Tree, renderer: &iced::Renderer, limits: &layout::Limits) -> layout::Node {
        self.content.as_widget_mut().layout(&mut tree.children[0], renderer, limits)
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &iced::Renderer,
        operation: &mut dyn widget::Operation,
    ) {
        self.content.as_widget_mut().operate(&mut tree.children[0], layout, renderer, operation);
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &iced::Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, M>,
        viewport: &Rectangle,
    ) {
        let state = tree.state.downcast_mut::<DragState>();
        let bounds = layout.bounds();

        if !state.dragging {
            if let Event::Window(window::Event::RedrawRequested(now)) = event
                && let Some(started) = state.snap_started
            {
                if now.saturating_duration_since(started) < SNAP_BACK_DURATION {
                    shell.request_redraw();
                } else {
                    state.snap_started = None;
                    state.snap_from = 0.0;
                }
            }
            // Check header drag grab BEFORE passing to SwallowClick inside `content`,
            // since SwallowClick captures unhandled presses inside bounds.
            if matches!(event, Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)))
                && let Some(pos) = cursor.position_over(self.header_rect(bounds))
            {
                state.dragging = true;
                state.origin = pos;
                state.offset = 0.0;
                state.snap_started = None;
                state.snap_from = 0.0;
                shell.capture_event();
                shell.request_redraw();
                return;
            }
            self.content.as_widget_mut().update(
                &mut tree.children[0],
                event,
                layout,
                cursor,
                renderer,
                clipboard,
                shell,
                viewport,
            );
            return;
        }

        match event {
            Event::Mouse(mouse::Event::CursorMoved { position }) => {
                let raw = match self.axis {
                    DragAxis::Horizontal => position.x - state.origin.x,
                    DragAxis::Vertical => position.y - state.origin.y,
                };
                let max_travel = (self.extent(bounds) * 0.70).max(16.0);
                state.offset = raw.clamp(-max_travel, max_travel);
                shell.capture_event();
                shell.request_redraw();
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
                let threshold = drag_threshold(self.extent(bounds), self.font_scale);
                if state.offset.abs() >= threshold {
                    if state.offset > 0.0 {
                        shell.publish(self.on_next.clone());
                    } else {
                        shell.publish(self.on_prev.clone());
                    }
                    state.snap_started = None;
                    state.snap_from = 0.0;
                } else if state.offset.abs() > 1.0 {
                    state.snap_from = state.offset;
                    state.snap_started = Some(Instant::now());
                }
                state.dragging = false;
                state.offset = 0.0;
                shell.capture_event();
                shell.request_redraw();
            }
            Event::Mouse(mouse::Event::CursorLeft) => {
                // Keep tracking until release (Wayland sends move/release while pressed).
            }
            _ => {}
        }
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        let state = tree.state.downcast_ref::<DragState>();
        if state.dragging {
            return mouse::Interaction::Grabbing;
        }
        let child = self
            .content
            .as_widget()
            .mouse_interaction(&tree.children[0], layout, cursor, viewport, renderer);
        if child != mouse::Interaction::None {
            return child;
        }
        if cursor.is_over(self.header_rect(layout.bounds())) {
            mouse::Interaction::Grab
        } else {
            mouse::Interaction::None
        }
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut iced::Renderer,
        theme: &Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        let state = tree.state.downcast_ref::<DragState>();
        let vis = state.visual_offset(Instant::now());
        if vis.abs() > 0.5 {
            let translation = match self.axis {
                DragAxis::Horizontal => Vector::new(vis, 0.0),
                DragAxis::Vertical => Vector::new(0.0, vis),
            };
            renderer.with_translation(translation, |renderer| {
                self.content
                    .as_widget()
                    .draw(&tree.children[0], renderer, theme, style, layout, cursor, viewport);
            });
        } else {
            self.content
                .as_widget()
                .draw(&tree.children[0], renderer, theme, style, layout, cursor, viewport);
        }
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: Layout<'b>,
        renderer: &iced::Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<iced::advanced::overlay::Element<'b, M, Theme, iced::Renderer>> {
        self.content
            .as_widget_mut()
            .overlay(&mut tree.children[0], layout, renderer, viewport, translation)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reorderable_titles_match_qml() {
        for t in [
            "USAGE & LIMITS",
            "LOCAL AI",
            "MACHINE",
            "UPSTAIRS MACHINE",
            "MEDIA CONTROLS",
            "WHAT CHANGED",
            "NEXT ACTIONS",
            "PROJECT HEALTH",
        ] {
            assert!(is_reorderable_title(t), "expected draggable: {t}");
        }
        for t in ["SWARM BOARD", "LIVE AI SESSIONS", "ACTIVITY · LAST 7 DAYS", "PROCESSES · BTOP + NVTOP", "RECENT TASKS"] {
            assert!(!is_reorderable_title(t), "expected fixed: {t}");
        }
    }

    #[test]
    fn drag_threshold_caps_at_46_fs() {
        assert!((drag_threshold(100.0, 1.0) - 24.0).abs() < 1e-4);
        assert!((drag_threshold(400.0, 1.0) - 46.0).abs() < 1e-4);
        assert!((drag_threshold(400.0, 1.5) - 69.0).abs() < 1e-4);
    }
}
