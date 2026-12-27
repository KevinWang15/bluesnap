//! First-class reusable toolbars and style bars shared across the Capture
//! overlay, the Composition Editor window, and the Scrolling Capture bar.

use std::sync::Arc;

use bluesnap_core::{
    Align, ArrowStyle, BACKGROUND_PALETTE, Color, CounterFormat, Distribute, LayerOrder, MultiStyle, PALETTE,
    RedactArea, RedactEffect, Redaction, SizeLevel, THEME_BLUE, TextStyle, Tool, spotlight_opacity_to_slider,
};
use gpui::components::{Input, InputState};
use gpui::{
    AnyElement, AnyView, App, AppContext, Context, CursorStyle, Div, Entity, FontWeight, Hsla, InteractiveElement,
    IntoElement, MouseButton, MouseDownEvent, ParentElement, Render, SharedString, Stateful,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px, rgb, rgba, svg, white,
};

use crate::canvas_view::CanvasView;
use crate::output::Finish;
use crate::theme;

pub const PAD: f32 = 4.0;
const GAP: f32 = 2.0;
const SEP: f32 = 1.0 + 2.0 * 4.0; // 1px line with 4px margins
const BUTTON: f32 = 32.0;
const ICON: f32 = 20.0;
/// Drag handle on floating capture toolbars: vertical 6-dot grip on single-row
/// bars, or a thin top pill bar when wrapped on narrow portrait screens.
pub const GRIP: f32 = 12.0;
const GRIP_ROW: f32 = 10.0;
const STYLE_BUTTON: f32 = 24.0;
const STYLE_ICON: f32 = 16.0;
/// The panel's border, included in its size.
const BORDER: f32 = 1.0;
/// The redact strength slider: its width, the inset of the track's ends (room
/// for the thumb), and the thumb's diameter.
const SLIDER: f32 = 120.0;
const SLIDER_INSET: f32 = 9.0;
const THUMB: f32 = 14.0;
/// Width of the text style bar's style picker button.
const TEXT_STYLE: f32 = 132.0;
/// Width of the redact bar's Auto button (AI redaction).
const AUTO: f32 = 64.0;

/// Where a toolbar is shown, which adjusts labels and shortcut hints for `Cancel` and `Done`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolbarMode {
    /// Standalone capture overlay or scrolling capture bar.
    Capture,
    /// Capture overlay or scrolling bar triggered by Editor's `"Add image"`.
    CaptureForEditor,
    /// Composition Editor window (`Esc` clears tool/selection, bare `Enter` does not close).
    Editor,
}

/// A toolbar button's meaning. Each surface composes the actions it offers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Leftmost button in the Editor: hides the Editor and captures a new image into it.
    AddImage,
    /// Opens an existing `.bs` composition or raster image file in the Editor.
    OpenFile,
    /// Toggles the Editor's Background & Wallpaper sidebar (`B`).
    Background,
    /// Default Select & Move pointer tool (`V`) in the Editor.
    Pointer,
    Tool(Tool),
    Undo,
    Redo,
    Record,
    Scrolling,
    ToText,
    /// Sends the capture (raw image + unflattened annotations) into the Editor.
    AddToEditor,
    Save,
    Cancel,
    Done,
}

impl Action {
    fn icon(self) -> &'static str {
        match self {
            Action::AddImage => "icons/add-image.svg",
            Action::OpenFile => "icons/open.svg",
            Action::Background => "icons/background.svg",
            Action::Pointer => "icons/pointer.svg",
            Action::Tool(Tool::Rect) => "icons/rect.svg",
            Action::Tool(Tool::Ellipse) => "icons/ellipse.svg",
            Action::Tool(Tool::Arrow) => "icons/arrow.svg",
            Action::Tool(Tool::Pen) => "icons/pen.svg",
            Action::Tool(Tool::Highlighter) => "icons/highlighter.svg",
            Action::Tool(Tool::Counter) => "icons/counter.svg",
            Action::Tool(Tool::Redact) => "icons/mosaic.svg",
            Action::Tool(Tool::Spotlight) => "icons/spotlight.svg",
            Action::Tool(Tool::Text) => "icons/text.svg",
            Action::Undo => "icons/undo.svg",
            Action::Redo => "icons/redo.svg",
            Action::Record => "icons/record.svg",
            Action::Scrolling => "icons/scroll.svg",
            Action::ToText => "icons/ocr.svg",
            Action::AddToEditor => "icons/edit.svg",
            Action::Save => "icons/save.svg",
            Action::Cancel => "icons/cancel.svg",
            Action::Done => "icons/done.svg",
        }
    }

    pub fn label_for(self, mode: ToolbarMode) -> &'static str {
        match self {
            Action::AddImage => "Add image: capture another screenshot",
            Action::OpenFile => {
                if cfg!(target_os = "macos") {
                    "Open .bs or image file (⌘O)"
                } else {
                    "Open .bs or image file (Ctrl+O)"
                }
            }
            Action::Background => "Background & Wallpaper (B)",
            Action::Pointer => "Select & Move (V) · Shift+drag to box-select",
            Action::Tool(Tool::Rect) => "Rectangle",
            Action::Tool(Tool::Ellipse) => "Ellipse",
            Action::Tool(Tool::Arrow) => "Arrow",
            Action::Tool(Tool::Pen) => "Pen",
            Action::Tool(Tool::Highlighter) => "Highlighter (Shift: straight line)",
            Action::Tool(Tool::Counter) => "Counter: click to place 1, 2, 3 …",
            Action::Tool(Tool::Redact) => "Redact",
            Action::Tool(Tool::Spotlight) => "Spotlight: dim everything outside",
            Action::Tool(Tool::Text) => "Text",
            Action::Undo => {
                if cfg!(target_os = "macos") {
                    "Undo (⌘Z)"
                } else {
                    "Undo (Ctrl+Z)"
                }
            }
            Action::Redo => {
                if cfg!(target_os = "macos") {
                    "Redo (⇧⌘Z)"
                } else {
                    "Redo (Ctrl+Shift+Z)"
                }
            }
            Action::Record => "Record screen (R)",
            Action::Scrolling => "Scrolling screenshot: scroll the window to capture more",
            Action::ToText => "To text: copy the text in the selection",
            Action::AddToEditor => "Add to editor",
            Action::Save => {
                if cfg!(target_os = "macos") {
                    "Save (.png or .bs) (⌘S)"
                } else {
                    "Save (.png or .bs) (Ctrl+S)"
                }
            }
            Action::Cancel => match mode {
                ToolbarMode::Editor => "Close",
                ToolbarMode::Capture | ToolbarMode::CaptureForEditor => "Cancel (Esc)",
            },
            Action::Done => match mode {
                ToolbarMode::CaptureForEditor => "Add to editor (Enter)",
                ToolbarMode::Editor => "Copy and close",
                ToolbarMode::Capture => "Copy (Enter)",
            },
        }
    }

    fn color(self) -> Hsla {
        match self {
            Action::AddImage | Action::Done => hsla(THEME_BLUE),
            Action::Cancel | Action::Record => hsla(Color::rgb(0xF5222D)),
            _ => rgb(theme::INK).into(),
        }
    }

    /// The session-ending actions, as an output.
    pub fn finish(self) -> Option<Finish> {
        match self {
            Action::Save => Some(Finish::Save),
            Action::Cancel => Some(Finish::Cancel),
            Action::Done => Some(Finish::Copy),
            _ => None,
        }
    }
}

const TOOLS: [Action; Tool::ALL.len()] = [
    Action::Tool(Tool::Rect),
    Action::Tool(Tool::Ellipse),
    Action::Tool(Tool::Arrow),
    Action::Tool(Tool::Pen),
    Action::Tool(Tool::Highlighter),
    Action::Tool(Tool::Counter),
    Action::Tool(Tool::Redact),
    Action::Tool(Tool::Spotlight),
    Action::Tool(Tool::Text),
];
/// How every toolbar ends.
pub const FINISH: [Action; 3] = [Action::Save, Action::Cancel, Action::Done];

/// Standalone capture overlay toolbar: includes `AddToEditor`.
pub const CAPTURE_TOOLBAR: &[&[Action]] = &[
    &TOOLS,
    &[Action::Undo, Action::Redo],
    &[Action::Record, Action::Scrolling, Action::ToText, Action::AddToEditor, FINISH[0], FINISH[1], FINISH[2]],
];

/// Capture overlay toolbar when capturing a new image from inside the Editor:
/// `AddToEditor` is hidden and `Done` adds the image to the open Editor.
pub const CAPTURE_FOR_EDITOR_TOOLBAR: &[&[Action]] =
    &[&TOOLS, &[Action::Undo, Action::Redo], &[Action::Scrolling, Action::ToText, FINISH[0], FINISH[1], FINISH[2]]];

const EDITOR_TOOLS: [Action; Tool::ALL.len() + 1] = [
    Action::Pointer,
    Action::Tool(Tool::Rect),
    Action::Tool(Tool::Ellipse),
    Action::Tool(Tool::Arrow),
    Action::Tool(Tool::Pen),
    Action::Tool(Tool::Highlighter),
    Action::Tool(Tool::Counter),
    Action::Tool(Tool::Redact),
    Action::Tool(Tool::Spotlight),
    Action::Tool(Tool::Text),
];
/// Composition Editor toolbar: `AddImage`, `OpenFile`, `Background` |
/// `Pointer (V)` + all annotation tools | `Undo` & `Redo` | `ToText`, `Save`,
/// `Cancel`, and `Done` (Copy).
pub const EDITOR_TOOLBAR: &[&[Action]] = &[
    &[Action::AddImage, Action::OpenFile, Action::Background],
    &EDITOR_TOOLS,
    &[Action::Undo, Action::Redo],
    &[Action::ToText, FINISH[0], FINISH[1], FINISH[2]],
];

/// Scrolling capture bar (standalone): includes `AddToEditor`.
pub const SCROLLING_BAR: &[&[Action]] = &[&[Action::AddToEditor, FINISH[0], FINISH[1], FINISH[2]]];

