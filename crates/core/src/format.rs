//! `.bs` file format: BSON-encoded editable BlueSnap compositions containing
//! canvas dimensions, raw lossless image binary data, and all scene elements.

use std::collections::HashMap;
use std::fmt;
use std::path::Path;

use crate::bson::{self, Doc, Value};
use crate::composition::{
    BackdropImage, BackgroundStyle, Composition, Element, ImageAsset, ImageId, MAX_BACKDROP_PADDING, MAX_CARD_RADIUS,
    MAX_IMAGE_PIXELS, PlacedImage, check_canvas_size,
};
use crate::geom::{Point, Rect};
use crate::pixels::{par_map, pixmap_from_rgba, pixmap_from_straight_rgba, to_rgba_straight};
use crate::shape::{Geometry, RedactShape, Shape};
use crate::style::{
    ArrowStyle, Color, CounterFormat, DEFAULT_SPOTLIGHT_OPACITY, RedactEffect, SizeLevel, Style, TextStyle,
};

const FORMAT_MAGIC: &str = "bluesnap";
const FORMAT_VERSION: i32 = 1;
const MAX_IMAGE_BYTES: usize = (MAX_IMAGE_PIXELS as usize) * 4;
const MAX_ABS_COORD: f32 = 1_000_000.0;

/// Dimensions that an editable document can store and reopen.
pub fn valid_canvas_size(width: u32, height: u32) -> bool {
    check_canvas_size(width, height).is_ok()
}

#[derive(Debug)]
pub enum FormatError {
    Bson(bson::Error),
    Invalid(String),
    Io(std::io::Error),
}

