//! CPU rasterization of annotations with tiny-skia.
//!
//! The same code renders the live annotation layer and the final exported image.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;

use tiny_skia::{
    BlendMode, FillRule, FilterQuality, LineCap, LineJoin, Paint, PathBuilder, Pattern, Pixmap, PixmapPaint, SpreadMode,
    Stroke, Transform,
};

use crate::composition::{BackgroundStyle, Composition, Element, PlacedImage};
use crate::geom::{Point, Rect};
use crate::outline::WindowOutline;
pub use crate::pixels::{swap_red_blue, to_bgra_straight, to_rgba_straight};
use crate::pixels::{blur_margin, crop, gaussian_blur, par_map, pixelate, pixmap_from_rgba};
use crate::shape::{ArrowPath, Geometry, Metrics, RedactShape, Shape, arrow_head_len, counter_box, counter_font_size, text_box};
use crate::style::{
    ArrowStyle, COUNTER_DARK_TEXT, Color, HIGHLIGHT_ALPHA, REDACT_GRAY, RedactEffect, TextBackdrop, TextStyle, Tool,
    spotlight_alpha,
};
use crate::text::{FontSet, Fonts};

/// The frozen screenshot an editing session works on.
pub struct Document {
    image: Arc<Pixmap>,
    effects: EffectCache,
}

impl Document {
    /// Wraps opaque RGBA8 pixels. Returns `None` if `rgba` does not match the size.
    pub fn from_rgba(width: u32, height: u32, rgba: Vec<u8>) -> Option<Self> {
        Some(Self::from_pixmap(pixmap_from_rgba(width, height, rgba)?))
    }

    /// Wraps an opaque image.
    pub fn from_pixmap(image: Pixmap) -> Self {
        Self { image: Arc::new(image), effects: EffectCache::default() }
    }

    /// Shares the immutable capture pixels with a worker. Effect tiles stay local to each renderer.
    pub(crate) fn snapshot(&self) -> Self {
        Self { image: self.image.clone(), effects: EffectCache::default() }
    }

    pub fn width(&self) -> u32 {
        self.image.width()
    }

    pub fn height(&self) -> u32 {
        self.image.height()
    }

    pub fn bounds(&self) -> Rect {
        Rect::new(0.0, 0.0, self.width() as f32, self.height() as f32)
    }

    pub fn image(&self) -> &Pixmap {
        &self.image
    }

    pub fn into_pixmap(self) -> Pixmap {
        Arc::unwrap_or_clone(self.image)
    }

    /// The color at pixel (`x`, `y`), if it's in the image.
    pub fn color_at(&self, x: i32, y: i32) -> Option<Color> {
        let p = self.image.pixel(u32::try_from(x).ok()?, u32::try_from(y).ok()?)?;
        // Screenshots are opaque, so premultiplied and straight are the same.
        Some(Color { r: p.red(), g: p.green(), b: p.blue(), a: 255 })
    }

    /// The screenshot under `area` with `effect` applied at `amount` (see
    /// [`RedactEffect::amount`]), and the image position of its top-left corner
    /// (the area is rounded out to whole tiles).
    pub fn effect_region(&self, effect: RedactEffect, amount: u32, area: Rect) -> Option<(Pixmap, (u32, u32))> {
        self.effects.region(&self.image, effect, amount, area)
    }
}

/// Side of a cached effect tile, in pixels.
const EFFECT_TILE: u32 = 256;
/// Effect variants (effect and amount) kept; slider drags cycle through many.
const EFFECT_VARIANTS: usize = 4;

/// Effect images of the screenshot, computed in tiles on demand so only the
/// pixels under redactions are ever processed, even in very large images.
#[derive(Default)]
struct EffectCache {
    /// Most recently used last; tiles keyed by (column, row).
    variants: RefCell<Vec<((RedactEffect, u32), EffectTiles)>>,
}

/// One effect variant's computed tiles, by (column, row).
type EffectTiles = HashMap<(u32, u32), Pixmap>;

impl EffectCache {
    fn region(&self, image: &Pixmap, effect: RedactEffect, amount: u32, area: Rect) -> Option<(Pixmap, (u32, u32))> {
        self.region_at(image, (0, 0), (image.width(), image.height()), effect, amount, area)
    }

    fn region_at(
        &self,
        image: &Pixmap,
        origin: (u32, u32),
        canvas_size: (u32, u32),
        effect: RedactEffect,
        amount: u32,
        area: Rect,
    ) -> Option<(Pixmap, (u32, u32))> {
        let (w, h) = canvas_size;
        let area = area.round_out().intersect(&Rect::new(0.0, 0.0, w as f32, h as f32))?;
        let (c0, c1) = (area.x as u32 / EFFECT_TILE, (area.right() as u32).div_ceil(EFFECT_TILE));
        let (r0, r1) = (area.y as u32 / EFFECT_TILE, (area.bottom() as u32).div_ceil(EFFECT_TILE));
        let mut variants = self.variants.borrow_mut();
        let key = (effect, amount);
        let at = match variants.iter().position(|(k, _)| *k == key) {
            Some(i) => i,
            None => {
                if variants.len() == EFFECT_VARIANTS {
                    variants.remove(0);
                }
                variants.push((key, HashMap::new()));
                variants.len() - 1
            }
        };
        let entry = variants.remove(at);
        variants.push(entry);
        let tiles = &mut variants.last_mut().expect("just pushed").1;

        let tile_rect = |(col, row): (u32, u32)| {
            Rect::from_edges(
                (col * EFFECT_TILE) as f32,
                (row * EFFECT_TILE) as f32,
                ((col + 1) * EFFECT_TILE).min(w) as f32,
                ((row + 1) * EFFECT_TILE).min(h) as f32,
            )
        };
        let wanted: Vec<(u32, u32)> = (r0..r1).flat_map(|row| (c0..c1).map(move |col| (col, row))).collect();
        let missing: Vec<(u32, u32)> = wanted.iter().copied().filter(|k| !tiles.contains_key(k)).collect();
        for (key, tile) in missing
            .iter()
            .zip(par_map(&missing, |&k| effect_tile_at(image, origin, canvas_size, effect, amount, tile_rect(k))))
        {
            tiles.insert(*key, tile?);
        }

        let (x0, y0) = (c0 * EFFECT_TILE, r0 * EFFECT_TILE);
        let (x1, y1) = ((c1 * EFFECT_TILE).min(w), (r1 * EFFECT_TILE).min(h));
        let mut out = Pixmap::new(x1 - x0, y1 - y0)?;
        let out_stride = (x1 - x0) as usize * 4;
        for key in wanted {
            let (tile, pixels) = (tile_rect(key), &tiles[&key]);
            let (tx, ty) = (tile.x as u32 - x0, tile.y as u32 - y0);
            let tile_stride = pixels.width() as usize * 4;
            for (i, line) in pixels.data().chunks_exact(tile_stride).enumerate() {
                let at = (ty as usize + i) * out_stride + tx as usize * 4;
                out.data_mut()[at..at + tile_stride].copy_from_slice(line);
            }
        }
        Some((out, (x0, y0)))
    }
}

/// Source pixels needed for a pixel-aligned effect output area inside the canvas.
pub(crate) fn effect_sample_bounds(canvas_size: (u32, u32), effect: RedactEffect, amount: u32, area: Rect) -> Option<Rect> {
    let (w, h) = canvas_size;
    let (x0, y0, x1, y1) = (area.x as u32, area.y as u32, area.right() as u32, area.bottom() as u32);
    let [l, t, r, b] = match effect {
        RedactEffect::Mosaic => {
            let block = amount.max(1);
            let down = |v: u32| v / block * block;
            let up = |v: u32, max: u32| (v.div_ceil(block) * block).min(max);
            [down(x0), down(y0), up(x1, w), up(y1, h)]
        }
        RedactEffect::Blur => {
            let m = blur_margin(amount as f32 / 2.0) as u32;
            [x0.saturating_sub(m), y0.saturating_sub(m), (x1 + m).min(w), (y1 + m).min(h)]
        }
        RedactEffect::Gray => return None,
    };
    Some(Rect::from_edges(l as f32, t as f32, r as f32, b as f32))
}

fn apply_effect(source: &Pixmap, effect: RedactEffect, amount: u32) -> Pixmap {
    match effect {
        RedactEffect::Mosaic => pixelate(source, amount),
        RedactEffect::Blur => gaussian_blur(source, amount as f32 / 2.0),
        RedactEffect::Gray => unreachable!("solid fill does not sample pixels"),
    }
}

