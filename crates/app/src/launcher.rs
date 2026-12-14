//! A regular Linux window keeps capture, recording and quit reachable even
//! when the desktop has no tray or does not allow global shortcuts.
use crate::{
    AppState,
    capture::{self, CaptureMode},
    recording,
    theme::{self, BLUE, INK, LINK, MUTED, SOFT},
};
use gpui::{
    App, Bounds, Context, FontWeight, TitlebarOptions, Window, WindowBounds, WindowOptions, div, prelude::*, px, rgb,
    size, svg, white,
};

struct Launcher;

pub(super) fn init(cx: &mut App) {
    cx.on_window_closed(|cx, _| cx.defer(restore_if_idle)).detach();
    let mode = match std::env::args_os().nth(1).as_deref().and_then(|s| s.to_str()) {
        Some("--record") => Some(CaptureMode::Record),
        Some("--capture") => Some(CaptureMode::Standard),
        _ => None,
    };
    if let Some(mode) = mode {
        cx.global_mut::<AppState>().return_to_launcher = true;
        capture::start_with_mode(mode, cx);
    } else {
        open(cx);
    }
}

pub(super) fn restore_if_idle(cx: &mut App) {
    let state = cx.global::<AppState>();
    if state.return_to_launcher
        && !state.selecting_source
        && state.overlay.is_none()
        && state.scrolling.is_none()
        && !recording::busy(cx)
    {
        cx.global_mut::<AppState>().return_to_launcher = false;
        open(cx);
    }
}

fn open(cx: &mut App) {
    let dimensions = size(px(372.), px(157.));
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, dimensions, cx))),
        titlebar: Some(TitlebarOptions { title: Some("BlueSnap".into()), ..Default::default() }),
        window_min_size: Some(dimensions),
        ..Default::default()
    };
    let result = cx.open_window(options, |window, cx| {
        theme::apply(window);
        window.on_window_should_close(cx, |_, cx| {
            if recording::stop(cx) {
                cx.global_mut::<AppState>().recorder.quit_after_stop = true;
                false
            } else {
                cx.quit();
                true
            }
        });
        cx.new(|_| Launcher)
    });
    if let Err(e) = result {
        crate::show_error(format!("Could not open BlueSnap. {e:#}"), cx);
    }
}

fn launch(mode: CaptureMode, window: &mut Window, cx: &mut App) {
    if recording::stop(cx) {
        return;
    }
    // Window managers may ignore minimize. Remove this surface completely
    // before taking a screenshot or asking the portal for a source.
    window.remove_window();
    cx.global_mut::<AppState>().return_to_launcher = true;
    capture::start_with_mode(mode, cx);
}

impl Render for Launcher {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let action = |label: &'static str, icon: &'static str, mode: CaptureMode| {
            let primary = mode == CaptureMode::Standard;
            let color = rgb(if primary { 0xffffff } else { LINK });
            div()
                .id(label)
                .flex()
                .flex_1()
                .h(px(44.))
                .gap(px(8.))
                .items_center()
                .justify_center()
                .rounded(px(9.))
                .cursor_pointer()
                .text_color(color)
                .bg(rgb(if primary { BLUE } else { SOFT }))
                .hover(move |s| s.bg(rgb(if primary { LINK } else { 0xe3edfc })))
                .child(svg().path(icon).size(px(18.)).text_color(color))
                .child(label)
                .on_click(move |_, w, cx| launch(mode, w, cx))
        };
        let hint = if bluesnap_platform::wayland() {
            "Choose a screen or window to share.".to_owned()
        } else if cx.global::<AppState>().capture_hotkey.is_some() {
            format!(
                "{} to capture or stop recording",
                crate::settings::display_spec(&cx.global::<AppState>().config.hotkey)
            )
        } else {
            "Choose a window or drag an area.".to_owned()
        };
        div()
            .size_full()
            .bg(white())
            .text_color(rgb(INK))
            .p(px(18.))
            .flex()
            .flex_col()
            .justify_center()
            .gap(px(14.))
            .text_size(px(14.))
            .font_weight(FontWeight::SEMIBOLD)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(9.))
                    .child(svg().path("icons/app.svg").size(px(23.)).text_color(rgb(BLUE)))
                    .child("BlueSnap")
                    .child(div().flex_1())
                    .child(
                        div()
                            .id("Open editor")
                            .text_color(rgb(LINK))
                            .cursor_pointer()
                            .text_size(px(13.))
                            .child("Editor")
                            .on_click(|_, _, cx| crate::editor_window::open_new_empty(cx)),
                    )
                    .child(
                        div()
                            .id("Settings")
                            .text_color(rgb(LINK))
                            .cursor_pointer()
                            .text_size(px(13.))
                            .child("Settings")
                            .on_click(|_, _, cx| crate::settings::open(crate::settings::Page::General, false, cx)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .gap(px(10.))
                    .child(action("Screenshot", "icons/area.svg", CaptureMode::Standard))
                    .child(action("Record screen", "icons/record.svg", CaptureMode::Record)),
            )
            .child(div().text_color(rgb(MUTED)).font_weight(FontWeight::NORMAL).text_size(px(12.)).child(hint))
    }
}
