//! Nonactivating transport bar. The platform excludes helper windows from
//! screen capture. The chosen rectangle never shrinks to fit the controls.

use std::sync::mpsc::{self, Sender};

use anyhow::{Context as _, Result};
use bluesnap_platform::Platform;
use futures::StreamExt;
use gpui::{MouseButton, MouseDownEvent, Window, white};

use super::engine::{Command, Status};
use super::*;
use crate::scrolling::{Dim, helper_window_options, logical_bounds};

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
    confirm: bool,
    sound: bool,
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

fn bar_rect(target: &Target, top: bool) -> PixelRect {
    let scale = target.display.scale_factor;
    let (sw, sh) = target.screen;
    let r = target.rect;
    let width = (384. * scale).round() as i32;
    let height = (46. * scale).round() as i32;
    let gap = (12. * scale).round() as i32;
    let above = r.y - gap - height;
    let below = r.y + r.height + gap;
    let y = if above >= 0 && (top || below + height > sh) {
        above
    } else if below + height <= sh {
        below
    } else if top {
        gap
    } else {
        (sh - height - gap).max(0)
    };
    let x = (r.x + (r.width - width) / 2).clamp(0, (sw - width).max(0));
    PixelRect { x, y, width, height }
}

pub(super) fn start(target: Target, options: Options, cx: &mut App) -> Result<()> {
    let platform = bluesnap_platform::native();
    let display = cx
        .displays()
        .into_iter()
        .find(|d| u64::from(d.id()) == target.display.id)
        .context("The selected display disconnected")?;
    let rect = bar_rect(&target, options.top);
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
    let bar = cx.open_window(helper(rect, false), |window, cx| {
        window.on_window_should_close(cx, |_, cx| {
            stop(cx);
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
                confirm: false,
                sound: options.mic || options.system,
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
                above = Some(handle);
            }
            let handle = bar.update(cx, |_, w, _| bluesnap_platform::window_ref(w))??;
            platform.place_floating_window(handle, &target.display, rect, None, above)
        })();
        if let Err(e) = setup {
            bar.update(cx, |_, w, _| w.remove_window()).ok();
            cx.update(|cx| crate::show_error(format!("Could not place recording controls. {e:#}"), cx));
            return;
        }
        let (events, mut changes) = futures::channel::mpsc::unbounded();
        let task = cx.background_executor().spawn(async move {
            engine::run(target, options, fonts, directory, rx, |s| {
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
                Ok(Some(movie)) => review::open(movie, cx),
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
        if self.status == status || self.finishing {
            return;
        }
        self.status = status;
        if let Some(tray) = &cx.global::<AppState>().tray {
            let label = match status {
                Status::Live { seconds, .. } => timestamp(seconds),
                Status::Paused(s) => format!("Ⅱ {}", timestamp(s)),
                _ => self.label(),
            };
            tray.recording(Some(&label), matches!(status, Status::Paused(_)));
        }
        cx.notify();
    }

    fn label(&self) -> String {
        match self.status {
            Status::Countdown(n) => format!("Starts in {n}"),
            Status::Starting => "Starting…".into(),
            Status::Live { seconds, .. } => timestamp(seconds),
            Status::Paused(s) => format!("Paused  {}", timestamp(s)),
            Status::Saving => "Saving…".into(),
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
        self.confirm = false;
        self.commands.send(command).ok();
        cx.notify();
    }

    fn finish(&mut self, cancel: bool, cx: &mut Context<Self>) {
        if self.finishing || self.status == Status::Saving {
            return;
        }
        self.finishing = true;
        self.commands.send(if cancel { Command::Cancel } else { Command::Stop }).ok();
        self.status = Status::Saving;
        cx.notify();
    }
}

impl Render for Controls {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let paused = matches!(self.status, Status::Paused(_));
        let live = matches!(self.status, Status::Live { .. }) || paused;
        let button = |name: &'static str, red: bool| {
            div()
                .id(name)
                .flex_none()
                .cursor_pointer()
                .px(px(10.))
                .py(px(5.))
                .rounded(px(6.))
                .child(name)
                .bg(rgb(if red { 0xde3349 } else { 0x343c4a }))
                .hover(move |s| s.bg(rgb(if red { 0xff4258 } else { 0x465469 })))
        };
        let mut bar = div()
            .size_full()
            .flex()
            .gap(px(7.))
            .px(px(10.))
            .items_center()
            .text_color(white())
            .text_size(px(13.))
            .bg(rgb(0x191e28))
            .child(div().size(px(9.)).rounded_full().bg(rgb(if paused { 0xffbe39 } else { 0xff4657 })))
            .child(div().flex_1().child(self.label()));
        if self.status == Status::Saving {
            return bar;
        }
        if self.confirm {
            return bar
                .child(button("Keep", false).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|s, _: &MouseDownEvent, _, cx| {
                        s.confirm = false;
                        cx.notify();
                    }),
                ))
                .child(
                    button("Discard recording", true).on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|s, _: &MouseDownEvent, _, cx| s.finish(true, cx)),
                    ),
                );
        }
        if live {
            if let Status::Live { level, .. } = self.status
                && self.sound
            {
                bar = bar.child(
                    div()
                        .w(px(36.))
                        .h(px(5.))
                        .rounded_full()
                        .bg(rgb(0x454e62))
                        .child(div().w(px(level as f32 * 0.36)).h_full().rounded_full().bg(rgb(0x47df99))),
                );
            }
            bar = bar
                .child(
                    button(if paused { "Resume" } else { "Pause" }, false)
                        .on_mouse_down(MouseButton::Left, cx.listener(|s, _: &MouseDownEvent, _, cx| s.pause(cx))),
                )
                .child(
                    button("Stop", true).on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|s, _: &MouseDownEvent, _, cx| s.finish(false, cx)),
                    ),
                );
        }
        bar.child(button(if live { "Discard" } else { "Cancel" }, false).on_mouse_down(
            MouseButton::Left,
            cx.listener(move |s, _: &MouseDownEvent, _, cx| {
                if live {
                    s.confirm = true;
                    cx.notify();
                } else {
                    s.finish(true, cx);
                }
            }),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bluesnap_platform::{DisplayInfo, NativeRect};

    #[test]
    fn controls_use_physical_pixels_and_do_not_reduce_fullscreen_capture() {
        let rect = PixelRect { x: 0, y: 0, width: 2560, height: 1440 };
        let mut target = Target {
            display: DisplayInfo {
                id: 1,
                scale_factor: 2.,
                bounds: NativeRect { x: -1280., y: 0., width: 1280., height: 720. },
            },
            screen: (2560, 1440),
            rect,
            window: None,
        };
        let bar = bar_rect(&target, false);
        assert_eq!(bar.width, 768);
        assert!(bar.y + bar.height <= 1440);
        assert_eq!(target.rect, rect);
        target.rect = PixelRect { x: 2200, y: 500, width: 200, height: 200 };
        let below = bar_rect(&target, false);
        assert!(below.y > 700 && below.x + below.width <= 2560);
        let above = bar_rect(&target, true);
        assert!(above.y + above.height < 500);
        target.rect.y = 1230;
        assert!(bar_rect(&target, false).y < 1230);
    }
}
