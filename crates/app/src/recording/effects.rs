//! Vector tutorial overlays drawn crisply onto BGRX video frames.
//! Shared by both the live non-zoom capture loop and the post-process zoom
//! compositor so cursor, click ripples, and shortcuts always render at native
//! vector sharpness after any viewport transform.

use bluesnap_core::{Color, Fonts, Pixmap, TextStyle, render::text_sample};
use bluesnap_platform::{
    Image, PixelRect,
    recording::{Input, ZoomViewport},
};
use tiny_skia::{LineJoin, Paint, PathBuilder, PixmapMut, PixmapPaint, Stroke, Transform};

use super::zoom::{FrameSample, Spring, full_viewport};
use super::{Click, Cursor, Options};

const CLICK_DURATION: f64 = 0.55;
pub(super) const SHORTCUT_DURATION: f64 = 1.25;
const SHORTCUT_FADE_OUT: f64 = 0.20;
const LIVE_CURSOR_OMEGA: f32 = 28.0;

#[derive(Default)]
pub struct Effects {
    pressed: bool,
    last_time: Option<f64>,
    clicks: Vec<(f64, f32, f32)>,
    pointer_spring: Option<(Spring, Spring)>,
    label: Option<(f64, String, Pixmap)>,
}

/// Converts a display-local pointer into target-relative coordinates, hiding
/// pointers outside the recorded rectangle.
pub fn relative_pointer(pointer: Option<(i32, i32)>, target: PixelRect) -> Option<(f32, f32)> {
    pointer.and_then(|(x, y)| {
        let (x, y) = (x - target.x, y - target.y);
        (x >= 0 && y >= 0 && x < target.width && y < target.height).then_some((x as f32, y as f32))
    })
}

impl Effects {
    /// Live capture path (used when click-zoom is Off): updates internal
    /// spring-smoothed cursor + click state and paints vector overlays at 1×.
    pub fn draw(&mut self, image: &mut Image, target: PixelRect, input: Input, options: Options, time: f64) {
        let pointer = relative_pointer(input.pointer, target);
        let dt = self.last_time.map_or(0.0, |prev| (time - prev).clamp(1e-4, 0.1) as f32);
        self.last_time = Some(time);

        if input.pressed && !self.pressed
            && let Some((x, y)) = pointer
        {
            self.record_click(time, x, y);
        }
        self.pressed = input.pressed;

        let smoothed = match (pointer, self.pointer_spring) {
            (Some((x, y)), Some((mut sx, mut sy))) if options.smooth && !input.pressed && dt > 0.0 => {
                sx.step(x, LIVE_CURSOR_OMEGA, dt);
                sy.step(y, LIVE_CURSOR_OMEGA, dt);
                self.pointer_spring = Some((sx, sy));
                Some((sx.pos, sy.pos))
            }
            (Some((x, y)), _) => {
                self.pointer_spring = Some((Spring::new(x), Spring::new(y)));
                Some((x, y))
            }
            (None, _) => {
                self.pointer_spring = None;
                None
            }
        };

        let view = full_viewport(image.width, image.height);
        self.draw_pointer_and_clicks(image, smoothed, view, options, time);
    }

    /// Post-process path (used when click-zoom is On): accepts pre-smoothed
    /// offline pointer coordinates and draws crisp vector clicks and cursor
    /// *after* the frame has been zoomed to `view`.
    pub fn draw_zoomed(
        &mut self,
        image: &mut Image,
        sample: &FrameSample,
        pointer: Option<(f32, f32)>,
        view: ZoomViewport,
        options: Options,
    ) {
        if sample.pressed && !self.pressed
            && let Some((x, y)) = sample.pointer.or(pointer)
        {
            self.record_click(sample.time, x, y);
        }
        self.pressed = sample.pressed;
        self.draw_pointer_and_clicks(image, pointer, view, options, sample.time);
    }

    fn record_click(&mut self, time: f64, x: f32, y: f32) {
        self.clicks.retain(|&(at, _, _)| time - at < CLICK_DURATION);
        if self.clicks.len() >= 8 {
            self.clicks.remove(0);
        }
        self.clicks.push((time, x, y));
    }

