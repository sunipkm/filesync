//! Raw RGB triples for the icon glyph and its background tile, kept free
//! of `egui` types so `build.rs` can render the Windows `.ico` without
//! egui as a build-dependency. `TITLE_BAR_BG_RGB` must match
//! `theme::TITLE_BAR_BG` and `ACCENT_RGB` must match `theme::ACCENT`.

pub const ACCENT_RGB: [u8; 3] = [0x4f, 0x9d, 0xff];
pub const TITLE_BAR_BG_RGB: [u8; 3] = [0x1b, 0x1e, 0x24];
