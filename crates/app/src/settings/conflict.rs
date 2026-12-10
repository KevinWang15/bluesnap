//! Friendly themed startup dialogs for shortcut conflicts (allowing the user
//! to record or pick a new capture shortcut right away and proceed) and
//! general error notices.

use global_hotkey::hotkey::HotKey;
use gpui::components::*;
use gpui::prelude::*;
use gpui::{
    App, Bounds, Context, Entity, FocusHandle, Focusable, GlobalHotKey, Hsla, KeyDownEvent, SharedString,
    TitlebarOptions, Window, WindowBounds, WindowOptions, div, px, rgba, size, svg,
};

use super::shortcut::{self, HotkeyTarget, Recording};
use super::{Page, init_theme};
use crate::AppState;

/// Startup global shortcut issue surfaced cleanly after `AppState` and
/// `gpui::components` are initialized.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HotkeyIssue {
    /// The OS global hotkey service itself could not be initialized.
    ManagerUnavailable,
    /// The configured capture shortcut string failed to parse.
    Invalid { spec: String },
    /// Another app (or another running copy of BlueSnap) already holds the shortcut.
    AlreadyInUse { spec: String, editor_also_failed: bool },
}

/// Curated fallback shortcuts offered as one-click alternatives when the
/// configured shortcut is already taken.
#[cfg(target_os = "macos")]
const SUGGESTED_SPECS: [&str; 4] = ["Shift+Cmd+A", "Alt+Cmd+S", "Shift+Alt+A", "Ctrl+Shift+A"];
#[cfg(not(target_os = "macos"))]
const SUGGESTED_SPECS: [&str; 4] = ["Ctrl+Shift+A", "Ctrl+Alt+S", "Alt+Shift+A", "Ctrl+Alt+Z"];

fn suggestions_excluding(current_spec: &str) -> Vec<(&'static str, String)> {
    let cur = GlobalHotKey::parse(current_spec).ok().map(|hk| hk.to_spec());
    SUGGESTED_SPECS
        .into_iter()
        .filter(|&spec| cur.as_deref() != Some(spec) && !current_spec.eq_ignore_ascii_case(spec))
        .take(3)
        .map(|spec| (spec, shortcut::display_spec(spec)))
        .collect()
}

pub fn open_hotkey_conflict(issue: HotkeyIssue, cx: &mut App) {
    if matches!(issue, HotkeyIssue::ManagerUnavailable) {
        return show_error_dialog(
            "Global shortcuts unavailable",
            "BlueSnap could not connect to the system shortcut service. You can still take screenshots from the tray icon or menu bar.".into(),
            cx,
        );
    }

    if let Some(handle) = cx.global::<AppState>().hotkey_conflict_window
        && handle.update(cx, |_, window, _| window.activate_window()).is_ok()
    {
        cx.activate(true);
        return;
    }

    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size(px(490.), px(376.)), cx))),
        titlebar: Some(TitlebarOptions {
            title: Some("BlueSnap · Shortcut Setup".into()),
            ..Default::default()
        }),
        focus: true,
        show: true,
        is_resizable: false,
        window_min_size: Some(size(px(440.), px(310.))),
        ..Default::default()
    };
    match cx.open_window(options, |window, cx| cx.new(|cx| HotkeyConflictDialog::new(issue, window, cx))) {
        Ok(handle) => {
            cx.global_mut::<AppState>().hotkey_conflict_window = Some(handle.into());
            cx.activate(true);
        }
        Err(e) => log::error!("could not open shortcut conflict dialog: {e:#}"),
    }
}

pub fn close_hotkey_conflict(cx: &mut App) {
    if let Some(handle) = cx.global_mut::<AppState>().hotkey_conflict_window.take() {
        handle.update(cx, |_, window, _| window.remove_window()).ok();
    }
}

struct HotkeyConflictDialog {
    issue: HotkeyIssue,
    original_spec: String,
    recorder: Entity<ShortcutRecorderState>,
    recording: Option<Recording>,
    focus: FocusHandle,
    /// Friendly platform display string of the newly registered (or retried)
    /// capture shortcut once the conflict has been resolved.
    resolved: Option<SharedString>,
    /// Inline error message when a newly chosen or retried shortcut also fails.
    error: Option<SharedString>,
}

