//! Recording mode is part of the capture canvas. Only the little settings
//! panels are transient, so resizing and switching back keep the same region.
use bluesnap_core::{Editor, Rect};
use bluesnap_platform::Platform;
use gpui::prelude::*;
use gpui::{ClipboardItem, Context, Div, FontWeight, MouseButton, Stateful, Window, div, px, rgb, rgba, white};
use gpui::{ObjectFit, RenderImage, StyledImage, Task};
use std::{sync::Arc, time::Duration};

use super::camera::Session;
use super::widgets::{self, icon as glyph, row};
use super::{AudioSource, CameraShape, Click, Cursor, Options, Position, Target, Zoom, controls, media};
use crate::output::Finish;
use crate::theme::{BLUE, DANGER, INK, LINE, LINK, MUTED, SELECTED, SOFT};
use crate::{AppState, canvas_view::CanvasView, toolbar};

const TOGGLE: &[(bool, &str)] = &[(false, "Off"), (true, "On")];
const POSITIONS: &[(Position, &str, &str)] = &[
    (Position::TopLeft, "Top left", "icons/position-top-left.svg"),
    (Position::TopRight, "Top right", "icons/position-top-right.svg"),
    (Position::BottomLeft, "Bottom left", "icons/position-bottom-left.svg"),
    (Position::BottomRight, "Bottom right", "icons/position-bottom-right.svg"),
];
const GAP: f32 = 10.;
const BUTTON: f32 = 34.;
const SPACING: f32 = 4.;
const INSET: f32 = 6.;
const EDGE: f32 = INSET + 1.; // Include the panel border.
const SINGLE_ROW: f32 = BUTTON + 2. * EDGE;
const KEYS: f32 = 174.;
const ARROW: f32 = 26.;
const RECORD: f32 = 94.;
const GROUP_GAP: f32 = 8.;
const STEP: f32 = BUTTON + SPACING;
const INPUTS: f32 = 6. * STEP + 9.; // Six buttons and the shared toolbar separator.
const MIC_WIDTH: f32 = 68.;
const COMPUTER_WIDTH: f32 = 140.;
const LABELED_INPUTS: f32 = INPUTS + MIC_WIDTH + COMPUTER_WIDTH - 2. * BUTTON;
const ACTIONS: f32 = KEYS + GROUP_GAP + RECORD;

fn input_width(viewport: f32) -> f32 {
    let base = if viewport >= LABELED_INPUTS + 2. * EDGE + 16. { LABELED_INPUTS } else { INPUTS };
    if bluesnap_platform::wayland() { base - STEP } else { base }
}

