//! Quick access and non-destructive trim/export. Closing this window always
//! leaves a playable original in the configured save directory.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result};
use gpui::components::{ActiveTheme, RangeSliderEvent, RangeSliderState, button, range_slider, scroll_area};
use gpui::{Entity, FocusHandle, KeyDownEvent, RenderImage, Task, Window, img};

use super::engine::Movie;
use super::media::{Aspect, Edit};
use super::*;
use crate::clipboard::EditorClipboard;

struct Review {
    focus: FocusHandle,
    movie: Movie,
    trim: Entity<RangeSliderState>,
    edit: Edit,
    frame: Option<Arc<RenderImage>>,
    seek: Option<Task<()>>,
    preview_at: f64,
    preview_style: (Aspect, Option<u32>),
    message: String,
    saving: bool,
}

pub(super) fn open(movie: Movie, cx: &mut App) {
    let path = movie.path.clone();
    log::info!("Saved recording to {}", path.display());
    let result = cx.open_window(dialog("BlueSnap · Recording saved", 680., 712., cx), |window, cx| {
        crate::settings::init_theme(window, cx);
        cx.new(|cx| Review::new(movie, window, cx))
    });
    match result {
        Ok(_) => cx.activate(true),
        Err(e) => {
            log::error!("Cannot open recording preview. {e:#}");
            cx.reveal_path(&path);
        }
    }
}

impl Review {
    fn new(movie: Movie, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let duration = movie.duration as f32;
        let edit = Edit::new(movie.duration, movie.options.format);
        let trim = cx.new(|cx| {
            RangeSliderState::new(cx)
                .range(0., duration)
                .step(1. / movie.options.fps as f32)
                .default_range(0., duration)
                .show_value(false)
        });
        cx.subscribe_in(&trim, window, |s, _, &RangeSliderEvent::Change(a, b), w, cx| {
            let start = a as f64;
            let end = if b >= s.movie.duration as f32 { s.movie.duration } else { b as f64 };
            let seek = if s.edit.start != start { start } else { end - 1. / s.movie.options.fps as f64 };
            s.edit.start = start;
            s.edit.end = end;
            s.preview(seek.max(0.), w, cx);
            cx.notify();
        })
        .detach();
        let message = movie.warning.clone().unwrap_or_default();
        let mut view = Self {
            focus,
            movie,
            trim,
            edit,
            frame: None,
            seek: None,
            preview_at: 0.,
            preview_style: (Aspect::Original, None),
            message,
            saving: false,
        };
        view.preview(0., window, cx);
        view
    }

