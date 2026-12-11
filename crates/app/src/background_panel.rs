//! Editor-only Background & Wallpaper sidebar: curated mesh gradients, studio
//! wallpapers, blurred variants, custom image import, plain color swatches,
//! and live Padding / Corners / Shadow controls.

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;
use std::sync::{Arc, OnceLock};

use anyhow::Context as _;
use bluesnap_core::pixels::pixmap_from_straight_rgba;
use bluesnap_core::{
    BackgroundStyle, Color, ImageAsset, ImageId, MAX_BACKDROP_PADDING, MAX_CARD_RADIUS, THEME_BLUE,
};
use gpui::{
    AnyElement, AnyView, App, AppContext, Context, Div, FontWeight, Hsla, InteractiveElement, IntoElement,
    MouseButton, MouseDownEvent, ObjectFit, ParentElement, Render, RenderImage, SharedString, Stateful,
    StatefulInteractiveElement, Styled, StyledImage, Window, canvas, div, img, prelude::FluentBuilder, px, rgb, rgba,
    svg, white,
};

use crate::canvas_view::CanvasView;
use crate::gpu_image;
use crate::toolbar::hsla;

/// Logical width of the floating Background sidebar card.
pub const SIDEBAR_W: f32 = 244.0;
const PANEL_PAD: f32 = 14.0;
const BORDER: f32 = 1.0;
const INNER_W: f32 = SIDEBAR_W - 2.0 * (PANEL_PAD + BORDER); // 214.0
const SWATCH: f32 = 38.0;
const SWATCH_GAP: f32 = 6.0; // 5 * 38 + 4 * 6 = 214.0
const SWATCH_COLS: usize = 5;
const COLLAPSED_GRADIENTS: usize = 10;

const COLOR_DOT: f32 = 22.0;
const COLOR_COLS: usize = 8;
const SLIDER_H: f32 = 20.0;
const SLIDER_INSET: f32 = 7.0;
const SLIDER_THUMB: f32 = 14.0;

