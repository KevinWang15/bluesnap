//! BlueSnap windows and controls use a light surface regardless of OS mode.
use gpui::components::Theme;
use gpui::{App, Div, Styled, Window, WindowAppearance, div, px, rgb, white};

pub const BLUE: u32 = bluesnap_core::THEME_BLUE.to_hex();
pub const LINK: u32 = 0x0964d5;
pub const INK: u32 = 0x232b38;
pub const MUTED: u32 = 0x58687d;
pub const LINE: u32 = 0xe1e7ef;
pub const SOFT: u32 = 0xf0f3f8;
pub const SELECTED: u32 = 0xe6f0ff;
pub const DANGER: u32 = 0xcf243b;

pub fn init(cx: &mut App) {
    let mut theme = Theme::light().with_accent(rgb(BLUE).into());
    theme.background = white();
    theme.foreground = rgb(INK).into();
    theme.muted_foreground = rgb(MUTED).into();
    theme.border = rgb(LINE).into();
    Theme::set_global(theme, cx);
}

pub fn apply(window: &Window) {
    window.set_appearance_override(Some(WindowAppearance::Light));
}

pub fn card() -> Div {
    div().bg(white()).border_1().border_color(rgb(LINE)).rounded(px(10.)).shadow_md().text_color(rgb(INK))
}
