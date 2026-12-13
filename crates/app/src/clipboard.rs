//! Shared clipboard for captures, recordings and the Composition Editor.
//! One worker preserves request order and keeps the clipboard owner alive on X11.

use std::sync::mpsc;

use anyhow::{Context as _, Result};
use bluesnap_core::format::{decode_clipboard_elements, encode_clipboard_elements};
use bluesnap_core::pixels::pixmap_from_straight_rgba;
use bluesnap_core::shape::{Geometry, Shape};
use bluesnap_core::{Element, Pixmap};
use clipboard_rs::{Clipboard, ClipboardContext, ContentFormat, common::RustImage};
use futures::channel::oneshot;

const ELEMENT_FORMAT: &str = "application/x-bluesnap-element-v1";

pub enum CopyContent {
    Items { pixels: Pixmap, elements: Vec<Element>, scale: f32 },
    Text(String),
}

pub enum Paste {
    Elements(Vec<Element>, f32),
    Image(Pixmap),
    Text(String),
}

type Job = Box<dyn FnOnce(Result<&ClipboardContext>) + Send>;

pub struct EditorClipboard(mpsc::Sender<Job>);

impl gpui::Global for EditorClipboard {}

impl Default for EditorClipboard {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel::<Job>();
        std::thread::spawn(move || {
            let mut context = None;
            for job in rx {
                let clipboard = match &context {
                    Some(clipboard) => Ok(clipboard),
                    None => ClipboardContext::new().map(|c| &*context.insert(c)).map_err(anyhow::Error::from_boxed),
                };
                job(clipboard);
            }
        });
        Self(tx)
    }
}

impl EditorClipboard {
    fn run<T, F>(&self, f: F) -> impl Future<Output = Result<T>> + use<T, F>
    where
        T: Send + 'static,
        F: FnOnce(&ClipboardContext) -> Result<T> + Send + 'static,
    {
        let (tx, rx) = oneshot::channel();
        let _ = self.0.send(Box::new(move |clipboard| {
            let _ = tx.send(clipboard.and_then(f));
        }));
        async move { rx.await.context("Clipboard worker stopped")? }
    }

    pub fn copy_file(&self, path: std::path::PathBuf) -> impl Future<Output = Result<()>> + use<> {
        self.run(move |clipboard| {
            let path = path.into_os_string().into_string().ok().context("The file path is not valid UTF-8")?;
            clipboard.set_files(vec![path]).map_err(anyhow::Error::from_boxed)
        })
    }

    pub fn copy(&self, content: CopyContent) -> impl Future<Output = Result<()>> + use<> {
        self.run(move |clipboard| match content {
            CopyContent::Text(text) => clipboard.set_text(text).map_err(anyhow::Error::from_boxed),
            CopyContent::Items { pixels, elements, scale } => {
                let encoded = (!elements.is_empty())
                    .then(|| encode_clipboard_elements(&elements, scale))
                    .transpose()?;
                let text = match elements.as_slice() {
                    [Element::Shape(Shape { geometry: Geometry::Text { content, .. }, .. })] => Some(content.clone()),
                    _ => None,
                };
                write_formats(clipboard, ClipboardImage::encode(pixels)?, encoded, text)
            }
        })
    }

    pub fn paste(&self, editing_text: bool) -> impl Future<Output = Result<Option<Paste>>> + use<> {
        self.run(move |clipboard| {
            if editing_text && clipboard.has(ContentFormat::Text) {
                return Ok(Some(Paste::Text(clipboard.get_text().map_err(anyhow::Error::from_boxed)?)));
            }
            if clipboard.has(ContentFormat::Other(ELEMENT_FORMAT.into()))
                && let Ok(bytes) = clipboard.get_buffer(ELEMENT_FORMAT)
                && let Ok((elements, scale)) = decode_clipboard_elements(&bytes)
            {
                return Ok(Some(Paste::Elements(elements, scale)));
            }
            let rgba = if clipboard.has(ContentFormat::Image) {
                let image = clipboard.get_image().map_err(anyhow::Error::from_boxed)?;
                Some(image.to_rgba8().map_err(anyhow::Error::from_boxed)?)
            } else {
                // Browsers and image viewers can offer an encoded JPEG alone.
                let jpeg = if cfg!(target_os = "macos") { "public.jpeg" } else if cfg!(windows) { "JFIF" } else { "image/jpeg" };
                if clipboard.has(ContentFormat::Other(jpeg.into())) {
                    let bytes = clipboard.get_buffer(jpeg).map_err(anyhow::Error::from_boxed)?;
                    Some(image::load_from_memory_with_format(&bytes, image::ImageFormat::Jpeg)?.into_rgba8())
                } else {
                    None
                }
            };
            if let Some(rgba) = rgba {
                let (w, h) = rgba.dimensions();
                let pixels = pixmap_from_straight_rgba(w, h, rgba.into_raw()).context("Invalid clipboard image dimensions")?;
                return Ok(Some(Paste::Image(pixels)));
            }
            if clipboard.has(ContentFormat::Text) {
                return Ok(Some(Paste::Text(clipboard.get_text().map_err(anyhow::Error::from_boxed)?)));
            }
            Ok(None)
        })
    }
}

