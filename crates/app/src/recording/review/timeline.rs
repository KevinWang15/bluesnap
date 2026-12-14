//! Trim handles sit just outside the chosen interval, so they stay distinct
//! even for single-frame selections. Drag inside the strip to inspect a frame.
use std::cell::Cell;
use std::rc::Rc;

use gpui::{CursorStyle, MouseDownEvent, canvas, img, relative, rgba};

use super::super::media;
use super::*;
use crate::theme::{LINK, SELECTED, SOFT};

const HANDLE: f32 = 12.;
const TILES: usize = 8;

#[derive(Clone, Copy, PartialEq)]
enum Target {
    Start,
    End,
    Playhead,
}

#[derive(Default)]
pub(super) struct Timeline {
    bounds: Rc<Cell<Bounds<Pixels>>>,
    frames: [Option<Arc<RenderImage>>; TILES],
    drag: Option<Target>,
    grab_offset: f64,
    selected: Option<Target>,
}

pub(super) fn clock(seconds: f64) -> String {
    let centis = (seconds * 100.).round() as u64;
    format!("{:02}:{:02}.{:02}", centis / 6000, centis / 100 % 60, centis % 100)
}

fn set_time(target: Target, edit: &mut Edit, at: f64, duration: f64, fps: u32) -> f64 {
    let step = (1. / fps as f64).min(duration);
    let time = (at / step).round() * step;
    match target {
        Target::Start => {
            edit.start = time.clamp(0., (edit.end - step).max(0.));
            edit.start
        }
        Target::End => {
            edit.end = if at >= duration { duration } else { time.clamp((edit.start + step).min(duration), duration) };
            (edit.end - step).max(edit.start)
        }
        Target::Playhead => time.clamp(edit.start, (edit.end - step).max(edit.start)),
    }
}

impl Timeline {
    pub(super) fn clear_selection(&mut self) {
        self.drag = None;
        self.selected = None;
    }
}

