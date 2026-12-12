//! Global shortcut recording via GPUI's [`ShortcutRecorderState`] and
//! [`GlobalHotKey`], bridged to `global-hotkey` across Windows, macOS, and Linux.

use std::rc::Rc;

use anyhow::{Context as _, Result};
use global_hotkey::{GlobalHotKeyManager, hotkey::HotKey};
use gpui::components::{ShortcutRecorderEvent, ShortcutRecorderState};
use gpui::{App, AppContext, Context, Entity, GlobalHotKey, SharedString};

use super::{Draft, Settings};
use crate::{AppState, config::Config};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HotkeyTarget {
    Capture,
    Editor,
}

impl HotkeyTarget {
    fn config_spec(self, config: &Config) -> &str {
        match self {
            Self::Capture => &config.hotkey,
            Self::Editor => &config.editor_hotkey,
        }
    }

    fn other_name(self) -> &'static str {
        match self {
            Self::Capture => "new editor window shortcut",
            Self::Editor => "capture shortcut",
        }
    }
}

/// Active global shortcuts are paused while recording so pressing either
/// existing combination never triggers a capture or opens an editor window.
pub(super) struct Recording {
    target: HotkeyTarget,
    manager: Rc<GlobalHotKeyManager>,
    prev_capture: Option<HotKey>,
    prev_editor: Option<HotKey>,
}

impl Recording {
    pub(super) fn start(target: HotkeyTarget, state: &mut AppState) -> Result<Self> {
        let manager = state
            .hotkeys
            .clone()
            .context("Global shortcuts are unavailable.")?;
        let prev_capture = state.capture_hotkey;
        let prev_editor = state.editor_hotkey;
        if let Some(old) = prev_capture {
            manager
                .unregister(old)
                .context("Could not pause the capture shortcut")?;
        }
        if let Some(old) = prev_editor
            && let Err(e) = manager.unregister(old)
        {
            if let Some(cap) = prev_capture {
                let _ = manager.register(cap);
            }
            return Err(e).context("Could not pause the new editor window shortcut");
        }
        state.capture_hotkey = None;
        state.editor_hotkey = None;
        Ok(Self { target, manager, prev_capture, prev_editor })
    }