/// Maximum side length (pixels) for a user-imported custom wallpaper image.
const MAX_CUSTOM_WALLPAPER_SIDE: u32 = 2560;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PresetCategory {
    Gradient,
    Wallpaper,
    Blurred,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BgSlider {
    Padding,
    Corners,
    Shadow,
}

pub struct Preset {
    pub id: &'static str,
    pub label: &'static str,
    pub category: PresetCategory,
    pub full_jpeg: &'static [u8],
    pub thumb_jpeg: &'static [u8],
    decoded: OnceLock<ImageAsset>,
}

impl Preset {
    const fn new(
        id: &'static str,
        label: &'static str,
        category: PresetCategory,
        full_jpeg: &'static [u8],
        thumb_jpeg: &'static [u8],
    ) -> Self {
        Self { id, label, category, full_jpeg, thumb_jpeg, decoded: OnceLock::new() }
    }

    pub fn asset(&self) -> Option<ImageAsset> {
        if let Some(cached) = self.decoded.get() {
            return Some(cached.clone());
        }
        let pixmap = decode_jpeg_pixmap(self.full_jpeg)?;
        let asset = ImageAsset::new(pixmap);
        let _ = self.decoded.set(asset.clone());
        Some(self.decoded.get().cloned().unwrap_or(asset))
    }
}

macro_rules! preset {
    ($id:literal, $label:literal, $cat:ident) => {
        Preset::new(
            $id,
            $label,
            PresetCategory::$cat,
            include_bytes!(concat!("../assets/backgrounds/", $id, ".jpg")),
            include_bytes!(concat!("../assets/backgrounds/thumbs/", $id, ".jpg")),
        )
    };
}

pub static PRESETS: [Preset; 26] = [
    // 15 Mesh & Aurora Gradients
    preset!("grad_01_azure_lavender", "Azure Lavender", Gradient),
    preset!("grad_02_rose_coral", "Rose Coral", Gradient),
    preset!("grad_03_indigo_orchid", "Indigo Orchid", Gradient),
    preset!("grad_04_deep_ocean", "Deep Ocean", Gradient),
    preset!("grad_05_mint_lagoon", "Mint Lagoon", Gradient),
    preset!("grad_06_sunset_peach", "Sunset Peach", Gradient),
    preset!("grad_07_prism_aurora", "Prism Aurora", Gradient),
    preset!("grad_08_pearl_frost", "Pearl Frost", Gradient),
    preset!("grad_09_mist_sage", "Mist Sage", Gradient),
    preset!("grad_10_midnight_nebula", "Midnight Nebula", Gradient),
    preset!("grad_11_dusk_horizon", "Dusk Horizon", Gradient),
    preset!("grad_12_cotton_sky", "Cotton Sky", Gradient),
    preset!("grad_13_iridescent_silk", "Iridescent Silk", Gradient),
    preset!("grad_14_crimson_dusk", "Crimson Dusk", Gradient),
    preset!("grad_15_tropical_bloom", "Tropical Bloom", Gradient),
    // 6 Studio Wallpapers
    preset!("wall_01_blue_dunes", "Blue Dunes", Wallpaper),
    preset!("wall_02_violet_ribbons", "Violet Ribbons", Wallpaper),
    preset!("wall_03_alpine_mist", "Alpine Mist", Wallpaper),
    preset!("wall_04_emerald_silk", "Emerald Silk", Wallpaper),
    preset!("wall_05_warm_dunes", "Warm Dunes", Wallpaper),
    preset!("wall_06_chromatic_glass", "Chromatic Glass", Wallpaper),
    // 5 Blurred Wallpapers
    preset!("blur_01_blue_mist", "Blue Mist", Blurred),
    preset!("blur_02_alpine_fog", "Alpine Fog", Blurred),
    preset!("blur_03_chromatic_frost", "Chromatic Frost", Blurred),
    preset!("blur_04_warm_glow", "Warm Glow", Blurred),
    preset!("blur_05_emerald_night", "Emerald Night", Blurred),
];

pub fn find_preset(id: &str) -> Option<&'static Preset> {
    PRESETS.iter().find(|p| p.id == id)
}