struct ClipboardImage {
    png: Vec<u8>,
    #[cfg(windows)]
    dibv5: Vec<u8>,
}

impl ClipboardImage {
    fn encode(pixels: Pixmap) -> Result<Self> {
        use image::ImageEncoder;
        use image::codecs::png::{CompressionType, FilterType, PngEncoder};

        // We own the capture. Convert in place once and reuse the straight RGBA
        // for both encodings, without cloning a full-resolution pixmap.
        let (width, height) = (pixels.width(), pixels.height());
        let rgba = pixels.take_demultiplied();
        let mut png = Vec::new();
        PngEncoder::new_with_quality(&mut png, CompressionType::Default, FilterType::Adaptive).write_image(
            &rgba,
            width,
            height,
            image::ExtendedColorType::Rgba8,
        )?;
        Ok(Self {
            png,
            #[cfg(windows)]
            dibv5: encode_dibv5(width, height, &rgba),
        })
    }
}

#[cfg(not(windows))]
fn image_formats(
    image: ClipboardImage,
    encoded: Option<Vec<u8>>,
    text: Option<String>,
) -> Vec<clipboard_rs::ClipboardContent> {
    use clipboard_rs::ClipboardContent;

    // Publish the encoded PNG directly. Passing an NSImage to the macOS
    // pasteboard can expand it into a full-size bitmap TIFF.
    let png_format = if cfg!(target_os = "macos") { "public.png" } else { "image/png" };
    let mut formats = vec![ClipboardContent::Other(png_format.into(), image.png)];
    if let Some(bytes) = encoded {
        formats.push(ClipboardContent::Other(ELEMENT_FORMAT.into(), bytes));
    }
    if let Some(text) = text {
        formats.push(ClipboardContent::Text(text));
    }
    formats
}

#[cfg(not(windows))]
fn write_formats(
    clipboard: &ClipboardContext,
    image: ClipboardImage,
    encoded: Option<Vec<u8>>,
    text: Option<String>,
) -> Result<()> {
    clipboard.set(image_formats(image, encoded, text)).map_err(anyhow::Error::from_boxed)
}

