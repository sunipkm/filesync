//! Window chrome (adapted from kicad-auto-importer's custom title bar).
//!
//! - **macOS**: the native window frame, with a transparent title bar and
//!   the content drawn underneath it. That keeps the traffic-light buttons,
//!   resizing from every edge, tiling and full screen, while the app's own
//!   title row (icon + name) still fills the top. winit can't start a
//!   resize programmatically on macOS, so a custom frame can't be resized
//!   there at all.
//! - **Windows/Linux**: an undecorated window with the app's own title bar
//!   (minimize / maximize / close) and invisible resize zones along every
//!   edge and corner, the way other frameless apps do it.

use egui::{Color32, CornerRadius, RichText};
use egui_phosphor::regular as icon;

use crate::theme::{ACCENT, DANGER};

/// Whether the OS draws the window frame (and its buttons).
pub const NATIVE_FRAME: bool = cfg!(target_os = "macos");

pub const BAR_HEIGHT: f32 = if NATIVE_FRAME { 32.0 } else { 36.0 };

/// Room left of the title for macOS's traffic-light buttons.
const TRAFFIC_LIGHTS_WIDTH: f32 = 78.0;

/// Applies the platform's frame style to a viewport.
pub fn configure(viewport: egui::ViewportBuilder) -> egui::ViewportBuilder {
    if NATIVE_FRAME {
        viewport
            .with_decorations(true)
            .with_fullsize_content_view(true)
            .with_titlebar_shown(false)
            .with_title_shown(false)
    } else {
        viewport.with_decorations(false)
    }
}

/// Draws the title bar into the current `ui`. Call it from inside a
/// `Panel::top(...).exact_size(BAR_HEIGHT)`.
pub fn title_bar(ui: &mut egui::Ui, title: &str) {
    let ctx = ui.ctx().clone();
    ui.horizontal(|ui| {
        ui.set_height(BAR_HEIGHT);
        // Exact pixel layout: egui's automatic spacing would push the
        // close button past the window edge.
        ui.spacing_mut().item_spacing.x = 0.0;

        ui.add_space(if NATIVE_FRAME {
            TRAFFIC_LIGHTS_WIDTH
        } else {
            10.0
        });
        ui.label(
            crate::theme::icon(icon::PAPER_PLANE_TILT)
                .size(17.0)
                .color(ACCENT),
        );
        ui.add_space(6.0);
        ui.label(
            RichText::new(title)
                .font(crate::theme::medium(13.5))
                .color(crate::theme::TEXT),
        );

        let button_size = egui::vec2(BAR_HEIGHT, BAR_HEIGHT);
        let controls_width = if NATIVE_FRAME {
            0.0
        } else {
            button_size.x * 3.0
        };
        let drag_width = (ui.available_width() - controls_width).max(0.0);

        let (drag_rect, drag_resp) =
            ui.allocate_exact_size(egui::vec2(drag_width, BAR_HEIGHT), egui::Sense::click());
        let drag_resp = ui.interact(drag_rect, drag_resp.id, egui::Sense::drag());
        if drag_resp.drag_started() {
            ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
        }
        if drag_resp.double_clicked() {
            let maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
        }
        if NATIVE_FRAME {
            return;
        }

        if title_bar_button(ui, icon::MINUS, button_size).clicked() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
        }
        let maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
        let maximize_icon = if maximized {
            icon::CORNERS_IN
        } else {
            icon::SQUARE
        };
        if title_bar_button(ui, maximize_icon, button_size).clicked() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
        }
        if title_bar_button_colored(ui, icon::X, button_size, DANGER).clicked() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    });
}

fn title_bar_button(ui: &mut egui::Ui, glyph: &str, size: egui::Vec2) -> egui::Response {
    title_bar_button_colored(ui, glyph, size, Color32::from_gray(220))
}

fn title_bar_button_colored(
    ui: &mut egui::Ui,
    glyph: &str,
    size: egui::Vec2,
    hover_color: Color32,
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click());
    let visuals = ui.style().interact(&resp);
    if resp.hovered() {
        ui.painter()
            .rect_filled(rect, CornerRadius::ZERO, visuals.bg_fill);
    }
    let color = if resp.hovered() {
        hover_color
    } else {
        Color32::from_gray(190)
    };
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        glyph,
        crate::theme::icon_font(14.0),
        color,
    );
    resp
}

/// Windows/Linux: invisible resize zones along the window's edges (6 pt)
/// and larger ones at the corners (12 pt), with the matching cursors. Call
/// it last in the frame so its cursor wins over the widgets underneath. A
/// no-op where the OS draws the frame, or while maximized.
pub fn resize_edges(ctx: &egui::Context) {
    if NATIVE_FRAME || ctx.input(|i| i.viewport().maximized.unwrap_or(false)) {
        return;
    }
    let Some(pos) = ctx.input(|i| i.pointer.hover_pos()) else {
        return;
    };
    let r = ctx.content_rect();
    const EDGE: f32 = 6.0;
    const CORNER: f32 = 12.0;
    let (dl, dr, dt, db) = (
        pos.x - r.left(),
        r.right() - pos.x,
        pos.y - r.top(),
        r.bottom() - pos.y,
    );
    use egui::{CursorIcon as C, ResizeDirection as D};
    let hit = if dl < CORNER && dt < CORNER {
        Some((D::NorthWest, C::ResizeNwSe))
    } else if dr < CORNER && dt < CORNER {
        Some((D::NorthEast, C::ResizeNeSw))
    } else if dl < CORNER && db < CORNER {
        Some((D::SouthWest, C::ResizeNeSw))
    } else if dr < CORNER && db < CORNER {
        Some((D::SouthEast, C::ResizeNwSe))
    } else if dl < EDGE {
        Some((D::West, C::ResizeHorizontal))
    } else if dr < EDGE {
        Some((D::East, C::ResizeHorizontal))
    } else if dt < EDGE {
        Some((D::North, C::ResizeVertical))
    } else if db < EDGE {
        Some((D::South, C::ResizeVertical))
    } else {
        None
    };
    if let Some((dir, cursor)) = hit {
        ctx.set_cursor_icon(cursor);
        if ctx.input(|i| i.pointer.primary_pressed()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::BeginResize(dir));
        }
    }
}
