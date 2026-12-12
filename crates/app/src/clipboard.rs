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
                write_formats(clipboard, pixels, encoded, text)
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

#[cfg(not(windows))]
fn write_formats(clipboard: &ClipboardContext, pixels: Pixmap, encoded: Option<Vec<u8>>, text: Option<String>) -> Result<()> {
    use clipboard_rs::ClipboardContent;
    let png_format = if cfg!(target_os = "macos") { "public.png" } else { "image/png" };
    let mut formats = vec![ClipboardContent::Other(png_format.into(), pixels.encode_png()?)];
    if let Some(bytes) = encoded {
        formats.push(ClipboardContent::Other(ELEMENT_FORMAT.into(), bytes));
    }
    if let Some(text) = text {
        formats.push(ClipboardContent::Text(text));
    }
    clipboard.set(formats).map_err(anyhow::Error::from_boxed)
}

#[cfg(any(windows, test))]
fn write_bottom_up_bgra(out: &mut Vec<u8>, pixels: &Pixmap) {
    let bgra = bluesnap_core::render::to_bgra_straight(pixels);
    let stride = pixels.width() as usize * 4;
    for row in bgra.chunks_exact(stride).rev() {
        out.extend_from_slice(row);
    }
}

/// Encodes `pixels` as a standard 40-byte `BITMAPINFOHEADER` (`CF_DIB`) with
/// `biCompression = BI_RGB (0)` and bottom-up 32-bit BGRA rows.
///
/// Using `BI_RGB` with a 40-byte header avoids the Windows `CF_DIB` bug where
/// `BITMAPV4HEADER` + `BI_BITFIELDS` causes readers and the OS clipboard
/// synthesizer to skip an extra 12 bytes (3 pixels), shifting the image left
/// by 3 columns and wrapping the left edge onto the right border.
#[cfg(any(windows, test))]
fn encode_dib(pixels: &Pixmap) -> Vec<u8> {
    const HEADER_SIZE: u32 = 40;
    const BI_RGB: u32 = 0;
    let (w, h) = (pixels.width(), pixels.height());
    let image_size = w * h * 4;
    let mut out = Vec::with_capacity(HEADER_SIZE as usize + image_size as usize);
    out.extend_from_slice(&HEADER_SIZE.to_le_bytes());
    out.extend_from_slice(&(w as i32).to_le_bytes());
    out.extend_from_slice(&(h as i32).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
    out.extend_from_slice(&32u16.to_le_bytes()); // biBitCount
    out.extend_from_slice(&BI_RGB.to_le_bytes());
    out.extend_from_slice(&image_size.to_le_bytes());
    out.extend_from_slice(&[0u8; 16]); // biXPelsPerMeter, biYPelsPerMeter, biClrUsed, biClrImportant
    debug_assert_eq!(out.len(), HEADER_SIZE as usize);
    write_bottom_up_bgra(&mut out, pixels);
    out
}

/// Encodes `pixels` as a 124-byte `BITMAPV5HEADER` (`CF_DIBV5`) with
/// `bV5Compression = BI_RGB (0)` and bottom-up 32-bit BGRA rows so alpha-aware
/// Windows readers get straight BGRA without triggering `BI_BITFIELDS` 12-byte
/// offset bugs in legacy consumers or Windows's `CF_DIB` synthesizer.
#[cfg(any(windows, test))]
fn encode_dibv5(pixels: &Pixmap) -> Vec<u8> {
    const HEADER_SIZE: u32 = 124;
    const BI_RGB: u32 = 0;
    const LCS_SRGB: u32 = 0x7352_4742;
    const LCS_GM_IMAGES: u32 = 4;
    let (w, h) = (pixels.width(), pixels.height());
    let image_size = w * h * 4;
    let mut out = Vec::with_capacity(HEADER_SIZE as usize + image_size as usize);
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
    write_bottom_up_bgra(&mut out, pixels);
    out
}

#[cfg(windows)]
pub(crate) fn write_windows_image(pixels: &Pixmap, encoded: Option<&[u8]>, text: Option<&str>) -> Result<()> {
    use clipboard_win::{
        formats::{CF_DIB, CF_DIBV5},
        options::NoClear,
        raw,
    };
    let png = pixels.encode_png()?;
    let dibv5 = encode_dibv5(pixels);
    let dib = encode_dib(pixels);
    let png_format = clipboard_win::register_format("PNG").context("Could not register PNG clipboard format")?;
    let element_format = encoded
        .is_some()
        .then(|| clipboard_win::register_format(ELEMENT_FORMAT).context("Could not register element clipboard format"))
        .transpose()?;
    let _open = clipboard_win::Clipboard::new_attempts(10)?;
    raw::empty()?;
    raw::set_without_clear(png_format.get(), &png)?;
    raw::set_without_clear(CF_DIBV5, &dibv5)?;
    raw::set_without_clear(CF_DIB, &dib)?;
    if let (Some(fmt), Some(bytes)) = (element_format, encoded) {
        raw::set_without_clear(fmt.get(), bytes)?;
    }
    if let Some(text) = text {
        raw::set_string_with(text, NoClear)?;
    }
    Ok(())
}

#[cfg(windows)]
fn write_formats(_: &ClipboardContext, pixels: Pixmap, encoded: Option<Vec<u8>>, text: Option<String>) -> Result<()> {
    write_windows_image(&pixels, encoded.as_deref(), text.as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_dib_and_dibv5_use_bi_rgb_and_preserve_edge_columns_without_shift() {
        // 5x2 image: leftmost 3 cols dark (15, 16, 21), rightmost 2 cols white (255, 255, 255),
        // with distinct top/bottom rows to verify bottom-up ordering too.
        let mut rgba = Vec::new();
        let top = [[15, 16, 21, 255], [15, 16, 21, 255], [15, 16, 21, 255], [255, 255, 255, 255], [255, 255, 255, 255]];
        let bot = [[1, 2, 3, 255], [4, 5, 6, 255], [7, 8, 9, 255], [200, 210, 220, 255], [250, 251, 252, 255]];
        for px in top.into_iter().chain(bot) {
            rgba.extend_from_slice(&px);
        }
        let pixmap = pixmap_from_straight_rgba(5, 2, rgba).unwrap();

        let dib = encode_dib(&pixmap);
        assert_eq!(dib.len(), 40 + 5 * 2 * 4);
        assert_eq!(u32::from_le_bytes(dib[0..4].try_into().unwrap()), 40);
        assert_eq!(u32::from_le_bytes(dib[16..20].try_into().unwrap()), 0); // BI_RGB, never BI_BITFIELDS
        // Bottom row starts right at offset 40, pixel 0 is [B, G, R, A] = [3, 2, 1, 255].
        assert_eq!(&dib[40..44], &[3, 2, 1, 255]);
        // Top row rightmost pixel (x=4, y=0) sits at the very end and stays pure white (no wrap from x=0..3).
        assert_eq!(&dib[dib.len() - 4..], &[255, 255, 255, 255]);

        let dibv5 = encode_dibv5(&pixmap);
        assert_eq!(dibv5.len(), 124 + 5 * 2 * 4);
        assert_eq!(u32::from_le_bytes(dibv5[0..4].try_into().unwrap()), 124);
        assert_eq!(u32::from_le_bytes(dibv5[16..20].try_into().unwrap()), 0); // BI_RGB
        assert_eq!(&dibv5[124..128], &[3, 2, 1, 255]);
        assert_eq!(&dibv5[dibv5.len() - 4..], &[255, 255, 255, 255]);
    }
}
