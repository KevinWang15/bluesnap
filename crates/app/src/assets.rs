//! Toolbar icons, embedded in the binary.

use std::borrow::Cow;

use gpui::{AssetSource, SharedString};

pub struct Assets;

macro_rules! icons {
    ($($name:literal),* $(,)?) => {
        const ICONS: &[(&str, &[u8])] = &[
            $((concat!("icons/", $name, ".svg"), include_bytes!(concat!("../assets/icons/", $name, ".svg")))),*
        ];
    };
}

icons![
    "add-image", "open", "background", "plus", "pointer",
    "rect", "ellipse", "arrow", "pen", "highlighter", "counter", "mosaic", "spotlight", "text", "undo", "redo", "record", "scroll", "ocr", "edit", "save", "cancel", "done",
    // The redact style bar.
    "brush", "area", "blur", "gray", "auto",
    // The arrow style bar ("arrow" is the straight one).
    "arrow-elbow", "arrow-curved",
    // Editor layer ordering, align/distribute, cut & delete.
    "bring-forward", "send-backward", "cut", "trash",
    "align-left", "align-center-h", "align-right", "align-top", "align-center-v", "align-bottom",
    "distribute-h", "distribute-v",
    // Recording controls and saved clip preview.
    "mic", "mic-off", "audio", "audio-off", "webcam", "webcam-off", "keyboard", "adjust", "clicks",
    "down", "back", "play", "pause", "stop", "restart", "folder", "copy",
    "position-top-left", "position-top-right", "position-bottom-left", "position-bottom-right",
    // Toasts.
    "app", "spinner", "warning", "info",
];

impl AssetSource for Assets {
    fn load(&self, path: &str) -> anyhow::Result<Option<Cow<'static, [u8]>>> {
        Ok(ICONS.iter().find(|(p, _)| *p == path).map(|(_, data)| Cow::Borrowed(*data)))
    }

    fn list(&self, path: &str) -> anyhow::Result<Vec<SharedString>> {
        Ok(ICONS.iter().filter(|(p, _)| p.starts_with(path)).map(|(p, _)| SharedString::from(*p)).collect())
    }
}
