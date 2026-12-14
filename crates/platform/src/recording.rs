//! Recording file types and live inputs.

use crate::{CapturedWindow, DisplayInfo, Image, PixelRect, Platform, WindowRef};
use anyhow::{Result, ensure};

/// A selection can be restarted. Native capture resources belong to a single
/// take and are only created after the selection overlay has gone away.
#[derive(Clone)]
pub struct Target {
    pub display: DisplayInfo,
    pub screen: (i32, i32),
    pub rect: PixelRect,
    pub window: Option<CapturedWindow>,
    #[cfg(target_os = "macos")]
    excluded: Vec<u32>,
}

impl Target {
    pub fn new(display: DisplayInfo, screen: (i32, i32), rect: PixelRect, window: Option<CapturedWindow>) -> Self {
        Self {
            display,
            screen,
            rect,
            window,
            #[cfg(target_os = "macos")]
            excluded: Vec::new(),
        }
    }

    /// Resolve helper IDs on the UI thread. ScreenCaptureKit needs an explicit
    /// exclusion list. Other platforms handle this during window placement.
    pub fn exclude_helper(&mut self, _window: WindowRef) -> Result<()> {
        #[cfg(target_os = "macos")]
        self.excluded.push(crate::macos::recording_window_id(_window)?);
        Ok(())
    }

    pub fn open(&self, _fps: u32) -> Result<Screen<'_>> {
        let (width, height) = (self.rect.width, self.rect.height);
        ensure!(width > 0 && height > 0, "Empty recording area");
        let image = Image { width: width as u32, height: height as u32, bgrx: Vec::new() };
        Ok(Screen {
            target: self,
            image,
            #[cfg(target_os = "macos")]
            stream: crate::macos::live::Stream::open(self, &self.excluded, _fps)?,
        })
    }
}

pub struct Screen<'a> {
    target: &'a Target,
    image: Image,
    #[cfg(target_os = "macos")]
    stream: Option<crate::macos::live::Stream>,
}

impl Screen<'_> {
    /// The caller can composite effects in place. The next read replaces
    /// every pixel, even when the desktop itself hasn't changed.
    pub fn frame(&mut self) -> Result<(&mut Image, PixelRect)> {
        let target = self.target;
        #[cfg(target_os = "macos")]
        if let Some(stream) = &mut self.stream {
            let rect = stream.read(target, &mut self.image)?;
            return Ok((&mut self.image, rect));
        }
        // One-shot backends allocate their own frame. Release the previous
        // allocation first, especially for high-resolution displays.
        self.image.bgrx = Vec::new();
        let platform = crate::native();
        let (image, rect) = if let Some(window) = target.window {
            platform.record_window(&target.display, window)?
        } else {
            (platform.capture_region(&target.display, target.rect)?, target.rect)
        };
        self.image = image;
        Ok((&mut self.image, rect))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Format {
    Mp4,
    Gif,
}

impl Format {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Mp4 => "mp4",
            Self::Gif => "gif",
        }
    }

    /// Windows can leave the suggested .mp4 extension after the user selects
    /// GIF. An explicit .gif name also works with the default filter.
    #[cfg(any(windows, target_os = "macos", test))]
    pub(crate) fn from_dialog(path: &std::path::Path, gif_selected: bool) -> Self {
        if gif_selected { Self::Gif } else { Self::from_path(path).unwrap_or(Self::Mp4) }
    }

    pub fn from_path(path: &std::path::Path) -> Option<Self> {
        let ext = path.extension()?;
        [Self::Mp4, Self::Gif].into_iter().find(|f| ext.eq_ignore_ascii_case(f.extension()))
    }
}

/// Pointer in physical pixels relative to the original display.
#[derive(Default)]
pub struct Input {
    pub pointer: Option<(i32, i32)>,
    pub pressed: bool,
}

/// The OS version can be checked without prompting for screen access or
/// opening an audio device while the selection overlay is visible.
pub fn computer_audio_supported() -> bool {
    #[cfg(target_os = "macos")]
    {
        objc2::available!(macos = 13.0)
    }
    #[cfg(not(target_os = "macos"))]
    true
}

/// Stereo interleaved signed 16-bit PCM. Construct, poll and drop on the same
/// worker thread (in particular, the same COM apartment on Windows).
pub trait Audio {
    fn sample_rate(&self) -> u32;

    /// Continuous devices deliver silence as PCM. Some loopback APIs omit
    /// silent packets altogether, so only those inputs need gap detection.
    fn skips_silence(&self) -> bool {
        false
    }

    /// The first call primes the input just before the recording clock starts.
    /// The caller discards that batch, including any buffered setup audio.
    fn drain(&mut self, samples: &mut Vec<i16>) -> anyhow::Result<()>;
}

// Only check letter and number keys while a shortcut modifier is held. Neither the
// screenshot overlay nor the recorder needs a global text/keyboard hook.
pub(crate) fn shortcut(
    modifiers: &[(bool, &str)],
    letters: &[u16; 26],
    digits: &[u16; 10],
    navigation: &[(u16, &str)],
    down: impl Fn(u16) -> bool,
) -> Option<String> {
    let mut parts = modifiers.iter().filter_map(|(pressed, name)| pressed.then_some(*name)).collect::<Vec<_>>();
    let key = if let Some((_, label)) = navigation.iter().find(|(code, _)| down(*code)) {
        label.to_string()
    } else {
        if !parts.iter().any(|m| *m != "Shift") {
            return None;
        }
        if let Some(index) = letters.iter().position(|&code| down(code)) {
            char::from(b'A' + index as u8).to_string()
        } else {
            digits.iter().position(|&code| down(code))?.to_string()
        }
    };
    parts.push(&key);
    Some(parts.join(" + "))
}

#[cfg(test)]
mod tests {
    use super::{Format, shortcut};

    #[test]
    fn native_save_dialog_honors_filter_and_typed_gif_extension() {
        let format = |path: &str, gif| Format::from_dialog(std::path::Path::new(path), gif);
        assert_eq!(format("take", false), Format::Mp4);
        assert_eq!(format("take", true), Format::Gif);
        assert_eq!(format("take.mp4", true), Format::Gif);
        assert_eq!(format("take.GIF", false), Format::Gif);
    }

    #[test]
    fn shortcut_overlay_excludes_ordinary_typing() {
        let label = |ctrl, shift, code| {
            shortcut(
                &[(ctrl, "Ctrl"), (shift, "Shift")],
                &std::array::from_fn(|i| 65 + i as u16),
                &std::array::from_fn(|i| 48 + i as u16),
                &[(13, "Enter")],
                |key| key == code,
            )
        };
        assert_eq!(label(false, false, 67), None);
        assert_eq!(label(false, true, 67), None);
        assert_eq!(label(false, false, 52), None);
        assert_eq!(label(true, false, 67).as_deref(), Some("Ctrl + C"));
        assert_eq!(label(true, true, 52).as_deref(), Some("Ctrl + Shift + 4"));
        assert_eq!(label(false, false, 13).as_deref(), Some("Enter"));
    }
}