/// Scrolling capture bar when triggered from the Editor: `AddToEditor` is hidden.
pub const SCROLLING_FOR_EDITOR_BAR: &[&[Action]] = &[&[FINISH[0], FINISH[1], FINISH[2]]];

/// One child of a panel row, in order: a named control of some width, or a
/// separator line. Panel sizes and control positions are both computed from
/// these lists, so they always agree with each other.
#[derive(Clone, Debug, PartialEq)]
pub enum Slot {
    Item(String, f32),
    Sep,
}

/// Logical size of a panel holding `slots` (`height` is its controls' height).
fn row_size(slots: &[Slot], height: f32) -> (f32, f32) {
    let widths: f32 = slots
        .iter()
        .map(|s| match s {
            Slot::Item(_, w) => *w,
            Slot::Sep => SEP,
        })
        .sum();
    let gaps = slots.len().saturating_sub(1) as f32 * GAP;
    (2.0 * (BORDER + PAD) + widths + gaps, 2.0 * (BORDER + PAD) + height)
}

/// Each named control of a panel at `origin` holding `slots`, with its bounds.
pub fn row_items(slots: &[Slot], height: f32, origin: (f32, f32)) -> Vec<(String, (f32, f32, f32, f32))> {
    let (mut x, y) = (origin.0 + BORDER + PAD, origin.1 + BORDER + PAD);
    let mut out = Vec::new();
    for slot in slots {
        let w = match slot {
            Slot::Item(name, w) => {
                out.push((name.clone(), (x, y, *w, height)));
                *w
            }
            Slot::Sep => SEP,
        };
        x += w + GAP;
    }
    out
}

/// A toolbar's slots: `extra` content first (the scrolling bar's status) as a
/// group of its own, then the button groups, separated by lines.
pub fn toolbar_slots(groups: &[&[Action]], extra: f32) -> Vec<Slot> {
    let mut slots = Vec::new();
    if extra > 0.0 {
        slots.extend([Slot::Item("status".into(), extra), Slot::Sep]);
    }
    for (i, group) in groups.iter().enumerate() {
        if i > 0 {
            slots.push(Slot::Sep);
        }
        slots.extend(group.iter().map(|a| Slot::Item(format!("{a:?}"), BUTTON)));
    }
    slots
}

/// Logical size of a panel of button `groups`.
pub fn panel_size(groups: &[&[Action]], extra: f32) -> (f32, f32) {
    let buttons = groups.iter().map(|g| g.len()).sum::<usize>();
    let separators = groups.len().saturating_sub(1) + usize::from(extra > 0.);
    let gaps = (buttons + separators + usize::from(extra > 0.)).saturating_sub(1);
    let frame = 2. * (BORDER + PAD);
    (frame + buttons as f32 * BUTTON + separators as f32 * SEP + gaps as f32 * GAP + extra, frame + BUTTON)
}

