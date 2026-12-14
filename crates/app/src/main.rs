//! bluesnap: press the hotkey, pick a window or drag a region, annotate, copy or save.

// No console window on Windows release builds.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod settings;
mod assets;
mod background_panel;
mod canvas_view;
mod capture;
mod clipboard;
mod config;
mod demo;
mod editor_window;
mod gpu_image;
mod loupe;
#[cfg(target_os = "linux")]
mod launcher;
mod output;
mod recording;
mod run_mode;
mod scrolling;
mod text_field;
mod theme;
mod toast;
mod toolbar;
mod viewport;

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context as _;
use bluesnap_core::{FontFamily, FontSet, Fonts};
use bluesnap_platform::{Native, Platform, Tray, TrayCommand};
use futures::StreamExt;
use global_hotkey::hotkey::{Code, HotKey};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use gpui::{
    AnyWindowHandle, App, AppContext, Bounds, Context, Global, IntoElement, Render, Window, WindowBounds,
    WindowKind, WindowOptions, div, point, px, size,
};

use crate::config::Config;
use crate::run_mode::RunMode;

/// One open Composition Editor window tracked in [`AppState::editors`].
#[derive(Clone, Copy)]
pub(crate) struct EditorEntry {
    pub handle: gpui::WindowHandle<canvas_view::CanvasView>,
    pub win_ref: Option<bluesnap_platform::WindowRef>,
}

pub struct AppState {
    pub(crate) mode: RunMode,
    pub config: Config,
    /// The optional AI endpoints (see [`settings`]).
    pub ai: Arc<bluesnap_ai::AiSettings>,
    /// The open AI settings window, if any.
    pub ai_window: Option<AnyWindowHandle>,
    pub settings_window: Option<AnyWindowHandle>,
    /// The open startup shortcut-conflict recovery dialog, if any.
    pub hotkey_conflict_window: Option<AnyWindowHandle>,
    pub(crate) fonts: Arc<Fonts>,
    /// Invisible 1×1 window keeping GPUI's event loop alive across transient
    /// window transitions and async clipboard/save jobs.
    pub(crate) keepalive: Option<AnyWindowHandle>,
    /// Active background delivery / modal dialog jobs that must finish before
    /// a standalone editor session exits.
    pub(crate) pending_jobs: usize,
    /// The open capture overlay, if any. Cleared when its view is released.
    pub overlay: Option<AnyWindowHandle>,
    selecting_source: bool,
    #[cfg(target_os = "linux")]
    return_to_launcher: bool,
    /// All open multi-image Composition Editor windows, most recently focused last.
    pub(crate) editors: Vec<EditorEntry>,
    /// Editor window temporarily hidden during an `"Add image"` capture.
    pub(crate) hidden_editor: Option<gpui::WindowHandle<canvas_view::CanvasView>>,
    /// The running scrolling capture, if any.
    pub scrolling: Option<gpui::WeakEntity<scrolling::ScrollingCapture>>,
    pub(crate) recorder: recording::Recorder,
    /// The 3-second launch corner toast, if still visible.
    pub(crate) startup_toast: Option<AnyWindowHandle>,
    /// Global hotkey manager; kept alive for the lifetime of the app and shared
    /// with scrolling capture so it can register a session-scoped `Escape` cancel.
    pub(crate) hotkeys: Option<Rc<GlobalHotKeyManager>>,
    /// Currently registered capture shortcut. Empty while recording a replacement.
    capture_hotkey: Option<HotKey>,
    /// Currently registered shortcut that opens a new clean Editor window.
    editor_hotkey: Option<HotKey>,
    /// Removes the tray / menu bar icon when dropped.
    tray: Option<Tray>,
}

impl Global for AppState {}

