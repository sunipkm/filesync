//! Visual design: palette, typography (Inter, bundled), widget metrics, and
//! the small set of building blocks every view uses (section labels,
//! list rows, status dots, a thin progress bar), so the views stay
//! consistent and dense rather than each inventing its own spacing.

use std::sync::Arc;

use egui::{
    Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Rect, RichText, Sense,
    Stroke, TextStyle, Ui, Vec2,
};

// Palette (dark). Surfaces step up in lightness: base < surface < raised.
pub const BASE: Color32 = Color32::from_rgb(0x15, 0x17, 0x1c);
/// Title bar and sidebar; must match `icon_colors::TITLE_BAR_BG_RGB`.
pub const SURFACE: Color32 = Color32::from_rgb(0x1b, 0x1e, 0x24);
pub const RAISED: Color32 = Color32::from_rgb(0x24, 0x28, 0x2f);
pub const HOVER: Color32 = Color32::from_rgb(0x1e, 0x21, 0x27);
pub const BORDER: Color32 = Color32::from_rgb(0x2a, 0x2e, 0x36);
pub const TEXT: Color32 = Color32::from_rgb(0xe6, 0xe8, 0xec);
pub const TEXT_DIM: Color32 = Color32::from_rgb(0xa0, 0xa6, 0xb1);
pub const TEXT_FAINT: Color32 = Color32::from_rgb(0x6e, 0x75, 0x81);
pub const ACCENT: Color32 = Color32::from_rgb(0x4f, 0x9d, 0xff);
pub const OK: Color32 = Color32::from_rgb(0x3f, 0xb9, 0x50);
pub const WARN: Color32 = Color32::from_rgb(0xd2, 0x99, 0x22);
pub const DANGER: Color32 = Color32::from_rgb(0xf8, 0x51, 0x49);

const RADIUS: u8 = 6;

fn family(name: &str) -> FontFamily {
    FontFamily::Name(name.into())
}

pub fn medium(size: f32) -> FontId {
    FontId::new(size, family("medium"))
}

pub fn semibold(size: f32) -> FontId {
    FontId::new(size, family("semibold"))
}

pub fn install(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    let add = |fonts: &mut FontDefinitions, name: &str, bytes: &'static [u8]| {
        fonts
            .font_data
            .insert(name.into(), Arc::new(FontData::from_static(bytes)));
    };
    add(
        &mut fonts,
        "inter",
        include_bytes!("../assets/fonts/Inter-Regular.ttf"),
    );
    add(
        &mut fonts,
        "inter-medium",
        include_bytes!("../assets/fonts/Inter-Medium.ttf"),
    );
    add(
        &mut fonts,
        "inter-semibold",
        include_bytes!("../assets/fonts/Inter-SemiBold.ttf"),
    );
    egui_phosphor::add_to_fonts(&mut fonts, egui_phosphor::Variant::Regular);

    // Inter first; egui's defaults (and Phosphor icons) as fallbacks.
    let fallbacks = fonts.families[&FontFamily::Proportional].clone();
    let chain = |primary: &str| {
        let mut v = vec![primary.to_string()];
        v.extend(fallbacks.iter().cloned());
        v
    };
    fonts
        .families
        .insert(FontFamily::Proportional, chain("inter"));
    fonts
        .families
        .insert(family("medium"), chain("inter-medium"));
    fonts
        .families
        .insert(family("semibold"), chain("inter-semibold"));
    ctx.set_fonts(fonts);

    ctx.set_visuals(visuals());
    ctx.global_style_mut(|style| {
        style.spacing.button_padding = egui::vec2(10.0, 5.0);
        style.spacing.item_spacing = egui::vec2(8.0, 6.0);
        style.spacing.interact_size.y = 28.0;
        style.spacing.icon_spacing = 6.0;
        style.spacing.menu_margin = egui::Margin::same(6);
        // Labels are UI text, not documents: selectable labels swallow
        // clicks meant for the row/button underneath (sidebar, lists).
        // Message text opts back in explicitly.
        style.interaction.selectable_labels = false;
        style.text_styles = [
            (TextStyle::Heading, semibold(18.0)),
            (TextStyle::Body, FontId::new(13.5, FontFamily::Proportional)),
            (TextStyle::Button, medium(13.0)),
            (
                TextStyle::Small,
                FontId::new(11.5, FontFamily::Proportional),
            ),
            (
                TextStyle::Monospace,
                FontId::new(12.0, FontFamily::Monospace),
            ),
        ]
        .into();
    });
}

fn visuals() -> egui::Visuals {
    let mut v = egui::Visuals::dark();
    let r = CornerRadius::same(RADIUS);
    v.panel_fill = BASE;
    v.window_fill = SURFACE;
    v.window_stroke = Stroke::new(1.0, BORDER);
    v.window_corner_radius = CornerRadius::same(10);
    v.menu_corner_radius = r;
    v.extreme_bg_color = Color32::from_rgb(0x10, 0x12, 0x16); // text fields
    v.faint_bg_color = HOVER;
    v.override_text_color = None;

    let w = &mut v.widgets;
    w.noninteractive.bg_stroke = Stroke::new(1.0, BORDER);
    w.noninteractive.fg_stroke = Stroke::new(1.0, TEXT);
    for (state, fill, text) in [
        (&mut w.inactive, RAISED, TEXT),
        (&mut w.hovered, Color32::from_rgb(0x2d, 0x32, 0x3a), TEXT),
        (&mut w.active, Color32::from_rgb(0x34, 0x3a, 0x43), TEXT),
        (&mut w.open, RAISED, TEXT),
    ] {
        state.bg_fill = fill;
        state.weak_bg_fill = fill;
        state.bg_stroke = Stroke::NONE;
        state.fg_stroke = Stroke::new(1.0, text);
        state.corner_radius = r;
        state.expansion = 0.0;
    }
    w.noninteractive.corner_radius = r;

    v.selection.bg_fill = Color32::from_rgb(0x23, 0x45, 0x70);
    v.selection.stroke = Stroke::new(1.0, ACCENT);
    v.hyperlink_color = ACCENT;
    v
}