    fn draw_pointer_and_clicks(
        &mut self,
        image: &mut Image,
        pointer: Option<(f32, f32)>,
        view: ZoomViewport,
        options: Options,
        time: f64,
    ) {
        let (w, h) = (image.width, image.height);
        let zoom = (w as f32 / view.width.max(1.0)).max(1.0);
        let scale = options.scale;
        let map = |x: f32, y: f32| ((x - view.left) * zoom, (y - view.top) * zoom);

        self.clicks.retain(|&(at, _, _)| time >= at && time - at < CLICK_DURATION);
        let mut surface = PixmapMut::from_bytes(&mut image.bgrx, w, h).unwrap();

        if options.click != Click::Off {
            let c = Color::rgb(options.click_color);
            // Grow click rings gently with zoom so they feel grounded to UI elements.
            let ring_scale = scale * (1.0 + 0.35 * (zoom - 1.0));
            for &(at, cx, cy) in &self.clicks {
                let (x, y) = map(cx, cy);
                let phase = ((time - at) / CLICK_DURATION) as f32;
                let eased = 1.0 - (1.0 - phase).powi(3);
                let r = options.click_size * ring_scale * if options.animate { 0.45 + 0.75 * eased } else { 1.0 };
                let alpha = if options.animate { (1.0 - phase).powi(2) } else { 1.0 };
                if let Some(path) = PathBuilder::from_circle(x, y, r) {
                    let mut paint = Paint::default();
                    if options.click == Click::Filled {
                        // Tiny-skia stores RGBA; swap R and B for the BGRX surface.
                        paint.set_color_rgba8(c.b, c.g, c.r, (105.0 * alpha) as u8);
                        surface.fill_path(&path, &paint, Default::default(), Transform::identity(), None);
                    }
                    paint.set_color_rgba8(c.b, c.g, c.r, (240.0 * alpha) as u8);
                    surface.stroke_path(
                        &path,
                        &paint,
                        &Stroke { width: 3.0 * ring_scale, ..Default::default() },
                        Transform::identity(),
                        None,
                    );
                }
            }
        }

        if let Some((px, py)) = pointer
            && options.cursor != Cursor::Off
        {
            let (x, y) = map(px, py);
            if x > -80.0 && y > -80.0 && x < w as f32 + 80.0 && y < h as f32 + 80.0 {
                let mut path = PathBuilder::new();
                path.move_to(0.0, 0.0);
                for (a, b) in [(0.0, 20.0), (5.0, 15.0), (9.0, 24.0), (13.0, 22.0), (9.0, 14.0), (16.0, 14.0)] {
                    path.line_to(a, b);
                }
                path.close();
                let path = path.finish().unwrap();
                let base = if options.cursor == Cursor::Large { 1.6 } else { 1.0 };
                let s = scale * base * (1.0 + 0.18 * (zoom - 1.0));
                let transform = Transform::from_scale(s, s).post_translate(x, y);
                let shadow_ts = Transform::from_scale(s, s).post_translate(x + 1.4 * s, y + 2.0 * s);
                let mut paint = Paint::default();
                let stroke = Stroke { width: 2.3, line_join: LineJoin::Round, ..Default::default() };

                // Subtle soft drop shadow improves legibility over light backgrounds.
                paint.set_color_rgba8(0, 0, 0, 56);
                surface.stroke_path(&path, &paint, &stroke, shadow_ts, None);
                surface.fill_path(&path, &paint, Default::default(), shadow_ts, None);

                paint.set_color_rgba8(255, 255, 255, 255);
                surface.stroke_path(&path, &paint, &stroke, transform, None);
                paint.set_color_rgba8(22, 18, 18, 255);
                surface.fill_path(&path, &paint, Default::default(), transform, None);
            }
        }
    }

    pub fn clear_shortcut(&mut self) {
        self.label = None;
    }

    pub fn shown_shortcut(&self) -> Option<&str> {
        self.label.as_ref().map(|(_, text, _)| text.as_str())
    }