pub(crate) fn escape_hotkey() -> HotKey {
    HotKey::new(None, Code::Escape)
}

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    record_panics();
    let config = Config::load();
    let mode = RunMode::from_env();
    let (url_tx, mut url_rx) = futures::channel::mpsc::unbounded::<Vec<String>>();

    let app = gpui_platform::application().with_assets(assets::Assets);
    app.on_open_urls(move |urls| {
        url_tx.unbounded_send(urls).ok();
    });
    app.run(move |cx: &mut App| {
        let platform = bluesnap_platform::native();
        if let Err(e) = platform.init(mode.app_role()) {
            log::error!("platform setup failed: {e:#}");
        }
        if let Err(e) = platform.register_file_associations(mode.overwrites_file_association()) {
            log::warn!("could not register .bs file association: {e:#}");
        }
        recording::start_cleanup(cx);
        // Some Wayland compositors map even a hidden keepalive as a normal
        // tiled window. Linux can keep the event loop alive directly.
        let keepalive = if cfg!(target_os = "linux") {
            cx.set_quit_mode(gpui::QuitMode::Explicit);
            None
        } else {
            open_keepalive_window(cx)
        };

        // In daemon mode, registers the global capture & new-editor shortcuts;
        // in standalone `.bs` editor mode, skips global shortcut registration while
        // still wiring the manager for session-scoped `Esc` during scrolling capture.
        let (hotkeys, capture_hotkey, editor_hotkey, hotkey_issue) = init_hotkeys(
            mode.capture_hotkey(&config.hotkey),
            mode.editor_hotkey(&config.editor_hotkey),
            cx,
        );
        if mode.refreshes_login_item()
            && platform.start_at_login()
            && let Err(e) = platform.set_start_at_login(true)
        {
            log::warn!("could not update the login item: {e:#}");
        }
        let capture_label = settings::display_spec(&config.hotkey);
        let tray = if mode.uses_tray() && !cfg!(target_os = "linux") {
            match create_tray(&platform, &capture_label, &settings::display_spec(&config.editor_hotkey), cx) {
                Ok(tray) => Some(tray),
                Err(e) => {
                    log::warn!("no tray icon: {e:#}");
                    None
                }
            }
        } else {
            None
        };
        let tray_ready = tray.is_some();

        // Loading fonts reads a few MB from disk; do it once, up front.
        let [sans, rounded, mono] = FontFamily::ALL.map(|f| FontSet::from_sources(&platform.fonts(f)));
        let fonts = Arc::new(Fonts::new(sans, rounded, mono));
        if fonts.is_empty() {
            log::warn!("no usable font found; text annotations will be invisible");
        }
        gpui::components::init_components(cx);
        theme::init(cx);
        settings::bind_keys(cx);
        let ai = Arc::new(settings::load_ai());
        let startup_hotkey = capture_hotkey.map(|_| capture_label);
        cx.set_global(AppState {
            mode: mode.clone(),
            config,
            ai,
            ai_window: None,
            settings_window: None,
            hotkey_conflict_window: None,
            fonts,
            keepalive,
            pending_jobs: 0,
            overlay: None,
            selecting_source: false,
            #[cfg(target_os = "linux")]
            return_to_launcher: false,
            editors: Vec::new(),
            hidden_editor: None,
            scrolling: None,
            recorder: recording::Recorder::load(),
            startup_toast: None,
            hotkeys,
            capture_hotkey,
            editor_hotkey,
            tray,
        });
        run_mode::install_lifecycle(cx);

        for path in mode.initial_files() {
            if let Err(e) = editor_window::open_file(path, None, cx) {
                show_error(format!("Could not open {}:\n\n{e:#}", path.display()), cx);
            }
        }
        if mode.exits_when_idle() {
            cx.defer(run_mode::exit_if_idle);
        }
        cx.spawn(async move |cx| {
            while let Some(urls) = url_rx.next().await {
                cx.update(|cx| {
                    for url in urls {
                        if let Some(path) = url_to_path(&url)
                            && let Err(e) = editor_window::open_file(&path, None, cx)
                        {
                            show_error(format!("Could not open {}:\n\n{e:#}", path.display()), cx);
                        }
                    }
                });
            }
        })
        .detach();

        #[cfg(target_os = "linux")]
        if mode.uses_tray() && !bluesnap_platform::demo_mode() {
            launcher::init(cx);
        }
        if let Some(issue) = hotkey_issue {
            settings::open_hotkey_conflict(issue, cx);
        } else if tray_ready && mode.shows_startup_toast() {
            toast::show_startup(startup_hotkey.as_deref(), cx);
        }
        if mode.runs_demo_capture() {
            start_demo_capture(cx);
        }
    });
}

fn url_to_path(url: &str) -> Option<PathBuf> {
    if let Some(rest) = url.strip_prefix("file://") {
        let rest = rest.strip_prefix("localhost").unwrap_or(rest);
        // On Windows, `file:///C:/foo.bs` leaves `/C:/foo.bs`.
        let rest = if cfg!(windows) && rest.starts_with('/') && rest.as_bytes().get(2) == Some(&b':') {
            &rest[1..]
        } else {
            rest
        };
        let mut bytes = Vec::with_capacity(rest.len());
        let raw = rest.as_bytes();
        let mut i = 0;
        while i < raw.len() {
            if raw[i] == b'%'
                && i + 2 < raw.len()
                && let Ok(hex) = std::str::from_utf8(&raw[i + 1..i + 3])
                && let Ok(b) = u8::from_str_radix(hex, 16)
            {
                bytes.push(b);
                i += 3;
                continue;
            }
            bytes.push(raw[i]);
            i += 1;
        }
        String::from_utf8(bytes).ok().map(PathBuf::from)
    } else if !url.contains("://") {
        Some(PathBuf::from(url))
    } else {
        None
    }
}

