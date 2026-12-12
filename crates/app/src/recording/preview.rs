//! Nonactivating clip preview with a single Save action. Removed before the next capture.
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use bluesnap_platform::{Native, Platform};
use gpui::prelude::*;
use gpui::{App, Context, FontWeight, RenderImage, Window, div, img, px, rgb, rgba};

use super::save::Clip;
use super::widgets::{action, icon as glyph};
use super::{media, review, timestamp};
use crate::AppState;
use crate::scrolling::{helper_window_options, logical_bounds};
use crate::theme::{self, DANGER, INK, LINK, SELECTED, SOFT};
use crate::toolbar::tooltip;

pub(super) fn frame(source: &media::Source, time: f64) -> Option<Arc<RenderImage>> {
    let (width, height, pixels) = media::preview(source, time).ok()?;
    crate::gpu_image::render_image(width, height, pixels)
}

pub(super) struct Preview {
    saving: bool,
    confirm_discard: bool,
    clip: Clip,
    frame: Option<Arc<RenderImage>>,
    copied: bool,
    hovered: bool,
    dismiss_at: Instant,
}

pub(crate) fn dismiss(cx: &mut App) -> bool {
    let Some(handle) = cx.global_mut::<AppState>().recorder.preview.take() else { return false };
    handle.update(cx, |_, window, _| window.remove_window()).is_ok()
}

pub(super) fn open(clip: Clip, cx: &mut App) {
    dismiss(cx);
    let folder = clip.folder.clone();
    if let Err(e) = show(clip, cx) {
        log::warn!("Could not show clip preview. {e:#}");
        cx.open_with_system(&folder);
    }
}

fn show(clip: Clip, cx: &mut App) -> Result<()> {
    let platform = bluesnap_platform::native();
    let (display, work) = platform.notification_area()?;
    let screen = cx.displays().into_iter().find(|d| u64::from(d.id()) == display.id).context("Display disconnected")?;
    let scale = display.scale_factor;
    let physical = |n: f32| (n * scale).round() as i32;
    let rect = crate::toast::corner_window_rect(
        work,
        (physical(300.), physical(203.)),
        physical(12.),
        Native::NOTIFY_TOP_RIGHT,
    );
    let options = helper_window_options(logical_bounds(screen.bounds().origin, rect, scale), screen.id(), true);
    let handle = cx.open_window(options, |window, cx| cx.new(|cx| Preview::new(clip, window, cx)))?;
    cx.global_mut::<AppState>().recorder.preview = Some(handle);
    cx.spawn(async move |cx| {
        let Ok(Ok(native)) = handle.update(cx, |_, window, _| bluesnap_platform::window_ref(window)) else { return };
        if let Err(e) = platform.place_floating_window(native, &display, rect, None, None) {
            log::warn!("Could not place saved clip. {e:#}");
            handle
                .update(cx, |s, w, cx| {
                    s.clip.keep_original();
                    cx.reveal_path(&s.clip.source.path);
                    w.remove_window();
                })
                .ok();
        }
    })
    .detach();
    Ok(())
}

