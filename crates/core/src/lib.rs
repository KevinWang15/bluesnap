//! Platform-independent core of bluesnap.
//!
//! Nothing in this crate talks to the OS or a UI toolkit: it holds the unified
//! editing and canvas engine ([`Editor`]), multi-image [`Composition`]s, the
//! `.bs` BSON file format ([`format`]), annotation shapes, layout helpers, and
//! the CPU rasterizer.

pub mod atomic_file;
pub mod bson;
pub mod composition;
pub mod editor;
pub mod format;
pub mod geom;
pub mod ink;
pub mod layout;
pub mod outline;
pub mod pixels;
pub mod reading_order;
pub mod render;
pub mod shape;
pub mod snap;
pub mod stitch;
pub mod style;
pub mod text;

pub use composition::{
    Align, BackdropImage, BackgroundStyle, Composition, DEFAULT_BACKDROP_PADDING, DEFAULT_CARD_RADIUS,
    DEFAULT_CARD_SHADOW, Distribute, Element, ImageAsset, ImageId, LayerOrder, MAX_BACKDROP_PADDING, MAX_CARD_RADIUS,
    PlacedImage,
};
pub use editor::{BrushRing, CANVAS_HANDLE_OFFSET, Editor, MultiStyle, RightClick, SelectionMode, TextKey, VisualBand};
pub use geom::{CursorKind, Point, Rect};
pub use outline::WindowOutline;
pub use render::{Document, ShadowSpec, backdrop_cover_rect, card_shadow_specs};
pub use snap::{GuideAxis, GuideKind, SnapGuide};
pub use style::{
    ArrowStyle, BACKGROUND_PALETTE, Color, CounterFormat, DEFAULT_SPOTLIGHT_OPACITY, PALETTE, REDACT_GRAY, RedactArea,
    RedactEffect, Redaction, SizeLevel, Style, THEME_BLUE, TextStyle, Tool, spotlight_alpha,
    spotlight_opacity_to_slider, spotlight_slider_to_opacity,
};
pub use text::{FontFamily, FontSet, FontSource, Fonts};
pub use tiny_skia::Pixmap;