fn bar_size(viewport: f32) -> (f32, f32) {
    let inputs = input_width(viewport);
    let actions = if bluesnap_platform::wayland() { RECORD } else { ACTIONS };
    let grip = toolbar::GRIP + SPACING;
    let width = grip + inputs + GROUP_GAP + actions + 2. * EDGE;
    if width + 16. <= viewport {
        (width, SINGLE_ROW)
    } else {
        (inputs.max(actions) + 2. * EDGE, 2. * BUTTON + GROUP_GAP + 2. * EDGE)
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Panel {
    Camera,
    Pointer,
    Keys,
    Settings,
    TooSmall,
    Install,
    StillMissing,
    Ready,
}

struct Viewfinder {
    session: Session,
    _updates: Task<()>,
    frame: Option<Arc<RenderImage>>,
    error: Option<String>,
}

pub(crate) struct Setup {
    panel: Option<Panel>,
    camera: Option<Viewfinder>,
}

impl Setup {
    pub fn new() -> Self {
        Self { panel: None, camera: None }
    }

    pub(crate) fn stop_camera(&mut self, window: &mut Window) {
        if let Some(camera) = self.camera.take()
            && let Some(frame) = camera.frame
        {
            window.drop_image(frame).ok();
        }
    }

    // Demand-driven at 15 fps. Never queue frames or keep unbounded GPU
    // textures while the user is deciding where to place the camera.
    fn start_camera(&mut self, edge: u32, window: &Window, cx: &Context<CanvasView>) {
        let session = Session::start(edge.clamp(2, 480));
        let reader = session.clone();
        let updates = cx.spawn_in(window, async move |this, cx| {
            loop {
                let frame = reader.preview().await;
                let failed = frame.is_err();
                let result = this.update_in(cx, |view, window, cx| {
                    let camera = view.recording.as_mut()?.camera.as_mut()?;
                    if let Some(old) = camera.frame.take() {
                        window.drop_image(old).ok();
                    }
                    match frame {
                        Ok(image) => {
                            camera.frame = crate::gpu_image::render_image(image.width, image.height, image.bgrx)
                        }
                        Err(e) => camera.error = Some(e.to_string()),
                    }
                    cx.notify();
                    Some(())
                });
                if failed || !matches!(result, Ok(Some(()))) {
                    break;
                }
                cx.background_executor().timer(Duration::from_millis(67)).await;
            }
        });
        self.camera = Some(Viewfinder { session, _updates: updates, frame: None, error: None });
    }

    pub fn dismiss(&mut self) -> bool {
        self.panel.take().is_some()
    }

    pub fn start(&mut self, target: Target, cx: &mut Context<CanvasView>) -> bool {
        let options = Options { scale: target.display.scale_factor, ..cx.global::<AppState>().recorder.options() };
        let camera = self.camera.as_ref().filter(|_| options.camera != CameraShape::Off);
        self.panel = if target.rect.width < 2 || target.rect.height < 2 {
            Some(Panel::TooSmall)
        } else if media::ffmpeg_path().is_none() {
            Some(Panel::Install)
        } else if camera.is_some_and(|c| c.error.is_some()) {
            Some(Panel::Camera)
        } else {
            None
        };
        if self.panel.is_some() {
            cx.notify();
            return false;
        }
        let camera = camera.map(|c| c.session.clone());
        cx.defer(move |cx| {
            if let Err(e) = controls::start(target, options, camera, cx) {
                crate::show_error(format!("Cannot start recording. {e:#}"), cx);
            }
        });
        true
    }

    fn panel_content(
        &self,
        panel: Panel,
        window_source: bool,
        above: bool,
        live_hint: &'static str,
        cx: &mut Context<CanvasView>,
    ) -> Div {
        let o = cx.global::<AppState>().recorder.options();
        match panel {
            Panel::TooSmall => div().text_color(rgb(DANGER)).child("Select an area of at least 2 × 2 pixels."),
            Panel::Install | Panel::StillMissing => installation_help(panel == Panel::StillMissing, cx),
            Panel::Ready => group()
                .child(div().font_weight(FontWeight::SEMIBOLD).child("FFmpeg is ready"))
                .child(note("Click Record or press Enter to start.")),
            Panel::Camera => group()
                .when(above, |d| d.flex_col_reverse())
                .child(choice(
                    "Camera",
                    o.camera,
                    &[(CameraShape::Off, "Off"), (CameraShape::Circle, "Circle"), (CameraShape::Square, "Square")],
                    |o, v| o.camera = v,
                    cx,
                ))
                .when(o.camera != CameraShape::Off, |d| {
                    d.child(position_picker(o.camera_position, |o, v| o.camera_position = v, cx)).child(choice(
                        "Size",
                        o.camera_percent,
                        &[(16, "Small"), (24, "Medium"), (36, "Large")],
                        |o, v| o.camera_percent = v,
                        cx,
                    ))
                })
                .child(self.camera_note(cx)),
            Panel::Keys => {
                let platform = bluesnap_platform::native();
                let missing_permission = o.shortcuts && !platform.shortcut_permission_granted();
                group()
                    .child(choice(
                        "Show shortcuts",
                        o.shortcuts,
                        TOGGLE,
                        |o, v| {
                            o.shortcuts = v;
                            if v {
                                bluesnap_platform::native().request_shortcut_permission();
                            }
                        },
                        cx,
                    ))
                    .child(position_picker(o.key_position, |o, v| o.key_position = v, cx))
                    .child(choice(
                        "Style",
                        o.light_keys,
                        &[(false, "Dark"), (true, "Light")],
                        |o, v| o.light_keys = v,
                        cx,
                    ))
                    .child(choice(
                        "Text size",
                        o.key_size,
                        &[(18., "Small"), (24., "Medium"), (34., "Large")],
                        |o, v| o.key_size = v,
                        cx,
                    ))
                    .child(note("Shows shortcuts only. Normal typing stays hidden."))
                    .when(missing_permission, |d| {
                        let url = platform.shortcut_permission_settings_url();
                        d.child(
                            group()
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .text_color(rgb(DANGER))
                                        .child("Allow BlueSnap in Input Monitoring to show keyboard shortcuts."),
                                )
                                .when_some(url, |d, url| {
                                    d.child(
                                        div()
                                            .id("open-input-monitoring")
                                            .cursor_pointer()
                                            .text_size(px(12.))
                                            .text_color(rgb(LINK))
                                            .child("Open Input Monitoring settings…")
                                            .on_click(cx.listener(move |view, _, window, cx| {
                                                view.finish(Finish::Cancel, window, cx);
                                                cx.open_url(url);
                                            })),
                                    )
                                }),
                        )
                    })
            }
            Panel::Pointer => group()
                .when(above, |d| d.flex_col_reverse())
                .child(choice(
                    "Pointer",
                    o.cursor,
                    &[(Cursor::Off, "Hidden"), (Cursor::Normal, "Normal"), (Cursor::Large, "Large")],
                    |o, v| o.cursor = v,
                    cx,
                ))
                .when(o.cursor != Cursor::Off, |d| {
                    d.child(choice("Smooth motion", o.smooth, TOGGLE, |o, v| o.smooth = v, cx))
                })
                .child(choice(
                    "Zoom on click",
                    o.zoom,
                    &[(Zoom::Off, "Off"), (Zoom::Medium, "1.5×"), (Zoom::Close, "2×")],
                    |o, v| o.zoom = v,
                    cx,
                ))
                .child(choice(
                    "Clicks",
                    o.click,
                    &[(Click::Off, "Off"), (Click::Ring, "Ring"), (Click::Filled, "Filled")],
                    |o, v| o.click = v,
                    cx,
                ))
                .when(o.click != Click::Off, |d| {
                    d.child(choice(
                        "Color",
                        o.click_color,
                        &[(0x2683ff, "Blue"), (0xffc436, "Gold"), (0xff405c, "Red"), (0x18bd82, "Green")],
                        |o, v| o.click_color = v,
                        cx,
                    ))
                    .child(choice(
                        "Size",
                        o.click_size,
                        &[(16., "Small"), (24., "Medium"), (36., "Large")],
                        |o, v| o.click_size = v,
                        cx,
                    ))
                    .child(choice("Animate clicks", o.animate, TOGGLE, |o, v| o.animate = v, cx))
                }),
            Panel::Settings => group()
                .child(choice(
                    "Countdown",
                    o.countdown,
                    &[(0, "Off"), (3, "3s"), (5, "5s"), (10, "10s")],
                    |o, v| o.countdown = v,
                    cx,
                ))
                .when(!bluesnap_platform::wayland(), |d| {
                    d.child(choice("Live controls", o.top, &[(true, "Above"), (false, "Below")], |o, v| o.top = v, cx))
                })
                .child(note(live_hint))
                .when(!window_source && !cfg!(target_os = "linux"), |d| {
                    d.child(choice("Hide desktop", o.hide_desktop, TOGGLE, |o, v| o.hide_desktop = v, cx))
                }),
        }
    }

    fn camera_note(&self, cx: &Context<CanvasView>) -> Div {
        match self.camera.as_ref() {
            None => note("Choose a shape to start a live camera preview."),
            Some(Viewfinder { error: Some(message), .. }) => group()
                .child(div().text_size(px(12.)).text_color(rgb(DANGER)).child(message.clone()))
                .child(div().id("camera-retry").cursor_pointer().text_color(rgb(LINK)).child("Retry camera").on_click(
                    cx.listener(|view, _, window, cx| {
                        if let Some(setup) = &mut view.recording {
                            setup.stop_camera(window);
                            cx.notify();
                        }
                    }),
                )),
            Some(cam) if cam.frame.is_none() => note("Starting camera…"),
            Some(_) => note("Live preview is on. Choose Off to stop the camera."),
        }
    }

    pub(crate) fn toolbar_bounds(area: Rect, window: &Window) -> Rect {
        let size = window.viewport_size();
        let (sw, sh) = (f32::from(size.width), f32::from(size.height));
        let (width, height) = bar_size(sw);
        let (x, y) = bar_position(area, sw, sh, width, height);
        Rect::new(x, y, width, height)
    }

    pub fn render(
        &mut self,
        rect: Rect,
        toolbar: Rect,
        editor: &Editor,
        back: bool,
        dragging_toolbar: bool,
        moved_toolbar: bool,
        window: &mut Window,
        cx: &mut Context<CanvasView>,
    ) -> Div {
        let is_window = editor.picked_window().is_some();
        let o = cx.global::<AppState>().recorder.options();
        let (sw, sh) = (f32::from(window.viewport_size().width), f32::from(window.viewport_size().height));
        if o.camera == CameraShape::Off {
            self.stop_camera(window);
        } else if self.camera.is_none()
            && let Some(area) = editor.selection()
        {
            self.start_camera(o.camera_edge(area.w as u32, area.h as u32), window, cx);
        }
        let shortcuts = o.shortcuts;
        let Rect { x, y, w: width, h: bar_height } = toolbar;
        let narrow = bar_height > SINGLE_ROW;
        let menu = |kind, label, icon, enabled, cx: &Context<CanvasView>| {
            let active = self.panel == Some(kind) || enabled;
            let arrow = kind == Panel::Keys;
            button(label, active && !arrow)
                .w(px(if arrow { ARROW } else { BUTTON }))
                .child(glyph(icon, if arrow { 14. } else { 19. }, if active { BLUE } else { INK }))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |v, _, _, cx| {
                        cx.stop_propagation();
                        if let Some(rec) = &mut v.recording {
                            rec.panel = (rec.panel != Some(kind)).then_some(kind);
                        }
                        cx.notify();
                    }),
                )
        };
        let audio = |source: AudioSource, cx: &Context<CanvasView>| {
            let index = source as usize;
            let enabled = o.audio[index];
            let show_label = input_width(sw) > INPUTS;
            let (width, tip) = match source {
                AudioSource::Mic => (MIC_WIDTH, if enabled { "Turn off microphone" } else { "Record microphone" }),
                AudioSource::Computer => {
                    (COMPUTER_WIDTH, if enabled { "Turn off computer audio" } else { "Record sound from all apps" })
                }
            };
            let supported = source != AudioSource::Computer || bluesnap_platform::recording::computer_audio_supported();
            let button = button_base(if supported { tip } else { "Computer audio requires macOS 13 or later" })
                .w(px(if show_label { width } else { BUTTON }))
                .gap(px(6.))
                .text_color(rgb(if enabled { LINK } else { INK }))
                .child(glyph(source.icon(enabled), 18., if enabled { BLUE } else { INK }))
                .when(show_label, |b| b.font_weight(FontWeight::MEDIUM).child(source.label()));
            if !supported {
                return button
                    .cursor(gpui::CursorStyle::Arrow)
                    .opacity(0.5)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
            }
            button
                .when(enabled, |b| b.bg(rgb(SELECTED)).hover(|d| d.bg(rgb(0xd6e8ff))))
                .when(!enabled, |b| b.bg(rgb(SOFT)).hover(|d| d.bg(rgb(0xe4e9f0))))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |v, _, _, cx| {
                        cx.stop_propagation();
                        if let Some(rec) = &mut v.recording {
                            rec.dismiss();
                            cx.global_mut::<AppState>().recorder.change(|o| o.audio[index] = !enabled);
                        }
                        cx.notify();
                    }),
                )
        };
        let inputs = div()
            .flex()
            .items_center()
            .flex_none()
            .gap(px(SPACING))
            .when(!narrow, |d| d.child(toolbar::drag_grip(BUTTON, dragging_toolbar, moved_toolbar, cx)))
            .child(
                button(if back { "Back to screenshot  ·  Esc" } else { "Cancel  ·  Esc" }, false)
                    .w(px(BUTTON))
                    .child(glyph(if back { "icons/back.svg" } else { "icons/cancel.svg" }, 18., INK))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|v, _, w, cx| {
                            cx.stop_propagation();
                            v.leave_recorder(w, cx);
                        }),
                    ),
            )
            .child(toolbar::separator())
            .child(audio(AudioSource::Mic, cx))
            .child(audio(AudioSource::Computer, cx))
            .child(menu(
                Panel::Camera,
                "Camera",
                if o.camera == CameraShape::Off { "icons/webcam-off.svg" } else { "icons/webcam.svg" },
                o.camera != CameraShape::Off,
                cx,
            ))
            .when(!bluesnap_platform::wayland(), |d| {
                d.child(menu(
                    Panel::Pointer,
                    "Pointer and clicks",
                    "icons/clicks.svg",
                    o.cursor != Cursor::Normal || o.smooth || o.zoom != Zoom::Off || o.click != Click::Off,
                    cx,
                ))
            })
            .child(menu(Panel::Settings, "Recording options", "icons/adjust.svg", false, cx));
        let keys = div()
            .flex()
            .items_center()
            .flex_none()
            .rounded(px(7.))
            .bg(rgb(if shortcuts { SELECTED } else { SOFT }))
            .child(
                button(
                    if shortcuts { "Hide keyboard shortcuts" } else { "Show keyboard shortcuts in the recording" },
                    false,
                )
                .w(px(KEYS - ARROW - 1.))
                .gap(px(8.))
                .font_weight(FontWeight::MEDIUM)
                .when(shortcuts, |b| b.text_color(rgb(LINK)))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .flex_none()
                        .rounded_full()
                        .w(px(28.))
                        .h(px(16.))
                        .p(px(2.))
                        .bg(rgb(if shortcuts { BLUE } else { 0x8993a4 }))
                        .when(shortcuts, |d| d.justify_end())
                        .child(div().size(px(12.)).rounded_full().bg(white())),
                )
                .child("Show shortcuts")
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|v, _, _, cx| {
                        cx.stop_propagation();
                        if let Some(rec) = &mut v.recording {
                            let mut turned_on = false;
                            cx.global_mut::<AppState>().recorder.change(|o| {
                                o.shortcuts = !o.shortcuts;
                                turned_on = o.shortcuts;
                            });
                            if turned_on && !bluesnap_platform::native().request_shortcut_permission() {
                                rec.panel = Some(Panel::Keys);
                            } else {
                                rec.dismiss();
                            }
                        }
                        cx.notify();
                    }),
                ),
            )
            .child(div().flex_none().w(px(1.)).h(px(18.)).bg(rgb(LINE)))
            .child(menu(Panel::Keys, "Shortcut appearance", "icons/down.svg", shortcuts, cx));
        let actions = div()
            .flex()
            .items_center()
            .flex_none()
            .gap(px(GROUP_GAP))
            .when(!bluesnap_platform::wayland(), |d| d.child(keys))
            .child(
                button_base(if cfg!(target_os = "macos") { "Record  ·  ↩" } else { "Record  ·  Enter" })
                    .w(px(RECORD))
                    .gap(px(7.))
                    .bg(rgb(0xe6384b))
                    .hover(|s| s.bg(rgb(DANGER)))
                    .text_color(white())
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(div().size(px(9.)).rounded_full().bg(white()))
                    .child("Record")
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(|v, _, w, cx| v.start_recording(w, cx))),
            );
        let bar = toolbar::panel()
            .absolute()
            .left(px(x))
            .top(px(y))
            .w(px(width))
            .h(px(bar_height))
            .p(px(INSET))
            .rounded(px(12.))
            .gap(px(GROUP_GAP))
            .when(narrow, |bar| bar.flex_col())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, ev: &gpui::MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.begin_toolbar_drag(ev.position, ev.click_count, window, cx);
                    cx.notify();
                }),
            )
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .child(inputs)
            .child(actions);
        let mut result = div().absolute().size_full().text_color(rgb(INK)).text_size(px(13.));
        let [camera, keys_sample] = samples(o, rect, toolbar);
        if let Some(at) = camera {
            let circle = o.camera == CameraShape::Circle;
            let shell = sample(at)
                .when(circle, |d| d.rounded_full())
                .border_2()
                .border_color(white())
                .bg(rgb(SOFT))
                .shadow_md();
            let camera = self.camera.as_ref();
            let shell = if let Some(frame) = camera.and_then(|c| c.frame.clone()) {
                shell.child(
                    gpui::img(frame).size_full().object_fit(ObjectFit::Fill).when(circle, |img| img.rounded_full()),
                )
            } else if camera.is_some_and(|c| c.error.is_some()) {
                shell.child(glyph("icons/webcam-off.svg", (at.w * 0.4).min(28.), DANGER))
            } else {
                shell.text_color(rgb(LINK)).text_size(px(12.)).child(if at.w >= 108. { "Starting…" } else { "…" })
            };
            result = result.child(shell);
        }
        if let Some(at) = keys_sample {
            let label = if cfg!(target_os = "macos") { "Cmd + C" } else { "Ctrl + C" };
            result = result.child(
                sample(at)
                    .rounded(px(7.))
                    .bg(rgb(if o.light_keys { 0xf4f5f7 } else { 0x191c24 }))
                    .text_color(rgb(if o.light_keys { 0x191c24 } else { 0xffffff }))
                    .text_size(px(o.key_size))
                    .child(label),
            );
        }
        result = result.child(bar);
        let warning = editor.has_shapes();
        if self.panel.is_some() || warning {
            let panel_w = 352_f32.min(sw - 16.);
            let inputs = input_width(sw);
            let grip = if narrow { 0. } else { toolbar::GRIP + SPACING };
            let last_input = if narrow { (width + inputs) / 2. } else { EDGE + grip + inputs } - BUTTON / 2.;
            let pivot = match self.panel {
                Some(Panel::Camera) => last_input - if bluesnap_platform::wayland() { STEP } else { 2. * STEP },
                Some(Panel::Pointer) => last_input - STEP,
                Some(Panel::Keys) => width - EDGE - RECORD - GROUP_GAP - ARROW / 2.,
                Some(Panel::Settings) => last_input,
                Some(Panel::Install | Panel::StillMissing | Panel::Ready) => width - EDGE - RECORD / 2.,
                Some(Panel::TooSmall) | None => width / 2.,
            };
            let (left, above) = panel_position(
                self.panel,
                rect,
                toolbar,
                (sw, sh),
                (x + pivot, panel_w),
                warning,
                [camera, keys_sample],
            );
            let room = if above { y } else { sh - y - bar_height };
            let mut panel = toolbar::panel()
                .absolute()
                .flex_col()
                .items_stretch()
                .w(px(panel_w))
                .p(px(12.))
                .gap(px(8.))
                .left(px(left))
                .when(above, |d| d.bottom(px(sh - y + 8.)))
                .when(!above, |d| d.top(px(y + bar_height + 8.)));
            if let Some(kind) = self.panel {
                panel =
                    panel.child(self.panel_content(kind, is_window, above, live_position_hint(rect, sh, o.top), cx));
            }
            if warning {
                panel = panel.child(note("Screenshot annotations and redactions are excluded from live video."));
            }
            result = result.child(panel.id("record-options").max_h(px((room - 16.).max(36.))).overflow_y_scroll());
        }
        result
    }
}

