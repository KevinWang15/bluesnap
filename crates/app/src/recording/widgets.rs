//! Shared controls for recording setup, the corner preview and Trim & Edit.
use gpui::prelude::*;
use gpui::{Context, Div, FontWeight, Stateful, Window, div, px, rgb, svg, white};

use crate::theme::{BLUE, LINK, SOFT};

pub(super) fn icon(path: &'static str, size: f32, color: u32) -> impl IntoElement {
    svg().path(path).size(px(size)).flex_none().text_color(rgb(color))
}

pub(super) fn action(label: &'static str, primary: bool) -> Stateful<Div> {
    div()
        .id(label)
        .h(px(34.))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .gap(px(7.))
        .rounded(px(7.))
        .px(px(14.))
        .whitespace_nowrap()
        .font_weight(FontWeight::MEDIUM)
        .cursor_pointer()
        .when(primary, |b| b.bg(rgb(BLUE)).text_color(white()).hover(|s| s.bg(rgb(LINK))))
        .when(!primary, |b| b.bg(rgb(SOFT)).hover(|s| s.bg(rgb(0xe4eaf2))))
}

pub(super) fn row(title: &'static str) -> Div {
    div()
        .w_full()
        .flex()
        .flex_none()
        .items_center()
        .justify_between()
        .min_h(px(32.))
        .gap(px(9.))
        .child(div().whitespace_nowrap().text_color(rgb(0x3b4657)).child(title))
}

pub(super) fn segments() -> Div {
    div().flex().items_center().justify_end().p(px(2.)).rounded(px(8.)).bg(rgb(SOFT))
}

pub(super) fn segment(title: &'static str, i: usize, selected: bool) -> Stateful<Div> {
    div()
        .id((title, i))
        .flex()
        .items_center()
        .justify_center()
        .h(px(26.))
        .min_w(px(36.))
        .px(px(8.))
        .rounded(px(6.))
        .whitespace_nowrap()
        .cursor_pointer()
        .text_size(px(12.))
        .font_weight(FontWeight::MEDIUM)
        .when(selected, |b| b.bg(white()).text_color(rgb(LINK)).shadow_sm())
        .when(!selected, |b| b.text_color(rgb(0x465469)).hover(|s| s.bg(rgb(0xe1e8f2))))
}

pub(super) fn choices<V: 'static, T: Copy + PartialEq + 'static>(
    title: &'static str,
    value: T,
    items: &[(T, &'static str)],
    cx: &Context<V>,
    select: impl Fn(&mut V, T, &mut Window, &mut Context<V>) + Copy + 'static,
) -> Div {
    let mut buttons = segments();
    for (i, &(v, caption)) in items.iter().enumerate() {
        buttons = buttons.child(segment(title, i, value == v).child(caption).on_click(cx.listener(
            move |view, _, window, cx| {
                if v != value {
                    select(view, v, window, cx);
                }
            },
        )));
    }
    row(title).child(buttons)
}
