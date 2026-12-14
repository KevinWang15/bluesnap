//! The capture overlay handles standalone screenshots, recording selections
//! and adding images to an open Composition Editor.

use std::time::{Duration, Instant};

use anyhow::Context as _;
use bluesnap_core::shape::Shape;
use bluesnap_core::{Document, Editor, Pixmap};
use bluesnap_platform::{Native, Platform};
use gpui::{App, AppContext, DisplayId, WindowBackgroundAppearance, WindowBounds, WindowKind, WindowOptions};

use crate::AppState;
use crate::canvas_view::{CanvasView, Surface};
use crate::gpu_image::ImageTiles;
use crate::output::Finish;

/// How the capture picker opens and where its result goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum CaptureMode {
    /// Standalone capture (hotkey / tray): shows `Add to editor`, `Save`,
    /// `Cancel`, and `Done` (copy to clipboard).
    #[default]
    Standard,
    /// Recording picker opened from the resident menu.
    Record,
    /// Triggered by the Editor's `"Add image"` button: hides `Add to editor`,
    /// overrides `Done` ("Tick") to append the captured slice to the Editor,
    /// and restores the hidden Editor window when finished or cancelled.
    ForEditor,
}

/// Unflattened result of a capture (raw cropped pixels + live annotation shapes).
pub struct CapturedSlice {
    pub image: Pixmap,
    pub scale: f32,
    pub shapes: Vec<Shape>,
    pub display: Option<DisplayId>,
}

/// The capture shortcut stops a recording, finishes a scrolling capture or
/// starts a new screenshot.
pub fn start_capture(cx: &mut App) {
    if crate::recording::stop(cx) {
        return;
    }
    if let Some(session) = cx.global_mut::<AppState>().scrolling.take() {
        session.update(cx, |s, cx| s.finish(Finish::Copy, cx)).ok();
        return;
    }
    start_with_mode(CaptureMode::Standard, cx);
}

/// Opens the capture picker in the requested mode.
pub fn start_with_mode(mode: CaptureMode, cx: &mut App) {
    if crate::recording::busy(cx)
        || cx.global::<AppState>().selecting_source
        || cx.global::<AppState>().overlay.is_some()
        || cx.global::<AppState>().scrolling.is_some()
    {
        log::debug!("capture ignored: an overlay is already open");
        if mode == CaptureMode::ForEditor {
            crate::editor_window::restore_if_hidden(cx);
        }
        return;
    }
    cx.global_mut::<AppState>().selecting_source = true;
    let toast = crate::toast::dismiss_startup(cx);
    let preview = crate::recording::dismiss_preview(cx);
    if toast || preview || cfg!(target_os = "linux") {
        // Give the OS time to unmap floating windows before capturing pixels.
        cx.spawn(async move |cx| {
            cx.background_executor().timer(Duration::from_millis(40)).await;
            cx.update(|cx| launch_overlay(mode, cx));
        })
        .detach();
        return;
    }
    launch_overlay(mode, cx);
}

fn launch_overlay(mode: CaptureMode, cx: &mut App) {
    let started = Instant::now();
    if bluesnap_platform::wayland() {
        cx.spawn(async move |cx| {
            let result = cx
                .background_executor()
                .spawn(async { bluesnap_platform::native().capture_display_under_cursor() })
                .await;
            cx.update(|cx| present(result, mode, started, cx));
        })
        .detach();
    } else {
        present(bluesnap_platform::native().capture_display_under_cursor(), mode, started, cx);
    }
}

fn present(result: anyhow::Result<bluesnap_platform::Capture>, mode: CaptureMode, started: Instant, cx: &mut App) {
    cx.global_mut::<AppState>().selecting_source = false;
    if let Err(e) = result.and_then(|capture| open_overlay(mode, capture, started, cx)) {
        #[cfg(target_os = "linux")]
        crate::launcher::restore_if_idle(cx);
        #[cfg(target_os = "linux")]
        if bluesnap_platform::portal_cancelled(&e) {
            if mode == CaptureMode::ForEditor {
                crate::editor_window::restore_if_hidden(cx);
            }
            return;
        }
        log::error!("capture failed: {e:#}");
        if mode == CaptureMode::Record || cfg!(target_os = "linux") {
            crate::show_error(format!("Cannot start capture. {e:#}"), cx);
        }
        if mode == CaptureMode::ForEditor {
            crate::editor_window::restore_if_hidden(cx);
        }
    }
}