impl HotkeyConflictDialog {
    fn new(issue: HotkeyIssue, window: &mut Window, cx: &mut Context<Self>) -> Self {
        init_theme(window, cx);
        let original_spec = match &issue {
            HotkeyIssue::Invalid { spec } | HotkeyIssue::AlreadyInUse { spec, .. } => spec.clone(),
            HotkeyIssue::ManagerUnavailable => String::new(),
        };
        // Start with the current shortcut shown if parseable, or a clean prompt if invalid.
        let initial_for_recorder = match &issue {
            HotkeyIssue::AlreadyInUse { spec, .. } => spec.as_str(),
            HotkeyIssue::Invalid { .. } | HotkeyIssue::ManagerUnavailable => "",
        };
        let recorder = shortcut::new_recorder(initial_for_recorder, false, cx);
        if matches!(issue, HotkeyIssue::Invalid { .. }) {
            recorder.update(cx, |r, cx| {
                r.set_shortcut(None, cx);
            });
        }
        window.focus(&recorder.read(cx).focus_handle(cx), cx);
        cx.subscribe(&recorder, Self::on_recorder_event).detach();
        cx.observe_window_activation(window, |this, window, cx| {
            if !window.is_window_active() {
                this.cancel_recording(cx);
            }
        })
        .detach();
        cx.on_release(|this, cx| {
            if cx.try_global::<AppState>().is_none() {
                return;
            }
            let state = cx.global_mut::<AppState>();
            if let Some(recording) = this.recording.take() {
                let _ = recording.restore(state);
            }
            state.hotkey_conflict_window = None;
        })
        .detach();

        Self {
            issue,
            original_spec,
            recorder,
            recording: None,
            focus: cx.focus_handle(),
            resolved: None,
            error: None,
        }
    }

    fn cancel_recording(&mut self, cx: &mut Context<Self>) {
        self.recorder.update(cx, |r, cx| r.cancel_recording(cx));
        if let Some(recording) = self.recording.take() {
            let _ = recording.restore(cx.global_mut::<AppState>());
            cx.notify();
        }
    }