// Wrap between groups, keeping the finish actions together. Size, drawing
// and the demo's hit targets all use the same row boundaries.
fn toolbar_rows<'a>(groups: &'a [&'a [Action]], width: f32, draggable: bool) -> Vec<&'a [&'a [Action]]> {
    // Put drawing tools in their own row when wrapping. Keep Undo/Redo
    // together with the actions unless even those need a separate row.
    let single_w = panel_size(groups, 0.).0 + if draggable { GRIP + GAP } else { 0. };
    if single_w <= width {
        return vec![groups];
    }
    let mut rows = vec![&groups[..1]];
    if panel_size(&groups[1..], 0.).0 <= width {
        rows.push(&groups[1..]);
    } else {
        rows.extend(groups[1..].chunks(1));
    }
    rows
}

pub fn toolbar_size_for(groups: &[&[Action]], width: f32, draggable: bool) -> (f32, f32) {
    let rows = toolbar_rows(groups, width, draggable);
    if rows.len() == 1 {
        let (w, h) = panel_size(rows[0], 0.);
        (w + if draggable { GRIP + GAP } else { 0. }, h)
    } else {
        let w = rows.iter().map(|row| panel_size(row, 0.).0).fold(0., f32::max);
        let top_grip = if draggable { GRIP_ROW + GAP } else { 0. };
        let h = 2. * (BORDER + PAD) + top_grip + rows.len() as f32 * (BUTTON + GAP) - GAP;
        (w, h)
    }
}

pub fn toolbar_size(groups: &[&[Action]], width: f32) -> (f32, f32) {
    toolbar_size_for(groups, width, true)
}

pub fn toolbar_grip_rect(groups: &[&[Action]], rect: bluesnap_core::Rect, draggable: bool) -> Option<(f32, f32, f32, f32)> {
    if !draggable {
        return None;
    }
    let rows = toolbar_rows(groups, rect.w, true);
    if rows.len() == 1 {
        Some((rect.x + BORDER + PAD, rect.y + BORDER + PAD, GRIP, BUTTON))
    } else {
        Some((rect.x + BORDER + PAD, rect.y + BORDER + PAD, (rect.w - 2. * (BORDER + PAD)).max(0.), GRIP_ROW))
    }
}

pub fn toolbar_items_for(
    groups: &[&[Action]],
    rect: bluesnap_core::Rect,
    draggable: bool,
) -> Vec<(String, (f32, f32, f32, f32))> {
    let rows = toolbar_rows(groups, rect.w, draggable);
    let mut items = Vec::new();
    if rows.len() == 1 {
        let x = rect.x + if draggable { GRIP + GAP } else { 0. };
        items.extend(row_items(&toolbar_slots(rows[0], 0.), BUTTON, (x, rect.y)));
    } else {
        let y_off = if draggable { GRIP_ROW + GAP } else { 0. };
        for (i, row) in rows.iter().enumerate() {
            let x = rect.x + (rect.w - panel_size(row, 0.).0) / 2.;
            let y = rect.y + y_off + i as f32 * (BUTTON + GAP);
            items.extend(row_items(&toolbar_slots(row, 0.), BUTTON, (x, y)));
        }
    }
    items
}

/// Slots for `tool`'s style bar. When `with_layer_ops` is `true` (an element is
/// selected in the Composition Editor), appends `| BringForward, SendBackward, Delete`.
pub fn style_slots_ex(tool: Tool, with_layer_ops: bool) -> Vec<Slot> {
    let item = |name: String, w| Slot::Item(name, w);
    let sizes = || SizeLevel::ALL.map(|l| item(format!("size:{l:?}"), STYLE_BUTTON));
    let mut slots = Vec::new();
    if tool == Tool::Redact {
        slots.extend(RedactArea::ALL.map(|a| item(format!("area:{a:?}"), STYLE_BUTTON)));
        slots.push(Slot::Sep);
        slots.extend(RedactEffect::ALL.map(|e| item(format!("effect:{e:?}"), STYLE_BUTTON)));
        slots.extend([Slot::Sep, item("slider".into(), SLIDER), Slot::Sep]);
        slots.extend(sizes());
        slots.extend([Slot::Sep, item("auto".into(), AUTO)]);
    } else if tool == Tool::Spotlight {
        slots.extend([item("spotlight-label".into(), 30.0), item("slider".into(), SLIDER), item("spotlight-pct".into(), 34.0)]);
    } else {
        slots.extend(sizes());
        if tool.uses_color() {
            slots.push(Slot::Sep);
            slots.extend((0..PALETTE.len()).map(|i| item(format!("color:{i}"), STYLE_BUTTON)));
        }
        match tool {
            Tool::Counter => {
                slots.push(Slot::Sep);
                slots.extend(CounterFormat::ALL.map(|f| item(format!("numbering:{f:?}"), STYLE_BUTTON)));
            }
            Tool::Text => slots.extend([Slot::Sep, item("text-style".into(), TEXT_STYLE)]),
            Tool::Arrow => {
                slots.push(Slot::Sep);
                slots.extend(ArrowStyle::ALL.map(|s| item(format!("arrow-style:{s:?}"), STYLE_BUTTON)));
            }
            _ => {}
        }
    }
    if with_layer_ops {
        slots.extend([
            Slot::Sep,
            item("layer:forward".into(), STYLE_BUTTON),
            item("layer:backward".into(), STYLE_BUTTON),
            item("layer:cut".into(), STYLE_BUTTON),
            item("layer:delete".into(), STYLE_BUTTON),
        ]);
    }
    slots
}

pub fn style_slots(tool: Tool) -> Vec<Slot> {
    style_slots_ex(tool, false)
}

pub fn style_bar_size_ex(tool: Tool, with_layer_ops: bool) -> (f32, f32) {
    row_size(&style_slots_ex(tool, with_layer_ops), STYLE_BUTTON)
}

pub fn style_bar_size(tool: Tool) -> (f32, f32) {
    style_bar_size_ex(tool, false)
}

/// Height of the tallest style bar any capture tool shows: the room the
/// capture overlay keeps beside its toolbar so picking a tool never moves it.
pub fn tallest_style_bar() -> f32 {
    Tool::ALL.iter().map(|&tool| style_bar_size(tool).1).fold(0.0, f32::max)
}

/// Slots & size of the standalone layer-actions bar shown when an `Element::Image`
/// is selected in the Composition Editor (`Bring Forward | Send Backward | Cut, Delete`).
pub fn image_bar_slots() -> Vec<Slot> {
    vec![
        Slot::Item("layer:forward".into(), STYLE_BUTTON),
        Slot::Item("layer:backward".into(), STYLE_BUTTON),
        Slot::Sep,
        Slot::Item("layer:cut".into(), STYLE_BUTTON),
        Slot::Item("layer:delete".into(), STYLE_BUTTON),
    ]
}

pub fn image_bar_size() -> (f32, f32) {
    row_size(&image_bar_slots(), STYLE_BUTTON)
}

const SELECTION_COUNT_W: f32 = 28.0;
const ALIGN_MENU_W: f32 = 38.0;
const SELECTION_ROW_GAP: f32 = 4.0;
const ALIGN_MENU_CARD_W: f32 = 204.0;
const ALIGN_MENU_ROW_H: f32 = 28.0;
const ALIGN_MENU_DIVIDER: f32 = 9.0;

fn selection_action_slots() -> Vec<Slot> {
    vec![
        Slot::Item("selection:count".into(), SELECTION_COUNT_W),
        Slot::Item("align-menu".into(), ALIGN_MENU_W),
    ]
}

pub fn align_menu_size() -> (f32, f32) {
    (ALIGN_MENU_CARD_W, 2.0 * (BORDER + PAD) + 8.0 * ALIGN_MENU_ROW_H + ALIGN_MENU_DIVIDER)
}

pub fn align_menu_items(origin: (f32, f32)) -> Vec<(String, (f32, f32, f32, f32))> {
    let x = origin.0 + BORDER + PAD;
    let w = ALIGN_MENU_CARD_W - 2.0 * (BORDER + PAD);
    let mut y = origin.1 + BORDER + PAD;
    let mut out = Vec::with_capacity(8);
    for name in ["Left", "CenterH", "Right", "Top", "CenterV", "Bottom"] {
        out.push((format!("align-menu:{name}"), (x, y, w, ALIGN_MENU_ROW_H)));
        y += ALIGN_MENU_ROW_H;
    }
    y += ALIGN_MENU_DIVIDER;
    for name in ["DistributeH", "DistributeV"] {
        out.push((format!("align-menu:{name}"), (x, y, w, ALIGN_MENU_ROW_H)));
        y += ALIGN_MENU_ROW_H;
    }
    out
}

fn selection_tail_slots() -> Vec<Slot> {
    vec![
        Slot::Item("selection:cut".into(), STYLE_BUTTON),
        Slot::Item("selection:delete".into(), STYLE_BUTTON),
    ]
}

/// Slots for the common style attributes shared by every multi-selected element.
pub fn selection_style_slots(style: MultiStyle) -> Vec<Slot> {
    let item = |name: String, w| Slot::Item(name, w);
    let sizes = || SizeLevel::ALL.map(|l| item(format!("size:{l:?}"), STYLE_BUTTON));
    let mut slots = Vec::new();
    if style.redact.is_some() {
        slots.extend(RedactEffect::ALL.map(|e| item(format!("effect:{e:?}"), STYLE_BUTTON)));
        slots.extend([Slot::Sep, item("slider".into(), SLIDER)]);
        if style.size.is_some() {
            slots.push(Slot::Sep);
            slots.extend(sizes());
        }
    } else if style.spotlight_opacity.is_some() {
        slots.extend([
            item("spotlight-label".into(), 30.0),
            item("slider".into(), SLIDER),
            item("spotlight-pct".into(), 34.0),
        ]);
    } else {
        if style.size.is_some() {
            slots.extend(sizes());
        }
        if style.color.is_some() {
            if !slots.is_empty() {
                slots.push(Slot::Sep);
            }
            slots.extend((0..PALETTE.len()).map(|i| item(format!("color:{i}"), STYLE_BUTTON)));
        }
        if style.counter_format.is_some() {
            if !slots.is_empty() {
                slots.push(Slot::Sep);
            }
            slots.extend(CounterFormat::ALL.map(|f| item(format!("numbering:{f:?}"), STYLE_BUTTON)));
        }
        if style.text_style.is_some() {
            if !slots.is_empty() {
                slots.push(Slot::Sep);
            }
            slots.push(item("text-style".into(), TEXT_STYLE));
        }
        if style.arrow_style.is_some() {
            if !slots.is_empty() {
                slots.push(Slot::Sep);
            }
            slots.extend(ArrowStyle::ALL.map(|s| item(format!("arrow-style:{s:?}"), STYLE_BUTTON)));
        }
    }
    slots
}

/// Rows of the multi-selection bar shown when 2+ elements are selected in the
/// Composition Editor: stays on a single row whenever it fits within `max_width`,
/// otherwise splits common style controls onto a second row cleanly.
pub fn selection_bar_rows(style: MultiStyle, max_width: f32) -> Vec<Vec<Slot>> {
    let actions = selection_action_slots();
    let common = selection_style_slots(style);
    let tail = selection_tail_slots();
    let mut single = actions.clone();
    if !common.is_empty() {
        single.push(Slot::Sep);
        single.extend(common.iter().cloned());
    }
    single.push(Slot::Sep);
    single.extend(tail.iter().cloned());
    if common.is_empty() || row_size(&single, STYLE_BUTTON).0 <= max_width {
        vec![single]
    } else {
        let mut row1 = actions;
        row1.push(Slot::Sep);
        row1.extend(tail);
        vec![row1, common]
    }
}

pub fn selection_bar_size(style: MultiStyle, max_width: f32) -> (f32, f32) {
    let rows = selection_bar_rows(style, max_width);
    if rows.len() == 1 {
        row_size(&rows[0], STYLE_BUTTON)
    } else {
        let w = rows.iter().map(|r| row_size(r, STYLE_BUTTON).0).fold(0.0, f32::max);
        let h = 2.0 * (BORDER + PAD)
            + rows.len() as f32 * STYLE_BUTTON
            + (rows.len() - 1) as f32 * SELECTION_ROW_GAP;
        (w, h)
    }
}

pub fn selection_bar_items(style: MultiStyle, rect: bluesnap_core::Rect) -> Vec<(String, (f32, f32, f32, f32))> {
    let rows = selection_bar_rows(style, rect.w);
    let mut out = Vec::new();
    for (i, row) in rows.iter().enumerate() {
        let y = rect.y + i as f32 * (STYLE_BUTTON + SELECTION_ROW_GAP);
        out.extend(row_items(row, STYLE_BUTTON, (rect.x, y)));
    }
    out
}

pub fn selection_slider_ends(style: MultiStyle, rect: bluesnap_core::Rect) -> Option<(f32, f32)> {
    let (_, (x, _, w, _)) = selection_bar_items(style, rect).into_iter().find(|(n, _)| n == "slider")?;
    Some((x + SLIDER_INSET, x + w - SLIDER_INSET))
}

pub fn selection_align_button(style: MultiStyle, rect: bluesnap_core::Rect) -> Option<(f32, f32, f32, f32)> {
    selection_bar_items(style, rect).into_iter().find(|(n, _)| n == "align-menu").map(|(_, r)| r)
}

pub fn selection_text_style_button(style: MultiStyle, rect: bluesnap_core::Rect) -> Option<(f32, f32, f32, f32)> {
    selection_bar_items(style, rect).into_iter().find(|(n, _)| n == "text-style").map(|(_, r)| r)
}

fn style_item(tool: Tool, name: &str, origin: (f32, f32)) -> (f32, f32, f32, f32) {
    row_items(&style_slots(tool), STYLE_BUTTON, origin)
        .into_iter()
        .find(|(n, _)| n == name)
        .map(|(_, r)| r)
        .expect("the style bar has this control")
}

pub fn text_style_button(bar_x: f32) -> (f32, f32) {
    let (x, _, w, _) = style_item(Tool::Text, "text-style", (bar_x, 0.0));
    (x, w)
}

pub fn slider_ends_for(tool: Tool, bar_x: f32) -> (f32, f32) {
    let (x, _, w, _) = style_item(tool, "slider", (bar_x, 0.0));
    (x + SLIDER_INSET, x + w - SLIDER_INSET)
}

pub fn slider_value_in_range(lo: f32, hi: f32, x: f32) -> f32 {
    ((x - lo) / (hi - lo)).clamp(0.0, 1.0)
}

#[cfg(test)]
pub fn slider_value_for(tool: Tool, bar_x: f32, x: f32) -> f32 {
    let (lo, hi) = slider_ends_for(tool, bar_x);
    slider_value_in_range(lo, hi, x)
}

pub fn hsla(c: Color) -> Hsla {
    rgb(c.to_hex()).into()
}

struct Tooltip(SharedString);

impl Render for Tooltip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        theme::card()
            .px(px(9.0))
            .py(px(5.0))
            .rounded(px(6.0))
            .text_size(px(12.0))
            .child(self.0.clone())
    }
}

pub(crate) fn tooltip(text: &'static str) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    move |_, cx| cx.new(|_| Tooltip(text.into())).into()
}

/// A white rounded panel laying out its children in a row.
pub fn panel() -> Div {
    theme::card()
        .p(px(PAD))
        .gap(px(GAP))
        .flex()
        .flex_row()
        .items_center()
        .rounded(px(8.0))
        .occlude()
}

fn floating_panel((w, h): (f32, f32), x: f32, y: f32) -> Div {
    panel().absolute().left(px(x)).top(px(y)).w(px(w)).h(px(h))
}

pub fn separator() -> Div {
    div().flex_none().w(px(1.0)).h(px(20.0)).mx(px(4.0)).bg(rgba(0x0000_0022))
}

/// The button for `action`; `mode` adjusts tooltips/shortcuts for Capture vs Editor.
pub fn action_button(action: Action, active: bool, enabled: bool, mode: ToolbarMode) -> Stateful<Div> {
    let blue = hsla(THEME_BLUE);
    let color = match (active, enabled) {
        (true, _) => blue,
        (_, false) => hsla(Color::rgb(0xBBBBBB)),
        _ => action.color(),
    };
    let label = action.label_for(mode);
    let tip = if action == Action::ToText && active { "Recognizing text…" } else { label };
    div()
        .id(label)
        .tooltip(tooltip(tip))
        .size(px(BUTTON))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(6.0))
        .when(enabled, |d| d.cursor_pointer())
        .when(active, |d| d.bg(rgba(0x1677_FF1F)))
        .when(enabled && !active, |d| d.hover(|s| s.bg(rgba(0x0000_000F))))
        .child(svg().path(action.icon()).size(px(ICON)).text_color(color))
}