    pub(super) fn restore(self, state: &mut AppState) -> Result<()> {
        let mut first_err = None;
        if let Some(old) = self.prev_capture {
            match self.manager.register(old) {
                Ok(()) => state.capture_hotkey = Some(old),
                Err(e) => {
                    first_err.get_or_insert_with(|| {
                        anyhow::Error::from(e).context(format!("Could not restore {}", display_spec(&state.config.hotkey)))
                    });
                }
            }
        }
        if let Some(old) = self.prev_editor {
            match self.manager.register(old) {
                Ok(()) => state.editor_hotkey = Some(old),
                Err(e) => {
                    first_err.get_or_insert_with(|| {
                        anyhow::Error::from(e).context(format!("Could not restore {}", display_spec(&state.config.editor_hotkey)))
                    });
                }
            }
        }
        match first_err {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    pub(super) fn apply(&self, hotkey: Option<&GlobalHotKey>, state: &mut AppState) -> Result<()> {
        let other_prev = match self.target {
            HotkeyTarget::Capture => self.prev_editor,
            HotkeyTarget::Editor => self.prev_capture,
        };
        let (spec, new_key) = match hotkey {
            Some(hk) => {
                let spec = hk.to_spec();
                let key: HotKey = spec.parse().context("Unsupported shortcut")?;
                if other_prev.is_some_and(|other| other.id() == key.id()) {
                    anyhow::bail!(
                        "{} is already used by the {}.",
                        hk.display_platform(),
                        self.target.other_name()
                    );
                }
                if let Err(e) = self.manager.register(key) {
                    log::warn!("could not register {spec}: {e}");
                    anyhow::bail!(
                        "Could not register {}. It may already be in use.",
                        hk.display_platform()
                    );
                }
                (spec, Some(key))
            }
            None => {
                anyhow::ensure!(self.target == HotkeyTarget::Editor, "Capture shortcut cannot be empty");
                (String::new(), None)
            }
        };

        let mut config = state.config.clone();
        match self.target {
            HotkeyTarget::Capture => config.hotkey = spec,
            HotkeyTarget::Editor => config.editor_hotkey = spec,
        }
        if let Err(e) = config.save() {
            if let Some(key) = new_key {
                self.manager.unregister(key).with_context(|| {
                    format!("Could not release the new shortcut after saving failed: {e:#}")
                })?;
            }
            return Err(e.context("Could not save the shortcut"));
        }

        if let Some(other) = other_prev
            && let Err(e) = self.manager.register(other)
        {
            log::warn!("could not restore other global shortcut: {e}");
        }

        match self.target {
            HotkeyTarget::Capture => {
                state.capture_hotkey = new_key;
                state.editor_hotkey = other_prev;
                if let Some(tray) = &state.tray {
                    tray.show_hotkey(&display_spec(&config.hotkey));
                }
            }
            HotkeyTarget::Editor => {
                state.capture_hotkey = other_prev;
                state.editor_hotkey = new_key;
                if let Some(tray) = &state.tray {
                    tray.show_editor_hotkey(&display_spec(&config.editor_hotkey));
                }
            }
        }
        state.config = config;
        Ok(())
    }
}

/// The stored cross-platform spec calls the Command key "Super".
pub(crate) fn display_spec(spec: &str) -> String {
    display_for(spec, cfg!(target_os = "macos"))
}

fn display_for(spec: &str, macos: bool) -> String {
    GlobalHotKey::parse(spec).map_or_else(|_| spec.to_string(), |hk| hk.display_for_macos(macos))
}

pub(super) fn new_recorder(hotkey: &str, clearable: bool, cx: &mut App) -> Entity<ShortcutRecorderState> {
    let initial = (!hotkey.trim().is_empty())
        .then(|| GlobalHotKey::parse(hotkey).ok())
        .flatten();
    let fallback_placeholder = if initial.is_none() && !hotkey.trim().is_empty() {
        Some(SharedString::from(hotkey.to_string()))
    } else if clearable {
        Some(SharedString::from("Disabled"))
    } else {
        None
    };
    cx.new(|cx| {
        let mut state = ShortcutRecorderState::new(initial, cx)
            .clearable(clearable)
            .recording_prompt("Press the new shortcut…");
        if let Some(placeholder) = fallback_placeholder {
            state = state.placeholder(placeholder);
        }
        state
    })
}

impl Settings {
    fn recorder_for(&self, target: HotkeyTarget) -> Option<Entity<ShortcutRecorderState>> {
        match (&self.draft, target) {
            (Draft::General { recorder, .. }, HotkeyTarget::Capture) => Some(recorder.clone()),
            (Draft::General { editor_recorder, .. }, HotkeyTarget::Editor) => Some(editor_recorder.clone()),
            (Draft::Ai(_), _) => None,
        }
    }

    pub(super) fn cancel_recording(&mut self, cx: &mut Context<Self>) {
        if let Draft::General { recorder, editor_recorder, .. } = &self.draft {
            let (r1, r2) = (recorder.clone(), editor_recorder.clone());
            r1.update(cx, |r, cx| r.cancel_recording(cx));
            r2.update(cx, |r, cx| r.cancel_recording(cx));
        }
        let target = self.recording.as_ref().map(|r| r.target);
        let recorder = target.and_then(|t| self.recorder_for(t));
        self.restore_recording(recorder.as_ref(), cx);
    }

    fn restore_recording(
        &mut self,
        recorder: Option<&Entity<ShortcutRecorderState>>,
        cx: &mut Context<Self>,
    ) {
        if let Some(recording) = self.recording.take() {
            if let Err(e) = recording.restore(cx.global_mut::<AppState>())
                && let Some(recorder) = recorder
            {
                let msg: SharedString = format!("{e:#}").into();
                recorder.update(cx, |r, cx| r.set_error(Some(msg), cx));
            }
            cx.notify();
        }
    }

    pub(super) fn handle_recorder_event(
        &mut self,
        target: HotkeyTarget,
        recorder: Entity<ShortcutRecorderState>,
        event: &ShortcutRecorderEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            ShortcutRecorderEvent::StartRecording => {
                if let Some(active) = &self.recording {
                    if active.target == target {
                        return;
                    }
                    self.cancel_recording(cx);
                }
                match Recording::start(target, cx.global_mut::<AppState>()) {
                    Ok(recording) => {
                        self.recording = Some(recording);
                        cx.notify();
                    }
                    Err(e) => {
                        let msg: SharedString = format!("{e:#}").into();
                        recorder.update(cx, |r, cx| {
                            r.cancel_recording(cx);
                            r.set_error(Some(msg), cx);
                        });
                    }
                }
            }
            ShortcutRecorderEvent::CancelRecording => {
                if self.recording.as_ref().is_some_and(|r| r.target == target) {
                    self.restore_recording(Some(&recorder), cx);
                }
            }
            ShortcutRecorderEvent::Change(Some(next)) => {
                let Some(recording) = self.recording.take() else {
                    return;
                };
                if recording.target != target {
                    self.recording = Some(recording);
                    return;
                }
                self.apply_recording(target, &recorder, recording, Some(next), cx);
            }
            ShortcutRecorderEvent::Change(None) => {
                if target == HotkeyTarget::Editor {
                    // Clearing the clearable editor shortcut may happen directly via
                    // the clear button without entering StartRecording first.
                    let recording = match self.recording.take() {
                        Some(rec) if rec.target == target => Ok(rec),
                        Some(other) => {
                            let _ = other.restore(cx.global_mut::<AppState>());
                            Recording::start(target, cx.global_mut::<AppState>())
                        }
                        None => Recording::start(target, cx.global_mut::<AppState>()),
                    };
                    match recording {
                        Ok(rec) => self.apply_recording(target, &recorder, rec, None, cx),
                        Err(e) => {
                            let msg: SharedString = format!("{e:#}").into();
                            recorder.update(cx, |r, cx| r.set_error(Some(msg), cx));
                            cx.notify();
                        }
                    }
                } else {
                    self.restore_recording(Some(&recorder), cx);
                }
            }
        }
    }

    fn apply_recording(
        &mut self,
        target: HotkeyTarget,
        recorder: &Entity<ShortcutRecorderState>,
        recording: Recording,
        next: Option<&GlobalHotKey>,
        cx: &mut Context<Self>,
    ) {
        let state = cx.global_mut::<AppState>();
        if let Err(e) = recording.apply(next, state) {
            let message: SharedString = match recording.restore(state) {
                Ok(()) => format!("{e:#}"),
                Err(restore) => format!("{e:#}. {restore:#}"),
            }
            .into();
            let previous = GlobalHotKey::parse(target.config_spec(&state.config)).ok();
            recorder.update(cx, |r, cx| {
                r.set_shortcut(previous, cx);
                r.set_error(Some(message), cx);
            });
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use global_hotkey::hotkey::HotKey;
    use gpui::{GlobalHotKey, Keystroke};

    fn spec(s: &'static str) -> Option<String> {
        GlobalHotKey::from_keystroke(&Keystroke::parse(s).unwrap()).map(|hk| hk.to_spec())
    }

    #[test]
    fn key_presses_to_specs_compatible_with_global_hotkey() {
        for (input, expected) in [
            ("alt-space", "Alt+Space"),
            ("ctrl-alt-c", "Ctrl+Alt+C"),
            ("ctrl-alt-e", "Ctrl+Alt+E"),
            ("ctrl-shift-1", "Ctrl+Shift+1"),
            ("super-alt-up", "Alt+Super+ArrowUp"),
            ("ctrl-`", "Ctrl+Backquote"),
            ("f5", "F5"),
            ("ctrl-f12", "Ctrl+F12"),
        ] {
            let actual = spec(input).expect("valid chord");
            assert_eq!(actual, expected);
            assert!(
                actual.parse::<HotKey>().is_ok(),
                "global-hotkey should parse {actual}"
            );
        }
        // Plain keys would fire while typing.
        assert_eq!(spec("a"), None);
        assert_eq!(spec("f"), None);
        assert_eq!(spec("space"), None);
    }

    #[test]
    fn mac_shortcut_labels_translate_saved_and_default_modifiers() {
        for spec in ["Ctrl+Super+A", "Ctrl+Cmd+A", "Control+Command+A"] {
            assert_eq!(super::display_for(spec, true), "⌃⌘A");
        }
        assert_eq!(super::display_for("Alt+Super+E", true), "⌥⌘E");
        assert_eq!(super::display_for("", true), "");
    }

    #[test]
    fn default_hotkeys_parse_in_gpui() {
        for default in ["Ctrl+Alt+A", "Ctrl+Cmd+A", "Ctrl+Alt+E", "Ctrl+Cmd+E"] {
            let parsed = GlobalHotKey::parse(default).expect("default hotkey parses");
            assert!(parsed.to_spec().parse::<HotKey>().is_ok());
        }
    }
}
