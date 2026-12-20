//! Nonactivating transport bar. The platform excludes helper windows from
//! screen capture. The chosen rectangle never shrinks to fit the controls.

use std::sync::mpsc::{self, Sender};

use anyhow::{Context as _, Result};
use bluesnap_platform::{PixelRect, Platform};
use futures::StreamExt;
use global_hotkey::hotkey::HotKey;
use gpui::prelude::*;
use gpui::{App, Context, FontWeight, Window, WindowHandle, div, px, rgb, svg, white};

use super::engine::{self, Command, Status};
use super::{AudioSource, Options, Target, preview, timestamp};
use crate::AppState;
use crate::scrolling::{Dim, helper_window_options, logical_bounds};
use crate::theme::{self, BLUE, DANGER, INK, LINE, LINK, SELECTED, SOFT};

struct Backdrop;

impl Render for Backdrop {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().bg(rgb(0x243247))
    }
}

pub(super) struct Controls {
    backdrop: Option<WindowHandle<Backdrop>>,
    commands: Sender<Command>,
    status: Status,
    confirm: Option<Command>,
    audio: [bool; 2],
    muted: [bool; 2],
    shortcuts: bool,
    finishing: bool,
}

pub fn is_pause_shortcut(id: u32, cx: &App) -> bool {
    cx.global::<AppState>().recorder.pause_key.is_some_and(|k| k.id() == id)
}

pub fn pause(cx: &mut App) {
    if let Some(bar) = cx.global::<AppState>().recorder.controls {
        bar.update(cx, |s, _, cx| s.pause(cx)).ok();
    }
}

/// Reuse the capture shortcut for stop, including when the bar is covered.
pub fn stop(cx: &mut App) -> bool {
    let Some(bar) = cx.global::<AppState>().recorder.controls else { return false };
    bar.update(cx, |s, _, cx| s.finish(false, cx)).is_ok()
}

const SHORTCUT_BUTTON: f32 = 134.;
const SOUND_BUTTON: f32 = 52.;

// Prefer the requested side when both fit, or when the controls must float
// inside the selection. Share the fallback with the setup hint.
pub(super) fn above(top: bool, fits_above: bool, fits_below: bool) -> bool {
    if fits_above == fits_below { top } else { fits_above }
}

fn bar_rect(target: &Target, top: bool, sources: usize) -> PixelRect {
    let scale = target.display.scale_factor;
    let (sw, sh) = target.screen;
    let r = target.rect;
    let sound = if sources == 0 { 0. } else { sources as f32 * (SOUND_BUTTON + 3.) - 14. };
    let width = (((222. + SHORTCUT_BUTTON + 3. + sound) * scale).round() as i32).min(sw);
    let height = (44. * scale).round() as i32;
    let gap = (12. * scale).round() as i32;
    let upper = r.y - gap - height;
    let lower = r.y + r.height + gap;
    let y = if above(top, upper >= 0, lower + height <= sh) {
        if upper >= 0 { upper } else { gap }
    } else if lower + height <= sh {
        lower
    } else {
        (sh - height - gap).max(0)
    };
    let x = (r.x + (r.width - width) / 2).clamp(0, (sw - width).max(0));
    PixelRect { x, y, width, height }
}