/// `effect` over `tile` (in canvas coordinates) sampled from `image` whose
/// top-left sits at canvas pixel `origin`.
fn effect_tile_at(
    image: &Pixmap,
    origin: (u32, u32),
    canvas_size: (u32, u32),
    effect: RedactEffect,
    amount: u32,
    tile: Rect,
) -> Option<Pixmap> {
    let sample = effect_sample_bounds(canvas_size, effect, amount, tile)?;
    let sx = (sample.x as u32).checked_sub(origin.0)?;
    let sy = (sample.y as u32).checked_sub(origin.1)?;
    let source = crop(image, sx, sy, sample.w as u32, sample.h as u32)?;
    let done = apply_effect(&source, effect, amount);
    crop(&done, (tile.x - sample.x) as u32, (tile.y - sample.y) as u32, tile.w as u32, tile.h as u32)
}

/// IME composition underline for a text shape: (index into the rendered shapes, byte range in its content).
pub type Underline = (usize, Range<usize>);

/// Renders `shapes` onto a transparent pixmap covering `region` (pixel aligned).
pub fn render_layer(doc: &Document, region: Rect, shapes: &[&Shape], m: Metrics, underline: Option<Underline>) -> Option<Pixmap> {
    let mut pixmap = Pixmap::new(region.w as u32, region.h as u32)?;
    draw_shapes(&mut pixmap, doc, shapes, m, Point::new(region.x, region.y), underline);
    Some(pixmap)
}

/// Corner radius of each spotlight cutout, in logical pixels.
const SPOTLIGHT_RADIUS_LOGICAL: f32 = 8.0;

/// Renders a unified dark dim mask covering `region` (pixel aligned), with every
/// non-degenerate spotlight in `spotlights` cleanly punched out (union, never
/// double-dimmed or XOR'd where spotlights overlap).
pub fn render_spotlight_mask(region: Rect, spotlights: &[Rect], opacity: f32, scale: f32) -> Option<Pixmap> {
    let mut pixmap = Pixmap::new(region.w as u32, region.h as u32)?;
    pixmap.fill(tiny_skia::Color::from_rgba8(0, 0, 0, spotlight_alpha(opacity)));
    let clear = Paint { blend_mode: BlendMode::Clear, anti_alias: true, ..Paint::default() };
    let ts = Transform::from_translate(-region.x, -region.y);
    let radius = SPOTLIGHT_RADIUS_LOGICAL * scale;
    for r in spotlights {
        if r.w >= 2.0
            && r.h >= 2.0
            && let Some(path) = rounded_rect(*r, radius)
        {
            pixmap.fill_path(&path, &clear, FillRule::Winding, ts, None);
        }
    }
    Some(pixmap)
}

fn active_spotlights<'a>(shapes: impl IntoIterator<Item = &'a Shape>) -> Option<(Vec<Rect>, f32)> {
    let mut rects = Vec::new();
    let mut opacity = None;
    for s in shapes {
        if !s.is_degenerate()
            && let Some((r, op)) = s.spotlight()
        {
            rects.push(r);
            opacity.get_or_insert(op);
        }
    }
    Some((rects, opacity?))
}

/// The final image: the screenshot cropped to `region` with all shapes drawn on top.
pub fn export(doc: &Document, region: Rect, shapes: &[Shape], m: Metrics) -> Option<Pixmap> {
    export_within(doc, region, None, shapes, m)
}

/// Like [`export`], with the screenshot clipped to a snapped window's rounded
/// `outline` first (so its corners are transparent). Shapes are drawn after
/// clipping, so annotations reaching into a corner stay whole.
pub fn export_within(
    doc: &Document,
    region: Rect,
    outline: Option<&WindowOutline>,
    shapes: &[Shape],
    m: Metrics,
) -> Option<Pixmap> {
    let region = region.round().intersect(&doc.bounds())?;
    let mut pixmap = crop(doc.image(), region.x as u32, region.y as u32, region.w as u32, region.h as u32)?;
    let origin = Point::new(region.x, region.y);
    if let Some(outline) = outline {
        outline.clip(&mut pixmap, origin);
    }
    if let Some((spotlights, opacity)) = active_spotlights(shapes.iter()) {
        let redacts: Vec<&Shape> = shapes.iter().filter(|s| s.tool() == Tool::Redact).collect();
        draw_shapes(&mut pixmap, doc, &redacts, m, origin, None);
        if let Some(mut mask) = render_spotlight_mask(region, &spotlights, opacity, m.scale) {
            if let Some(outline) = outline {
                outline.clip(&mut mask, origin);
            }
            pixmap.draw_pixmap(0, 0, mask.as_ref(), &PixmapPaint::default(), Transform::identity(), None);
        }
        let callouts: Vec<&Shape> =
            shapes.iter().filter(|s| !matches!(s.tool(), Tool::Redact | Tool::Spotlight)).collect();
        draw_shapes(&mut pixmap, doc, &callouts, m, origin, None);
    } else {
        let shapes: Vec<&Shape> = shapes.iter().collect();
        draw_shapes(&mut pixmap, doc, &shapes, m, origin, None);
    }
    Some(pixmap)
}

/// One drop-shadow layer in canvas pixels, shared between the CPU rasterizer
/// and the GPUI live canvas so preview and export match.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShadowSpec {
    pub offset_y: f32,
    pub sigma: f32,
    pub spread: f32,
    pub alpha: f32,
}

/// Two stacked drop-shadow layers (deep soft elevation + subtle ambient contact)
/// in canvas pixels for a screenshot card at `shadow` strength (`0.0..=1.0`).
pub fn card_shadow_specs(shadow: f32, scale: f32) -> Option<[ShadowSpec; 2]> {
    let s = shadow.clamp(0.0, 1.0);
    if s <= 0.001 {
        return None;
    }
    Some([
        ShadowSpec {
            offset_y: (8.0 + 16.0 * s) * scale,
            sigma: (10.0 + 18.0 * s) * scale,
            spread: (-2.0 - 4.0 * s) * scale,
            alpha: 0.10 + 0.30 * s,
        },
        ShadowSpec {
            offset_y: (2.0 + 4.0 * s) * scale,
            sigma: (3.0 + 5.0 * s) * scale,
            spread: 0.0,
            alpha: 0.06 + 0.14 * s,
        },
    ])
}

/// Aspect-fill ("cover") placement of a `(src_w, src_h)` backdrop image
/// centered inside `canvas` so it fills the canvas with no stretching.
pub fn backdrop_cover_rect(canvas: Rect, src_w: u32, src_h: u32) -> Rect {
    let (sw, sh) = (src_w.max(1) as f32, src_h.max(1) as f32);
    let scale = (canvas.w / sw).max(canvas.h / sh);
    let w = sw * scale;
    let h = sh * scale;
    Rect::new(canvas.x + (canvas.w - w) * 0.5, canvas.y + (canvas.h - h) * 0.5, w, h)
}

fn card_shadow_extent(style: &BackgroundStyle, scale: f32) -> f32 {
    let Some(specs) = card_shadow_specs(style.shadow, scale) else {
        return 0.0;
    };
    specs
        .iter()
        .map(|sp| (sp.sigma * 3.0 + sp.offset_y.abs() + sp.spread.max(0.0)).ceil())
        .fold(0.0, f32::max)
}

/// Fills `pixmap` (whose top-left sits at canvas `origin`) with the canvas
/// background color and optional aspect-fill backdrop image.
fn draw_canvas_backdrop(
    pixmap: &mut Pixmap,
    canvas_size: (u32, u32),
    background: Color,
    style: &BackgroundStyle,
    origin: Point,
) {
    pixmap.fill(tiny_skia::Color::from_rgba8(background.r, background.g, background.b, background.a));
    let Some(bg_img) = &style.image else {
        return;
    };
    let src = bg_img.asset.pixmap();
    let (sw, sh) = (src.width() as f32, src.height() as f32);
    if sw <= 0.0 || sh <= 0.0 {
        return;
    }
    let canvas = Rect::new(0.0, 0.0, canvas_size.0 as f32, canvas_size.1 as f32);
    let cover = backdrop_cover_rect(canvas, src.width(), src.height());
    let Some(dst_rect) = tiny_skia::Rect::from_xywh(0.0, 0.0, pixmap.width() as f32, pixmap.height() as f32) else {
        return;
    };
    let (sx, sy) = (cover.w / sw, cover.h / sh);
    let shader_ts = Transform::from_scale(sx, sy).post_translate(cover.x - origin.x, cover.y - origin.y);
    let paint = Paint {
        shader: Pattern::new(src.as_ref(), SpreadMode::Pad, FilterQuality::Bilinear, 1.0, shader_ts),
        anti_alias: true,
        ..Paint::default()
    };
    pixmap.fill_rect(dst_rect, &paint, Transform::identity(), None);
}