/// The capture overlay sits above ordinary applications. Explicitly close
/// it when handing off to the browser or the user's terminal.
fn installation_help(rechecked: bool, cx: &Context<CanvasView>) -> Div {
    let custom = bluesnap_platform::live_env_var("BLUESNAP_FFMPEG").is_some();
    let (hint, command) = if custom {
        (
            "The file set in BLUESNAP_FFMPEG is missing or cannot run. Fix or remove this setting, then restart BlueSnap.",
            None,
        )
    } else if cfg!(windows) {
        ("Run this in PowerShell to record MP4s and GIFs.", Some("winget install -e --id Gyan.FFmpeg.Essentials"))
    } else if cfg!(target_os = "macos") {
        ("Use Homebrew in Terminal to record MP4s and GIFs.", Some("brew install ffmpeg"))
    } else {
        ("Install FFmpeg with libx264 to enable MP4 and GIF recording.", None)
    };
    let check = div()
        .id("check-ffmpeg")
        .text_color(rgb(LINK))
        .text_size(px(12.))
        .cursor_pointer()
        .child("Check again")
        .on_click(cx.listener(|v, _, _, cx| {
            if let Some(setup) = &mut v.recording {
                setup.panel = Some(if media::ffmpeg_path().is_some() { Panel::Ready } else { Panel::StillMissing });
                cx.notify();
            }
        }));
    let title = if rechecked { "FFmpeg still unavailable" } else { "Set up FFmpeg to record" };
    let mut help = group()
        .gap(px(9.))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(div().font_weight(FontWeight::SEMIBOLD).child(title))
                .child(check),
        )
        .child(div().child(hint));
    let mut actions = div().flex().flex_wrap().gap(px(8.)).child(
        widgets::action("Open setup guide", command.is_none()).flex_grow(1.).child("Open setup guide").on_click(
            cx.listener(|view, _, window, cx| {
                view.finish(Finish::Cancel, window, cx);
                cx.open_url("https://github.com/KevinWang15/bluesnap#install-ffmpeg");
            }),
        ),
    );
    if let Some(command) = command {
        help = help.child(div().rounded(px(6.)).bg(rgb(SOFT)).p(px(8.)).text_size(px(12.)).child(command));
        actions = actions.child(
            widgets::action("Copy command", true)
                .flex_grow(1.)
                .child(glyph("icons/copy.svg", 15., 0xffffff))
                .child("Copy command")
                .on_click(cx.listener(move |view, _, window, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(command.to_owned()));
                    view.finish(Finish::Cancel, window, cx);
                })),
        );
    }
    help.child(actions).child(note(if command.is_some() {
        "Either button closes this capture. After setup, choose Record Screen again."
    } else {
        "Opening the guide closes this capture."
    }))
}

