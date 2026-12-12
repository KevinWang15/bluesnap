//! Live inputs read by the recording worker, never by the UI thread.

/// Pointer in physical pixels relative to the original display. Shortcut
/// labels are only requested when the user enables the on-video overlay.
#[derive(Default)]
pub struct Input {
    pub pointer: Option<(i32, i32)>,
    pub pressed: bool,
    pub shortcut: Option<String>,
}

/// Stereo interleaved signed 16-bit PCM. Construct, poll and drop on the same
/// worker thread (in particular, the same COM apartment on Windows).
pub trait Audio {
    fn sample_rate(&self) -> u32;
    fn drain(&mut self, samples: &mut Vec<i16>) -> anyhow::Result<()>;
}

// Only check letter keys while a shortcut modifier is held. Neither the
// screenshot overlay nor the recorder needs a global text/keyboard hook.
#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn shortcut(
    modifiers: &[(bool, &str)],
    letters: &[u16; 26],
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
        let index = letters.iter().position(|&code| down(code))?;
        char::from(b'A' + index as u8).to_string()
    };
    parts.push(&key);
    Some(parts.join(" + "))
}