fn draw_card_shadows(pixmap: &mut Pixmap, bounds: Rect, radius_px: f32, shadow: f32, scale: f32, origin: Point) {
    let Some(specs) = card_shadow_specs(shadow, scale) else {
        return;
    };
    let dst_rect = Rect::new(origin.x, origin.y, pixmap.width() as f32, pixmap.height() as f32);
    for spec in specs {
        let shape = bounds.translate(Point::new(0.0, spec.offset_y)).inflate(spec.spread);
        if shape.w <= 0.5 || shape.h <= 0.5 {
            continue;
        }
        let pad = (spec.sigma * 3.0).ceil().max(2.0);
        let shadow_box = shape.inflate(pad).round_out();
        let Some(work) = shadow_box.intersect(&dst_rect.inflate(pad).round_out()) else {
            continue;
        };
        let ds = (spec.sigma / 6.0).floor().clamp(1.0, 4.0);
        let bw = (work.w / ds).ceil().max(1.0) as u32;
        let bh = (work.h / ds).ceil().max(1.0) as u32;
        let Some(mut buf) = Pixmap::new(bw, bh) else {
            continue;
        };
        let (sx, sy) = (work.w / bw as f32, work.h / bh as f32);
        let local_shape = Rect::new(
            (shape.x - work.x) / sx,
            (shape.y - work.y) / sy,
            shape.w / sx,
            shape.h / sy,
        );
        let local_r = (radius_px + spec.spread).max(0.0) / sx.min(sy);
        let alpha_u8 = (spec.alpha.clamp(0.0, 1.0) * 255.0).round() as u8;
        let paint = solid(Color { r: 0, g: 0, b: 0, a: alpha_u8 });
        if local_r > 0.25 {
            if let Some(path) = rounded_rect(local_shape, local_r) {
                buf.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
            }
        } else if let Some(rect) = tiny_skia::Rect::from_xywh(local_shape.x, local_shape.y, local_shape.w, local_shape.h) {
            buf.fill_rect(rect, &paint, Transform::identity(), None);
        }
        let sigma_buf = spec.sigma / sx.max(sy);
        let blurred = if sigma_buf >= 0.4 { gaussian_blur(&buf, sigma_buf) } else { buf };
        let Some(fill_rect) = tiny_skia::Rect::from_xywh(work.x - origin.x, work.y - origin.y, work.w, work.h) else {
            continue;
        };
        let shader_ts = Transform::from_scale(sx, sy).post_translate(work.x - origin.x, work.y - origin.y);
        let out_paint = Paint {
            shader: Pattern::new(blurred.as_ref(), SpreadMode::Pad, FilterQuality::Bilinear, 1.0, shader_ts),
            anti_alias: true,
            ..Paint::default()
        };
        pixmap.fill_rect(fill_rect, &out_paint, Transform::identity(), None);
    }
}

/// Draws a placed image onto `pixmap` (whose top-left is at canvas `origin`),
/// applying optional card rounded corners and drop shadow from `style`.
pub fn draw_placed_image_styled(
    pixmap: &mut Pixmap,
    placed: &PlacedImage,
    style: &BackgroundStyle,
    scale: f32,
    origin: Point,
) {
    if !style.has_card_style() {
        return draw_placed_image(pixmap, placed, origin);
    }
    let src = placed.asset.pixmap();
    let (sw, sh) = (src.width() as f32, src.height() as f32);
    if sw <= 0.0 || sh <= 0.0 || placed.bounds.w <= 0.0 || placed.bounds.h <= 0.0 {
        return;
    }
    let radius_px = (style.corner_radius * scale).clamp(0.0, placed.bounds.w.min(placed.bounds.h) * 0.5);
    if style.shadow > 0.0 {
        draw_card_shadows(pixmap, placed.bounds, radius_px, style.shadow, scale, origin);
    }
    if radius_px <= 0.25 {
        return draw_placed_image(pixmap, placed, origin);
    }
    let Some(path) = rounded_rect(placed.bounds, radius_px) else {
        return;
    };
    let (sx, sy) = (placed.bounds.w / sw, placed.bounds.h / sh);
    let quality = if (sx - 1.0).abs() < 1e-4 && (sy - 1.0).abs() < 1e-4 {
        FilterQuality::Nearest
    } else {
        FilterQuality::Bilinear
    };
    let shader_ts = Transform::from_scale(sx, sy).post_translate(placed.bounds.x, placed.bounds.y);
    let paint = Paint {
        shader: Pattern::new(src.as_ref(), SpreadMode::Pad, quality, 1.0, shader_ts),
        anti_alias: true,
        ..Paint::default()
    };
    pixmap.fill_path(&path, &paint, FillRule::Winding, Transform::from_translate(-origin.x, -origin.y), None);
}

const BACKDROP_PAD: u32 = 256;

/// Region-clipped, Z-order-aware backdrop + tile cache for live Mosaic/Blur
/// redactions on multi-image and very tall canvases.
pub struct CanvasBackdrop {
    upto: usize,
    skip_callouts: bool,
    rect: Rect,
    pixmap: Pixmap,
    effects: EffectCache,
}

impl CanvasBackdrop {
    pub fn upto(&self) -> usize {
        self.upto
    }

    #[allow(clippy::too_many_arguments)]
    pub fn ensure_and_region(
        slot: &mut Option<Self>,
        canvas_size: (u32, u32),
        background: Color,
        background_style: &BackgroundStyle,
        elements_below: &[Element],
        skip_callouts: bool,
        m: Metrics,
        effect: RedactEffect,
        amount: u32,
        area: Rect,
    ) -> Option<(Pixmap, (u32, u32))> {
        let canvas = Rect::new(0.0, 0.0, canvas_size.0 as f32, canvas_size.1 as f32);
        let area = area.round_out().intersect(&canvas)?;
        // Compute text-sized redactions directly when their entire source
        // (including complete mosaic blocks or a blur halo) is smaller than one tile.
        let source = effect_sample_bounds(canvas_size, effect, amount, area)?;
        if source.w * source.h < (EFFECT_TILE * EFFECT_TILE) as f32 {
            let pixels =
                render_backdrop_region(canvas_size, background, background_style, elements_below, skip_callouts, m, source)?;
            return Some((apply_effect(&pixels, effect, amount), (source.x as u32, source.y as u32)));
        }

        let tile = EFFECT_TILE as f32;
        let snap = |r: Rect, step: f32| {
            Rect::from_edges(
                (r.x / step).floor() * step,
                (r.y / step).floor() * step,
                (r.right() / step).ceil() * step,
                (r.bottom() / step).ceil() * step,
            )
        };
        let tiled = snap(area, tile).intersect(&canvas)?;
        let needed = effect_sample_bounds(canvas_size, effect, amount, tiled)?;
        let upto = elements_below.len();
        if slot
            .as_ref()
            .is_none_or(|b| b.upto != upto || b.skip_callouts != skip_callouts || b.rect.intersect(&needed) != Some(needed))
        {
            let pad = BACKDROP_PAD as f32;
            let rect = snap(needed.inflate(pad), pad).intersect(&canvas)?;
            let pixmap =
                render_backdrop_region(canvas_size, background, background_style, elements_below, skip_callouts, m, rect)?;
            // Tiles for the same prefix remain valid as the viewport moves.
            let effects = slot
                .take()
                .filter(|b| b.upto == upto && b.skip_callouts == skip_callouts)
                .map(|b| b.effects)
                .unwrap_or_default();
            *slot = Some(Self { upto, skip_callouts, rect, pixmap, effects });
        }
        let b = slot.as_ref()?;
        b.effects.region_at(&b.pixmap, (b.rect.x as u32, b.rect.y as u32), canvas_size, effect, amount, area)
    }
}

/// Composite just the requested source pixels. Walk backwards to include the
/// blocks/halos read by overlapping lower effects, then paint in stacking order.
fn render_backdrop_region(
    canvas_size: (u32, u32),
    background: Color,
    background_style: &BackgroundStyle,
    elements_below: &[Element],
    skip_callouts: bool,
    m: Metrics,
    rect: Rect,
) -> Option<Pixmap> {
    let mut needed = rect;
    let mut visible = Vec::new();
    let shadow_pad = card_shadow_extent(background_style, m.scale);
    for el in elements_below.iter().rev() {
        if skip_callouts && el.as_shape().is_some_and(|s| s.tool() != Tool::Redact) {
            continue;
        }
        let el_bounds = match el {
            Element::Image(_) if shadow_pad > 0.0 => el.bounds(m).inflate(shadow_pad),
            _ => el.bounds(m),
        };
        let Some(area) = el_bounds.round_out().intersect(&needed) else { continue };
        let mut sample = None;
        if let Element::Shape(Shape { geometry: Geometry::Redact { effect, strength, .. }, .. }) = el
            && let Some(source) = effect_sample_bounds(canvas_size, *effect, effect.amount(*strength, m.scale), area)
        {
            needed = needed.union(&source);
            sample = Some(source);
        }
        visible.push((el, sample));
    }
    let mut sub = Pixmap::new(needed.w as u32, needed.h as u32)?;
    let origin = Point::new(needed.x, needed.y);
    draw_canvas_backdrop(&mut sub, canvas_size, background, background_style, origin);
    let ts = Transform::from_translate(-origin.x, -origin.y);
    for (el, sample) in visible.into_iter().rev() {
        match el {
            Element::Image(placed) => draw_placed_image_styled(&mut sub, placed, background_style, m.scale, origin),
            Element::Shape(shape) => {
                let source = sample.and_then(|r| {
                    crop(&sub, (r.x - origin.x) as u32, (r.y - origin.y) as u32, r.w as u32, r.h as u32)
                        .map(|p| (p, (r.x as u32, r.y as u32)))
                });
                draw_shape_with(&mut sub, shape, m, ts, |effect, amount, _| {
                    source.map(|(p, xy)| (apply_effect(&p, effect, amount), xy))
                });
            }
        }
    }
    if needed == rect {
        Some(sub)
    } else {
        crop(&sub, (rect.x - origin.x) as u32, (rect.y - origin.y) as u32, rect.w as u32, rect.h as u32)
    }
}