fn sample(at: Rect) -> Div {
    div()
        .absolute()
        .left(px(at.x))
        .top(px(at.y))
        .w(px(at.w))
        .h(px(at.h))
        .overflow_hidden()
        .flex()
        .items_center()
        .justify_center()
}

// Preview the live camera and the shortcut sample in their chosen corners. When
// the toolbar is inside a full-screen capture, lift the samples above it.
fn samples(o: Options, area: Rect, bar: Rect) -> [Option<Rect>; 2] {
    let (w, h) = (area.w as u32, area.h as u32);
    let camera = (o.camera != CameraShape::Off).then(|| {
        let side = o.camera_edge(w, h);
        let (x, y) = o.camera_position.origin(w, h, side, side);
        Rect::new(area.x + x as f32, area.y + y as f32, side as f32, side as f32)
    });
    let (kw, kh) = (o.key_size * 4.5, o.key_size * 1.75);
    let keys = (o.shortcuts && kw < area.w && kh < area.h).then(|| {
        let (x, y) = o.shortcut_origin(w, h, kw.ceil() as u32, kh.ceil() as u32);
        Rect::new(area.x + x as f32, area.y + y as f32, kw, kh)
    });
    let mut overlays = [camera, keys];
    let lift = overlays
        .iter()
        .flatten()
        .filter(|r| r.intersect(&bar).is_some())
        .map(|r| r.bottom() + GAP - bar.y)
        .fold(0., f32::max);
    for r in overlays.iter_mut().flatten() {
        if r.bottom() > area.center().y {
            r.y = (r.y - lift).max(area.y);
        }
    }
    overlays
}

