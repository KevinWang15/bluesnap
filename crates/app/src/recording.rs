//! Screen recording from the tray or an existing capture selection.

mod camera;
mod controls;
mod effects;
mod engine;
mod media;
mod preview;
mod review;
mod save;
mod scratch;
mod setup;
mod widgets;

use bluesnap_platform::{CapturedWindow, DisplayInfo, PixelRect};
use global_hotkey::hotkey::HotKey;
use gpui::{App, WindowHandle};

use crate::AppState;
pub use controls::{is_pause_shortcut, pause, stop};
pub(crate) use preview::dismiss as dismiss_preview;
pub(crate) use scratch::start_cleanup;
pub(crate) use setup::Setup;

const CAPTURE_FPS: u32 = 60;

#[derive(Default)]
pub struct Recorder {
    controls: Option<WindowHandle<controls::Controls>>,
    preview: Option<WindowHandle<preview::Preview>>,
    pause_key: Option<HotKey>,
    pub(super) quit_after_stop: bool,
    options: Options,
}

pub fn busy(cx: &App) -> bool {
    cx.global::<AppState>().recorder.controls.is_some()
}

#[derive(Clone)]
pub struct Target {
    pub display: DisplayInfo,
    pub screen: (i32, i32),
    pub rect: PixelRect,
    pub window: Option<CapturedWindow>,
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum AudioSource {
    Mic,
    Computer,
}

impl AudioSource {
    const ALL: [Self; 2] = [Self::Mic, Self::Computer];

    fn icon(self, on: bool) -> &'static str {
        match (self, on) {
            (Self::Mic, true) => "icons/mic.svg",
            (Self::Mic, false) => "icons/mic-off.svg",
            (Self::Computer, true) => "icons/audio.svg",
            (Self::Computer, false) => "icons/audio-off.svg",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Mic => "Mic",
            Self::Computer => "Computer audio",
        }
    }

    fn mute_action(self, muted: bool) -> &'static str {
        match (self, muted) {
            (Self::Mic, true) => "Unmute microphone",
            (Self::Mic, false) => "Mute microphone",
            (Self::Computer, true) => "Unmute computer audio",
            (Self::Computer, false) => "Mute computer audio",
        }
    }
}

#[derive(Clone, Copy)]
struct Options {
    countdown: u32,
    audio: [bool; 2],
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
            countdown: 3,
            audio: [false; 2],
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
    /// Remember presentation choices for this app session.
    /// A new recording needs a fresh opt-in for these four inputs.
    fn for_next_recording(self) -> Self {
        Self { audio: [false; 2], shortcuts: false, camera: CameraShape::Off, ..self }
    }
}

fn timestamp(seconds: u64) -> String {
    format!("{:02}:{:02}", seconds / 60, seconds % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_recordings_reuse_styling_but_reset_sensitive_inputs() {
        let first = Options {
            camera: CameraShape::Circle,
            camera_position: Position::TopLeft,
            key_position: Position::TopRight,
            audio: [true; 2],
            shortcuts: true,
            light_keys: true,
            key_size: 34.,
            countdown: 0,
            click: Click::Ring,
            camera_percent: 36,
            ..Options::default()
        };
        let next = first.for_next_recording();
        assert!(next.audio == [false; 2] && !next.shortcuts && next.camera == CameraShape::Off);
        assert!(next.light_keys && next.click == Click::Ring);
        assert!(next.camera_position == Position::TopLeft && next.key_position == Position::TopRight);
        assert_eq!((next.key_size, next.countdown, next.camera_percent), (34., 0, 36));
    }
}
