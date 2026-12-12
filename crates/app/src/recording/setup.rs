use anyhow::{Context as _, Result, ensure};
use gpui::components::*;
use gpui::{Entity, FocusHandle, KeyDownEvent, Window};

use super::*;
use crate::settings::init_theme;

const TOGGLE: &[(bool, &str)] = &[(false, "Off"), (true, "On")];
const POSITIONS: &[(Position, &str)] = &[
    (Position::TopLeft, "Top left"),
    (Position::TopRight, "Top right"),
    (Position::BottomLeft, "Bottom left"),
    (Position::BottomRight, "Bottom right"),
];

#[derive(Clone, Copy, PartialEq)]
enum Source {
    Window,
    Area,
    Screen,
}

#[derive(Clone, Copy, PartialEq)]
enum Tab {
    Record,
    Pointer,
    Keys,
    Camera,
    Desktop,
}

struct Setup {
    focus: FocusHandle,
    target: Target,
    source: Source,
    width: Entity<InputState>,
    height: Entity<InputState>,
    tab: Tab,
    options: Options,
    error: Option<String>,
    started: bool,
}

pub fn setup(target: Target, cx: &mut App) {
    if busy(cx) {
        return;
    }
    let mut options = cx.global::<AppState>().recorder.options;
    options.scale = target.display.scale_factor;
    let source = if target.window.is_some() {
        Source::Window
    } else if (target.rect.width, target.rect.height) == target.screen {
        Source::Screen
    } else {
        Source::Area
    };
    let mut dialog = super::dialog("BlueSnap · Record screen", 594., 640., cx);
    let display = cx.displays().into_iter().find(|d| u64::from(d.id()) == target.display.id);
    if let Some(d) = display {
        dialog.display_id = Some(d.id());
        dialog.window_bounds =
            Some(WindowBounds::Windowed(Bounds::centered(Some(d.id()), size(px(594.), px(640.)), cx)));
    }
    match cx.open_window(dialog, |window, cx| {
        init_theme(window, cx);
        cx.new(|cx: &mut Context<Setup>| {
            let focus = cx.focus_handle();
            window.focus(&focus, cx);
            cx.on_release(|this, cx| {
                cx.global_mut::<AppState>().recorder.setup = None;
                if !this.started {
                    bluesnap_platform::Platform::restore_previous_app(&bluesnap_platform::native());
                }
            })
            .detach();
            let dimension = |v: i32, cx: &mut App| {
                cx.new(|cx| InputState::new(cx).size(ComponentSize::Sm).default_value(v.to_string()).max_length(5))
            };
            let width = dimension(target.rect.width, cx);
            let height = dimension(target.rect.height, cx);
            for field in [&width, &height] {
                cx.subscribe(field, |s, _, event, cx| {
                    if matches!(event, InputEvent::Change(_)) {
                        s.error = None;
                        cx.notify();
                    }
                })
                .detach();
            }
            Setup { focus, width, height, target, source, tab: Tab::Record, options, error: None, started: false }
        })
    }) {
        Ok(handle) => {
            cx.global_mut::<AppState>().recorder.setup = Some(handle.into());
            cx.activate(true);
        }
        Err(e) => crate::show_error(format!("Cannot open recording settings. {e:#}"), cx),
    }
}

impl Setup {
    fn target(&self, cx: &App) -> Result<Target> {
        let mut target = self.target.clone();
        let (w, h) = target.screen;
        if self.source != Source::Window {
            target.window = None;
        }
        target.rect = match self.source {
            Source::Window => target.window.context("Pick a window first")?.bounds,
            Source::Screen => PixelRect { x: 0, y: 0, width: w, height: h },
            Source::Area => {
                let width: i32 = self.width.read(cx).value().trim().parse().context("Enter a width in pixels")?;
                let height: i32 = self.height.read(cx).value().trim().parse().context("Enter a height in pixels")?;
                ensure!(
                    (2..=w).contains(&width) && (2..=h).contains(&height),
                    "Choose dimensions between 2 × 2 and {w} × {h}"
                );
                PixelRect { width, height, x: target.rect.x.clamp(0, w - width), y: target.rect.y.clamp(0, h - height) }
            }
        };
        ensure!(target.rect.width >= 2 && target.rect.height >= 2, "Select a larger area");
        Ok(target)
    }

    fn begin(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.started {
            return;
        }
        let target = match self.target(cx).and_then(|t| media::ffmpeg().map(|_| t)) {
            Ok(target) => target,
            Err(e) => {
                self.error = Some(format!("{e:#}"));
                cx.notify();
                return;
            }
        };
        self.started = true;
        let options = self.options;
        // Remember creative choices for this run. Every new recording starts
        // with sensitive inputs off until the user explicitly enables them.
        cx.global_mut::<AppState>().recorder.options =
            Options { mic: false, system: false, shortcuts: false, camera: CameraShape::Off, ..options };
        let platform = bluesnap_platform::native();
        use bluesnap_platform::Platform;
        if let Ok(win_ref) = bluesnap_platform::window_ref(window) {
            let _ = platform.set_window_visible(win_ref, false);
        }
        window.remove_window();
        platform.restore_previous_app();
        cx.defer(move |cx| {
            if let Err(e) = controls::start(target, options, cx) {
                crate::show_error(format!("Cannot start recording. {e:#}"), cx);
            }
        });
    }