pub(super) fn start(
    mut target: Target,
    mut options: Options,
    camera: Option<super::camera::Session>,
    cx: &mut App,
) -> Result<()> {
    let platform = bluesnap_platform::native();
    let display = cx
        .displays()
        .into_iter()
        .find(|d| u64::from(d.id()) == target.display.id)
        .context("The selected display disconnected")?;
    let rect = bar_rect(&target, options.top, options.audio.iter().filter(|&&on| on).count());
    let screen = PixelRect { x: 0, y: 0, width: target.screen.0, height: target.screen.1 };
    let helper = |r, transparent| {
        helper_window_options(logical_bounds(display.bounds().origin, r, options.scale), display.id(), transparent)
    };
    let (tx, rx) = mpsc::channel();
    let frame = if target.window.is_none() && target.rect != screen && !cfg!(target_os = "linux") {
        Some(cx.open_window(helper(screen, true), |_, cx| cx.new(|_| Dim::new(target.screen, target.rect)))?)
    } else {
        None
    };
    // Desktop capture on Linux includes our own windows. A regular
    // minimizable window keeps controls reachable via the task switcher
    // when there is no safe place to pin them outside the selection.
    #[cfg(target_os = "linux")]
    let minimize = !bluesnap_platform::demo_mode()
        && (bluesnap_platform::wayland()
            || (target.window.is_none()
                && rect.y < target.rect.y + target.rect.height
                && rect.y + rect.height > target.rect.y));
    #[cfg(not(target_os = "linux"))]
    let minimize = false;
    let controls = if minimize {
        let width =
            if bluesnap_platform::wayland() { if options.audio == [false; 2] { 250. } else { 320. } } else { 460. };
        gpui::WindowOptions {
            titlebar: Some(gpui::TitlebarOptions { title: Some("BlueSnap · Recording".into()), ..Default::default() }),
            window_bounds: Some(gpui::WindowBounds::Windowed(gpui::Bounds::centered(
                Some(display.id()),
                gpui::size(px(width), px(50.)),
                cx,
            ))),
            is_minimizable: true,
            window_background: gpui::WindowBackgroundAppearance::Transparent,
            ..Default::default()
        }
    } else {
        helper(rect, true)
    };
    let bar = cx.open_window(controls, |window, cx| {
        window.on_window_should_close(cx, |_, cx| {
            // The native close callback already borrows the bar window.
            // Finish after returning so the encoder can finalize its MP4.
            cx.defer(|cx| {
                stop(cx);
            });
            false
        });
        cx.new(|cx: &mut Context<Controls>| {
            cx.on_release(move |s, cx| {
                s.commands.send(Command::Cancel).ok();
                if let Some(backdrop) = s.backdrop.take() {
                    cx.defer(move |cx| {
                        backdrop.update(cx, |_, w, _| w.remove_window()).ok();
                    });
                }
                if let Some(frame) = frame {
                    cx.defer(move |cx| {
                        frame.update(cx, |_, w, _| w.remove_window()).ok();
                    });
                }
                let state = cx.global_mut::<AppState>();
                state.recorder.controls = None;
                if let Some(key) = state.recorder.pause_key.take()
                    && let Some(manager) = &state.hotkeys
                {
                    manager.unregister(key).ok();
                }
                if let Some(tray) = &state.tray {
                    tray.recording(None, false);
                }
            })
            .detach();
            Controls {
                backdrop: None,
                commands: tx,
                status: Status::Starting,
                confirm: None,
                audio: options.audio,
                muted: [false; 2],
                shortcuts: options.shortcuts,
                finishing: false,
            }
        })
    });
    let bar = match bar {
        Ok(handle) => handle,
        Err(e) => {
            if let Some(frame) = frame {
                frame.update(cx, |_, w, _| w.remove_window()).ok();
            }
            return Err(e);
        }
    };
    let backdrop = if options.hide_desktop && target.window.is_none() && !cfg!(target_os = "linux") {
        match cx.open_window(helper(screen, false), |_, cx| cx.new(|_| Backdrop)) {
            Ok(backdrop) => {
                bar.update(cx, |s, _, _| s.backdrop = Some(backdrop))?;
                Some(backdrop)
            }
            Err(e) => {
                bar.update(cx, |_, w, _| w.remove_window()).ok();
                return Err(e);
            }
        }
    } else {
        None
    };
    let state = cx.global_mut::<AppState>();
    state.recorder.controls = Some(bar);
    let spec = if cfg!(target_os = "macos") { "Ctrl+Cmd+P" } else { "Ctrl+Alt+P" };
    if let Some(manager) = &state.hotkeys
        && let Ok(key) = spec.parse::<HotKey>()
        && Some(key) != state.capture_hotkey
        && Some(key) != state.editor_hotkey
        && manager.register(key).is_ok()
    {
        state.recorder.pause_key = Some(key);
    }
    let fonts = state.fonts.clone();
    let directory = state.config.save_dir();
    // Position windows outside the GPUI borrow, as on scrolling capture.
    cx.spawn(async move |cx| {
        let setup = (|| -> Result<()> {
            if let Some(backdrop) = backdrop {
                let handle = backdrop.update(cx, |_, w, _| bluesnap_platform::window_ref(w))??;
                platform.place_recording_backdrop(handle, &target.display)?;
            }
            let mut above = None;
            if let Some(frame) = frame {
                let handle = frame.update(cx, |_, w, _| bluesnap_platform::window_ref(w))??;
                platform.place_floating_window(handle, &target.display, screen, Some(target.rect), None)?;
                target.exclude_helper(handle)?;
                above = Some(handle);
            }
            if minimize {
                bar.update(cx, |_, w, _| w.minimize_window())?;
                return Ok(());
            }
            let handle = bar.update(cx, |_, w, _| bluesnap_platform::window_ref(w))??;
            platform.place_floating_window(handle, &target.display, rect, None, above)?;
            target.exclude_helper(handle)
        })();
        if let Err(e) = setup {
            bar.update(cx, |_, w, _| w.remove_window()).ok();
            cx.update(|cx| crate::show_error(format!("Could not place recording controls. {e:#}"), cx));
            return;
        }
        let (events, mut changes) = futures::channel::mpsc::unbounded();
        let task = cx.background_executor().spawn(async move {
            engine::run(target, &mut options, fonts, directory, rx, camera, |s| {
                events.unbounded_send(s).ok();
            })
        });
        while let Some(status) = changes.next().await {
            if bar.update(cx, |s, _, cx| s.update_status(status, cx)).is_err() {
                break;
            }
        }
        let result = task.await;
        bar.update(cx, |_, w, _| w.remove_window()).ok();
        cx.update(|cx| {
            let quit = std::mem::take(&mut cx.global_mut::<AppState>().recorder.quit_after_stop);
            match result {
                Ok(_) if quit => cx.quit(),
                Ok(Some(clip)) => preview::open(clip, cx),
                Ok(None) => {}
                Err(e) => crate::show_error(format!("Recording failed. {e:#}"), cx),
            }
        });
    })
    .detach();
    Ok(())
}

