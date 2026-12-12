//! Tutorial overlays are drawn into the captured frames only. No desktop
//! windows, input interception, or event logs are needed.

use bluesnap_core::{Color, Fonts, Pixmap, TextStyle, render::text_sample};
use bluesnap_platform::{Image, PixelRect, recording::Input};
use tiny_skia::{LineJoin, Paint, PathBuilder, PixmapMut, PixmapPaint, Stroke, Transform};

use super::{Click, Cursor, Options};

#[derive(Default)]
pub struct Effects {
    pressed: bool,
    click: Option<(f64, f32, f32)>,
    pointer: Option<(f32, f32)>,
    key: Option<String>,
    label: Option<(f64, Pixmap)>,
    scratch: Vec<u8>,
}

impl Effects {
    pub fn draw(
        &mut self,
        image: &mut Image,
        target: PixelRect,
        input: Input,
        options: Options,
        time: f64,
        fonts: &Fonts,
    ) {
        let (w, h) = (image.width, image.height);
        let scale = options.scale;
        let pointer = input.pointer.and_then(|(x, y)| {
            let (x, y) = (x - target.x, y - target.y);
            (x >= 0 && y >= 0 && x < target.width && y < target.height).then_some((x as f32, y as f32))
        });
        if input.pressed && !self.pressed {
            self.click = pointer.map(|(x, y)| (time, x, y));
        }
        self.pressed = input.pressed;
        self.pointer = match (pointer, self.pointer) {
            (Some((x, y)), Some((a, b))) if options.smooth && !input.pressed => {
                let t = (15. / options.fps as f32).min(1.);
                Some((a + (x - a) * t, b + (y - b) * t))
            }
            _ => pointer,
        };
        if let Some(ref key) = input.shortcut
            && input.shortcut != self.key
        {
            let color = if options.light_keys { 0xf4f5f7 } else { 0x191c24 };
            self.label = text_sample(fonts, key, TextStyle::Boxed, Color::rgb(color), options.key_size * scale)
                .map(|p| (time, p));
        }
        self.key = input.shortcut;

        // Tiny-skia stores RGBA. Reverse red and blue for the BGRX surface.
        let mut surface = PixmapMut::from_bytes(&mut image.bgrx, w, h).unwrap();
        if let Some((at, x, y)) = self.click
            && options.click != Click::Off
            && time - at < 0.55
        {
            let phase = ((time - at) / 0.55) as f32;
            let r = options.click_size * scale * if options.animate { 0.55 + 0.65 * phase } else { 1. };
            let mut paint = Paint::default();
            let c = Color::rgb(options.click_color);
            let alpha = if options.animate { 1. - phase } else { 1. };
            if let Some(path) = PathBuilder::from_circle(x, y, r) {
                if options.click == Click::Filled {
                    paint.set_color_rgba8(c.b, c.g, c.r, (105. * alpha) as u8);
                    surface.fill_path(&path, &paint, Default::default(), Transform::identity(), None);
                }
                paint.set_color_rgba8(c.b, c.g, c.r, (240. * alpha) as u8);
                surface.stroke_path(
                    &path,
                    &paint,
                    &Stroke { width: 3. * scale, ..Default::default() },
                    Transform::identity(),
                    None,
                );
            }
        }
        if let Some((x, y)) = self.pointer
            && options.cursor != Cursor::Off
        {
            let mut path = PathBuilder::new();
            path.move_to(0., 0.);
            for (a, b) in [(0., 20.), (5., 15.), (9., 24.), (13., 22.), (9., 14.), (16., 14.)] {
                path.line_to(a, b);
            }
            path.close();
            let path = path.finish().unwrap();
            let s = scale * if options.cursor == Cursor::Large { 1.6 } else { 1. };
            let transform = Transform::from_scale(s, s).post_translate(x, y);
            let mut paint = Paint::default();
            paint.set_color_rgba8(255, 255, 255, 255);
            let stroke = Stroke { width: 2.3, line_join: LineJoin::Round, ..Default::default() };
            surface.stroke_path(&path, &paint, &stroke, transform, None);
            paint.set_color_rgba8(22, 18, 18, 255);
            surface.fill_path(&path, &paint, Default::default(), transform, None);
        }

        if options.zoom
            && let Some((at, x, y)) = self.click
            && time - at < 2.
        {
            // Ease in toward the clicked point, hold, then ease back out.
            let age = (time - at) as f32;
            let t = (age.min(2. - age) * 3.).clamp(0., 1.);
            let zoom = 1. + 0.5 * t * t * (3. - 2. * t);
            let dx = (w as f32 * 0.5 - zoom * x).clamp(w as f32 * (1. - zoom), 0.);
            let dy = (h as f32 * 0.5 - zoom * y).clamp(h as f32 * (1. - zoom), 0.);
            let dx = dx.max(-x * (zoom - 1.) * 2.);
            let dy = dy.max(-y * (zoom - 1.) * 2.);
            self.scratch.resize(image.bgrx.len(), 0);
            let mut dest = PixmapMut::from_bytes(&mut self.scratch, w, h).unwrap();
            let src = tiny_skia::PixmapRef::from_bytes(&image.bgrx, w, h).unwrap();
            let paint = PixmapPaint {
                blend_mode: tiny_skia::BlendMode::Source,
                quality: tiny_skia::FilterQuality::Bilinear,
                ..Default::default()
            };
            dest.draw_pixmap(0, 0, src, &paint, Transform::from_scale(zoom, zoom).post_translate(dx, dy), None);
            std::mem::swap(&mut image.bgrx, &mut self.scratch);
        }
        if let Some((at, label)) = &self.label
            && time - at < 1.25
        {
            let (x, y) = options.key_position.origin(w, h, label.width(), label.height());
            let mut dest = PixmapMut::from_bytes(&mut image.bgrx, w, h).unwrap();
            dest.draw_pixmap(x as i32, y as i32, label.as_ref(), &PixmapPaint::default(), Transform::identity(), None);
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
    fn pointer_is_target_relative_and_hidden_outside_the_selection() {
        let area = PixelRect { x: 130, y: 10, width: 100, height: 80 };
        let mut effects = Effects::default();
        let fonts = Fonts::empty();
        let mut image = blank();
        let pointer = |x| Input { pointer: Some((x, 30)), ..Input::default() };
        effects.draw(&mut image, area, pointer(129), Options::default(), 0., &fonts);
        assert_eq!(image.bgrx, blank().bgrx);
        effects.draw(&mut image, area, pointer(140), Options::default(), 0.1, &fonts);
        assert_ne!(image.bgrx, blank().bgrx);
        let off = Options { cursor: Cursor::Off, ..Options::default() };
        let mut image = blank();
        effects.draw(&mut image, area, pointer(140), off, 0.2, &fonts);
        assert_eq!(image.bgrx, blank().bgrx);
    }

    #[test]
    fn click_color_uses_bgr_and_highlight_expires_even_when_button_is_held() {
        let area = PixelRect { x: 0, y: 0, width: 100, height: 80 };
        let options =
            Options { cursor: Cursor::Off, click: Click::Filled, click_color: 0xff0000, ..Options::default() };
        let press = || Input { pointer: Some((50, 40)), pressed: true, shortcut: None };
        let mut effects = Effects::default();
        let fonts = Fonts::empty();
        let mut image = blank();
        effects.draw(&mut image, area, press(), options, 0., &fonts);
        let center = 4 * (40 * 100 + 50);
        assert!(image.bgrx[center + 2] > 0);
        assert_eq!(image.bgrx[center], 0);
        let mut image = blank();
        effects.draw(&mut image, area, press(), options, 1., &fonts);
        assert_eq!(image.bgrx, blank().bgrx);
    }
}