fn live_position_hint(area: Rect, height: f32, top: bool) -> &'static str {
    // 44 px live bar and 12 px of space between it and the recording.
    let up = area.y >= 56.;
    let down = height - area.bottom() >= 56.;
    #[cfg(target_os = "linux")]
    if bluesnap_platform::wayland() {
        return "Switch to BlueSnap to stop. If controls stay visible, move them outside the recording.";
    }
    #[cfg(target_os = "linux")]
    if !bluesnap_platform::demo_mode() && !(up || down) {
        return "Controls start minimized. Switch to BlueSnap to stop recording.";
    }
    if up != down && top != up {
        return if up { "Only the space above fits the controls." } else { "Only the space below fits the controls." };
    }
    match (controls::above(top, up, down), up || down) {
        (true, true) => "Controls will appear above the recording.",
        (false, true) => "Controls will appear below the recording.",
        (true, false) => "Controls will float at the top of the screen.",
        (false, false) => "Controls will float at the bottom of the screen.",
    }
}

fn panel_position(
    kind: Option<Panel>,
    area: Rect,
    bar: Rect,
    (sw, sh): (f32, f32),
    (anchor, width): (f32, f32),
    warning: bool,
    samples: [Option<Rect>; 2],
) -> (f32, bool) {
    // Reserve the expanded height so choosing a shape or enabling click
    // effects never moves the menu to the opposite side of its button.
    let height = match kind {
        Some(Panel::Camera) => 162.,
        Some(Panel::Keys) => 246.,
        Some(Panel::Pointer) => 286.,
        Some(Panel::Settings) => 166.,
        _ => 200.,
    } + if warning { 52. } else { 0. };
    let below = sh - bar.bottom();
    let above = if bar.bottom() <= area.y && bar.y >= height + 16. {
        true
    } else if bar.y >= area.bottom() && below >= height + 16. {
        false
    } else {
        bar.y > below
    };
    let clamp = |x: f32| x.clamp(8., (sw - width - 8.).max(8.));
    let preferred = clamp(anchor - width / 2.);
    let y = if above { bar.y - height - 8. } else { bar.bottom() + 8. };
    // If the panel has to cover part of the selection, choose the nearest
    // horizontal position clear of both live samples.
    let overlaps = |x| {
        let rect = Rect::new(x, y, width, height);
        samples.iter().flatten().filter_map(|s| s.inflate(8.).intersect(&rect)).map(|r| r.w * r.h).sum::<f32>()
    };
    let mut best = preferred;
    for sample in samples.iter().flatten() {
        for x in [clamp(sample.x - width - 8.), clamp(sample.right() + 8.)] {
            if (overlaps(x), (x - preferred).abs()) < (overlaps(best), (best - preferred).abs()) {
                best = x;
            }
        }
    }
    (best, above)
}

