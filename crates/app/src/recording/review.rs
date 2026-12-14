//! Non-destructive trim and export, using the same Save As dialog as the preview.

use std::sync::Arc;
use std::time::Duration;

use gpui::prelude::*;
use gpui::{
    App, Bounds, Context, DispatchPhase, Div, Entity, FocusHandle, FontWeight, KeyDownEvent, MouseButton,
    MouseMoveEvent, MouseUpEvent, Pixels, Point, RenderImage, Task, TitlebarOptions, Window, WindowBounds,
    WindowOptions, div, px, rgb, size, white,
};

mod crop;
mod timeline;

use super::media::{Aspect, Edit, Quality};
use super::save::{Clip, ClipAction};
use super::widgets::{self, action, icon};
use super::{busy, preview};
use crate::theme::{BLUE, INK, LINE, MUTED};
use crate::{AppState, toolbar::tooltip};
use crop::CropOverlay;
use timeline::Timeline;

struct Review {
    focus: FocusHandle,
    clip: Clip,
    title: String,
    timeline: Timeline,
    frame: Option<Arc<RenderImage>>,
    seek: Option<Task<()>>,
    preview_at: f64,
    crop: CropOverlay,
    message: String,
    busy: Option<ClipAction>,
}

pub(super) fn open(clip: Clip, cx: &mut App) {
    let folder = clip.folder.clone();
    let display = cx.active_display().or_else(|| cx.primary_display());
    let mut dimensions = size(px(930.), px(if clip.audio { 620. } else { 586. }));
    if let Some(display) = &display {
        let available = display.visible_bounds().size;
        dimensions.width = dimensions.width.min((available.width - px(32.)).max(px(440.)));
        dimensions.height = dimensions.height.min((available.height - px(56.)).max(px(360.)));
    }
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(display.as_ref().map(|d| d.id()), dimensions, cx))),
        titlebar: Some(TitlebarOptions { title: Some("BlueSnap · Trim & Edit".into()), ..Default::default() }),
        window_min_size: Some(size(px(440.), px(360.))),
        ..Default::default()
    };
    let result = cx.open_window(options, |window, cx| {
        crate::theme::apply(window);
        cx.new(|cx| Review::new(clip, window, cx))
    });
    match result {
        Ok(handle) => {
            // The floating preview is nonactivating. Activating the app alone
            // does nothing on Windows. Target the new, normal editor window.
            cx.activate(true);
            handle
                .update(cx, |view, window, cx| {
                    window.focus(&view.focus, cx);
                    window.activate_window();
                })
                .ok();
        }
        Err(e) => {
            log::error!("Cannot open Trim & Edit. {e:#}");
            cx.open_with_system(&folder);
        }
    }
}

impl Review {
    fn new(clip: Clip, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let view = cx.weak_entity();
        window.on_window_should_close(cx, move |_, cx| view.update(cx, |s, cx| s.prepare_close(cx)).unwrap_or(true));
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let title = clip
            .name()
            .map(str::to_owned)
            .unwrap_or_else(|| clip.source.path.file_name().unwrap().to_string_lossy().into_owned());
        let start = clip.edit.start;
        let message = clip.warning.clone().unwrap_or_default();
        let mut view = Self {
            focus,
            clip,
            title,
            timeline: Timeline::default(),
            frame: None,
            seek: None,
            preview_at: 0.,
            crop: CropOverlay::default(),
            message,
            busy: None,
        };
        view.preview(start, window, cx);
        view.load_timeline(cx);
        view
    }

    fn reset(&mut self, w: &Window, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        self.clip.edit = self.clip.original();
        self.timeline.clear_selection();
        self.crop.release();
        self.message = self.clip.warning.clone().unwrap_or_default();
        self.preview(0., w, cx);
        cx.notify();
    }

