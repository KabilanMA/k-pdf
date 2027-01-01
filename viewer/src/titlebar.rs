//! A custom title bar styled natively for each operating system:
//! - **macOS**: uses the native macOS title bar and its famous colorful
//!   traffic-light buttons (`NATIVE = true`).
//! - **Windows**: Windows 11 Fluent full-height rectangular caption buttons
//!   (46 px wide, flush top-right corner, `#C42B1C` red close hover, thin
//!   Fluent geometry).
//! - **Linux**: GNOME / libadwaita circular pill caption buttons (12 px
//!   radius circles with red hover on close).

/// Whether the system draws the window's title bar (macOS).
pub const NATIVE: bool = cfg!(target_os = "macos");

use eframe::egui::{
    self, Color32, CursorIcon, Id, Pos2, Rect, ResizeDirection, Sense, Stroke, StrokeKind, Vec2, ViewportCommand,
};

/// Width of the invisible resize border around the window.
const RESIZE_BORDER: f32 = 6.0;

#[cfg(windows)]
const BUTTON_WIDTH: f32 = 46.0;
#[cfg(not(windows))]
const BUTTON_WIDTH: f32 = 32.0;

/// Padding between the rightmost window button and the right edge of the window.
/// Windows 11 caption buttons sit flush in the top-right corner; GNOME circles
/// keep a small margin.
pub const RIGHT_PAD: f32 = if NATIVE || cfg!(windows) { 0.0 } else { 6.0 };

/// Width of the minimize / maximize / close buttons together.
pub const BUTTONS_WIDTH: f32 = if NATIVE { 0.0 } else { 3.0 * BUTTON_WIDTH };

fn is_maximized(ctx: &egui::Context) -> bool {
    ctx.input(|i| i.viewport().maximized.unwrap_or(false))
}

#[cfg(not(target_os = "macos"))]
fn is_focused(ctx: &egui::Context) -> bool {
    ctx.input(|i| i.viewport().focused.unwrap_or(true))
}

/// Makes `rect` (the title bar) move the window when dragged and toggle
/// maximization on double-click. Call before adding the bar's widgets so
/// they stay clickable.
pub fn drag_area(ui: &mut egui::Ui, rect: Rect) {
    if NATIVE {
        return;
    }
    let response = ui.interact(rect, ui.id().with("titlebar-drag"), Sense::click_and_drag());
    if response.double_clicked() {
        let maximized = is_maximized(ui.ctx());
        ui.ctx().send_viewport_cmd(ViewportCommand::Maximized(!maximized));
    } else if response.drag_started_by(egui::PointerButton::Primary) {
        ui.ctx().send_viewport_cmd(ViewportCommand::StartDrag);
    }
}