/// Demo mode (Linux, see the platform crate): `BLUESNAP_DEMO_CAPTURE_AFTER_MS`
/// starts a capture that long after launch, so recording scripts don't depend
/// on the global hotkey.
fn start_demo_capture(cx: &mut App) {
    if !cfg!(target_os = "linux") {
        return;
    }
    let Some(ms) = std::env::var("BLUESNAP_DEMO_CAPTURE_AFTER_MS").ok().and_then(|v| v.parse().ok()) else { return };
    cx.spawn(async move |cx| {
        cx.background_executor().timer(Duration::from_millis(ms)).await;
        cx.update(capture::start_capture);
    })
    .detach();
}

/// Appends panics (with a backtrace) to `crash.log` beside the config file, as
/// well as the log: release builds on Windows have no console to show them.
fn record_panics() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let backtrace = std::backtrace::Backtrace::force_capture();
        let report = format!("{} {info}\n{backtrace}\n", chrono::Local::now().to_rfc3339());
        log::error!("{report}");
        if let Some(path) = Config::path().map(|p| p.with_file_name("crash.log")) {
            use std::io::Write;
            if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
                file.write_all(report.as_bytes()).ok();
            }
        }
        default(info);
    }));
}

/// gpui quits on Windows when its last window closes. An invisible window keeps
/// the app alive across transient window transitions and async delivery jobs.
fn open_keepalive_window(cx: &mut App) -> Option<AnyWindowHandle> {
    struct Empty;
    impl Render for Empty {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(0.), px(0.)), size(px(1.), px(1.))))),
        titlebar: None,
        focus: false,
        show: false,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        ..Default::default()
    };
    match cx.open_window(options, |_, cx| cx.new(|_| Empty)) {
        Ok(handle) => Some(handle.into()),
        Err(e) => {
            log::error!("could not open keep-alive window: {e:#}");
            None
        }
    }
}

fn init_hotkeys(
    capture_spec: Option<&str>,
    editor_spec: Option<&str>,
    cx: &mut App,
) -> (
    Option<Rc<GlobalHotKeyManager>>,
    Option<HotKey>,
    Option<HotKey>,
    Option<settings::HotkeyIssue>,
) {
    // The X11 hotkey API cannot register system-wide shortcuts on Wayland.
    if bluesnap_platform::wayland() {
        return (None, None, None, None);
    }
    let manager = match GlobalHotKeyManager::new().context("global hotkeys unavailable") {
        Ok(m) => Rc::new(m),
        Err(e) => {
            if capture_spec.is_some() {
                log::error!("global hotkeys unavailable: {e:#}");
                return (None, None, None, Some(settings::HotkeyIssue::ManagerUnavailable));
            }
            log::debug!("session hotkeys unavailable in standalone mode: {e:#}");
            return (None, None, None, None);
        }
    };
    let mut capture_issue: Option<settings::HotkeyIssue> = None;
    let capture_key = capture_spec.and_then(|spec| match spec.parse::<HotKey>() {
        Err(e) => {
            log::error!("invalid capture shortcut {spec:?}: {e}");
            capture_issue = Some(settings::HotkeyIssue::Invalid { spec: spec.to_owned() });
            None
        }
        Ok(hotkey) => match manager.register(hotkey) {
            Ok(()) => {
                log::info!("ready: press {spec} to capture");
                Some(hotkey)
            }
            Err(e) => {
                log::warn!("could not register capture shortcut {spec:?}: {e}");
                capture_issue =
                    Some(settings::HotkeyIssue::AlreadyInUse { spec: spec.to_owned(), editor_also_failed: false });
                None
            }
        },
    });
    let mut editor_failed = false;
    let editor_key = editor_spec.and_then(|spec| {
        match spec
            .parse::<HotKey>()
            .with_context(|| format!("invalid editor hotkey {spec:?}"))
            .and_then(|hotkey| {
                manager
                    .register(hotkey)
                    .with_context(|| format!("could not register {spec:?}; another app may be using it"))?;
                Ok(hotkey)
            }) {
            Ok(key) => {
                log::info!("ready: press {spec} to open a new editor window");
                Some(key)
            }
            Err(e) => {
                log::warn!("could not register new-editor shortcut: {e:#}");
                editor_failed = true;
                None
            }
        }
    });
    if let Some(settings::HotkeyIssue::AlreadyInUse { editor_also_failed, .. }) = &mut capture_issue {
        *editor_also_failed = editor_failed;
    }

    // The handler runs inside the OS event dispatch; hop onto a gpui task.
    let (tx, mut rx) = futures::channel::mpsc::unbounded();
    GlobalHotKeyEvent::set_event_handler(Some(move |event: GlobalHotKeyEvent| {
        tx.unbounded_send(event).ok();
    }));
    let escape_id = escape_hotkey().id();
    cx.spawn(async move |cx| {
        while let Some(event) = rx.next().await {
            if event.state != HotKeyState::Pressed {
                continue;
            }
            cx.update(|cx| {
                let state = cx.global::<AppState>();
                if state.capture_hotkey.is_some_and(|key| key.id() == event.id) {
                    capture::start_capture(cx);
                } else if state.editor_hotkey.is_some_and(|key| key.id() == event.id) {
                    editor_window::open_new_empty(cx);
                } else if recording::is_pause_shortcut(event.id, cx) {
                    recording::pause(cx);
                } else if event.id == escape_id {
                    scrolling::cancel_active(cx);
                }
            });
        }
    })
    .detach();
    (Some(manager), capture_key, editor_key, capture_issue)
}