/// Plain color swatches shown in the Background sidebar (2 rows of 8, ending
/// with Transparent and Custom color picker).
#[derive(Clone, Copy)]
enum PlainSwatch {
    Color(Color, &'static str),
    Transparent,
    Custom,
}

const PLAIN_SWATCHES: [PlainSwatch; 16] = [
    PlainSwatch::Color(Color::rgb(0x1E293B), "Charcoal (#1E293B)"),
    PlainSwatch::Color(Color::rgb(0xFFFFFF), "White (#FFFFFF)"),
    PlainSwatch::Color(Color::rgb(0xFCA5A5), "Soft Coral (#FCA5A5)"),
    PlainSwatch::Color(Color::rgb(0xFDBA74), "Warm Peach (#FDBA74)"),
    PlainSwatch::Color(Color::rgb(0xFDE047), "Sunlit Amber (#FDE047)"),
    PlainSwatch::Color(Color::rgb(0x86EFAC), "Fresh Mint (#86EFAC)"),
    PlainSwatch::Color(Color::rgb(0x93C5FD), "Sky Blue (#93C5FD)"),
    PlainSwatch::Color(Color::rgb(0xC4B5FD), "Soft Lavender (#C4B5FD)"),
    PlainSwatch::Color(Color::rgb(0xCBD5E1), "Cool Slate (#CBD5E1)"),
    PlainSwatch::Color(Color::rgb(0xF1F5F9), "Cloud Gray (#F1F5F9)"),
    PlainSwatch::Color(Color::rgb(0xFFE4E6), "Blush Rose (#FFE4E6)"),
    PlainSwatch::Color(Color::rgb(0xFFEDD5), "Apricot Mist (#FFEDD5)"),
    PlainSwatch::Color(Color::rgb(0xFEF9C3), "Pale Cream (#FEF9C3)"),
    PlainSwatch::Color(Color::rgb(0xDCFCE7), "Mint Whisper (#DCFCE7)"),
    PlainSwatch::Transparent,
    PlainSwatch::Custom,
];

fn decode_jpeg_pixmap(bytes: &[u8]) -> Option<bluesnap_core::Pixmap> {
    let img = image::load_from_memory_with_format(bytes, image::ImageFormat::Jpeg).ok()?;
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    pixmap_from_straight_rgba(w, h, rgba.into_raw())
}

fn decode_jpeg_render_image(bytes: &[u8]) -> Option<Arc<RenderImage>> {
    let img = image::load_from_memory_with_format(bytes, image::ImageFormat::Jpeg).ok()?;
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    let bgra = bluesnap_core::render::swap_red_blue(rgba.as_raw());
    gpu_image::render_image(w, h, bgra)
}

/// Loads a user-chosen local image file as a wallpaper [`ImageAsset`], smoothly
/// downscaling oversized photos so rendering and `.bs` saving remain fast.
pub fn load_custom_wallpaper(path: &Path) -> anyhow::Result<ImageAsset> {
    let mut dyn_img = image::open(path).with_context(|| format!("opening wallpaper {}", path.display()))?;
    let (w, h) = (dyn_img.width(), dyn_img.height());
    if w > MAX_CUSTOM_WALLPAPER_SIDE || h > MAX_CUSTOM_WALLPAPER_SIDE {
        dyn_img = dyn_img.resize(
            MAX_CUSTOM_WALLPAPER_SIDE,
            MAX_CUSTOM_WALLPAPER_SIDE,
            image::imageops::FilterType::Lanczos3,
        );
    }
    let rgba = dyn_img.to_rgba8();
    let (rw, rh) = rgba.dimensions();
    bluesnap_core::composition::check_canvas_size(rw, rh)?;
    let pixmap = pixmap_from_straight_rgba(rw, rh, rgba.into_raw()).context("invalid wallpaper dimensions")?;
    Ok(ImageAsset::new(pixmap))
}

/// Per-window GPU cache of 96×96 sidebar thumbnail textures.
#[derive(Default)]
pub struct BackgroundThumbs {
    presets: Vec<Option<Arc<RenderImage>>>,
    custom: Option<(ImageId, Arc<RenderImage>)>,
}

impl BackgroundThumbs {
    pub fn ensure_presets(&mut self) {
        if !self.presets.is_empty() {
            return;
        }
        self.presets = PRESETS.iter().map(|p| decode_jpeg_render_image(p.thumb_jpeg)).collect();
    }

    pub fn ensure_custom(&mut self, asset: &ImageAsset, window: &mut Window) -> Option<Arc<RenderImage>> {
        if let Some((id, img)) = &self.custom
            && *id == asset.id
        {
            return Some(img.clone());
        }
        let rgba = bluesnap_core::render::to_rgba_straight(asset.pixmap());
        let src = image::RgbaImage::from_raw(asset.width(), asset.height(), rgba)?;
        let resized = image::DynamicImage::ImageRgba8(src)
            .resize_to_fill(96, 96, image::imageops::FilterType::Triangle)
            .to_rgba8();
        let (w, h) = resized.dimensions();
        let bgra = bluesnap_core::render::swap_red_blue(resized.as_raw());
        let thumb = gpu_image::render_image(w, h, bgra)?;
        if let Some((_, old)) = self.custom.replace((asset.id, thumb.clone())) {
            window.drop_image(old).ok();
        }
        Some(thumb)
    }

    pub fn preset(&self, index: usize) -> Option<Arc<RenderImage>> {
        self.presets.get(index).and_then(|o| o.clone())
    }

