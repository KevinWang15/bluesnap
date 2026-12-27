//! First-class reusable canvas surface (`CanvasView`): renders and drives an
//! [`Editor`] across both the full-screen Capture overlay (`Surface::Capture`)
//! and the multi-image resizable-canvas Composition Editor (`Surface::Editor`).

use std::collections::HashSet;
use std::ops::Range;
use std::sync::Arc;

use bluesnap_core::layout::{
    PanelLayout, place_panels, place_panels_at, place_size_label, place_style_bar, place_toast,
};
use bluesnap_core::reading_order::join_lines;
use bluesnap_core::render::to_rgba_straight;
use bluesnap_core::shape::Shape;
use bluesnap_core::{
    Composition, CursorKind, Editor, ImageId, LayerOrder, MAX_BACKDROP_PADDING, MAX_CARD_RADIUS, Pixmap,
    Rect as PxRect, RightClick, SelectionMode, THEME_BLUE, TextKey, VisualBand, backdrop_cover_rect,
    card_shadow_specs,
};
use bluesnap_platform::{DisplayInfo, Platform};
use gpui::components::{ComponentSize, InputEvent, InputState};
use gpui::{
    App, AppContext, BorderStyle, Bounds, BoxShadow, ClipboardItem, ContentMask, Context, Corners, CursorStyle,
    Deferred, DispatchPhase, DisplayId, ElementInputHandler, Entity, EntityInputHandler, FocusHandle, Focusable,
    Hitbox, HitboxBehavior, Hsla, InteractiveElement, IntoElement, KeyDownEvent, ModifiersChangedEvent, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement, Pixels, Point, Render, RenderImage, ScrollEvent,
    Styled, Subscription, Task, UTF16Selection, Window, canvas, deferred, div, fill, point, px, quad, rgb, rgba,
    size, transparent_black, white,
};

use crate::AppState;
use crate::background_panel::{self, BackgroundThumbs, BgSlider};
use crate::capture::{CaptureMode, CapturedSlice};
use crate::clipboard::{CopyContent, EditorClipboard, Paste};
use crate::gpu_image::{BackdropCache, ImageAtlasCache, ImageTiles, LayerBandPool, LayerKey, SpotlightCache, paint_tiles};
use crate::output::{self, Finish};
use crate::text_field::{byte_to_utf16, range_from_utf16, range_to_utf16, truncate_chars, utf16_to_byte};
use crate::toast::{self, Toast};
use crate::theme;
use crate::toolbar::{self, Action, hsla};
use crate::viewport::Viewport;

type BackdropTexture = ((u32, u32), Arc<RenderImage>);

const BORDER: f32 = 2.0;
const HANDLE_RADIUS: f32 = 4.0;
const PANEL_GAP: f32 = 8.0;
const DOC_INSET: f32 = 12.0;
const CANVAS_MARGIN: f32 = 36.0;
const LAYER_SNAP: f32 = 512.0;

/// Explicit z-order for floating overlays in [`CanvasView`], from back to front.
/// Applied via [`gpui::deferred`] so visual paint order, hit-testing, and mouse
/// occlusion follow this hierarchy regardless of child insertion order.
/// (GPUI always paints tooltips above all deferred layers.)
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[repr(usize)]
enum OverlayLayer {
    SizeBadge = 10,
    Loupe = 20,
    Sidebar = 25,
    Toolbar = 30,
    PermissionBanner = 40,
    Menu = 50,
    Toast = 60,
}

fn overlay(layer: OverlayLayer, element: impl IntoElement) -> Deferred {
    deferred(element).with_priority(layer as usize)
}

/// Measure the same card we paint so its digits, font and padding all count
/// when choosing between an outside label and an inset one.
fn size_badge(label: String, selection: PxRect, screen: PxRect, panels: Option<PanelLayout>) -> impl IntoElement {
    let mut badge = theme::card()
        .px(px(6.0))
        .py(px(1.0))
        .rounded(px(5.0))
        .text_color(rgb(theme::LINK))
        .text_size(px(12.0))
        .whitespace_nowrap()
        .child(label)
        .into_any_element();
    canvas(
        move |_, window, cx| {
            let space = size(gpui::AvailableSpace::MaxContent, gpui::AvailableSpace::MaxContent);
            let measured = badge.layout_as_root(space, window, cx);
            let dims = (f32::from(measured.width), f32::from(measured.height));
            let at = place_size_label(selection, screen, dims, panels, PANEL_GAP);
            badge.prepaint_at(point(px(at.x), px(at.y)), window, cx);
            badge
        },
        |_, mut badge, window, cx| badge.paint(window, cx),
    )
    .absolute()
    .size_full()
}

/// Vertical origin for a dropdown menu attached to a bar at `bar_y` (`bar_h` tall).
/// When `prefer_above` is `true` (e.g. a Capture style bar sitting above the main
/// toolbar), opens upward first so the menu doesn't cover the toolbar below.
fn menu_y(bar_y: f32, bar_h: f32, menu_h: f32, win_h: f32, prefer_above: bool) -> f32 {
    const GAP: f32 = 4.0;
    const MARGIN: f32 = 8.0;
    let below = bar_y + bar_h + GAP;
    let above = bar_y - menu_h - GAP;
    if prefer_above {
        if above >= MARGIN {
            above
        } else {
            below.min(win_h - menu_h - MARGIN).max(MARGIN)
        }
    } else if below + menu_h <= win_h - MARGIN {
        below
    } else {
        above.max(MARGIN)
    }
}

pub enum Surface {
    Capture {
        display: DisplayInfo,
        gpui_display: DisplayId,
        windows: Vec<bluesnap_platform::CapturedWindow>,
        permission_url: Option<&'static str>,
        mode: CaptureMode,
        screenshot: ImageTiles,
    },
    Editor {
        images: ImageAtlasCache,
        backdrop: BackdropCache,
        bg_panel_open: bool,
        bg_more_gradients: bool,
        bg_thumbs: BackgroundThumbs,
        /// Scroll offset from the centered fit origin, in logical window pixels.
        pan: Point<f32>,
        /// Custom zoom multiplier (`None` = auto-fit within the workspace).
        zoom_override: Option<f32>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RedactionSource {
    document: u64,
    revision: u64,
}

impl RedactionSource {
    fn current(document: u64, editor: &Editor) -> Option<Self> {
        Some(Self { document, revision: editor.settled_content_revision()? })
    }

    fn update(
        self, view: &gpui::WeakEntity<CanvasView>, cx: &mut gpui::AsyncWindowContext,
        apply: impl FnOnce(&mut CanvasView, &mut Window, &mut Context<CanvasView>),
    ) -> bool {
        view.update_in(cx, |view, window, cx| {
            if self.document != view.document_generation {
                return false;
            }
            if view.editor.settled_content_revision() != Some(self.revision) {
                let toast = Toast::new(toast::Kind::Info, "Selection or image changed")
                    .detail("Run Auto again to check the current image.");
                view.auto_finished(toast, window, cx);
                return false;
            }
            apply(view, window, cx);
            true
        }).unwrap_or(false)
    }
}

#[derive(Clone, Copy, Debug)]
struct ToolbarDrag {
    start: bluesnap_core::Point,
    origin: bluesnap_core::Point,
    moved: bool,
}

pub struct CanvasView {
    editor: Editor,
    surface: Surface,
    focus: FocusHandle,
    layers: LayerBandPool,
    spotlight: SpotlightCache,
    viewport: Viewport,
    top_bar: f32,
    finished: bool,
    pub(crate) recording: Option<crate::recording::Setup>,
    toast: Option<Toast>,
    ocr: Option<Task<()>>,
    auto: Option<Task<()>>,
    loupe: crate::loupe::Loupe,
    text_menu: bool,
    align_menu: bool,
    bg_menu: Option<Point<f32>>,
    bg_hex_input: Entity<InputState>,
    _bg_hex_sub: Subscription,
    refocus_canvas: bool,
    text_previews: Option<(bluesnap_core::Color, f32, Vec<toolbar::TextPreview>)>,
    slider: Option<(bluesnap_core::Tool, f32, f32)>,
    bg_slider: Option<(BgSlider, f32)>,
    /// User-dragged floating toolbar position (top-left, logical window px) in Capture mode.
    toolbar_pos: Option<bluesnap_core::Point>,
    /// Selection rect that `toolbar_pos` was dragged for; changing/clearing it resets placement.
    toolbar_anchor_sel: Option<PxRect>,
    toolbar_drag: Option<ToolbarDrag>,
    canvas_hovered: bool,
    /// Distinguishes documents opened successively in the same window.
    document_generation: u64,
}

fn short_error(e: &anyhow::Error) -> String {
    truncate_chars(&format!("{e:#}"), 200)
}

fn plural(n: usize, noun: &str) -> String {
    if n == 1 { format!("1 {noun}") } else { format!("{n} {noun}s") }
}

fn hosts(settings: &bluesnap_ai::AiSettings) -> String {
    let host = |e: &bluesnap_ai::Endpoint| {
        let url = e.url.trim();
        let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
        rest.split(['/', '?']).next().unwrap_or(rest).to_string()
    };
    let mut hosts: Vec<String> = [settings.llm(), settings.decisions()].into_iter().flatten().map(host).collect();
    hosts.dedup();
    hosts.join(" and ")
}

fn permission_banner(url: &'static str, cx: &mut Context<CanvasView>) -> impl IntoElement {
    div().absolute().top(px(16.0)).left_0().right_0().flex().justify_center().child(
        theme::card()
            .flex()
            .items_center()
            .gap(px(12.0))
            .px(px(14.0))
            .py(px(10.0))
            .text_size(px(13.0))
            .occlude()
            .child("bluesnap needs Screen Recording permission to capture windows. Grant it, then restart bluesnap.")
            .child(
                div()
                    .px(px(10.0))
                    .py(px(4.0))
                    .rounded(px(5.0))
                    .bg(hsla(THEME_BLUE))
                    .text_color(white())
                    .cursor_pointer()
                    .child("Open Settings")
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            this.finish(Finish::Cancel, window, cx);
                            cx.open_url(url);
                        }),
                    ),
            ),
    )
}

impl CanvasView {
    pub fn new(editor: Editor, surface: Surface, cx: &mut Context<Self>) -> Self {
        match &surface {
            Surface::Capture { mode, .. } => {
                let is_for_editor = *mode == CaptureMode::ForEditor;
                cx.on_release(move |this, cx| {
                    log::debug!("capture overlay released");
                    cx.global_mut::<AppState>().overlay = None;
                    // Safety net: if closed externally (e.g. Alt+F4) before `finish`
                    // handled `ForEditor`, always un-hide the Editor window.
                    if is_for_editor && !this.finished {
                        cx.defer(crate::editor_window::restore_if_hidden);
                    }
                })
                .detach();
            }
            // `new_editor` attaches window-scoped activation and release hooks.
            Surface::Editor { .. } => {}
        }
        cx.background_executor()
            .spawn(async {
                if let Err(e) = bluesnap_platform::native().prewarm_text_recognition() {
                    log::warn!("text recognition prewarm failed: {e:#}");
                }
            })
            .detach();
        let viewport = Viewport::native(editor.scale());
        let bg_hex_input = cx.new(|cx| {
            InputState::new(cx)
                .size(ComponentSize::Xs)
                .placeholder("#FFFFFF")
                .max_length(11)
        });
        let _bg_hex_sub = cx.subscribe(&bg_hex_input, Self::on_bg_hex_event);
        let recording = matches!(surface, Surface::Capture { mode: CaptureMode::Record, permission_url: None, .. })
            .then(crate::recording::Setup::new);
        Self {
            editor,
            surface,
            recording,
            focus: cx.focus_handle(),
            layers: LayerBandPool::default(),
            spotlight: SpotlightCache::default(),
            viewport,
            top_bar: 0.0,
            finished: false,
            toast: None,
            ocr: None,
            auto: None,
            loupe: Default::default(),
            text_menu: false,
            align_menu: false,
            bg_menu: None,
            bg_hex_input,
            _bg_hex_sub,
            refocus_canvas: false,
            text_previews: None,
            slider: None,
            bg_slider: None,
            toolbar_pos: None,
            toolbar_anchor_sel: None,
            toolbar_drag: None,
            canvas_hovered: true,
            document_generation: 0,
        }
    }

    pub fn new_editor(editor: Editor, window: &mut Window, cx: &mut Context<Self>) -> Self {
        theme::apply(window);
        let handle = window.window_handle();
        cx.observe_window_activation(window, move |_, window, cx| {
            if window.is_window_active() {
                crate::editor_window::mark_active(handle, cx);
            }
        })
        .detach();
        cx.on_release(move |_, cx| {
            log::debug!("editor window released");
            crate::editor_window::unregister(handle, cx);
        })
        .detach();
        Self::new(
            editor,
            Surface::Editor {
                images: ImageAtlasCache::default(),
                backdrop: BackdropCache::default(),
                bg_panel_open: false,
                bg_more_gradients: false,
                bg_thumbs: BackgroundThumbs::default(),
                pan: Point { x: 0.0, y: 0.0 },
                zoom_override: None,
            },
            cx,
        )
    }

    pub fn editor(&self) -> &Editor {
        &self.editor
    }

    pub fn editor_mut(&mut self) -> &mut Editor {
        &mut self.editor
    }

    pub fn focus_handle(&self) -> &FocusHandle {
        &self.focus
    }

    /// Appends a newly captured slice into this Editor session.
    pub fn append_slice(&mut self, image: Pixmap, scale: f32, shapes: Vec<Shape>, window: &mut Window, cx: &mut Context<Self>) {
        if self.editor.append_slice(image, scale, shapes).is_none() {
            return self.show_toast(Toast::new(toast::Kind::Error, "Image exceeds the editable canvas limits"), window, cx);
        }
        self.show_toast(
            Toast::new(toast::Kind::Done, "Added to editor").detail("Drag to arrange, drag handles to resize, or drag canvas edges."),
            window,
            cx,
        );
    }

    /// Replaces the entire composition (e.g. when loading a `.bs` file).
    pub fn replace_composition(&mut self, comp: Composition, window: &mut Window, cx: &mut Context<Self>) {
        self.document_generation += 1;
        self.auto = None;
        self.ocr = None;
        self.toast = None;
        self.editor.replace_composition(comp);
        self.bg_menu = None;
        self.text_menu = false;
        self.align_menu = false;
        if let Surface::Editor { images, backdrop, pan, zoom_override, .. } = &mut self.surface {
            images.clear(window);
            backdrop.drop_image(window);
            *pan = Point { x: 0.0, y: 0.0 };
            *zoom_override = None;
        }
        self.layers.clear(window);
        self.spotlight.drop_image(window);
        cx.notify();
    }

    fn is_capture(&self) -> bool {
        matches!(self.surface, Surface::Capture { .. })
    }

    fn capture_mode(&self) -> Option<CaptureMode> {
        match self.surface {
            Surface::Capture { mode, .. } => Some(mode),
            Surface::Editor { .. } => None,
        }
    }

