//! Screen recording from the tray or an existing capture selection.

mod camera;
mod controls;
mod effects;
mod engine;
mod media;
mod review;
mod setup;

use bluesnap_platform::{CapturedWindow, DisplayInfo, PixelRect};
use global_hotkey::hotkey::HotKey;
use gpui::prelude::*;
use gpui::{
    AnyWindowHandle, App, Bounds, Context, Div, TitlebarOptions, WindowBounds, WindowHandle, WindowOptions, div, px,
    rgb, size,
};

use crate::AppState;
pub use controls::{is_pause_shortcut, pause, stop};
pub use setup::setup;

#[derive(Default)]
pub struct Recorder {
    setup: Option<AnyWindowHandle>,
    controls: Option<WindowHandle<controls::Controls>>,
    pause_key: Option<HotKey>,
    pub(super) quit_after_stop: bool,
    options: Options,
}

pub fn busy(cx: &App) -> bool {
    let state = &cx.global::<AppState>().recorder;
    state.setup.is_some() || state.controls.is_some()
}

#[derive(Clone)]
pub struct Target {
    pub display: DisplayInfo,
    pub screen: (i32, i32),
    pub rect: PixelRect,
    pub window: Option<CapturedWindow>,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Format {
    Mp4,
    Gif,
}

impl Format {
    fn extension(self) -> &'static str {
        match self {
            Self::Mp4 => "mp4",
            Self::Gif => "gif",
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Quality {
    Compact,
    Balanced,
    High,
}

#[derive(Clone, Copy, PartialEq)]
enum Cursor {
    Off,
    Normal,
    Large,
}

#[derive(Clone, Copy, PartialEq)]
enum Click {
    Off,
    Ring,
    Filled,
}

#[derive(Clone, Copy, PartialEq)]
enum CameraShape {
    Off,
    Circle,
    Square,
    Full,
}

#[derive(Clone, Copy, PartialEq)]
enum Position {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl Position {
    fn origin(self, w: u32, h: u32, width: u32, height: u32) -> (u32, u32) {
        let dx = w.saturating_sub(width);
        let dy = h.saturating_sub(height);
        let gap = (w.min(h) / 35).min(dx / 2).min(dy / 2);
        let x = if matches!(self, Self::TopLeft | Self::BottomLeft) { gap } else { dx - gap };
        let y = if matches!(self, Self::TopLeft | Self::TopRight) { gap } else { dy - gap };
        (x, y)
    }
}

#[derive(Clone, Copy)]
struct Options {
    format: Format,
    quality: Quality,
    fps: u32,
    max_height: u32,
    countdown: u32,
    mic: bool,
    system: bool,
    mono: bool,
    cursor: Cursor,
    smooth: bool,
    zoom: bool,
    click: Click,
    click_color: u32,
    click_size: f32,
    animate: bool,
    shortcuts: bool,
    light_keys: bool,
    key_position: Position,
    key_size: f32,
    camera: CameraShape,
    camera_position: Position,
    camera_percent: u32,
    scale: f32,
    top: bool,
    hide_desktop: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            format: Format::Mp4,
            quality: Quality::Balanced,
            fps: 30,
            max_height: 1080,
            countdown: 3,
            mic: false,
            system: false,
            mono: false,
            cursor: Cursor::Normal,
            smooth: false,
            zoom: false,
            click: Click::Off,
            click_color: 0x2683ff,
            click_size: 24.,
            animate: true,
            shortcuts: false,
            light_keys: false,
            key_position: Position::BottomLeft,
            key_size: 24.,
            camera: CameraShape::Off,
            camera_position: Position::BottomRight,
            camera_percent: 24,
            scale: 1.,
            top: false,
            hide_desktop: false,
        }
    }
}

impl Options {
    fn output_size(self, (w, h): (u32, u32)) -> (u32, u32) {
        if self.max_height == 0 || h <= self.max_height {
            (w.next_multiple_of(2), h.next_multiple_of(2))
        } else {
            let width = (w as f64 * self.max_height as f64 / h as f64).round() as u32;
            (width.max(2).next_multiple_of(2), self.max_height)
        }
    }
}

fn dialog(title: &'static str, w: f32, h: f32, cx: &App) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size(px(w), px(h)), cx))),
        titlebar: Some(TitlebarOptions { title: Some(title.into()), ..Default::default() }),
        window_min_size: Some(size(px(w), px(370.))),
        ..Default::default()
    }
}

fn row(title: &'static str) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_between()
        .gap(px(10.))
        .min_h(px(32.))
        .child(div().text_sm().child(title))
}

/// Segmented choices shared by the recording and export windows.
fn choices<V: 'static, T: Copy + PartialEq + 'static>(
    title: &'static str,
    value: T,
    items: &[(T, &'static str)],
    change: fn(&mut V, T),
    cx: &mut Context<V>,
) -> Div {
    use gpui::components::ActiveTheme;
    let theme = cx.theme();
    let mut bar = div()
        .flex()
        .items_center()
        .gap(px(2.))
        .p(px(3.))
        .rounded(px(8.))
        .bg(theme.surface)
        .border_1()
        .border_color(theme.border);
    for (i, &(item, label)) in items.iter().enumerate() {
        let active = item == value;
        let hover = theme.border;
        bar = bar.child(
            div()
                .id((title, i))
                .px(px(10.))
                .py(px(4.))
                .text_size(px(13.))
                .rounded(px(5.))
                .cursor_pointer()
                .when(active, |d| d.bg(rgb(0x1677ff)).text_color(gpui::white()))
                .when(!active, |d| d.hover(move |s| s.bg(hover)))
                .child(label)
                .on_click(cx.listener(move |this, _, _, cx| {
                    change(this, item);
                    cx.notify();
                })),
        );
    }
    row(title).child(bar)
}

fn timestamp(seconds: u64) -> String {
    format!("{:02}:{:02}", seconds / 60, seconds % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_caps_height_without_upscaling_or_reading_outside_odd_crops() {
        let o = Options::default();
        assert_eq!(o.output_size((3839, 2160)), (1920, 1080));
        assert_eq!(o.output_size((641, 359)), (642, 360));
        assert_eq!(o.output_size((640, 360)), (640, 360));
        assert_eq!(o.output_size((2, 5000)), (2, 1080));
    }
}
