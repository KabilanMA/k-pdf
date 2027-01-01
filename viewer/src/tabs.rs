//! Horizontal browser-style tab bar for switching between multiple open files.
//!
//! Sits at the top of the window (doubling as the title bar on Linux and
//! Windows, with the window buttons on the right and draggable empty space).
//! Tabs shrink smoothly as more files are opened, then scroll horizontally
//! with arrow buttons and the mouse wheel once they reach their minimum width.
//! Dragging a tab reorders it; clicking `×` or middle-clicking closes it;
//! right-clicking opens a menu (close, close others, close to the right).

use eframe::egui::{
    self, Color32, CornerRadius, CursorIcon, FontId, Id, PointerButton, Pos2, Rect, Sense, Shape, Stroke, StrokeKind,
    Vec2,
};

use crate::icons::{self, Icon};
use crate::{theme, titlebar};

/// Height of the tab strip.
pub const HEIGHT: f32 = 38.0;
const TAB_MAX_WIDTH: f32 = 220.0;
const TAB_MIN_WIDTH: f32 = 124.0;
const TAB_TOP_MARGIN: f32 = 5.0;
const NEW_BUTTON_SIZE: f32 = 28.0;
const SCROLL_BUTTON_WIDTH: f32 = 24.0;
/// Guaranteed draggable gap between the `+` button and the window buttons.
const MIN_DRAG_SPACE: f32 = if titlebar::NATIVE { 8.0 } else { 40.0 };
const DRAG_THRESHOLD: f32 = 5.0;

/// What kind of document a tab holds (controls its small leading icon).
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum TabKind {
    Pdf,
    Protected,
    Images,
    Empty,
}

/// Read-only display metadata for one tab.
pub struct TabMeta<'a> {
    pub id: u64,
    pub title: &'a str,
    pub tooltip: String,
    pub kind: TabKind,
    pub modified: bool,
    pub busy: bool,
}

/// Something the user did in the tab bar this frame.
#[derive(Debug, PartialEq, Eq)]
pub enum TabAction {
    Select(usize),
    Close(usize),
    CloseOthers(usize),
    CloseRight(usize),
    NewTab,
    Move { from: usize, to: usize },
}

#[derive(Clone, Copy)]
struct DragState {
    id: u64,
    press_x: f32,
    grab_offset: f32,
    active: bool,
}

#[derive(Default)]
pub struct TabBar {
    scroll_x: f32,
    last_active: Option<u64>,
    dragging: Option<DragState>,
}

/// Computes `(tab_width, viewport_width, overflow)` for `count` tabs in
/// `max_strip_w` horizontal points (the room available for tabs, optional
/// scroll buttons, and the `+` button).
fn layout_metrics(count: usize, max_strip_w: f32) -> (f32, f32, bool) {
    if count == 0 {
        return (TAB_MAX_WIDTH, 0.0, false);
    }
    let no_scroll_space = (max_strip_w - NEW_BUTTON_SIZE - 6.0).max(0.0);
    if count as f32 * TAB_MIN_WIDTH <= no_scroll_space {
        let w = (no_scroll_space / count as f32).clamp(TAB_MIN_WIDTH, TAB_MAX_WIDTH);
        (w, count as f32 * w, false)
    } else {
        let vp = (max_strip_w - NEW_BUTTON_SIZE - 6.0 - 2.0 * SCROLL_BUTTON_WIDTH - 4.0).max(TAB_MIN_WIDTH);
        (TAB_MIN_WIDTH, vp, true)
    }
}

/// Keeps `[tab_left, tab_right]` inside `[scroll_x, scroll_x + viewport_w]`.
fn scroll_into_view(scroll_x: f32, tab_left: f32, tab_right: f32, viewport_w: f32, max_scroll: f32) -> f32 {
    let mut s = scroll_x.clamp(0.0, max_scroll);
    if tab_left < s {
        s = tab_left;
    } else if tab_right > s + viewport_w {
        s = tab_right - viewport_w;
    }
    s.clamp(0.0, max_scroll)
}