    // Draw last, so neither click zoom nor the camera can cover the shortcut.
    pub fn shortcut(
        &mut self,
        image: &mut Image,
        shortcut: Option<String>,
        options: Options,
        time: f64,
        fonts: &Fonts,
    ) {
        if !options.shortcuts {
            self.clear_shortcut();
            return;
        }
        if let Some(key) = shortcut {
            if let Some((at, text, _)) = &mut self.label
                && *text == key
            {
                *at = time;
            } else {
                let color = if options.light_keys { 0xf4f5f7 } else { 0x191c24 };
                self.label =
                    text_sample(fonts, &key, TextStyle::Boxed, Color::rgb(color), options.key_size * options.scale)
                        .map(|mut p| {
                            // `text_sample` produces RGBA; swap R and B once for BGRX compositing.
                            for px in p.data_mut().as_chunks_mut::<4>().0 {
                                px.swap(0, 2);
                            }
                            (time, key, p)
                        });
            }
        }
        let (w, h) = (image.width, image.height);
        if let Some((at, _, label)) = &self.label {
            let age = time - at;
            if age >= SHORTCUT_DURATION {
                self.clear_shortcut();
                return;
            }
            let opacity = ((SHORTCUT_DURATION - age) / SHORTCUT_FADE_OUT).min(1.0) as f32;
            let (x, y) = options.shortcut_origin(w, h, label.width(), label.height());
            let mut dest = PixmapMut::from_bytes(&mut image.bgrx, w, h).unwrap();
            let paint = PixmapPaint { opacity, ..PixmapPaint::default() };
            dest.draw_pixmap(x as i32, y as i32, label.as_ref(), &paint, Transform::identity(), None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn blank() -> Image {
        Image { width: 100, height: 80, bgrx: vec![0; 100 * 80 * 4] }
    }

    #[test]
    fn shortcuts_are_opt_in_and_remain_visible_briefly_after_release() {
        use bluesnap_core::{FontFamily, FontSet};
        use bluesnap_platform::Platform;
        let platform = bluesnap_platform::native();
        let [sans, rounded, mono] = FontFamily::ALL.map(|family| FontSet::from_sources(&platform.fonts(family)));
        let fonts = Fonts::new(sans, rounded, mono);
        let mut effects = Effects::default();
        let draw = |effects: &mut Effects, enabled, pressed: bool, at| {
            let mut image = Image { width: 480, height: 240, bgrx: vec![0; 480 * 240 * 4] };
            let options = Options { shortcuts: enabled, ..Options::default() };
            effects.shortcut(&mut image, pressed.then(|| "Ctrl + C".to_string()), options, at, &fonts);
            image.bgrx
        };
        let blank = draw(&mut effects, false, true, 0.);
        assert!(blank.iter().all(|&v| v == 0));
        let held = draw(&mut effects, true, true, 0.1);
        assert!(held.as_chunks::<4>().0.iter().any(|pixel| pixel[0] > 200 && pixel[1] > 200 && pixel[2] > 200));
        assert!(held == draw(&mut effects, true, true, 2.));
        assert!(held == draw(&mut effects, true, false, 2.5));
        assert_eq!(effects.shown_shortcut(), Some("Ctrl + C"));
        assert!(blank == draw(&mut effects, true, false, 3.4));
        assert_eq!(effects.shown_shortcut(), None);
        assert!(held == draw(&mut effects, true, true, 4.));
        assert!(blank == draw(&mut effects, false, true, 4.1));
        assert_eq!(effects.shown_shortcut(), None);
        assert!(blank == draw(&mut effects, true, false, 4.2));
    }

    #[test]
    fn pointer_is_target_relative_and_hidden_outside_the_selection() {
        let area = PixelRect { x: 130, y: 10, width: 100, height: 80 };
        let mut effects = Effects::default();
        let mut image = blank();
        let pointer = |x| Input { pointer: Some((x, 30)), pressed: false };
        effects.draw(&mut image, area, pointer(129), Options::default(), 0.);
        assert_eq!(image.bgrx, blank().bgrx);
        effects.draw(&mut image, area, pointer(140), Options::default(), 0.1);
        assert_ne!(image.bgrx, blank().bgrx);
        let off = Options { cursor: Cursor::Off, ..Options::default() };
        let mut image = blank();
        effects.draw(&mut image, area, pointer(140), off, 0.2);
        assert_eq!(image.bgrx, blank().bgrx);
    }

    #[test]
    fn click_color_uses_bgr_and_highlight_expires_even_when_button_is_held() {
        let area = PixelRect { x: 0, y: 0, width: 100, height: 80 };
        let options =
            Options { cursor: Cursor::Off, click: Click::Filled, click_color: 0xff0000, ..Options::default() };
        let press = || Input { pointer: Some((50, 40)), pressed: true };
        let mut effects = Effects::default();
        let mut image = blank();
        effects.draw(&mut image, area, press(), options, 0.);
        let center = 4 * (40 * 100 + 50);
        assert!(image.bgrx[center + 2] > 0);
        assert_eq!(image.bgrx[center], 0);
        let mut image = blank();
        effects.draw(&mut image, area, press(), options, 1.);
        assert_eq!(image.bgrx, blank().bgrx);
    }

    #[test]
    fn post_zoom_cursor_maps_to_viewport_center() {
        let mut effects = Effects::default();
        let mut image = blank();
        let options = Options { cursor: Cursor::Normal, click: Click::Off, ..Options::default() };
        // Zoomed 2x onto [50..100, 40..80]; pointer at source (75, 60) maps to output center (50, 40).
        let view = ZoomViewport { left: 50.0, top: 40.0, width: 50.0, height: 40.0 };
        let sample = FrameSample {
            time: 0.0,
            pointer: Some((75.0, 60.0)),
            pressed: false,
            shortcut: None,
            shortcuts_enabled: false,
        };
        effects.draw_zoomed(&mut image, &sample, Some((75.0, 60.0)), view, options);
        let center = 4 * (40 * 100 + 50);
        assert_ne!(&image.bgrx[center..center + 3], &[0, 0, 0]);
    }

    #[test]
    fn rapid_clicks_keep_overlapping_ripples() {
        let area = PixelRect { x: 0, y: 0, width: 100, height: 80 };
        let options =
            Options { cursor: Cursor::Off, click: Click::Filled, click_color: 0x00ff00, ..Options::default() };
        let mut effects = Effects::default();
        let mut image = blank();
        effects.draw(&mut image, area, Input { pointer: Some((20, 40)), pressed: true }, options, 0.0);
        effects.draw(&mut image, area, Input { pointer: Some((20, 40)), pressed: false }, options, 0.05);
        let mut image = blank();
        effects.draw(&mut image, area, Input { pointer: Some((80, 40)), pressed: true }, options, 0.10);
        let left = 4 * (40 * 100 + 20);
        let right = 4 * (40 * 100 + 80);
        assert!(image.bgrx[left + 1] > 0, "first click ripple disappeared prematurely");
        assert!(image.bgrx[right + 1] > 0, "second click ripple not drawn");
    }
}