impl Review {
    pub(super) fn load_timeline(&self, cx: &mut Context<Self>) {
        let duration = self.clip.source.duration;
        cx.spawn(async move |this, cx| {
            // Sample a fixed number of frames, one at a time. Seeking avoids
            // walking the entire recording and closing the editor stops the loop.
            for i in 0..TILES {
                let Ok(path) = this.read_with(cx, |s, _| s.clip.source.path.clone()) else { break };
                let at = duration * i as f64 / TILES as f64;
                let frame = cx
                    .background_executor()
                    .spawn(async move {
                        let bytes = media::thumbnail(&path, at).ok()?;
                        crate::gpu_image::render_image(128, 80, bytes)
                    })
                    .await;
                if this
                    .update(cx, |s, cx| {
                        s.timeline.frames[i] = frame;
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }

    fn move_to(&mut self, target: Target, time: f64, w: &Window, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let at = set_time(target, &mut self.clip.edit, time, self.clip.source.duration, self.clip.source.fps);
        self.timeline.selected = Some(target);
        if target != Target::Playhead {
            self.message.clear();
        }
        if (at - self.preview_at).abs() > 0.00001 {
            self.preview(at, w, cx);
        }
        cx.notify();
    }

    pub(super) fn nudge(&mut self, direction: f64, w: &Window, cx: &mut Context<Self>) {
        let target = self.timeline.selected.unwrap_or(Target::Playhead);
        let time = match target {
            Target::Start => self.clip.edit.start,
            Target::End => self.clip.edit.end,
            Target::Playhead => self.preview_at,
        };
        self.move_to(target, time + direction / self.clip.source.fps as f64, w, cx);
    }

    fn at_x(&self, x: Pixels) -> f64 {
        let bounds = self.timeline.bounds.get();
        let pos = f32::from(x - bounds.left()) / f32::from(bounds.size.width).max(1.);
        self.clip.source.duration * pos as f64
    }

    fn begin_drag(&mut self, event: &MouseDownEvent, w: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let at = self.at_x(event.position.x);
        let margin = 4. * self.clip.source.duration / f32::from(self.timeline.bounds.get().size.width).max(1.) as f64;
        let middle = (self.clip.edit.start + self.clip.edit.end) / 2.;
        let target = if at <= self.clip.edit.start + margin && at <= middle {
            Target::Start
        } else if at >= self.clip.edit.end - margin && at > middle {
            Target::End
        } else {
            Target::Playhead
        };
        // The grips extend beyond the interval. Preserve the grab point
        // so pressing a grip does not move the cut before dragging.
        let grip = margin * HANDLE as f64 / 4.;
        let time = match target {
            Target::Start if at >= self.clip.edit.start - grip => self.clip.edit.start,
            Target::End if at <= self.clip.edit.end + grip => self.clip.edit.end,
            _ => at,
        };
        self.timeline.grab_offset = time - at;
        self.timeline.drag = Some(target);
        self.move_to(target, time, w, cx);
    }

    pub(super) fn timeline(&self, cx: &mut Context<Self>) -> Div {
        let duration = self.clip.source.duration;
        let start = (self.clip.edit.start / duration) as f32;
        let end = (self.clip.edit.end / duration) as f32;
        let pos = (self.preview_at / duration) as f32;
        let bounds = self.timeline.bounds.clone();
        let drag = self.timeline.drag;
        let entity = cx.entity();
        let track =
            div()
                .relative()
                .flex_1()
                .h_full()
                .child(
                    canvas(
                        move |b, _, _| bounds.set(b),
                        move |_, _, window, _| {
                            let Some(target) = drag else { return };
                            track_drag(entity, window, move |s, pointer, w, cx| match pointer {
                                Some(p) if s.timeline.drag == Some(target) => {
                                    let time = s.at_x(p.x) + s.timeline.grab_offset;
                                    s.move_to(target, time, w, cx);
                                }
                                Some(_) => {}
                                None => {
                                    s.timeline.drag = None;
                                    cx.notify();
                                }
                            });
                        },
                    )
                    .absolute()
                    .size_full(),
                )
                .child(div().absolute().size_full().flex().bg(rgb(0xdde6f1)).children(self.timeline.frames.iter().map(
                    |frame| {
                        div().flex_1().min_w_0().h_full().overflow_hidden().children(
                            frame.clone().map(|image| img(image).size_full().object_fit(gpui::ObjectFit::Cover)),
                        )
                    },
                )))
                .child(div().absolute().left_0().w(relative(start)).h_full().bg(rgba(0x101927a0)))
                .child(div().absolute().right_0().w(relative(1. - end)).h_full().bg(rgba(0x101927a0)))
                .child(
                    div()
                        .absolute()
                        .left(relative(start))
                        .w(relative(end - start))
                        .h_full()
                        .border_t_2()
                        .border_b_2()
                        .border_color(rgb(BLUE)),
                )
                .child(
                    div()
                        .absolute()
                        .left(relative(pos))
                        .h_full()
                        .w(px(3.))
                        .bg(white())
                        .border_x_1()
                        .border_color(rgba(0x10192790)),
                );
        let handle = |left| {
            div()
                .absolute()
                .h_full()
                .w(px(HANDLE))
                .when(left, |d| d.left(relative(start)).ml(px(-HANDLE)).rounded_l(px(6.)))
                .when(!left, |d| d.left(relative(end)).rounded_r(px(6.)))
                .flex()
                .items_center()
                .justify_center()
                .cursor(CursorStyle::ResizeLeftRight)
                .bg(rgb(BLUE))
                .child(div().w(px(3.)).h(px(18.)).rounded_full().bg(white()))
        };
        let endpoint = |target, title, time| {
            let selected = self.timeline.selected == Some(target);
            div()
                .id(title)
                .flex()
                .items_center()
                .gap(px(6.))
                .cursor_pointer()
                .tooltip(crate::toolbar::tooltip("Select this handle and use the arrow keys to adjust by one frame"))
                .child(div().text_color(rgb(MUTED)).child(title))
                .child(
                    div()
                        .px(px(7.))
                        .py(px(3.))
                        .rounded(px(5.))
                        .font_weight(FontWeight::MEDIUM)
                        .bg(rgb(if selected { SELECTED } else { SOFT }))
                        .text_color(rgb(if selected { LINK } else { INK }))
                        .child(clock(time)),
                )
                .on_click(cx.listener(move |s, _, w, cx| s.move_to(target, time, w, cx)))
        };
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .flex_none()
            .child(
                div()
                    .flex()
                    .gap(px(9.))
                    .items_center()
                    .child(heading("Trim"))
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(rgb(LINK))
                            .bg(rgb(SELECTED))
                            .px(px(6.))
                            .py(px(2.))
                            .rounded(px(5.))
                            .child(clock(self.preview_at)),
                    )
                    .child(div().flex_1())
                    .child(
                        div()
                            .text_color(rgb(MUTED))
                            .text_size(px(12.))
                            .child(format!("{} selected", clock(self.clip.edit.end - self.clip.edit.start))),
                    ),
            )
            .child(
                div()
                    .flex()
                    .h(px(46.))
                    .px(px(HANDLE))
                    .cursor_pointer()
                    .on_mouse_down(MouseButton::Left, cx.listener(Self::begin_drag))
                    .child(track.child(handle(true)).child(handle(false))),
            )
            .child(
                div()
                    .flex()
                    .justify_between()
                    .items_center()
                    .text_size(px(12.))
                    .child(endpoint(Target::Start, "Start", self.clip.edit.start))
                    .child(endpoint(Target::End, "End", self.clip.edit.end)),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moving_trim_handles_keeps_a_frame_and_seeking_preserves_the_range() {
        let mut edit = Edit::new(10.);
        assert_eq!(set_time(Target::Start, &mut edit, 3.2, 10., 10), 3.2);
        set_time(Target::End, &mut edit, 2., 10., 10);
        assert!((edit.end - 3.3).abs() < 0.001);
        set_time(Target::End, &mut edit, 6., 10., 10);
        assert_eq!(set_time(Target::Playhead, &mut edit, 8., 10., 10), 5.9);
        assert_eq!((edit.start, edit.end), (3.2, 6.));
        set_time(Target::Start, &mut edit, 10., 10., 10);
        assert_eq!(edit.start, 5.9);
        set_time(Target::End, &mut edit, 12., 10., 10);
        assert_eq!(edit.end, 10.);
        assert_eq!(clock(59.997), "01:00.00");
    }
}