impl TabBar {
    /// Draws the horizontal tab bar (including the window buttons on the
    /// right on Linux/Windows) and returns the user's action, if any.
    pub fn show(&mut self, ui: &mut egui::Ui, tabs: &[TabMeta<'_>], active: usize) -> Option<TabAction> {
        let bar = ui.max_rect();
        let p = theme::palette(ui);

        // Empty space moves the window and double-click maximizes it.
        titlebar::drag_area(ui, bar);

        // Hairline along the bottom; the active tab paints over its own
        // segment so it connects seamlessly to the toolbar below.
        ui.painter().hline(bar.x_range(), bar.bottom() - 0.5, Stroke::new(1.0, p.border));

        // Window buttons pinned on the right.
        if !titlebar::NATIVE {
            let buttons = Rect::from_min_max(
                Pos2::new(bar.right() - titlebar::BUTTONS_WIDTH - titlebar::RIGHT_PAD, bar.top()),
                bar.max,
            );
            ui.scope_builder(
                egui::UiBuilder::new().max_rect(buttons).layout(egui::Layout::right_to_left(egui::Align::Center)),
                |ui| {
                    if titlebar::RIGHT_PAD > 0.0 {
                        ui.add_space(titlebar::RIGHT_PAD);
                    }
                    titlebar::window_buttons(ui);
                },
            );
        }

        let strip_left = bar.left() + 8.0;
        let strip_right = (bar.right() - titlebar::BUTTONS_WIDTH - MIN_DRAG_SPACE).max(strip_left);
        let max_strip_w = (strip_right - strip_left).max(0.0);
        let (tab_w, viewport_w, overflow) = layout_metrics(tabs.len(), max_strip_w);
        let content_w = tabs.len() as f32 * tab_w;
        let max_scroll = (content_w - viewport_w).max(0.0);

        // When the active tab changes, make sure it is visible.
        let active_id = tabs.get(active).map(|t| t.id);
        if active_id != self.last_active {
            self.last_active = active_id;
            if overflow {
                let left = active as f32 * tab_w;
                self.scroll_x = scroll_into_view(self.scroll_x, left, left + tab_w, viewport_w, max_scroll);
            }
        }
        if !overflow {
            self.scroll_x = 0.0;
        } else {
            self.scroll_x = self.scroll_x.clamp(0.0, max_scroll);
        }

        let mut x = strip_left;
        let tab_top = bar.top() + TAB_TOP_MARGIN;
        let tab_bottom = bar.bottom();

        // Left scroll button when overflowing.
        if overflow {
            let rect = Rect::from_min_max(Pos2::new(x, tab_top), Pos2::new(x + SCROLL_BUTTON_WIDTH, tab_bottom - 3.0));
            if small_icon_button(ui, rect, Icon::Left, self.scroll_x > 0.5, "Scroll tabs left") {
                self.scroll_x = (self.scroll_x - tab_w * 1.5).max(0.0);
            }
            x += SCROLL_BUTTON_WIDTH + 2.0;
        }

        let viewport_rect = Rect::from_min_max(Pos2::new(x, bar.top()), Pos2::new(x + viewport_w, bar.bottom()));

        // Mouse wheel scrolls the tab strip horizontally when overflowing.
        if overflow && ui.rect_contains_pointer(viewport_rect) {
            let delta = ui.input(|i| i.smooth_scroll_delta);
            let d = if delta.x.abs() > delta.y.abs() { delta.x } else { delta.y };
            if d != 0.0 {
                self.scroll_x = (self.scroll_x - d).clamp(0.0, max_scroll);
            }
        }

        let mut action: Option<TabAction> = None;

        // End drag cleanly if pointer was released or dragged tab vanished.
        let primary_down = ui.input(|i| i.pointer.primary_down());
        if !primary_down {
            self.dragging = None;
        }
        let dragged_idx = self.dragging.and_then(|d| tabs.iter().position(|t| t.id == d.id));
        if self.dragging.is_some() && dragged_idx.is_none() {
            self.dragging = None;
        }

        // Update active drag: threshold check, reorder, and edge auto-scroll.
        let pointer_x = ui.input(|i| i.pointer.interact_pos()).map(|pos| pos.x);
        if let (Some(drag), Some(from), Some(px)) = (&mut self.dragging, dragged_idx, pointer_x) {
            if !drag.active && (px - drag.press_x).abs() >= DRAG_THRESHOLD {
                drag.active = true;
            }
            if drag.active {
                if overflow {
                    if px < viewport_rect.left() + 24.0 && self.scroll_x > 0.0 {
                        self.scroll_x = (self.scroll_x - 8.0).max(0.0);
                        ui.ctx().request_repaint();
                    } else if px > viewport_rect.right() - 24.0 && self.scroll_x < max_scroll {
                        self.scroll_x = (self.scroll_x + 8.0).min(max_scroll);
                        ui.ctx().request_repaint();
                    }
                }
                let center_in_content = (px - drag.grab_offset + tab_w * 0.5) - viewport_rect.left() + self.scroll_x;
                let to = (center_in_content / tab_w).floor().clamp(0.0, (tabs.len() - 1) as f32) as usize;
                if to != from {
                    action = Some(TabAction::Move { from, to });
                }
            }
        }

        let drag_active_id = self.dragging.filter(|d| d.active).map(|d| d.id);

        // Draw tabs inside the clipped viewport.
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(viewport_rect));
        child.set_clip_rect(viewport_rect.intersect(ui.clip_rect()));

        let hover_pos = child.input(|i| i.pointer.hover_pos());
        let hovered_idx = if drag_active_id.is_none() {
            hover_pos
                .filter(|pos| viewport_rect.contains(*pos))
                .and_then(|pos| {
                    let idx = ((pos.x - viewport_rect.left() + self.scroll_x) / tab_w).floor();
                    (idx >= 0.0 && (idx as usize) < tabs.len()).then_some(idx as usize)
                })
        } else {
            None
        };

        for (i, tab) in tabs.iter().enumerate() {
            if Some(tab.id) == drag_active_id {
                continue; // drawn floating on top afterwards
            }
            let left = viewport_rect.left() + i as f32 * tab_w - self.scroll_x;
            let right = left + tab_w;
            if right < viewport_rect.left() - 2.0 || left > viewport_rect.right() + 2.0 {
                continue;
            }
            let rect = Rect::from_min_max(Pos2::new(left, tab_top), Pos2::new(right, tab_bottom));
            let is_active = i == active;

            // Subtle divider between adjacent inactive, unhovered tabs.
            if i > 0
                && !is_active
                && i - 1 != active
                && hovered_idx != Some(i)
                && hovered_idx != Some(i - 1)
                && tabs.get(i - 1).map(|t| t.id) != drag_active_id
            {
                let cy = (tab_top + tab_bottom - 3.0) * 0.5;
                child.painter().vline(left, (cy - 8.0)..=(cy + 8.0), Stroke::new(1.0, p.border));
            }

            if let Some(a) = self.draw_tab(&mut child, tab, i, tabs.len(), rect, is_active, false) {
                action = Some(a);
            }
        }

        // Floating dragged tab on top.
        if let (Some(drag), Some(idx), Some(px)) = (self.dragging.filter(|d| d.active), dragged_idx, pointer_x) {
            let left = (px - drag.grab_offset).clamp(viewport_rect.left(), (viewport_rect.right() - tab_w).max(viewport_rect.left()));
            let rect = Rect::from_min_max(Pos2::new(left, tab_top), Pos2::new(left + tab_w, tab_bottom));
            self.draw_tab(&mut child, &tabs[idx], idx, tabs.len(), rect, idx == active, true);
        }

        x += viewport_w;

        // Right scroll button when overflowing.
        if overflow {
            x += 2.0;
            let rect = Rect::from_min_max(Pos2::new(x, tab_top), Pos2::new(x + SCROLL_BUTTON_WIDTH, tab_bottom - 3.0));
            if small_icon_button(ui, rect, Icon::Right, self.scroll_x < max_scroll - 0.5, "Scroll tabs right") {
                self.scroll_x = (self.scroll_x + tab_w * 1.5).min(max_scroll);
            }
            x += SCROLL_BUTTON_WIDTH;
        }

        // "+" New tab button immediately after the last tab (or right scroll button).
        x += 4.0;
        let new_rect = Rect::from_center_size(
            Pos2::new(x + NEW_BUTTON_SIZE * 0.5, (tab_top + tab_bottom - 2.0) * 0.5),
            Vec2::splat(NEW_BUTTON_SIZE),
        );
        if new_rect.right() <= bar.right() - titlebar::BUTTONS_WIDTH - 4.0
            && small_icon_button(ui, new_rect, Icon::Plus, true, "New tab (Ctrl+T)")
        {
            action = Some(TabAction::NewTab);
        }

        action
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_tab(
        &mut self,
        ui: &mut egui::Ui,
        tab: &TabMeta<'_>,
        index: usize,
        total: usize,
        rect: Rect,
        is_active: bool,
        is_dragged: bool,
    ) -> Option<TabAction> {
        let p = theme::palette(ui);
        let close_size = 20.0;
        let tab_center_y = if is_active { rect.center().y } else { (rect.top() + rect.bottom() - 3.0) * 0.5 };
        let close_rect = Rect::from_center_size(
            Pos2::new(rect.right() - 15.0, tab_center_y),
            Vec2::splat(close_size),
        );

        let id = Id::new(("tab", tab.id));
        let tab_resp = if is_dragged {
            None
        } else {
            Some(ui.interact(rect, id, Sense::click_and_drag()))
        };

        let hovered = tab_resp.as_ref().is_some_and(|r| r.hovered());
        let show_close = is_active || is_dragged || hovered || rect.width() >= 120.0;

        let close_resp = if show_close && !is_dragged {
            Some(ui.interact(close_rect, id.with("close"), Sense::click()))
        } else {
            None
        };
        let close_hovered = close_resp.as_ref().is_some_and(|r| r.hovered());
        let tab_hovered = hovered || close_hovered;

        let painter = ui.painter();

        // Tab background shape.
        if is_active || is_dragged {
            let radius = CornerRadius { nw: 8, ne: 8, sw: 0, se: 0 };
            if is_dragged {
                painter.add(
                    egui::epaint::Shadow { offset: [0, 2], blur: 10, spread: 0, color: p.shadow }.as_shape(rect, radius),
                );
            }
            painter.rect(rect, radius, p.panel, Stroke::new(1.0, p.border), StrokeKind::Inside);
            // Erase the bottom stroke so the active tab flows seamlessly into the toolbar.
            let seam = Rect::from_min_max(
                Pos2::new(rect.left() + 1.0, rect.bottom() - 1.5),
                Pos2::new(rect.right() - 1.0, rect.bottom() + 0.5),
            );
            painter.rect_filled(seam, 0.0, p.panel);
        } else if tab_hovered {
            let pill = Rect::from_min_max(
                Pos2::new(rect.left() + 2.0, rect.top() + 1.0),
                Pos2::new(rect.right() - 2.0, rect.bottom() - 4.0),
            );
            painter.rect_filled(pill, CornerRadius::same(7), p.hover);
        }

        // Leading icon or status dot.
        let icon_center = Pos2::new(rect.left() + 16.0, tab_center_y);
        if tab.busy {
            let t = ui.input(|i| i.time) as f32;
            paint_spinner(painter, icon_center, 5.5, t, p.accent);
            ui.ctx().request_repaint_after(crate::FRAME);
        } else if tab.modified {
            painter.circle_filled(icon_center, 3.8, p.accent);
        } else {
            let icon = match tab.kind {
                TabKind::Pdf => Icon::Document,
                TabKind::Protected => Icon::Lock,
                TabKind::Images => Icon::Pages,
                TabKind::Empty => Icon::Plus,
            };
            let color = if is_active { p.text.gamma_multiply(0.85) } else { p.weak };
            icons::paint(painter, Rect::from_center_size(icon_center, Vec2::splat(13.0)), icon, color);
        }

        // Title text (truncated cleanly with ellipsis).
        let text_left = rect.left() + 28.0;
        let text_right = if show_close { close_rect.left() - 4.0 } else { rect.right() - 8.0 };
        let text_w = (text_right - text_left).max(0.0);
        if text_w > 8.0 {
            let text_color = if is_active || tab_hovered { p.text } else { p.weak };
            let mut job = egui::text::LayoutJob::default();
            job.append(tab.title, 0.0, egui::TextFormat::simple(FontId::proportional(13.0), text_color));
            job.wrap = egui::text::TextWrapping::truncate_at_width(text_w);
            let galley = painter.layout_job(job);
            let text_pos = Pos2::new(text_left, tab_center_y - galley.size().y * 0.5);
            painter.galley(text_pos, galley, text_color);
        }

        // Close button ("×").
        if show_close {
            if close_hovered {
                let bg = if close_resp.as_ref().is_some_and(|r| r.is_pointer_button_down_on()) {
                    p.pressed.gamma_multiply(1.5)
                } else {
                    p.pressed
                };
                painter.rect_filled(close_rect, CornerRadius::same(5), bg);
            }
            let x_color = if close_hovered {
                p.text
            } else if is_active || tab_hovered {
                p.weak
            } else {
                p.weak.gamma_multiply(0.6)
            };
            icons::paint(painter, Rect::from_center_size(close_rect.center(), Vec2::splat(10.0)), Icon::Close, x_color);
        }

        let mut action = None;

        if let Some(close_resp) = close_resp {
            let close_resp = close_resp.on_hover_cursor(CursorIcon::PointingHand).on_hover_text("Close tab (Ctrl+W)");
            if close_resp.clicked() {
                return Some(TabAction::Close(index));
            }
            if close_resp.middle_clicked() {
                return Some(TabAction::Close(index));
            }
        }

        if let Some(resp) = tab_resp {
            if resp.drag_started_by(PointerButton::Primary)
                && !close_hovered
                && let Some(pos) = resp.interact_pointer_pos()
            {
                self.dragging = Some(DragState {
                    id: tab.id,
                    press_x: pos.x,
                    grab_offset: pos.x - rect.left(),
                    active: false,
                });
                if !is_active {
                    action = Some(TabAction::Select(index));
                }
            } else if resp.clicked() && !close_hovered && !is_active {
                action = Some(TabAction::Select(index));
            } else if resp.middle_clicked() {
                action = Some(TabAction::Close(index));
            }

            resp.context_menu(|ui| {
                ui.set_min_width(170.0);
                if ui.add(egui::Button::new("Close tab").shortcut_text("Ctrl+W")).clicked() {
                    action = Some(TabAction::Close(index));
                    ui.close();
                }
                if ui.add_enabled(total > 1, egui::Button::new("Close other tabs")).clicked() {
                    action = Some(TabAction::CloseOthers(index));
                    ui.close();
                }
                if ui.add_enabled(index + 1 < total, egui::Button::new("Close tabs to the right")).clicked() {
                    action = Some(TabAction::CloseRight(index));
                    ui.close();
                }
            });

            if !tab.tooltip.is_empty() && !close_hovered && self.dragging.is_none() {
                resp.on_hover_text(&tab.tooltip);
            }
        }

        action
    }
}

/// Draws a small circular arc spinner for a busy (loading/saving) tab.
fn paint_spinner(painter: &egui::Painter, center: Pos2, radius: f32, time: f32, color: Color32) {
    let start = time * 5.0;
    let span = std::f32::consts::TAU * 0.7;
    let pts: Vec<Pos2> = (0..=12)
        .map(|i| {
            let a = start + span * i as f32 / 12.0;
            Pos2::new(center.x + radius * a.cos(), center.y + radius * a.sin())
        })
        .collect();
    painter.add(Shape::line(pts, Stroke::new(1.5, color)));
}

/// A small square icon button in the tab bar (`+`, `<`, `>`).
fn small_icon_button(ui: &mut egui::Ui, rect: Rect, icon: Icon, enabled: bool, tooltip: &str) -> bool {
    let p = theme::palette(ui);
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let resp = ui.interact(rect, ui.id().with(("tab-btn", icon as u8)), sense);
    let hovered = enabled && resp.hovered();
    let painter = ui.painter();
    if hovered {
        let bg = if resp.is_pointer_button_down_on() { p.pressed } else { p.hover };
        painter.rect_filled(rect, CornerRadius::same(6), bg);
    }
    let color = if !enabled {
        p.weak.gamma_multiply(0.35)
    } else if hovered {
        p.text
    } else {
        p.weak
    };
    icons::paint(painter, Rect::from_center_size(rect.center(), Vec2::splat(13.0)), icon, color);
    let resp = if enabled { resp.on_hover_cursor(CursorIcon::PointingHand) } else { resp };
    resp.on_hover_text(tooltip).clicked()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tab_widths_fit_and_overflow() {
        // Few tabs stay capped at TAB_MAX_WIDTH.
        let (w, vp, overflow) = layout_metrics(2, 800.0);
        assert!(!overflow);
        assert_eq!(w, TAB_MAX_WIDTH);
        assert_eq!(vp, 2.0 * TAB_MAX_WIDTH);

        // Medium count shrinks smoothly between min and max.
        let (w, vp, overflow) = layout_metrics(5, 800.0);
        assert!(!overflow);
        assert!((TAB_MIN_WIDTH..TAB_MAX_WIDTH).contains(&w));
        assert!((vp - 5.0 * w).abs() < 1e-3);

        // Many tabs overflow at TAB_MIN_WIDTH with scroll buttons.
        let (w, vp, overflow) = layout_metrics(20, 800.0);
        assert!(overflow);
        assert_eq!(w, TAB_MIN_WIDTH);
        assert!(vp < 20.0 * w);
    }

    #[test]
    fn scroll_into_view_clamps_both_sides() {
        // Tab to the right of viewport scrolls right.
        assert_eq!(scroll_into_view(0.0, 500.0, 600.0, 300.0, 500.0), 300.0);
        // Tab to the left of viewport scrolls left.
        assert_eq!(scroll_into_view(300.0, 100.0, 200.0, 300.0, 500.0), 100.0);
        // Already visible tab leaves scroll unchanged.
        assert_eq!(scroll_into_view(150.0, 200.0, 300.0, 300.0, 500.0), 150.0);
    }
}