/// Renders indexed `shapes` onto a transparent pixmap covering `region` on a
/// multi-image canvas, sampling Z-ordered backdrop regions only when needed.
#[allow(clippy::too_many_arguments)]
pub fn render_canvas_layer(
    canvas_size: (u32, u32),
    background: Color,
    background_style: &BackgroundStyle,
    all_elements: &[Element],
    backdrop: &RefCell<Option<CanvasBackdrop>>,
    region: Rect,
    shapes: &[(usize, &Shape)],
    m: Metrics,
    underline: Option<Underline>,
) -> Option<Pixmap> {
    let mut pixmap = Pixmap::new(region.w as u32, region.h as u32)?;
    let ts = Transform::from_translate(-region.x, -region.y);
    let visible = region.inflate(2.0);
    let has_spotlights = active_spotlights(all_elements.iter().filter_map(Element::as_shape)).is_some();
    for (i, &(elem_idx, shape)) in shapes.iter().enumerate() {
        draw_shape_with(&mut pixmap, shape, m, ts, |effect, amount, bounds| {
            let clipped = bounds.intersect(&visible)?;
            let below = all_elements.get(..elem_idx)?;
            let mut guard = backdrop.borrow_mut();
            CanvasBackdrop::ensure_and_region(
                &mut guard,
                canvas_size,
                background,
                background_style,
                below,
                has_spotlights,
                m,
                effect,
                amount,
                clipped,
            )
        });
        if let Some((idx, range)) = &underline
            && *idx == i
        {
            draw_underline(&mut pixmap, shape, m, range.clone(), ts);
        }
    }
    Some(pixmap)
}

/// Renders an entire multi-image [`Composition`] in exact Z-order onto a
/// [`Pixmap`] of `(comp.width, comp.height)`.
pub fn render_composition(comp: &Composition, fonts: &Fonts) -> Option<Pixmap> {
    let (cw, ch) = (comp.width.max(1), comp.height.max(1));
    let mut pixmap = Pixmap::new(cw, ch)?;
    draw_canvas_backdrop(&mut pixmap, (cw, ch), comp.background, &comp.background_style, Point::default());
    let m = Metrics { scale: comp.scale, fonts };
    let canvas_bounds = comp.bounds();
    let bg_style = &comp.background_style;
    let draw_el = |pixmap: &mut Pixmap, el: &Element| match el {
        Element::Image(placed) => draw_placed_image_styled(pixmap, placed, bg_style, m.scale, Point::default()),
        Element::Shape(shape) => {
            let region = match &shape.geometry {
                Geometry::Redact { effect, strength, .. } if *effect != RedactEffect::Gray => {
                    let amount = effect.amount(*strength, m.scale);
                    shape
                        .bounds(m)
                        .round_out()
                        .intersect(&canvas_bounds)
                        .and_then(|area| EffectCache::default().region(pixmap, *effect, amount, area))
                }
                _ => None,
            };
            draw_shape_with(pixmap, shape, m, Transform::identity(), |_, _, _| region);
        }
    };
    if let Some((spotlights, opacity)) = active_spotlights(comp.elements.iter().filter_map(Element::as_shape)) {
        for el in &comp.elements {
            if matches!(el, Element::Image(_)) || el.as_shape().is_some_and(|s| s.tool() == Tool::Redact) {
                draw_el(&mut pixmap, el);
            }
        }
        if let Some(mask) = render_spotlight_mask(canvas_bounds, &spotlights, opacity, m.scale) {
            pixmap.draw_pixmap(0, 0, mask.as_ref(), &PixmapPaint::default(), Transform::identity(), None);
        }
        for el in &comp.elements {
            if el.as_shape().is_some_and(|s| !matches!(s.tool(), Tool::Redact | Tool::Spotlight)) {
                draw_el(&mut pixmap, el);
            }
        }
    } else {
        for el in &comp.elements {
            draw_el(&mut pixmap, el);
        }
    }
    Some(pixmap)
}

fn blit_opaque_1to1(dst: &mut Pixmap, src: &Pixmap, dx: i64, dy: i64) {
    let (dw, dh) = (dst.width() as i64, dst.height() as i64);
    let (sw, sh) = (src.width() as i64, src.height() as i64);
    let (x0, y0) = (dx.max(0), dy.max(0));
    let (x1, y1) = ((dx + sw).min(dw), (dy + sh).min(dh));
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let (sx0, sy0) = ((x0 - dx) as usize, (y0 - dy) as usize);
    let copy_bytes = (x1 - x0) as usize * 4;
    let dst_stride = dw as usize * 4;
    let src_stride = sw as usize * 4;
    let src_data = src.data();
    let dst_data = dst.data_mut();
    for row in 0..(y1 - y0) as usize {
        let d_off = (y0 as usize + row) * dst_stride + x0 as usize * 4;
        let s_off = (sy0 + row) * src_stride + sx0 * 4;
        dst_data[d_off..d_off + copy_bytes].copy_from_slice(&src_data[s_off..s_off + copy_bytes]);
    }
}

/// A fully covered row or column of an unscaled image can use one nearest
/// sample offset. Near a half-pixel tie, f32 rounding can change that offset
/// as the coordinate grows. Let the shader handle those spans and image edges.
fn covered_sample_offset(delta: f32, span: u32, source_span: f32) -> Option<i64> {
    if delta > 0.0 || delta + source_span < span as f32 {
        return None;
    }
    let first = (0.5 - delta).floor() as i64;
    let last = (span as f32 - 0.5 - delta).floor() as i64;
    (last - first == i64::from(span) - 1).then_some(first)
}

/// Draws a placed image onto `pixmap` (whose top-left is at canvas `origin`).
pub fn draw_placed_image(pixmap: &mut Pixmap, placed: &PlacedImage, origin: Point) {
    let src = placed.asset.pixmap();
    let (sw, sh) = (src.width() as f32, src.height() as f32);
    if sw <= 0.0 || sh <= 0.0 || placed.bounds.w <= 0.0 || placed.bounds.h <= 0.0 {
        return;
    }
    let dx = placed.bounds.x - origin.x;
    let dy = placed.bounds.y - origin.y;
    if placed.asset.is_opaque()
        && (placed.bounds.w - sw).abs() < 1e-4
        && (placed.bounds.h - sh).abs() < 1e-4
    {
        if (dx - dx.round()).abs() < 1e-4 && (dy - dy.round()).abs() < 1e-4 {
            blit_opaque_1to1(pixmap, src, dx.round() as i64, dy.round() as i64);
            return;
        }
        if placed.bounds.w == sw
            && placed.bounds.h == sh
            && let Some(sx) = covered_sample_offset(dx, pixmap.width(), sw)
            && let Some(sy) = covered_sample_offset(dy, pixmap.height(), sh)
        {
            blit_opaque_1to1(pixmap, src, -sx, -sy);
            return;
        }
    }
    let Some(rect) = tiny_skia::Rect::from_xywh(placed.bounds.x, placed.bounds.y, placed.bounds.w, placed.bounds.h) else {
        return;
    };
    let (sx, sy) = (placed.bounds.w / sw, placed.bounds.h / sh);
    let quality = if (sx - 1.0).abs() < 1e-4 && (sy - 1.0).abs() < 1e-4 {
        FilterQuality::Nearest
    } else {
        FilterQuality::Bilinear
    };
    let shader_ts = Transform::from_scale(sx, sy).post_translate(placed.bounds.x, placed.bounds.y);
    let paint = Paint {
        shader: Pattern::new(src.as_ref(), SpreadMode::Pad, quality, 1.0, shader_ts),
        anti_alias: true,
        ..Paint::default()
    };
    pixmap.fill_rect(rect, &paint, Transform::from_translate(-origin.x, -origin.y), None);
}