    fn toolbar_groups(&self) -> &'static [&'static [Action]] {
        match &self.surface {
            Surface::Capture { mode: CaptureMode::Standard | CaptureMode::Record, .. } => toolbar::CAPTURE_TOOLBAR,
            Surface::Capture { mode: CaptureMode::ForEditor, .. } => toolbar::CAPTURE_FOR_EDITOR_TOOLBAR,
            Surface::Editor { .. } => toolbar::EDITOR_TOOLBAR,
        }
    }

    fn toolbar_mode(&self) -> toolbar::ToolbarMode {
        match &self.surface {
            Surface::Capture { mode: CaptureMode::Standard | CaptureMode::Record, .. } => toolbar::ToolbarMode::Capture,
            Surface::Capture { mode: CaptureMode::ForEditor, .. } => toolbar::ToolbarMode::CaptureForEditor,
            Surface::Editor { .. } => toolbar::ToolbarMode::Editor,
        }
    }

    /// Height of the Editor's top bar mask and click guard; expands when the
    /// style bar wraps to a second row in narrow windows so scrolled canvas
    /// pixels never peek behind row 2 (while leaving room above `base_y`).
    fn editor_top_bar(&self, width: f32) -> f32 {
        let (tw, th) = toolbar::panel_size(toolbar::EDITOR_TOOLBAR, 0.0);
        let single = DOC_INSET + th + DOC_INSET / 2.0;
        let max_w = (width - 2.0 * DOC_INSET).max(200.0);
        let Some((sw, sh)) = self.style_panel_size(max_w) else {
            return single;
        };
        let beside = DOC_INSET + tw + PANEL_GAP;
        if beside + sw + DOC_INSET <= width && sh <= th {
            single
        } else {
            DOC_INSET + th + PANEL_GAP + sh + 2.0
        }
    }

    pub fn is_background_panel_open(&self) -> bool {
        matches!(self.surface, Surface::Editor { bg_panel_open: true, .. })
    }

    fn sidebar_inset(&self) -> f32 {
        if self.is_background_panel_open() { DOC_INSET + background_panel::SIDEBAR_W } else { 0.0 }
    }

    fn sidebar_bounds(&self, window: &Window) -> Option<(f32, f32, f32, f32)> {
        if !self.is_background_panel_open() {
            return None;
        }
        let top = self.top_bar + 4.0;
        let h = (f32::from(window.viewport_size().height) - top - DOC_INSET).max(120.0);
        Some((DOC_INSET, top, background_panel::SIDEBAR_W, h))
    }

    pub fn toggle_background_panel(&mut self) {
        if let Surface::Editor { bg_panel_open, .. } = &mut self.surface {
            *bg_panel_open = !*bg_panel_open;
        }
    }

    pub fn toggle_more_gradients(&mut self) {
        if let Surface::Editor { bg_more_gradients, .. } = &mut self.surface {
            *bg_more_gradients = !*bg_more_gradients;
        }
    }

    pub fn choose_background_preset(&mut self, id: &'static str) {
        if let Some(preset) = background_panel::find_preset(id)
            && let Some(asset) = preset.asset()
        {
            self.editor.set_backdrop_image(asset, Some(id.to_owned()));
        }
    }

    pub fn choose_sidebar_plain_color(&mut self, color: bluesnap_core::Color) {
        self.editor.set_plain_background(color, true);
    }

    pub fn pick_sidebar_custom_color(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let initial = self.editor.background_color().unwrap_or(bluesnap_core::Color::rgb(0xFFFFFF));
        let owner = bluesnap_platform::window_ref(window).ok();
        let entity = cx.entity();
        cx.defer(move |cx| {
            cx.activate(true);
            let platform = bluesnap_platform::native();
            cx.spawn(async move |cx| {
                match platform.color_dialog(owner, initial) {
                    Ok(Some(color)) => {
                        cx.update(|cx| {
                            entity.update(cx, |this, cx| {
                                this.editor.set_plain_background(color, true);
                                cx.notify();
                            });
                        });
                    }
                    Ok(None) => {}
                    Err(e) => log::error!("color dialog failed: {e:#}"),
                }
            })
            .detach();
        });
    }

    pub fn pick_custom_wallpaper(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(target) = window.window_handle().downcast::<CanvasView>() {
            let owner = bluesnap_platform::window_ref(window).ok();
            cx.defer(move |cx| crate::editor_window::prompt_custom_wallpaper(target, owner, cx));
        }
    }

    pub fn press_bg_slider(&mut self, which: BgSlider, panel_left: f32, x: Pixels) {
        self.editor.begin_continuous_edit();
        self.bg_slider = Some((which, panel_left));
        self.drag_bg_slider(x);
    }

    fn drag_bg_slider(&mut self, x: Pixels) {
        let Some((which, panel_left)) = self.bg_slider else { return };
        let t = background_panel::slider_value(panel_left, f32::from(x));
        match which {
            BgSlider::Padding => self.editor.set_backdrop_padding(t * MAX_BACKDROP_PADDING),
            BgSlider::Corners => self.editor.set_card_corner_radius(t * MAX_CARD_RADIUS),
            BgSlider::Shadow => self.editor.set_card_shadow(t),
        }
    }

    fn fit_zoom(&self, window: &Window) -> (f32, f32) {
        let native = Viewport::native(window.scale_factor());
        let win = window.viewport_size();
        let (w, h) = (f32::from(win.width), f32::from(win.height));
        let top = DOC_INSET + toolbar::panel_size(toolbar::EDITOR_TOOLBAR, 0.0).1 + DOC_INSET;
        let ws_w = (w - self.sidebar_inset()).max(64.0);
        let avail_w = (ws_w - 2.0 * CANVAS_MARGIN).max(64.0);
        let avail_h = (h - top - 2.0 * CANVAS_MARGIN).max(64.0);
        let canvas = self.editor.screen();
        let fit_w = avail_w / canvas.w.max(1.0);
        // Tall scrolling screenshots fit width so text remains readable and scrollable;
        // regular compositions fit both width and height so all 4 canvas edges show.
        let fit = if canvas.h > canvas.w * 2.2 { fit_w } else { fit_w.min(avail_h / canvas.h.max(1.0)) };
        (native.zoom.min(fit).max(0.02), top)
    }

    fn layout(&mut self, window: &Window) {
        let native = Viewport::native(window.scale_factor());
        let win_w = f32::from(window.viewport_size().width);
        let editor_top_bar = (!self.is_capture()).then(|| self.editor_top_bar(win_w));
        let sidebar = self.sidebar_inset();
        match &mut self.surface {
            Surface::Capture { .. } => {
                self.viewport = native;
                // A shared Wayland window can be larger than the local
                // output. Fit the picker, retaining native pixels for export.
                if bluesnap_platform::wayland() {
                    let screen = self.editor.screen();
                    let win_h = f32::from(window.viewport_size().height);
                    let zoom = native.zoom.min(win_w / screen.w).min(win_h / screen.h).max(0.01);
                    self.viewport = Viewport {
                        zoom,
                        origin: point(px((win_w - screen.w * zoom) / 2.), px((win_h - screen.h * zoom) / 2.)),
                    };
                }
            }
            Surface::Editor { pan, zoom_override, .. } => {
                self.top_bar = editor_top_bar.unwrap_or(0.0);
                // Freeze the viewport while dragging a canvas edge so Left/Top
                // edge drags never fight coordinate re-centering mid-drag.
                if self.editor.is_resizing_canvas() {
                    self.editor.set_ui_scale(self.viewport.ui_scale());
                    return;
                }
                let win = window.viewport_size();
                let (w, h) = (f32::from(win.width), f32::from(win.height));
                let top = DOC_INSET + toolbar::panel_size(toolbar::EDITOR_TOOLBAR, 0.0).1 + DOC_INSET;
                let canvas = self.editor.screen();
                let ws_w = (w - sidebar).max(64.0);
                let avail_w = (ws_w - 2.0 * CANVAS_MARGIN).max(64.0);
                let avail_h = (h - top - 2.0 * CANVAS_MARGIN).max(64.0);
                let fit_w = avail_w / canvas.w.max(1.0);
                let fit = if canvas.h > canvas.w * 2.2 { fit_w } else { fit_w.min(avail_h / canvas.h.max(1.0)) };
                let default_zoom = native.zoom.min(fit).max(0.02);
                let zoom = zoom_override.unwrap_or(default_zoom).clamp(0.02, native.zoom * 4.0);

                let (cw, ch) = (canvas.w * zoom, canvas.h * zoom);
                let base_x = sidebar + ((ws_w - cw) / 2.0).max(CANVAS_MARGIN);
                let base_y = if ch <= avail_h { top + (avail_h + 2.0 * CANVAS_MARGIN - ch) / 2.0 } else { top + CANVAS_MARGIN };

                let max_pan_x = (cw + 2.0 * CANVAS_MARGIN - ws_w).max(0.0);
                let max_pan_y = (top + ch + CANVAS_MARGIN - h).max(0.0);
                pan.x = pan.x.clamp(-CANVAS_MARGIN, max_pan_x + CANVAS_MARGIN);
                pan.y = pan.y.clamp(-CANVAS_MARGIN, max_pan_y + CANVAS_MARGIN);

                self.viewport = Viewport { origin: point(px(base_x - pan.x), px(base_y - pan.y)), zoom };
            }
        }
        self.editor.set_ui_scale(self.viewport.ui_scale());
    }

    fn layer_clip(&self, window: &Window) -> PxRect {
        let screen = self.editor.active_canvas_rect();
        match self.surface {
            Surface::Capture { .. } => screen,
            Surface::Editor { .. } => {
                let v = self.viewport.visible_image_rect(window.viewport_size());
                let x0 = ((v.x - v.w) / LAYER_SNAP).floor() * LAYER_SNAP;
                let y0 = ((v.y - v.h) / LAYER_SNAP).floor() * LAYER_SNAP;
                let x1 = ((v.right() + v.w) / LAYER_SNAP).ceil() * LAYER_SNAP;
                let y1 = ((v.bottom() + v.h) / LAYER_SNAP).ceil() * LAYER_SNAP;
                PxRect::from_edges(x0.max(screen.x), y0.max(screen.y), x1.min(screen.right()), y1.min(screen.bottom()))
            }
        }
    }

    fn sync_gpu_resources(&mut self, window: &mut Window) -> (Vec<SceneBand>, Option<BackdropTexture>) {
        let clip = self.layer_clip(window);
        // GPUI snaps each sprite's origin and size to device pixels. At a
        // fractional zoom, a single texture preserves the band's sampling grid.
        let device_zoom = f64::from(self.viewport.zoom) * f64::from(window.scale_factor());
        let split = device_zoom.fract() == 0.0;
        let window_bounds = Bounds::new(point(px(0.), px(0.)), window.viewport_size());
        let bands = self.editor.visual_bands();
        let card_radius_px = self.editor.background_style().map_or(0.0, |s| s.corner_radius * self.editor.scale());

        let backdrop_gpu = if let Surface::Editor { images, backdrop, .. } = &mut self.surface {
            let live: HashSet<ImageId> = bands
                .iter()
                .filter_map(|b| match b {
                    VisualBand::Image(img) => Some(img.asset.id),
                    VisualBand::Shapes { .. } | VisualBand::Spotlight { .. } => None,
                })
                .collect();
            images.prune(&live, window);
            for b in &bands {
                if let VisualBand::Image(img) = b {
                    images.ensure(&img.asset);
                }
            }
            let bg_asset = self.editor.background_style().and_then(|s| s.image.as_ref().map(|i| &i.asset));
            backdrop.sync(bg_asset, window)
        } else {
            None
        };

        let shape_band_count = bands.iter().filter(|b| matches!(b, VisualBand::Shapes { .. })).count();
        self.layers.resize(shape_band_count, window);
        if !bands.iter().any(|b| matches!(b, VisualBand::Spotlight { .. })) {
            self.spotlight.drop_image(window);
        }

        let mut shape_slot = 0usize;
        let mut out = Vec::with_capacity(bands.len());
        for band in bands {
            match band {
                VisualBand::Image(placed) => {
                    if let Surface::Editor { images, .. } = &mut self.surface
                        && let Some(tiles) = images.ensure(&placed.asset)
                    {
                        let r_canvas = card_radius_px.min(placed.bounds.w * 0.5).min(placed.bounds.h * 0.5);
                        let radius = px(r_canvas * self.viewport.zoom);
                        out.push(SceneBand::Image {
                            bounds: self.viewport.to_window(placed.bounds),
                            radius,
                            tiles: tiles.visible_in_rounded(placed.bounds, radius, &self.viewport, window_bounds),
                        });
                    }
                }
                VisualBand::Shapes { range, revision, active } => {
                    let key = LayerKey { revision, range, active, clip, split };
                    let cache = self.layers.get_mut(shape_slot);
                    for (r, img) in cache.sync(&self.editor, key, window) {
                        out.push(SceneBand::Layer(self.viewport.to_window(*r), img.clone()));
                    }
                    shape_slot += 1;
                }
                VisualBand::Spotlight { revision } => {
                    if let Some((r, img)) = self.spotlight.sync(&self.editor, revision, clip, window) {
                        out.push(SceneBand::Layer(self.viewport.to_window(*r), img.clone()));
                    }
                }
            }
        }
        (out, backdrop_gpu)
    }

    pub fn perform(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        if !self.focus.is_focused(window) {
            window.focus(&self.focus, cx);
        }
        self.bg_menu = None;
        self.text_menu = false;
        self.align_menu = false;
        match action {
            Action::AddImage => {
                if let Some(target) = window.window_handle().downcast::<CanvasView>() {
                    cx.defer(move |cx| crate::editor_window::request_add_image(target, cx));
                }
            }
            Action::OpenFile => {
                let target = window.window_handle().downcast::<CanvasView>();
                let owner = bluesnap_platform::window_ref(window).ok();
                cx.defer(move |cx| crate::editor_window::prompt_open_file(false, target, owner, cx));
            }
            Action::Background => self.toggle_background_panel(),
            Action::Pointer => self.editor.activate_pointer(),
            Action::Tool(tool) => self.editor.toggle_tool(tool),
            Action::Undo => {
                self.editor.undo();
            }
            Action::Redo => {
                self.editor.redo();
            }
            Action::Record => self.show_recorder(cx),
            Action::Scrolling => self.start_scrolling_capture(window, cx),
            Action::ToText => self.extract_text(window, cx),
            Action::AddToEditor => self.send_capture_to_editor(window, cx),
            Action::Save | Action::Cancel | Action::Done => {
                if let Some(how) = action.finish() {
                    self.finish(how, window, cx);
                }
            }
        }
    }

    fn drop_gpu_images(&mut self, window: &mut Window) {
        if let Some(setup) = &mut self.recording {
            setup.stop_camera(window);
        }
        match &mut self.surface {
            Surface::Capture { screenshot, .. } => screenshot.drop_images(window),
            Surface::Editor { images, backdrop, bg_thumbs, .. } => {
                images.clear(window);
                backdrop.drop_image(window);
                bg_thumbs.drop_images(window);
            }
        }
        self.layers.clear(window);
        self.spotlight.drop_image(window);
        self.loupe.drop_image(window);
        if let Some((_, _, old)) = self.text_previews.take() {
            for (_, img, _) in old {
                window.drop_image(img).ok();
            }
        }
    }

    fn send_capture_to_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.finished, true) {
            return;
        }
        let display = match &self.surface {
            Surface::Capture { gpui_display, .. } => Some(*gpui_display),
            Surface::Editor { .. } => None,
        };
        let slice = self.editor.extract_slice().map(|(image, scale, shapes)| CapturedSlice { image, scale, shapes, display });
        self.drop_gpu_images(window);
        window.remove_window();
        if let Some(slice) = slice {
            cx.defer(move |cx| crate::editor_window::add_slice(slice, cx));
        } else {
            cx.defer(crate::editor_window::restore_if_hidden);
        }
    }

    pub fn finish(&mut self, how: Finish, window: &mut Window, cx: &mut Context<Self>) {
        // Screenshot completion gestures (including double-click) must never
        // start a take. Only the explicit recording controls call start_recording.
        if self.recording.is_some() && how != Finish::Cancel {
            return;
        }
        // In the Composition Editor, `Save` keeps the session open so the user
        // can save a `.bs` project and continue editing or click `Tick` to copy.
        if !self.is_capture() && how == Finish::Save {
            let Some(snapshot) = self.editor.save_snapshot() else {
                return;
            };
            let entity = cx.entity().downgrade();
            let handle = window.window_handle();
            let owner = bluesnap_platform::window_ref(window).ok();
            cx.defer(move |cx| {
                output::save_with_dialog(
                    move || Some(snapshot),
                    owner,
                    None,
                    false,
                    Some(Box::new(move |path, cx| {
                        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file").to_string();
                        let is_bs = path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("bs"));
                        handle
                            .update(cx, |_, window, cx| {
                                if is_bs {
                                    window.set_window_title(&format!("bluesnap editor — {name}"));
                                }
                                if let Some(view) = entity.upgrade() {
                                    view.update(cx, |this, cx| {
                                        this.show_toast(Toast::new(toast::Kind::Done, format!("Saved {name}")), window, cx);
                                    });
                                }
                            })
                            .ok();
                    })),
                    cx,
                );
            });
            return;
        }

        // In `CaptureMode::ForEditor`, `Done` ("Tick") sends the captured slice
        // straight into the open Editor window, and `Cancel` restores it.
        if self.capture_mode() == Some(CaptureMode::ForEditor) {
            match how {
                Finish::Copy => return self.send_capture_to_editor(window, cx),
                Finish::Cancel => {
                    if std::mem::replace(&mut self.finished, true) {
                        return;
                    }
                    self.drop_gpu_images(window);
                    window.remove_window();
                    cx.defer(crate::editor_window::restore_if_hidden);
                    return;
                }
                Finish::Save => {}
            }
        }

        if std::mem::replace(&mut self.finished, true) {
            return;
        }
        let mode = self.capture_mode();
        match how {
            Finish::Cancel => {
                self.drop_gpu_images(window);
                window.remove_window();
                if matches!(mode, Some(CaptureMode::Standard | CaptureMode::Record)) {
                    bluesnap_platform::native().restore_previous_app();
                }
            }
            Finish::Copy => {
                let image = self.editor.export();
                self.drop_gpu_images(window);
                window.remove_window();
                if matches!(mode, Some(CaptureMode::Standard | CaptureMode::Record)) {
                    bluesnap_platform::native().restore_previous_app();
                }
                if let Some(image) = image {
                    output::copy_to_clipboard(image, cx);
                }
            }
            Finish::Save => {
                let snapshot = self.editor.save_snapshot();
                let closing = bluesnap_platform::window_ref(window).ok();
                self.drop_gpu_images(window);
                window.remove_window();
                if mode == Some(CaptureMode::ForEditor) {
                    cx.defer(crate::editor_window::restore_if_hidden);
                }
                if let Some(snapshot) = snapshot {
                    // Defer until after `window.remove_window()` drops `Window`
                    // so `DestroyWindow(overlay_hwnd)` is queued ahead of the
                    // modal `GetSaveFileNameW` task on Windows.
                    cx.defer(move |cx| {
                        let owner = (mode == Some(CaptureMode::ForEditor))
                            .then(|| crate::editor_window::hidden_editor_ref(cx))
                            .flatten();
                        output::save_with_dialog(
                            move || Some(snapshot),
                            owner,
                            closing,
                            mode != Some(CaptureMode::ForEditor),
                            None,
                            cx,
                        );
                    });
                } else if matches!(mode, Some(CaptureMode::Standard | CaptureMode::Record)) {
                    bluesnap_platform::native().restore_previous_app();
                }
            }
        }
    }

    fn show_recorder(&mut self, cx: &mut Context<Self>) {
        if self.finished
            || self.editor.is_dragging()
            || !matches!(
                self.surface,
                Surface::Capture { mode: CaptureMode::Record | CaptureMode::Standard, permission_url: None, .. }
            )
        {
            return;
        }
        self.editor.activate_pointer();
        self.editor.clear_tool_or_selection();
        self.text_menu = false;
        self.align_menu = false;
        self.reset_toolbar_position();
        self.recording.get_or_insert_with(crate::recording::Setup::new).dismiss();
        self.editor.select_full_screen();
        cx.notify();
    }

    pub(crate) fn leave_recorder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.reset_toolbar_position();
        if let Some(mut setup) = self.recording.take() {
            setup.stop_camera(window);
        }
        if self.capture_mode() == Some(CaptureMode::Record) {
            self.finish(Finish::Cancel, window, cx);
        } else {
            window.focus(&self.focus, cx);
            cx.notify();
        }
    }

    pub(crate) fn start_recording(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Surface::Capture { display, windows, permission_url: None, .. } = &self.surface else { return };
        if self.finished || self.editor.is_dragging() {
            return;
        }
        let Some(region) = self.editor.selection() else { return };
        let Some(setup) = self.recording.as_mut() else { return };
        let screen = self.editor.screen();
        let region = region.round();
        let picked = self.editor.picked_window().and_then(|i| windows.get(i)).copied();
        let target = crate::recording::Target::new(
            display.clone(),
            (screen.w as i32, screen.h as i32),
            picked.map(|w| w.bounds).unwrap_or(bluesnap_platform::PixelRect {
                x: region.x as i32, y: region.y as i32, width: region.w as i32, height: region.h as i32,
            }),
            picked,
        );
        if !setup.start(target, cx) {
            return;
        }
        self.close_for_live_capture(window);
        bluesnap_platform::native().restore_previous_app();
    }

    fn close_for_live_capture(&mut self, window: &mut Window) {
        self.finished = true;
        if let Ok(win_ref) = bluesnap_platform::window_ref(window) {
            let _ = bluesnap_platform::native().set_window_visible(win_ref, false);
        }
        self.drop_gpu_images(window);
        window.remove_window();
    }

    fn start_scrolling_capture(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Surface::Capture { display, mode, .. } = &self.surface else { return };
        let Some(sel) = self.editor.selection() else { return };
        let sel = sel.round();
        let rect = bluesnap_platform::PixelRect {
            x: sel.x as i32,
            y: sel.y as i32,
            width: sel.w as i32,
            height: sel.h as i32,
        };
        let screen = self.editor.screen();
        let (display, screen, mode) = (display.clone(), (screen.w as i32, screen.h as i32), *mode);
        let shapes = self.editor.shapes_in_selection();
        // Mark `finished = true` so `on_release` doesn't un-hide the Editor
        // prematurely while scrolling capture takes over the `ForEditor` session.
        self.close_for_live_capture(window);
        bluesnap_platform::native().restore_previous_app();
        cx.defer(move |cx| {
            if let Err(e) = crate::scrolling::start(display, screen, rect, shapes, mode, cx) {
                log::error!("could not start scrolling capture: {e:#}");
                if mode == CaptureMode::ForEditor {
                    crate::editor_window::restore_if_hidden(cx);
                }
            }
        });
    }

    pub fn is_recognizing(&self) -> bool {
        self.ocr.is_some()
    }

    pub fn show_toast(&mut self, toast: Toast, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(lifetime) = toast.lifetime() {
            let shown = toast.clone();
            cx.spawn_in(window, async move |this, cx| {
                cx.background_executor().timer(lifetime).await;
                this.update(cx, |this, cx| {
                    if this.toast.as_ref() == Some(&shown) {
                        this.toast = None;
                        cx.notify();
                    }
                })
                .ok();
            })
            .detach();
        }
        self.toast = Some(toast);
        cx.notify();
    }

    fn toast_action(&mut self, action: toast::Action, cx: &mut Context<Self>) {
        match action {
            toast::Action::OpenAiSettings => {
                self.toast = None;
                let above_overlay = self.is_capture();
                cx.defer(move |cx| crate::settings::open(crate::settings::Page::Ai, above_overlay, cx));
            }
        }
        cx.notify();
    }

    fn extract_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.ocr.is_some() {
            return;
        }
        if self.editor.is_editing_text() {
            self.editor.finish_text();
        }
        let Some(source) = RedactionSource::current(self.document_generation, &self.editor) else { return };
        let Some(pixmap) = self.editor.export() else { return };
        let (width, height, rgba) = (pixmap.width(), pixmap.height(), to_rgba_straight(&pixmap));
        let scale = self.editor.scale();
        self.show_toast(Toast::new(toast::Kind::Busy, "Recognizing text…"), window, cx);
        let started = std::time::Instant::now();
        let recognized = cx
            .background_executor()
            .spawn(async move { bluesnap_platform::native().recognize_text(width, height, &rgba, scale) });
        self.ocr = Some(cx.spawn_in(window, async move |this, cx| {
            let result = recognized.await;
            log::debug!("text recognition took {:?}", started.elapsed());
            this.update_in(cx, |this, window, cx| this.text_recognized(source, result, window, cx)).ok();
        }));
    }

    fn text_recognized(
        &mut self,
        source: RedactionSource,
        result: anyhow::Result<Vec<bluesnap_platform::TextLine>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ocr = None;
        if source.document != self.document_generation {
            return;
        }
        if self.editor.settled_content_revision() != Some(source.revision) {
            let toast = Toast::new(toast::Kind::Info, "Selection or image changed")
                .detail("Run To text again to recognize the current image.");
            self.show_toast(toast, window, cx);
            return;
        }
        let text = result.map(|lines| {
            join_lines(
                lines
                    .into_iter()
                    .map(|l| {
                        let b = l.bounds;
                        (PxRect::new(b.x as f32, b.y as f32, b.width as f32, b.height as f32), l.text)
                    })
                    .collect(),
            )
        });
        let toast = match text {
            Ok(text) if !text.trim().is_empty() => {
                let chars = text.chars().count();
                log::info!("copied {chars} characters of recognized text");
                cx.write_to_clipboard(ClipboardItem::new_string(text));
                if self.is_capture() {
                    let was_for_editor = self.capture_mode() == Some(CaptureMode::ForEditor);
                    self.finished = true;
                    self.drop_gpu_images(window);
                    window.remove_window();
                    if was_for_editor {
                        cx.defer(crate::editor_window::restore_if_hidden);
                    } else {
                        bluesnap_platform::native().restore_previous_app();
                    }
                    return;
                }
                Toast::new(toast::Kind::Done, format!("Copied {chars} characters"))
            }
            Ok(_) => Toast::new(toast::Kind::Info, "No text found").detail("Select an area with text, then try again."),
            Err(e) => {
                log::error!("text recognition failed: {e:#}");
                Toast::new(toast::Kind::Error, "Text recognition failed").detail(short_error(&e))
            }
        };
        self.show_toast(toast, window, cx);
    }

    fn loupe_target(&self, window: &Window) -> Option<(Point<Pixels>, (i32, i32))> {
        if !self.is_capture() || !self.editor.is_picking() {
            return None;
        }
        let cursor = window.mouse_position();
        let p = self.viewport.to_image(cursor);
        Some((cursor, (p.x.floor() as i32, p.y.floor() as i32)))
    }

    fn copy_color(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some((_, (x, y))) = self.loupe_target(window) else { return };
        let Some(doc) = self.editor.capture_document() else { return };
        let Some(color) = doc.color_at(x, y) else { return };
        let hex = crate::loupe::hex(color);
        log::info!("copied color {hex}");
        cx.write_to_clipboard(ClipboardItem::new_string(hex));
        self.loupe.copied();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(crate::loupe::COPIED_FOR).await;
            this.update(cx, |_, cx| cx.notify()).ok();
        })
        .detach();
    }

    pub fn is_dragging_toolbar(&self) -> bool {
        self.toolbar_drag.is_some()
    }

    pub fn has_custom_toolbar_pos(&self) -> bool {
        self.active_toolbar_pos().is_some()
    }

    fn active_toolbar_pos(&self) -> Option<bluesnap_core::Point> {
        self.toolbar_pos.filter(|_| self.editor.selection() == self.toolbar_anchor_sel)
    }

    fn reset_toolbar_position(&mut self) {
        self.toolbar_pos = None;
        self.toolbar_anchor_sel = None;
        self.toolbar_drag = None;
    }

    fn sync_toolbar_anchor(&mut self) {
        if self.toolbar_pos.is_some() && self.editor.selection() != self.toolbar_anchor_sel {
            self.reset_toolbar_position();
        }
    }

    pub fn begin_toolbar_drag(
        &mut self,
        pointer: Point<Pixels>,
        click_count: usize,
        window: &Window,
        _cx: &mut Context<Self>,
    ) {
        if !self.is_capture() || !self.editor.toolbar_visible() {
            return;
        }
        if click_count >= 2 {
            self.reset_toolbar_position();
            return;
        }
        let bar = self.panel_layout(window).toolbar;
        let start = bluesnap_core::Point::new(f32::from(pointer.x), f32::from(pointer.y));
        self.toolbar_drag = Some(ToolbarDrag {
            start,
            origin: bluesnap_core::Point::new(bar.x, bar.y),
            moved: false,
        });
    }

    fn drag_toolbar(&mut self, ev: &MouseMoveEvent, window: &Window) -> bool {
        let Some(mut drag) = self.toolbar_drag else { return false };
        if ev.pressed_button != Some(MouseButton::Left) {
            self.toolbar_drag = None;
            return false;
        }
        let pt = bluesnap_core::Point::new(f32::from(ev.position.x), f32::from(ev.position.y));
        let dx = pt.x - drag.start.x;
        let dy = pt.y - drag.start.y;
        if !drag.moved && dx * dx + dy * dy < 4.0 {
            return true;
        }
        if !drag.moved {
            drag.moved = true;
            self.text_menu = false;
            if let Some(rec) = &mut self.recording {
                rec.dismiss();
            }
        }
        self.toolbar_drag = Some(drag);
        let bar = self.panel_layout(window).toolbar;
        let bounds = if self.recording.is_some() {
            let s = window.viewport_size();
            PxRect::new(0.0, 0.0, f32::from(s.width), f32::from(s.height))
        } else {
            self.viewport.to_window_rect(self.editor.screen())
        };
        let x = (drag.origin.x + dx).clamp(bounds.x, (bounds.right() - bar.w).max(bounds.x));
        let y = (drag.origin.y + dy).clamp(bounds.y, (bounds.bottom() - bar.h).max(bounds.y));
        self.toolbar_pos = Some(bluesnap_core::Point::new(x, y));
        self.toolbar_anchor_sel = self.editor.selection();
        true
    }

    fn recording_bar(&self, window: &Window) -> Option<PxRect> {
        self.recording.as_ref()?;
        let area = self.viewport.to_window_rect(self.editor.selection()?);
        let auto = crate::recording::Setup::toolbar_bounds(area, window);
        let Some(pos) = self.active_toolbar_pos() else { return Some(auto) };
        let s = window.viewport_size();
        let x = pos.x.clamp(0.0, (f32::from(s.width) - auto.w).max(0.0));
        let y = pos.y.clamp(0.0, (f32::from(s.height) - auto.h).max(0.0));
        Some(PxRect::new(x, y, auto.w, auto.h))
    }

    fn report_layout(&self, window: &Window) {
        let mut items = Vec::new();
        let PanelLayout { toolbar: toolbar_at, style_bar: style_at } = self.panel_layout(window);
        let visible = self.editor.toolbar_visible();
        if visible && self.recording.is_some() {
            let bar = toolbar_at;
            items.push(("recording-bar".into(), (bar.x, bar.y, bar.w, bar.h)));
        } else if visible {
            let draggable = self.is_capture();
            items.extend(toolbar::toolbar_items_for(self.toolbar_groups(), toolbar_at, draggable));
            if let Some(grip) = toolbar::toolbar_grip_rect(self.toolbar_groups(), toolbar_at, draggable) {
                items.push(("toolbar:grip".into(), grip));
            }
            items.push(("toolbar".into(), (toolbar_at.x, toolbar_at.y, toolbar_at.w, toolbar_at.h)));
        }
        let layer_ops = self.layer_ops();
        if let (true, Some(at)) = (visible && self.recording.is_none(), style_at) {
            if let Some((tool, _)) = self.editor.current_style() {
                let style = toolbar::row_items(&toolbar::style_slots_ex(tool, layer_ops.is_some()), 24.0, (at.x, at.y));
                items.extend(style.into_iter().map(|(name, r)| (format!("style:{name}"), r)));
                if self.text_menu {
                    let prefer_above = self.is_capture() && at.y < toolbar_at.y;
                    let (button_x, _) = toolbar::text_style_button(at.x);
                    let (x, y, w) = self.text_menu_origin(button_x, at.y, at.h, prefer_above, window);
                    for (i, style) in bluesnap_core::TextStyle::ALL.into_iter().enumerate() {
                        let row = toolbar::text_style_menu_row(i);
                        items.push((format!("menu:{style:?}"), (x + row.0, y + row.1, w - 2.0 * row.0, row.3)));
                    }
                }
            } else if !self.is_capture() && let Some(ms) = self.editor.multi_style() {
                let bar = toolbar::selection_bar_items(ms, at);
                items.extend(bar.into_iter().map(|(name, r)| (format!("style:{name}"), r)));
                items.push(("selection-bar".into(), (at.x, at.y, at.w, at.h)));
                if self.align_menu && let Some((bx, by, _, bh)) = toolbar::selection_align_button(ms, at) {
                    let origin = self.align_menu_origin(bx, by, bh + toolbar::PAD + 1.0, window);
                    items.extend(toolbar::align_menu_items(origin));
                }
                if self.text_menu && let Some((bx, by, _, bh)) = toolbar::selection_text_style_button(ms, at) {
                    let (x, y, w) = self.text_menu_origin(bx, by, bh + toolbar::PAD + 1.0, false, window);
                    for (i, style) in bluesnap_core::TextStyle::ALL.into_iter().enumerate() {
                        let row = toolbar::text_style_menu_row(i);
                        items.push((format!("menu:{style:?}"), (x + row.0, y + row.1, w - 2.0 * row.0, row.3)));
                    }
                }
            } else if self.editor.selected_is_image() {
                let bar = toolbar::row_items(&toolbar::image_bar_slots(), 24.0, (at.x, at.y));
                items.extend(bar.into_iter().map(|(name, r)| (format!("style:{name}"), r)));
            }
        }
        if let Some(sel) = self.editor.selection() {
            let r = self.viewport.to_window_rect(sel);
            items.push(("selection".into(), (r.x, r.y, r.w, r.h)));
        }
        if let Some((frame, _)) = self.editor.selected_frame() {
            let r = self.viewport.to_window_rect(frame);
            items.push(("selected".into(), (r.x, r.y, r.w, r.h)));
        }
        if !self.is_capture() {
            let mut img_idx = 0usize;
            for el in self.editor.elements() {
                if let bluesnap_core::Element::Image(placed) = el {
                    let r = self.viewport.to_window_rect(placed.bounds);
                    items.push((format!("image:{img_idx}"), (r.x, r.y, r.w, r.h)));
                    img_idx += 1;
                }
            }
        }
        if let (Some(anchor), Some(_)) = (self.bg_menu, self.editor.background_color()) {
            let (mx, my) = self.bg_menu_origin(anchor, window);
            for (i, &(_, label)) in bluesnap_core::BACKGROUND_PALETTE.iter().enumerate() {
                let s = toolbar::background_menu_swatch(i);
                items.push((format!("bg:{label}"), (mx + s.0, my + s.1, s.2, s.3)));
            }
            let hex = toolbar::background_menu_hex_input();
            items.push(("bg:hex".into(), (mx + hex.0, my + hex.1, hex.2, hex.3)));
        }
        if let Some(sb) = self.sidebar_bounds(window) {
            items.push(("bg-sidebar".into(), sb));
        }
        for (i, g) in self.editor.snap_guides().iter().enumerate() {
            let (p0, p1) = match g.axis {
                bluesnap_core::GuideAxis::Vertical => (
                    self.viewport.point_to_window(bluesnap_core::Point::new(g.position, g.span_start)),
                    self.viewport.point_to_window(bluesnap_core::Point::new(g.position, g.span_end)),
                ),
                bluesnap_core::GuideAxis::Horizontal => (
                    self.viewport.point_to_window(bluesnap_core::Point::new(g.span_start, g.position)),
                    self.viewport.point_to_window(bluesnap_core::Point::new(g.span_end, g.position)),
                ),
            };
            items.push((
                format!("snap-guide:{i}"),
                (
                    f32::from(p0.x),
                    f32::from(p0.y),
                    (f32::from(p1.x) - f32::from(p0.x)).max(1.0),
                    (f32::from(p1.y) - f32::from(p0.y)).max(1.0),
                ),
            ));
        }
        let name = if self.is_capture() { "capture" } else { "editor" };
        crate::demo::report(name, window.scale_factor(), items);
    }

    pub fn toggle_text_styles(&mut self) {
        self.align_menu = false;
        self.text_menu = !self.text_menu;
    }

    pub fn choose_text_style(&mut self, style: bluesnap_core::TextStyle) {
        self.editor.set_text_style(style);
        self.text_menu = false;
    }

    pub fn toggle_align_menu(&mut self) {
        self.text_menu = false;
        self.align_menu = !self.align_menu;
    }

    pub fn apply_align(&mut self, align: bluesnap_core::Align) {
        self.editor.align_selected(align);
        self.align_menu = false;
    }

    pub fn apply_distribute(&mut self, axis: bluesnap_core::Distribute) {
        self.editor.distribute_selected(axis);
        self.align_menu = false;
    }

    fn align_menu_origin(&self, button_x: f32, anchor_y: f32, anchor_h: f32, window: &Window) -> (f32, f32) {
        let (w, h) = toolbar::align_menu_size();
        let win = window.viewport_size();
        let x = button_x.min(f32::from(win.width) - w - 8.0).max(8.0);
        let y = menu_y(anchor_y, anchor_h, h, f32::from(win.height), false);
        (x, y)
    }

    fn open_bg_menu(&mut self, anchor: Point<f32>, cx: &mut Context<Self>) {
        if let Some(bg) = self.editor.background_color() {
            let (value, placeholder) = if bg.is_transparent() {
                (String::new(), "Transparent")
            } else {
                (format!("#{:06X}", bg.to_hex()), "#FFFFFF")
            };
            self.bg_hex_input.update(cx, |input, cx| {
                input.set_value_silent(value, cx);
                input.set_placeholder(placeholder, cx);
                input.set_invalid(false, cx);
            });
        }
        self.bg_menu = Some(anchor);
    }

    fn commit_bg_hex(&mut self, cx: &mut Context<Self>) {
        let raw = self.bg_hex_input.read(cx).value().to_string();
        if let Some(color) = toolbar::parse_bg_hex(&raw) {
            self.editor.set_background_color(color);
        }
    }

    fn on_bg_hex_event(&mut self, input: Entity<InputState>, event: &InputEvent, cx: &mut Context<Self>) {
        if self.bg_menu.is_none() {
            return;
        }
        match event {
            InputEvent::Change(text) => {
                input.update(cx, |state, cx| state.set_invalid(false, cx));
                if let Some(color) = toolbar::parse_bg_hex_live(text) {
                    self.editor.set_background_color(color);
                }
                cx.notify();
            }
            InputEvent::Submit(text) => {
                if let Some(color) = toolbar::parse_bg_hex(text) {
                    self.editor.set_background_color(color);
                    input.update(cx, |state, cx| state.set_invalid(false, cx));
                    self.bg_menu = None;
                    self.refocus_canvas = true;
                } else {
                    input.update(cx, |state, cx| state.set_invalid(true, cx));
                }
                cx.notify();
            }
            InputEvent::Blur => {
                self.commit_bg_hex(cx);
                cx.notify();
            }
            _ => {}
        }
    }

    pub fn choose_background_color(&mut self, color: bluesnap_core::Color) {
        self.editor.set_background_color(color);
        self.bg_menu = None;
        self.refocus_canvas = true;
    }

    pub fn pick_custom_background_color(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.bg_menu = None;
        self.refocus_canvas = true;
        let initial = self.editor.background_color().unwrap_or(bluesnap_core::Color::rgb(0xFFFFFF));
        let owner = bluesnap_platform::window_ref(window).ok();
        let entity = cx.entity();
        cx.defer(move |cx| {
            cx.activate(true);
            let platform = bluesnap_platform::native();
            cx.spawn(async move |cx| {
                match platform.color_dialog(owner, initial) {
                    Ok(Some(color)) => {
                        cx.update(|cx| {
                            entity.update(cx, |this, cx| {
                                this.editor.set_background_color(color);
                                cx.notify();
                            });
                        });
                    }
                    Ok(None) => {}
                    Err(e) => log::error!("color dialog failed: {e:#}"),
                }
            })
            .detach();
        });
    }

    fn bg_menu_origin(&self, anchor: Point<f32>, window: &Window) -> (f32, f32) {
        let (w, h) = toolbar::background_menu_size();
        let win = window.viewport_size();
        let win_w = f32::from(win.width);
        let win_h = f32::from(win.height);
        let x = anchor.x.min(win_w - w - 8.0).max(8.0);
        let below = anchor.y + 2.0;
        let y = if below + h <= win_h - 8.0 {
            below
        } else {
            (anchor.y - h - 2.0).max(self.top_bar + 4.0)
        };
        (x, y)
    }

    fn text_menu(
        &mut self,
        current: Option<bluesnap_core::TextStyle>,
        color: bluesnap_core::Color,
        button_x: f32,
        anchor_y: f32,
        anchor_h: f32,
        prefer_above: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let scale = window.scale_factor();
        if !self.text_previews.as_ref().is_some_and(|(c, s, _)| *c == color && *s == scale) {
            let fonts = cx.global::<AppState>().fonts.clone();
            let previews = bluesnap_core::TextStyle::ALL
                .into_iter()
                .filter_map(|style| {
                    let sample = bluesnap_core::render::text_sample(&fonts, style.label(), style, color, 15.0 * scale)?;
                    let size = (sample.width() as f32 / scale, sample.height() as f32 / scale);
                    Some((style, crate::gpu_image::pixmap_image(&sample)?, size))
                })
                .collect();
            if let Some((_, _, old)) = self.text_previews.replace((color, scale, previews)) {
                for (_, img, _) in old {
                    window.drop_image(img).ok();
                }
            }
        }
        let previews = self.text_previews.as_ref().expect("just made").2.clone();
        let (x, y, _) = self.text_menu_origin(button_x, anchor_y, anchor_h, prefer_above, window);
        toolbar::text_style_menu(&previews, current, color.is_light(), x, y, cx)
    }

    fn text_menu_origin(&self, button_x: f32, anchor_y: f32, anchor_h: f32, prefer_above: bool, window: &Window) -> (f32, f32, f32) {
        let (w, h) = toolbar::text_style_menu_size(bluesnap_core::TextStyle::ALL.len());
        let win = window.viewport_size();
        let win_h = f32::from(win.height);
        let x = button_x.min(f32::from(win.width) - w - 8.0).max(8.0);
        let y = menu_y(anchor_y, anchor_h, h, win_h, prefer_above);
        (x, y, w)
    }

    pub fn press_slider(&mut self, tool: bluesnap_core::Tool, x: Pixels, window: &Window) {
        let Some(bar) = self.panel_layout(window).style_bar else { return };
        let (lo, hi) = if !self.is_capture()
            && let Some(ms) = self.editor.multi_style()
        {
            let Some(ends) = toolbar::selection_slider_ends(ms, bar) else { return };
            ends
        } else {
            toolbar::slider_ends_for(tool, bar.x)
        };
        self.editor.begin_continuous_edit();
        self.slider = Some((tool, lo, hi));
        self.drag_slider(x);
    }

    fn drag_slider(&mut self, x: Pixels) {
        if let Some((tool, lo, hi)) = self.slider {
            let t = toolbar::slider_value_in_range(lo, hi, f32::from(x));
            match tool {
                bluesnap_core::Tool::Redact => self.editor.set_redaction(|r| r.strength = t),
                bluesnap_core::Tool::Spotlight => {
                    self.editor.set_spotlight_opacity(bluesnap_core::spotlight_slider_to_opacity(t));
                }
                _ => {}
            }
        }
    }

    fn auto_state(&self) -> toolbar::Auto {
        if self.auto.is_some() { toolbar::Auto::Running } else { toolbar::Auto::Ready }
    }

    pub fn auto_redact(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.auto.is_some() {
            return;
        }
        let settings = cx.global::<AppState>().ai.clone();
        if !settings.is_configured() {
            let toast = Toast::new(toast::Kind::Info, "Set up AI first")
                .detail("Auto finds sensitive text with an LLM and/or a decision model. Add one in AI Settings.")
                .action("AI Settings…", toast::Action::OpenAiSettings);
            return self.show_toast(toast, window, cx);
        }
        let (Some(sel), Some(pixmap)) = (self.editor.selection(), self.editor.export()) else { return };
        let Some(source) = RedactionSource::current(self.document_generation, &self.editor) else { return };
        let origin = bluesnap_core::Point::new(sel.round().x, sel.round().y);
        let fonts = cx.global::<AppState>().fonts.clone();
        let scale = self.editor.scale();
        let initial_title = if settings.llm().is_some() {
            "Reading text & analyzing screen…"
        } else {
            "Reading the text…"
        };
        self.show_toast(Toast::new(toast::Kind::Busy, initial_title), window, cx);
        let started = std::time::Instant::now();
        self.auto = Some(cx.spawn_in(window, async move |this, cx| {
            let image = Arc::new(pixmap);
            // Run the LLM screen-context step in parallel with local OCR ("find text")
            // so the decision model and span extractor know what the page is and which
            // values are confidential without adding serial OCR + context latency.
            let context_task = settings.llm().cloned().map(|llm_ep| {
                let (ep, img) = (llm_ep.clone(), image.clone());
                let task = cx.background_executor().spawn(async move {
                    let t0 = std::time::Instant::now();
                    (bluesnap_ai::describe_image_context(&ep, &img), t0.elapsed())
                });
                (llm_ep, task)
            });

            let bands = bluesnap_core::reading_order::bands(image.height(), 1200, 64);
            let mut all_lines: Vec<(PxRect, String)> = Vec::new();
            for (i, (read, own)) in bands.iter().cloned().enumerate() {
                if bands.len() > 1 {
                    let progress = Toast::new(toast::Kind::Busy, format!("{initial_title} {} of {}", i + 1, bands.len()));
                    if !source.update(&this, cx, |view, window, cx| view.show_toast(progress, window, cx)) {
                        return;
                    }
                }
                let band = image.clone();
                let recognized = cx
                    .background_executor()
                    .spawn(async move {
                        let part = bluesnap_core::pixels::crop(&band, 0, read.start, band.width(), read.end - read.start)
                            .ok_or_else(|| anyhow::anyhow!("empty band"))?;
                        bluesnap_platform::native().recognize_text(part.width(), part.height(), &to_rgba_straight(&part), scale)
                    })
                    .await;
                match recognized {
                    Ok(lines) => all_lines.extend(
                        lines
                            .into_iter()
                            .map(|l| {
                                let b = l.bounds;
                                (PxRect::new(b.x as f32, b.y as f32 + read.start as f32, b.width as f32, b.height as f32), l.text)
                            })
                            .filter(|(r, _)| own.contains(&(r.center().y.max(0.0) as u32))),
                    ),
                    Err(e) => {
                        log::error!("auto redact: text recognition failed: {e:#}");
                        let toast = Toast::new(toast::Kind::Error, "Couldn't read the text").detail(short_error(&e));
                        source.update(&this, cx, |view, window, cx| view.auto_finished(toast, window, cx));
                        return;
                    }
                }
            }
            let count = all_lines.len();
            if count == 0 {
                let toast = Toast::new(toast::Kind::Info, "No text found").detail("There's nothing to redact in the selection.");
                source.update(&this, cx, |view, window, cx| view.auto_finished(toast, window, cx));
                return;
            }
            let ocr_time = started.elapsed();

            let (screen_context, context_time) = match context_task {
                Some((llm_ep, task)) => {
                    let analyzing = Toast::new(toast::Kind::Busy, "Analyzing screen context…")
                        .detail(format!("Summarizing what is sensitive on this screen with {}", hosts(&settings)));
                    if !source.update(&this, cx, |view, window, cx| view.show_toast(analyzing, window, cx)) {
                        return;
                    }
                    let (outcome, elapsed) = task.await;
                    match outcome {
                        bluesnap_ai::ContextOutcome::Ready(ctx) => (Some(ctx), elapsed),
                        bluesnap_ai::ContextOutcome::UnsupportedImage => {
                            let boxes: Vec<PxRect> = all_lines.iter().map(|(r, _)| *r).collect();
                            let texts: Vec<String> = bluesnap_core::reading_order::rows(&boxes)
                                .into_iter()
                                .flatten()
                                .map(|i| all_lines[i].1.clone())
                                .collect();
                            let t0 = std::time::Instant::now();
                            let ctx = cx
                                .background_executor()
                                .spawn(async move { bluesnap_ai::describe_text_context(&llm_ep, &texts) })
                                .await;
                            (ctx, elapsed + t0.elapsed())
                        }
                        bluesnap_ai::ContextOutcome::Failed(err) => {
                            log::warn!("auto redact: screen context failed: {err}");
                            (None, elapsed)
                        }
                    }
                }
                None => (None, std::time::Duration::ZERO),
            };

            let checking = Toast::new(toast::Kind::Busy, format!("Checking {} with AI…", plural(count, "line")))
                .detail(format!("Using {}", hosts(&settings)));
            if !source.update(&this, cx, |view, window, cx| view.show_toast(checking, window, cx)) {
                return;
            }

            let found = {
                let (settings, image, fonts) = (settings.clone(), image.clone(), fonts.clone());
                cx.background_executor()
                    .spawn(async move {
                        bluesnap_ai::locate_sensitive_with_context(
                            &settings,
                            &image,
                            &all_lines,
                            fonts.sans(),
                            screen_context.as_deref(),
                        )
                    })
                    .await
            };
            log::info!(
                "auto redact: {count} lines, OCR {ocr_time:?}, context {context_time:?}, total {:?}",
                started.elapsed()
            );
            source.update(&this, cx, |this, window, cx| {
                let toast = match found {
                    Ok((rects, report)) => {
                        let rects: Vec<PxRect> = rects.into_iter().map(|r| r.translate(origin)).collect();
                        let added = this.editor.add_redactions(&rects);
                        let toast = match added {
                            0 => Toast::new(toast::Kind::Done, "Nothing sensitive found")
                                .detail(format!("Checked {}.", plural(count, "line"))),
                            n => Toast::new(toast::Kind::Done, format!("Redacted {}", plural(n, "item")))
                                .detail("Undo removes them all; click one to change or delete it."),
                        };
                        match (report.failed, report.first_error) {
                            (0, _) | (_, None) => toast,
                            (failed, Some(e)) => Toast::new(toast::Kind::Error, format!("{} · {} failed", toast.title, plural(failed, "request")))
                                .detail(format!("Some text wasn't checked: {}", truncate_chars(&e, 160)))
                                .action("AI Settings…", toast::Action::OpenAiSettings),
                        }
                    }
                    Err(e) => {
                        log::error!("auto redact failed: {e:#}");
                        Toast::new(toast::Kind::Error, "AI redaction failed")
                            .detail(short_error(&e))
                            .action("AI Settings…", toast::Action::OpenAiSettings)
                    }
                };
                this.auto_finished(toast, window, cx);
            });
        }));
        cx.notify();
    }

    fn auto_finished(&mut self, toast: Toast, window: &mut Window, cx: &mut Context<Self>) {
        self.auto = None;
        self.show_toast(toast, window, cx);
    }

    fn mouse_down(&mut self, ev: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.focus.is_focused(window) {
            window.focus(&self.focus, cx);
        }
        if self.recording.as_mut().is_some_and(crate::recording::Setup::dismiss) {
            return cx.notify();
        }
        if std::mem::take(&mut self.text_menu) || std::mem::take(&mut self.align_menu) {
            return cx.notify();
        }
        if ev.button == MouseButton::Left && self.bg_menu.is_some() {
            self.commit_bg_hex(cx);
            self.bg_menu = None;
            return cx.notify();
        }
        if self.toast.as_ref().is_some_and(Toast::dismissable) {
            self.toast = None;
        }
        if !self.is_capture()
            && (f32::from(ev.position.y) < self.top_bar
                || (self.is_background_panel_open() && f32::from(ev.position.x) < self.sidebar_inset()))
        {
            if self.bg_menu.take().is_some() {
                self.commit_bg_hex(cx);
            }
            return cx.notify();
        }
        let p = self.viewport.to_image(ev.position);
        match ev.button {
            MouseButton::Left => {
                if !self.editor.text_pointer_down(p, ev.modifiers.shift, ev.click_count) {
                    if ev.click_count >= 2 && self.editor.double_click(p) {
                        return self.finish(Finish::Copy, window, cx);
                    }
                    let toggle = ev.modifiers.shift || ev.modifiers.secondary(cx);
                    self.editor.pointer_down_with(p, toggle);
                }
            }
            MouseButton::Right => match self.editor.right_click_at(p) {
                RightClick::Exit => return self.finish(Finish::Cancel, window, cx),
                RightClick::BackgroundMenu => {
                    self.open_bg_menu(Point { x: f32::from(ev.position.x), y: f32::from(ev.position.y) }, cx);
                }
                RightClick::Handled => {
                    self.bg_menu = None;
                }
            },
            _ => return,
        }
        cx.notify();
    }

    fn mouse_move(&mut self, ev: &MouseMoveEvent, canvas_hovered: bool, window: &Window, cx: &mut Context<Self>) {
        if self.editor.is_picking() && self.is_capture() {
            self.canvas_hovered = canvas_hovered;
            cx.notify();
        }
        if self.drag_toolbar(ev, window) {
            self.canvas_hovered = canvas_hovered;
            return cx.notify();
        }
        if self.slider.is_some() {
            self.drag_slider(ev.position.x);
            self.canvas_hovered = canvas_hovered;
            return cx.notify();
        }
        if self.bg_slider.is_some() {
            self.drag_bg_slider(ev.position.x);
            self.canvas_hovered = canvas_hovered;
            return cx.notify();
        }
        let before = (self.editor.revision(), self.editor.cursor(), self.editor.brush_ring(), self.canvas_hovered);
        self.editor.pointer_move_with(self.viewport.to_image(ev.position), ev.modifiers.shift, ev.modifiers.alt);
        self.canvas_hovered = canvas_hovered;
        if (self.editor.revision(), self.editor.cursor(), self.editor.brush_ring(), self.canvas_hovered) != before {
            cx.notify();
        }
    }

    fn mouse_up(&mut self, ev: &MouseUpEvent, cx: &mut Context<Self>) {
        if ev.button == MouseButton::Left && self.toolbar_drag.take().is_some() {
            cx.notify();
        } else if ev.button == MouseButton::Left && (self.slider.take().is_some() || self.bg_slider.take().is_some()) {
            self.editor.end_continuous_edit();
            cx.notify();
        } else if ev.button == MouseButton::Left {
            let zoom = self.viewport.zoom;
            self.editor.pointer_up(self.viewport.to_image(ev.position));
            let shift = self.editor.take_canvas_origin_shift();
            if shift != bluesnap_core::Point::default()
                && let Surface::Editor { pan, .. } = &mut self.surface
            {
                pan.x -= shift.x * zoom;
                pan.y -= shift.y * zoom;
            }
            cx.notify();
        }
    }

    fn scroll_wheel(&mut self, ev: &ScrollEvent, window: &Window, cx: &mut Context<Self>) {
        let closed_menu = self.bg_menu.take().is_some()
            || std::mem::take(&mut self.text_menu)
            || std::mem::take(&mut self.align_menu);
        let delta = ev.delta.pixel_delta(window.line_height());
        let (dx, dy) = (f32::from(delta.x), f32::from(delta.y));
        let cmd = ev.modifiers.secondary(cx);
        let shift = ev.modifiers.shift;
        if cmd && !self.is_capture() {
            let (fit, _) = self.fit_zoom(window);
            let native_zoom = Viewport::native(window.scale_factor()).zoom;
            if let Surface::Editor { zoom_override, .. } = &mut self.surface {
                let cur = zoom_override.unwrap_or(fit);
                let factor = if dy > 0.0 { 1.12 } else if dy < 0.0 { 1.0 / 1.12 } else { 1.0 };
                *zoom_override = Some((cur * factor).clamp(0.05, native_zoom * 4.0));
                cx.notify();
            }
            return;
        }
        if let Surface::Editor { pan, .. } = &mut self.surface {
            if shift && dx == 0.0 {
                pan.x -= dy;
            } else {
                pan.x -= dx;
                pan.y -= dy;
            }
            cx.notify();
        } else if closed_menu {
            cx.notify();
        }
    }

    fn write_clipboard(&mut self, content: CopyContent, done_msg: String, fail_title: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        let copy = cx.default_global::<EditorClipboard>().copy(content);
        crate::run_mode::begin_job(cx);
        cx.spawn_in(window, async move |this, cx| {
            let result = copy.await;
            this.update_in(cx, |this, window, cx| {
                let toast = match result {
                    Ok(()) => Toast::new(toast::Kind::Done, done_msg),
                    Err(e) => Toast::new(toast::Kind::Error, fail_title).detail(short_error(&e)),
                };
                this.show_toast(toast, window, cx);
            }).ok();
            gpui::AsyncApp::update(cx, crate::run_mode::end_job);
        }).detach();
    }

    fn copy_canvas_item(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (content, count) = if let Some(text) = self.editor.text_content() {
            if text.is_empty() {
                return;
            }
            (CopyContent::Text(text.to_owned()), 1)
        } else {
            let count = self.editor.selection_count();
            let Some((pixels, elements)) = self.editor.copy_selection() else { return };
            (CopyContent::Items { pixels, elements, scale: self.editor.scale() }, count)
        };
        let done_msg = if count >= 2 {
            format!("Copied {} to clipboard", plural(count, "item"))
        } else {
            "Copied to clipboard".into()
        };
        self.write_clipboard(content, done_msg, "Copy failed", window, cx);
    }

    /// Cuts the selected element(s) in the Composition Editor (copying them to
    /// the clipboard and removing them as one undoable step).
    pub fn cut_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_capture() {
            return;
        }
        let count = self.editor.selection_count();
        let Some((pixels, elements)) = self.editor.cut_selection() else { return };
        let content = CopyContent::Items { pixels, elements, scale: self.editor.scale() };
        let done_msg = if count >= 2 {
            format!("Cut {} to clipboard", plural(count, "item"))
        } else {
            "Cut to clipboard".into()
        };
        self.write_clipboard(content, done_msg, "Cut failed", window, cx);
        cx.notify();
    }

    fn paste(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.editor.is_dragging() {
            return;
        }
        let generation = self.document_generation;
        let editing = self.editor.is_editing_text();
        let selected = self.editor.selected_index();
        let read = cx.default_global::<EditorClipboard>().paste(editing);
        cx.spawn_in(window, async move |this, cx| {
            let result = read.await;
            this.update_in(cx, |this, window, cx| {
                if this.document_generation != generation || this.editor.is_dragging()
                    || this.editor.is_editing_text() != editing || (editing && this.editor.selected_index() != selected)
                {
                    return;
                }
                let message = match result {
                    Ok(Some(item)) => {
                        let canvas = this.editor.screen();
                        let visible = this.viewport.visible_image_rect(window.viewport_size()).intersect(&canvas).unwrap_or(canvas);
                        let placed = match item {
                            Paste::Elements(elements, scale) => this.editor.paste_elements(elements, scale),
                            Paste::Image(image) => this.editor.paste_image(image, visible.center()),
                            Paste::Text(text) => this.editor.paste_text(text, visible.center()),
                        };
                        (!placed).then(|| Toast::new(toast::Kind::Error, "Pasted content exceeds the canvas size limit"))
                    }
                    Ok(None) => Some(Toast::new(toast::Kind::Info, "No image or text to paste")),
                    Err(e) => Some(Toast::new(toast::Kind::Error, "Paste failed").detail(short_error(&e))),
                };
                if let Some(toast) = message {
                    this.show_toast(toast, window, cx);
                }
                cx.notify();
            }).ok();
        }).detach();
    }

    fn key_down(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let ks = &ev.keystroke;
        let plain = !ks.modifiers.modified();
        if self.editor.is_picking() && plain && !ev.is_held && ks.key == "f"
            && matches!(self.surface, Surface::Capture { permission_url: None, .. })
        {
            self.editor.select_full_screen();
            return cx.notify();
        }
        if let Some(rec) = self.recording.as_mut() {
            if ks.key == "escape" {
                if rec.dismiss() {
                    cx.notify();
                } else {
                    self.leave_recorder(window, cx);
                }
            } else if plain && !ev.is_held && matches!(ks.key.as_str(), "enter" | "r") {
                self.start_recording(window, cx);
            }
            return;
        }
        if self.bg_menu.is_some() && self.bg_hex_input.read(cx).focus_handle(cx).is_focused(window) {
            if ev.keystroke.key.eq_ignore_ascii_case("escape") {
                self.bg_menu = None;
                window.focus(&self.focus, cx);
                cx.stop_propagation();
                cx.notify();
            }
            return;
        }
        let cmd = ks.modifiers.secondary(cx);
        let shift = ks.modifiers.shift;
        let alt = ks.modifiers.alt;
        let word_mod = if cfg!(target_os = "macos") { alt } else { cmd };
        let line_mod = cfg!(target_os = "macos") && cmd;
        let doc_mod = if cfg!(target_os = "macos") { cmd } else { ks.modifiers.control };
        let editing = self.editor.is_editing_text();
        if editing && self.editor.text_marked().is_some() {
            return;
        }
        let key = ks.key.to_ascii_lowercase();
        match key.as_str() {
            "r" if !editing && !cmd && !alt && self.is_capture() => return self.show_recorder(cx),
            "escape" if self.text_menu || self.align_menu => {
                self.text_menu = false;
                self.align_menu = false;
            }
            "escape" if self.bg_menu.is_some() => self.bg_menu = None,
            "i" if !editing && self.loupe_target(window).is_some() => self.copy_color(window, cx),
            "escape" if editing => self.editor.finish_text(),
            "escape" if !self.is_capture() && self.editor.clear_tool_or_selection() => {}
            "escape" if self.is_capture() => return self.finish(Finish::Cancel, window, cx),
            "enter" if editing => self.editor.text_key(TextKey::Newline),
            "enter" if self.is_capture() => return self.finish(Finish::Copy, window, cx),
            "backspace" if editing => self.editor.text_key(if word_mod {
                TextKey::DeleteWordLeft
            } else {
                TextKey::Backspace
            }),
            "delete" if editing => self.editor.text_key(if word_mod {
                TextKey::DeleteWordRight
            } else {
                TextKey::Delete
            }),
            "left" if editing => self.editor.text_key(match (line_mod, word_mod, shift) {
                (true, _, true) => TextKey::SelectHome,
                (true, _, false) => TextKey::Home,
                (false, true, true) => TextKey::SelectWordLeft,
                (false, true, false) => TextKey::WordLeft,
                (false, false, true) => TextKey::SelectLeft,
                (false, false, false) => TextKey::Left,
            }),
            "right" if editing => self.editor.text_key(match (line_mod, word_mod, shift) {
                (true, _, true) => TextKey::SelectEnd,
                (true, _, false) => TextKey::End,
                (false, true, true) => TextKey::SelectWordRight,
                (false, true, false) => TextKey::WordRight,
                (false, false, true) => TextKey::SelectRight,
                (false, false, false) => TextKey::Right,
            }),
            "up" if editing => self.editor.text_key(match (line_mod, shift) {
                (true, true) => TextKey::SelectDocStart,
                (true, false) => TextKey::DocStart,
                (false, true) => TextKey::SelectUp,
                (false, false) => TextKey::Up,
            }),
            "down" if editing => self.editor.text_key(match (line_mod, shift) {
                (true, true) => TextKey::SelectDocEnd,
                (true, false) => TextKey::DocEnd,
                (false, true) => TextKey::SelectDown,
                (false, false) => TextKey::Down,
            }),
            dir @ ("left" | "right" | "up" | "down")
                if !editing && !cmd && !alt && !self.is_capture() && self.editor.selection_count() >= 1 =>
            {
                let step = if shift { 10.0 } else { 1.0 } * self.editor.scale();
                let delta = match dir {
                    "left" => bluesnap_core::Point::new(-step, 0.0),
                    "right" => bluesnap_core::Point::new(step, 0.0),
                    "up" => bluesnap_core::Point::new(0.0, -step),
                    _ => bluesnap_core::Point::new(0.0, step),
                };
                if self.editor.nudge_selected(delta) {
                    let shift = self.editor.take_canvas_origin_shift();
                    if shift != bluesnap_core::Point::default()
                        && let Surface::Editor { pan, .. } = &mut self.surface
                    {
                        let zoom = self.viewport.zoom;
                        pan.x -= shift.x * zoom;
                        pan.y -= shift.y * zoom;
                    }
                }
            }
            "home" if editing => self.editor.text_key(match (doc_mod, shift) {
                (true, true) => TextKey::SelectDocStart,
                (true, false) => TextKey::DocStart,
                (false, true) => TextKey::SelectHome,
                (false, false) => TextKey::Home,
            }),
            "end" if editing => self.editor.text_key(match (doc_mod, shift) {
                (true, true) => TextKey::SelectDocEnd,
                (true, false) => TextKey::DocEnd,
                (false, true) => TextKey::SelectEnd,
                (false, false) => TextKey::End,
            }),
            "a" if cmd && editing => self.editor.text_key(TextKey::SelectAll),
            "a" if cmd && !editing => {
                self.editor.select_all();
            }
            "x" if cmd && editing => {
                if let Some(selected) = self.editor.text_selected().map(str::to_owned) {
                    cx.write_to_clipboard(ClipboardItem::new_string(selected));
                    self.editor.text_key(TextKey::Backspace);
                }
            }
            "x" if cmd && !editing && !self.is_capture() => self.cut_selection(window, cx),
            "b" if !cmd && !alt && !shift && !editing && !self.is_capture() => {
                self.toggle_background_panel();
            }
            "v" if !cmd && !alt && !shift && !editing && !self.is_capture() => {
                self.editor.activate_pointer();
            }
            "n" if cmd && !self.is_capture() => {
                cx.defer(crate::editor_window::open_new_empty);
            }
            "c" if cmd && editing => {
                if let Some(selected) = self.editor.text_selected().map(str::to_owned) {
                    cx.write_to_clipboard(ClipboardItem::new_string(selected));
                } else if !self.is_capture() {
                    self.copy_canvas_item(window, cx);
                }
            }
            "v" if cmd && editing && self.is_capture() => {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text())
                    && !text.is_empty()
                {
                    self.editor.text_replace(None, &text, false, None);
                }
            }
            "backspace" | "delete" => {
                self.editor.delete_selected();
            }
            "[" if !editing && !self.is_capture() => {
                let order = if shift { LayerOrder::ToBack } else { LayerOrder::Backward };
                self.editor.reorder_selected(order);
            }
            "]" if !editing && !self.is_capture() => {
                let order = if shift { LayerOrder::ToFront } else { LayerOrder::Forward };
                self.editor.reorder_selected(order);
            }
            "z" if cmd && shift => {
                self.editor.redo();
            }
            "z" if cmd => {
                self.editor.undo();
            }
            "y" if cmd && !cfg!(target_os = "macos") && !shift => {
                self.editor.redo();
            }
            "o" if cmd && !self.is_capture() => {
                let target = window.window_handle().downcast::<CanvasView>();
                let owner = bluesnap_platform::window_ref(window).ok();
                cx.defer(move |cx| crate::editor_window::prompt_open_file(false, target, owner, cx));
            }
            "0" if cmd && !self.is_capture() => {
                if let Surface::Editor { pan, zoom_override, .. } = &mut self.surface {
                    *zoom_override = None;
                    *pan = Point { x: 0.0, y: 0.0 };
                }
            }
            "=" | "+" if cmd && !self.is_capture() => {
                let (fit, _) = self.fit_zoom(window);
                let max_z = Viewport::native(window.scale_factor()).zoom * 4.0;
                if let Surface::Editor { zoom_override, .. } = &mut self.surface {
                    *zoom_override = Some((zoom_override.unwrap_or(fit) * 1.18).min(max_z));
                }
            }
            "-" if cmd && !self.is_capture() => {
                let (fit, _) = self.fit_zoom(window);
                if let Surface::Editor { zoom_override, .. } = &mut self.surface {
                    *zoom_override = Some((zoom_override.unwrap_or(fit) / 1.18).max(0.05));
                }
            }
            "c" if cmd && !editing && self.is_capture() => return self.finish(Finish::Copy, window, cx),
            "c" if cmd && !self.is_capture() => self.copy_canvas_item(window, cx),
            "v" if cmd && !self.is_capture() => self.paste(window, cx),
            "s" if cmd => return self.finish(Finish::Save, window, cx),
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn layer_ops(&self) -> Option<(bool, bool)> {
        if self.is_capture() {
            None
        } else {
            self.editor.can_reorder_selected()
        }
    }

    fn style_panel_size(&self, max_width: f32) -> Option<(f32, f32)> {
        let layer_ops = self.layer_ops();
        if let Some((tool, _)) = self.editor.current_style() {
            Some(toolbar::style_bar_size_ex(tool, layer_ops.is_some()))
        } else if !self.is_capture()
            && let Some(ms) = self.editor.multi_style()
        {
            Some(toolbar::selection_bar_size(ms, max_width))
        } else if !self.is_capture() && self.editor.selected_is_image() && layer_ops.is_some() {
            Some(toolbar::image_bar_size())
        } else {
            None
        }
    }

    fn panel_layout(&self, window: &Window) -> PanelLayout {
        if let Some(toolbar) = self.recording_bar(window) {
            return PanelLayout { toolbar, style_bar: None };
        }
        let width = f32::from(window.viewport_size().width);
        let style = self.style_panel_size((width - 2.0 * DOC_INSET).max(200.0));
        let groups = self.toolbar_groups();
        if self.is_capture() {
            let sel = self.editor.selection().unwrap_or_default();
            let screen = self.viewport.to_window_rect(self.editor.screen());
            let area = self.viewport.to_window_rect(sel);
            let size = toolbar::toolbar_size(groups, screen.w);
            if let Some(pos) = self.active_toolbar_pos() {
                return place_panels_at(pos, Some(area), screen, size, style, PANEL_GAP);
            }
            let mut panels = place_panels(area, screen, size, style, toolbar::tallest_style_bar(), PANEL_GAP);
            if size.1 > toolbar::panel_size(groups, 0.).1 {
                // A wrapped toolbar has room to center on a portrait selection.
                let center = |w: f32| {
                    let inset = PANEL_GAP.min(((screen.w - w) / 2.).max(0.));
                    (area.center().x - w / 2.).min(screen.right() - w - inset).max(screen.x + inset).round()
                };
                panels.toolbar.x = center(size.0);
                if let Some(style_dims) = style {
                    let outside = if panels.toolbar.y >= area.bottom() {
                        Some((area, true))
                    } else if panels.toolbar.bottom() <= area.y {
                        Some((area, false))
                    } else {
                        None
                    };
                    let mut placed = place_style_bar(panels.toolbar, outside, screen, style_dims, PANEL_GAP);
                    if placed.bottom() <= panels.toolbar.y || placed.y >= panels.toolbar.bottom() {
                        placed.x = center(placed.w);
                    }
                    panels.style_bar = Some(placed);
                }
            }
            panels
        } else {
            let (tw, th) = toolbar::panel_size(groups, 0.0);
            let toolbar = PxRect::new(DOC_INSET, DOC_INSET, tw, th);
            let style = style.map(|(sw, sh)| {
                let beside = DOC_INSET + tw + PANEL_GAP;
                if beside + sw + DOC_INSET <= width && sh <= th {
                    PxRect::new(beside, DOC_INSET + (th - sh) / 2.0, sw, sh)
                } else {
                    PxRect::new(DOC_INSET, DOC_INSET + th + PANEL_GAP, sw, sh)
                }
            });
            PanelLayout { toolbar, style_bar: style }
        }
    }

    fn scene(
        &self,
        entity: Entity<Self>,
        bands: Vec<SceneBand>,
        backdrop_gpu: Option<BackdropTexture>,
        window: &Window,
    ) -> Scene {
        let e = &self.editor;
        let v = &self.viewport;
        let window_bounds = Bounds::new(point(px(0.), px(0.)), window.viewport_size());
        let canvas_rect = e.active_canvas_rect();
        let canvas_bounds = v.to_window(canvas_rect);
        let (dim, selection_frame, backdrop, canvas_surface, canvas_handles, capture_tiles) = match &self.surface {
            Surface::Capture { screenshot, .. } => {
                let active = e.active_rect().map(|r| v.to_window(r));
                let handles = match e.selection() {
                    Some(sel) if e.selection_mode() == SelectionMode::Pick => bluesnap_core::geom::Handle::ALL
                        .iter()
                        .map(|h| v.point_to_window(sel.handle_point(*h)))
                        .collect(),
                    _ => Vec::new(),
                };
                (Some(active), active.map(|a| (a, handles)), None, None, Vec::new(), screenshot.visible(v, window_bounds))
            }
            Surface::Editor { .. } => {
                let canvas_bg = e.background_color().unwrap_or(bluesnap_core::Color::rgb(0xFFFFFF));
                let handles = e.canvas_handles().into_iter().map(|p| v.point_to_window(p)).collect();
                (None, None, Some(rgb(0xE5E7EB).into()), Some(canvas_bg), handles, Vec::new())
            }
        };
        let backdrop_image = backdrop_gpu.map(|((sw, sh), img)| {
            let cover = backdrop_cover_rect(canvas_rect, sw, sh);
            (v.to_window(cover), img)
        });
        let card_shadows = e
            .background_style()
            .and_then(|s| card_shadow_specs(s.shadow, e.scale()))
            .map(|specs| {
                specs
                    .into_iter()
                    .map(|sp| BoxShadow {
                        color: Hsla { h: 0.0, s: 0.0, l: 0.0, a: sp.alpha },
                        offset: point(px(0.0), px(sp.offset_y * v.zoom)),
                        blur_radius: px(sp.sigma * v.zoom),
                        spread_radius: px(sp.spread * v.zoom),
                        inset: false,
                    })
                    .collect()
            })
            .unwrap_or_default();
        let sidebar_rect = self
            .sidebar_bounds(window)
            .map(|(x, y, w, h)| Bounds::new(point(px(x), px(y)), size(px(w), px(h))));
        let top_bar = (!self.is_capture()).then_some(px(self.top_bar));
        Scene {
            entity,
            focus: self.focus.clone(),
            backdrop,
            canvas_surface,
            backdrop_image,
            card_shadows,
            top_bar,
            sidebar_rect,
            canvas_bounds,
            canvas_handles,
            capture_tiles,
            bands,
            clip: e.selection().map(|r| v.to_window(r)),
            dim,
            selection_frame,
            shape_frame: e
                .selected_frame()
                .map(|(r, hs)| (v.to_window(r), hs.into_iter().map(|p| v.point_to_window(p)).collect())),
            multi_frames: e.multi_selection_frames().into_iter().map(|r| v.to_window(r)).collect(),
            snap_guides: e
                .snap_guides()
                .iter()
                .map(|g| {
                    let (dark, light, end_caps): (Hsla, Hsla, bool) = match g.kind {
                        bluesnap_core::GuideKind::CanvasCenter | bluesnap_core::GuideKind::CanvasMargin => {
                            (rgba(0x1677_FFE0).into(), rgba(0xFFFF_FFE6).into(), false)
                        }
                        bluesnap_core::GuideKind::SiblingGap => {
                            (rgba(0x1E29_3BE0).into(), rgba(0xFFFF_FFE6).into(), true)
                        }
                        bluesnap_core::GuideKind::SiblingEdge | bluesnap_core::GuideKind::SiblingCenter => {
                            (rgba(0x1E29_3BE0).into(), rgba(0xFFFF_FFE6).into(), false)
                        }
                    };
                    let (pos, start, end) = match g.axis {
                        bluesnap_core::GuideAxis::Vertical => {
                            let p0 = v.point_to_window(bluesnap_core::Point::new(g.position, g.span_start));
                            let p1 = v.point_to_window(bluesnap_core::Point::new(g.position, g.span_end));
                            (f32::from(p0.x).round(), f32::from(p0.y), f32::from(p1.y))
                        }
                        bluesnap_core::GuideAxis::Horizontal => {
                            let p0 = v.point_to_window(bluesnap_core::Point::new(g.span_start, g.position));
                            let p1 = v.point_to_window(bluesnap_core::Point::new(g.span_end, g.position));
                            (f32::from(p0.y).round(), f32::from(p0.x), f32::from(p1.x))
                        }
                    };
                    PaintedGuide { axis: g.axis, pos, start, end, dark, light, end_caps }
                })
                .collect(),
            marquee: e.marquee().map(|r| v.to_window(r)),
            text_frame: e
                .text_frame()
                .map(|(r, hs)| (v.to_window(r), hs.into_iter().map(|p| v.point_to_window(p)).collect())),
            text_selection: e.text_selection_rects().into_iter().map(|r| v.to_window(r)).collect(),
            text_selection_color: match e.text_box_color() {
                Some(c) if c.b > 160 && c.b > c.r.saturating_add(40) => rgba(0xFFFF_FF66).into(),
                _ => rgba(0x1677_FF59).into(),
            },
            brush_ring: e.brush_ring().map(|b| {
                let z = |d: f32| px(d * v.zoom);
                (v.point_to_window(b.center), size(z(b.half_width), z(b.half_height)), z(b.corner))
            }),
            caret: e.text_caret_rect().map(|r| {
                let color = e.text_ink().unwrap_or(THEME_BLUE);
                (v.to_window(r), hsla(color))
            }),
            editor_cursor: e.cursor(),
            dragging: e.is_dragging(),
            toolbar_dragging: self.toolbar_drag.is_some(),
            cursor: match e.cursor() {
                CursorKind::Default => CursorStyle::Arrow,
                CursorKind::Crosshair => CursorStyle::Crosshair,
                CursorKind::Move => CursorStyle::OpenHand,
                CursorKind::Text => CursorStyle::IBeam,
                CursorKind::ResizeNwSe => CursorStyle::ResizeUpLeftDownRight,
                CursorKind::ResizeNeSw => CursorStyle::ResizeUpRightDownLeft,
                CursorKind::ResizeNs => CursorStyle::ResizeUpDown,
                CursorKind::ResizeEw => CursorStyle::ResizeLeftRight,
            },
            editing_text: e.is_editing_text(),
        }
    }
}