    fn record(&self, cx: &mut Context<Self>) -> Div {
        let o = self.options;
        let mut sources = vec![(Source::Area, "Area"), (Source::Screen, "Full screen")];
        if self.target.window.is_some() {
            sources.insert(0, (Source::Window, "Window"));
        }
        let mut form = group().child(choices("Capture", self.source, &sources, |s, v| s.source = v, cx));
        if self.source == Source::Area {
            form = form.child(
                row("Size in pixels").child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(Input::new(&self.width).w(px(82.)))
                        .child("×")
                        .child(Input::new(&self.height).w(px(82.))),
                ),
            );
        }
        let rates = if o.format == Format::Mp4 {
            &[(15, "15"), (24, "24"), (30, "30"), (60, "60")][..]
        } else {
            &[(5, "5"), (10, "10"), (15, "15"), (24, "24")][..]
        };
        form = form
            .child(choices(
                "Format",
                o.format,
                &[(Format::Mp4, "MP4 · H.264"), (Format::Gif, "GIF")],
                |s, v| {
                    if s.options.format != v {
                        s.options.format = v;
                        s.options.fps = if v == Format::Gif { 15 } else { 30 };
                        s.options.mic = false;
                        s.options.system = false;
                    }
                },
                cx,
            ))
            .child(choices("Frames per second", o.fps, rates, |s, v| s.options.fps = v, cx))
            .child(choices(
                "Maximum height",
                o.max_height,
                &[(720, "720p"), (1080, "1080p"), (1440, "1440p"), (0, "Original")],
                |s, v| s.options.max_height = v,
                cx,
            ))
            .child(choices(
                "Quality",
                o.quality,
                &[(Quality::Compact, "Compact"), (Quality::Balanced, "Balanced"), (Quality::High, "High")],
                |s, v| s.options.quality = v,
                cx,
            ))
            .child(choices(
                "Countdown",
                o.countdown,
                &[(0, "Off"), (3, "3 s"), (5, "5 s"), (10, "10 s")],
                |s, v| s.options.countdown = v,
                cx,
            ))
            .child(choices("Controls", o.top, &[(true, "Above"), (false, "Below")], |s, v| s.options.top = v, cx));
        if o.format == Format::Gif {
            form.child(ui_text("GIF recordings are silent. Select MP4 to enable audio.").muted())
        } else {
            form.child(choices("Microphone", o.mic, TOGGLE, |s, v| s.options.mic = v, cx))
                .child(choices("Computer audio", o.system, TOGGLE, |s, v| s.options.system = v, cx))
                .when(o.mic || o.system, |d| {
                    d.child(choices(
                        "Audio",
                        o.mono,
                        &[(false, "Stereo"), (true, "Mono")],
                        |s, v| s.options.mono = v,
                        cx,
                    ))
                })
        }
    }

    fn pointer(&self, cx: &mut Context<Self>) -> Div {
        let o = self.options;
        group()
            .child(choices(
                "Pointer",
                o.cursor,
                &[(Cursor::Off, "Hidden"), (Cursor::Normal, "Normal"), (Cursor::Large, "Large")],
                |s, v| s.options.cursor = v,
                cx,
            ))
            .child(choices("Smooth movement", o.smooth, TOGGLE, |s, v| s.options.smooth = v, cx))
            .child(choices("Zoom on click", o.zoom, TOGGLE, |s, v| s.options.zoom = v, cx))
            .child(choices(
                "Highlight clicks",
                o.click,
                &[(Click::Off, "Off"), (Click::Ring, "Outline"), (Click::Filled, "Filled")],
                |s, v| s.options.click = v,
                cx,
            ))
            .when(o.click != Click::Off, |d| {
                d.child(choices(
                    "Color",
                    o.click_color,
                    &[(0x2683ff, "Blue"), (0xffc436, "Gold"), (0xff405c, "Red"), (0x18bd82, "Green")],
                    |s, v| s.options.click_color = v,
                    cx,
                ))
                .child(choices(
                    "Size",
                    o.click_size,
                    &[(16., "Small"), (24., "Medium"), (36., "Large")],
                    |s, v| s.options.click_size = v,
                    cx,
                ))
                .child(choices("Animate clicks", o.animate, TOGGLE, |s, v| s.options.animate = v, cx))
            })
            .child(
                ui_text("Pointer effects appear in the recording only. Zoom follows each click for two seconds.")
                    .muted(),
            )
    }
}

fn group() -> Div {
    div().flex().flex_col().gap(px(8.)).flex_none()
}

