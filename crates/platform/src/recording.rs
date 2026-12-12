//! Recording file types and live inputs.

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

/// Stereo interleaved signed 16-bit PCM. Construct, poll and drop on the same
/// worker thread (in particular, the same COM apartment on Windows).
pub trait Audio {
    fn sample_rate(&self) -> u32;
    fn drain(&mut self, samples: &mut Vec<i16>) -> anyhow::Result<()>;
}

// Only check letter and number keys while a shortcut modifier is held. Neither the
// screenshot overlay nor the recorder needs a global text/keyboard hook.
#[cfg(any(windows, target_os = "macos", test))]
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