impl Render for CanvasView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if std::mem::take(&mut self.refocus_canvas) && !self.focus.is_focused(window) {
            window.focus(&self.focus, cx);
        }
        self.sync_toolbar_anchor();
        self.layout(window);
        let (bands, backdrop_gpu) = self.sync_gpu_resources(window);

        let scene = self.scene(cx.entity(), bands, backdrop_gpu, window);
        let mut root = div()
            .size_full()
            .relative()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .on_modifiers_changed(cx.listener(|this, ev: &ModifiersChangedEvent, _, cx| {
                let before = this.editor.revision();
                this.editor.modifiers_changed(ev.modifiers.shift, ev.modifiers.alt);
                if this.editor.revision() != before {
                    cx.notify();
                }
            }))
            .child(
                canvas(
                    |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
                    move |bounds, hitbox, window, cx| scene.paint(bounds, hitbox, window, cx),
                )
                .absolute()
                .size_full(),
            );

        if self.editor.is_picking() && !self.editor.is_dragging()
            && matches!(self.surface, Surface::Capture { permission_url: None, .. })
        {
            let hint = if self.recording.is_some() { "Record" } else { "Capture" };
            root = root.child(overlay(
                OverlayLayer::Toolbar,
                div().absolute().top(px(24.)).w_full().flex().justify_center().child(
                    theme::card()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .text_size(px(13.))
                        .px(px(12.))
                        .py(px(7.))
                        .child(div().text_color(rgb(theme::LINK)).font_weight(gpui::FontWeight::SEMIBOLD).child(hint))
                        .child(div().h(px(16.)).w(px(1.)).mx(px(3.)).bg(rgb(theme::LINE)))
                        .child(if bluesnap_platform::wayland() { "Drag an area" } else { "Click a window or drag an area" })
                        .child(div().h(px(16.)).w(px(1.)).mx(px(3.)).bg(rgb(theme::LINE)))
                        .child(div().px(px(6.)).py(px(1.)).rounded(px(4.)).bg(rgb(theme::SELECTED))
                            .text_color(rgb(theme::LINK)).font_weight(gpui::FontWeight::SEMIBOLD).child("F"))
                        .child(if bluesnap_platform::wayland() { "Entire source" } else { "Full screen" }),
                ),
            ));
        }
        let panels = self.editor.toolbar_visible().then(|| self.panel_layout(window));
        // Size badge: shown on Capture selection, or while resizing the Editor canvas.
        let show_size_badge = self.is_capture() || self.editor.is_resizing_canvas();
        if show_size_badge
            && let Some(active) = self.editor.active_rect()
        {
            let label = format!("{} × {}", active.w.round() as i32, active.h.round() as i32);
            let win_size = window.viewport_size();
            let sb = self.sidebar_inset();
            let bounds_rect = PxRect::new(
                sb,
                self.top_bar,
                (f32::from(win_size.width) - sb).max(40.0),
                (f32::from(win_size.height) - self.top_bar).max(40.0),
            );
            let badge = size_badge(label, self.viewport.to_window_rect(active), bounds_rect, panels);
            root = root.child(overlay(OverlayLayer::SizeBadge, badge));
        }

        if let Some((cursor, pixel)) = self.loupe_target(window)
            && let Some(doc) = self.editor.capture_document()
        {
            let selection = self.editor.active_rect();
            let loupe = self.loupe.element(doc, pixel, cursor, selection, window.viewport_size(), window);
            root = root.child(overlay(OverlayLayer::Loupe, loupe));
        }

        if !self.is_capture() {
            let win_size = window.viewport_size();
            let (win_w, win_h) = (f32::from(win_size.width), f32::from(win_size.height));
            for g in self.editor.snap_guides() {
                let Some(label) = g.label.clone() else { continue };
                let mid = match g.axis {
                    bluesnap_core::GuideAxis::Vertical => self.viewport.point_to_window(
                        bluesnap_core::Point::new(g.position, (g.span_start + g.span_end) * 0.5),
                    ),
                    bluesnap_core::GuideAxis::Horizontal => self.viewport.point_to_window(
                        bluesnap_core::Point::new((g.span_start + g.span_end) * 0.5, g.position),
                    ),
                };
                let bx = (f32::from(mid.x) - 14.0).clamp(4.0, (win_w - 36.0).max(4.0));
                let by = (f32::from(mid.y) - 8.0).clamp(self.top_bar + 4.0, (win_h - 20.0).max(4.0));
                root = root.child(overlay(
                    OverlayLayer::SizeBadge,
                    div()
                        .absolute()
                        .left(px(bx))
                        .top(px(by))
                        .px(px(5.))
                        .py(px(1.))
                        .rounded(px(4.))
                        .bg(rgba(0x1E29_3BE6))
                        .border_1()
                        .border_color(rgba(0xFFFF_FF40))
                        .text_color(white())
                        .text_size(px(10.))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child(label),
                ));
            }
        }

        if crate::demo::enabled() {
            self.report_layout(window);
        }
        let back = self.capture_mode() == Some(CaptureMode::Standard);
        let dragging_toolbar = self.is_dragging_toolbar();
        let moved_toolbar = self.has_custom_toolbar_pos();
        if let Some(setup) = &mut self.recording {
            if let (Some(PanelLayout { toolbar, .. }), Some(area)) = (panels, self.editor.selection()) {
                let rect = self.viewport.to_window_rect(area);
                root = root.child(overlay(
                    OverlayLayer::Toolbar,
                    setup.render(rect, toolbar, &self.editor, back, dragging_toolbar, moved_toolbar, window, cx),
                ));
            } else if self.editor.selection().is_none() {
                setup.stop_camera(window);
            }
        } else if let Some(PanelLayout { toolbar: toolbar_at, style_bar: style_at }) = panels {
            let groups = self.toolbar_groups();
            let toolbar_mode = self.toolbar_mode();
            let auto = self.auto_state();
            let layer_ops = self.layer_ops();
            let draggable = self.is_capture();
            root = root.child(overlay(
                OverlayLayer::Toolbar,
                toolbar::toolbar(self, groups, toolbar_mode, toolbar_at, cx),
            ));
            if let (Some((tool, style)), Some(at)) = (self.editor.current_style(), style_at) {
                root = root.child(overlay(
                    OverlayLayer::Toolbar,
                    if let Some(redaction) = self.editor.current_redaction() {
                        toolbar::redact_bar(redaction, style.size, auto, layer_ops, draggable, at.x, at.y, cx)
                    } else if let Some(opacity) = self.editor.current_spotlight_opacity() {
                        toolbar::spotlight_bar(opacity, layer_ops, draggable, at.x, at.y, cx)
                    } else {
                        let extra = if let Some(numbering) = self.editor.current_counter_format() {
                            toolbar::Extra::Numbering(numbering)
                        } else if let Some(text) = self.editor.current_text_style() {
                            toolbar::Extra::TextStyle(text, self.text_menu)
                        } else if let Some(arrow) = self.editor.current_arrow_style() {
                            toolbar::Extra::ArrowStyle(arrow)
                        } else {
                            toolbar::Extra::None
                        };
                        toolbar::style_bar(tool, style, extra, layer_ops, draggable, at.x, at.y, cx)
                    },
                ));
                if let Some(current) = self.editor.current_text_style().filter(|_| self.text_menu) {
                    let prefer_above = self.is_capture() && at.y < toolbar_at.y;
                    let (button_x, _) = toolbar::text_style_button(at.x);
                    let menu = self.text_menu(Some(current), style.color, button_x, at.y, at.h, prefer_above, window, cx);
                    root = root.child(overlay(OverlayLayer::Menu, menu));
                } else {
                    self.text_menu = false;
                }
                self.align_menu = false;
            } else if let (false, Some(at), Some(ms)) = (self.is_capture(), style_at, self.editor.multi_style()) {
                root = root.child(overlay(
                    OverlayLayer::Toolbar,
                    toolbar::selection_bar(self.editor.selection_count(), ms, self.align_menu, self.text_menu, at, cx),
                ));
                if self.align_menu
                    && let Some((bx, by, _, bh)) = toolbar::selection_align_button(ms, at)
                {
                    let (mx, my) = self.align_menu_origin(bx, by, bh + toolbar::PAD + 1.0, window);
                    root = root.child(overlay(
                        OverlayLayer::Menu,
                        toolbar::align_menu(self.editor.selection_count(), mx, my, cx),
                    ));
                } else {
                    self.align_menu = false;
                }
                if self.text_menu
                    && let Some(current) = ms.text_style
                    && let Some((bx, by, _, bh)) = toolbar::selection_text_style_button(ms, at)
                {
                    let color = self.editor.multi_text_preview_color().unwrap_or(bluesnap_core::PALETTE[0]);
                    let menu = self.text_menu(current, color, bx, by, bh + toolbar::PAD + 1.0, false, window, cx);
                    root = root.child(overlay(OverlayLayer::Menu, menu));
                } else {
                    self.text_menu = false;
                }
            } else if let (true, Some(ops), Some(at)) = (self.editor.selected_is_image(), layer_ops, style_at) {
                self.text_menu = false;
                self.align_menu = false;
                root = root.child(overlay(OverlayLayer::Toolbar, toolbar::image_bar(ops, at.x, at.y, cx)));
            } else {
                self.text_menu = false;
                self.align_menu = false;
            }
        }

        if let Some((sl, st, _sw, sh)) = self.sidebar_bounds(window)
            && let Some(current_bg) = self.editor.background_color()
            && let Some(style) = self.editor.background_style().cloned()
            && let Surface::Editor { bg_more_gradients, bg_thumbs, .. } = &mut self.surface
        {
            let show_all = *bg_more_gradients;
            let panel = background_panel::render(current_bg, &style, bg_thumbs, show_all, sl, st, sh, window, cx);
            root = root.child(overlay(OverlayLayer::Sidebar, panel));
        }

        if let Surface::Capture { permission_url: Some(url), .. } = self.surface {
            root = root.child(overlay(OverlayLayer::PermissionBanner, permission_banner(url, cx)));
        }

        if let (Some(anchor), Some(current_bg)) = (self.bg_menu, self.editor.background_color()) {
            let (mx, my) = self.bg_menu_origin(anchor, window);
            let has_custom = bluesnap_platform::Native::HAS_COLOR_DIALOG;
            let preview = toolbar::parse_bg_hex(self.bg_hex_input.read(cx).value()).unwrap_or(current_bg);
            root = root.child(overlay(
                OverlayLayer::Menu,
                toolbar::background_menu(current_bg, preview, &self.bg_hex_input, has_custom, mx, my, cx),
            ));
        }

        if let Some(toast) = &self.toast {
            let win = window.viewport_size();
            let (win_w, win_h) = (f32::from(win.width), f32::from(win.height));
            let toast_size = toast::estimated_size(toast, win_w);
            let screen = PxRect::new(0.0, 0.0, win_w, win_h);
            let (center_x, top) = match (&self.surface, self.editor.selection()) {
                (Surface::Capture { .. }, Some(sel)) => {
                    let sel_win = self.viewport.to_window_rect(sel).intersect(&screen).unwrap_or(screen);
                    let mut occupied = Vec::with_capacity(2);
                    if let Some(layout) = panels {
                        occupied.push(layout.toolbar);
                        occupied.extend(layout.style_bar);
                    }
                    let placed = place_toast(sel_win, screen, toast_size, &occupied, 12.0, PANEL_GAP, 8.0);
                    (sel_win.center().x, placed.y)
                }
                _ => {
                    let style_bottom = panels.and_then(|p| p.style_bar).map_or(0.0, |bar| bar.bottom());
                    let preferred = self.top_bar.max(style_bottom) + 8.0;
                    let sb = self.sidebar_inset();
                    (sb + (win_w - sb) / 2.0, preferred.clamp(8.0, (win_h - toast_size.1 - 8.0).max(8.0)))
                }
            };
            let entity = cx.entity();
            let close = cx.entity();
            root = root.child(overlay(
                OverlayLayer::Toast,
                toast::render(
                    toast,
                    center_x,
                    top,
                    win_w,
                    move |action, _, cx| entity.update(cx, |this, cx| this.toast_action(action, cx)),
                    move |_, cx| {
                        close.update(cx, |this, cx| {
                            this.toast = None;
                            cx.notify();
                        })
                    },
                ),
            ));
        }

        root
    }
}