/// The single most important action in a view.
pub fn primary(text: impl Into<String>) -> egui::Button<'static> {
    egui::Button::new(RichText::new(text.into()).color(Color32::WHITE))
        .fill(Color32::from_rgb(0x2f, 0x7c, 0xe6))
        .corner_radius(CornerRadius::same(RADIUS))
}

/// A borderless, background-less button for secondary actions in rows.
pub fn ghost(text: impl Into<String>) -> egui::Button<'static> {
    egui::Button::new(RichText::new(text.into()).color(TEXT_DIM)).frame_when_inactive(false)
}

/// Small uppercase section label, optionally with a count.
pub fn section(ui: &mut Ui, title: &str, count: Option<usize>) {
    ui.add_space(14.0);
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(title.to_uppercase())
                .font(medium(11.0))
                .color(TEXT_FAINT),
        );
        if let Some(n) = count {
            ui.label(
                RichText::new(n.to_string())
                    .font(medium(11.0))
                    .color(TEXT_FAINT),
            );
        }
    });
    ui.add_space(2.0);
}

pub fn status_dot(ui: &mut Ui, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(10.0), Sense::hover());
    ui.painter().circle_filled(rect.center(), 4.0, color);
}

/// A full-width list row with hover highlight and a hairline separator.
/// `add` lays out the row's content left-to-right.
pub fn row<R>(ui: &mut Ui, height: f32, add: impl FnOnce(&mut Ui) -> R) -> R {
    row_ex(ui, height, false, true, add).0
}

/// A sidebar navigation item: selectable, no separator.
pub fn nav_item<R>(
    ui: &mut Ui,
    selected: bool,
    add: impl FnOnce(&mut Ui) -> R,
) -> (R, egui::Response) {
    row_ex(ui, 32.0, selected, false, add)
}

/// Like [`row`], but the whole row is clickable and can show as selected.
pub fn row_ex<R>(
    ui: &mut Ui,
    height: f32,
    selected: bool,
    separator: bool,
    add: impl FnOnce(&mut Ui) -> R,
) -> (R, egui::Response) {
    let width = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(width, height), Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    if selected {
        ui.painter().rect_filled(
            rect,
            CornerRadius::same(RADIUS),
            Color32::from_rgb(0x1d, 0x30, 0x4a),
        );
    } else if ui.rect_contains_pointer(rect) {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(RADIUS), HOVER);
    }
    if separator {
        ui.painter().hline(
            rect.x_range().shrink(4.0),
            rect.bottom() - 0.5,
            Stroke::new(1.0, BORDER),
        );
    }
    let inner = rect.shrink2(egui::vec2(10.0, 0.0));
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(inner)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    (add(&mut child), resp)
}

/// Two stacked lines (title + detail) for list rows.
/// Vertically centered within the row (child `vertical` layouts in a
/// horizontal row otherwise hug the top).
pub fn two_line(ui: &mut Ui, title: RichText, detail: RichText) {
    let h = ui.available_height();
    ui.vertical(|ui| {
        ui.add_space(((h - 34.0) / 2.0).max(0.0));
        ui.spacing_mut().item_spacing.y = 1.0;
        ui.label(title);
        ui.label(detail);
    });
}

/// A thin, rounded progress bar spanning the available width.
pub fn progress_bar(ui: &mut Ui, fraction: f32, color: Color32) {
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 4.0), Sense::hover());
    let r = CornerRadius::same(2);
    ui.painter().rect_filled(rect, r, RAISED);
    let filled = Rect::from_min_size(
        rect.min,
        egui::vec2(rect.width() * fraction.clamp(0.0, 1.0), rect.height()),
    );
    if filled.width() > 0.5 {
        ui.painter().rect_filled(filled, r, color);
    }
}

/// The Phosphor icon font as its own family. Icons must use this rather
/// than the text font chain: Inter defines glyphs in the same private-use
/// code points Phosphor uses, so in a mixed chain Inter would win.
fn icon_family() -> FontFamily {
    FontFamily::Name("phosphor".into())
}

pub fn icon(glyph: &str) -> RichText {
    RichText::new(glyph).family(icon_family())
}

pub fn icon_font(size: f32) -> FontId {
    FontId::new(size, icon_family())
}

/// A frameless icon-only button.
pub fn ghost_icon(glyph: &str) -> egui::Button<'static> {
    egui::Button::new(icon(glyph).color(TEXT_DIM)).frame_when_inactive(false)
}

/// A primary button with a leading icon.
pub fn primary_icon(glyph: &str, text: &str) -> egui::Button<'static> {
    egui::Button::new((
        icon(glyph).color(Color32::WHITE),
        RichText::new(text.to_string()).color(Color32::WHITE),
    ))
    .fill(Color32::from_rgb(0x2f, 0x7c, 0xe6))
    .corner_radius(CornerRadius::same(RADIUS))
}

pub fn faint(text: impl Into<String>) -> RichText {
    RichText::new(text.into()).color(TEXT_FAINT).small()
}

pub fn dim(text: impl Into<String>) -> RichText {
    RichText::new(text.into()).color(TEXT_DIM)
}
