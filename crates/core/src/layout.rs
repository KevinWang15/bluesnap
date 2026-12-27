//! Placement of the floating UI (toolbar, style bar, size label) around the selection.
//! All values are in the same units as the inputs, so callers may use logical pixels.

use crate::geom::{Point, Rect};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PanelLayout {
    pub toolbar: Rect,
    pub style_bar: Option<Rect>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum VerticalZone {
    OutsideBelow,
    OutsideAbove,
    Inside,
}

/// Places an optional `style_bar` beside `toolbar` without moving `toolbar`.
///
/// When `toolbar` sits outside `sel` (below or above), prefers the far vertical
/// side first, then horizontally beside `toolbar` on the same outside strip so
/// neither bar covers `sel`, and only falls back to the opposite vertical side
/// when the screen is too narrow to fit both side by side. When `toolbar` is
/// inside `sel` or freely dragged (`placement == None`), prefers below then
/// above, then horizontally beside.
pub fn place_style_bar(
    toolbar: Rect,
    sel_below_or_above: Option<(Rect, bool)>,
    screen: Rect,
    (sw, sh): (f32, f32),
    gap: f32,
) -> Rect {
    let placement = sel_below_or_above.map(|(sel, below)| {
        (sel, if below { VerticalZone::OutsideBelow } else { VerticalZone::OutsideAbove })
    });
    place_style_bar_in_zone(toolbar, placement, screen, (sw, sh), gap)
}

fn place_style_bar_in_zone(
    toolbar: Rect,
    placement: Option<(Rect, VerticalZone)>,
    screen: Rect,
    (sw, sh): (f32, f32),
    gap: f32,
) -> Rect {
    let sx = toolbar.x.min(screen.right() - sw).max(screen.x);
    let below_y = toolbar.bottom() + gap;
    let above_y = toolbar.y - gap - sh;
    let below_fits = below_y + sh <= screen.bottom();
    let above_fits = above_y >= screen.y;

    let beside = |guard: Option<(Rect, VerticalZone)>| -> Option<Rect> {
        let mut sy = toolbar.y + (toolbar.h - sh) / 2.0;
        if let Some((sel, zone)) = guard {
            match zone {
                VerticalZone::OutsideBelow => sy = sy.max(sel.bottom()),
                VerticalZone::OutsideAbove => sy = sy.min(sel.y - sh),
                VerticalZone::Inside => {}
            }
        }
        sy = sy.clamp(screen.y, (screen.bottom() - sh).max(screen.y));
        if let Some((sel, zone)) = guard {
            let clear = match zone {
                VerticalZone::OutsideBelow => sy >= sel.bottom(),
                VerticalZone::OutsideAbove => sy + sh <= sel.y,
                VerticalZone::Inside => true,
            };
            if !clear {
                return None;
            }
        }
        let left_x = toolbar.x - gap - sw;
        if left_x >= screen.x {
            return Some(Rect::new(left_x, sy, sw, sh));
        }
        let right_x = toolbar.right() + gap;
        if right_x + sw <= screen.right() {
            return Some(Rect::new(right_x, sy, sw, sh));
        }
        None
    };

    match placement {
        Some((sel, VerticalZone::OutsideBelow)) => {
            if below_fits {
                Rect::new(sx, below_y, sw, sh)
            } else if above_fits && above_y >= sel.bottom() {
                Rect::new(sx, above_y, sw, sh)
            } else if let Some(r) = beside(Some((sel, VerticalZone::OutsideBelow))) {
                r
            } else if above_fits {
                Rect::new(sx, above_y, sw, sh)
            } else {
                Rect::new(sx, below_y.clamp(screen.y, (screen.bottom() - sh).max(screen.y)), sw, sh)
            }
        }
        Some((sel, VerticalZone::OutsideAbove)) => {
            if above_fits {
                Rect::new(sx, above_y, sw, sh)
            } else if below_fits && below_y + sh <= sel.y {
                Rect::new(sx, below_y, sw, sh)
            } else if let Some(r) = beside(Some((sel, VerticalZone::OutsideAbove))) {
                r
            } else if below_fits {
                Rect::new(sx, below_y, sw, sh)
            } else {
                Rect::new(sx, above_y.clamp(screen.y, (screen.bottom() - sh).max(screen.y)), sw, sh)
            }
        }
        Some((_, VerticalZone::Inside)) => {
            if above_fits {
                Rect::new(sx, above_y, sw, sh)
            } else if below_fits {
                Rect::new(sx, below_y, sw, sh)
            } else if let Some(r) = beside(None) {
                r
            } else {
                Rect::new(sx, above_y.clamp(screen.y, (screen.bottom() - sh).max(screen.y)), sw, sh)
            }
        }
        None => {
            if below_fits {
                Rect::new(sx, below_y, sw, sh)
            } else if above_fits {
                Rect::new(sx, above_y, sw, sh)
            } else if let Some(r) = beside(None) {
                r
            } else {
                Rect::new(sx, below_y.clamp(screen.y, (screen.bottom() - sh).max(screen.y)), sw, sh)
            }
        }
    }
}

/// Puts the toolbar outside the selection (below its bottom border first, then
/// above its top border) whenever it fits on `screen`, so the floating bar does
/// not cover the selected content. Falls back to inside its bottom edge only
/// when neither outside edge has room for the toolbar within `screen`.
///
/// Room is set aside for a style bar `reserve` tall (the tallest one any tool
/// shows) when choosing stacked outside sides, so picking a tool never makes
/// the toolbar jump. When neither outside edge can stack both bars vertically,
/// the toolbar still stays outside the selection and any active style bar sits
/// horizontally beside it on the same outside strip if there is room.
pub fn place_panels(
    sel: Rect,
    screen: Rect,
    toolbar: (f32, f32),
    style_bar: Option<(f32, f32)>,
    reserve: f32,
    gap: f32,
) -> PanelLayout {
    let (tw, th) = toolbar;
    let reserved = style_bar.map_or(reserve, |(_, h)| h.max(reserve));
    let extra = if reserved > 0.0 { reserved + gap } else { 0.0 };
    let x = (sel.right() - tw).min(screen.right() - tw).max(screen.x);

    let below_gap = sel.bottom() + gap;
    let above_gap = sel.y - gap - th;
    let space_below = screen.bottom() - sel.bottom();
    let space_above = sel.y - screen.y;

    let (tx, ty, zone) = if below_gap + th + extra <= screen.bottom() {
        // Both toolbar and reserved style bar fit stacked below the selection.
        (x, below_gap, VerticalZone::OutsideBelow)
    } else if above_gap - extra >= screen.y {
        // Both toolbar and reserved style bar fit stacked above the selection.
        (x, above_gap, VerticalZone::OutsideAbove)
    } else if below_gap + th <= screen.bottom() {
        // Toolbar fits outside below with full gap.
        (x, below_gap, VerticalZone::OutsideBelow)
    } else if above_gap >= screen.y {
        // Toolbar fits outside above with full gap.
        (x, above_gap, VerticalZone::OutsideAbove)
    } else if space_below >= th && (space_above < th || space_below >= space_above) {
        // Toolbar fits snugly outside below (e.g. over a taskbar), without overlapping `sel`.
        (x, (screen.bottom() - th).max(sel.bottom()), VerticalZone::OutsideBelow)
    } else if space_above >= th {
        // Toolbar fits snugly outside above (e.g. over a menu bar), without overlapping `sel`.
        (x, (sel.y - gap - th).max(screen.y), VerticalZone::OutsideAbove)
    } else {
        // Neither outside edge fits the toolbar within `screen`: tuck it into
        // the bottom-right corner of `sel` with equal horizontal and vertical
        // padding (`gap`), and let any style bar stack cleanly above it.
        let inset_x = gap.min(((screen.w - tw) / 2.0).max(0.0));
        let inset_y = gap.min(((screen.h - th) / 2.0).max(0.0));
        let tx = (sel.right() - gap - tw).min(screen.right() - inset_x - tw).max(screen.x + inset_x);
        let ty = (sel.bottom() - gap - th).min(screen.bottom() - inset_y - th).max(screen.y + inset_y);
        (tx, ty, VerticalZone::Inside)
    };

    let toolbar = Rect::new(tx, ty, tw, th);
    let style_bar = style_bar.map(|style| place_style_bar_in_zone(toolbar, Some((sel, zone)), screen, style, gap));
    PanelLayout { toolbar, style_bar }
}

/// Positions a user-dragged floating toolbar (clamped within `screen`) and
/// attaches any active `style_bar` without moving `toolbar`. When `sel` is
/// provided and the dragged toolbar stays outside `sel` (below or above it),
/// the style bar also tries to stay outside `sel` rather than flipping into it.
pub fn place_panels_at(
    origin: Point,
    sel: Option<Rect>,
    screen: Rect,
    toolbar: (f32, f32),
    style_bar: Option<(f32, f32)>,
    gap: f32,
) -> PanelLayout {
    let (tw, th) = toolbar;
    let x = origin.x.clamp(screen.x, (screen.right() - tw).max(screen.x));
    let y = origin.y.clamp(screen.y, (screen.bottom() - th).max(screen.y));
    let toolbar = Rect::new(x, y, tw, th);
    let placement = sel.and_then(|sel| {
        if toolbar.y >= sel.bottom() {
            Some((sel, VerticalZone::OutsideBelow))
        } else if toolbar.bottom() <= sel.y {
            Some((sel, VerticalZone::OutsideAbove))
        } else {
            None
        }
    });
    let style_bar = style_bar.map(|style| place_style_bar_in_zone(toolbar, placement, screen, style, gap));
    PanelLayout { toolbar, style_bar }
}

/// Top-left corner of the loupe (a tooltip of `size` beside the cursor):
/// below and right of it, each axis flipping to the other side when there's
/// no room on `screen`, then kept on screen.
pub fn place_loupe(cursor: Point, size: (f32, f32), screen: Rect, gap: f32) -> Point {
    let (w, h) = size;
    let x = if cursor.x + gap + w <= screen.right() { cursor.x + gap } else { cursor.x - gap - w };
    let y = if cursor.y + gap + h <= screen.bottom() { cursor.y + gap } else { cursor.y - gap - h };
    Point::new(x.min(screen.right() - w).max(screen.x), y.min(screen.bottom() - h).max(screen.y))
}

/// Align the size label above the selection, or inset it equally from both
/// edges when the screen edge or the toolbar gets in the way.
pub fn place_size_label(sel: Rect, screen: Rect, size: (f32, f32), panels: Option<PanelLayout>, gap: f32) -> Point {
    let (w, h) = size;
    let left = screen.x + gap;
    let top = screen.y + gap;
    let right = screen.right() - gap - w;
    let bottom = screen.bottom() - gap - h;
    let x = sel.x.clamp(left, right.max(left));
    let y = sel.y.clamp(top, bottom.max(top));
    let bars = panels.map(|p| p.style_bar.map_or(p.toolbar, |style| p.toolbar.union(&style)));
    let fits = |p: &Point| {
        p.x >= left
            && p.x <= right
            && p.y >= top
            && p.y <= bottom
            && bars.is_none_or(|bar| bar.intersect(&Rect::new(p.x, p.y, w, h)).is_none())
    };

    // A narrow or shallow strip needs the label outside the resize handles.
    let room_inside = sel.w >= w + 2.0 * gap && sel.h >= h + 2.0 * gap;
    [
        Some(Point::new(x, sel.y - gap - h)),
        room_inside.then(|| Point::new(sel.x.max(screen.x) + gap, sel.y.max(screen.y) + gap)),
        Some(Point::new(sel.right() + gap, y)),
        Some(Point::new(sel.x - gap - w, y)),
        Some(Point::new(x, sel.bottom() + gap)),
        bars.map(|bar| Point::new(x, bar.bottom() + gap)),
        bars.map(|bar| Point::new(x, bar.y - gap - h)),
    ]
    .into_iter()
    .flatten()
    .find(fits)
    .unwrap_or(Point::new(x, y))
}

/// Top-left corner for an in-capture toast of `size` centered over `sel`.
/// Prefers inside the top edge of `sel` (`inset` below `sel.y`). When that
/// would clip off `screen` or overlap any floating `panels` (toolbar / style bar),
/// tries above `sel` / above the panels, then below `sel` / below the panels,
/// and finally clamps within `screen`.
pub fn place_toast(
    sel: Rect,
    screen: Rect,
    size: (f32, f32),
    panels: &[Rect],
    inset: f32,
    gap: f32,
    margin: f32,
) -> Point {
    let (w, h) = size;
    let x = (sel.center().x - w / 2.0).clamp(screen.x + margin, (screen.right() - w - margin).max(screen.x + margin));
    let fits = |y: f32| y >= screen.y + margin && y + h <= screen.bottom() - margin;
    let clear = |y: f32| {
        let r = Rect::new(x, y, w, h);
        panels.iter().all(|p| r.intersect(p).is_none())
    };

    let inside = sel.y + inset;
    let mut candidates = [Some(inside), Some(sel.y - gap - h), None, Some(sel.bottom() + gap), None];
    if !panels.is_empty() {
        let min_y = panels.iter().map(|p| p.y).fold(f32::INFINITY, f32::min);
        let max_bottom = panels.iter().map(|p| p.bottom()).fold(f32::NEG_INFINITY, f32::max);
        candidates[2] = Some(min_y - gap - h);
        candidates[4] = Some(max_bottom + gap);
    }

    let y = candidates
        .into_iter()
        .flatten()
        .find(|&y| fits(y) && clear(y))
        .unwrap_or_else(|| inside.clamp(screen.y + margin, (screen.bottom() - h - margin).max(screen.y + margin)));
    Point::new(x, y)
}

/// Bounds for the live scrolling-capture preview beside `sel`: bottom-aligned with
/// `sel` on the right (or on the left when the right side lacks room), growing upward
/// past `sel.y` as the stitched `image` (`(width, height)`) gets taller. Once its top
/// reaches `margin` from the top of `screen`, its height stops growing and its width
/// shrinks proportionally so the whole stitched image continues to fit.
pub fn place_scrolling_preview(sel: Rect, screen: Rect, image: (u32, u32), gap: f32, margin: f32) -> Option<Rect> {
    let (img_w, img_h) = (image.0 as f32, image.1 as f32);
    if img_w <= 0.0 || img_h <= 0.0 {
        return None;
    }
    let max_h = sel.bottom() - (screen.y + margin);
    if max_h < 24.0 {
        return None;
    }

    let right_avail = screen.right() - margin - (sel.right() + gap);
    let left_avail = (sel.x - gap) - (screen.x + margin);
    let ideal_w = (sel.w * 0.42).clamp(140.0, 240.0);
    let (on_right, avail) = if right_avail >= ideal_w.min(140.0) || right_avail >= left_avail {
        (true, right_avail)
    } else {
        (false, left_avail)
    };
    if avail < 48.0 {
        return None;
    }

    let max_init_h = (sel.h * 0.6).min(max_h * 0.7);
    let aspect_cap_w = max_init_h * (sel.w / sel.h.max(1.0));
    let base_w = ideal_w.min(avail).min(aspect_cap_w).max(24.0_f32.min(avail));
    let scale = (base_w / img_w).min(max_h / img_h);
    let w = (img_w * scale).clamp(4.0, avail);
    let h = (img_h * scale).clamp(4.0, max_h);
    let x = if on_right { sel.right() + gap } else { sel.x - gap - w };
    let y = sel.bottom() - h;
    Some(Rect::new(x, y, w, h))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: Rect = Rect { x: 0.0, y: 0.0, w: 1000.0, h: 800.0 };

    #[test]
    fn size_label_has_equal_insets_near_the_top_and_in_full_screen() {
        let screen = Rect::new(0.0, 0.0, 2560.0, 1440.0);
        for sel in [screen, Rect::new(7.0, 11.0, 1201.0, 1363.0), Rect::new(444.0, 12.0, 768.0, 360.0)] {
            let pos = place_size_label(sel, screen, (81.0, 23.0), None, 8.0);
            assert_eq!(pos, Point::new(sel.x + 8.0, sel.y + 8.0));
        }
    }

    #[test]
    fn size_label_uses_measured_height_and_respects_editor_insets() {
        let screen = Rect::new(200.0, 60.0, 800.0, 740.0);
        let sel = Rect::new(280.0, 99.0, 350.0, 220.0);
        // There is just enough room for the shorter badge and two gaps.
        assert_eq!(place_size_label(sel, screen, (74.0, 23.0), None, 8.0), Point::new(280.0, 68.0));
        assert_eq!(place_size_label(sel, screen, (74.0, 24.0), None, 8.0), Point::new(288.0, 107.0));
    }

    #[test]
    fn size_label_sits_beside_thin_selections_and_flips_at_the_right_edge() {
        let at = |sel| place_size_label(sel, SCREEN, (61.0, 23.0), None, 8.0);
        assert_eq!(at(Rect::new(100.0, 12.0, 48.0, 270.0)), Point::new(156.0, 12.0));
        assert_eq!(at(Rect::new(950.0, 7.0, 46.0, 224.0)), Point::new(881.0, 8.0));
        assert_eq!(at(Rect::new(120.0, 8.0, 618.0, 20.0)), Point::new(746.0, 8.0));
    }

    #[test]
    fn size_label_stays_clear_of_the_toolbar_when_it_flips_above() {
        let sel = Rect::new(450.0, 580.0, 400.0, 210.0);
        let panels = place_panels(sel, SCREEN, (640.0, 42.0), None, 36.0, 8.0);
        let pos = place_size_label(sel, SCREEN, (67.0, 23.0), Some(panels), 8.0);
        assert_eq!(pos, Point::new(458.0, 588.0));
    }

    #[test]
    fn size_label_clears_both_bars_for_a_tiny_selection() {
        let sel = Rect::new(340.0, 11.0, 9.0, 10.0);
        let panels = place_panels(sel, SCREEN, (640.0, 42.0), Some((500.0, 36.0)), 36.0, 8.0);
        let pos = place_size_label(sel, SCREEN, (47.0, 23.0), Some(panels), 8.0);
        assert_eq!(pos.y, panels.style_bar.unwrap().bottom() + 8.0);
    }

    #[test]
    fn loupe_flips_to_whichever_sides_have_room() {
        let size = (150.0, 220.0);
        let at = |x, y| place_loupe(Point::new(x, y), size, SCREEN, 20.0);
        assert_eq!(at(100.0, 100.0), Point::new(120.0, 120.0)); // below right
        assert_eq!(at(950.0, 100.0), Point::new(780.0, 120.0)); // below left
        assert_eq!(at(100.0, 700.0), Point::new(120.0, 460.0)); // above right
        assert_eq!(at(950.0, 700.0), Point::new(780.0, 460.0)); // above left
        // Too big for either side: kept on screen.
        assert_eq!(place_loupe(Point::new(10.0, 10.0), (990.0, 790.0), SCREEN, 20.0), Point::new(0.0, 0.0));
    }

    #[test]
    fn toolbar_goes_below_when_room() {
        let l = place_panels(Rect::new(100.0, 100.0, 500.0, 300.0), SCREEN, (300.0, 40.0), Some((200.0, 30.0)), 0.0, 8.0);
        assert_eq!(l.toolbar, Rect::new(300.0, 408.0, 300.0, 40.0));
        assert_eq!(l.style_bar, Some(Rect::new(300.0, 456.0, 200.0, 30.0)));
    }

    #[test]
    fn toolbar_flips_above_then_inside() {
        let l = place_panels(Rect::new(100.0, 300.0, 500.0, 480.0), SCREEN, (300.0, 40.0), None, 0.0, 8.0);
        assert_eq!(l.toolbar.y, 252.0);
        let full = place_panels(SCREEN, SCREEN, (300.0, 40.0), None, 0.0, 8.0);
        assert_eq!(full.toolbar.y, 752.0);
        assert_eq!(full.toolbar.x, 692.0);
    }

    #[test]
    fn showing_the_style_bar_never_moves_the_toolbar() {
        let (toolbar, style, gap) = ((300.0, 40.0), (200.0, 30.0), 8.0);
        // Selection bottoms that leave room below for the toolbar alone but not
        // both bars, both bars, or neither; and the same near the top edge.
        let cases = [
            Rect::new(100.0, 300.0, 500.0, 420.0), // 72 px below: toolbar fits, toolbar + style bar don't
            Rect::new(100.0, 300.0, 500.0, 300.0), // plenty below
            Rect::new(100.0, 30.0, 500.0, 750.0),  // no room above or below: inside
            Rect::new(100.0, 60.0, 500.0, 715.0),  // 52 px above: toolbar fits, both don't
        ];
        for sel in cases {
            let hidden = place_panels(sel, SCREEN, toolbar, None, style.1, gap);
            let shown = place_panels(sel, SCREEN, toolbar, Some(style), style.1, gap);
            assert_eq!(hidden.toolbar, shown.toolbar, "{sel:?}");
            // The style bar fits on screen and doesn't cover the toolbar.
            let s = shown.style_bar.unwrap();
            assert!(s.y >= SCREEN.y && s.bottom() <= SCREEN.bottom(), "{sel:?}: {s:?}");
            assert!(s.x >= SCREEN.x && s.right() <= SCREEN.right(), "{sel:?}: {s:?}");
            assert!(s.intersect(&shown.toolbar).is_none(), "{sel:?}: {s:?} vs {:?}", shown.toolbar);
        }
        // The first case is the reported one: everything goes above, even before a tool is picked.
        let l = place_panels(cases[0], SCREEN, toolbar, None, style.1, gap);
        assert_eq!(l.toolbar.y, 300.0 - gap - 40.0);
        // The fourth case (60 px above, 25 px below) keeps both toolbar and style bar outside above `sel`.
        let top_only = place_panels(cases[3], SCREEN, toolbar, Some(style), style.1, gap);
        assert_eq!(top_only.toolbar.bottom(), 60.0 - gap);
        assert!(top_only.toolbar.intersect(&cases[3]).is_none());
        assert!(top_only.style_bar.unwrap().intersect(&cases[3]).is_none());
    }

    #[test]
    fn toolbar_stays_outside_on_maximized_windows_and_tall_selections() {
        let screen = Rect::new(0.0, 0.0, 1280.0, 720.0);
        let toolbar = (656.0, 42.0);
        let redact_style = (460.0, 34.0);
        let reserve = 34.0;
        let gap = 8.0;

        // Windows 11 maximized window: 0 px above, 48 px taskbar below (snug outside below).
        let win_max = Rect::new(0.0, 0.0, 1280.0, 672.0);
        let hidden = place_panels(win_max, screen, toolbar, None, reserve, gap);
        let shown = place_panels(win_max, screen, toolbar, Some(redact_style), reserve, gap);
        assert_eq!(hidden.toolbar, shown.toolbar);
        assert!(shown.toolbar.y >= win_max.bottom(), "toolbar should sit below selection: {:?}", shown.toolbar);
        assert!(shown.toolbar.bottom() <= screen.bottom());
        let style = shown.style_bar.unwrap();
        assert!(style.y >= win_max.bottom(), "style bar should also stay outside selection: {style:?}");
        assert!(style.intersect(&shown.toolbar).is_none());
        assert!(style.x >= screen.x && style.right() <= screen.right());

        // macOS maximized window: 32 px menu bar above, 68 px Dock below (full-gap outside below).
        let mac_max = Rect::new(0.0, 32.0, 1280.0, 620.0);
        let mac = place_panels(mac_max, screen, toolbar, Some(redact_style), reserve, gap);
        assert_eq!(mac.toolbar.y, mac_max.bottom() + gap);
        assert!(mac.toolbar.intersect(&mac_max).is_none());
        let style = mac.style_bar.unwrap();
        assert!(style.intersect(&mac_max).is_none());
        assert!(style.intersect(&mac.toolbar).is_none());

        // Tall selection touching the bottom with 52 px free above -> sits outside above.
        let near_bottom = Rect::new(80.0, 52.0, 1120.0, 668.0);
        let top = place_panels(near_bottom, screen, toolbar, Some(redact_style), reserve, gap);
        assert_eq!(top.toolbar.bottom(), near_bottom.y - gap);
        assert!(top.toolbar.intersect(&near_bottom).is_none());
        let style = top.style_bar.unwrap();
        assert!(style.intersect(&near_bottom).is_none());
        assert!(style.intersect(&top.toolbar).is_none());

        // Snug outside above (45 px above, 0 px below) -> sits at screen.y, clear of selection.
        let snug_top = Rect::new(80.0, 45.0, 1120.0, 675.0);
        let snug = place_panels(snug_top, screen, toolbar, Some(redact_style), reserve, gap);
        assert_eq!(snug.toolbar.y, 0.0);
        assert!(snug.toolbar.bottom() <= snug_top.y);

        // Full-height selection (0 px above, 0 px below) -> falls back inside bottom-right
        // with equal horizontal and vertical padding (`gap`) from the edges, and style bar above it.
        let full_hidden = place_panels(screen, screen, toolbar, None, reserve, gap);
        let full = place_panels(screen, screen, toolbar, Some(redact_style), reserve, gap);
        assert_eq!(full_hidden.toolbar, full.toolbar);
        assert_eq!(screen.right() - full.toolbar.right(), gap);
        assert_eq!(screen.bottom() - full.toolbar.bottom(), gap);
        let style = full.style_bar.unwrap();
        assert_eq!(style.bottom(), full.toolbar.y - gap);
        assert_eq!(style.x, full.toolbar.x);
        assert!(style.intersect(&full.toolbar).is_none());

        // Almost-fullscreen selection (12 px margins on all sides) -> equal `gap` inset from
        // the selection's right and bottom edges, with style bar stacking cleanly above it.
        let almost = Rect::new(12.0, 12.0, 1256.0, 696.0);
        let almost_layout = place_panels(almost, screen, toolbar, Some(redact_style), reserve, gap);
        assert_eq!(almost.right() - almost_layout.toolbar.right(), gap);
        assert_eq!(almost.bottom() - almost_layout.toolbar.bottom(), gap);
        let almost_style = almost_layout.style_bar.unwrap();
        assert_eq!(almost_style.bottom(), almost_layout.toolbar.y - gap);

        // Narrow screen where toolbar fits snugly below (48 px) but toolbar + style bar
        // are too wide to sit side by side: toolbar stays outside below and style bar
        // falls back cleanly above the toolbar without overlapping it.
        let narrow_screen = Rect::new(0.0, 0.0, 800.0, 720.0);
        let narrow_max = Rect::new(0.0, 0.0, 800.0, 672.0);
        let narrow = place_panels(narrow_max, narrow_screen, toolbar, Some(redact_style), reserve, gap);
        assert!(narrow.toolbar.y >= narrow_max.bottom());
        let ns = narrow.style_bar.unwrap();
        assert!(ns.x >= narrow_screen.x && ns.right() <= narrow_screen.right());
        assert!(ns.y >= narrow_screen.y && ns.bottom() <= narrow_screen.bottom());
        assert!(ns.intersect(&narrow.toolbar).is_none());
    }

    #[test]
    fn dragged_toolbar_clamps_to_screen_and_keeps_style_bar_visible() {
        let toolbar = (300.0, 42.0);
        let style = (220.0, 34.0);
        // Dragged past top-left clamps inside screen and places style bar below.
        let tl = place_panels_at(Point::new(-50.0, -20.0), None, SCREEN, toolbar, Some(style), 8.0);
        assert_eq!(tl.toolbar, Rect::new(0.0, 0.0, 300.0, 42.0));
        assert_eq!(tl.style_bar, Some(Rect::new(0.0, 50.0, 220.0, 34.0)));

        // Dragged to bottom-right clamps inside screen and flips style bar above.
        let br = place_panels_at(Point::new(900.0, 790.0), None, SCREEN, toolbar, Some(style), 8.0);
        assert_eq!(br.toolbar, Rect::new(700.0, 758.0, 300.0, 42.0));
        assert_eq!(br.style_bar, Some(Rect::new(700.0, 716.0, 220.0, 34.0)));

        // Nudging a toolbar horizontally while above the selection keeps the style bar
        // above it (outside the selection) instead of flipping into the selection.
        let sel = Rect::new(100.0, 300.0, 600.0, 460.0);
        let above = place_panels_at(Point::new(220.0, 250.0), Some(sel), SCREEN, toolbar, Some(style), 8.0);
        assert_eq!(above.style_bar, Some(Rect::new(220.0, 208.0, 220.0, 34.0)));
        assert!(above.style_bar.unwrap().intersect(&sel).is_none());

        // Nudging a snug taskbar toolbar horizontally keeps the style bar beside it outside `sel`.
        let win_max = Rect::new(0.0, 0.0, 1000.0, 752.0);
        let snug = place_panels_at(Point::new(600.0, 758.0), Some(win_max), SCREEN, toolbar, Some(style), 8.0);
        let ss = snug.style_bar.unwrap();
        assert!(ss.y >= win_max.bottom() && ss.intersect(&snug.toolbar).is_none());
    }

    #[test]
    fn scrolling_preview_grows_past_selection_then_shrinks_width_at_top_margin() {
        let screen = Rect::new(0.0, 0.0, 1200.0, 800.0);
        let sel = Rect::new(50.0, 200.0, 600.0, 400.0);

        // Initial frame: on the right, bottom-aligned with selection, shorter than selection.
        let p0 = place_scrolling_preview(sel, screen, (600, 400), 10.0, 10.0).unwrap();
        assert_eq!(p0.x, 660.0);
        assert_eq!(p0.bottom(), sel.bottom());
        assert_eq!(p0.w, 240.0);
        assert_eq!(p0.h, 160.0);

        // Taller than selection: grows above `sel.y` without changing width or bottom edge.
        let p1 = place_scrolling_preview(sel, screen, (600, 1200), 10.0, 10.0).unwrap();
        assert_eq!(p1.x, 660.0);
        assert_eq!(p1.bottom(), sel.bottom());
        assert_eq!(p1.w, 240.0);
        assert_eq!(p1.h, 480.0);
        assert!(p1.y < sel.y);

        // Reached 10px from top of screen (`max_h = 600 - 10 = 590`): height pins at 590
        // (`y == 10.0`) and width shrinks proportionally as height keeps doubling.
        let p2 = place_scrolling_preview(sel, screen, (600, 1770), 10.0, 10.0).unwrap();
        assert!((p2.y - 10.0).abs() < 1e-4);
        assert!((p2.bottom() - sel.bottom()).abs() < 1e-4);
        assert!((p2.h - 590.0).abs() < 1e-4);
        assert!((p2.w - 200.0).abs() < 1e-4);

        let p3 = place_scrolling_preview(sel, screen, (600, 3540), 10.0, 10.0).unwrap();
        assert!((p3.y - 10.0).abs() < 1e-4);
        assert!((p3.h - 590.0).abs() < 1e-4);
        assert!((p3.w - 100.0).abs() < 1e-4);
        assert_eq!(p3.x, 660.0);
    }

    #[test]
    fn scrolling_preview_prefers_right_flips_left_and_hides_when_full_width() {
        // Slightly right of center still chooses right when right side fits comfortably.
        let right_pref = place_scrolling_preview(Rect::new(400.0, 150.0, 430.0, 400.0), SCREEN, (430, 400), 10.0, 10.0).unwrap();
        assert_eq!(right_pref.x, 840.0);

        // Selection near right edge flips to left and keeps right edge anchored next to selection as it shrinks.
        let sel_right = Rect::new(450.0, 200.0, 500.0, 400.0);
        let left_initial = place_scrolling_preview(sel_right, SCREEN, (500, 400), 10.0, 10.0).unwrap();
        assert!((left_initial.right() - 440.0).abs() < 1e-4);
        assert_eq!(left_initial.bottom(), sel_right.bottom());

        let left_shrunk = place_scrolling_preview(sel_right, SCREEN, (500, 3000), 10.0, 10.0).unwrap();
        assert!((left_shrunk.right() - 440.0).abs() < 1e-4);
        assert!((left_shrunk.y - 10.0).abs() < 1e-4);
        assert!(left_shrunk.w < left_initial.w);

        // Full-width selection has room on neither side: never overlap the captured hole.
        assert_eq!(place_scrolling_preview(Rect::new(10.0, 100.0, 980.0, 500.0), SCREEN, (980, 500), 10.0, 10.0), None);
    }

    #[test]
    fn toast_stays_inside_tall_selection_and_dodges_panels_or_edges_on_short_ones() {
        let toast = (260.0, 44.0);
        // Normal tall selection: stays inside the top of the selection.
        let sel = Rect::new(200.0, 100.0, 500.0, 400.0);
        let tb = Rect::new(300.0, 508.0, 400.0, 42.0);
        let p = place_toast(sel, SCREEN, toast, &[tb], 12.0, 8.0, 8.0);
        assert_eq!(p.y, 112.0);

        // Short single-line selection in the middle: `inside` would overlap toolbar below -> flips above selection.
        let short = Rect::new(200.0, 400.0, 500.0, 30.0);
        let tb = Rect::new(300.0, 438.0, 400.0, 42.0);
        let p = place_toast(short, SCREEN, toast, &[tb], 12.0, 8.0, 8.0);
        assert_eq!(p.y, 400.0 - 8.0 - 44.0);
        assert!(Rect::new(p.x, p.y, toast.0, toast.1).intersect(&tb).is_none());

        // Short selection near the top edge: no room above -> flips below toolbar.
        let top = Rect::new(200.0, 6.0, 500.0, 28.0);
        let tb = Rect::new(300.0, 42.0, 400.0, 42.0);
        let p = place_toast(top, SCREEN, toast, &[tb], 12.0, 8.0, 8.0);
        assert_eq!(p.y, tb.bottom() + 8.0);
        assert!(Rect::new(p.x, p.y, toast.0, toast.1).intersect(&tb).is_none());

        // Short selection at the bottom edge with toolbar & style bar above: never clips off-screen and clears panels.
        let bottom = Rect::new(200.0, 772.0, 500.0, 28.0);
        let tb = Rect::new(300.0, 722.0, 400.0, 42.0);
        let sb = Rect::new(300.0, 680.0, 320.0, 34.0);
        let p = place_toast(bottom, SCREEN, toast, &[tb, sb], 12.0, 8.0, 8.0);
        assert_eq!(p.y, sb.y - 8.0 - 44.0);
        assert!(p.y >= 8.0 && p.y + toast.1 <= SCREEN.bottom() - 8.0);
        assert!(Rect::new(p.x, p.y, toast.0, toast.1).intersect(&tb).is_none());
        assert!(Rect::new(p.x, p.y, toast.0, toast.1).intersect(&sb).is_none());
    }
}