enum SceneBand {
    Image {
        bounds: Bounds<Pixels>,
        radius: Pixels,
        tiles: Vec<(Bounds<Pixels>, Corners<Pixels>, Arc<RenderImage>)>,
    },
    Layer(Bounds<Pixels>, Arc<RenderImage>),
}

struct PaintedGuide {
    axis: bluesnap_core::GuideAxis,
    pos: f32,
    start: f32,
    end: f32,
    dark: Hsla,
    light: Hsla,
    end_caps: bool,
}

/// Paints a 1px dual-tone dashed alignment guide (alternating dark and light
/// dashes) so it reads as crisp dashed gray on light surfaces, automatically
/// flips to crisp dashed white on dark surfaces, and never blends into solid
/// red/colored user markups.
fn paint_dashed_guide(g: &PaintedGuide, clip: Bounds<Pixels>, window: &mut Window) {
    const DASH: f32 = 4.0;
    let (min_c, max_c) = match g.axis {
        bluesnap_core::GuideAxis::Vertical => (f32::from(clip.top()), f32::from(clip.bottom())),
        bluesnap_core::GuideAxis::Horizontal => (f32::from(clip.left()), f32::from(clip.right())),
    };
    let s = g.start.min(g.end).max(min_c);
    let e = g.start.max(g.end).min(max_c);
    if e <= s {
        return;
    }
    let mut t = s;
    let mut idx = 0usize;
    while t < e {
        let len = (e - t).min(DASH);
        let color = if idx.is_multiple_of(2) { g.dark } else { g.light };
        let q = match g.axis {
            bluesnap_core::GuideAxis::Vertical => Bounds::new(point(px(g.pos), px(t)), size(px(1.0), px(len))),
            bluesnap_core::GuideAxis::Horizontal => Bounds::new(point(px(t), px(g.pos)), size(px(len), px(1.0))),
        };
        window.paint_quad(fill(q, color));
        t += DASH;
        idx += 1;
    }
    if g.end_caps {
        for cap_pos in [s, (e - 1.0).max(s)] {
            let (q_dark, q_light) = match g.axis {
                bluesnap_core::GuideAxis::Vertical => (
                    Bounds::new(point(px(g.pos - 2.0), px(cap_pos)), size(px(5.0), px(1.0))),
                    Bounds::new(point(px(g.pos - 2.0), px(cap_pos + 1.0)), size(px(5.0), px(1.0))),
                ),
                bluesnap_core::GuideAxis::Horizontal => (
                    Bounds::new(point(px(cap_pos), px(g.pos - 2.0)), size(px(1.0), px(5.0))),
                    Bounds::new(point(px(cap_pos + 1.0), px(g.pos - 2.0)), size(px(1.0), px(5.0))),
                ),
            };
            window.paint_quad(fill(q_light, g.light));
            window.paint_quad(fill(q_dark, g.dark));
        }
    }
}

