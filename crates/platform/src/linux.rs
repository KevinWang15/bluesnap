//! X11 capture and Wayland portal sessions. Demo fixtures take precedence
//! over native sources and never open real recording devices.
mod audio;
mod camera;
pub use camera::camera_device;
mod demo;
mod portal;
mod x11;

use std::sync::Arc;

use anyhow::{Result, bail};
use raw_window_handle::HasWindowHandle;

use crate::{
    AppRole, Capture, CapturedWindow, DisplayInfo, FontFamily, FontSource, Image, PixelRect, Platform, TextLine, Tray,
    TrayCommand, WindowRef, recording,
};

pub struct Native;

#[derive(Clone)]
pub(crate) enum Source {
    X11(Arc<x11::Desktop>),
    Wayland(Arc<portal::Stream>),
}

impl std::fmt::Debug for Source {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::X11(_) => "X11",
            Self::Wayland(_) => "Wayland",
        })
    }
}

pub fn demo_mode() -> bool {
    std::env::var_os("BLUESNAP_DEMO_SCREEN").is_some()
}

pub fn wayland() -> bool {
    !demo_mode()
        && (std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
            || std::env::var("XDG_SESSION_TYPE").is_ok_and(|t| t.eq_ignore_ascii_case("wayland")))
}

pub fn portal_cancelled(e: &anyhow::Error) -> bool {
    matches!(e.downcast_ref::<ashpd::Error>(), Some(ashpd::Error::Response(ashpd::desktop::ResponseError::Cancelled)))
}

impl Platform for Native {
    const DEFAULT_HOTKEY: &'static str = "Ctrl+Alt+A";
    const DEFAULT_EDITOR_HOTKEY: &'static str = "Ctrl+Alt+E";
    const TRAY_LOCATION: &'static str = "BlueSnap window";
    const OVERLAY_FULLSCREEN: bool = false;

    fn init(&self, _role: AppRole) -> Result<()> {
        Ok(())
    }

    fn capture_display_under_cursor(&self) -> Result<Capture> {
        if demo_mode() {
            return demo::capture();
        }
        let (mut display, image, windows, source) = if wayland() {
            let (stream, image, display) = portal::open()?;
            (display, image, Vec::new(), Source::Wayland(Arc::new(stream)))
        } else {
            let desktop = x11::Desktop::connect()?;
            let display = desktop.display()?;
            let image = desktop.screen(&display, x11::full(&display))?;
            let windows = desktop.windows(&display);
            (display, image, windows, Source::X11(Arc::new(desktop)))
        };
        display.source = Some(source);
        Ok(Capture { display, image, windows, permission_missing: false })
    }

    fn configure_overlay(&self, window: &dyn HasWindowHandle, display: &DisplayInfo) -> Result<()> {
        if let Some(Source::X11(x)) = display.source.as_ref() {
            x.place(crate::window_ref(window)?, display, x11::full(display), None, true)?;
        }
        Ok(())
    }

    fn capture_region(&self, display: &DisplayInfo, rect: PixelRect) -> Result<Image> {
        match display.source.as_ref() {
            Some(Source::X11(x)) => x.screen(display, rect),
            Some(Source::Wayland(stream)) => stream.read(rect),
            None => demo::region(rect),
        }
    }

    fn record_window(&self, display: &DisplayInfo, window: CapturedWindow) -> Result<(Image, PixelRect)> {
        match display.source.as_ref() {
            Some(Source::X11(x)) => x.window(display, window),
            None if demo_mode() => Ok((demo::region(window.bounds)?, window.bounds)),
            _ => bail!("This window is no longer available"),
        }
    }

    fn recording_audio(&self, system: bool) -> Result<Box<dyn recording::Audio>> {
        if demo_mode() {
            bail!("The demo desktop has no audio devices")
        }
        audio::open(system)
    }

    fn recording_input(&self, display: &DisplayInfo) -> recording::Input {
        match display.source.as_ref() {
            Some(Source::X11(x)) => x.input(display).unwrap_or_default(),
            _ => recording::Input::default(),
        }
    }

    fn recording_shortcuts(&self) -> Box<dyn recording::ShortcutMonitor> {
        if wayland() || demo_mode() {
            return Box::new(recording::NoShortcuts);
        }
        Box::new(recording::PollingShortcuts::new(x11::shortcut))
    }

    fn place_floating_window(
        &self,
        window: WindowRef,
        display: &DisplayInfo,
        rect: PixelRect,
        hole: Option<PixelRect>,
        _above: Option<WindowRef>,
    ) -> Result<()> {
        match display.source.as_ref() {
            Some(Source::X11(x)) => x.place(window, display, rect, hole, false),
            _ => Ok(()),
        }
    }

    fn set_window_visible(&self, window: WindowRef, visible: bool) -> Result<()> {
        if !demo_mode() && !wayland() {
            x11::visible(window, visible)?;
        }
        Ok(())
    }

    fn create_tray(
        &self,
        _hotkey: &str,
        _editor_hotkey: &str,
        _on_command: Box<dyn Fn(TrayCommand) + Send + Sync>,
    ) -> Result<Tray> {
        bail!("Linux uses the BlueSnap window")
    }

    fn notification_area(&self) -> Result<(DisplayInfo, PixelRect)> {
        if demo_mode() {
            return demo::area();
        }
        if wayland() {
            bail!("Wayland places notifications")
        }
        let x = x11::Desktop::connect()?;
        let mut display = x.display()?;
        let rect = x11::full(&display);
        display.source = Some(Source::X11(Arc::new(x)));
        Ok((display, rect))
    }

    fn permission_settings_url(&self) -> Option<&'static str> {
        None
    }

    fn recognize_text(&self, width: u32, height: u32, rgba: &[u8], scale: f32) -> anyhow::Result<Vec<TextLine>> {
        crate::recognize_with_model(width, height, rgba, scale)
    }

    fn fonts(&self, family: FontFamily) -> Vec<FontSource> {
        let file = |path: &str| FontSource::file(path);
        let primary = match family {
            FontFamily::Sans => vec![file("/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf")],
            FontFamily::Rounded => vec![crate::bundled_rounded()],
            FontFamily::Mono => vec![file("/usr/share/fonts/truetype/dejavu/DejaVuSansMono-Bold.ttf")],
        };
        let cjk = [
            "/usr/share/fonts/opentype/noto/NotoSansCJK-Bold.ttc",
            "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
            "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
            "/usr/share/fonts/google-noto-cjk/NotoSansCJK-Regular.ttc",
            "/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc",
        ]
        .map(file);
        primary.into_iter().chain(cjk).collect()
    }
}