impl fmt::Display for FormatError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FormatError::Bson(e) => write!(f, "invalid .bs BSON structure: {e}"),
            FormatError::Invalid(s) => write!(f, "invalid .bs file: {s}"),
            FormatError::Io(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for FormatError {}

impl From<bson::Error> for FormatError {
    fn from(e: bson::Error) -> Self {
        FormatError::Bson(e)
    }
}

impl From<std::io::Error> for FormatError {
    fn from(e: std::io::Error) -> Self {
        FormatError::Io(e)
    }
}

fn bad(msg: impl Into<String>) -> FormatError {
    FormatError::Invalid(msg.into())
}

/// Encodes `comp` into `.bs` BSON bytes.
pub fn encode_bs(comp: &Composition) -> Result<Vec<u8>, FormatError> {
    check_canvas_size(comp.width, comp.height).map_err(|e| bad(e.to_string()))?;
    if !(0.1..=16.0).contains(&comp.scale) {
        return Err(bad("invalid canvas scale"));
    }
    let mut seen: HashMap<ImageId, ()> = HashMap::new();
    let mut unique_assets: Vec<&ImageAsset> = Vec::new();
    if let Some(bg_img) = &comp.background_style.image
        && seen.insert(bg_img.asset.id, ()).is_none()
    {
        unique_assets.push(&bg_img.asset);
    }
    for el in &comp.elements {
        if let Element::Image(placed) = el
            && seen.insert(placed.asset.id, ()).is_none()
        {
            unique_assets.push(&placed.asset);
        }
    }
    let images: Vec<Value> = par_map(&unique_assets, |asset| encode_image_asset(asset))
        .into_iter()
        .map(|res| res.map(Value::Document))
        .collect::<Result<_, _>>()?;

    let elements: Vec<Value> = comp.elements.iter().map(|el| Value::Document(encode_element(el))).collect();

    let mut root = Doc::with_capacity(9);
    root.push("format", Value::String(FORMAT_MAGIC.into()));
    root.push("version", Value::Int32(FORMAT_VERSION));
    root.push("width", Value::Int32(comp.width as i32));
    root.push("height", Value::Int32(comp.height as i32));
    root.push("scale", Value::Double(comp.scale as f64));
    root.push("background", Value::Document(encode_color(comp.background)));
    if !comp.background_style.is_plain() {
        root.push("background_style", Value::Document(encode_background_style(&comp.background_style)));
    }
    root.push("images", Value::Array(images));
    root.push("elements", Value::Array(elements));
    Ok(bson::encode(&root)?)
}

/// Decodes a [`Composition`] from `.bs` BSON bytes.
pub fn decode_bs(bytes: &[u8]) -> Result<Composition, FormatError> {
    let root = bson::decode(bytes)?;
    let magic = root.req_str("format")?;
    if magic != FORMAT_MAGIC {
        return Err(bad(format!("expected format `{FORMAT_MAGIC}`, got `{magic}`")));
    }
    let version = root.req_i32("version")?;
    if version != FORMAT_VERSION {
        return Err(bad(format!("unsupported .bs format version {version}")));
    }
    let (width, height) = decode_dimensions(&root)?;
    let scale = root.req_f32("scale")?;
    if !(0.1..=16.0).contains(&scale) {
        return Err(bad("invalid canvas scale"));
    }
    let background = root.get("background").and_then(Value::as_doc).map(decode_color).transpose()?.unwrap_or(Color::rgb(0xFFFFFF));

    let img_vals = root.req_array("images")?;
    let img_docs: Vec<&Doc> = img_vals
        .iter()
        .map(|val| val.as_doc().ok_or_else(|| bad("image entry is not a BSON document")))
        .collect::<Result<_, _>>()?;
    let decoded_assets: Vec<ImageAsset> =
        par_map(&img_docs, |doc| decode_image_asset(doc)).into_iter().collect::<Result<_, _>>()?;

    let mut assets: HashMap<ImageId, ImageAsset> = HashMap::with_capacity(decoded_assets.len());
    for asset in decoded_assets {
        assets.insert(asset.id, asset);
    }

    let background_style = match root.get("background_style") {
        Some(val) => {
            let doc = val.as_doc().ok_or_else(|| bad("`background_style` is not a BSON document"))?;
            decode_background_style(doc, &assets)?
        }
        None => BackgroundStyle::default(),
    };

    let elem_vals = root.req_array("elements")?;
    let mut elements = Vec::with_capacity(elem_vals.len());
    for val in elem_vals {
        let doc = val.as_doc().ok_or_else(|| bad("element entry is not a BSON document"))?;
        elements.push(decode_element(doc, &assets)?);
    }

    Ok(Composition { width, height, scale, background, background_style, elements })
}

/// Atomically writes `comp` to `path` in `.bs` BSON format.
pub fn save_bs(comp: &Composition, path: &Path) -> Result<(), FormatError> {
    let bytes = encode_bs(comp)?;
    crate::atomic_file::write(path, &bytes)?;
    Ok(())
}

/// Reads a [`Composition`] from a `.bs` file on disk.
pub fn load_bs(path: &Path) -> Result<Composition, FormatError> {
    let bytes = std::fs::read(path)?;
    decode_bs(&bytes)
}

fn encode_image_asset(asset: &ImageAsset) -> Result<Doc, FormatError> {
    check_canvas_size(asset.width(), asset.height()).map_err(|e| bad(e.to_string()))?;
    let png_bytes = if let Some(cached) = asset.cached_png() {
        cached.to_vec()
    } else {
        let rgba = to_rgba_straight(asset.pixmap());
        let mut out = Vec::with_capacity(rgba.len() / 4);
        {
            let mut encoder = png::Encoder::new(&mut out, asset.width(), asset.height());
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            encoder.set_compression(png::Compression::Fast);
            let mut writer = encoder.write_header().map_err(|e| bad(format!("PNG encode header: {e}")))?;
            writer.write_image_data(&rgba).map_err(|e| bad(format!("PNG encode data: {e}")))?;
        }
        asset.cache_png(out.clone());
        out
    };
    let mut d = Doc::with_capacity(5);
    d.push("id", Value::Int64(asset.id.0 as i64));
    d.push("width", Value::Int32(asset.width() as i32));
    d.push("height", Value::Int32(asset.height() as i32));
    d.push("encoding", Value::String("png".into()));
    d.push("data", Value::Binary(png_bytes));
    Ok(d)
}

fn decode_dimensions(doc: &Doc) -> Result<(u32, u32), FormatError> {
    let width = u32::try_from(doc.req_i32("width")?).map_err(|_| bad("negative width"))?;
    let height = u32::try_from(doc.req_i32("height")?).map_err(|_| bad("negative height"))?;
    check_canvas_size(width, height).map_err(|e| bad(e.to_string()))?;
    Ok((width, height))
}

fn decode_image_asset(doc: &Doc) -> Result<ImageAsset, FormatError> {
    let id = u64::try_from(doc.req_i64("id")?).map_err(|_| bad("negative image id"))?;
    decode_image_pixels(doc, ImageId(id))
}

fn decode_image_pixels(doc: &Doc, id: ImageId) -> Result<ImageAsset, FormatError> {
    let (width, height) = decode_dimensions(doc)?;
    let encoding = doc.req_str("encoding")?;
    let raw = doc.req_bytes("data")?;

    match encoding {
        "png" => {
            let rgba = decode_png_rgba(raw, width, height)?;
            let pixmap = pixmap_from_straight_rgba(width, height, rgba).ok_or_else(|| bad("failed to build image pixmap"))?;
            Ok(ImageAsset::with_id_and_png(id, pixmap, raw.to_vec()))
        }
        "rgba" => {
            let expected = width as usize * height as usize * 4;
            if raw.len() != expected {
                return Err(bad("raw RGBA byte length mismatch"));
            }
            let pixmap = pixmap_from_rgba(width, height, raw.to_vec()).ok_or_else(|| bad("failed to build image pixmap"))?;
            Ok(ImageAsset::with_id(id, pixmap))
        }
        other => Err(bad(format!("unsupported image encoding `{other}`"))),
    }
}

fn decode_png_rgba(bytes: &[u8], expected_w: u32, expected_h: u32) -> Result<Vec<u8>, FormatError> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::normalize_to_color8() | png::Transformations::ALPHA);
    let mut reader = decoder.read_info().map_err(|e| bad(format!("PNG decode header: {e}")))?;
    if reader.info().width != expected_w || reader.info().height != expected_h {
        return Err(bad("PNG dimensions do not match asset header"));
    }
    let buf_size = reader
        .output_buffer_size()
        .filter(|&n| n <= MAX_IMAGE_BYTES)
        .ok_or_else(|| bad("PNG buffer too large"))?;
    let mut buf = vec![0u8; buf_size];
    let info = reader.next_frame(&mut buf).map_err(|e| bad(format!("PNG decode pixels: {e}")))?;
    if info.width != expected_w || info.height != expected_h {
        return Err(bad("PNG frame dimensions do not match asset header"));
    }
    buf.truncate(info.buffer_size());
    match info.color_type {
        png::ColorType::Rgba => Ok(buf),
        png::ColorType::Rgb => Ok(buf.as_chunks::<3>().0.iter().flat_map(|&[r, g, b]| [r, g, b, 255]).collect()),
        png::ColorType::GrayscaleAlpha => Ok(buf.as_chunks::<2>().0.iter().flat_map(|&[g, a]| [g, g, g, a]).collect()),
        png::ColorType::Grayscale => Ok(buf.into_iter().flat_map(|g| [g, g, g, 255]).collect()),
        other => Err(bad(format!("unsupported PNG color type {other:?}"))),
    }
}