struct Scene {
    entity: Entity<CanvasView>,
    focus: FocusHandle,
    backdrop: Option<Hsla>,
    canvas_surface: Option<bluesnap_core::Color>,
    backdrop_image: Option<(Bounds<Pixels>, Arc<RenderImage>)>,
    card_shadows: Vec<BoxShadow>,
    top_bar: Option<Pixels>,
    sidebar_rect: Option<Bounds<Pixels>>,
    canvas_bounds: Bounds<Pixels>,
    canvas_handles: Vec<Point<Pixels>>,
    capture_tiles: Vec<(Bounds<Pixels>, Arc<RenderImage>)>,
    bands: Vec<SceneBand>,
    clip: Option<Bounds<Pixels>>,
    dim: Option<Option<Bounds<Pixels>>>,
    selection_frame: Option<(Bounds<Pixels>, Vec<Point<Pixels>>)>,
    shape_frame: Option<(Bounds<Pixels>, Vec<Point<Pixels>>)>,
    multi_frames: Vec<Bounds<Pixels>>,
    snap_guides: Vec<PaintedGuide>,
    marquee: Option<Bounds<Pixels>>,
    text_frame: Option<(Bounds<Pixels>, Vec<Point<Pixels>>)>,
    text_selection: Vec<Bounds<Pixels>>,
    text_selection_color: Hsla,
    brush_ring: Option<(Point<Pixels>, gpui::Size<Pixels>, Pixels)>,
    caret: Option<(Bounds<Pixels>, Hsla)>,
    editor_cursor: CursorKind,
    dragging: bool,
    toolbar_dragging: bool,
    cursor: CursorStyle,
    editing_text: bool,
}