    fn preview(&mut self, time: f64, window: &Window, cx: &mut Context<Self>) {
        self.preview_at = time;
        let edit = self.edit;
        self.preview_style = (edit.aspect, edit.background);
        let path = self.movie.path.clone();
        // Coalesce rapid thumb drags. A late decode must not replace a newer frame.
        self.seek = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(120)).await;
            let pixels = cx.background_executor().spawn(async move { media::preview(&path, time, edit) }).await;
            this.update_in(cx, |s, w, cx| {
                if let Ok(pixels) = pixels
                    && let Some(image) = crate::gpu_image::render_image(640, 320, pixels)
                {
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

    fn copy(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.movie.path.to_str() else { return };
        let task = cx.default_global::<EditorClipboard>().copy_file(path.to_owned());
        cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |s, cx| {
                s.message = match result {
                    Ok(()) => "Copied original file".into(),
                    Err(e) => format!("Copy failed. {e:#}"),
                };
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn export(&mut self, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        if self.edit.start >= self.edit.end {
            self.message = "Choose a longer trim range".into();
            return cx.notify();
        }
        self.saving = true;
        self.message = "Exporting…".into();
        cx.notify();
        let source = self.movie.path.clone();
        let edit = self.edit;
        let options = self.movie.options;
        let duration = self.movie.duration;
        let name = format!("{} - edited.{}", source.file_stem().unwrap().to_string_lossy(), edit.format.extension());
        let picker = cx.prompt_for_new_path(source.parent().unwrap(), Some(&name));
        cx.spawn(async move |this, cx| {
            let result: Result<Option<std::path::PathBuf>> = async {
                let Some(path) = picker.await.context("Save dialog closed")?? else { return Ok(None) };
                cx.background_executor()
                    .spawn(async move { media::save_copy(&source, edit, options, &path, duration).map(Some) })
                    .await
            }
            .await;
            if let Ok(Some(path)) = &result {
                cx.update(|cx| cx.reveal_path(path));
            }
            this.update(cx, |s, cx| {
                s.saving = false;
                s.message = match result {
                    Ok(Some(_)) => "Export saved".into(),
                    Ok(None) => String::new(),
                    Err(e) => format!("Export failed. {e:#}"),
                };
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

impl Render for Review {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.preview_style != (self.edit.aspect, self.edit.background) {
            self.preview(self.preview_at, window, cx);
        }
        let theme = cx.theme();
        let file = self.movie.path.file_name().unwrap().to_string_lossy().into_owned();
        let actions = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .flex_none()
            .child(div().flex_1().text_sm().truncate().child(file))
            .child(
                button("play")
                    .outline()
                    .label("Play")
                    .on_click(cx.listener(|s, _, _, cx| cx.open_with_system(&s.movie.path))),
            )
            .child(
                button("reveal")
                    .outline()
                    .label("Show in folder")
                    .on_click(cx.listener(|s, _, _, cx| cx.reveal_path(&s.movie.path))),
            )
            .child(button("copy").outline().label("Copy file").on_click(cx.listener(|s, _, _, cx| s.copy(cx))));
        let controls = div()
            .flex()
            .flex_col()
            .flex_none()
            .gap(px(8.))
            .child(row("Trim").child(format!(
                "{:.2} s   –   {:.2} s      ·      {:.2} s selected",
                self.edit.start,
                self.edit.end,
                self.edit.end - self.edit.start
            )))
            .child(range_slider(&self.trim))
            .child(choices(
                "Export as",
                self.edit.format,
                &[(Format::Mp4, "MP4"), (Format::Gif, "GIF")],
                |s, v| s.edit.format = v,
                cx,
            ))
            .when(self.movie.audio && self.edit.format == Format::Mp4, |d| {
                d.child(choices(
                    "Volume",
                    self.edit.volume,
                    &[(0, "Mute"), (50, "50%"), (100, "100%"), (150, "150%")],
                    |s, v| s.edit.volume = v,
                    cx,
                ))
            })
            .child(choices(
                "Aspect ratio",
                self.edit.aspect,
                &[
                    (Aspect::Original, "Original"),
                    (Aspect::Wide, "16:9"),
                    (Aspect::Square, "1:1"),
                    (Aspect::Portrait, "9:16"),
                ],
                |s, v| s.edit.aspect = v,
                cx,
            ))
            .child(choices(
                "Background",
                self.edit.background,
                &[(None, "None"), (Some(0x1d2535), "Slate"), (Some(0x336fea), "Blue"), (Some(0xe8edf4), "Pearl")],
                |s, v| s.edit.background = v,
                cx,
            ))
            .child(choices(
                "Motion blur on export",
                self.edit.blur_frames,
                &[(1, "Off"), (2, "Light"), (3, "Strong")],
                |s, v| s.edit.blur_frames = v,
                cx,
            ));
        let preview = div()
            .flex_none()
            .h(px(320.))
            .w_full()
            .overflow_hidden()
            .rounded(px(8.))
            .bg(rgb(0x14171c))
            .children(self.frame.clone().map(|image| img(image).size_full().object_fit(gpui::ObjectFit::Contain)));
        div()
            .size_full()
            .flex()
            .flex_col()
            .track_focus(&self.focus)
            .bg(theme.background)
            .text_color(theme.foreground)
            .on_key_down(cx.listener(|s, e: &KeyDownEvent, w, cx| match e.keystroke.key.as_str() {
                "escape" => w.remove_window(),
                "enter" => s.export(cx),
                "space" => cx.open_with_system(&s.movie.path),
                _ => {}
            }))
            .child(
                scroll_area("review")
                    .flex_1()
                    .min_h_0()
                    .padding(px(20.))
                    .spacing(px(12.))
                    .child(actions)
                    .child(preview)
                    .child(controls),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(10.))
                    .px(px(16.))
                    .py(px(12.))
                    .border_t_1()
                    .border_color(theme.border)
                    .bg(theme.surface)
                    .child(div().text_sm().flex_1().child(if self.message.is_empty() {
                        "Original saved. Export a copy to apply edits.".to_owned()
                    } else {
                        self.message.clone()
                    }))
                    .child(button("done").outline().label("Done").on_click(cx.listener(|_, _, w, _| w.remove_window())))
                    .child(
                        button("export")
                            .primary()
                            .label("Export as…")
                            .disabled(self.saving)
                            .on_click(cx.listener(|s, _, _, cx| s.export(cx))),
                    ),
            )
    }
}