fn encode_background_style(style: &BackgroundStyle) -> Doc {
    let mut d = Doc::with_capacity(5);
    if let Some(bg_img) = &style.image {
        d.push("image_id", Value::Int64(bg_img.asset.id.0 as i64));
        if let Some(preset_id) = &bg_img.preset_id {
            d.push("preset_id", Value::String(preset_id.clone()));
        }
    }
    d.push("padding", Value::Double(style.padding as f64));
    d.push("corner_radius", Value::Double(style.corner_radius as f64));
    d.push("shadow", Value::Double(style.shadow as f64));
    d
}

fn decode_background_style(d: &Doc, assets: &HashMap<ImageId, ImageAsset>) -> Result<BackgroundStyle, FormatError> {
    let image = if d.get("image_id").is_some() {
        let id = ImageId(u64::try_from(d.req_i64("image_id")?).map_err(|_| bad("invalid backdrop image_id"))?);
        let asset = assets.get(&id).ok_or_else(|| bad(format!("missing backdrop image asset {}", id.0)))?.clone();
        let preset_id = match d.get("preset_id") {
            Some(_) => Some(d.req_str("preset_id")?.to_owned()),
            None => None,
        };
        Some(BackdropImage { asset, preset_id })
    } else {
        None
    };
    let padding = match d.get("padding") {
        Some(_) => d.req_f32("padding")?.clamp(0.0, MAX_BACKDROP_PADDING),
        None => 0.0,
    };
    let corner_radius = match d.get("corner_radius") {
        Some(_) => d.req_f32("corner_radius")?.clamp(0.0, MAX_CARD_RADIUS),
        None => 0.0,
    };
    let shadow = match d.get("shadow") {
        Some(_) => d.req_f32("shadow")?.clamp(0.0, 1.0),
        None => 0.0,
    };
    Ok(BackgroundStyle { image, padding, corner_radius, shadow })
}

fn encode_color(c: Color) -> Doc {
    let mut d = Doc::with_capacity(4);
    d.push("r", Value::Int32(c.r as i32));
    d.push("g", Value::Int32(c.g as i32));
    d.push("b", Value::Int32(c.b as i32));
    d.push("a", Value::Int32(c.a as i32));
    d
}

fn decode_color(d: &Doc) -> Result<Color, FormatError> {
    let byte = |k| -> Result<u8, FormatError> {
        u8::try_from(d.req_i32(k)?).map_err(|_| bad(format!("color channel `{k}` out of range")))
    };
    Ok(Color { r: byte("r")?, g: byte("g")?, b: byte("b")?, a: byte("a")? })
}

fn check_coord(v: f32, label: &str) -> Result<f32, FormatError> {
    if (-MAX_ABS_COORD..=MAX_ABS_COORD).contains(&v) {
        Ok(v)
    } else {
        Err(bad(format!("coordinate `{label}` out of valid range")))
    }
}

fn encode_point(p: Point) -> Doc {
    let mut d = Doc::with_capacity(2);
    d.push("x", Value::Double(p.x as f64));
    d.push("y", Value::Double(p.y as f64));
    d
}

fn decode_point(d: &Doc) -> Result<Point, FormatError> {
    Ok(Point::new(check_coord(d.req_f32("x")?, "x")?, check_coord(d.req_f32("y")?, "y")?))
}

fn encode_rect(r: Rect) -> Doc {
    let mut d = Doc::with_capacity(4);
    d.push("x", Value::Double(r.x as f64));
    d.push("y", Value::Double(r.y as f64));
    d.push("w", Value::Double(r.w as f64));
    d.push("h", Value::Double(r.h as f64));
    d
}