/// Minimize, maximize/restore, and close buttons, right-aligned in `ui` and
/// styled for the host operating system.
pub fn window_buttons(ui: &mut egui::Ui) {
    #[cfg(target_os = "macos")]
    {
        let _ = ui;
    }
    #[cfg(not(target_os = "macos"))]
    {
        let ctx = ui.ctx().clone();
        let maximized = is_maximized(&ctx);
        let focused = is_focused(&ctx);
        ui.spacing_mut().item_spacing.x = 0.0;

        // Laid out right-to-left: close on the far right.
        if caption_button(ui, Icon::Close, "Close", focused).clicked() {
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
        let (max_icon, max_tip) = if maximized { (Icon::Restore, "Restore") } else { (Icon::Maximize, "Maximize") };
        if caption_button(ui, max_icon, max_tip, focused).clicked() {
            ctx.send_viewport_cmd(ViewportCommand::Maximized(!maximized));
        }
        if caption_button(ui, Icon::Minimize, "Minimize", focused).clicked() {
            ctx.send_viewport_cmd(ViewportCommand::Minimized(true));
        }
    }
}

#[cfg(not(target_os = "macos"))]
#[derive(Clone, Copy, PartialEq)]
enum Icon {
    Minimize,
    Maximize,
    Restore,
    Close,
}

/// Windows 11 Fluent caption button: full-height rectangle, flush to the top
/// edge, `#C42B1C` red fill on Close hover, crisp 1.1 px Fluent geometry.
#[cfg(windows)]
fn caption_button(ui: &mut egui::Ui, icon: Icon, tooltip: &str, focused: bool) -> egui::Response {
    let h = ui.max_rect().height().clamp(30.0, 48.0);
    let (rect, response) = ui.allocate_exact_size(Vec2::new(BUTTON_WIDTH, h), Sense::click());
    let visuals = ui.visuals();
    let dark = visuals.dark_mode;
    let hovered = response.hovered();
    let pressed = response.is_pointer_button_down_on();

    let bg = match (icon, hovered, pressed) {
        (Icon::Close, _, true) => Color32::from_rgb(178, 38, 25),
        (Icon::Close, true, false) => Color32::from_rgb(196, 43, 28),
        (_, _, true) if dark => Color32::from_rgba_unmultiplied(255, 255, 255, 26),
        (_, _, true) => Color32::from_rgba_unmultiplied(0, 0, 0, 24),
        (_, true, false) if dark => Color32::from_rgba_unmultiplied(255, 255, 255, 16),
        (_, true, false) => Color32::from_rgba_unmultiplied(0, 0, 0, 14),
        _ => Color32::TRANSPARENT,
    };
    let painter = ui.painter();
    if bg != Color32::TRANSPARENT {
        painter.rect_filled(rect, 0.0, bg);
    }

    let base_fg = visuals.text_color();
    let fg = if icon == Icon::Close && (hovered || pressed) {
        Color32::WHITE
    } else if !focused && !hovered {
        base_fg.gamma_multiply(0.55)
    } else {
        base_fg
    };
    let stroke = Stroke::new(1.1, fg);
    let c = rect.center();
    match icon {
        Icon::Minimize => {
            painter.line_segment([Pos2::new(c.x - 5.0, c.y), Pos2::new(c.x + 5.0, c.y)], stroke);
        }
        Icon::Maximize => {
            let r = Rect::from_center_size(c, Vec2::splat(9.5));
            painter.rect_stroke(r, 1.5, stroke, StrokeKind::Inside);
        }
        Icon::Restore => {
            // Front rounded square + peeking top-right hook (Windows 11 style).
            let front = Rect::from_center_size(c + Vec2::new(-1.0, 1.0), Vec2::splat(7.6));
            painter.rect_stroke(front, 1.2, stroke, StrokeKind::Inside);
            let bx0 = front.left() + 2.0;
            let by0 = front.top() - 2.0;
            let bx1 = front.right() + 2.0;
            let by1 = front.bottom() - 2.0;
            painter.line_segment([Pos2::new(bx0, by0), Pos2::new(bx1, by0)], stroke);
            painter.line_segment([Pos2::new(bx1, by0), Pos2::new(bx1, by1)], stroke);
        }
        Icon::Close => {
            let s = 4.6;
            painter.line_segment([c + Vec2::new(-s, -s), c + Vec2::new(s, s)], stroke);
            painter.line_segment([c + Vec2::new(s, -s), c + Vec2::new(-s, s)], stroke);
        }
    }
    response.on_hover_text(tooltip)
}

/// Linux GNOME / libadwaita caption button: 12 px radius circular pill with
/// subtle neutral surface at rest, stronger hover/press, and red Close hover.
#[cfg(all(unix, not(target_os = "macos")))]
fn caption_button(ui: &mut egui::Ui, icon: Icon, tooltip: &str, focused: bool) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::new(BUTTON_WIDTH, 30.0), Sense::click());
    let visuals = ui.visuals();
    let p = crate::theme::of(visuals);
    let hovered = response.hovered();
    let pressed = response.is_pointer_button_down_on();

    let bg = match (icon, hovered, pressed) {
        (Icon::Close, _, true) => Color32::from_rgb(192, 43, 43),
        (Icon::Close, true, false) => Color32::from_rgb(224, 60, 60),
        (_, true, true) => p.pressed.gamma_multiply(1.4),
        (_, true, false) => p.pressed,
        _ if focused => p.hover,
        _ => Color32::TRANSPARENT,
    };
    let painter = ui.painter();
    if bg != Color32::TRANSPARENT {
        painter.circle_filled(rect.center(), 12.0, bg);
    }

    let base_fg = visuals.text_color();
    let fg = if icon == Icon::Close && (hovered || pressed) {
        Color32::WHITE
    } else if !focused && !hovered {
        base_fg.gamma_multiply(0.55)
    } else {
        base_fg
    };
    let stroke = Stroke::new(1.3, fg);
    let c = rect.center();
    let s = 3.7;
    match icon {
        Icon::Minimize => {
            painter.line_segment([Pos2::new(c.x - s, c.y), Pos2::new(c.x + s, c.y)], stroke);
        }
        Icon::Maximize => {
            let r = Rect::from_center_size(c, Vec2::splat(2.0 * s));
            painter.rect_stroke(r, 1.0, stroke, StrokeKind::Inside);
        }
        Icon::Restore => {
            let front = Rect::from_center_size(c + Vec2::new(-1.0, 1.0), Vec2::splat(1.6 * s));
            painter.rect_stroke(front, 0.8, stroke, StrokeKind::Inside);
            let bx0 = front.left() + 2.0;
            let by0 = front.top() - 2.0;
            let bx1 = front.right() + 2.0;
            let by1 = front.bottom() - 2.0;
            painter.line_segment([Pos2::new(bx0, by0), Pos2::new(bx1, by0)], stroke);
            painter.line_segment([Pos2::new(bx1, by0), Pos2::new(bx1, by1)], stroke);
        }
        Icon::Close => {
            painter.line_segment([c + Vec2::new(-s, -s), c + Vec2::new(s, s)], stroke);
            painter.line_segment([c + Vec2::new(s, -s), c + Vec2::new(-s, s)], stroke);
        }
    }
    response.on_hover_text(tooltip)
}