    pub fn drop_images(&mut self, window: &mut Window) {
        for thumb in self.presets.drain(..).flatten() {
            window.drop_image(thumb).ok();
        }
        if let Some((_, img)) = self.custom.take() {
            window.drop_image(img).ok();
        }
    }
}

/// Maps a window X coordinate to `0.0..=1.0` along a sidebar slider track.
pub fn slider_value(panel_left: f32, mouse_x: f32) -> f32 {
    let lo = panel_left + BORDER + PANEL_PAD + SLIDER_INSET;
    let hi = panel_left + BORDER + PANEL_PAD + INNER_W - SLIDER_INSET;
    ((mouse_x - lo) / (hi - lo)).clamp(0.0, 1.0)
}

struct Tooltip(SharedString);

impl Render for Tooltip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px(px(8.0))
            .py(px(4.0))
            .rounded(px(4.0))
            .bg(rgba(0x0000_00E0))
            .text_color(white())
            .text_size(px(12.0))
            .child(self.0.clone())
    }
}

fn tooltip(text: &'static str) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    move |_, cx| cx.new(|_| Tooltip(text.into())).into()
}

fn section_header(title: &'static str) -> Div {
    div()
        .w_full()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .text_size(px(11.5))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(0x6B7280))
        .child(title)
}

type DemoBounds = Rc<RefCell<Vec<(String, crate::demo::Bounds)>>>;

fn demo_probe(slot: &Option<DemoBounds>, name: impl Into<String>) -> Option<AnyElement> {
    let slot = slot.as_ref()?.clone();
    let name = name.into();
    Some(
        canvas(
            move |bounds, _, _| {
                slot.borrow_mut().push((
                    name.clone(),
                    (
                        f32::from(bounds.origin.x),
                        f32::from(bounds.origin.y),
                        f32::from(bounds.size.width),
                        f32::from(bounds.size.height),
                    ),
                ));
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0()
        .into_any_element(),
    )
}

fn swatch_tile(
    id: &'static str,
    label: &'static str,
    thumb: Option<Arc<RenderImage>>,
    active: bool,
    demo: &Option<DemoBounds>,
    cx: &mut Context<CanvasView>,
    on_click: impl Fn(&mut CanvasView, &mut Window, &mut Context<CanvasView>) + 'static,
) -> Stateful<Div> {
    let mut tile = div()
        .id(id)
        .tooltip(tooltip(label))
        .relative()
        .flex_none()
        .size(px(SWATCH))
        .rounded(px(8.0))
        .overflow_hidden()
        .cursor_pointer()
        .border(px(if active { 2.0 } else { 1.0 }))
        .border_color(if active { hsla(THEME_BLUE) } else { rgba(0x0000_001A).into() })
        .when(!active, |d| d.hover(|s| s.border_color(rgba(0x1677_FF99))));
    if let Some(image) = thumb {
        tile = tile.child(img(image).size_full().object_fit(ObjectFit::Cover).rounded(px(6.0)));
    }
    if let Some(probe) = demo_probe(demo, format!("preset:{id}")) {
        tile = tile.child(probe);
    }
    tile.on_mouse_down(
        MouseButton::Left,
        cx.listener(move |this, _: &MouseDownEvent, window, cx| {
            cx.stop_propagation();
            on_click(this, window, cx);
            cx.notify();
        }),
    )
}

fn plain_dot(
    swatch: PlainSwatch,
    index: usize,
    active: bool,
    demo: &Option<DemoBounds>,
    cx: &mut Context<CanvasView>,
) -> Stateful<Div> {
    let (id, label): (&'static str, &'static str) = match swatch {
        PlainSwatch::Color(_, lbl) => (lbl, lbl),
        PlainSwatch::Transparent => ("bg-plain-transparent", "Transparent"),
        PlainSwatch::Custom => ("bg-plain-custom", "Custom color…"),
    };
    let mut dot = div()
        .id(id)
        .tooltip(tooltip(label))
        .relative()
        .flex_none()
        .size(px(COLOR_DOT))
        .rounded_full()
        .overflow_hidden()
        .cursor_pointer()
        .flex()
        .items_center()
        .justify_center()
        .border(px(if active { 2.0 } else { 1.0 }))
        .border_color(if active { hsla(THEME_BLUE) } else { rgba(0x0000_0024).into() })
        .when(!active, |d| d.hover(|s| s.border_color(rgba(0x1677_FF99))));

    match swatch {
        PlainSwatch::Color(c, _) => {
            dot = dot.bg(hsla(c)).on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    this.choose_sidebar_plain_color(c);
                    cx.notify();
                }),
            );
        }
        PlainSwatch::Transparent => {
            let half = (COLOR_DOT - 2.0) / 2.0;
            dot = dot
                .bg(white())
                .flex_col()
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .child(div().size(px(half)).rounded_tl(px(half)).bg(rgb(0xCBD5E1)))
                        .child(div().size(px(half)).rounded_tr(px(half)).bg(white())),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .child(div().size(px(half)).rounded_bl(px(half)).bg(white()))
                        .child(div().size(px(half)).rounded_br(px(half)).bg(rgb(0xCBD5E1))),
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        this.choose_sidebar_plain_color(Color::TRANSPARENT);
                        cx.notify();
                    }),
                );
        }
        PlainSwatch::Custom => {
            // Crisp 4-quadrant pastel color wheel circle matching the other dots.
            let half = (COLOR_DOT - 2.0) / 2.0;
            dot = dot
                .flex_col()
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .child(div().size(px(half)).rounded_tl(px(half)).bg(rgb(0xF87171)))
                        .child(div().size(px(half)).rounded_tr(px(half)).bg(rgb(0xFBBF24))),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .child(div().size(px(half)).rounded_bl(px(half)).bg(rgb(0x60A5FA)))
                        .child(div().size(px(half)).rounded_br(px(half)).bg(rgb(0x34D399))),
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        this.pick_sidebar_custom_color(window, cx);
                        cx.notify();
                    }),
                );
        }
    }
    if let Some(probe) = demo_probe(demo, format!("plain:{index}")) {
        dot = dot.child(probe);
    }
    dot
}