impl Scene {
    fn paint(self, bounds: Bounds<Pixels>, hitbox: Hitbox, window: &mut Window, cx: &mut App) {
        let blue = hsla(THEME_BLUE);
        if let Some(backdrop) = self.backdrop {
            window.paint_quad(fill(bounds, backdrop));
            if let Some(bg) = self.canvas_surface {
                if bg.is_transparent() {
                    window.paint_quad(fill(self.canvas_bounds, white()));
                    let vis = self.canvas_bounds.intersect(&bounds);
                    if vis.size.width > px(0.) && vis.size.height > px(0.) {
                        window.with_content_mask(Some(ContentMask { bounds: vis }), |window| {
                            let cell = 14.0f32;
                            let ox = f32::from(self.canvas_bounds.origin.x);
                            let oy = f32::from(self.canvas_bounds.origin.y);
                            let c0 = ((f32::from(vis.left()) - ox) / cell).floor().max(0.0) as i32;
                            let c1 = ((f32::from(vis.right()) - ox) / cell).ceil().max(0.0) as i32;
                            let r0 = ((f32::from(vis.top()) - oy) / cell).floor().max(0.0) as i32;
                            let r1 = ((f32::from(vis.bottom()) - oy) / cell).ceil().max(0.0) as i32;
                            let checker: Hsla = rgb(0xCBD5E1).into();
                            for r in r0..r1 {
                                for c in c0..c1 {
                                    if (r + c) % 2 == 0 {
                                        let q = Bounds::new(
                                            point(px(ox + c as f32 * cell), px(oy + r as f32 * cell)),
                                            size(px(cell), px(cell)),
                                        );
                                        window.paint_quad(fill(q, checker));
                                    }
                                }
                            }
                        });
                    }
                } else {
                    window.paint_quad(fill(self.canvas_bounds, hsla(bg)));
                }
            }
            if let Some((cover_bounds, image)) = self.backdrop_image {
                window.paint_image(self.canvas_bounds, cover_bounds, Corners::default(), image, 0, false).ok();
            }
            let frame = self.canvas_bounds.dilate(px(1.));
            window.paint_quad(quad(frame, px(0.), transparent_black(), px(1.), rgba(0x0000_0029), BorderStyle::Solid));
        }

        if !self.capture_tiles.is_empty() {
            paint_tiles(self.capture_tiles, window);
        }

        let dim = rgba(0x0000_0073);
        match self.dim {
            Some(Some(a)) => {
                let (l, t, r, b) = (a.left(), a.top(), a.right(), a.bottom());
                let (w, h) = (bounds.size.width, bounds.size.height);
                for (x0, y0, x1, y1) in [(px(0.), px(0.), w, t), (px(0.), b, w, h), (px(0.), t, l, b), (r, t, w, b)] {
                    if x1 > x0 && y1 > y0 {
                        window.paint_quad(fill(Bounds::from_corners(point(x0, y0), point(x1, y1)), dim));
                    }
                }
            }
            Some(None) => window.paint_quad(fill(bounds, dim)),
            None => {}
        }

        if let Some(clip) = self.clip {
            window.with_content_mask(Some(ContentMask { bounds: clip }), |window| {
                for band in self.bands {
                    match band {
                        SceneBand::Image { bounds, radius, tiles } => {
                            if !self.card_shadows.is_empty() {
                                window.paint_drop_shadows(bounds, Corners::all(radius), &self.card_shadows);
                            }
                            for (tile_bounds, tile_corners, image) in tiles {
                                window.paint_image(tile_bounds, tile_bounds, tile_corners, image, 0, false).ok();
                            }
                        }
                        SceneBand::Layer(b, image) => {
                            window.paint_image(b, b, Corners::default(), image, 0, false).ok();
                        }
                    }
                }
            });
        }

        // Outer canvas resize handles in the Composition Editor.
        for p in &self.canvas_handles {
            let b = Bounds::centered_at(*p, size(px(8.), px(8.)));
            window.paint_quad(quad(b, px(2.), white(), px(1.5), rgba(0x6474_8BCC), BorderStyle::Solid));
        }

        if let Some((center, half, corner)) = self.brush_ring.filter(|_| hitbox.is_hovered(window)) {
            let ring = Bounds::centered_at(center, size(half.width * 2., half.height * 2.));
            window.paint_quad(quad(ring.dilate(px(1.)), corner + px(1.), transparent_black(), px(3.5), rgba(0x0000_0059), BorderStyle::Solid));
            window.paint_quad(quad(ring, corner, transparent_black(), px(1.5), white(), BorderStyle::Solid));
        }

        if let Some((region, handles)) = &self.selection_frame {
            let border = region.dilate(px(BORDER));
            window.paint_quad(quad(border, px(0.), transparent_black(), px(BORDER), blue, BorderStyle::Solid));
            for p in handles {
                let r = px(HANDLE_RADIUS);
                let b = Bounds::centered_at(*p, size(r * 2., r * 2.));
                window.paint_quad(quad(b, r, blue, px(1.5), white(), BorderStyle::Solid));
            }
        }

        if let Some((frame, handles)) = &self.shape_frame {
            window.paint_quad(quad(*frame, px(0.), transparent_black(), px(1.5), blue, BorderStyle::Dashed));
            for p in handles {
                let b = Bounds::centered_at(*p, size(px(7.), px(7.)));
                window.paint_quad(quad(b, px(1.), white(), px(1.5), blue, BorderStyle::Solid));
            }
        }
        if !self.multi_frames.is_empty() {
            let mut union = self.multi_frames[0];
            for frame in &self.multi_frames {
                window.paint_quad(quad(*frame, px(0.), rgba(0x1677_FF0F), px(1.5), blue, BorderStyle::Dashed));
                union = union.union(frame);
            }
            if self.multi_frames.len() >= 2 {
                window.paint_quad(quad(union.dilate(px(2.)), px(0.), transparent_black(), px(1.0), rgba(0x1677_FF80), BorderStyle::Solid));
            }
        }
        if let Some(marquee) = self.marquee {
            window.paint_quad(quad(marquee, px(0.), rgba(0x1677_FF1F), px(1.5), blue, BorderStyle::Solid));
        }
        for guide in &self.snap_guides {
            paint_dashed_guide(guide, bounds, window);
        }
        if let Some((frame, handles)) = &self.text_frame {
            window.paint_quad(quad(*frame, px(0.), transparent_black(), px(1.5), blue, BorderStyle::Dashed));
            for p in handles {
                let b = Bounds::centered_at(*p, size(px(7.), px(7.)));
                window.paint_quad(quad(b, px(1.), white(), px(1.5), blue, BorderStyle::Solid));
            }
        }
        for rect in &self.text_selection {
            window.paint_quad(fill(*rect, self.text_selection_color));
        }
        if let Some((caret, color)) = self.caret {
            window.paint_quad(fill(caret, color));
        }
        if let (Some(height), Some(backdrop)) = (self.top_bar, self.backdrop) {
            let bar = Bounds::new(bounds.origin, size(bounds.size.width, height));
            window.paint_quad(fill(bar, backdrop));
            if let Some(sb) = self.sidebar_rect {
                let gutter = Bounds::new(
                    point(bounds.origin.x, bounds.origin.y + height),
                    size(sb.right() - bounds.origin.x, (bounds.size.height - height).max(px(0.))),
                );
                window.paint_quad(fill(gutter, backdrop));
            }
        }

        let mouse_pos = window.mouse_position();
        let in_top_bar = self.top_bar.is_some_and(|h| mouse_pos.y < h);
        let in_sidebar = self.sidebar_rect.is_some_and(|r| r.contains(&mouse_pos));
        let in_chrome = (in_top_bar || in_sidebar) && !self.dragging;
        let effective_kind = if self.toolbar_dragging {
            CursorKind::Move
        } else if in_chrome {
            CursorKind::Default
        } else {
            self.editor_cursor
        };
        let effective_style = if self.toolbar_dragging {
            CursorStyle::ClosedHand
        } else if in_chrome {
            CursorStyle::Arrow
        } else {
            self.cursor
        };
        window.set_cursor_style(effective_style, &hitbox);
        if let Ok(win_ref) = bluesnap_platform::window_ref(window) {
            let native_cursor = (hitbox.is_hovered(window) || self.dragging || self.toolbar_dragging).then_some(effective_kind);
            bluesnap_platform::native().set_canvas_cursor(win_ref, native_cursor);
        }
        if self.editing_text {
            window.handle_input(&self.focus, ElementInputHandler::new(bounds, self.entity.clone()), cx);
        }

        let entity = self.entity.clone();
        let pressed = hitbox.clone();
        window.on_mouse_event(move |ev: &MouseDownEvent, phase, window, cx| {
            if phase == DispatchPhase::Bubble && pressed.is_hovered(window) {
                entity.update(cx, |this, cx| this.mouse_down(ev, window, cx));
            }
        });
        let entity = self.entity.clone();
        let wheel_hitbox = hitbox.clone();
        window.on_mouse_event(move |ev: &ScrollEvent, phase, window, cx| {
            if phase == DispatchPhase::Bubble && wheel_hitbox.is_hovered(window) {
                entity.update(cx, |this, cx| this.scroll_wheel(ev, window, cx));
            }
        });
        let entity = self.entity.clone();
        window.on_mouse_event(move |ev: &MouseMoveEvent, phase, window, cx| {
            if phase == DispatchPhase::Bubble {
                let hovered = hitbox.is_hovered(window);
                entity.update(cx, |this, cx| this.mouse_move(ev, hovered, window, cx));
            }
        });
        let entity = self.entity;
        window.on_mouse_event(move |ev: &MouseUpEvent, phase, _, cx| {
            if phase == DispatchPhase::Bubble {
                entity.update(cx, |this, cx| this.mouse_up(ev, cx));
            }
        });
    }
}