impl Controls {
    fn update_status(&mut self, status: Status, cx: &mut Context<Self>) {
        if self.status == status || (self.finishing && !matches!(status, Status::Rendering | Status::Saving)) {
            return;
        }
        let same_second = matches!((&self.status, &status),
            (Status::Live { seconds: a, .. }, Status::Live { seconds: b, .. }) if a == b);
        self.status = status;
        if !same_second && let Some(tray) = &cx.global::<AppState>().tray {
            let label = match self.status {
                Status::Live { seconds, .. } => timestamp(seconds),
                Status::Paused(s) => format!("Ⅱ {}", timestamp(s)),
                _ => self.label(),
            };
            tray.recording(Some(&label), matches!(self.status, Status::Paused(_)));
        }
        cx.notify();
    }

    fn label(&self) -> String {
        match self.status {
            Status::Countdown(n) => format!("Starts in {n}"),
            Status::Starting => "Starting…".into(),
            Status::Live { seconds, .. } => timestamp(seconds),
            Status::Paused(s) => format!("Paused  {}", timestamp(s)),
            Status::Rendering => "Rendering zoom…".into(),
            Status::Saving => "Finishing…".into(),
        }
    }

    fn pause(&mut self, cx: &mut Context<Self>) {
        if self.finishing {
            return;
        }
        let command = match self.status {
            Status::Live { .. } => Command::Pause,
            Status::Paused(_) => Command::Resume,
            _ => return,
        };
        self.confirm = None;
        self.commands.send(command).ok();
        cx.notify();
    }