fn create_tray(platform: &Native, hotkey: &str, editor_hotkey: &str, cx: &mut App) -> anyhow::Result<Tray> {
    // Like the hotkey handler, menu events arrive inside OS event dispatch.
    let (tx, mut rx) = futures::channel::mpsc::unbounded();
    let tray = platform.create_tray(hotkey, editor_hotkey, Box::new(move |command| {
        tx.unbounded_send(command).ok();
    }))?;
    cx.spawn(async move |cx| {
        while let Some(command) = rx.next().await {
            match command {
                TrayCommand::Capture => {
                    // Let the menu finish closing so it isn't in the screenshot.
                    cx.background_executor().timer(Duration::from_millis(200)).await;
                    cx.update(capture::start_capture);
                }
                TrayCommand::Record => {
                    if !cx.update(recording::stop) {
                        cx.background_executor().timer(Duration::from_millis(200)).await;
                        cx.update(|cx| capture::start_with_mode(capture::CaptureMode::Record, cx));
                    }
                }
                TrayCommand::PauseRecording => cx.update(recording::pause),
                TrayCommand::OpenEditor => {
                    cx.update(editor_window::open_new_empty);
                }
                TrayCommand::OpenBsFile => {
                    cx.update(|cx| {
                        let owner = editor_window::active_editor_ref(cx);
                        editor_window::prompt_open_file(true, None, owner, cx);
                    });
                }
                TrayCommand::EditSettings => {
                    cx.update(|cx| settings::open(settings::Page::General, false, cx));
                }
                TrayCommand::AiSettings => {
                    cx.update(|cx| settings::open(settings::Page::Ai, false, cx));
                }
                TrayCommand::ToggleStartAtLogin => {
                    cx.update(|cx| {
                        let platform = bluesnap_platform::native();
                        if let Err(e) = platform.set_start_at_login(!platform.start_at_login()) {
                            show_error(format!("{e:#}"), cx);
                        }
                        if let Some(tray) = &cx.global::<AppState>().tray {
                            tray.show_start_at_login(platform.start_at_login());
                        }
                    });
                }
                TrayCommand::Quit => {
                    cx.update(|cx| {
                        if recording::stop(cx) {
                            cx.global_mut::<AppState>().recorder.quit_after_stop = true;
                        } else {
                            cx.quit();
                        }
                    });
                }
            }
        }
    })
    .detach();
    Ok(tray)
}

/// Explains a problem the user has to fix in a clean themed dialog.
pub(crate) fn show_error(message: String, cx: &mut App) {
    log::error!("{message}");
    settings::show_error_dialog("Notice", message, cx);
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::url_to_path;

    #[test]
    fn url_to_path_decodes_file_urls_and_plain_paths() {
        assert_eq!(url_to_path("file:///tmp/My%20Shot.bs"), Some(PathBuf::from("/tmp/My Shot.bs")));
        assert_eq!(url_to_path("file://localhost/tmp/test.bs"), Some(PathBuf::from("/tmp/test.bs")));
        assert_eq!(url_to_path("/var/tmp/plain.bs"), Some(PathBuf::from("/var/tmp/plain.bs")));
        assert_eq!(url_to_path("https://example.com/a.bs"), None);
    }
}