fn on_press(
    cx: &mut Context<CanvasView>,
    f: impl Fn(&mut CanvasView, &mut Window, &mut Context<CanvasView>) + 'static,
) -> impl Fn(&MouseDownEvent, &mut Window, &mut gpui::App) + 'static {
    cx.listener(move |this, _: &MouseDownEvent, window, cx| {
        cx.stop_propagation();
        f(this, window, cx);
        cx.notify();
    })
}

/// Vertical 6-dot drag grip shared by floating capture and recording toolbars.
pub fn drag_grip(height: f32, dragging: bool, moved: bool, cx: &mut Context<CanvasView>) -> Stateful<Div> {
    let dot = || div().size(px(2.5)).rounded_full().bg(rgba(0x0000_0048));
    let (id, tip) = if moved {
        ("toolbar-drag-grip-moved", "Drag to move · Double-click to reset")
    } else {
        ("toolbar-drag-grip", "Drag to move toolbar")
    };
    let mut grip = div()
        .id(id)
        .flex_none()
        .w(px(GRIP))
        .h(px(height))
        .rounded(px(4.0))
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(3.0))
        .cursor(if dragging { CursorStyle::ClosedHand } else { CursorStyle::OpenHand })
        .hover(|s| s.bg(rgba(0x0000_000F)))
        .child(div().flex().flex_row().gap(px(2.5)).child(dot()).child(dot()))
        .child(div().flex().flex_row().gap(px(2.5)).child(dot()).child(dot()))
        .child(div().flex().flex_row().gap(px(2.5)).child(dot()).child(dot()))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                cx.stop_propagation();
                this.begin_toolbar_drag(ev.position, ev.click_count, window, cx);
                cx.notify();
            }),
        );
    if !dragging {
        grip = grip.tooltip(tooltip(tip));
    }
    grip
}

fn horizontal_drag_grip(dragging: bool, moved: bool, cx: &mut Context<CanvasView>) -> Stateful<Div> {
    let (id, tip) = if moved {
        ("toolbar-drag-grip-moved", "Drag to move · Double-click to reset")
    } else {
        ("toolbar-drag-grip", "Drag to move toolbar")
    };
    let mut grip = div()
        .id(id)
        .flex_none()
        .w_full()
        .h(px(GRIP_ROW))
        .rounded(px(4.0))
        .flex()
        .items_center()
        .justify_center()
        .cursor(if dragging { CursorStyle::ClosedHand } else { CursorStyle::OpenHand })
        .hover(|s| s.bg(rgba(0x0000_000F)))
        .child(div().w(px(32.0)).h(px(3.0)).rounded_full().bg(rgba(0x0000_0040)))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                cx.stop_propagation();
                this.begin_toolbar_drag(ev.position, ev.click_count, window, cx);
                cx.notify();
            }),
        );
    if !dragging {
        grip = grip.tooltip(tooltip(tip));
    }
    grip
}

fn make_draggable(panel: Div, draggable: bool, cx: &mut Context<CanvasView>) -> Div {
    if !draggable {
        return panel;
    }
    panel
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                cx.stop_propagation();
                this.begin_toolbar_drag(ev.position, ev.click_count, window, cx);
                cx.notify();
            }),
        )
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
}

/// Render the same action groups in one or more centered rows.
pub fn toolbar(
    view: &CanvasView,
    groups: &[&[Action]],
    mode: ToolbarMode,
    rect: bluesnap_core::Rect,
    cx: &mut Context<CanvasView>,
) -> AnyElement {
    let draggable = mode != ToolbarMode::Editor;
    let dragging = view.is_dragging_toolbar();
    let moved = view.has_custom_toolbar_pos();
    let rows = toolbar_rows(groups, rect.w, draggable);
    let mut panel = make_draggable(floating_panel((rect.w, rect.h), rect.x, rect.y), draggable, cx);
    if rows.len() == 1 {
        if draggable {
            panel = panel.child(drag_grip(BUTTON, dragging, moved, cx));
        }
        panel = panel.child(action_row(view, rows[0], mode, cx));
    } else {
        panel = panel.flex_col();
        if draggable {
            panel = panel.child(horizontal_drag_grip(dragging, moved, cx));
        }
        for row in rows {
            panel = panel.child(action_row(view, row, mode, cx));
        }
    }
    panel.into_any_element()
}

fn action_row(view: &CanvasView, groups: &[&[Action]], mode: ToolbarMode, cx: &mut Context<CanvasView>) -> Div {
    let editor = view.editor();
    let mut bar = div().flex().items_center().gap(px(GAP)).flex_none();
    for (i, group) in groups.iter().enumerate() {
        if i > 0 {
            bar = bar.child(separator());
        }
        for &action in *group {
            let (active, enabled) = match action {
                Action::Background => (view.is_background_panel_open(), true),
                Action::Pointer => (editor.tool().is_none(), true),
                Action::Tool(tool) => (editor.tool() == Some(tool), true),
                Action::Undo => (false, editor.can_undo()),
                Action::Redo => (false, editor.can_redo()),
                Action::ToText => (view.is_recognizing(), !view.is_recognizing()),
                _ => (false, true),
            };
            bar = bar.child(action_button(action, active, enabled, mode).when(enabled, |b| {
                b.on_mouse_down(MouseButton::Left, on_press(cx, move |this, w, cx| this.perform(action, w, cx)))
            }));
        }
    }
    bar
}

fn style_button(active: bool) -> Div {
    div()
        .size(px(STYLE_BUTTON))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .rounded(px(4.0))
        .when(active, |d| d.bg(rgba(0x1677_FF1F)))
}

fn segment(label: &'static str, icon: &'static str, active: bool) -> Stateful<Div> {
    let color = if active { hsla(THEME_BLUE) } else { rgb(theme::INK).into() };
    style_button(active)
        .id(label)
        .tooltip(tooltip(label))
        .cursor_pointer()
        .when(!active, |d| d.hover(|s| s.bg(rgba(0x0000_000F))))
        .child(svg().path(icon).size(px(STYLE_ICON)).text_color(color))
}

fn icon_op_button(
    id: &'static str,
    label: &'static str,
    icon: &'static str,
    enabled: bool,
    danger: bool,
) -> Stateful<Div> {
    let color: Hsla = if !enabled {
        rgb(0xC8C8C8).into()
    } else if danger {
        hsla(Color::rgb(0xF5222D))
    } else {
        rgb(theme::INK).into()
    };
    style_button(false)
        .id(id)
        .tooltip(tooltip(label))
        .when(enabled, |d| d.cursor_pointer().hover(|s| s.bg(rgba(0x0000_000F))))
        .child(svg().path(icon).size(px(STYLE_ICON)).text_color(color))
}

fn cut_tooltip(multi: bool) -> &'static str {
    match (multi, cfg!(target_os = "macos")) {
        (true, true) => "Cut selected (⌘X)",
        (true, false) => "Cut selected (Ctrl+X)",
        (false, true) => "Cut (⌘X)",
        (false, false) => "Cut (Ctrl+X)",
    }
}

fn append_layer_ops(mut bar: Div, (can_back, can_fwd): (bool, bool), with_leading_sep: bool, cx: &mut Context<CanvasView>) -> Div {
    if with_leading_sep {
        bar = bar.child(separator());
    }
    bar = bar.child(
        icon_op_button("layer:forward", "Bring forward (])", "icons/bring-forward.svg", can_fwd, false).when(
            can_fwd,
            |b| {
                b.on_mouse_down(
                    MouseButton::Left,
                    on_press(cx, |this, _, _| {
                        this.editor_mut().reorder_selected(LayerOrder::Forward);
                    }),
                )
            },
        ),
    );
    bar = bar.child(
        icon_op_button("layer:backward", "Send backward ([)", "icons/send-backward.svg", can_back, false).when(
            can_back,
            |b| {
                b.on_mouse_down(
                    MouseButton::Left,
                    on_press(cx, |this, _, _| {
                        this.editor_mut().reorder_selected(LayerOrder::Backward);
                    }),
                )
            },
        ),
    );
    if !with_leading_sep {
        bar = bar.child(separator());
    }
    bar = bar.child(
        icon_op_button("layer:cut", cut_tooltip(false), "icons/cut.svg", true, false).on_mouse_down(
            MouseButton::Left,
            on_press(cx, |this, window, cx| {
                this.cut_selection(window, cx);
            }),
        ),
    );
    bar.child(
        icon_op_button("layer:delete", "Delete (Del)", "icons/trash.svg", true, true).on_mouse_down(
            MouseButton::Left,
            on_press(cx, |this, _, _| {
                this.editor_mut().delete_selected();
            }),
        ),
    )
}

/// Standalone bar shown when a placed `Image` is selected in the Composition Editor.
pub fn image_bar((can_back, can_fwd): (bool, bool), x: f32, y: f32, cx: &mut Context<CanvasView>) -> AnyElement {
    let bar = floating_panel(image_bar_size(), x, y);
    append_layer_ops(bar, (can_back, can_fwd), false, cx).into_any_element()
}

fn append_selection_actions(row: Div, count: usize, align_menu_open: bool, cx: &mut Context<CanvasView>) -> Div {
    let align_color: Hsla = if align_menu_open { hsla(THEME_BLUE) } else { rgb(theme::INK).into() };
    row.child(
        div()
            .id("selection:count")
            .tooltip(tooltip("Selected items"))
            .w(px(SELECTION_COUNT_W))
            .h(px(STYLE_BUTTON))
            .rounded(px(5.))
            .bg(rgb(theme::SELECTED))
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .whitespace_nowrap()
            .text_size(px(11.5))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(rgb(theme::LINK))
            .child(format!("{count}")),
    )
    .child(
        div()
            .id("align-menu")
            .when(!align_menu_open, |d| d.tooltip(tooltip("Align and distribute")))
            .flex_none()
            .w(px(ALIGN_MENU_W))
            .h(px(STYLE_BUTTON))
            .px(px(5.))
            .flex()
            .items_center()
            .justify_between()
            .rounded(px(4.))
            .text_color(align_color)
            .cursor_pointer()
            .when(align_menu_open, |d| d.bg(rgba(0x1677_FF1F)))
            .when(!align_menu_open, |d| d.hover(|s| s.bg(rgba(0x0000_000F))))
            .child(svg().path("icons/align-left.svg").size(px(15.)).text_color(align_color))
            .child(div().text_size(px(8.5)).child(if align_menu_open { "▲" } else { "▼" }))
            .on_mouse_down(MouseButton::Left, on_press(cx, |this, _, _| this.toggle_align_menu())),
    )
}