fn decode_rect(d: &Doc) -> Result<Rect, FormatError> {
    let x = check_coord(d.req_f32("x")?, "x")?;
    let y = check_coord(d.req_f32("y")?, "y")?;
    let w = check_coord(d.req_f32("w")?, "w")?;
    let h = check_coord(d.req_f32("h")?, "h")?;
    if w < 0.0 || h < 0.0 {
        return Err(bad("rectangle width and height must be non-negative"));
    }
    Ok(Rect::new(x, y, w, h))
}

fn encode_points_bin(pts: &[Point]) -> Value {
    let mut bytes = Vec::with_capacity(pts.len() * 8);
    for p in pts {
        bytes.extend_from_slice(&p.x.to_le_bytes());
        bytes.extend_from_slice(&p.y.to_le_bytes());
    }
    Value::Binary(bytes)
}

fn decode_shape_points(d: &Doc) -> Result<Vec<Point>, FormatError> {
    let pts = if let Some(bin_val) = d.get("points_bin") {
        let bytes = bin_val.as_bytes().ok_or_else(|| bad("`points_bin` is not binary"))?;
        if !bytes.len().is_multiple_of(8) {
            return Err(bad("`points_bin` byte length must be a multiple of 8"));
        }
        let mut pts = Vec::with_capacity(bytes.len() / 8);
        for chunk in bytes.as_chunks::<8>().0 {
            let x = check_coord(f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]), "x")?;
            let y = check_coord(f32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]), "y")?;
            pts.push(Point::new(x, y));
        }
        pts
    } else {
        decode_points(d.req_array("points")?)?
    };
    if pts.is_empty() {
        return Err(bad("stroke must contain at least one point"));
    }
    Ok(pts)
}

fn decode_points(vals: &[Value]) -> Result<Vec<Point>, FormatError> {
    vals.iter()
        .map(|v| decode_point(v.as_doc().ok_or_else(|| bad("point entry is not a document"))?))
        .collect()
}

fn encode_size(s: SizeLevel) -> &'static str {
    match s {
        SizeLevel::Small => "small",
        SizeLevel::Medium => "medium",
        SizeLevel::Large => "large",
    }
}

fn decode_size(s: &str) -> Result<SizeLevel, FormatError> {
    match s {
        "small" => Ok(SizeLevel::Small),
        "medium" => Ok(SizeLevel::Medium),
        "large" => Ok(SizeLevel::Large),
        other => Err(bad(format!("unknown size `{other}`"))),
    }
}

fn encode_element(el: &Element) -> Doc {
    let mut d = Doc::with_capacity(6);
    match el {
        Element::Image(placed) => {
            d.push("kind", Value::String("image".into()));
            d.push("image_id", Value::Int64(placed.asset.id.0 as i64));
            d.push("bounds", Value::Document(encode_rect(placed.bounds)));
        }
        Element::Shape(shape) => {
            encode_shape(&mut d, shape);
        }
    }
    d
}

fn encode_shape(d: &mut Doc, shape: &Shape) {
    match &shape.geometry {
        Geometry::Rect(r) => {
            d.push("kind", Value::String("rect".into()));
            d.push("bounds", Value::Document(encode_rect(*r)));
        }
        Geometry::Ellipse(r) => {
            d.push("kind", Value::String("ellipse".into()));
            d.push("bounds", Value::Document(encode_rect(*r)));
        }
        Geometry::Arrow { from, to, style } => {
            d.push("kind", Value::String("arrow".into()));
            d.push("from", Value::Document(encode_point(*from)));
            d.push("to", Value::Document(encode_point(*to)));
            let s = match style {
                ArrowStyle::Straight => "straight",
                ArrowStyle::Elbow => "elbow",
                ArrowStyle::Curved => "curved",
            };
            d.push("arrow_style", Value::String(s.into()));
        }
        Geometry::Pen(pts) => {
            d.push("kind", Value::String("pen".into()));
            d.push("points_bin", encode_points_bin(pts));
        }
        Geometry::Highlight(pts) => {
            d.push("kind", Value::String("highlight".into()));
            d.push("points_bin", encode_points_bin(pts));
        }
        Geometry::Counter { center, number, format } => {
            d.push("kind", Value::String("counter".into()));
            d.push("center", Value::Document(encode_point(*center)));
            d.push("number", Value::Int32(*number as i32));
            let fmt = match format {
                CounterFormat::Decimal => "decimal",
                CounterFormat::UpperAlpha => "upper_alpha",
                CounterFormat::Roman => "roman",
                CounterFormat::LowerAlpha => "lower_alpha",
            };
            d.push("format", Value::String(fmt.into()));
        }
        Geometry::Redact { area, effect, strength } => {
            d.push("kind", Value::String("redact".into()));
            let eff = match effect {
                RedactEffect::Mosaic => "mosaic",
                RedactEffect::Blur => "blur",
                RedactEffect::Gray => "gray",
            };
            d.push("effect", Value::String(eff.into()));
            d.push("strength", Value::Double(*strength as f64));
            match area {
                RedactShape::Brush(pts) => {
                    d.push("area_kind", Value::String("brush".into()));
                    d.push("points_bin", encode_points_bin(pts));
                }
                RedactShape::Rect(r) => {
                    d.push("area_kind", Value::String("rect".into()));
                    d.push("bounds", Value::Document(encode_rect(*r)));
                }
            }
        }
        Geometry::Spotlight { rect, opacity } => {
            d.push("kind", Value::String("spotlight".into()));
            d.push("bounds", Value::Document(encode_rect(*rect)));
            d.push("opacity", Value::Double(*opacity as f64));
        }
        Geometry::Text { origin, content, style, max_width, min_height } => {
            d.push("kind", Value::String("text".into()));
            d.push("origin", Value::Document(encode_point(*origin)));
            d.push("content", Value::String(content.clone()));
            let ts = match style {
                TextStyle::Standard => "standard",
                TextStyle::Rounded => "rounded",
                TextStyle::Monospaced => "monospaced",
                TextStyle::Outlined => "outlined",
                TextStyle::Boxed => "boxed",
                TextStyle::RoundedBoxed => "rounded_boxed",
                TextStyle::MonospacedBoxed => "monospaced_boxed",
            };
            d.push("text_style", Value::String(ts.into()));
            if let Some(w) = max_width {
                d.push("max_width", Value::Double(*w as f64));
            }
            if let Some(h) = min_height {
                d.push("min_height", Value::Double(*h as f64));
            }
        }
    }
    d.push("color", Value::Document(encode_color(shape.style.color)));
    d.push("size", Value::String(encode_size(shape.style.size).into()));
}