impl Preview {
    fn new(clip: Clip, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let handle = window.window_handle();
        cx.on_release(move |_, cx| {
            let recorder = &mut cx.global_mut::<AppState>().recorder;
            if recorder.preview.map(Into::into) == Some(handle) {
                recorder.preview = None;
            }
        })
        .detach();
        let source = clip.source.clone();
        cx.spawn(async move |this, cx| {
            if let Some(image) = cx.background_executor().spawn(async move { frame(&source, 0.) }).await {
                this.update(cx, |s, cx| {
                    s.frame = Some(image);
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
        Self {
            saving: false,
            confirm_discard: false,
            clip,
            frame: None,
            copied: false,
            hovered: false,
            dismiss_at: Instant::now(),
        }
    }

    fn save(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        if !self.clip.unsaved() {
            return;
        }
        self.saving = true;
        let mut clip = self.clip.transfer();
        let edit = clip.original();
        let handle = window.window_handle();
        cx.activate(true);
        cx.notify();
        cx.spawn(async move |this, cx| {
            // The floating preview is nonactivating. Give the native dialog
            // its own foreground owner, just like saving a screenshot.
            let result = clip.save_as(edit, None, cx).await;
            let path = match result {
                Ok(Some(path)) => path,
                other => {
                    this.update(cx, |s, cx| {
                        s.saving = false;
                        s.clip = clip;
                        cx.notify();
                    })
                    .ok();
                    if let Err(e) = other {
                        cx.update(|cx| crate::show_error(format!("Could not save the recording. {e:#}"), cx));
                    }
                    return;
                }
            };
            clip.show_saved(path, edit);
            if this
                .update(cx, |s, cx| {
                    s.saving = false;
                    s.clip = clip;
                    s.dismiss_at = Instant::now() + Duration::from_secs(6);
                    cx.notify();
                })
                .is_err()
            {
                return;
            }
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let close = this.update(cx, |s, _| !s.hovered && Instant::now() >= s.dismiss_at);
                match close {
                    Ok(false) => continue,
                    Ok(true) => {
                        handle.update(cx, |_, w, _| w.remove_window()).ok();
                    }
                    Err(_) => {}
                }
                break;
            }
        })
        .detach();
    }

    fn edit(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        let clip = self.clip.transfer();
        w.remove_window();
        cx.defer(move |cx| review::open(clip, cx));
    }

    fn copy(&mut self, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        let copy = self.clip.copy_original(cx);
        cx.spawn(async move |this, cx| match copy.await {
            Ok(()) => {
                this.update(cx, |s, cx| {
                    s.copied = true;
                    cx.notify();
                })
                .ok();
            }
            Err(e) => cx.update(|cx| crate::show_error(format!("Copy failed. {e:#}"), cx)),
        })
        .detach();
    }
}

impl Render for Preview {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let icon = |name, path| {
            div()
                .id(name)
                .size(px(32.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(6.))
                .cursor_pointer()
                .tooltip(tooltip(name))
                .hover(|s| s.bg(rgb(SELECTED)))
                .child(glyph(path, 18., INK))
        };
        let caption = if self.clip.warning.is_some() {
            "See warning".to_owned()
        } else if self.copied {
            "Copied".to_owned()
        } else {
            timestamp(self.clip.source.duration.round().max(1.) as u64)
        };
        let play =
            div()
                .id("play-clip")
                .relative()
                .flex_1()
                .w_full()
                .overflow_hidden()
                .rounded(px(8.))
                .bg(rgb(SOFT))
                .cursor_pointer()
                .children(self.frame.clone().map(|frame| {
                    img(frame).absolute().size_full().rounded(px(8.)).object_fit(gpui::ObjectFit::Contain)
                }))
                .child(
                    div().absolute().size_full().flex().items_center().justify_center().child(
                        div()
                            .size(px(38.))
                            .rounded_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .bg(rgba(0xfffffff2))
                            .shadow_sm()
                            .child(glyph("icons/play.svg", 20., LINK)),
                    ),
                )
                .on_click(cx.listener(|s, _, _, cx| {
                    if !s.saving {
                        cx.open_with_system(&s.clip.source.path);
                    }
                }));
        let text_button = |name: &'static str, primary: bool| {
            action(name, primary).h(px(32.)).font_weight(FontWeight::SEMIBOLD).child(name)
        };
        let mut actions = div().flex().h(px(34.)).items_center().gap(px(3.)).text_size(px(13.)).text_color(rgb(INK));
        if self.confirm_discard {
            actions = actions
                .child(div().flex_1().ml(px(4.)).child("Discard clip?"))
                .child(text_button("Cancel", false).on_click(cx.listener(|s, _, _, cx| {
                    s.confirm_discard = false;
                    cx.notify();
                })))
                .child(text_button("Discard", false).text_color(rgb(DANGER)).on_click(cx.listener(|s, _, w, _| {
                    s.clip.discard();
                    w.remove_window();
                })));
        } else if self.saving {
            actions = actions.justify_center().child("Saving…");
        } else {
            let pending = self.clip.unsaved();
            actions = actions
                .child(
                    div()
                        .id("clip-label")
                        .flex_1()
                        .pl(px(5.))
                        .text_size(px(12.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(if self.clip.warning.is_some() { 0xb34712 } else { 0x475468 }))
                        .child(caption)
                        .cursor_pointer()
                        .on_click(cx.listener(|s, _, w, cx| s.edit(w, cx))),
                )
                .child(icon("Trim and edit", "icons/cut.svg").on_click(cx.listener(|s, _, w, cx| s.edit(w, cx))))
                .child(
                    icon(
                        if pending { "Keep and copy MP4" } else { "Copy recording" },
                        if self.copied { "icons/done.svg" } else { "icons/copy.svg" },
                    )
                    .on_click(cx.listener(|s, _, _, cx| s.copy(cx))),
                );
            if pending {
                actions = actions
                    .child(icon("Discard recording", "icons/trash.svg").on_click(cx.listener(|s, _, _, cx| {
                        s.confirm_discard = true;
                        cx.notify();
                    })))
                    .child(text_button("Save…", true).ml(px(5.)).on_click(cx.listener(|s, _, w, cx| s.save(w, cx))));
            } else {
                actions = actions
                    .child(
                        icon("Show in folder", "icons/folder.svg")
                            .on_click(cx.listener(|s, _, _, cx| cx.reveal_path(&s.clip.source.path))),
                    )
                    .child(icon("Dismiss", "icons/cancel.svg").on_click(cx.listener(|_, _, w, _| w.remove_window())));
            }
        }
        div().size_full().p(px(8.)).child(
            theme::card()
                .id("clip")
                .size_full()
                .flex()
                .flex_col()
                .gap(px(6.))
                .p(px(7.))
                .rounded(px(12.))
                .on_hover(cx.listener(|s, hovered, _, _| {
                    s.hovered = *hovered;
                    if !s.hovered {
                        s.dismiss_at = Instant::now() + Duration::from_secs(5);
                    }
                }))
                .child(play)
                .child(actions),
        )
    }
}