fn bar_position(r: Rect, width: f32, height: f32, bar_width: f32, bar_height: f32) -> (f32, f32) {
    let x = (r.x + (r.w - bar_width) / 2.).clamp(8., (width - bar_width - 8.).max(8.));
    let space_below = height - r.bottom();
    let space_above = r.y;
    let y = if r.bottom() + GAP + bar_height <= height {
        r.bottom() + GAP
    } else if r.y >= GAP + bar_height {
        r.y - GAP - bar_height
    } else if space_below >= bar_height && (space_above < bar_height || space_below >= space_above) {
        (height - bar_height).max(r.bottom())
    } else if space_above >= bar_height {
        0.
    } else {
        (height - GAP - bar_height).max(0.)
    };
    (x.round(), y.round())
}

fn button_base(label: &'static str) -> Stateful<Div> {
    div()
        .id(label)
        .h(px(BUTTON))
        .whitespace_nowrap()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .tooltip(toolbar::tooltip(label))
        .rounded(px(7.))
}

fn button(label: &'static str, active: bool) -> Stateful<Div> {
    button_base(label)
        .when(active, |d| d.bg(rgb(SELECTED)).text_color(rgb(BLUE)))
        .when(!active, |d| d.hover(|s| s.bg(rgba(0x0000000f))))
}