fn encode_clipboard_item(element: &Element) -> Result<Doc, FormatError> {
    let mut doc = encode_element(element);
    if let Element::Image(image) = element {
        doc.push("asset", Value::Document(encode_image_asset(&image.asset)?));
    }
    Ok(doc)
}

/// Encodes one editable item independently of its source document.
pub fn encode_clipboard_element(element: &Element, scale: f32) -> Result<Vec<u8>, FormatError> {
    let mut doc = encode_clipboard_item(element)?;
    doc.push("scale", Value::Double(scale as f64));
    Ok(bson::encode(&doc)?)
}

/// Encodes several editable items (bottom to top). A single item uses the
/// one-element layout so older builds can still paste it.
pub fn encode_clipboard_elements(elements: &[Element], scale: f32) -> Result<Vec<u8>, FormatError> {
    if let [element] = elements {
        return encode_clipboard_element(element, scale);
    }
    let items = elements.iter().map(|e| encode_clipboard_item(e).map(Value::Document)).collect::<Result<Vec<_>, _>>()?;
    let mut doc = Doc::new();
    doc.push("items", Value::Array(items));
    doc.push("scale", Value::Double(scale as f64));
    Ok(bson::encode(&doc)?)
}

fn decode_clipboard_item(doc: &Doc) -> Result<Element, FormatError> {
    let kind = doc.req_str("kind")?;
    if kind == "image" {
        // Independent documents may have assigned the same asset ID.
        let asset = decode_image_pixels(doc.req_doc("asset")?, ImageId::next())?;
        decode_placed_image(doc, asset)
    } else {
        Ok(Element::Shape(decode_shape(doc, kind)?))
    }
}

fn clipboard_scale(doc: &Doc) -> Result<f32, FormatError> {
    let scale = doc.req_f32("scale")?;
    if !(0.1..=16.0).contains(&scale) {
        return Err(bad("invalid clipboard scale"));
    }
    Ok(scale)
}

pub fn decode_clipboard_element(bytes: &[u8]) -> Result<(Element, f32), FormatError> {
    let doc = bson::decode(bytes)?;
    let scale = clipboard_scale(&doc)?;
    Ok((decode_clipboard_item(&doc)?, scale))
}

/// Decodes what [`encode_clipboard_elements`] (or [`encode_clipboard_element`]) wrote.
pub fn decode_clipboard_elements(bytes: &[u8]) -> Result<(Vec<Element>, f32), FormatError> {
    let doc = bson::decode(bytes)?;
    let scale = clipboard_scale(&doc)?;
    let Some(items) = doc.get("items") else {
        return Ok((vec![decode_clipboard_item(&doc)?], scale));
    };
    let items = items.as_array().ok_or_else(|| bad("clipboard items must be an array"))?;
    let elements = items
        .iter()
        .map(|v| v.as_doc().ok_or_else(|| bad("clipboard item must be a document")).and_then(decode_clipboard_item))
        .collect::<Result<Vec<_>, _>>()?;
    if elements.is_empty() {
        return Err(bad("no clipboard items"));
    }
    Ok((elements, scale))
}