    fn on_recorder_event(
        &mut self,
        recorder: Entity<ShortcutRecorderState>,
        event: &ShortcutRecorderEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            ShortcutRecorderEvent::StartRecording => {
                if self.recording.is_some() {
                    return;
                }
                self.error = None;
                match Recording::start(HotkeyTarget::Capture, cx.global_mut::<AppState>()) {
                    Ok(recording) => {
                        self.recording = Some(recording);
                        cx.notify();
                    }
                    Err(e) => {
                        let msg: SharedString = format!("{e:#}").into();
                        self.error = Some(msg);
                        recorder.update(cx, |r, cx| {
                            r.cancel_recording(cx);
                            r.set_error(None, cx);
                        });
                        cx.notify();
                    }
                }
            }
            ShortcutRecorderEvent::CancelRecording => {
                if let Some(recording) = self.recording.take() {
                    let _ = recording.restore(cx.global_mut::<AppState>());
                    cx.notify();
                }
            }
            ShortcutRecorderEvent::Change(Some(next)) => {
                let Some(recording) = self.recording.take() else {
                    return;
                };
                self.commit_shortcut(recording, next, cx);
            }
            ShortcutRecorderEvent::Change(None) => {
                if let Some(recording) = self.recording.take() {
                    let _ = recording.restore(cx.global_mut::<AppState>());
                    cx.notify();
                }
            }
        }
    }

    fn commit_shortcut(&mut self, recording: Recording, next: &GlobalHotKey, cx: &mut Context<Self>) {
        let state = cx.global_mut::<AppState>();
        match recording.apply(Some(next), state) {
            Ok(()) => {
                let display: SharedString = next.display_platform().into();
                log::info!("resolved capture shortcut conflict: now using {}", next.to_spec());
                self.resolved = Some(display);
                self.error = None;
                self.recorder.update(cx, |r, cx| {
                    r.set_shortcut(Some(next.clone()), cx);
                    r.set_error(None, cx);
                });
            }
            Err(e) => {
                let _ = recording.restore(state);
                let msg: SharedString = format!("{e:#}").into();
                let current = GlobalHotKey::parse(&state.config.hotkey).ok();
                self.error = Some(msg);
                self.recorder.update(cx, |r, cx| {
                    r.set_shortcut(current, cx);
                    r.set_error(None, cx);
                });
            }
        }
        cx.notify();
    }

    fn apply_suggested(&mut self, spec: &'static str, cx: &mut Context<Self>) {
        self.cancel_recording(cx);
        let Ok(hk) = GlobalHotKey::parse(spec) else {
            return;
        };
        match Recording::start(HotkeyTarget::Capture, cx.global_mut::<AppState>()) {
            Ok(recording) => self.commit_shortcut(recording, &hk, cx),
            Err(e) => {
                self.error = Some(format!("{e:#}").into());
                cx.notify();
            }
        }
    }

    fn retry_original(&mut self, cx: &mut Context<Self>) {
        self.cancel_recording(cx);
        let spec = self.original_spec.clone();
        let display = shortcut::display_spec(&spec);
        let Ok(key) = spec.parse::<HotKey>() else {
            self.error = Some(format!("{display} isn't a valid global shortcut. Record a new one above.").into());
            return cx.notify();
        };
        let state = cx.global_mut::<AppState>();
        let Some(manager) = state.hotkeys.clone() else {
            self.error = Some("Global shortcuts are unavailable on this system.".into());
            return cx.notify();
        };
        if let Err(e) = manager.register(key) {
            log::warn!("retry failed for {spec}: {e}");
            self.error = Some(
                format!("{display} is still in use. Close the conflicting app and retry, or pick a different shortcut above.")
                    .into(),
            );
            return cx.notify();
        }
        state.capture_hotkey = Some(key);
        if state.config.hotkey != spec {
            state.config.hotkey = spec.clone();
            let _ = state.config.save();
        }
        if let Some(tray) = &state.tray {
            tray.show_hotkey(&state.config.hotkey);
        }
        // If the new-editor shortcut also failed at startup (e.g. another BlueSnap
        // instance was running and has now exited), try claiming it too.
        if state.editor_hotkey.is_none()
            && !state.config.editor_hotkey.trim().is_empty()
            && let Ok(ed_key) = state.config.editor_hotkey.parse::<HotKey>()
            && manager.register(ed_key).is_ok()
        {
            state.editor_hotkey = Some(ed_key);
        }
        let parsed = GlobalHotKey::parse(&spec).ok();
        self.recorder.update(cx, |r, cx| {
            r.set_shortcut(parsed, cx);
            r.set_error(None, cx);
        });
        self.resolved = Some(display.into());
        self.error = None;
        log::info!("retry succeeded: capture shortcut {spec} is now active");
        cx.notify();
    }

    fn open_all_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel_recording(cx);
        cx.defer_in(window, |_, window, cx| {
            window.remove_window();
            super::open(Page::General, false, cx);
        });
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel_recording(cx);
        cx.defer_in(window, |_, window, _| window.remove_window());
    }

    fn key_down(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.recording.is_some() {
            return;
        }
        let key = ev.keystroke.key.to_ascii_lowercase();
        if key == "escape" || (key == "enter" && self.resolved.is_some()) {
            cx.stop_propagation();
            self.close(window, cx);
        }
    }
}

