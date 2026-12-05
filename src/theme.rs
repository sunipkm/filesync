//! Visual theme (shared look with kicad-auto-importer): Phosphor icon
//! font, dark visuals with a blue accent, and slightly larger, rounder
//! widgets than egui's defaults so they're comfortable on HiDPI screens.

use egui::{Color32, CornerRadius, FontFamily, FontId, Stroke, TextStyle};

pub const ACCENT: Color32 = Color32::from_rgb(0x4f, 0x9d, 0xff);
pub const ACCENT_DIM: Color32 = Color32::from_rgb(0x2b, 0x54, 0x8a);
pub const TITLE_BAR_BG: Color32 = Color32::from_rgb(0x1b, 0x1e, 0x24);
pub const SIDEBAR_BG: Color32 = Color32::from_rgb(0x20, 0x23, 0x2a);
pub const CARD_BG: Color32 = Color32::from_rgb(0x2a, 0x2e, 0x36);
pub const DANGER: Color32 = Color32::from_rgb(0xe0, 0x5a, 0x5a);
pub const OK: Color32 = Color32::from_rgb(0x4c, 0xd1, 0x7a);
pub const WARN: Color32 = Color32::from_rgb(0xe8, 0xb3, 0x4b);

pub fn install(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    egui_phosphor::add_to_fonts(&mut fonts, egui_phosphor::Variant::Regular);
    ctx.set_fonts(fonts);

    ctx.set_visuals(visuals());
    ctx.global_style_mut(|style| {
        style.spacing.button_padding = egui::vec2(14.0, 8.0);
        style.spacing.item_spacing = egui::vec2(10.0, 8.0);
        style.spacing.interact_size.y = 30.0;
        style.spacing.icon_spacing = 8.0;

        style.text_styles.insert(
            TextStyle::Heading,
            FontId::new(21.0, FontFamily::Proportional),
        );
        style
            .text_styles
            .insert(TextStyle::Body, FontId::new(14.5, FontFamily::Proportional));
        style.text_styles.insert(
            TextStyle::Button,
            FontId::new(15.0, FontFamily::Proportional),
        );
        style.text_styles.insert(
            TextStyle::Small,
            FontId::new(12.0, FontFamily::Proportional),
        );
        style.text_styles.insert(
            TextStyle::Monospace,
            FontId::new(13.5, FontFamily::Monospace),
        );
    });
}

fn visuals() -> egui::Visuals {
    let mut v = egui::Visuals::dark();
    v.override_text_color = None;
    let r = CornerRadius::same(8);
    v.widgets.noninteractive.corner_radius = r;
    v.widgets.inactive.corner_radius = r;
    v.widgets.hovered.corner_radius = r;
    v.widgets.active.corner_radius = r;
    v.widgets.open.corner_radius = r;
    v.window_corner_radius = CornerRadius::same(10);
    v.menu_corner_radius = r;

    v.selection.bg_fill = ACCENT_DIM;
    v.selection.stroke = Stroke::new(1.0_f32, ACCENT);
    v.hyperlink_color = ACCENT;

    v.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, ACCENT);
    v.widgets.active.bg_stroke = Stroke::new(1.0_f32, ACCENT);

    v
}

/// A filled, rounded "primary" button for the single most important
/// action in a row.
pub fn accent_button(text: impl Into<egui::WidgetText>) -> egui::Button<'static> {
    egui::Button::new(text.into())
        .fill(ACCENT_DIM)
        .stroke(Stroke::new(1.0_f32, ACCENT))
        .corner_radius(CornerRadius::same(8))
}

/// A rounded card frame used for device rows and dialogs' sections.
pub fn card() -> egui::Frame {
    egui::Frame::NONE
        .fill(CARD_BG)
        .corner_radius(CornerRadius::same(10))
        .inner_margin(egui::Margin::symmetric(14, 10))
}