fn slider_control(
    which: BgSlider,
    label: &'static str,
    value_text: String,
    normalized: f32,
    panel_left: f32,
    demo: &Option<DemoBounds>,
    cx: &mut Context<CanvasView>,
) -> Div {
    let track = INNER_W - 2.0 * SLIDER_INSET;
    let at = SLIDER_INSET + normalized.clamp(0.0, 1.0) * track;
    let blue = hsla(THEME_BLUE);
    let bar = |left: f32, width: f32, color: Hsla| {
        div()
            .absolute()
            .left(px(left))
            .top(px((SLIDER_H - 4.0) / 2.0))
            .w(px(width.max(0.0)))
            .h(px(4.0))
            .rounded(px(2.0))
            .bg(color)
    };
    let mut track_el = div()
        .id(label)
        .relative()
        .w(px(INNER_W))
        .h(px(SLIDER_H))
        .cursor_pointer()
        .child(bar(SLIDER_INSET, track, rgb(0xE5E7EB).into()))
        .child(bar(SLIDER_INSET, at - SLIDER_INSET, blue))
        .child(
            div()
                .absolute()
                .left(px(at - SLIDER_THUMB / 2.0))
                .top(px((SLIDER_H - SLIDER_THUMB) / 2.0))
                .size(px(SLIDER_THUMB))
                .rounded_full()
                .bg(white())
                .border_2()
                .border_color(blue)
                .shadow_sm(),
        )
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
                this.press_bg_slider(which, panel_left, ev.position.x);
                cx.notify();
            }),
        );
    if let Some(probe) = demo_probe(demo, format!("slider:{label}")) {
        track_el = track_el.child(probe);
    }
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .text_size(px(11.5))
                .child(div().font_weight(FontWeight::MEDIUM).text_color(rgb(0x4B5563)).child(label))
                .child(div().text_color(rgb(0x6B7280)).child(value_text)),
        )
        .child(track_el)
}

