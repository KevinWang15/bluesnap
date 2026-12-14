//! The film stays in place while the user moves the crop. The only coordinates
//! saved in an edit are relative to the source, independent of window size.
use std::cell::Cell;
use std::rc::Rc;

use bluesnap_platform::PixelRect;
use gpui::prelude::*;
use gpui::{
    BorderStyle, Bounds, Context, Corners, CursorStyle, Div, MouseButton, MouseDownEvent, Pixels, Point, Window,
    canvas, div, fill, point, px, quad, rgb, rgba, size, transparent_black, white,
};

use super::{Review, track_drag};
use crate::theme::{BLUE, SOFT};

#[derive(Default)]
pub(super) struct CropOverlay {
    image: Rc<Cell<Bounds<Pixels>>>,
    grab: Option<f32>,
}

impl CropOverlay {
    pub(super) fn release(&mut self) {
        self.grab = None;
    }
}

fn fit(bounds: Bounds<Pixels>, (w, h): (u32, u32)) -> Bounds<Pixels> {
    let scale = (f32::from(bounds.size.width) / w as f32).min(f32::from(bounds.size.height) / h as f32);
    let image = size(px(w as f32 * scale), px(h as f32 * scale));
    Bounds::new(bounds.center() - point(image.width / 2., image.height / 2.), image)
}

fn crop_bounds(image: Bounds<Pixels>, (w, h): (u32, u32), crop: PixelRect) -> Bounds<Pixels> {
    let dx = image.size.width / w as f32;
    let dy = image.size.height / h as f32;
    Bounds::new(
        image.origin + point(dx * crop.x as f32, dy * crop.y as f32),
        size(dx * crop.width as f32, dy * crop.height as f32),
    )
}

fn paint_crop(image: Bounds<Pixels>, crop: Bounds<Pixels>, moving: bool, window: &mut Window) {
    let (l, t, r, b) = (crop.left(), crop.top(), crop.right(), crop.bottom());
    for (start, end) in [
        (image.origin, point(l, image.bottom())),
        (point(r, image.top()), image.bottom_right()),
        (point(l, image.top()), point(r, t)),
        (point(l, b), point(r, image.bottom())),
    ] {
        if start.x < end.x && start.y < end.y {
            window.paint_quad(fill(Bounds::from_corners(start, end), rgba(0x0b1729ac)));
        }
    }
    if moving {
        for part in [1. / 3., 2. / 3.] {
            let x = l + crop.size.width * part;
            let y = t + crop.size.height * part;
            window.paint_quad(fill(Bounds::new(point(x, t), size(px(1.), crop.size.height)), rgba(0xffffff99)));
            window.paint_quad(fill(Bounds::new(point(l, y), size(crop.size.width, px(1.))), rgba(0xffffff99)));
        }
    }
    window.paint_quad(quad(crop, px(0.), transparent_black(), px(3.), white(), BorderStyle::Solid));
    window.paint_quad(quad(crop, px(0.), transparent_black(), px(2.), rgb(BLUE), BorderStyle::Solid));
}

impl Review {
    pub(super) fn crop_hint(&self) -> String {
        let (w, h) = self.clip.source.size;
        match self.clip.edit.crop((w, h)) {
            Some(c) => format!("{} × {} px  ·  Drag the frame to reposition", c.width, c.height),
            None => format!("{w} × {h} px  ·  Full frame"),
        }
    }

    fn begin_crop(&mut self, ev: &MouseDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() || !self.crop.image.get().contains(&ev.position) {
            return;
        }
        self.move_crop(ev.position, cx);
    }

    fn move_crop(&mut self, point: Point<Pixels>, cx: &mut Context<Self>) {
        let size = self.clip.source.size;
        let Some(cut) = self.clip.edit.crop(size) else { return };
        let image = self.crop.image.get();
        let frame = crop_bounds(image, size, cut);
        let (pointer, start, length, travel) = if cut.width < size.0 as i32 {
            (point.x - image.left(), frame.left() - image.left(), frame.size.width, image.size.width - frame.size.width)
        } else {
            (point.y - image.top(), frame.top() - image.top(), frame.size.height, image.size.height - frame.size.height)
        };
        if travel <= px(0.) || self.busy.is_some() {
            return;
        }
        // Preserve the point grabbed inside the frame. Clicking a shaded
        // area instead moves the center to the pointer.
        let grab = self
            .crop
            .grab
            .get_or_insert_with(|| f32::from(if frame.contains(&point) { pointer - start } else { length / 2. }));
        self.clip.edit.crop_position = ((f32::from(pointer) - *grab) / f32::from(travel)).clamp(0., 1.);
        self.message.clear();
        cx.notify();
    }

    pub(super) fn screen(&self, compact: bool, cx: &Context<Self>) -> Div {
        let frame = self.frame.clone();
        let size = self.clip.source.size;
        let crop = self.clip.edit.crop(size);
        let image_bounds = self.crop.image.clone();
        let moving = self.crop.grab.is_some();
        let view = cx.entity();
        div()
            .w_full()
            .relative()
            .overflow_hidden()
            .rounded(px(10.))
            .bg(rgb(SOFT))
            .when(compact, |d| d.flex_none().h(px(230.)))
            .when(!compact, |d| d.flex_1().min_h(px(185.)))
            .when(crop.is_some() && frame.is_some() && self.busy.is_none(), |d| {
                d.cursor(if moving { CursorStyle::ClosedHand } else { CursorStyle::OpenHand })
                    .on_mouse_down(MouseButton::Left, cx.listener(Self::begin_crop))
            })
            .child(
                canvas(
                    move |bounds, _, _| {
                        let image = fit(bounds, size);
                        image_bounds.set(image);
                        image
                    },
                    move |_, image, window, _| {
                        let Some(frame) = frame else { return };
                        window.paint_image(image, image, Corners::default(), frame, 0, false).ok();
                        if let Some(cut) = crop {
                            paint_crop(image, crop_bounds(image, size, cut), moving, window);
                        }
                        if moving {
                            track_drag(view, window, |s, pointer, _, cx| match pointer {
                                Some(p) if s.crop.grab.is_some() => s.move_crop(p, cx),
                                Some(_) => {}
                                None => {
                                    s.crop.release();
                                    cx.notify();
                                }
                            });
                        }
                    },
                )
                .absolute()
                .size_full(),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recording::media::{Aspect, Edit};

    #[test]
    fn crop_overlay_matches_the_visible_image_in_a_resized_window() {
        let screen = Bounds::new(point(px(25.), px(35.)), size(px(500.), px(300.)));
        let edit = Edit { aspect: Aspect::Square, crop_position: 1., ..Edit::new(1.) };
        for (source, left, top, side) in [((1000, 400), 325., 85., 200.), ((400, 1000), 215., 215., 120.)] {
            let image = fit(screen, source);
            let crop = crop_bounds(image, source, edit.crop(source).unwrap());
            let expected = Bounds::new(point(px(left), px(top)), size(px(side), px(side)));
            // A fractional scale can put the edge a few millionths of a pixel away.
            for scale in [1., 1.25, 2.] {
                let physical = |v: Pixels| (v * scale).round();
                assert_eq!(crop.map(physical), expected.map(physical));
            }
        }
    }
}