    fn preview(&mut self, time: f64, window: &Window, cx: &mut Context<Self>) {
        self.preview_at = time;
        let source = self.clip.source.clone();
        // Coalesce rapid thumb drags. A late decode must not replace a newer frame.
        self.seek = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(80)).await;
            let image = cx.background_executor().spawn(async move { preview::frame(&source, time) }).await;
            this.update_in(cx, |s, w, cx| {
                if let Some(image) = image {
                    if let Some(old) = s.frame.replace(image) {
                        w.drop_image(old).ok();
                    }
                } else if s.frame.is_none() {
                    s.message = "Preview unavailable. Open the saved file to play it.".into();
                }
                cx.notify();
            })
            .ok();
        }));
    }

    fn prepare_close(&mut self, cx: &mut Context<Self>) -> bool {
        if self.busy.is_some() {
            return false;
        }
        if self.clip.unsaved() {
            let clip = self.clip.transfer();
            cx.defer(move |cx| {
                let state = cx.global::<AppState>();
                // Never replace a newer clip or cover an active capture.
                if state.overlay.is_none() && state.recorder.preview.is_none() && !busy(cx) {
                    preview::open(clip, cx);
                }
            });
        }
        true
    }

    fn run(&mut self, action: ClipAction, window: &Window, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        if self.clip.edit.start >= self.clip.edit.end {
            self.message = "Choose a longer trim range".into();
            return cx.notify();
        }
        self.busy = Some(action);
        self.message = action.progress().into();
        let owner = bluesnap_platform::window_ref(window).ok();
        let mut clip = self.clip.transfer();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = clip.perform(action, owner, cx).await;
            this.update(cx, |s, cx| {
                s.busy = None;
                s.clip = clip;
                s.message = match result {
                    Ok(Some(_)) if action == ClipAction::Copy => {
                        if s.clip.edited() { "Copied edited MP4" } else { "Copied recording" }.into()
                    }
                    Ok(Some(path)) => format!("Saved {}", path.file_name().unwrap().to_string_lossy()),
                    Ok(None) => String::new(),
                    Err(e) => format!("Recording error. {e:#}"),
                };
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

/// A drag may continue beyond the preview or timeline and end over another control.
fn track_drag(
    view: Entity<Review>,
    window: &mut Window,
    update: impl Fn(&mut Review, Option<Point<Pixels>>, &mut Window, &mut Context<Review>) + Copy + 'static,
) {
    let moving = view.clone();
    window.on_mouse_event(move |ev: &MouseMoveEvent, phase, w, cx| {
        if phase == DispatchPhase::Capture {
            let pointer = (ev.pressed_button == Some(MouseButton::Left)).then_some(ev.position);
            moving.update(cx, |s, cx| update(s, pointer, w, cx));
        }
    });
    window.on_mouse_event(move |ev: &MouseUpEvent, phase, w, cx| {
        if phase == DispatchPhase::Capture && ev.button == MouseButton::Left {
            view.update(cx, |s, cx| update(s, None, w, cx));
        }
    });
}

fn heading(text: &'static str) -> Div {
    div().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).child(text)
}

fn rule() -> Div {
    div().h(px(1.)).flex_none().bg(rgb(LINE))
}

fn choices<T: Copy + PartialEq + 'static>(
    title: &'static str,
    value: T,
    items: &[(T, &'static str)],
    change: fn(&mut Edit, T),
    cx: &Context<Review>,
) -> Div {
    widgets::choices(title, value, items, cx, move |s, v, _, cx| {
        if s.busy.is_some() {
            return;
        }
        change(&mut s.clip.edit, v);
        if s.clip.edit.max_height >= s.clip.edit.cropped_size(s.clip.source.size).1 {
            s.clip.edit.max_height = 0;
        }
        s.message.clear();
        cx.notify();
    })
}

impl Review {
    fn settings(&self, short: bool, cx: &Context<Self>) -> Div {
        let e = self.clip.edit;
        let height = e.cropped_size(self.clip.source.size).1;
        let mut limits = vec![(0, "Original")];
        limits.extend([(1440, "1440p"), (1080, "1080p"), (720, "720p")].into_iter().filter(|(cap, _)| *cap < height));
        let section = || div().flex().flex_col().gap(px(if short { 5. } else { 9. })).flex_none();
        div()
            .flex()
            .flex_col()
            .gap(px(if short { 9. } else { 17. }))
            .flex_none()
            .px(px(20.))
            .py(px(if short { 12. } else { 20. }))
            .child(
                section()
                    .child(heading("Clip"))
                    .child(choices(
                        "Crop",
                        e.aspect,
                        &[
                            (Aspect::Original, "Original"),
                            (Aspect::Wide, "16:9"),
                            (Aspect::Square, "1:1"),
                            (Aspect::Portrait, "9:16"),
                        ],
                        |e, v| {
                            e.aspect = v;
                            e.crop_position = 0.5;
                        },
                        cx,
                    ))
                    .child(div().text_size(px(12.)).text_color(rgb(MUTED)).child(self.crop_hint()))
                    .when(self.clip.audio, |d| {
                        d.child(choices(
                            "Volume",
                            e.volume,
                            &[(0, "Mute"), (50, "50%"), (100, "100%"), (150, "150%")],
                            |e, v| e.volume = v,
                            cx,
                        ))
                    }),
            )
            .child(rule())
            .child(
                section()
                    .child(heading("Export"))
                    .child(choices(
                        "Quality",
                        e.quality,
                        &[(Quality::Full, "Full"), (Quality::Balanced, "Balanced"), (Quality::Compact, "Compact")],
                        |e, v| e.quality = v,
                        cx,
                    ))
                    .child(div().text_size(px(12.)).text_color(rgb(MUTED)).child(match e.quality {
                        Quality::Full => "Best for reading small text and fine details.",
                        Quality::Balanced => "A smaller file for sharing everyday recordings.",
                        Quality::Compact => "Smallest file. Fine details may look softer.",
                    }))
                    .when(limits.len() > 1, |d| {
                        d.child(choices("Max height", e.max_height, &limits, |e, v| e.max_height = v, cx))
                    })
                    .child(choices(
                        "MP4 frame rate",
                        e.mp4_fps,
                        &[(0, "Original"), (30, "30"), (24, "24"), (15, "15")],
                        |e, v| e.mp4_fps = v,
                        cx,
                    ))
                    .child(choices(
                        "GIF frame rate",
                        e.gif_fps,
                        &[(24, "24"), (15, "15"), (10, "10"), (5, "5")],
                        |e, v| e.gif_fps = v,
                        cx,
                    )),
            )
    }

    fn header(&self, compact: bool, short: bool, cx: &Context<Self>) -> Div {
        let edited = self.clip.edited();
        let tool =
            |name, path| action(name, false).w(px(34.)).px(px(0.)).tooltip(tooltip(name)).child(icon(path, 17., INK));
        div()
            .flex()
            .flex_none()
            .h(px(if short { 54. } else { 66. }))
            .px(px(20.))
            .items_center()
            .gap(px(8.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(34.))
                    .rounded(px(9.))
                    .bg(rgb(0xeaf2ff))
                    .child(icon("icons/cut.svg", 19., BLUE)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .ml(px(3.))
                    .flex()
                    .flex_col()
                    .child(heading("Trim & Edit"))
                    .child(div().truncate().text_size(px(12.)).text_color(rgb(MUTED)).child(self.title.clone())),
            )
            .when(self.clip.name().is_none() && self.busy.is_none(), |d| {
                d.child(
                    tool("Show in folder", "icons/folder.svg")
                        .on_click(cx.listener(|s, _, _, cx| cx.reveal_path(&s.clip.source.path))),
                )
            })
            .child(
                tool(if edited { "Copy edited MP4" } else { "Copy recording" }, "icons/copy.svg")
                    .when(self.busy.is_some(), |b| b.opacity(0.5))
                    .on_click(cx.listener(|s, _, w, cx| s.run(ClipAction::Copy, w, cx))),
            )
            .child(
                action("play", false)
                    .child(icon("icons/play.svg", 16., BLUE))
                    .text_color(rgb(0x1165cd))
                    .tooltip(tooltip("Play in the system player  ·  Space"))
                    .child(if edited && !compact { "Play edit" } else { "Play" })
                    .when(!compact, |b| b.min_w(px(112.)))
                    .when(self.busy.is_some(), |b| b.opacity(0.5))
                    .on_click(cx.listener(|s, _, w, cx| s.run(ClipAction::Play, w, cx))),
            )
    }

    fn footer(&self, short: bool, cx: &Context<Self>) -> Div {
        let back = if self.clip.unsaved() { "Back" } else { "Done" };
        let changed = self.busy.is_none() && self.clip.edit != self.clip.original();
        div()
            .flex()
            .flex_none()
            .min_h(px(if short { 54. } else { 68. }))
            .px(px(20.))
            .py(px(10.))
            .items_center()
            .gap(px(10.))
            .child(
                div()
                    .id("reset")
                    .flex()
                    .items_center()
                    .flex_none()
                    .gap(px(6.))
                    .h(px(34.))
                    .text_color(rgb(if changed { BLUE } else { MUTED }))
                    .child(icon("icons/restart.svg", 16., if changed { BLUE } else { MUTED }))
                    .child("Reset")
                    .when(changed, |d| d.cursor_pointer().on_click(cx.listener(|s, _, w, cx| s.reset(w, cx))))
                    .when(!changed, |d| d.opacity(0.55)),
            )
            .child(
                div()
                    .id("trim-status")
                    .flex_1()
                    .min_w_0()
                    .max_h(px(40.))
                    .overflow_y_scroll()
                    .text_size(px(12.))
                    .text_color(rgb(MUTED))
                    .child(self.message.clone()),
            )
            .child(action("back", false).child(back).when(self.busy.is_some(), |b| b.opacity(0.5)).on_click(
                cx.listener(|s, _, w, cx| {
                    if s.prepare_close(cx) {
                        w.remove_window()
                    }
                }),
            ))
            .child(
                action("save", true)
                    .min_w(px(96.))
                    .when(self.busy.is_some(), |b| b.opacity(0.65))
                    .child(icon("icons/save.svg", 16., 0xffffff))
                    .child(if self.busy == Some(ClipAction::Save) { "Saving…" } else { "Save…" })
                    .on_click(cx.listener(|s, _, w, cx| s.run(ClipAction::Save, w, cx))),
            )
    }
}

impl Render for Review {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let viewport = window.viewport_size();
        let compact = f32::from(viewport.width) < 760.;
        let short = f32::from(viewport.height) < if self.clip.audio { 610. } else { 565. };

        let left = div()
            .flex()
            .flex_col()
            .gap(px(if short { 12. } else { 16. }))
            .px(px(20.))
            .py(px(if short { 12. } else { 20. }))
            .when(!compact, |d| d.flex_1().min_w_0())
            .when(compact, |d| d.flex_none())
            .child(self.screen(compact, cx))
            .child(self.timeline(cx));
        // Keep both columns inside one scrollable region. A short window
        // must measure the entire timeline and settings, not clip their ends.
        let content = div().flex().flex_none().w_full().min_h_full().when(compact, |d| d.flex_col()).child(left).child(
            self.settings(short, cx)
                .border_color(rgb(LINE))
                .when(!compact, |d| d.w(px(364.)).border_l_1())
                .when(compact, |d| d.border_t_1()),
        );
        div()
            .size_full()
            .flex()
            .flex_col()
            .track_focus(&self.focus)
            .bg(white())
            .text_color(rgb(INK))
            .text_size(px(13.))
            .on_key_down(cx.listener(|s, e: &KeyDownEvent, w, cx| match e.keystroke.key.as_str() {
                "left" => s.nudge(-1., w, cx),
                "right" => s.nudge(1., w, cx),
                _ if e.is_held => {}
                "escape" if s.prepare_close(cx) => w.remove_window(),
                "enter" => s.run(ClipAction::Save, w, cx),
                "s" if e.keystroke.modifiers.secondary(cx) => s.run(ClipAction::Save, w, cx),
                "c" if e.keystroke.modifiers.secondary(cx) => s.run(ClipAction::Copy, w, cx),
                "space" => s.run(ClipAction::Play, w, cx),
                _ => {}
            }))
            .child(self.header(compact, short, cx))
            .child(rule())
            .child(div().id("trim-content").flex().flex_col().flex_1().min_h_0().overflow_y_scroll().child(content))
            .child(rule())
            .child(self.footer(short, cx))
    }
}