fn decode_element(d: &Doc, assets: &HashMap<ImageId, ImageAsset>) -> Result<Element, FormatError> {
    let kind = d.req_str("kind")?;
    if kind == "image" {
        let id = ImageId(u64::try_from(d.req_i64("image_id")?).map_err(|_| bad("invalid image_id"))?);
        let asset = assets.get(&id).ok_or_else(|| bad(format!("missing image asset {}", id.0)))?.clone();
        return decode_placed_image(d, asset);
    }

    Ok(Element::Shape(decode_shape(d, kind)?))
}

fn decode_placed_image(doc: &Doc, asset: ImageAsset) -> Result<Element, FormatError> {
    let bounds = decode_rect(doc.req_doc("bounds")?)?;
    if bounds.w < 1.0 || bounds.h < 1.0 {
        return Err(bad("placed image bounds must be at least 1x1"));
    }
    Ok(Element::Image(PlacedImage::new(asset, bounds)))
}

fn decode_shape(d: &Doc, kind: &str) -> Result<Shape, FormatError> {
    let style = Style {
        color: decode_color(d.req_doc("color")?)?,
        size: decode_size(d.req_str("size")?)?,
    };
    let geometry = match kind {
        "rect" => Geometry::Rect(decode_rect(d.req_doc("bounds")?)?),
        "ellipse" => Geometry::Ellipse(decode_rect(d.req_doc("bounds")?)?),
        "arrow" => {
            let from = decode_point(d.req_doc("from")?)?;
            let to = decode_point(d.req_doc("to")?)?;
            let arrow_style = match d.req_str("arrow_style")? {
                "straight" => ArrowStyle::Straight,
                "elbow" => ArrowStyle::Elbow,
                "curved" => ArrowStyle::Curved,
                other => return Err(bad(format!("unknown arrow_style `{other}`"))),
            };
            Geometry::Arrow { from, to, style: arrow_style }
        }
        "pen" => Geometry::Pen(decode_shape_points(d)?),
        "highlight" => Geometry::Highlight(decode_shape_points(d)?),
        "counter" => {
            let center = decode_point(d.req_doc("center")?)?;
            let number = u32::try_from(d.req_i32("number")?).unwrap_or(1).max(1);
            let format = match d.req_str("format")? {
                "decimal" => CounterFormat::Decimal,
                "upper_alpha" => CounterFormat::UpperAlpha,
                "roman" => CounterFormat::Roman,
                "lower_alpha" => CounterFormat::LowerAlpha,
                other => return Err(bad(format!("unknown counter format `{other}`"))),
            };
            Geometry::Counter { center, number, format }
        }
        "redact" => {
            let effect = match d.req_str("effect")? {
                "mosaic" => RedactEffect::Mosaic,
                "blur" => RedactEffect::Blur,
                "gray" => RedactEffect::Gray,
                other => return Err(bad(format!("unknown redact effect `{other}`"))),
            };
            let strength = d.req_f32("strength")?.clamp(0.0, 1.0);
            let area = match d.req_str("area_kind")? {
                "brush" => RedactShape::Brush(decode_shape_points(d)?),
                "rect" => RedactShape::Rect(decode_rect(d.req_doc("bounds")?)?),
                other => return Err(bad(format!("unknown redact area `{other}`"))),
            };
            Geometry::Redact { area, effect, strength }
        }
        "spotlight" => {
            let rect = decode_rect(d.req_doc("bounds")?)?;
            let opacity = match d.get("opacity") {
                Some(_) => d.req_f32("opacity")?.clamp(0.05, 0.98),
                None => DEFAULT_SPOTLIGHT_OPACITY,
            };
            Geometry::Spotlight { rect, opacity }
        }
        "text" => {
            let origin = decode_point(d.req_doc("origin")?)?;
            let content = d.req_str("content")?.to_owned();
            let text_style = match d.req_str("text_style")? {
                "standard" => TextStyle::Standard,
                "rounded" => TextStyle::Rounded,
                "monospaced" => TextStyle::Monospaced,
                "outlined" => TextStyle::Outlined,
                "boxed" => TextStyle::Boxed,
                "rounded_boxed" => TextStyle::RoundedBoxed,
                "monospaced_boxed" => TextStyle::MonospacedBoxed,
                other => return Err(bad(format!("unknown text_style `{other}`"))),
            };
            let max_width = match d.get("max_width") {
                Some(_) => {
                    let w = check_coord(d.req_f32("max_width")?, "max_width")?;
                    if w <= 0.0 {
                        return Err(bad("text `max_width` must be positive"));
                    }
                    Some(w)
                }
                None => None,
            };
            let min_height = match d.get("min_height") {
                Some(_) => {
                    let h = check_coord(d.req_f32("min_height")?, "min_height")?;
                    if h <= 0.0 {
                        return Err(bad("text `min_height` must be positive"));
                    }
                    Some(h)
                }
                None => None,
            };
            Geometry::Text { origin, content, style: text_style, max_width, min_height }
        }
        other => return Err(bad(format!("unknown element kind `{other}`"))),
    };
    Ok(Shape { geometry, style })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn imported_image_alpha_survives_save_and_reopen() {
        let raw = vec![255, 0, 0, 128, 30, 60, 90, 0];
        let image = pixmap_from_straight_rgba(2, 1, raw).unwrap();
        let comp = Composition::from_slice(image, 1.0, vec![]).unwrap();
        let restored = decode_bs(&encode_bs(&comp).unwrap()).unwrap();
        let image = restored.elements[0].as_image().unwrap().asset.pixmap();
        assert_eq!(image.data(), &[128, 0, 0, 128, 0, 0, 0, 0]);
    }
    use crate::style::PALETTE;

    #[test]
    fn bs_format_round_trips_images_and_every_shape_variant_bit_exactly() {
        let mut rgba = vec![0u8; 16 * 12 * 4];
        for (i, px) in rgba.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            *px = [(i * 7) as u8, (i * 13) as u8, (i * 29) as u8, 255];
        }
        let img = pixmap_from_rgba(16, 12, rgba.clone()).unwrap();
        let shapes = vec![
            Shape { geometry: Geometry::Rect(Rect::new(1.0, 2.0, 10.0, 8.0)), style: Style { color: PALETTE[0], size: SizeLevel::Small } },
            Shape { geometry: Geometry::Ellipse(Rect::new(2.0, 3.0, 9.0, 7.0)), style: Style { color: PALETTE[1], size: SizeLevel::Large } },
            Shape {
                geometry: Geometry::Arrow { from: Point::new(0.0, 0.0), to: Point::new(15.0, 10.0), style: ArrowStyle::Curved },
                style: Style { color: PALETTE[2], size: SizeLevel::Medium },
            },
            Shape { geometry: Geometry::Pen(vec![Point::new(1.0, 1.0), Point::new(5.0, 8.0)]), style: Style::default() },
            Shape { geometry: Geometry::Highlight(vec![Point::new(2.0, 2.0), Point::new(12.0, 2.0)]), style: Style::default() },
            Shape {
                geometry: Geometry::Counter { center: Point::new(6.0, 6.0), number: 2, format: CounterFormat::Roman },
                style: Style { color: PALETTE[3], size: SizeLevel::Medium },
            },
            Shape {
                geometry: Geometry::Redact { area: RedactShape::Rect(Rect::new(0.0, 0.0, 8.0, 6.0)), effect: RedactEffect::Blur, strength: 0.6 },
                style: Style::default(),
            },
            Shape {
                geometry: Geometry::Redact {
                    area: RedactShape::Brush(vec![Point::new(0.0, 0.0), Point::new(10.0, 10.0)]),
                    effect: RedactEffect::Mosaic,
                    strength: 0.25,
                },
                style: Style::default(),
            },
            Shape {
                geometry: Geometry::Spotlight { rect: Rect::new(2.0, 3.0, 9.0, 6.0), opacity: 0.7 },
                style: Style::default(),
            },
            Shape {
                geometry: Geometry::Text {
                    origin: Point::new(3.0, 4.0),
                    content: "Hello 你好".into(),
                    style: TextStyle::RoundedBoxed,
                    max_width: Some(120.0),
                    min_height: Some(48.0),
                },
                style: Style { color: PALETTE[4], size: SizeLevel::Large },
            },
        ];
        let mut comp = Composition::from_slice(img, 2.0, shapes).unwrap();
        comp.width = 640;
        comp.height = 480;

        let encoded = encode_bs(&comp).unwrap();
        let decoded = decode_bs(&encoded).unwrap();
        assert_eq!(decoded, comp);
        let decoded_rgba = to_rgba_straight(decoded.elements[0].as_image().unwrap().asset.pixmap());
        assert_eq!(decoded_rgba, rgba);
    }

    #[test]
    fn multi_capture_editor_session_saves_reopens_and_renders_identically() {
        use std::sync::Arc;
        use crate::{Document, Editor, Fonts, Tool};

        let fonts = Arc::new(Fonts::empty());
        let mut cap_rgba = vec![0u8; 200 * 150 * 4];
        for (i, px) in cap_rgba.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            *px = [(i * 5) as u8, (i * 11) as u8, 180, 255];
        }
        let doc = Document::from_rgba(200, 150, cap_rgba).unwrap();
        let mut capture = Editor::new(doc, fonts.clone(), vec![Rect::new(20.0, 10.0, 120.0, 90.0)], 1.0);
        // Select window and draw a rectangle in Capture #1.
        capture.pointer_move(Point::new(50.0, 40.0), false);
        capture.pointer_down(Point::new(50.0, 40.0));
        capture.pointer_up(Point::new(50.0, 40.0));
        capture.toggle_tool(Tool::Rect);
        capture.pointer_down(Point::new(30.0, 20.0));
        capture.pointer_move(Point::new(90.0, 60.0), false);
        capture.pointer_up(Point::new(90.0, 60.0));

        let (img1, scale1, shapes1) = capture.extract_slice().unwrap();
        assert_eq!((img1.width(), img1.height()), (120, 90));
        assert_eq!(shapes1.len(), 1);

        // Open Editor from Capture #1: canvas defaults to first image size (120x90).
        let comp = Composition::from_slice(img1, scale1, shapes1).unwrap();
        let mut editor = Editor::from_composition(comp, fonts.clone());
        assert_eq!(editor.screen(), Rect::new(0.0, 0.0, 120.0, 90.0));

        // Append a second captured image with its own annotation.
        let img2 = pixmap_from_rgba(80, 60, [40, 200, 90, 255].repeat(80 * 60)).unwrap();
        let shape2 = Shape { geometry: Geometry::Ellipse(Rect::new(10.0, 10.0, 50.0, 35.0)), style: Style::default() };
        editor.append_slice(img2, 1.0, vec![shape2]);

        // Expand the canvas from the left edge (-30 px).
        editor.pointer_down(Point::new(0.0, 45.0));
        editor.pointer_move(Point::new(-30.0, 45.0), false);
        editor.pointer_up(Point::new(-30.0, 45.0));
        assert_eq!(editor.take_canvas_origin_shift(), Point::new(-30.0, 0.0));

        let before = editor.export().unwrap();
        let bs_bytes = encode_bs(&editor.to_composition().unwrap()).unwrap();

        // Reopen `.bs` in a fresh Editor: rendered output must match pixel-for-pixel,
        // and pre-existing elements must still be selectable and deletable.
        let reopened_comp = decode_bs(&bs_bytes).unwrap();
        let mut reopened = Editor::from_composition(reopened_comp, fonts);
        let after = reopened.export().unwrap();
        assert_eq!((before.width(), before.height()), (after.width(), after.height()));
        assert_eq!(before.data(), after.data());

        let count_before_delete = reopened.elements().len();
        reopened.pointer_down(Point::new(40.0, 10.0)); // hit Capture #1's Rect (shifted +30 in x)
        reopened.pointer_up(Point::new(40.0, 10.0));
        assert!(reopened.delete_selected());
        assert_eq!(reopened.elements().len(), count_before_delete - 1);
    }

    #[test]
    fn clipboard_elements_round_trip_single_and_multi() {
        let img = pixmap_from_rgba(12, 8, [10, 20, 30, 255].repeat(12 * 8)).unwrap();
        let el_img = Element::Image(PlacedImage::new(ImageAsset::new(img), Rect::new(5.0, 6.0, 12.0, 8.0)));
        let el_shape = Element::Shape(Shape {
            geometry: Geometry::Rect(Rect::new(20.0, 30.0, 40.0, 25.0)),
            style: Style::default(),
        });

        // Single element stays compatible with decode_clipboard_element & decode_clipboard_elements.
        let one_bytes = encode_clipboard_elements(&[el_shape.clone()], 2.0).unwrap();
        let (decoded_one, s1) = decode_clipboard_element(&one_bytes).unwrap();
        assert_eq!(s1, 2.0);
        assert_eq!(decoded_one, el_shape);
        let (decoded_vec, s1b) = decode_clipboard_elements(&one_bytes).unwrap();
        assert_eq!(s1b, 2.0);
        assert_eq!(decoded_vec, vec![el_shape.clone()]);

        // Multiple mixed elements (image + shape) round-trip cleanly.
        let multi_bytes = encode_clipboard_elements(&[el_img, el_shape.clone()], 1.5).unwrap();
        let (decoded_multi, s2) = decode_clipboard_elements(&multi_bytes).unwrap();
        assert_eq!(s2, 1.5);
        assert_eq!(decoded_multi.len(), 2);
        assert!(matches!(decoded_multi[0], Element::Image(_)));
        assert_eq!(decoded_multi[1], el_shape);
    }

    #[test]
    fn bs_format_round_trips_background_style_and_renders_identically() {
        let shot = pixmap_from_rgba(64, 48, [245, 245, 245, 255].repeat(64 * 48)).unwrap();
        let bg = ImageAsset::new(pixmap_from_rgba(32, 18, [24, 144, 255, 255].repeat(32 * 18)).unwrap());
        let mut comp = Composition::from_slice(shot, 1.0, Vec::new()).unwrap();
        comp.width = 160;
        comp.height = 120;
        comp.elements[0] = comp.elements[0].translated(Point::new(48.0, 36.0));
        comp.background_style = BackgroundStyle {
            image: Some(BackdropImage { asset: bg, preset_id: Some("grad_01_azure_lavender".into()) }),
            padding: 48.0,
            corner_radius: 16.0,
            shadow: 0.65,
        };

        let encoded = encode_bs(&comp).unwrap();
        let decoded = decode_bs(&encoded).unwrap();
        assert_eq!(decoded, comp);
        assert_eq!(decoded.background_style.preset_id(), Some("grad_01_azure_lavender"));

        let fonts = crate::Fonts::empty();
        let before = crate::render::render_composition(&comp, &fonts).unwrap();
        let after = crate::render::render_composition(&decoded, &fonts).unwrap();
        assert_eq!(before.data(), after.data());
    }
}