impl Render for HotkeyConflictDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let orig_display = shortcut::display_spec(&self.original_spec);
        let is_resolved = self.resolved.is_some();

        let (badge_bg, badge_icon, badge_color): (Hsla, &'static str, Hsla) = if is_resolved {
            (rgba(0x16A3_4A24).into(), "icons/done.svg", theme.success)
        } else {
            (rgba(0xF59E_0B26).into(), "icons/warning.svg", gpui::rgb(0xD97706).into())
        };

        let title: SharedString = if is_resolved {
            "Capture shortcut ready".into()
        } else {
            match &self.issue {
                HotkeyIssue::Invalid { .. } => "Invalid capture shortcut".into(),
                HotkeyIssue::AlreadyInUse { .. } => "Shortcut already in use".into(),
                HotkeyIssue::ManagerUnavailable => "Global shortcuts unavailable".into(),
            }
        };

        let subtitle: SharedString = if let Some(active) = &self.resolved {
            format!("{active} is saved and active. Press it anytime to take a screenshot.").into()
        } else {
            match &self.issue {
                HotkeyIssue::Invalid { spec } => {
                    format!("\"{spec}\" isn't a valid shortcut. Record a new capture shortcut below to continue.").into()
                }
                HotkeyIssue::AlreadyInUse { editor_also_failed: true, .. } => format!(
                    "{orig_display} is already taken by another app — or another copy of BlueSnap is already running. Pick a new shortcut below, or close the other app and retry."
                )
                .into(),
                HotkeyIssue::AlreadyInUse { editor_also_failed: false, .. } => format!(
                    "{orig_display} is already used by another app. Record a different shortcut below to start capturing right away."
                )
                .into(),
                HotkeyIssue::ManagerUnavailable => "Global shortcuts are unavailable on this system.".into(),
            }
        };

        let suggestions = suggestions_excluding(&self.original_spec);
        let show_retry = !is_resolved && matches!(self.issue, HotkeyIssue::AlreadyInUse { .. });

        let mut suggestions_row = div()
            .flex()
            .flex_row()
            .items_center()
            .flex_wrap()
            .gap(px(6.))
            .child(div().text_xs().text_color(theme.muted_foreground).child("Quick pick:"));
        for (i, (spec, label)) in suggestions.into_iter().enumerate() {
            suggestions_row = suggestions_row.child(
                button(("suggest", i))
                    .outline()
                    .size(ComponentSize::Xs)
                    .label(label)
                    .on_click(cx.listener(move |this, _, _, cx| this.apply_suggested(spec, cx))),
            );
        }

        let header = div()
            .flex()
            .flex_row()
            .items_start()
            .gap(px(14.))
            .child(
                div()
                    .flex_none()
                    .size(px(38.))
                    .mt(px(2.))
                    .rounded(px(10.))
                    .bg(badge_bg)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(svg().path(badge_icon).size(px(20.)).text_color(badge_color)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(div().text_base().font_weight(gpui::FontWeight::SEMIBOLD).child(title))
                    .child(div().text_sm().text_color(theme.muted_foreground).child(subtitle)),
            );

        let recorder_card = card()
            .p(px(14.))
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(12.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(div().text_sm().font_weight(gpui::FontWeight::MEDIUM).child("Capture shortcut"))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child("Click and press keys · Esc cancels"),
                            ),
                    )
                    .child(shortcut_recorder(&self.recorder).w(px(210.))),
            )
            .child(suggestions_row);

        let status_line: Option<gpui::AnyElement> = if let Some(err) = &self.error {
            Some(
                div()
                    .text_xs()
                    .text_color(theme.destructive)
                    .child(err.clone())
                    .into_any_element(),
            )
        } else {
            self.resolved.as_ref().map(|active| {
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.))
                    .text_xs()
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(theme.success)
                    .child(svg().path("icons/done.svg").size(px(14.)).text_color(theme.success))
                    .child(format!("Saved and active: {active}"))
                    .into_any_element()
            })
        };

        let mut footer = div()
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(10.))
            .px(px(18.))
            .py(px(12.))
            .bg(theme.surface)
            .border_t_1()
            .border_color(theme.border)
            .child(
                button("all-settings")
                    .ghost()
                    .size(ComponentSize::Sm)
                    .label("All Settings…")
                    .on_click(cx.listener(|this, _, w, cx| this.open_all_settings(w, cx))),
            );

        let mut actions = div().flex().flex_row().items_center().gap(px(8.));
        if is_resolved {
            actions = actions.child(
                button("done")
                    .primary()
                    .label("Done")
                    .on_click(cx.listener(|this, _, w, cx| this.close(w, cx))),
            );
        } else {
            actions = actions.child(
                button("later")
                    .outline()
                    .label("Continue anyway")
                    .on_click(cx.listener(|this, _, w, cx| this.close(w, cx))),
            );
            if show_retry {
                actions = actions.child(
                    button("retry")
                        .primary()
                        .label("Retry")
                        .on_click(cx.listener(|this, _, _, cx| this.retry_original(cx))),
                );
            }
        }
        footer = footer.child(actions);

        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.background)
            .text_color(theme.foreground)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .p(px(20.))
                    .flex()
                    .flex_col()
                    .gap(px(14.))
                    .child(header)
                    .child(recorder_card)
                    .children(status_line),
            )
            .child(footer)
    }
}