/// Dropdown popover listing all 6 Align actions and 2 Distribute actions.
pub fn align_menu(count: usize, x: f32, y: f32, cx: &mut Context<CanvasView>) -> AnyElement {
    let (w, h) = align_menu_size();
    let can_distribute = count >= 3;
    let mut menu = theme::card()
        .id("align-distribute-menu")
        .absolute()
        .left(px(x))
        .top(px(y))
        .w(px(w))
        .h(px(h))
        .p(px(PAD))
        .flex()
        .flex_col()
        .rounded(px(8.))
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation());

    let align_rows = [
        (Align::Left, "Align left", "icons/align-left.svg"),
        (Align::CenterH, "Align horizontal center", "icons/align-center-h.svg"),
        (Align::Right, "Align right", "icons/align-right.svg"),
        (Align::Top, "Align top", "icons/align-top.svg"),
        (Align::CenterV, "Align vertical center", "icons/align-center-v.svg"),
        (Align::Bottom, "Align bottom", "icons/align-bottom.svg"),
    ];
    for (align, label, icon) in align_rows {
        menu = menu.child(
            div()
                .id(label)
                .h(px(ALIGN_MENU_ROW_H))
                .flex_none()
                .px(px(8.))
                .flex()
                .items_center()
                .gap(px(8.))
                .rounded(px(5.))
                .text_size(px(12.))
                .text_color(rgb(theme::INK))
                .cursor_pointer()
                .hover(|s| s.bg(rgb(theme::SOFT)))
                .child(svg().path(icon).size(px(15.)).text_color(rgb(theme::INK)))
                .child(label)
                .on_mouse_down(MouseButton::Left, on_press(cx, move |this, _, _| this.apply_align(align))),
        );
    }

    menu = menu.child(div().w_full().h(px(1.0)).my(px(4.0)).bg(rgba(0x0000_0014)));

    let dist_rows = [
        (Distribute::Horizontal, "Distribute horizontally", "icons/distribute-h.svg"),
        (Distribute::Vertical, "Distribute vertically", "icons/distribute-v.svg"),
    ];
    for (axis, label, icon) in dist_rows {
        let color: Hsla = if can_distribute { rgb(theme::INK).into() } else { rgb(0xB8B8B8).into() };
        menu = menu.child(
            div()
                .id(label)
                .h(px(ALIGN_MENU_ROW_H))
                .flex_none()
                .px(px(8.))
                .flex()
                .items_center()
                .justify_between()
                .rounded(px(5.))
                .text_size(px(12.))
                .text_color(color)
                .when(can_distribute, |d| {
                    d.cursor_pointer()
                        .hover(|s| s.bg(rgb(theme::SOFT)))
                        .on_mouse_down(MouseButton::Left, on_press(cx, move |this, _, _| this.apply_distribute(axis)))
                })
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(svg().path(icon).size(px(15.)).text_color(color))
                        .child(label),
                )
                .when(!can_distribute, |d| d.child(div().text_size(px(10.5)).text_color(rgb(0xB8B8B8)).child("3+"))),
        );
    }
    menu.into_any_element()
}

fn append_selection_tail(row: Div, cx: &mut Context<CanvasView>) -> Div {
    row.child(
        icon_op_button("selection:cut", cut_tooltip(true), "icons/cut.svg", true, false).on_mouse_down(
            MouseButton::Left,
            on_press(cx, |this, window, cx| {
                this.cut_selection(window, cx);
            }),
        ),
    )
    .child(
        icon_op_button("selection:delete", "Delete selected (Del)", "icons/trash.svg", true, true).on_mouse_down(
            MouseButton::Left,
            on_press(cx, |this, _, _| {
                this.editor_mut().delete_selected();
            }),
        ),
    )
}

fn append_multi_style(mut row: Div, style: MultiStyle, text_menu_open: bool, cx: &mut Context<CanvasView>) -> Div {
    if let Some((effect, strength, strength_enabled)) = style.redact {
        row = append_redact_effects(row, effect, cx);
        let label = match effect {
            Some(RedactEffect::Mosaic) => "Mosaic block size",
            Some(RedactEffect::Blur) => "Blur strength",
            Some(RedactEffect::Gray) => "Gray covers fully",
            None => "Redaction strength",
        };
        row = row.child(separator()).child(slider_track(Tool::Redact, label, strength, strength_enabled, cx));
        if let Some(size) = style.size {
            row = size_dots(row.child(separator()), size, true, cx);
        }
    } else if let Some(opacity) = style.spotlight_opacity {
        row = append_spotlight_controls(row, opacity, cx);
    } else {
        let mut has_prev = false;
        if let Some(size) = style.size {
            row = size_dots(row, size, true, cx);
            has_prev = true;
        }
        if let Some(color) = style.color {
            if has_prev {
                row = row.child(separator());
            }
            row = append_color_swatches(row, color, cx);
            has_prev = true;
        }
        if let Some(format) = style.counter_format {
            if has_prev {
                row = row.child(separator());
            }
            row = append_counter_formats(row, Some(format), cx);
            has_prev = true;
        }
        if let Some(text_style) = style.text_style {
            if has_prev {
                row = row.child(separator());
            }
            row = append_text_style_picker(row, text_style, text_menu_open, cx);
            has_prev = true;
        }
        if let Some(arrow_style) = style.arrow_style {
            if has_prev {
                row = row.child(separator());
            }
            row = append_arrow_styles(row, arrow_style, cx);
        }
    }
    row
}

/// Action bar shown when two or more elements are selected in the Composition Editor:
/// count badge, Align & Distribute dropdown, any style attributes common to all
/// selected elements, and cut/delete.
pub fn selection_bar(
    count: usize,
    style: MultiStyle,
    align_menu_open: bool,
    text_menu_open: bool,
    rect: bluesnap_core::Rect,
    cx: &mut Context<CanvasView>,
) -> AnyElement {
    let rows = selection_bar_rows(style, rect.w);
    let mut panel = floating_panel((rect.w, rect.h), rect.x, rect.y);
    if rows.len() == 1 {
        panel = append_selection_actions(panel, count, align_menu_open, cx);
        if style.has_any() {
            panel = append_multi_style(panel.child(separator()), style, text_menu_open, cx);
        }
        panel = append_selection_tail(panel.child(separator()), cx);
    } else {
        let row1 = append_selection_tail(
            append_selection_actions(
                div().flex().flex_row().items_center().gap(px(GAP)).flex_none(),
                count,
                align_menu_open,
                cx,
            )
            .child(separator()),
            cx,
        );
        let row2 = append_multi_style(
            div().flex().flex_row().items_center().gap(px(GAP)).flex_none(),
            style,
            text_menu_open,
            cx,
        );
        panel = panel.flex_col().items_start().gap(px(SELECTION_ROW_GAP)).child(row1).child(row2);
    }
    panel.into_any_element()
}

fn size_dots(mut bar: Div, size: Option<SizeLevel>, enabled: bool, cx: &mut Context<CanvasView>) -> Div {
    for (level, dot) in SizeLevel::ALL.into_iter().zip([4.0, 8.0, 12.0]) {
        let active = enabled && size == Some(level);
        let color: Hsla = match (active, enabled) {
            (true, _) => hsla(THEME_BLUE),
            (_, false) => rgb(0xC8C8C8).into(),
            _ => rgb(0x555555).into(),
        };
        let button = style_button(active).child(div().size(px(dot)).rounded_full().bg(color));
        bar = bar.child(if enabled {
            button
                .cursor_pointer()
                .when(!active, |d| d.hover(|s| s.bg(rgba(0x0000_000F))))
                .on_mouse_down(MouseButton::Left, on_press(cx, move |this, _, _| this.editor_mut().set_size(level)))
        } else {
            button
        });
    }
    bar
}

fn append_color_swatches(mut bar: Div, active_color: Option<Color>, cx: &mut Context<CanvasView>) -> Div {
    for c in PALETTE {
        let active = active_color == Some(c);
        bar = bar.child(
            style_button(false)
                .cursor_pointer()
                .when(active, |d| d.border_2().border_color(hsla(THEME_BLUE)))
                .child(div().size(px(16.0)).rounded(px(3.0)).bg(hsla(c)).border_1().border_color(rgba(0x0000_0033)))
                .on_mouse_down(MouseButton::Left, on_press(cx, move |this, _, _| this.editor_mut().set_color(c))),
        );
    }
    bar
}