/// Lets the user resize the undecorated window by dragging its edges, and
/// draws a thin border so the window stands out from what's behind it.
/// Call at the start of each frame.
pub fn resize_edges(ctx: &egui::Context) {
    if NATIVE {
        return;
    }
    let rect = ctx.content_rect();
    let border_color = ctx.global_style().visuals.widgets.noninteractive.bg_stroke.color;
    ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, Id::new("window-border")))
        .rect_stroke(rect, 0.0, Stroke::new(1.0, border_color), StrokeKind::Inside);

    if is_maximized(ctx) {
        return;
    }
    let Some(pos) = ctx.input(|i| i.pointer.hover_pos()) else { return };
    let left = pos.x - rect.left() < RESIZE_BORDER;
    let right = rect.right() - pos.x < RESIZE_BORDER;
    let top = pos.y - rect.top() < RESIZE_BORDER;
    let bottom = rect.bottom() - pos.y < RESIZE_BORDER;
    let (dir, cursor) = match (left, right, top, bottom) {
        (true, _, true, _) => (ResizeDirection::NorthWest, CursorIcon::ResizeNwSe),
        (_, true, _, true) => (ResizeDirection::SouthEast, CursorIcon::ResizeNwSe),
        (_, true, true, _) => (ResizeDirection::NorthEast, CursorIcon::ResizeNeSw),
        (true, _, _, true) => (ResizeDirection::SouthWest, CursorIcon::ResizeNeSw),
        (true, ..) => (ResizeDirection::West, CursorIcon::ResizeHorizontal),
        (_, true, ..) => (ResizeDirection::East, CursorIcon::ResizeHorizontal),
        (_, _, true, _) => (ResizeDirection::North, CursorIcon::ResizeVertical),
        (_, _, _, true) => (ResizeDirection::South, CursorIcon::ResizeVertical),
        _ => return,
    };
    ctx.set_cursor_icon(cursor);
    if ctx.input(|i| i.pointer.primary_pressed()) {
        ctx.send_viewport_cmd(ViewportCommand::BeginResize(dir));
    }
}