/// Bottom-up straight BGRA with a BITMAPV5HEADER. Keep BI_RGB so readers
/// don't skip an extra three mask words and wrap the first three columns.
#[cfg(any(windows, test))]
fn encode_dibv5(w: u32, h: u32, rgba: &[u8]) -> Vec<u8> {
    const HEADER_SIZE: u32 = 124;
    const BI_RGB: u32 = 0;
    const LCS_SRGB: u32 = 0x7352_4742;
    const LCS_GM_IMAGES: u32 = 4;
    let image_size = rgba.len() as u32;
    let size = HEADER_SIZE as usize + rgba.len();
    let mut out = Vec::with_capacity(size);
    out.extend_from_slice(&HEADER_SIZE.to_le_bytes());
    out.extend_from_slice(&(w as i32).to_le_bytes());
    out.extend_from_slice(&(h as i32).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // bV5Planes
    out.extend_from_slice(&32u16.to_le_bytes()); // bV5BitCount
    out.extend_from_slice(&BI_RGB.to_le_bytes());
    out.extend_from_slice(&image_size.to_le_bytes());
    out.extend_from_slice(&[0u8; 16]); // pels/meter, clrUsed, clrImportant
    out.extend_from_slice(&0x00FF_0000u32.to_le_bytes()); // bV5RedMask
    out.extend_from_slice(&0x0000_FF00u32.to_le_bytes()); // bV5GreenMask
    out.extend_from_slice(&0x0000_00FFu32.to_le_bytes()); // bV5BlueMask
    out.extend_from_slice(&0xFF00_0000u32.to_le_bytes()); // bV5AlphaMask
    out.extend_from_slice(&LCS_SRGB.to_le_bytes());
    out.extend_from_slice(&[0u8; 48]); // bV5Endpoints (36) + bV5Gamma{Red,Green,Blue} (12)
    out.extend_from_slice(&LCS_GM_IMAGES.to_le_bytes());
    out.extend_from_slice(&[0u8; 12]); // bV5ProfileData, bV5ProfileSize, bV5Reserved
    debug_assert_eq!(out.len(), HEADER_SIZE as usize);
    let stride = w as usize * 4;
    out.resize(size, 0);
    let rows = out[HEADER_SIZE as usize..].chunks_exact_mut(stride);
    for (dst, src) in rows.zip(rgba.chunks_exact(stride).rev()) {
        for (bgra, &[r, g, b, a]) in dst.as_chunks_mut::<4>().0.iter_mut().zip(src.as_chunks::<4>().0) {
            *bgra = [b, g, r, a];
        }
    }
    out
}

#[cfg(windows)]
fn write_formats(
    _: &ClipboardContext,
    image: ClipboardImage,
    encoded: Option<Vec<u8>>,
    text: Option<String>,
) -> Result<()> {
    use clipboard_win::{formats::CF_DIBV5, options::NoClear, raw};

    let png_format = clipboard_win::register_format("PNG").context("Could not register PNG clipboard format")?;
    let element_format = encoded
        .is_some()
        .then(|| clipboard_win::register_format(ELEMENT_FORMAT).context("Could not register element clipboard format"))
        .transpose()?;
    let _open = clipboard_win::Clipboard::new_attempts(10)?;
    raw::empty()?;
    raw::set_without_clear(png_format.get(), &image.png)?;
    // Windows synthesizes CF_DIB and CF_BITMAP from CF_DIBV5 on request.
    // Publishing a second bitmap here would cost four more bytes per pixel.
    raw::set_without_clear(CF_DIBV5, &image.dibv5)?;
    if let (Some(fmt), Some(bytes)) = (element_format, encoded) {
        raw::set_without_clear(fmt.get(), &bytes)?;
    }
    if let Some(text) = text {
        raw::set_string_with(&text, NoClear)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipboard_image_preserves_transparency() {
        let rgba = [[0, 0, 0, 0], [255, 0, 0, 128], [0, 255, 0, 64], [1, 2, 3, 255]].concat();
        let pixels = pixmap_from_straight_rgba(2, 2, rgba.clone()).unwrap();
        let image = ClipboardImage::encode(pixels).unwrap();
        let decoded = image::load_from_memory_with_format(&image.png, image::ImageFormat::Png).unwrap().into_rgba8();
        assert_eq!(decoded.dimensions(), (2, 2));
        assert_eq!(decoded.into_raw(), rgba);
        #[cfg(windows)]
        assert_eq!(&image.dibv5[124..], &[0, 255, 0, 64, 3, 2, 1, 255, 0, 0, 0, 0, 0, 0, 255, 128]);
    }

    #[cfg(not(windows))]
    #[test]
    fn plain_capture_offers_only_a_compressed_png() {
        let mut pixels = Pixmap::new(320, 180).unwrap();
        pixels.fill(tiny_skia::Color::WHITE);
        let formats = image_formats(ClipboardImage::encode(pixels).unwrap(), None, None);
        let [clipboard_rs::ClipboardContent::Other(format, png)] = formats.as_slice() else {
            panic!("Expected a single encoded image");
        };
        assert_eq!(format, if cfg!(target_os = "macos") { "public.png" } else { "image/png" });
        assert!(png.len() < 320 * 180);
        let decoded = Pixmap::decode_png(png).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (320, 180));
    }

    #[test]
    fn windows_dibv5_uses_bi_rgb_and_preserves_edge_columns_without_shift() {
        // Distinct rows and a white right edge expose row flips and three-pixel shifts.
        let top = [[15, 16, 21, 255], [15, 16, 21, 255], [15, 16, 21, 255], [255, 255, 255, 255], [255, 255, 255, 255]];
        let bot = [[1, 2, 3, 255], [4, 5, 6, 255], [7, 8, 9, 255], [200, 210, 220, 255], [250, 251, 252, 255]];
        let rgba: Vec<_> = top.into_iter().chain(bot).flatten().collect();
        let dibv5 = encode_dibv5(5, 2, &rgba);
        assert_eq!(dibv5.len(), 124 + 5 * 2 * 4);
        assert_eq!(u32::from_le_bytes(dibv5[0..4].try_into().unwrap()), 124);
        assert_eq!(u32::from_le_bytes(dibv5[16..20].try_into().unwrap()), 0); // BI_RGB
        assert_eq!(&dibv5[124..128], &[3, 2, 1, 255]);
        assert_eq!(&dibv5[dibv5.len() - 4..], &[255, 255, 255, 255]);
    }
}