/// Sleek themed error notice window (used for file-open errors, unavailable
/// OS services, etc.) replacing raw unstyled text boxes.
pub fn show_error_dialog(title: &str, message: String, cx: &mut App) {
    let title_str: SharedString = title.to_string().into();
    let msg_str: SharedString = message.into();
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size(px(460.), px(210.)), cx))),
        titlebar: Some(TitlebarOptions {
            title: Some(format!("BlueSnap · {title}").into()),
            ..Default::default()
        }),
        focus: true,
        show: true,
        is_resizable: false,
        ..Default::default()
    };
    if let Err(e) = cx.open_window(options, |window, cx| {
        cx.new(|cx| ErrorDialog::new(title_str, msg_str, window, cx))
    }) {
        log::error!("could not show error window: {e:#}");
    }
}

struct ErrorDialog {
    title: SharedString,
    message: SharedString,
    focus: FocusHandle,
}

impl ErrorDialog {
    fn new(title: SharedString, message: SharedString, window: &mut Window, cx: &mut Context<Self>) -> Self {
        init_theme(window, cx);
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        Self { title, message, focus }
    }

    fn close(window: &mut Window, cx: &mut Context<Self>) {
        cx.defer_in(window, |_, window, _| window.remove_window());
    }
}

impl Render for ErrorDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.background)
            .text_color(theme.foreground)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|_, ev: &KeyDownEvent, window, cx| {
                let k = ev.keystroke.key.to_ascii_lowercase();
                if k == "escape" || k == "enter" {
                    cx.stop_propagation();
                    Self::close(window, cx);
                }
            }))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .p(px(20.))
                    .flex()
                    .flex_row()
                    .items_start()
                    .gap(px(14.))
                    .child(
                        div()
                            .flex_none()
                            .size(px(36.))
                            .mt(px(2.))
                            .rounded(px(10.))
                            .bg(rgba(0xF59E_0B26))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(svg().path("icons/warning.svg").size(px(18.)).text_color(gpui::rgb(0xD97706))),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(6.))
                            .child(div().text_base().font_weight(gpui::FontWeight::SEMIBOLD).child(self.title.clone()))
                            .child(div().text_sm().text_color(theme.muted_foreground).child(self.message.clone())),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .justify_end()
                    .px(px(18.))
                    .py(px(12.))
                    .bg(theme.surface)
                    .border_t_1()
                    .border_color(theme.border)
                    .child(
                        button("ok")
                            .primary()
                            .label("OK")
                            .on_click(cx.listener(|_, _, w, cx| Self::close(w, cx))),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suggested_shortcuts_exclude_conflicting_spec_and_parse_in_global_hotkey() {
        let alts = suggestions_excluding("Ctrl+Alt+A");
        assert_eq!(alts.len(), 3);
        for (spec, display) in alts {
            assert!(!spec.eq_ignore_ascii_case("Ctrl+Alt+A"));
            assert!(!display.is_empty());
            assert!(GlobalHotKey::parse(spec).is_ok(), "{spec} should parse in GPUI");
            assert!(spec.parse::<HotKey>().is_ok(), "{spec} should parse in global-hotkey");
        }
        // Excluding one of the suggestions skips it cleanly.
        let alts2 = suggestions_excluding(SUGGESTED_SPECS[0]);
        assert!(alts2.iter().all(|(s, _)| *s != SUGGESTED_SPECS[0]));
        assert_eq!(alts2.len(), 3);
    }
}