fn draw_shapes(pixmap: &mut Pixmap, doc: &Document, shapes: &[&Shape], m: Metrics, origin: Point, underline: Option<Underline>) {
    let ts = Transform::from_translate(-origin.x, -origin.y);
    for (i, shape) in shapes.iter().enumerate() {
        draw_shape(pixmap, doc, shape, m, ts);
        if let Some((idx, range)) = &underline
            && *idx == i
        {
            draw_underline(pixmap, shape, m, range.clone(), ts);
        }
    }
}

fn solid(color: Color) -> Paint<'static> {
    let mut paint = Paint::default();
    paint.set_color_rgba8(color.r, color.g, color.b, color.a);
    paint.anti_alias = true;
    paint
}

fn stroke(width: f32, join: LineJoin) -> Stroke {
    Stroke { width, line_cap: LineCap::Round, line_join: join, ..Stroke::default() }
}

fn draw_shape(pixmap: &mut Pixmap, doc: &Document, shape: &Shape, m: Metrics, ts: Transform) {
    draw_shape_with(pixmap, shape, m, ts, |effect, amount, bounds| doc.effect_region(effect, amount, bounds));
}

fn draw_shape_with(
    pixmap: &mut Pixmap,
    shape: &Shape,
    m: Metrics,
    ts: Transform,
    effect_region: impl FnOnce(RedactEffect, u32, Rect) -> Option<(Pixmap, (u32, u32))>,
) {
    let w = shape.size_px(m.scale);
    let paint = solid(shape.style.color);
    match &shape.geometry {
        Geometry::Rect(r) => {
            if let Some(rect) = tiny_skia::Rect::from_xywh(r.x, r.y, r.w, r.h) {
                let path = PathBuilder::from_rect(rect);
                pixmap.stroke_path(&path, &paint, &stroke(w, LineJoin::Miter), ts, None);
            }
        }
        Geometry::Ellipse(r) => {
            if let Some(path) = tiny_skia::Rect::from_xywh(r.x, r.y, r.w, r.h).and_then(PathBuilder::from_oval) {
                pixmap.stroke_path(&path, &paint, &stroke(w, LineJoin::Round), ts, None);
            }
        }
        Geometry::Arrow { from, to, style } => draw_arrow(pixmap, *from, *to, *style, w, &paint, ts),
        Geometry::Pen(pts) => {
            if let Some(path) = smooth_path(pts) {
                pixmap.stroke_path(&path, &paint, &stroke(w, LineJoin::Round), ts, None);
            }
        }
        Geometry::Highlight(pts) => draw_highlight(pixmap, pts, w, shape.style.color, ts),
        Geometry::Counter { center, number, format } => {
            draw_counter(pixmap, *center, &format.label(*number), w, shape.style.color, m.fonts.sans(), ts)
        }
        Geometry::Redact { area, effect, strength } => {
            let region;
            let paint = match effect {
                RedactEffect::Gray => solid(REDACT_GRAY),
                _ => {
                    // The effect over just the area this shape covers.
                    let amount = effect.amount(*strength, m.scale);
                    let Some((pixels, (x0, y0))) = effect_region(*effect, amount, shape.bounds(m)) else {
                        return;
                    };
                    region = pixels;
                    let mut paint = Paint {
                        shader: Pattern::new(
                            region.as_ref(),
                            SpreadMode::Pad,
                            FilterQuality::Nearest,
                            1.0,
                            Transform::from_translate(x0 as f32, y0 as f32),
                        ),
                        ..Paint::default()
                    };
                    paint.anti_alias = true;
                    paint
                }
            };
            match area {
                RedactShape::Brush(pts) => {
                    if let Some(path) = smooth_path(pts) {
                        pixmap.stroke_path(&path, &paint, &stroke(w, LineJoin::Round), ts, None);
                    }
                }
                RedactShape::Rect(r) => {
                    if let Some(rect) = tiny_skia::Rect::from_xywh(r.x, r.y, r.w, r.h) {
                        pixmap.fill_rect(rect, &paint, ts, None);
                    }
                }
            }
        }
        Geometry::Spotlight { .. } => {
            // Rendered as a single unified dim overlay below callout annotations.
        }
        Geometry::Text { origin, content, style, max_width, min_height } => {
            draw_text(
                pixmap,
                m.fonts.get(style.family()),
                content,
                *origin,
                w,
                *style,
                *max_width,
                *min_height,
                shape.style.color,
                ts,
            )
        }
    }
}

fn draw_arrow(pixmap: &mut Pixmap, from: Point, to: Point, style: ArrowStyle, w: f32, paint: &Paint, ts: Transform) {
    let len = from.distance(to);
    if len < 1.0 {
        return;
    }
    let head = arrow_head_len(w).min(len);
    // The line stops inside the head so its round cap doesn't poke out of the tip.
    let (dir, line) = ArrowPath::new(from, to, style, w).split_tip(head, head * 0.6);
    let perp = Point::new(-dir.y, dir.x);
    let half = head * 0.45;
    let base = to - dir * head;

    let mut pb = PathBuilder::new();
    pb.move_to(from.x, from.y);
    match &line {
        ArrowPath::Segments { points, radius } => {
            for corner in points.windows(3) {
                let (a, p, b) = (corner[0], corner[1], corner[2]);
                let r = radius.min(a.distance(p) / 2.0).min(p.distance(b) / 2.0);
                let (into, out) = (p - (p - a).normalized() * r, p + (b - p).normalized() * r);
                pb.line_to(into.x, into.y);
                pb.quad_to(p.x, p.y, out.x, out.y);
            }
            let end = points[points.len() - 1];
            pb.line_to(end.x, end.y);
        }
        ArrowPath::Cubic([_, c1, c2, end]) => pb.cubic_to(c1.x, c1.y, c2.x, c2.y, end.x, end.y),
    }
    if let Some(path) = pb.finish() {
        pixmap.stroke_path(&path, paint, &stroke(w, LineJoin::Round), ts, None);
    }

    let mut pb = PathBuilder::new();
    pb.move_to(to.x, to.y);
    pb.line_to(base.x + perp.x * half, base.y + perp.y * half);
    pb.line_to(base.x - perp.x * half, base.y - perp.y * half);
    pb.close();
    if let Some(path) = pb.finish() {
        pixmap.fill_path(&path, paint, FillRule::Winding, ts, None);
    }
}

/// `text` in `style` and `color` at `size` px, cropped to what it covers: the
/// previews in a style picker, drawn exactly as annotations are.
pub fn text_sample(fonts: &Fonts, text: &str, style: TextStyle, color: Color, size: f32) -> Option<Pixmap> {
    let set = fonts.get(style.family());
    let layout = set.layout(text, size);
    let b = text_box(Point::new(0.0, 0.0), &layout, size, style, None, None).inflate(1.0).round_out();
    let mut pixmap = Pixmap::new(b.w as u32, b.h as u32)?;
    draw_text(&mut pixmap, set, text, Point::new(0.0, 0.0), size, style, None, None, color, Transform::from_translate(-b.x, -b.y));
    Some(pixmap)
}

/// Text in `style`: its outline or backdrop, then the glyphs. `size` is the
/// font size.
#[allow(clippy::too_many_arguments)]
fn draw_text(
    pixmap: &mut Pixmap,
    fonts: &FontSet,
    content: &str,
    origin: Point,
    size: f32,
    style: TextStyle,
    max_width: Option<f32>,
    min_height: Option<f32>,
    color: Color,
    ts: Transform,
) {
    let layout = fonts.layout_wrapped(content, size, max_width);
    let glyphs = fonts.outline_path(&layout, origin);
    let backdrop = text_box(origin, &layout, size, style, max_width, min_height);
    match style.backdrop() {
        TextBackdrop::None => {}
        TextBackdrop::Outline => {
            if let Some(glyphs) = &glyphs {
                let outline = Stroke { width: size * 0.16, line_join: LineJoin::Round, ..Stroke::default() };
                pixmap.stroke_path(glyphs, &solid(color.contrast()), &outline, ts, None);
            }
        }
        TextBackdrop::Box => fill_rounded(pixmap, backdrop, size * 0.16, color, ts),
        TextBackdrop::Pill => fill_rounded(pixmap, backdrop, backdrop.h.min(size * 1.2) / 2.0, color, ts),
        TextBackdrop::Card => {
            // A light card with a hairline border; dark for light colors, which
            // wouldn't show on it.
            let (card, border) = if color.is_light() {
                (Color::rgb(0x1F1F1F), Color { a: 60, ..Color::rgb(0xFFFFFF) })
            } else {
                (Color::rgb(0xFFFFFF), Color { a: 50, ..Color::rgb(0x000000) })
            };
            let radius = size * 0.16;
            fill_rounded(pixmap, backdrop, radius, card, ts);
            if let Some(path) = rounded_rect(backdrop.inflate(-size / 48.0), radius) {
                let line = Stroke { width: (size / 24.0).max(1.0), ..Stroke::default() };
                pixmap.stroke_path(&path, &solid(border), &line, ts, None);
            }
        }
    }
    if let Some(glyphs) = glyphs {
        pixmap.fill_path(&glyphs, &solid(style.ink(color)), FillRule::Winding, ts, None);
    }
}