impl EntityInputHandler for CanvasView {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let text = self.editor.text_content()?;
        let bytes = range_from_utf16(text, &range);
        adjusted.replace(range_to_utf16(text, &bytes));
        Some(text[bytes].to_string())
    }

    fn selected_text_range(&mut self, _: bool, _: &mut Window, _: &mut Context<Self>) -> Option<UTF16Selection> {
        let text = self.editor.text_content()?;
        let range = range_to_utf16(text, &self.editor.text_selection()?);
        Some(UTF16Selection { range, reversed: self.editor.text_selection_reversed() })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        let text = self.editor.text_content()?;
        Some(range_to_utf16(text, &self.editor.text_marked()?))
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.editor.text_unmark();
        cx.notify();
    }

    fn replace_text_in_range(&mut self, range: Option<Range<usize>>, text: &str, _: &mut Window, cx: &mut Context<Self>) {
        let Some(content) = self.editor.text_content() else { return };
        let range = range.map(|r| range_from_utf16(content, &r));
        self.editor.text_replace(range, text, false, None);
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        new_text: &str,
        new_selected: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(content) = self.editor.text_content() else { return };
        let range = range.map(|r| range_from_utf16(content, &r));
        let caret = new_selected.map(|r| utf16_to_byte(new_text, r.end));
        self.editor.text_replace(range, new_text, true, caret);
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        element: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let text = self.editor.text_content()?;
        let caret = self.editor.text_caret_rect_at(utf16_to_byte(text, range.start))?;
        let b = self.viewport.to_window(caret);
        Some(Bounds::new(element.origin + b.origin, b.size))
    }

    fn character_index_for_point(&mut self, p: Point<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        let index = self.editor.text_index_at(self.viewport.to_image(p))?;
        Some(byte_to_utf16(self.editor.text_content()?, index))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delayed_redaction_is_invalid_after_moving_the_image_or_opening_another_document() {
        let comp = || Composition::from_slice(Pixmap::new(160, 120).unwrap(), 1.0, Vec::new()).unwrap();
        let mut editor = Editor::from_composition(comp(), Arc::new(bluesnap_core::Fonts::empty()));
        let source = RedactionSource::current(0, &editor).unwrap();
        let start = bluesnap_core::Point::new(40.0, 50.0);
        let end = bluesnap_core::Point::new(78.0, 69.0);
        editor.pointer_move(start, false);
        assert_eq!(RedactionSource::current(0, &editor), Some(source));
        editor.pointer_down(start);
        editor.pointer_move(end, false);
        assert!(RedactionSource::current(0, &editor).is_none());
        editor.pointer_up(end);
        assert_ne!(RedactionSource::current(0, &editor), Some(source));
        editor.replace_composition(comp());
        assert_ne!(RedactionSource::current(1, &editor), Some(source));
    }

    #[test]
    fn utf16_offsets_round_trip() {
        let s = "a你😀b";
        assert_eq!(utf16_to_byte(s, 0), 0);
        assert_eq!(utf16_to_byte(s, 2), 4);
        assert_eq!(utf16_to_byte(s, 4), 8);
        assert_eq!(utf16_to_byte(s, 99), s.len());
        assert_eq!(byte_to_utf16(s, 8), 4);
        assert_eq!(range_to_utf16(s, &(1..8)), 1..4);
        #[allow(clippy::reversed_empty_ranges)]
        let reversed = 4..1;
        assert_eq!(range_from_utf16(s, &reversed), 1..8);
    }

    #[test]
    fn overlay_layers_stack_toasts_and_menus_above_toolbars() {
        let layers = [
            OverlayLayer::SizeBadge,
            OverlayLayer::Loupe,
            OverlayLayer::Sidebar,
            OverlayLayer::Toolbar,
            OverlayLayer::PermissionBanner,
            OverlayLayer::Menu,
            OverlayLayer::Toast,
        ];
        for pair in layers.windows(2) {
            assert!(
                (pair[0] as usize) < (pair[1] as usize),
                "{:?} must sit below {:?}",
                pair[0],
                pair[1]
            );
        }
    }

    #[test]
    fn text_menu_opens_away_from_toolbar_when_style_bar_is_above() {
        // Style bar below toolbar: opens downward when room.
        assert_eq!(menu_y(100.0, 34.0, 180.0, 800.0, false), 138.0);
        // Style bar above toolbar (Capture flipped above selection): opens upward to avoid covering toolbar.
        assert_eq!(menu_y(400.0, 34.0, 180.0, 800.0, true), 216.0);
        // Style bar above toolbar, but no room above: falls back downward and clamps inside viewport.
        assert_eq!(menu_y(60.0, 34.0, 180.0, 800.0, true), 98.0);
    }
}