#[allow(clippy::too_many_arguments)]
pub fn render(
    current_bg: Color,
    style: &BackgroundStyle,
    thumbs: &mut BackgroundThumbs,
    show_all_gradients: bool,
    left: f32,
    top: f32,
    height: f32,
    window: &mut Window,
    cx: &mut Context<CanvasView>,
) -> AnyElement {
    thumbs.ensure_presets();
    let active_preset = style.preset_id();
    let custom_thumb = style
        .image
        .as_ref()
        .filter(|img| img.preset_id.is_none())
        .and_then(|img| thumbs.ensure_custom(&img.asset, window));
    let is_none = style.is_plain() && current_bg == Color::rgb(0xFFFFFF);
    let demo = crate::demo::enabled().then(|| Rc::new(RefCell::new(Vec::new())));

    let mut content = div().w_full().flex().flex_col().gap(px(12.0));

    // 1. "None" reset pill at top
    let mut none_pill = div()
        .id("bg-none")
        .tooltip(tooltip("Remove background framing and reset to plain canvas"))
        .relative()
        .w_full()
        .h(px(30.0))
        .rounded(px(7.0))
        .bg(if is_none { rgb(0xE6F0FF) } else { rgb(0xEEF0F4) })
        .border_1()
        .border_color(if is_none { hsla(THEME_BLUE) } else { rgba(0x0000_0010).into() })
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(12.5))
        .font_weight(FontWeight::MEDIUM)
        .text_color(if is_none { hsla(THEME_BLUE) } else { rgb(0x262626).into() })
        .cursor_pointer()
        .when(!is_none, |d| d.hover(|s| s.bg(rgb(0xE2E6EC))))
        .child("None")
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
                this.editor_mut().clear_background_style();
                cx.notify();
            }),
        );
    if let Some(probe) = demo_probe(&demo, "none") {
        none_pill = none_pill.child(probe);
    }
    content = content.child(none_pill);

    // 2. Gradients section (5-column grid + Show more / Show less)
    let gradients: Vec<(usize, &Preset)> = PRESETS
        .iter()
        .enumerate()
        .filter(|(_, p)| p.category == PresetCategory::Gradient)
        .collect();
    let visible_grads = if show_all_gradients { gradients.len() } else { COLLAPSED_GRADIENTS.min(gradients.len()) };

    let mut toggle_more = div()
        .id("bg-toggle-more")
        .relative()
        .px(px(4.0))
        .py(px(1.0))
        .rounded(px(4.0))
        .text_size(px(11.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgb(0x6B7280))
        .cursor_pointer()
        .hover(|s| s.text_color(hsla(THEME_BLUE)).bg(rgba(0x1677_FF12)))
        .child(if show_all_gradients { "Show less ▴" } else { "Show more ▾" })
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
                this.toggle_more_gradients();
                cx.notify();
            }),
        );
    if let Some(probe) = demo_probe(&demo, "toggle-more") {
        toggle_more = toggle_more.child(probe);
    }
    let mut grad_section = div().w_full().flex().flex_col().gap(px(7.0)).child(
        section_header("Gradients").child(toggle_more),
    );
    for chunk in gradients[..visible_grads].chunks(SWATCH_COLS) {
        let mut row = div().flex().flex_row().gap(px(SWATCH_GAP));
        for &(idx, preset) in chunk {
            let active = active_preset == Some(preset.id);
            let id = preset.id;
            row = row.child(swatch_tile(id, preset.label, thumbs.preset(idx), active, &demo, cx, move |this, _, _| {
                this.choose_background_preset(id);
            }));
        }
        grad_section = grad_section.child(row);
    }
    content = content.child(grad_section);

    // 3. Wallpapers section (6 studio wallpapers + active custom preview + dashed `+` button)
    let wallpapers: Vec<(usize, &Preset)> = PRESETS
        .iter()
        .enumerate()
        .filter(|(_, p)| p.category == PresetCategory::Wallpaper)
        .collect();
    let mut wall_items: Vec<AnyElement> = wallpapers
        .into_iter()
        .map(|(idx, preset)| {
            let active = active_preset == Some(preset.id);
            let id = preset.id;
            swatch_tile(id, preset.label, thumbs.preset(idx), active, &demo, cx, move |this, _, _| {
                this.choose_background_preset(id);
            })
            .into_any_element()
        })
        .collect();
    if let Some(custom_img) = custom_thumb {
        wall_items.push(
            swatch_tile("bg-custom-active", "Custom wallpaper", Some(custom_img), true, &demo, cx, |_, _, _| {})
                .into_any_element(),
        );
    }
    wall_items.push(
        div()
            .id("bg-custom-add")
            .tooltip(tooltip("Choose a custom wallpaper image…"))
            .flex_none()
            .size(px(SWATCH))
            .rounded(px(8.0))
            .border_1()
            .border_dashed()
            .border_color(rgba(0x6474_8B88))
            .bg(rgb(0xF8FAFC))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .hover(|s| s.border_color(hsla(THEME_BLUE)).bg(rgba(0x1677_FF12)))
            .child(svg().path("icons/plus.svg").size(px(16.0)).text_color(rgb(0x475569)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.pick_custom_wallpaper(window, cx);
                }),
            )
            .into_any_element(),
    );

    let mut wall_section = div().w_full().flex().flex_col().gap(px(7.0)).child(section_header("Wallpapers"));
    let mut wall_iter = wall_items.into_iter();
    loop {
        let chunk: Vec<AnyElement> = wall_iter.by_ref().take(SWATCH_COLS).collect();
        if chunk.is_empty() {
            break;
        }
        let mut row = div().flex().flex_row().gap(px(SWATCH_GAP));
        for item in chunk {
            row = row.child(item);
        }
        wall_section = wall_section.child(row);
    }
    content = content.child(wall_section);

    // 4. Blurred section (5 blurred wallpapers)
    let blurred: Vec<(usize, &Preset)> = PRESETS
        .iter()
        .enumerate()
        .filter(|(_, p)| p.category == PresetCategory::Blurred)
        .collect();
    let mut blur_section = div().w_full().flex().flex_col().gap(px(7.0)).child(section_header("Blurred"));
    for chunk in blurred.chunks(SWATCH_COLS) {
        let mut row = div().flex().flex_row().gap(px(SWATCH_GAP));
        for &(idx, preset) in chunk {
            let active = active_preset == Some(preset.id);
            let id = preset.id;
            row = row.child(swatch_tile(id, preset.label, thumbs.preset(idx), active, &demo, cx, move |this, _, _| {
                this.choose_background_preset(id);
            }));
        }
        blur_section = blur_section.child(row);
    }
    content = content.child(blur_section);

    // 5. Plain color section (2 rows of 8 circular swatches)
    let mut plain_section = div().w_full().flex().flex_col().gap(px(7.0)).child(section_header("Plain color"));
    let mut plain_idx = 0usize;
    for chunk in PLAIN_SWATCHES.chunks(COLOR_COLS) {
        let mut row = div().w_full().flex().flex_row().items_center().justify_between();
        for &swatch in chunk {
            let active = style.image.is_none()
                && !is_none
                && match swatch {
                    PlainSwatch::Color(c, _) => current_bg == c,
                    PlainSwatch::Transparent => current_bg.is_transparent(),
                    PlainSwatch::Custom => false,
                };
            row = row.child(plain_dot(swatch, plain_idx, active, &demo, cx));
            plain_idx += 1;
        }
        plain_section = plain_section.child(row);
    }
    content = content.child(plain_section);

    // 6. Framing sliders (Padding, Corners, Shadow)
    let sliders = div()
        .w_full()
        .pt(px(10.0))
        .border_t_1()
        .border_color(rgba(0x0000_0014))
        .flex()
        .flex_col()
        .gap(px(8.0))
        .child(slider_control(
            BgSlider::Padding,
            "Padding",
            format!("{} px", style.padding.round() as u32),
            style.padding / MAX_BACKDROP_PADDING,
            left,
            &demo,
            cx,
        ))
        .child(slider_control(
            BgSlider::Corners,
            "Corners",
            format!("{} px", style.corner_radius.round() as u32),
            style.corner_radius / MAX_CARD_RADIUS,
            left,
            &demo,
            cx,
        ))
        .child(slider_control(
            BgSlider::Shadow,
            "Shadow",
            format!("{}%", (style.shadow * 100.0).round() as u32),
            style.shadow,
            left,
            &demo,
            cx,
        ));
    content = content.child(sliders);

    let mut panel = div()
        .id("bg-sidebar")
        .absolute()
        .left(px(left))
        .top(px(top))
        .w(px(SIDEBAR_W))
        .h(px(height.max(120.0)))
        .bg(rgb(0xFFFFFF))
        .border_1()
        .border_color(rgba(0x0000_0022))
        .rounded(px(10.0))
        .shadow_md()
        .occlude()
        .overflow_hidden()
        .flex()
        .flex_col()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        .child(
            div()
                .id("bg-sidebar-scroll")
                .size_full()
                .overflow_y_scroll()
                .p(px(PANEL_PAD))
                .child(content),
        );
    if let Some(slot) = demo {
        panel = panel.child(
            canvas(
                |_, _, _| {},
                move |_, _, window, _| {
                    let entries = std::mem::take(&mut *slot.borrow_mut());
                    crate::demo::report("bg-panel", window.scale_factor(), entries);
                },
            )
            .absolute()
            .w(px(0.0))
            .h(px(0.0)),
        );
    }
    panel.into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_embedded_presets_decode_cleanly_at_full_and_thumb_sizes() {
        assert_eq!(PRESETS.len(), 26);
        assert_eq!(PRESETS.iter().filter(|p| p.category == PresetCategory::Gradient).count(), 15);
        assert_eq!(PRESETS.iter().filter(|p| p.category == PresetCategory::Wallpaper).count(), 6);
        assert_eq!(PRESETS.iter().filter(|p| p.category == PresetCategory::Blurred).count(), 5);
        for preset in &PRESETS {
            let asset = preset.asset().unwrap_or_else(|| panic!("failed to decode {}", preset.id));
            assert_eq!((asset.width(), asset.height()), (1376, 768), "{}", preset.id);
            let thumb = decode_jpeg_render_image(preset.thumb_jpeg)
                .unwrap_or_else(|| panic!("failed to decode thumb {}", preset.id));
            assert_eq!(thumb.size(0), gpui::size(gpui::DevicePixels(96), gpui::DevicePixels(96)));
        }
    }

    #[test]
    fn sidebar_slider_maps_endpoints_and_clamps() {
        let left = 12.0;
        let lo = left + BORDER + PANEL_PAD + SLIDER_INSET;
        let hi = left + BORDER + PANEL_PAD + INNER_W - SLIDER_INSET;
        assert_eq!(slider_value(left, lo), 0.0);
        assert_eq!(slider_value(left, hi), 1.0);
        assert!((slider_value(left, (lo + hi) / 2.0) - 0.5).abs() < 1e-5);
        assert_eq!(slider_value(left, lo - 40.0), 0.0);
        assert_eq!(slider_value(left, hi + 40.0), 1.0);
    }
}