fn fill_rounded(pixmap: &mut Pixmap, r: Rect, radius: f32, color: Color, ts: Transform) {
    if let Some(path) = rounded_rect(r, radius) {
        pixmap.fill_path(&path, &solid(color), FillRule::Winding, ts, None);
    }
}

/// `r` with corners rounded by `radius` (clamped to half its sides), using two
/// quadratic Béziers per quarter-circle arc (matching Skia's conic circle
/// approximation) for exact, translation-invariant rasterization across bands.
fn rounded_rect(r: Rect, radius: f32) -> Option<tiny_skia::Path> {
    let k = radius.min(r.w / 2.0).min(r.h / 2.0).max(0.0);
    let m = k * std::f32::consts::FRAC_1_SQRT_2;
    let t = k * (std::f32::consts::SQRT_2 - 1.0);
    let (x0, y0, x1, y1) = (r.x, r.y, r.right(), r.bottom());
    let (lx, rx, ty, by) = (x0 + k, x1 - k, y0 + k, y1 - k);
    let mut pb = PathBuilder::new();
    pb.move_to(lx, y0);
    pb.line_to(rx, y0);
    pb.quad_to(rx + t, y0, rx + m, ty - m);
    pb.quad_to(x1, ty - t, x1, ty);
    pb.line_to(x1, by);
    pb.quad_to(x1, by + t, rx + m, by + m);
    pb.quad_to(rx + t, y1, rx, y1);
    pb.line_to(lx, y1);
    pb.quad_to(lx - t, y1, lx - m, by + m);
    pb.quad_to(x0, by + t, x0, by);
    pb.line_to(x0, ty);
    pb.quad_to(x0, ty - t, lx - m, ty - m);
    pb.quad_to(lx - t, y0, lx, y0);
    pb.close();
    pb.finish()
}

/// A highlighter stroke: an upright chisel nib (see [`highlighter_nib`])
/// swept along the points, so horizontal strokes are full height and vertical
/// ones narrow, like a real highlighter. Each segment's sweep is the convex
/// hull of the nib at its ends; all hulls go in one path filled with the
/// nonzero rule, so the union is painted once and overlaps don't darken.
fn draw_highlight(pixmap: &mut Pixmap, pts: &[Point], w: f32, color: Color, ts: Transform) {
    let Some(&first) = pts.first() else { return };
    let nib = nib_outline(w);
    let at = |c: Point| nib.iter().map(move |o| Point::new(c.x + o.x, c.y + o.y));
    let mut pb = PathBuilder::new();
    let mut add = |points: Vec<Point>| {
        let hull = convex_hull(points);
        if let Some((p0, rest)) = hull.split_first() {
            pb.move_to(p0.x, p0.y);
            for p in rest {
                pb.line_to(p.x, p.y);
            }
            pb.close();
        }
    };
    add(at(first).collect());
    // Pointer samples are mostly collinear runs: sweeping fewer segments looks
    // the same (to a third of a pixel) and keeps long strokes fast.
    for pair in simplify(pts, 0.3).windows(2) {
        add(at(pair[0]).chain(at(pair[1])).collect());
    }
    if let Some(path) = pb.finish() {
        pixmap.fill_path(&path, &solid(Color { a: HIGHLIGHT_ALPHA, ..color }), FillRule::Winding, ts, None);
    }
}

/// The highlighter's nib for a stroke `w` high: half width, half height and
/// corner radius. Narrower than tall, like a chisel tip.
pub fn highlighter_nib(w: f32) -> (f32, f32, f32) {
    let width = w * 0.45;
    (width / 2.0, w / 2.0, width * 0.35)
}

/// The nib's rounded-rectangle outline around (0, 0), as a polygon.
fn nib_outline(w: f32) -> Vec<Point> {
    let (hw, hh, r) = highlighter_nib(w);
    let mut out = Vec::new();
    // Each corner's arc (a few pixels) in 3 steps, clockwise from top-right.
    for (cx, cy, start) in [(hw - r, -hh + r, -90.0f32), (hw - r, hh - r, 0.0), (-hw + r, hh - r, 90.0), (-hw + r, -hh + r, 180.0)] {
        for step in 0..=3 {
            let a = (start + step as f32 * 30.0).to_radians();
            out.push(Point::new(cx + r * a.cos(), cy + r * a.sin()));
        }
    }
    out
}

/// `pts` with points dropped where the line through their neighbors stays
/// within `tolerance` of them (Ramer–Douglas–Peucker). Keeps both ends.
fn simplify(pts: &[Point], tolerance: f32) -> Vec<Point> {
    if pts.len() < 3 {
        return pts.to_vec();
    }
    let mut keep = vec![false; pts.len()];
    let (first, last) = (0, pts.len() - 1);
    keep[first] = true;
    keep[last] = true;
    let mut spans = vec![(first, last)];
    while let Some((a, b)) = spans.pop() {
        let far = (a + 1..b)
            .map(|i| (i, crate::geom::distance_to_segment(pts[i], pts[a], pts[b])))
            .max_by(|x, y| x.1.total_cmp(&y.1));
        if let Some((i, d)) = far
            && d > tolerance
        {
            keep[i] = true;
            spans.push((a, i));
            spans.push((i, b));
        }
    }
    pts.iter().zip(keep).filter(|(_, k)| *k).map(|(p, _)| *p).collect()
}

/// The convex hull of `points` (Andrew's monotone chain), counter-clockwise.
fn convex_hull(mut points: Vec<Point>) -> Vec<Point> {
    points.sort_by(|a, b| a.x.total_cmp(&b.x).then(a.y.total_cmp(&b.y)));
    points.dedup();
    if points.len() < 3 {
        return points;
    }
    let cross = |o: Point, a: Point, b: Point| (a.x - o.x) * (b.y - o.y) - (a.y - o.y) * (b.x - o.x);
    let mut hull: Vec<Point> = Vec::with_capacity(points.len() * 2);
    let push = |hull: &mut Vec<Point>, p: Point, start: usize| {
        while hull.len() >= start + 2 && cross(hull[hull.len() - 2], hull[hull.len() - 1], p) <= 0.0 {
            hull.pop();
        }
        hull.push(p);
    };
    let lower = hull.len();
    for &p in &points {
        push(&mut hull, p, lower);
    }
    hull.pop();
    let upper = hull.len();
    for &p in points.iter().rev() {
        push(&mut hull, p, upper);
    }
    hull.pop();
    hull
}


/// A filled circle (or pill, for long labels) with the label centered on it.
fn draw_counter(pixmap: &mut Pixmap, center: Point, label: &str, diameter: f32, color: Color, fonts: &FontSet, ts: Transform) {
    let r = counter_box(center, label, diameter, fonts);
    let radius = diameter / 2.0;
    // A faint dark edge keeps light markers visible on light backgrounds.
    let edge = Color { a: 64, ..Color::rgb(0x000000) };
    fill_rounded(pixmap, r.inflate(1.0), radius + 1.0, edge, ts);
    fill_rounded(pixmap, r, radius, color, ts);

    let size = counter_font_size(diameter);
    let Some(glyphs) = fonts.outline_path(&fonts.layout(label, size), Point::new(0.0, 0.0)) else { return };
    // Center the glyphs' ink, not their line box, so digits sit in the middle.
    let ink = glyphs.bounds();
    let ts = ts.pre_translate(center.x - (ink.left() + ink.right()) / 2.0, center.y - (ink.top() + ink.bottom()) / 2.0);
    let text = solid(if color.is_light() { COUNTER_DARK_TEXT } else { Color::rgb(0xFFFFFF) });
    pixmap.fill_path(&glyphs, &text, FillRule::Winding, ts, None);
    // Slightly bolder than the regular face, for legibility at small sizes.
    pixmap.stroke_path(&glyphs, &text, &Stroke { width: size * 0.06, ..Stroke::default() }, ts, None);
}

/// Polyline through `pts`, smoothed with quadratic curves through segment midpoints.
fn smooth_path(pts: &[Point]) -> Option<tiny_skia::Path> {
    let (first, rest) = pts.split_first()?;
    let mut pb = PathBuilder::new();
    pb.move_to(first.x, first.y);
    match rest {
        [] => pb.line_to(first.x + 0.01, first.y),
        [p] => pb.line_to(p.x, p.y),
        _ => {
            for pair in pts.windows(2).skip(1) {
                let (c, n) = (pair[0], pair[1]);
                pb.quad_to(c.x, c.y, (c.x + n.x) / 2.0, (c.y + n.y) / 2.0);
            }
            let last = pts[pts.len() - 1];
            pb.line_to(last.x, last.y);
        }
    }
    pb.finish()
}

