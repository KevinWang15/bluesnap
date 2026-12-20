//! Recorder preferences live beside the general config. A change to the
//! recording toolbar never rewrites a user's hand-edited settings file.
use std::path::{Path, PathBuf};

use anyhow::Result;

use super::{AudioSource, Options, Recorder};

fn path() -> Option<PathBuf> {
    if crate::demo::enabled() {
        return None;
    }
    Some(crate::config::Config::path()?.with_file_name("recording.toml"))
}

impl Recorder {
    pub(crate) fn load() -> Self {
        let options = path().as_deref().map(Options::read).unwrap_or_default();
        Self { options, ..Self::default() }
    }

    // Only suppress unavailable controls for this session. For example, a
    // Wayland session should leave the user's X11 shortcut preference intact.
    pub(super) fn options(&self) -> Options {
        let mut o = self.options;
        if !bluesnap_platform::recording::computer_audio_supported() {
            o.audio[AudioSource::Computer as usize] = false;
        }
        if bluesnap_platform::wayland() {
            o.shortcuts = false;
        }
        o
    }

    pub(super) fn change(&mut self, edit: impl FnOnce(&mut Options)) {
        let old = self.options;
        edit(&mut self.options);
        if self.options != old
            && let Some(path) = path()
            && let Err(e) = self.options.write(&path)
        {
            log::warn!("Could not save recording preferences to {}: {e}", path.display());
        }
    }
}

impl Options {
    fn read(path: &Path) -> Self {
        let raw = match std::fs::read_to_string(path) {
            Ok(s) => s,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Self::default(),
            Err(e) => {
                log::warn!("Could not read recording preferences: {e}");
                return Self::default();
            }
        };
        let Ok(mut o) = toml::from_str::<Self>(&raw) else {
            log::warn!("Invalid recording preferences in {}", path.display());
            return Self::default();
        };
        // Only use sizes and times offered by the toolbar. A malformed value
        // must never lead to a huge allocation or an out-of-bounds overlay.
        let defaults = Self::default();
        o.scale = defaults.scale;
        if ![0, 3, 5, 10].contains(&o.countdown) {
            o.countdown = defaults.countdown;
        }
        if ![16, 24, 36].contains(&o.camera_percent) {
            o.camera_percent = defaults.camera_percent;
        }
        if ![18., 24., 34.].contains(&o.key_size) {
            o.key_size = defaults.key_size;
        }
        if ![16., 24., 36.].contains(&o.click_size) {
            o.click_size = defaults.click_size;
        }
        o
    }

    fn write(&self, path: &Path) -> Result<()> {
        bluesnap_core::atomic_file::write(path, toml::to_string(self)?.as_bytes())?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recording::{CameraShape, Click, Cursor, Position, Zoom};

    #[test]
    fn all_toolbar_choices_survive_restart_but_display_scale_does_not() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("recording.toml");
        assert_eq!(Options::read(&path), Options::default());
        let chosen = Options {
            countdown: 10,
            audio: [true, true],
            cursor: Cursor::Large,
            smooth: true,
            zoom: Zoom::Close,
            click: Click::Filled,
            click_color: 0xff405c,
            click_size: 36.,
            animate: false,
            shortcuts: true,
            light_keys: true,
            key_position: Position::TopRight,
            key_size: 34.,
            camera: CameraShape::Square,
            camera_position: Position::TopLeft,
            camera_percent: 36,
            scale: 2.,
            top: true,
            hide_desktop: true,
        };
        chosen.write(&path)?;
        assert_eq!(Options::read(&path), Options { scale: 1., ..chosen });
        let off = Options { camera: CameraShape::Off, audio: [false, true], shortcuts: false, ..chosen };
        off.write(&path)?;
        assert_eq!(Options::read(&path), Options { scale: 1., ..off });
        Ok(())
    }

    #[test]
    fn missing_or_invalid_settings_never_enable_inputs_or_unsafe_sizes() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("recording.toml");
        std::fs::write(&path, "camera_percent = 99999\ncountdown = 4294967295\nkey_size = nan\nclick_size = -1.0\n")?;
        assert_eq!(Options::read(&path), Options::default());
        std::fs::write(&path, "camera = 'bad'\naudio = [true, true]")?;
        assert_eq!(Options::read(&path), Options::default());
        Ok(())
    }
}