fn append_text_style_picker(
    bar: Div,
    current: Option<TextStyle>,
    open: bool,
    cx: &mut Context<CanvasView>,
) -> Div {
    bar.child(
        div()
            .id("text-style")
            .when(!open, |d| d.tooltip(tooltip("Text style")))
            .flex_none()
            .w(px(TEXT_STYLE))
            .h(px(STYLE_BUTTON))
            .px(px(8.))
            .flex()
            .items_center()
            .justify_between()
            .rounded(px(4.))
            .text_size(px(12.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(rgb(if current.is_some() { theme::INK } else { theme::MUTED }))
            .cursor_pointer()
            .when(open, |d| d.bg(rgba(0x1677_FF1F)).text_color(hsla(THEME_BLUE)))
            .when(!open, |d| d.hover(|s| s.bg(rgba(0x0000_000F))))
            .child(current.map_or("Mixed", TextStyle::label))
            .child(div().text_size(px(9.)).child(if open { "▲" } else { "▼" }))
            .on_mouse_down(MouseButton::Left, on_press(cx, |this, _, _| this.toggle_text_styles())),
    )
}

fn append_arrow_styles(mut bar: Div, current: Option<ArrowStyle>, cx: &mut Context<CanvasView>) -> Div {
    for style in ArrowStyle::ALL {
        let (label, icon) = match style {
            ArrowStyle::Straight => ("Straight arrow", "icons/arrow.svg"),
            ArrowStyle::Elbow => ("Elbow arrow: right-angle turns", "icons/arrow-elbow.svg"),
            ArrowStyle::Curved => ("Curved arrow", "icons/arrow-curved.svg"),
        };
        bar = bar.child(
            segment(label, icon, current == Some(style))
                .on_mouse_down(MouseButton::Left, on_press(cx, move |this, _, _| this.editor_mut().set_arrow_style(style))),
        );
    }
    bar
}

fn append_counter_formats(mut bar: Div, current: Option<CounterFormat>, cx: &mut Context<CanvasView>) -> Div {
    for format in CounterFormat::ALL {
        let (glyph, label) = match format {
            CounterFormat::Decimal => ("1", "Numbers: 1, 2, 3 …"),
            CounterFormat::UpperAlpha => ("A", "Letters: A, B, C …"),
            CounterFormat::Roman => ("I", "Roman numerals: I, II, III …"),
            CounterFormat::LowerAlpha => ("a", "Lowercase letters: a, b, c …"),
        };
        let active = current == Some(format);
        bar = bar.child(
            style_button(active)
                .id(label)
                .tooltip(tooltip(label))
                .cursor_pointer()
                .when(!active, |d| d.hover(|s| s.bg(rgba(0x0000_000F))))
                .text_size(px(14.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(if active { hsla(THEME_BLUE) } else { rgb(theme::INK).into() })
                .child(glyph)
                .on_mouse_down(
                    MouseButton::Left,
                    on_press(cx, move |this, _, _| this.editor_mut().set_counter_format(format)),
                ),
        );
    }
    bar
}

fn append_redact_effects(mut bar: Div, current: Option<RedactEffect>, cx: &mut Context<CanvasView>) -> Div {
    for effect in RedactEffect::ALL {
        let (label, icon) = match effect {
            RedactEffect::Mosaic => ("Mosaic", "icons/mosaic.svg"),
            RedactEffect::Blur => ("Blur", "icons/blur.svg"),
            RedactEffect::Gray => ("Gray block", "icons/gray.svg"),
        };
        bar = bar.child(
            segment(label, icon, current == Some(effect)).on_mouse_down(
                MouseButton::Left,
                on_press(cx, move |this, _, _| this.editor_mut().set_redaction(|r| r.effect = effect)),
            ),
        );
    }
    bar
}

fn append_spotlight_controls(bar: Div, opacity: f32, cx: &mut Context<CanvasView>) -> Div {
    bar.child(
        div()
            .flex_none()
            .w(px(30.0))
            .h(px(STYLE_BUTTON))
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(12.0))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(rgb(theme::INK))
            .child("Dim"),
    )
    .child(slider_track(
        Tool::Spotlight,
        "Dim darkness",
        spotlight_opacity_to_slider(opacity),
        true,
        cx,
    ))
    .child(
        div()
            .flex_none()
            .w(px(34.0))
            .h(px(STYLE_BUTTON))
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(11.0))
            .text_color(rgb(theme::MUTED))
            .child(format!("{}%", (opacity * 100.0).round() as u32)),
    )
}

/// What a style bar shows beyond sizes and colors.
pub enum Extra {
    None,
    Numbering(CounterFormat),
    TextStyle(TextStyle, bool),
    ArrowStyle(ArrowStyle),
}

pub fn style_bar(
    tool: Tool,
    style: bluesnap_core::Style,
    extra: Extra,
    layer_ops: Option<(bool, bool)>,
    draggable: bool,
    x: f32,
    y: f32,
    cx: &mut Context<CanvasView>,
) -> AnyElement {
    let (size, color) = (style.size, style.color);
    let base = make_draggable(floating_panel(style_bar_size_ex(tool, layer_ops.is_some()), x, y), draggable, cx);
    let mut bar = size_dots(base, Some(size), true, cx);
    if tool.uses_color() {
        bar = append_color_swatches(bar.child(separator()), Some(color), cx);
    }
    match extra {
        Extra::None => {}
        Extra::TextStyle(style, open) => bar = append_text_style_picker(bar.child(separator()), Some(style), open, cx),
        Extra::ArrowStyle(current) => bar = append_arrow_styles(bar.child(separator()), Some(current), cx),
        Extra::Numbering(current) => bar = append_counter_formats(bar.child(separator()), Some(current), cx),
    }
    if let Some(ops) = layer_ops {
        bar = append_layer_ops(bar, ops, true, cx);
    }
    bar.into_any_element()
}

pub type TextPreview = (TextStyle, Arc<gpui::RenderImage>, (f32, f32));

const MENU_ROW: f32 = 36.0;

pub fn text_style_menu_row(i: usize) -> (f32, f32, f32, f32) {
    (BORDER + PAD, BORDER + PAD + i as f32 * MENU_ROW, 0.0, MENU_ROW)
}

pub fn text_style_menu_size(count: usize) -> (f32, f32) {
    (190.0, 2.0 * (BORDER + PAD) + count as f32 * MENU_ROW)
}

pub fn text_style_menu(
    previews: &[TextPreview],
    current: Option<TextStyle>,
    light_sample: bool,
    x: f32,
    y: f32,
    cx: &mut Context<CanvasView>,
) -> AnyElement {
    let (w, h) = text_style_menu_size(previews.len());
    let mut menu = theme::card()
        .absolute()
        .left(px(x))
        .top(px(y))
        .w(px(w))
        .h(px(h))
        .p(px(PAD))
        .flex()
        .flex_col()
        .rounded(px(8.))
        .occlude();
    for (style, image, (iw, ih)) in previews.iter().cloned() {
        let active = current == Some(style);
        menu = menu.child(
            div()
                .id(style.label())
                .h(px(MENU_ROW))
                .flex_none()
                .px(px(8.))
                .flex()
                .items_center()
                .justify_between()
                .rounded(px(5.))
                .cursor_pointer()
                .when(active, |d| d.bg(rgb(theme::SELECTED)))
                .when(!active, |d| d.hover(|s| s.bg(rgb(theme::SOFT))))
                // Only the sample needs contrast when the chosen text is white.
                .child(div().rounded(px(4.)).px(px(4.))
                    .when(light_sample, |d| d.bg(rgb(theme::MUTED)))
                    .child(gpui::img(image).w(px(iw)).h(px(ih))))
                .when(active, |d| d.child(svg().path("icons/done.svg").size(px(14.)).text_color(hsla(THEME_BLUE))))
                .on_mouse_down(MouseButton::Left, on_press(cx, move |this, _, _| this.choose_text_style(style))),
        );
    }
    menu.into_any_element()
}

const BG_COLS: usize = 6;
const BG_SWATCH_BTN: f32 = 26.0;
const BG_SWATCH_GAP: f32 = 4.0;
const BG_PAD: f32 = 8.0;

pub fn background_menu_size() -> (f32, f32) {
    let rows = BACKGROUND_PALETTE.len().div_ceil(BG_COLS);
    let inner_w = BG_COLS as f32 * BG_SWATCH_BTN + (BG_COLS - 1) as f32 * BG_SWATCH_GAP;
    let swatches_h = rows as f32 * BG_SWATCH_BTN + rows.saturating_sub(1) as f32 * BG_SWATCH_GAP;
    let w = 2.0 * (BORDER + BG_PAD) + inner_w;
    // Title (18) + gap (6) + swatches + divider (1 + 2*6) + footer (24).
    let h = 2.0 * (BORDER + BG_PAD) + 18.0 + 6.0 + swatches_h + 13.0 + 24.0;
    (w, h)
}

pub fn background_menu_swatch(i: usize) -> (f32, f32, f32, f32) {
    let row = i / BG_COLS;
    let col = i % BG_COLS;
    let x = BORDER + BG_PAD + col as f32 * (BG_SWATCH_BTN + BG_SWATCH_GAP);
    let y = BORDER + BG_PAD + 18.0 + 6.0 + row as f32 * (BG_SWATCH_BTN + BG_SWATCH_GAP);
    (x, y, BG_SWATCH_BTN, BG_SWATCH_BTN)
}

pub fn background_menu_hex_input() -> (f32, f32, f32, f32) {
    let (_, h) = background_menu_size();
    (BORDER + BG_PAD + 16.0 + 6.0, h - BORDER - BG_PAD - 24.0, 88.0, 24.0)
}

fn color_chip(color: Color, chip_px: f32) -> Div {
    if color.is_transparent() {
        let half = chip_px / 2.0;
        div()
            .size(px(chip_px))
            .rounded(px(3.5))
            .overflow_hidden()
            .bg(white())
            .border_1()
            .border_color(rgba(0x0000_0033))
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .flex_row()
                    .child(div().size(px(half)).bg(rgb(0xCBD5E1)))
                    .child(div().size(px(half)).bg(white())),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .child(div().size(px(half)).bg(white()))
                    .child(div().size(px(half)).bg(rgb(0xCBD5E1))),
            )
    } else {
        div().size(px(chip_px)).rounded(px(3.5)).bg(hsla(color)).border_1().border_color(rgba(0x0000_0033))
    }
}

/// Parses a user-entered background color string (`#RGB`, `RGB`, `#RRGGBB`,
/// `RRGGBB`, fully opaque/transparent `#RRGGBBAA`, or `"transparent"`).
pub fn parse_bg_hex(raw: &str) -> Option<Color> {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("transparent") {
        return Some(Color::TRANSPARENT);
    }
    let hex = trimmed
        .strip_prefix('#')
        .or_else(|| trimmed.strip_prefix("0x"))
        .or_else(|| trimmed.strip_prefix("0X"))
        .unwrap_or(trimmed);
    match hex.len() {
        3 => {
            let r = u8::from_str_radix(&hex[0..1], 16).ok()?;
            let g = u8::from_str_radix(&hex[1..2], 16).ok()?;
            let b = u8::from_str_radix(&hex[2..3], 16).ok()?;
            Some(Color { r: r * 17, g: g * 17, b: b * 17, a: 255 })
        }
        6 => u32::from_str_radix(hex, 16).ok().map(Color::rgb),
        8 => {
            let rgba = u32::from_str_radix(hex, 16).ok()?;
            match (rgba & 0xFF) as u8 {
                0 => Some(Color::TRANSPARENT),
                255 => Some(Color::rgb(rgba >> 8)),
                _ => None,
            }
        }
        _ => None,
    }
}

/// Stricter variant applied live while typing so typing a 6-digit hex (e.g.
/// `#13151B`) doesn't flash or record an intermediate undo step at 3 digits.
pub fn parse_bg_hex_live(raw: &str) -> Option<Color> {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("transparent") {
        return Some(Color::TRANSPARENT);
    }
    let hex = trimmed
        .strip_prefix('#')
        .or_else(|| trimmed.strip_prefix("0x"))
        .or_else(|| trimmed.strip_prefix("0X"))
        .unwrap_or(trimmed);
    (hex.len() == 6 || hex.len() == 8).then(|| parse_bg_hex(trimmed)).flatten()
}

/// Context-menu-style floating toolbar anchored under the cursor when the user
/// right-clicks exposed background space in the Composition Editor.
pub fn background_menu(
    current: Color,
    preview: Color,
    hex_input: &Entity<InputState>,
    has_custom: bool,
    x: f32,
    y: f32,
    cx: &mut Context<CanvasView>,
) -> AnyElement {
    let (w, h) = background_menu_size();
    let mut card = theme::card()
        .id("background-color-menu")
        .absolute()
        .left(px(x))
        .top(px(y))
        .w(px(w))
        .h(px(h))
        .p(px(BG_PAD))
        .flex()
        .flex_col()
        .rounded(px(8.0))
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        .child(
            div()
                .h(px(18.0))
                .mb(px(6.0))
                .flex()
                .items_center()
                .text_size(px(12.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(theme::INK))
                .child("Background color"),
        );

    for (row_idx, chunk) in BACKGROUND_PALETTE.chunks(BG_COLS).enumerate() {
        let mut row = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(BG_SWATCH_GAP))
            .when(row_idx > 0, |d| d.mt(px(BG_SWATCH_GAP)));
        for &(color, label) in chunk {
            let active = color == current;
            row = row.child(
                div()
                    .id(label)
                    .tooltip(tooltip(label))
                    .size(px(BG_SWATCH_BTN))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(5.0))
                    .cursor_pointer()
                    .when(active, |d| d.border_2().border_color(hsla(THEME_BLUE)))
                    .when(!active, |d| d.hover(|s| s.bg(rgba(0x0000_000F))))
                    .child(color_chip(color, 18.0))
                    .on_mouse_down(
                        MouseButton::Left,
                        on_press(cx, move |this, _, _| this.choose_background_color(color)),
                    ),
            );
        }
        card = card.child(row);
    }

    let mut footer = div()
        .h(px(24.0))
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(color_chip(preview, 16.0))
                .child(Input::new(hex_input).w(px(88.0)).h(px(24.0)).rounded(px(4.0))),
        );
    if has_custom {
        footer = footer.child(
            div()
                .id("bg-custom-color")
                .tooltip(tooltip("Choose a custom background color"))
                .px(px(7.0))
                .h(px(24.0))
                .flex()
                .items_center()
                .rounded(px(4.0))
                .text_size(px(12.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(hsla(THEME_BLUE))
                .cursor_pointer()
                .hover(|s| s.bg(rgba(0x1677_FF1A)))
                .child("Custom…")
                .on_mouse_down(
                    MouseButton::Left,
                    on_press(cx, |this, window, cx| this.pick_custom_background_color(window, cx)),
                ),
        );
    }

    card.child(div().w_full().h(px(1.0)).my(px(6.0)).bg(rgba(0x0000_0014)))
        .child(footer)
        .into_any_element()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Auto {
    Ready,
    Running,
}

pub fn redact_bar(
    redaction: Redaction,
    size: SizeLevel,
    auto: Auto,
    layer_ops: Option<(bool, bool)>,
    draggable: bool,
    x: f32,
    y: f32,
    cx: &mut Context<CanvasView>,
) -> AnyElement {
    let mut bar = make_draggable(
        floating_panel(style_bar_size_ex(Tool::Redact, layer_ops.is_some()), x, y),
        draggable,
        cx,
    );
    for area in RedactArea::ALL {
        let (label, icon) = match area {
            RedactArea::Brush => ("Brush: paint over what to hide", "icons/brush.svg"),
            RedactArea::Rect => ("Area: drag a rectangle to hide", "icons/area.svg"),
        };
        bar = bar.child(
            segment(label, icon, redaction.area == area)
                .on_mouse_down(MouseButton::Left, on_press(cx, move |this, _, _| this.editor_mut().set_redaction(|r| r.area = area))),
        );
    }
    bar = append_redact_effects(bar.child(separator()), Some(redaction.effect), cx);
    bar = bar.child(separator()).child(slider(redaction, cx)).child(separator());
    bar = size_dots(bar, Some(size), redaction.area == RedactArea::Brush, cx);
    {
        let running = auto == Auto::Running;
        let color: Hsla = if running { rgb(0x999999).into() } else { hsla(THEME_BLUE) };
        bar = bar.child(separator()).child(
            div()
                .id("auto")
                .tooltip(tooltip(if running {
                    "Finding sensitive text…"
                } else {
                    "Auto: find passwords, keys, contact details, IDs and card numbers with AI, and cover them"
                }))
                .flex_none()
                .w(px(AUTO))
                .h(px(STYLE_BUTTON))
                .flex()
                .items_center()
                .justify_center()
                .gap(px(4.))
                .rounded(px(4.))
                .text_size(px(12.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(color)
                .when(running, |d| d.bg(rgba(0x0000_000A)))
                .when(!running, |d| {
                    d.cursor_pointer()
                        .hover(|s| s.bg(rgba(0x1677_FF1F)))
                        .on_mouse_down(MouseButton::Left, on_press(cx, |this, window, cx| this.auto_redact(window, cx)))
                })
                .child(svg().path("icons/auto.svg").size(px(14.)).text_color(color))
                .child(if running { "Finding…" } else { "Auto" }),
        );
    }
    if let Some(ops) = layer_ops {
        bar = append_layer_ops(bar, ops, true, cx);
    }
    bar.into_any_element()
}

pub fn spotlight_bar(
    opacity: f32,
    layer_ops: Option<(bool, bool)>,
    draggable: bool,
    x: f32,
    y: f32,
    cx: &mut Context<CanvasView>,
) -> AnyElement {
    let mut bar = make_draggable(
        floating_panel(style_bar_size_ex(Tool::Spotlight, layer_ops.is_some()), x, y),
        draggable,
        cx,
    );
    bar = append_spotlight_controls(bar, opacity, cx);
    if let Some(ops) = layer_ops {
        bar = append_layer_ops(bar, ops, true, cx);
    }
    bar.into_any_element()
}

fn slider(redaction: Redaction, cx: &mut Context<CanvasView>) -> Stateful<Div> {
    let enabled = redaction.effect.has_strength();
    let label = match redaction.effect {
        RedactEffect::Mosaic => "Mosaic block size",
        RedactEffect::Blur => "Blur strength",
        RedactEffect::Gray => "Gray covers fully",
    };
    slider_track(Tool::Redact, label, redaction.strength, enabled, cx)
}

fn slider_track(
    tool: Tool,
    label: &'static str,
    value: f32,
    enabled: bool,
    cx: &mut Context<CanvasView>,
) -> Stateful<Div> {
    let (fill, thumb): (Hsla, Hsla) =
        if enabled { (hsla(THEME_BLUE), hsla(THEME_BLUE)) } else { (rgb(0xD0D0D0).into(), rgb(0xC0C0C0).into()) };
    let track = SLIDER - 2.0 * SLIDER_INSET;
    let at = SLIDER_INSET + value.clamp(0.0, 1.0) * track;
    let line = |left: f32, width: f32, color: Hsla| {
        div().absolute().left(px(left)).top(px((STYLE_BUTTON - 4.0) / 2.0)).w(px(width)).h(px(4.0)).rounded(px(2.0)).bg(color)
    };
    div()
        .id(label)
        .tooltip(tooltip(label))
        .relative()
        .flex_none()
        .w(px(SLIDER))
        .h(px(STYLE_BUTTON))
        .child(line(SLIDER_INSET, track, rgb(0xE3E3E3).into()))
        .child(line(SLIDER_INSET, at - SLIDER_INSET, fill))
        .child(
            div()
                .absolute()
                .left(px(at - THUMB / 2.0))
                .top(px((STYLE_BUTTON - THUMB) / 2.0))
                .size(px(THUMB))
                .rounded_full()
                .bg(white())
                .border_2()
                .border_color(thumb)
                .when(enabled, |d| d.shadow_sm()),
        )
        .when(enabled, |d| {
            d.cursor_pointer().on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.press_slider(tool, ev.position.x, window);
                    cx.notify();
                }),
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_actions_fit_portrait_displays_and_stay_in_order() {
        for groups in [CAPTURE_TOOLBAR, CAPTURE_FOR_EDITOR_TOOLBAR] {
            for width in [320., 540., 640., 768., 1280.] {
                let (w, h) = toolbar_size(groups, width);
                assert!(w <= width);
                let items = toolbar_items_for(groups, bluesnap_core::Rect::new(0., 0., w, h), true);
                let grip = toolbar_grip_rect(groups, bluesnap_core::Rect::new(0., 0., w, h), true).unwrap();
                assert!(grip.0 >= PAD && grip.1 >= PAD && grip.0 + grip.2 <= w - PAD && grip.1 + grip.3 <= h - PAD);
                assert_eq!(items.len(), groups.iter().map(|g| g.len()).sum::<usize>());
                for (_, (x, y, bw, bh)) in &items {
                    assert!(*x >= PAD && *y >= PAD && x + bw <= w - PAD && y + bh <= h - PAD);
                    let overlaps_grip = *x < grip.0 + grip.2 && x + bw > grip.0 && *y < grip.1 + grip.3 && y + bh > grip.1;
                    assert!(!overlaps_grip, "button ({x},{y},{bw},{bh}) overlaps grip {grip:?}");
                }
                for ((name, (_, y, _, _)), expected) in items.iter().rev().zip(["Done", "Cancel", "Save"]) {
                    assert_eq!(name, expected);
                    assert_eq!(*y, h - BUTTON - BORDER - PAD);
                }
            }
        }
        // Single-row capture toolbar keeps the same 42px height as non-draggable panels so it fits over a taskbar.
        let (w, h) = toolbar_size(CAPTURE_TOOLBAR, 1280.);
        assert_eq!(h, 42.0);
        assert_eq!(w, panel_size(CAPTURE_TOOLBAR, 0.).0 + GRIP + GAP);
    }

    #[test]
    fn panel_size_counts_buttons_separators_and_gaps() {
        let frame = 2.0 * (BORDER + PAD);
        // CAPTURE_TOOLBAR: 9 tools | Undo, Redo | Record, Scrolling, ToText, AddToEditor, Save, Cancel, Done = 18 buttons, 2 separators, 19 gaps.
        assert_eq!(panel_size(CAPTURE_TOOLBAR, 0.0), (frame + 18.0 * BUTTON + 2.0 * SEP + 19.0 * GAP, 42.0));
        // CAPTURE_FOR_EDITOR_TOOLBAR hides Record and AddToEditor.
        assert_eq!(panel_size(CAPTURE_TOOLBAR, 0.0).0 - panel_size(CAPTURE_FOR_EDITOR_TOOLBAR, 0.0).0, 2.0 * (BUTTON + GAP));
        // EDITOR_TOOLBAR starts with AddImage and includes Background (editor-only).
        assert_eq!(EDITOR_TOOLBAR[0][0], Action::AddImage);
        assert!(EDITOR_TOOLBAR.iter().flat_map(|g| g.iter()).any(|&a| a == Action::Background));
        assert!(!CAPTURE_TOOLBAR.iter().flat_map(|g| g.iter()).any(|&a| a == Action::Background));
        assert!(!CAPTURE_FOR_EDITOR_TOOLBAR.iter().flat_map(|g| g.iter()).any(|&a| a == Action::Background));
        assert_eq!(panel_size(SCROLLING_BAR, 200.0).0, frame + 4.0 * BUTTON + SEP + 200.0 + 5.0 * GAP);
        assert_eq!(panel_size(SCROLLING_FOR_EDITOR_BAR, 200.0).0, frame + 3.0 * BUTTON + SEP + 200.0 + 4.0 * GAP);
    }

    #[test]
    fn control_positions_fill_their_panels() {
        let check = |slots: Vec<Slot>, height: f32| {
            let (w, h) = row_size(&slots, height);
            let items = row_items(&slots, height, (10.0, 20.0));
            let last = items.last().unwrap().1;
            assert_eq!(last.0 + last.2 + BORDER + PAD, 10.0 + w);
            assert_eq!(last.1 + last.3 + BORDER + PAD, 20.0 + h);
        };
        for tool in Tool::ALL {
            check(style_slots(tool), STYLE_BUTTON);
            check(style_slots_ex(tool, true), STYLE_BUTTON);
        }
        check(image_bar_slots(), STYLE_BUTTON);
        for ms in [
            MultiStyle::empty(),
            MultiStyle { size: Some(None), color: Some(None), ..MultiStyle::empty() },
            MultiStyle { size: Some(None), color: Some(None), text_style: Some(None), ..MultiStyle::empty() },
            MultiStyle { size: Some(None), color: Some(None), arrow_style: Some(None), ..MultiStyle::empty() },
            MultiStyle {
                size: Some(None),
                color: Some(None),
                counter_format: Some(CounterFormat::Decimal),
                ..MultiStyle::empty()
            },
            MultiStyle { size: Some(None), redact: Some((None, 0.5, true)), ..MultiStyle::empty() },
            MultiStyle { spotlight_opacity: Some(0.65), ..MultiStyle::empty() },
        ] {
            for max_w in [716.0, 1200.0] {
                let (w, h) = selection_bar_size(ms, max_w);
                assert!(w <= max_w, "{ms:?} exceeded {max_w}: {w}");
                let items = selection_bar_items(ms, bluesnap_core::Rect::new(10.0, 20.0, w, h));
                for (_, (x, y, iw, ih)) in &items {
                    assert!(*x >= 10.0 + PAD && *y >= 20.0 + PAD);
                    assert!(x + iw <= 10.0 + w - PAD + 0.01 && y + ih <= 20.0 + h - PAD + 0.01);
                }
            }
        }
        check(toolbar_slots(CAPTURE_TOOLBAR, 0.0), BUTTON);
        check(toolbar_slots(EDITOR_TOOLBAR, 0.0), BUTTON);
        check(toolbar_slots(SCROLLING_BAR, 200.0), BUTTON);
    }

    #[test]
    fn style_bar_sizes_follow_the_tool() {
        let frame = 2.0 * (BORDER + PAD);
        assert_eq!(style_bar_size(Tool::Rect).0, frame + 9.0 * STYLE_BUTTON + SEP + 9.0 * GAP);
        assert_eq!(style_bar_size(Tool::Counter).0, frame + 13.0 * STYLE_BUTTON + 2.0 * SEP + 14.0 * GAP);
        let redact = frame + 8.0 * STYLE_BUTTON + 3.0 * SEP + SLIDER + 11.0 * GAP;
        assert_eq!(style_bar_size(Tool::Redact), (redact + SEP + AUTO + 2.0 * GAP, frame + STYLE_BUTTON));
    }

    #[test]
    fn slider_maps_its_track_to_strength() {
        let (lo, hi) = slider_ends_for(Tool::Redact, 100.0);
        assert!(lo > 100.0 + 5.0 * STYLE_BUTTON && hi < 100.0 + style_bar_size(Tool::Redact).0);
        assert_eq!(hi - lo, SLIDER - 2.0 * SLIDER_INSET);
        assert_eq!(slider_value_for(Tool::Redact, 100.0, lo), 0.0);
        assert_eq!(slider_value_for(Tool::Redact, 100.0, (lo + hi) / 2.0), 0.5);
        assert_eq!(slider_value_for(Tool::Redact, 100.0, lo - 50.0), 0.0);
        assert_eq!(slider_value_for(Tool::Redact, 100.0, hi + 50.0), 1.0);
        let (slo, shi) = slider_ends_for(Tool::Spotlight, 100.0);
        assert_eq!(shi - slo, SLIDER - 2.0 * SLIDER_INSET);
        assert_eq!(slider_value_for(Tool::Spotlight, 100.0, (slo + shi) / 2.0), 0.5);
    }

    #[test]
    fn background_menu_dimensions_fit_palette_grid_and_controls() {
        let (w, h) = background_menu_size();
        assert_eq!(w, 194.0);
        assert_eq!(h, 135.0);
    }

    #[test]
    fn parse_bg_hex_handles_shorthand_full_transparent_and_live_rules() {
        assert_eq!(parse_bg_hex("#13151B"), Some(Color::rgb(0x13151B)));
        assert_eq!(parse_bg_hex("1677ff"), Some(Color::rgb(0x1677FF)));
        assert_eq!(parse_bg_hex(" 0x0fA "), Some(Color::rgb(0x00FFAA)));
        assert_eq!(parse_bg_hex("#fff"), Some(Color::rgb(0xFFFFFF)));
        assert_eq!(parse_bg_hex("Transparent"), Some(Color::TRANSPARENT));
        assert_eq!(parse_bg_hex("#00000000"), Some(Color::TRANSPARENT));
        assert_eq!(parse_bg_hex("#1677FFFF"), Some(Color::rgb(0x1677FF)));
        assert_eq!(parse_bg_hex("#1677FF80"), None);
        assert_eq!(parse_bg_hex("#12"), None);
        assert_eq!(parse_bg_hex("#zzzzzz"), None);

        // Live parsing waits for full 6-digit hex (or "transparent") so 3-digit prefixes don't flash.
        assert_eq!(parse_bg_hex_live("#131"), None);
        assert_eq!(parse_bg_hex_live("#13151B"), Some(Color::rgb(0x13151B)));
        assert_eq!(parse_bg_hex_live("transparent"), Some(Color::TRANSPARENT));
    }

    #[test]
    fn action_labels_match_toolbar_mode_and_platform() {
        assert_eq!(Action::Cancel.label_for(ToolbarMode::Capture), "Cancel (Esc)");
        assert_eq!(Action::Cancel.label_for(ToolbarMode::Editor), "Close");
        assert_eq!(Action::Done.label_for(ToolbarMode::Capture), "Copy (Enter)");
        assert_eq!(Action::Done.label_for(ToolbarMode::CaptureForEditor), "Add to editor (Enter)");
        assert_eq!(Action::Done.label_for(ToolbarMode::Editor), "Copy and close");
        let expected_mod = if cfg!(target_os = "macos") { "⌘" } else { "Ctrl+" };
        assert!(Action::OpenFile.label_for(ToolbarMode::Editor).contains(expected_mod));
        assert!(Action::Undo.label_for(ToolbarMode::Editor).contains(expected_mod));
        assert!(Action::Redo.label_for(ToolbarMode::Editor).contains(expected_mod));
        assert!(Action::Save.label_for(ToolbarMode::Editor).contains(expected_mod));
    }
}