fn draw_underline(pixmap: &mut Pixmap, shape: &Shape, m: Metrics, range: Range<usize>, ts: Transform) {
    let Geometry::Text { origin, content, style, max_width, .. } = &shape.geometry else { return };
    let layout = m.fonts.get(style.family()).layout_wrapped(content, shape.size_px(m.scale), *max_width);
    let thickness = (m.scale * 1.5).max(1.0);
    let ink = solid(style.ink(shape.style.color));
    for rect in layout.selection_rects(range) {
        let y = rect.bottom() - thickness;
        if let Some(r) = tiny_skia::Rect::from_xywh(origin.x + rect.x, origin.y + y, rect.w.max(thickness), thickness) {
            pixmap.fill_rect(r, &ink, ts, None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::style::{CounterFormat, PALETTE, RedactEffect, SizeLevel, Style, Tool};
    use crate::text::FontSet;

    fn doc(w: u32, h: u32) -> Document {
        let mut rgba = vec![255u8; (w * h * 4) as usize];
        // Left half black, right half white, so mosaic averages are easy to predict.
        for y in 0..h {
            for x in 0..w / 2 {
                let i = ((y * w + x) * 4) as usize;
                rgba[i..i + 3].copy_from_slice(&[0, 0, 0]);
            }
        }
        Document::from_rgba(w, h, rgba).unwrap()
    }

    #[test]
    fn export_crops_and_draws() {
        let d = doc(100, 100);
        let fonts = crate::text::Fonts::empty();
        let m = Metrics { scale: 1.0, fonts: &fonts };
        let shapes = vec![Shape {
            geometry: Geometry::Rect(Rect::new(60.0, 60.0, 20.0, 20.0)),
            style: Style { color: PALETTE[0], size: SizeLevel::Large },
        }];
        let out = export(&d, Rect::new(50.0, 50.0, 40.0, 40.0), &shapes, m).unwrap();
        assert_eq!((out.width(), out.height()), (40, 40));
        // (10,10) in the crop is the rectangle's top-left corner at (60,60): red.
        let px = out.pixel(10, 10).unwrap();
        assert_eq!((px.red(), px.green(), px.blue()), (0xF5, 0x22, 0x2D));
        // Interior of the rectangle keeps the white background.
        let px = out.pixel(20, 20).unwrap();
        assert_eq!((px.red(), px.green(), px.blue()), (255, 255, 255));
    }

    fn noise_doc(w: u32, h: u32) -> Document {
        let mut seed = 99u32;
        let rgba = (0..w * h)
            .flat_map(|_| {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
                let [r, g, b, _] = seed.to_le_bytes();
                [r, g, b, 255]
            })
            .collect();
        Document::from_rgba(w, h, rgba).unwrap()
    }

    #[test]
    fn effect_bands_match_the_whole_image_effect() {
        let d = noise_doc(600, 700);
        // An area spanning tile boundaries (256) in both directions, ending
        // inside the last, partial tiles.
        let area = Rect::from_edges(200.0, 200.0, 590.0, 610.0);
        for (effect, amount) in [(RedactEffect::Mosaic, 12), (RedactEffect::Blur, 9)] {
            let (region, (x0, y0)) = d.effect_region(effect, amount, area).unwrap();
            assert_eq!((x0, y0, region.width(), region.height()), (0, 0, 600, 700));
            let whole = match effect {
                RedactEffect::Mosaic => crate::pixels::pixelate(d.image(), amount),
                _ => crate::pixels::gaussian_blur(d.image(), amount as f32 / 2.0),
            };
            assert!(region.data() == whole.data(), "{effect:?} tiles differ from the whole-image effect");
            // A second, smaller request comes from the same cached tiles.
            let (part, (px0, py0)) = d.effect_region(effect, amount, Rect::new(300.0, 300.0, 10.0, 10.0)).unwrap();
            assert_eq!((px0, py0), (256, 256));
            assert_eq!(part.pixel(50, 50), whole.pixel(306, 306));
        }
    }

    #[test]
    fn clipped_live_redactions_match_the_export_with_overlapping_filters() {
        let mut comp = Composition::from_slice(noise_doc(850, 610).into_pixmap(), 1.25, Vec::new()).unwrap();
        for (r, effect, strength) in [
            (Rect::new(245.0, 220.0, 280.0, 190.0), RedactEffect::Mosaic, 0.7),
            (Rect::new(259.0, 250.0, 40.0, 21.0), RedactEffect::Blur, 0.9),
            (Rect::new(251.0, 242.0, 60.0, 30.0), RedactEffect::Mosaic, 0.35),
            (Rect::new(279.0, 257.0, 590.0, 370.0), RedactEffect::Blur, 0.6),
        ] {
            comp.elements.push(Element::Shape(Shape {
                geometry: Geometry::Redact { area: RedactShape::Rect(r), effect, strength },
                style: Tool::Redact.default_style(),
            }));
        }
        let fonts = Fonts::empty();
        let expected = render_composition(&comp, &fonts).unwrap();
        let shapes: Vec<_> = comp.elements.iter().enumerate().filter_map(|(i, el)| Some((i, el.as_shape()?))).collect();
        let cache = RefCell::default();
        for clip in [comp.bounds(), Rect::new(252.0, 246.0, 56.0, 27.0), Rect::new(645.0, 472.0, 205.0, 138.0)] {
            let overlay = render_canvas_layer(
                (comp.width, comp.height), comp.background, &comp.background_style, &comp.elements, &cache, clip, &shapes,
                Metrics { scale: comp.scale, fonts: &fonts }, None,
            ).unwrap();
            let image = comp.elements[0].as_image().unwrap().asset.pixmap();
            let mut preview = crop(image, clip.x as u32, clip.y as u32, clip.w as u32, clip.h as u32).unwrap();
            preview.draw_pixmap(0, 0, overlay.as_ref(), &Default::default(), Transform::identity(), None);
            let reference = crop(&expected, clip.x as u32, clip.y as u32, clip.w as u32, clip.h as u32).unwrap();
            assert!(preview.data() == reference.data(), "preview differs from export at {clip:?}");
        }
    }

    fn real_fonts() -> Option<crate::text::Fonts> {
        let fonts = FontSet::load(&["/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf"]);
        (!fonts.is_empty()).then(|| crate::text::Fonts::sans_only(fonts))
    }

    #[test]
    fn highlights_are_translucent_and_dont_darken_where_they_cross() {
        let d = doc(100, 100);
        let fonts = crate::text::Fonts::empty();
        let m = Metrics { scale: 1.0, fonts: &fonts };
        // Through the white half and back over itself.
        let pts = [(60.0, 20.0), (90.0, 50.0), (60.0, 80.0), (90.0, 20.0)].map(|(x, y)| Point::new(x, y)).to_vec();
        let shapes = [Shape { geometry: Geometry::Highlight(pts), style: Tool::Highlighter.default_style() }];
        let out = export(&d, d.bounds(), &shapes, m).unwrap();
        let px = |x, y| {
            let p = out.pixel(x, y).unwrap();
            (p.red(), p.green(), p.blue())
        };
        let yellow = PALETTE[1];
        let mix = |c: u8| (255.0 + (c as f32 - 255.0) * HIGHLIGHT_ALPHA as f32 / 255.0).round() as u8;
        let expected = (mix(yellow.r), mix(yellow.g), mix(yellow.b));
        // On a single pass and where the stroke crosses itself: the same tint.
        for (x, y) in [(66, 26), (75, 50)] {
            let (r, g, b) = px(x, y);
            assert!(r.abs_diff(expected.0) <= 1 && g.abs_diff(expected.1) <= 1 && b.abs_diff(expected.2) <= 1, "{:?} at ({x}, {y})", px(x, y));
        }
    }

    #[test]
    fn simplify_drops_collinear_points_only() {
        let line: Vec<Point> = (0..100).map(|i| Point::new(i as f32, 0.0)).collect();
        assert_eq!(simplify(&line, 0.3), vec![Point::new(0.0, 0.0), Point::new(99.0, 0.0)]);
        let corner = [(0.0, 0.0), (5.0, 0.1), (10.0, 0.0), (10.0, 10.0)].map(|(x, y)| Point::new(x, y)).to_vec();
        assert_eq!(simplify(&corner, 0.3), vec![corner[0], corner[2], corner[3]]);
    }

    #[test]
    fn highlighter_nib_is_narrower_than_tall() {
        let d = doc(200, 200);
        let fonts = crate::text::Fonts::empty();
        let m = Metrics { scale: 1.0, fonts: &fonts };
        let stroke = |pts: Vec<Point>| {
            let shapes = [Shape { geometry: Geometry::Highlight(pts), style: Style { size: SizeLevel::Large, ..Tool::Highlighter.default_style() } }];
            export(&d, d.bounds(), &shapes, m).unwrap()
        };
        let tinted = |p: &Pixmap, x, y| p.pixel(x, y).unwrap().blue() < 200;
        // Large: a nib 30 px tall and 13.5 px wide.
        let across = stroke(vec![Point::new(120.0, 100.0), Point::new(170.0, 100.0)]);
        assert!(tinted(&across, 145, 86) && tinted(&across, 145, 114), "a horizontal stroke is full height");
        assert!(tinted(&across, 175, 100) && !tinted(&across, 179, 100), "and ends half a nib width past its end");
        let down = stroke(vec![Point::new(150.0, 60.0), Point::new(150.0, 140.0)]);
        assert!(tinted(&down, 144, 100) && !tinted(&down, 159, 100), "a vertical stroke is a nib width wide");
        // Rounded corners: the nib's very corner is left out.
        assert!(!tinted(&across, 176, 86));
    }

    #[test]
    fn text_styles_draw_their_backdrops() {
        let Some(fonts) = real_fonts() else { return };
        let red = PALETTE[0];
        let px = |p: &Pixmap, x, y| {
            let c = p.pixel(x, y).unwrap();
            (c.red(), c.green(), c.blue(), c.alpha())
        };
        // Boxed and pill: the text color behind the glyphs, white glyphs.
        for style in [TextStyle::Boxed, TextStyle::RoundedBoxed] {
            let sample = text_sample(&fonts, "Hi", style, red, 40.0).unwrap();
            let (w, h) = (sample.width(), sample.height());
            // Inside the padding, left of the glyphs, mid-height: the box.
            assert_eq!(px(&sample, 8, h / 2), (0xF5, 0x22, 0x2D, 255), "{style:?}");
            let white = (0..w).flat_map(|x| (0..h).map(move |y| (x, y))).filter(|&(x, y)| px(&sample, x, y) == (255, 255, 255, 255)).count();
            assert!(white > 30, "{style:?}: glyphs not in the contrasting color");
            // A pill has round ends: its corner is empty.
            if style == TextStyle::RoundedBoxed {
                assert_eq!(px(&sample, 1, 1).3, 0);
            }
        }
        // Card: a white card, a darker border, red glyphs.
        let card = text_sample(&fonts, "Hi", TextStyle::MonospacedBoxed, red, 40.0).unwrap();
        assert_eq!(px(&card, 10, card.height() / 2), (255, 255, 255, 255));
        // Outlined: white around red glyphs, nothing behind.
        let outlined = text_sample(&fonts, "Hi", TextStyle::Outlined, red, 40.0).unwrap();
        let (w, h) = (outlined.width(), outlined.height());
        let all: Vec<_> = (0..w).flat_map(|x| (0..h).map(move |y| (x, y))).map(|(x, y)| px(&outlined, x, y)).collect();
        assert!(all.contains(&(255, 255, 255, 255)) && all.contains(&(0xF5, 0x22, 0x2D, 255)));
        assert_eq!(px(&outlined, 0, 0).3, 0);
    }

    #[test]
    fn counters_are_filled_with_a_centered_label() {
        let Some(fonts) = real_fonts() else { return };
        let d = doc(200, 100);
        let m = Metrics { scale: 1.0, fonts: &fonts };
        let counter = |x, number, color| Shape {
            geometry: Geometry::Counter { center: Point::new(x, 50.0), number, format: CounterFormat::Decimal },
            style: Style { color, size: SizeLevel::Large },
        };
        let out = export(&d, d.bounds(), &[counter(150.0, 1, PALETTE[0]), counter(60.0, 8, PALETTE[5])], m).unwrap();
        let rgb = |x, y| {
            let p = out.pixel(x, y).unwrap();
            (p.red(), p.green(), p.blue())
        };
        // Red disc, radius 20, around a white "1" whose ink is centered on it.
        assert_eq!(rgb(150 - 14, 50), (0xF5, 0x22, 0x2D));
        assert_eq!(rgb(150 + 25, 50), (255, 255, 255));
        let ink: Vec<(u32, u32)> = (131..170)
            .flat_map(|x| (31..70).map(move |y| (x, y)))
            .filter(|&(x, y)| Point::new(x as f32 + 0.5, y as f32 + 0.5).distance(Point::new(150.0, 50.0)) < 17.0)
            .filter(|&(x, y)| rgb(x, y) == (255, 255, 255))
            .collect();
        assert!(ink.len() > 40, "label too small: {} px", ink.len());
        let span = |f: fn(&(u32, u32)) -> u32| (ink.iter().map(f).min().unwrap(), ink.iter().map(f).max().unwrap());
        let ((x0, x1), (y0, y1)) = (span(|p| p.0), span(|p| p.1));
        assert!(((x0 + x1) as f32 / 2.0 - 149.5).abs() <= 1.0 && ((y0 + y1) as f32 / 2.0 - 49.5).abs() <= 1.0, "ink {x0}..{x1} x {y0}..{y1}");
        // White disc on the black half: a dark "8", whose waist is at the center.
        assert_eq!(rgb(60 - 15, 50), (255, 255, 255));
        assert!(rgb(60, 50).0 < 100, "label not dark at the center: {:?}", rgb(60, 50));
    }

    #[test]
    fn redactions_hide_only_their_area() {
        use crate::shape::RedactShape;
        let d = noise_doc(120, 120);
        let fonts = crate::text::Fonts::empty();
        let m = Metrics { scale: 1.0, fonts: &fonts };
        let area = |effect| Shape {
            geometry: Geometry::Redact { area: RedactShape::Rect(Rect::new(20.0, 20.0, 40.0, 40.0)), effect, strength: 0.5 },
            style: Style::default(),
        };
        for effect in [RedactEffect::Gray, RedactEffect::Blur, RedactEffect::Mosaic] {
            let out = export(&d, d.bounds(), &[area(effect)], m).unwrap();
            let inside = out.pixel(40, 40).unwrap();
            let orig = d.image().pixel(40, 40).unwrap();
            if effect == RedactEffect::Gray {
                assert_eq!((inside.red(), inside.green(), inside.blue()), (0x8C, 0x8C, 0x8C));
            } else {
                assert_ne!(inside, orig, "{effect:?} left the pixel as is");
            }
            // Outside the area, untouched.
            for (x, y) in [(5, 5), (70, 40), (40, 70), (100, 100)] {
                assert_eq!(out.pixel(x, y), d.image().pixel(x, y), "{effect:?} changed ({x}, {y})");
            }
        }
    }

    #[test]
    fn spotlights_dim_outside_unite_overlaps_and_keep_callouts_bright() {
        let d = Document::from_rgba(200, 120, vec![255; 200 * 120 * 4]).unwrap();
        let fonts = crate::text::Fonts::empty();
        let m = Metrics { scale: 1.0, fonts: &fonts };
        // A red rectangle drawn BEFORE the spotlights must still render un-dimmed above them.
        let shapes = vec![
            Shape {
                geometry: Geometry::Rect(Rect::new(150.0, 20.0, 30.0, 30.0)),
                style: Style { color: PALETTE[0], size: SizeLevel::Large },
            },
            Shape {
                geometry: Geometry::Spotlight { rect: Rect::new(20.0, 20.0, 60.0, 60.0), opacity: 0.6 },
                style: Style::default(),
            },
            // Second spotlight overlaps the first: their intersection must stay bright (union, not XOR).
            Shape {
                geometry: Geometry::Spotlight { rect: Rect::new(50.0, 40.0, 60.0, 60.0), opacity: 0.6 },
                style: Style::default(),
            },
        ];
        let out = export(&d, d.bounds(), &shapes, m).unwrap();
        let rgb = |x, y| {
            let p = out.pixel(x, y).unwrap();
            (p.red(), p.green(), p.blue())
        };
        // Outside both spotlights: dimmed by 60% (~102).
        let outside = rgb(5, 5);
        assert!(outside.0.abs_diff(102) <= 2 && outside.0 == outside.1 && outside.1 == outside.2, "outside={outside:?}");
        // Uniform darkness everywhere outside (never double-dimmed).
        assert_eq!(rgb(5, 5), rgb(190, 110));
        // Inside spotlight 1, inside spotlight 2, and inside their overlap: full white (255, 255, 255).
        assert_eq!(rgb(35, 35), (255, 255, 255));
        assert_eq!(rgb(95, 85), (255, 255, 255));
        assert_eq!(rgb(65, 55), (255, 255, 255));
        // Callout rectangle drawn BEFORE the spotlights sits outside them, yet stays full red!
        assert_eq!(rgb(150, 20), (0xF5, 0x22, 0x2D));
        // Inside the hollow callout rectangle (outside spotlights): dimmed.
        assert_eq!(rgb(165, 35), outside);

        // Same invariants hold in Canvas Composition export.
        let mut comp = Composition::from_slice(d.into_pixmap(), 1.0, shapes).unwrap();
        comp.background = Color::rgb(0xFFFFFF);
        let comp_out = render_composition(&comp, &fonts).unwrap();
        assert_eq!(comp_out.data(), out.data());
    }
}