fn group() -> Div {
    div().flex().flex_col().gap(px(5.)).flex_none()
}
fn note(label: &'static str) -> Div {
    div().text_size(px(12.)).text_color(rgb(MUTED)).child(label)
}

fn position_picker(value: Position, change: fn(&mut Options, Position), cx: &Context<CanvasView>) -> Div {
    let mut buttons = widgets::segments();
    for (i, &(position, label, path)) in POSITIONS.iter().enumerate() {
        let selected = position == value;
        buttons = buttons.child(
            widgets::segment("position", i, selected)
                .w(px(42.))
                .tooltip(toolbar::tooltip(label))
                .child(glyph(path, 22., if selected { LINK } else { MUTED }))
                .on_click(cx.listener(move |view, _, _, cx| {
                    if view.recording.is_some() {
                        cx.global_mut::<AppState>().recorder.change(|o| change(o, position));
                        cx.notify();
                    }
                })),
        );
    }
    row("Position").child(buttons)
}

fn choice<T: Copy + PartialEq + 'static>(
    title: &'static str,
    value: T,
    items: &[(T, &'static str)],
    change: fn(&mut Options, T),
    cx: &Context<CanvasView>,
) -> Div {
    widgets::choices(title, value, items, cx, move |view, v, _, cx| {
        if view.recording.is_some() {
            cx.global_mut::<AppState>().recorder.change(|o| change(o, v));
            cx.notify();
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlay_picker_covers_all_four_corners_in_reading_order() {
        use gpui::AssetSource;

        let corners = [(10, 10), (620, 10), (10, 270), (620, 270)];
        assert_eq!(POSITIONS.len(), corners.len());
        for (&(position, label, path), expected) in POSITIONS.iter().zip(corners) {
            assert_eq!(position.origin(700, 350, 70, 70), expected, "{label}");
            assert!(crate::assets::Assets.load(path).unwrap().is_some(), "{path}");
        }
    }

    #[test]
    fn menus_leave_the_shortcut_and_camera_visible() {
        let area = Rect::new(365., 128., 550., 310.);
        let bar = Rect::new(303., 448., 675., 48.);
        let options = Options {
            camera: CameraShape::Circle,
            shortcuts: true,
            key_position: Position::BottomRight,
            ..Options::default()
        };
        let overlays = samples(options, area, bar);
        let [Some(cam), Some(label)] = overlays else { panic!("missing preview") };
        assert!(label.bottom() < cam.y);
        for height in [720., 640.] {
            let (left, above) =
                panel_position(Some(Panel::Keys), area, bar, (1280., height), (856., 352.), false, overlays);
            let top = if above { bar.y - 206. } else { bar.bottom() + 8. };
            let panel = Rect::new(left, top, 352., 198.);
            assert!(panel.bottom() <= height && top >= 0.);
            assert!(panel.intersect(&cam).is_none());
            assert!(panel.intersect(&label).is_none());
        }
    }

    #[test]
    fn narrow_toolbar_keeps_both_action_buttons_in_view() {
        let (w, h) = bar_size(320.);
        assert!(w <= 304.);
        assert!(w >= ACTIONS.max(INPUTS) + 2. * EDGE);
        assert_eq!(h, 2. * BUTTON + GROUP_GAP + 2. * EDGE);
        for viewport in 320..1000 {
            let available = viewport as f32;
            let (width, _) = bar_size(available);
            assert!(width >= input_width(available) + 2. * EDGE);
            assert!(width + 16. <= available);
        }
        let (wide, single_row) = bar_size(1000.);
        assert_eq!(bar_size(wide + 15.).1, h);
        assert_eq!(bar_size(wide + 16.).1, single_row);
    }

    #[test]
    fn toolbar_stays_near_selection_and_inside_the_display() {
        let (w, h) = bar_size(1200.);
        assert_eq!(h, BUTTON + 2. * EDGE);
        let place = |r| bar_position(r, 1200., 800., w, h);
        assert_eq!(place(Rect::new(0., 0., 1200., 800.)), ((600. - w / 2.).round(), 790. - h));
        assert_eq!(place(Rect::new(0., 10., 200., 300.)), (8., 320.));
        assert_eq!(place(Rect::new(1100., 700., 100., 100.)), (1192. - w, 690. - h));
        assert_eq!(place(Rect::new(420., 210., 100., 150.)), ((470. - w / 2.).round(), 370.));
        // Snug outside below (e.g. maximized window above a 48px taskbar) and snug outside above.
        assert_eq!(place(Rect::new(0., 0., 1200., 800. - h)), ((600. - w / 2.).round(), 800. - h));
        assert_eq!(place(Rect::new(0., h + 2., 1200., 800. - h - 2.)), ((600. - w / 2.).round(), 0.));
    }
}