    fn finish(&mut self, cancel: bool, cx: &mut Context<Self>) {
        if self.finishing || matches!(self.status, Status::Rendering | Status::Saving) {
            return;
        }
        self.finishing = true;
        self.commands.send(if cancel { Command::Cancel } else { Command::Stop }).ok();
        self.status = Status::Saving;
        cx.notify();
    }
}

impl Render for Controls {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let button = |name: &'static str| {
            div()
                .id(name)
                .tooltip(crate::toolbar::tooltip(name))
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .h(px(32.))
                .cursor_pointer()
                .rounded(px(7.))
                .hover(|s| s.bg(rgb(SELECTED)))
        };
        let icon =
            |name, path, color| button(name).w(px(31.)).child(svg().path(path).size(px(18.)).text_color(rgb(color)));
        let mut bar = theme::card()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .gap(px(3.))
            .px(px(5.))
            .rounded(px(12.))
            .text_size(px(13.))
            .font_weight(FontWeight::MEDIUM);
        if matches!(self.status, Status::Rendering | Status::Saving) {
            return bar.child(self.label());
        }
        if let Some(action) = self.confirm {
            let restart = action == Command::Restart;
            let label = if restart { "Start over" } else { "Discard" };
            return bar
                .gap(px(8.))
                .child(button("Keep recording").px(px(12.)).child("Keep").on_click(cx.listener(|s, _, _, cx| {
                    s.confirm = None;
                    cx.notify();
                })))
                .child(
                    button(if restart { "Discard and restart" } else { "Discard this recording" })
                        .bg(rgb(0xe6384b))
                        .text_color(white())
                        .hover(|s| s.bg(rgb(DANGER)))
                        .px(px(13.))
                        .child(label)
                        .on_click(cx.listener(move |s, _, _, cx| {
                            s.confirm = None;
                            if restart {
                                s.status = Status::Starting;
                                s.commands.send(Command::Restart).ok();
                                cx.notify();
                            } else {
                                s.finish(true, cx);
                            }
                        })),
                );
        }
        let (elapsed, paused, levels, shortcut) = match &self.status {
            Status::Live { seconds, levels, shortcut } => (*seconds, false, *levels, shortcut.as_deref()),
            Status::Paused(seconds) => (*seconds, true, [0; 2], None),
            _ => {
                return bar
                    .child(div().ml(px(13.)).size(px(9.)).bg(rgb(0xe6384b)).rounded_full())
                    .child(div().flex_1().ml(px(7.)).child(self.label()))
                    .child(
                        icon("Cancel", "icons/cancel.svg", INK).on_click(cx.listener(|s, _, _, cx| s.finish(true, cx))),
                    );
            }
        };
        bar = bar
            .child(
                if paused { icon("Resume", "icons/play.svg", LINK) } else { icon("Pause", "icons/pause.svg", LINK) }
                    .on_click(cx.listener(|s, _, _, cx| s.pause(cx))),
            )
            .child(
                button("Stop recording")
                    .flex_1()
                    .gap(px(5.))
                    .bg(rgb(SOFT))
                    .child(svg().path("icons/stop.svg").size(px(20.)).text_color(rgb(if paused {
                        0xc97800
                    } else {
                        0xe6384b
                    })))
                    .child(timestamp(elapsed))
                    .on_click(cx.listener(|s, _, _, cx| s.finish(false, cx))),
            );
        let width = f32::from(window.viewport_size().width);
        if self.audio == [false; 2] {
            bar = bar.child(div().w(px(1.)).h(px(18.)).mx(px(5.)).bg(rgb(LINE)));
        }
        for source in AudioSource::ALL {
            let index = source as usize;
            if !self.audio[index] {
                continue;
            }
            let muted = self.muted[index];
            let mut meter = div().flex().gap(px(2.)).items_end().h(px(15.));
            for i in 0..4 {
                let color = if muted || levels[index] <= i { 0xb7c4d5 } else { BLUE };
                meter = meter.child(div().rounded_full().w(px(2.)).h(px(5. + i as f32 * 3.)).bg(rgb(color)));
            }
            let compact = width < if bluesnap_platform::wayland() { 310. } else { 385. };
            bar = bar.child(
                button(source.mute_action(muted))
                    .w(px(if compact { 32. } else { SOUND_BUTTON }))
                    .gap(px(5.))
                    .bg(rgb(if muted { 0xffeef0 } else { SOFT }))
                    .child(svg().path(source.icon(!muted)).size(px(17.)).text_color(rgb(if muted {
                        DANGER
                    } else {
                        LINK
                    })))
                    .when(!compact, |d| d.child(meter))
                    .on_click(cx.listener(move |s, _, _, cx| {
                        if s.commands.send(Command::Mute(source, !muted)).is_ok() {
                            s.muted[index] = !muted;
                            cx.global_mut::<AppState>().recorder.change(|o| o.audio[index] = !s.muted[index]);
                            cx.notify();
                        }
                    })),
            );
        }
        if !bluesnap_platform::wayland() {
            let enabled = self.shortcuts;
            let color = rgb(if enabled { LINK } else { INK });
            let compact = width < 376. && self.audio != [false; 2];
            let label = if enabled {
                shortcut.map(|key| key.replace(" + ", "+")).unwrap_or_else(|| "Shortcuts on".to_owned())
            } else {
                "Shortcuts off".to_owned()
            };
            bar = bar.child(
                button(if enabled { "Hide shortcuts in video" } else { "Show shortcuts in video" })
                    .w(px(if compact { 48. } else { SHORTCUT_BUTTON }))
                    .gap(px(6.))
                    .bg(rgb(if enabled { SELECTED } else { SOFT }))
                    .text_color(color)
                    .text_size(px(12.))
                    .whitespace_nowrap()
                    .when(compact || label.len() <= 14, |d| {
                        d.child(svg().path("icons/keyboard.svg").flex_none().size(px(18.)).text_color(color))
                    })
                    .when(!compact, |d| d.child(div().truncate().child(label)))
                    .on_click(cx.listener(move |s, _, _, cx| {
                        let next = !enabled;
                        if next {
                            bluesnap_platform::native().request_shortcut_permission();
                        }
                        if s.commands.send(Command::Shortcuts(next)).is_ok() {
                            s.shortcuts = next;
                            cx.global_mut::<AppState>().recorder.change(|o| o.shortcuts = s.shortcuts);
                            cx.notify();
                        }
                    })),
            );
        }
        bar.child(icon("Restart", "icons/restart.svg", INK).on_click(cx.listener(|s, _, _, cx| {
            s.confirm = Some(Command::Restart);
            cx.notify();
        })))
        .child(icon("Discard", "icons/trash.svg", DANGER).on_click(cx.listener(|s, _, _, cx| {
            s.confirm = Some(Command::Cancel);
            cx.notify();
        })))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bluesnap_platform::{DisplayInfo, NativeRect};

    #[test]
    fn controls_use_physical_pixels_and_do_not_reduce_fullscreen_capture() {
        let rect = PixelRect { x: 0, y: 0, width: 2560, height: 1440 };
        let mut target = Target::new(
            DisplayInfo::new(1, NativeRect { x: -1280., y: 0., width: 1280., height: 720. }, 2.),
            (2560, 1440),
            rect,
            None,
        );
        let bar = bar_rect(&target, false, 0);
        assert_eq!(bar.width, 718);
        assert_eq!(bar_rect(&target, false, 1).width, 800);
        assert_eq!(bar_rect(&target, false, 2).width, 910);
        assert!(bar.y + bar.height <= 1440);
        assert_eq!(target.rect, rect);
        target.rect = PixelRect { x: 2200, y: 500, width: 200, height: 200 };
        let below = bar_rect(&target, false, 0);
        assert!(below.y > 700 && below.x + below.width <= 2560);
        let above = bar_rect(&target, true, 0);
        assert!(above.y + above.height < 500);
        target.rect.y = 1230;
        assert!(bar_rect(&target, false, 0).y < 1230);
    }
}