impl Render for Setup {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let o = self.options;
        let tabs = choices(
            "Settings",
            self.tab,
            &[
                (Tab::Record, "Recording"),
                (Tab::Pointer, "Pointer"),
                (Tab::Keys, "Keys"),
                (Tab::Camera, "Camera"),
                (Tab::Desktop, "Desktop"),
            ],
            |s, v| s.tab = v,
            cx,
        );
        let body = match self.tab {
            Tab::Record => self.record(cx),
            Tab::Pointer => self.pointer(cx),
            Tab::Desktop => group()
                .when(self.source != Source::Window, |d| d
                    .child(choices("Hide desktop", o.hide_desktop, TOGGLE, |s,v| s.options.hide_desktop = v, cx))
                    .child(ui_text("Cover the desktop on this display with a plain backdrop while recording.").muted()))
                .when(self.source == Source::Window, |d| d
                    .child(ui_text("Window recording already isolates the selected window from desktop clutter.").muted()))
                .when(!cfg!(target_os = "linux"), |d| d
                    .child(row("Notifications").child(button("focus").outline().label("Open Focus settings…")
                        .on_click(cx.listener(|_,_,_,cx| cx.open_url(if cfg!(windows) {
                            "ms-settings:notifications"
                        } else {
                            "x-apple.systempreferences:com.apple.Focus-Settings.extension"
                        })))))
                    .child(ui_text("Enable Do Not Disturb in system settings before you start.").muted())),
            Tab::Keys => group()
                .child(choices("Show shortcuts", o.shortcuts, TOGGLE, |s,v| s.options.shortcuts = v, cx))
                .when(o.shortcuts, |d| d
                    .child(choices("Position", o.key_position, POSITIONS, |s,v| s.options.key_position = v, cx))
                    .child(choices("Key labels", o.light_keys, &[(false, "Dark"), (true, "Light")], |s,v| s.options.light_keys = v, cx))
                    .child(choices("Text size", o.key_size, &[(18., "Small"), (24., "Medium"), (34., "Large")], |s,v| s.options.key_size = v, cx)))
                .child(ui_text("Display modifier shortcuts and navigation keys while recording, including shortcuts in other apps. Ordinary typing stays hidden.").muted()),
            Tab::Camera => group()
                .child(choices("Camera", o.camera, &[(CameraShape::Off, "Off"), (CameraShape::Circle, "Circle"), (CameraShape::Square, "Square"), (CameraShape::Full, "Full frame")], |s,v| s.options.camera = v, cx))
                .when(matches!(o.camera, CameraShape::Circle | CameraShape::Square), |d| d
                    .child(choices("Position", o.camera_position, POSITIONS, |s,v| s.options.camera_position = v, cx))
                    .child(choices("Size", o.camera_percent, &[(16, "Small"), (24, "Medium"), (36, "Large")], |s,v| s.options.camera_percent = v, cx)))
                .child(ui_text("Use the default camera. Full frame fills the recording with the camera image.").muted()),
        };
        let mut summary = vec![o.format.extension().to_uppercase(), format!("{} fps", o.fps)];
        if let Ok(t) = self.target(cx) {
            let (w, h) = o.output_size((t.rect.width as u32, t.rect.height as u32));
            summary.push(format!("{w} × {h}"));
        }
        for (on, label) in
            [(o.mic, "Mic"), (o.system, "Audio"), (o.shortcuts, "Keys"), (o.camera != CameraShape::Off, "Camera")]
        {
            if on {
                summary.push(label.into());
            }
        }
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.background)
            .text_color(theme.foreground)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|s, e: &KeyDownEvent, w, cx| match e.keystroke.key.as_str() {
                "escape" => w.remove_window(),
                "enter" => s.begin(w, cx),
                _ => {}
            }))
            .child(div().flex_none().px(px(20.)).py(px(12.)).child(tabs))
            .child(scroll_area("record-setup").flex_1().min_h_0().padding(px(20.)).spacing(px(14.)).child(body))
            .child(
                div()
                    .flex_none()
                    .border_t_1()
                    .border_color(theme.border)
                    .bg(theme.surface)
                    .p(px(16.))
                    .when(o.camera != CameraShape::Full, |d| {
                        d.child(
                            div()
                                .mb(px(10.))
                                .child(ui_text("Live video excludes screenshot annotations and redactions.").muted()),
                        )
                    })
                    .children(
                        self.error
                            .clone()
                            .map(|error| div().text_sm().mb(px(10.)).text_color(theme.destructive).child(error)),
                    )
                    .child(
                        div()
                            .flex()
                            .gap(px(10.))
                            .items_center()
                            .child(div().flex_1().text_sm().child(summary.join(" · ")))
                            .child(
                                button("cancel")
                                    .outline()
                                    .label("Cancel")
                                    .on_click(cx.listener(|_, _, w, _| w.remove_window())),
                            )
                            .child(
                                button("record")
                                    .primary()
                                    .label("Start recording")
                                    .on_click(cx.listener(|s, _, w, cx| s.begin(w, cx))),
                            ),
                    ),
            )
    }
}