fn open_overlay(
    mode: CaptureMode,
    mut capture: bluesnap_platform::Capture,
    started: Instant,
    cx: &mut App,
) -> anyhow::Result<()> {
    let mut stages = Vec::new();
    let platform = bluesnap_platform::native();

    stages.push(("capture", started.elapsed()));

    if bluesnap_platform::wayland() {
        let display = cx
            .active_display()
            .or_else(|| cx.primary_display())
            .or_else(|| cx.displays().into_iter().next())
            .context("No active display")?;
        capture.display.id = display.id().into();
        capture.display.scale_factor = display.scale_factor();
    }
    let display = cx
        .displays()
        .into_iter()
        .find(|d| u64::from(d.id()) == capture.display.id)
        .context("captured display not known to gpui")?;

    let (width, height) = (capture.image.width, capture.image.height);
    let mut bgra = capture.image.bgrx;
    anyhow::ensure!(bgra.len() == width as usize * height as usize * 4, "bad capture buffer");
    let rgba = bluesnap_core::pixels::split_bgrx(&mut bgra);
    let screenshot = ImageTiles::from_bgra(width, height, bgra).context("bad capture buffer")?;
    stages.push(("gpu image", started.elapsed()));
    let scale = capture.display.scale_factor;
    let doc = Document::from_rgba(width, height, rgba).context("bad capture buffer")?;
    let fonts = cx.global::<AppState>().fonts.clone();
    let editor = Editor::new(doc, fonts, capture.windows.iter().copied(), scale);
    let permission_url = capture.permission_missing.then(|| platform.permission_settings_url()).flatten();
    let surface = Surface::Capture {
        display: capture.display.clone(),
        gpui_display: display.id(),
        windows: capture.windows,
        permission_url,
        mode,
        screenshot,
    };
    stages.push(("editor", started.elapsed()));

    let bounds = display.bounds();
    #[cfg(target_os = "linux")]
    let bounds = if !bluesnap_platform::wayland() && !bluesnap_platform::demo_mode() {
        let native = capture.display.bounds;
        crate::scrolling::logical_bounds(
            bounds.origin,
            bluesnap_platform::PixelRect {
                x: native.x as i32,
                y: native.y as i32,
                width: width as i32,
                height: height as i32,
            },
            scale,
        )
    } else {
        bounds
    };
    let options = WindowOptions {
        window_bounds: Some(if Native::OVERLAY_FULLSCREEN || bluesnap_platform::wayland() {
            WindowBounds::Fullscreen(bounds)
        } else {
            WindowBounds::Windowed(bounds)
        }),
        titlebar: None,
        focus: true,
        show: true,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        display_id: Some(display.id()),
        window_background: WindowBackgroundAppearance::Opaque,
        ..Default::default()
    };
    // Activate the app after screen capture and before opening the overlay so
    // macOS grants key-window and IME (`NSTextInputContext`) focus immediately.
    cx.activate(true);
    let handle = cx.open_window(options, |_, cx| cx.new(|cx| CanvasView::new(editor, surface, cx)))?;
    stages.push(("open window", started.elapsed()));
    handle.update(cx, |view, window, cx| {
        if let Ok(window_ref) = bluesnap_platform::window_ref(window) {
            platform.present_as_srgb(window_ref);
        }
        window.focus(view.focus_handle(), cx);
        window.activate_window();
        if let Err(e) = platform.configure_overlay(window, &capture.display) {
            log::warn!("overlay setup: {e:#}");
        }
        stages.push(("configure", started.elapsed()));
        let stages = std::mem::take(&mut stages);
        window.on_next_frame(move |window, _| {
            window.on_next_frame(move |_, _| {
                let timeline: Vec<String> = stages.iter().map(|(name, t)| format!("{name} {t:.1?}")).collect();
                log::debug!(
                    "overlay timeline: {}, first frame presented {:.1?}",
                    timeline.join(", "),
                    started.elapsed()
                );
            });
        });
    })?;
    cx.global_mut::<AppState>().overlay = Some(handle.into());
    Ok(())
}
