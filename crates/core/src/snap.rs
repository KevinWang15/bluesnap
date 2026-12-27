//! Magnetic alignment snapping and live visual guide lines for the Composition Editor.
//!
//! Pure, UI-independent geometry operating in canvas pixel coordinates so the
//! core engine, unit tests, and GPUI renderer share identical snap behavior.

use crate::geom::{Handle, Point, Rect};

/// Orientation of a painted [`SnapGuide`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GuideAxis {
    /// Vertical line at `x = position`, spanning `y` in `span_start..=span_end`.
    Vertical,
    /// Horizontal line at `y = position`, spanning `x` in `span_start..=span_end`.
    Horizontal,
}

/// Visual category of a [`SnapGuide`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GuideKind {
    /// Aligned to a sibling element's edge.
    SiblingEdge,
    /// Aligned to a sibling element's center line.
    SiblingCenter,
    /// Spaced a uniform or equal gap away from sibling element(s).
    SiblingGap,
    /// Aligned to the canvas's center line.
    CanvasCenter,
    /// Aligned to the canvas border or inner backdrop padding margin.
    CanvasMargin,
}

/// A live alignment guide line emitted while moving or resizing in the Editor.
#[derive(Clone, Debug, PartialEq)]
pub struct SnapGuide {
    pub axis: GuideAxis,
    pub position: f32,
    pub span_start: f32,
    pub span_end: f32,
    pub kind: GuideKind,
    /// Optional spacing pill label (e.g. `"8px"` or `"24px"`).
    pub label: Option<String>,
}

/// Parameters controlling magnetic snapping in canvas pixel coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SnapContext {
    pub canvas: Rect,
    /// Inner backdrop padding margin in canvas pixels (`0.0` when plain).
    pub padding: f32,
    /// Magnetic pull distance in canvas pixels (typically `6.0 * ui_scale`).
    pub threshold: f32,
    /// Preferred sibling gap in canvas pixels (typically `8.0 * scale`).
    pub sibling_gap: f32,
    /// Content scale factor (`scale`) used to format logical pixel gap labels.
    pub label_scale: f32,
}

#[derive(Clone)]
struct AxisCandidate {
    delta: f32,
    dist: f32,
    priority: u8,
    guides: Vec<SnapGuide>,
}

fn push_candidate(
    out: &mut Vec<AxisCandidate>,
    delta: f32,
    threshold: f32,
    priority: u8,
    guides: Vec<SnapGuide>,
) {
    let dist = delta.abs();
    if dist <= threshold {
        out.push(AxisCandidate { delta, dist, priority, guides });
    }
}

fn select_best(candidates: Vec<AxisCandidate>) -> Option<(f32, Vec<SnapGuide>)> {
    let best = candidates.iter().min_by(|a, b| {
        a.dist.total_cmp(&b.dist).then_with(|| a.priority.cmp(&b.priority))
    })?;
    let best_delta = best.delta;
    let mut guides = Vec::new();
    for c in candidates {
        if (c.delta - best_delta).abs() < 0.5 {
            guides.extend(c.guides);
        }
    }
    Some((best_delta, guides))
}

fn format_gap(gap_px: f32, label_scale: f32) -> String {
    let scale = if label_scale > 0.0 && label_scale.is_finite() { label_scale } else { 1.0 };
    format!("{}px", (gap_px / scale).round().max(1.0) as i32)
}

fn kind_rank(kind: GuideKind) -> u8 {
    match kind {
        GuideKind::SiblingEdge | GuideKind::SiblingCenter => 0,
        GuideKind::CanvasCenter => 1,
        GuideKind::CanvasMargin => 2,
        GuideKind::SiblingGap => 3,
    }
}

fn dedup_guides(guides: Vec<SnapGuide>) -> Vec<SnapGuide> {
    let mut out: Vec<SnapGuide> = Vec::with_capacity(guides.len());
    for g in guides {
        if let Some(existing) = out.iter_mut().find(|e| {
            e.axis == g.axis
                && (e.position - g.position).abs() < 0.75
                && (e.kind == GuideKind::SiblingGap) == (g.kind == GuideKind::SiblingGap)
                && e.label == g.label
        }) {
            existing.span_start = existing.span_start.min(g.span_start);
            existing.span_end = existing.span_end.max(g.span_end);
            if kind_rank(g.kind) < kind_rank(existing.kind) {
                existing.kind = g.kind;
            }
        } else {
            out.push(g);
        }
    }
    out
}

fn overlap_1d(a0: f32, a1: f32, b0: f32, b1: f32, margin: f32) -> bool {
    a1 > b0 - margin && a0 < b1 + margin
}

/// Snaps a moving bounding rectangle against unselected sibling elements,
/// canvas center/edges/padding margins, and equal or preferred sibling gaps.
///
/// Returns `(snap_adjustment, active_guides)` where `proposed.translate(snap_adjustment)`
/// is the snapped position. Never clamps to `canvas` so elements can still be
/// dragged past the canvas edge to auto-extend it.
pub fn snap_move_rect(proposed: Rect, siblings: &[Rect], ctx: &SnapContext) -> (Point, Vec<SnapGuide>) {
    if ctx.threshold <= 0.0 || !ctx.threshold.is_finite() {
        return (Point::default(), Vec::new());
    }
    let canvas = ctx.canvas;
    let pad = ctx.padding.clamp(0.0, canvas.w.min(canvas.h) * 0.45);
    let gap = ctx.sibling_gap.max(0.0);
    let band_margin = 24.0 * ctx.label_scale.max(1.0);
    let min_equal_gap = 2.0 * ctx.label_scale.max(1.0);

    let mut x_cands = Vec::new();
    let mut y_cands = Vec::new();

    // Canvas center & outer/padding margins (X)
    let cx = canvas.center().x;
    push_candidate(
        &mut x_cands,
        cx - proposed.center().x,
        ctx.threshold,
        0,
        vec![SnapGuide {
            axis: GuideAxis::Vertical,
            position: cx,
            span_start: canvas.y,
            span_end: canvas.bottom(),
            kind: GuideKind::CanvasCenter,
            label: None,
        }],
    );
    let mut x_margins = vec![(canvas.x, proposed.x), (canvas.right(), proposed.right())];
    if pad > 0.5 {
        x_margins.extend([(canvas.x + pad, proposed.x), (canvas.right() - pad, proposed.right())]);
    }
    for (target_x, item_x) in x_margins {
        push_candidate(
            &mut x_cands,
            target_x - item_x,
            ctx.threshold,
            1,
            vec![SnapGuide {
                axis: GuideAxis::Vertical,
                position: target_x,
                span_start: canvas.y,
                span_end: canvas.bottom(),
                kind: GuideKind::CanvasMargin,
                label: None,
            }],
        );
    }

    // Canvas center & outer/padding margins (Y)
    let cy = canvas.center().y;
    push_candidate(
        &mut y_cands,
        cy - proposed.center().y,
        ctx.threshold,
        0,
        vec![SnapGuide {
            axis: GuideAxis::Horizontal,
            position: cy,
            span_start: canvas.x,
            span_end: canvas.right(),
            kind: GuideKind::CanvasCenter,
            label: None,
        }],
    );
    let mut y_margins = vec![(canvas.y, proposed.y), (canvas.bottom(), proposed.bottom())];
    if pad > 0.5 {
        y_margins.extend([(canvas.y + pad, proposed.y), (canvas.bottom() - pad, proposed.bottom())]);
    }
    for (target_y, item_y) in y_margins {
        push_candidate(
            &mut y_cands,
            target_y - item_y,
            ctx.threshold,
            1,
            vec![SnapGuide {
                axis: GuideAxis::Horizontal,
                position: target_y,
                span_start: canvas.x,
                span_end: canvas.right(),
                kind: GuideKind::CanvasMargin,
                label: None,
            }],
        );
    }

    // Sibling edges, centers, and uniform gaps
    let mut row_sibs: Vec<Rect> = Vec::new();
    let mut col_sibs: Vec<Rect> = Vec::new();
    for &sib in siblings {
        let v_start = proposed.y.min(sib.y);
        let v_end = proposed.bottom().max(sib.bottom());
        let h_start = proposed.x.min(sib.x);
        let h_end = proposed.right().max(sib.right());

        for (target_x, item_x, kind) in [
            (sib.x, proposed.x, GuideKind::SiblingEdge),
            (sib.right(), proposed.right(), GuideKind::SiblingEdge),
            (sib.right(), proposed.x, GuideKind::SiblingEdge),
            (sib.x, proposed.right(), GuideKind::SiblingEdge),
            (sib.center().x, proposed.center().x, GuideKind::SiblingCenter),
        ] {
            push_candidate(
                &mut x_cands,
                target_x - item_x,
                ctx.threshold,
                0,
                vec![SnapGuide {
                    axis: GuideAxis::Vertical,
                    position: target_x,
                    span_start: v_start,
                    span_end: v_end,
                    kind,
                    label: None,
                }],
            );
        }
        if overlap_1d(proposed.y, proposed.bottom(), sib.y, sib.bottom(), band_margin) {
            row_sibs.push(sib);
            if gap > 0.5 {
                let label = format_gap(gap, ctx.label_scale);
                let mid_y = proposed.y.max(sib.y)
                    + (proposed.bottom().min(sib.bottom()) - proposed.y.max(sib.y)).max(0.0) * 0.5;
                let band_y0 = proposed.y.min(sib.y);
                let band_y1 = proposed.bottom().max(sib.bottom());
                let _ = mid_y;
                push_candidate(
                    &mut x_cands,
                    (sib.right() + gap) - proposed.x,
                    ctx.threshold,
                    2,
                    vec![SnapGuide {
                        axis: GuideAxis::Vertical,
                        position: sib.right() + gap * 0.5,
                        span_start: band_y0,
                        span_end: band_y1,
                        kind: GuideKind::SiblingGap,
                        label: Some(label.clone()),
                    }],
                );
                push_candidate(
                    &mut x_cands,
                    (sib.x - gap) - proposed.right(),
                    ctx.threshold,
                    2,
                    vec![SnapGuide {
                        axis: GuideAxis::Vertical,
                        position: sib.x - gap * 0.5,
                        span_start: band_y0,
                        span_end: band_y1,
                        kind: GuideKind::SiblingGap,
                        label: Some(label),
                    }],
                );
            }
        }

        for (target_y, item_y, kind) in [
            (sib.y, proposed.y, GuideKind::SiblingEdge),
            (sib.bottom(), proposed.bottom(), GuideKind::SiblingEdge),
            (sib.bottom(), proposed.y, GuideKind::SiblingEdge),
            (sib.y, proposed.bottom(), GuideKind::SiblingEdge),
            (sib.center().y, proposed.center().y, GuideKind::SiblingCenter),
        ] {
            push_candidate(
                &mut y_cands,
                target_y - item_y,
                ctx.threshold,
                0,
                vec![SnapGuide {
                    axis: GuideAxis::Horizontal,
                    position: target_y,
                    span_start: h_start,
                    span_end: h_end,
                    kind,
                    label: None,
                }],
            );
        }
        if overlap_1d(proposed.x, proposed.right(), sib.x, sib.right(), band_margin) {
            col_sibs.push(sib);
            if gap > 0.5 {
                let label = format_gap(gap, ctx.label_scale);
                let band_x0 = proposed.x.min(sib.x);
                let band_x1 = proposed.right().max(sib.right());
                push_candidate(
                    &mut y_cands,
                    (sib.bottom() + gap) - proposed.y,
                    ctx.threshold,
                    2,
                    vec![SnapGuide {
                        axis: GuideAxis::Horizontal,
                        position: sib.bottom() + gap * 0.5,
                        span_start: band_x0,
                        span_end: band_x1,
                        kind: GuideKind::SiblingGap,
                        label: Some(label.clone()),
                    }],
                );
                push_candidate(
                    &mut y_cands,
                    (sib.y - gap) - proposed.bottom(),
                    ctx.threshold,
                    2,
                    vec![SnapGuide {
                        axis: GuideAxis::Horizontal,
                        position: sib.y - gap * 0.5,
                        span_start: band_x0,
                        span_end: band_x1,
                        kind: GuideKind::SiblingGap,
                        label: Some(label),
                    }],
                );
            }
        }
    }

    // Equal-spacing smart guides across adjacent siblings on the same row / column
    if row_sibs.len() >= 2 {
        row_sibs.sort_by(|a, b| a.x.total_cmp(&b.x).then_with(|| a.right().total_cmp(&b.right())));
        for pair in row_sibs.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            let pair_gap = b.x - a.right();
            if pair_gap >= min_equal_gap {
                let label = format_gap(pair_gap, ctx.label_scale);
                let pair_y0 = a.y.min(b.y);
                let pair_y1 = a.bottom().max(b.bottom());
                let g_ab = SnapGuide {
                    axis: GuideAxis::Vertical,
                    position: a.right() + pair_gap * 0.5,
                    span_start: pair_y0,
                    span_end: pair_y1,
                    kind: GuideKind::SiblingGap,
                    label: Some(label.clone()),
                };
                // Right of B
                push_candidate(
                    &mut x_cands,
                    (b.right() + pair_gap) - proposed.x,
                    ctx.threshold,
                    1,
                    vec![
                        g_ab.clone(),
                        SnapGuide {
                            axis: GuideAxis::Vertical,
                            position: b.right() + pair_gap * 0.5,
                            span_start: proposed.y.min(b.y),
                            span_end: proposed.bottom().max(b.bottom()),
                            kind: GuideKind::SiblingGap,
                            label: Some(label.clone()),
                        },
                    ],
                );
                // Left of A
                push_candidate(
                    &mut x_cands,
                    (a.x - pair_gap) - proposed.right(),
                    ctx.threshold,
                    1,
                    vec![
                        g_ab,
                        SnapGuide {
                            axis: GuideAxis::Vertical,
                            position: a.x - pair_gap * 0.5,
                            span_start: proposed.y.min(a.y),
                            span_end: proposed.bottom().max(a.bottom()),
                            kind: GuideKind::SiblingGap,
                            label: Some(label),
                        },
                    ],
                );
            }
            // Centered equidistantly between A and B
            let between_gap = (b.x - a.right() - proposed.w) * 0.5;
            if between_gap >= min_equal_gap {
                let target_x = a.right() + between_gap;
                let label = format_gap(between_gap, ctx.label_scale);
                push_candidate(
                    &mut x_cands,
                    target_x - proposed.x,
                    ctx.threshold,
                    1,
                    vec![
                        SnapGuide {
                            axis: GuideAxis::Vertical,
                            position: a.right() + between_gap * 0.5,
                            span_start: proposed.y.min(a.y),
                            span_end: proposed.bottom().max(a.bottom()),
                            kind: GuideKind::SiblingGap,
                            label: Some(label.clone()),
                        },
                        SnapGuide {
                            axis: GuideAxis::Vertical,
                            position: b.x - between_gap * 0.5,
                            span_start: proposed.y.min(b.y),
                            span_end: proposed.bottom().max(b.bottom()),
                            kind: GuideKind::SiblingGap,
                            label: Some(label),
                        },
                    ],
                );
            }
        }
    }

    if col_sibs.len() >= 2 {
        col_sibs.sort_by(|a, b| a.y.total_cmp(&b.y).then_with(|| a.bottom().total_cmp(&b.bottom())));
        for pair in col_sibs.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            let pair_gap = b.y - a.bottom();
            if pair_gap >= min_equal_gap {
                let label = format_gap(pair_gap, ctx.label_scale);
                let pair_x0 = a.x.min(b.x);
                let pair_x1 = a.right().max(b.right());
                let g_ab = SnapGuide {
                    axis: GuideAxis::Horizontal,
                    position: a.bottom() + pair_gap * 0.5,
                    span_start: pair_x0,
                    span_end: pair_x1,
                    kind: GuideKind::SiblingGap,
                    label: Some(label.clone()),
                };
                // Below B
                push_candidate(
                    &mut y_cands,
                    (b.bottom() + pair_gap) - proposed.y,
                    ctx.threshold,
                    1,
                    vec![
                        g_ab.clone(),
                        SnapGuide {
                            axis: GuideAxis::Horizontal,
                            position: b.bottom() + pair_gap * 0.5,
                            span_start: proposed.x.min(b.x),
                            span_end: proposed.right().max(b.right()),
                            kind: GuideKind::SiblingGap,
                            label: Some(label.clone()),
                        },
                    ],
                );
                // Above A
                push_candidate(
                    &mut y_cands,
                    (a.y - pair_gap) - proposed.bottom(),
                    ctx.threshold,
                    1,
                    vec![
                        g_ab,
                        SnapGuide {
                            axis: GuideAxis::Horizontal,
                            position: a.y - pair_gap * 0.5,
                            span_start: proposed.x.min(a.x),
                            span_end: proposed.right().max(a.right()),
                            kind: GuideKind::SiblingGap,
                            label: Some(label),
                        },
                    ],
                );
            }
            // Centered equidistantly between A and B
            let between_gap = (b.y - a.bottom() - proposed.h) * 0.5;
            if between_gap >= min_equal_gap {
                let target_y = a.bottom() + between_gap;
                let label = format_gap(between_gap, ctx.label_scale);
                push_candidate(
                    &mut y_cands,
                    target_y - proposed.y,
                    ctx.threshold,
                    1,
                    vec![
                        SnapGuide {
                            axis: GuideAxis::Horizontal,
                            position: a.bottom() + between_gap * 0.5,
                            span_start: proposed.x.min(a.x),
                            span_end: proposed.right().max(a.right()),
                            kind: GuideKind::SiblingGap,
                            label: Some(label.clone()),
                        },
                        SnapGuide {
                            axis: GuideAxis::Horizontal,
                            position: b.y - between_gap * 0.5,
                            span_start: proposed.x.min(b.x),
                            span_end: proposed.right().max(b.right()),
                            kind: GuideKind::SiblingGap,
                            label: Some(label),
                        },
                    ],
                );
            }
        }
    }

    let (dx, x_guides) = select_best(x_cands).unwrap_or((0.0, Vec::new()));
    let (dy, y_guides) = select_best(y_cands).unwrap_or((0.0, Vec::new()));
    let mut guides = x_guides;
    guides.extend(y_guides);
    // Keep guide spans tightly aligned with the post-snap rectangle on the perpendicular axis.
    let snapped = proposed.translate(Point::new(dx, dy));
    for g in &mut guides {
        if matches!(g.kind, GuideKind::SiblingEdge | GuideKind::SiblingCenter) {
            match g.axis {
                GuideAxis::Vertical => {
                    g.span_start = g.span_start.min(snapped.y);
                    g.span_end = g.span_end.max(snapped.bottom());
                }
                GuideAxis::Horizontal => {
                    g.span_start = g.span_start.min(snapped.x);
                    g.span_end = g.span_end.max(snapped.right());
                }
            }
        }
    }
    (Point::new(dx, dy), dedup_guides(guides))
}

#[allow(clippy::too_many_arguments)]
fn snap_edge(
    axis: GuideAxis,
    is_leading: bool,
    raw: f32,
    cross_start: f32,
    cross_end: f32,
    siblings: &[Rect],
    ctx: &SnapContext,
) -> (f32, Vec<SnapGuide>) {
    let canvas = ctx.canvas;
    let pad = ctx.padding.clamp(0.0, canvas.w.min(canvas.h) * 0.45);
    let gap = ctx.sibling_gap.max(0.0);
    let (c0, c1, c_mid, cross0, cross1) = match axis {
        GuideAxis::Vertical => (canvas.x, canvas.right(), canvas.center().x, canvas.y, canvas.bottom()),
        GuideAxis::Horizontal => (canvas.y, canvas.bottom(), canvas.center().y, canvas.x, canvas.right()),
    };
    let mut cands = Vec::new();
    let mut canvas_targets = vec![(c0, GuideKind::CanvasMargin), (c1, GuideKind::CanvasMargin), (c_mid, GuideKind::CanvasCenter)];
    if pad > 0.5 {
        canvas_targets.extend([(c0 + pad, GuideKind::CanvasMargin), (c1 - pad, GuideKind::CanvasMargin)]);
    }
    for (target, kind) in canvas_targets {
        push_candidate(
            &mut cands,
            target - raw,
            ctx.threshold,
            1,
            vec![SnapGuide { axis, position: target, span_start: cross0, span_end: cross1, kind, label: None }],
        );
    }
    for &sib in siblings {
        let (sa, sb, sca, scb) = match axis {
            GuideAxis::Vertical => (sib.x, sib.right(), sib.y, sib.bottom()),
            GuideAxis::Horizontal => (sib.y, sib.bottom(), sib.x, sib.right()),
        };
        let span_start = cross_start.min(sca);
        let span_end = cross_end.max(scb);
        for target in [sa, sb] {
            push_candidate(
                &mut cands,
                target - raw,
                ctx.threshold,
                0,
                vec![SnapGuide { axis, position: target, span_start, span_end, kind: GuideKind::SiblingEdge, label: None }],
            );
        }
        if gap > 0.5 {
            let (target, pos) = if is_leading { (sb + gap, sb + gap * 0.5) } else { (sa - gap, sa - gap * 0.5) };
            push_candidate(
                &mut cands,
                target - raw,
                ctx.threshold,
                2,
                vec![SnapGuide {
                    axis,
                    position: pos,
                    span_start,
                    span_end,
                    kind: GuideKind::SiblingGap,
                    label: Some(format_gap(gap, ctx.label_scale)),
                }],
            );
        }
    }
    select_best(cands).unwrap_or((0.0, Vec::new()))
}

/// Snaps a box-handle resize delta along whichever edges `handle` moves,
/// returning `(adjusted_delta, active_guides)`.
pub fn snap_resize_handle(
    original: Rect,
    handle: Handle,
    raw_delta: Point,
    siblings: &[Rect],
    ctx: &SnapContext,
) -> (Point, Vec<SnapGuide>) {
    if ctx.threshold <= 0.0 || !ctx.threshold.is_finite() {
        return (raw_delta, Vec::new());
    }
    let moves_left = matches!(handle, Handle::Left | Handle::TopLeft | Handle::BottomLeft);
    let moves_right = matches!(handle, Handle::Right | Handle::TopRight | Handle::BottomRight);
    let moves_top = matches!(handle, Handle::Top | Handle::TopLeft | Handle::TopRight);
    let moves_bottom = matches!(handle, Handle::Bottom | Handle::BottomLeft | Handle::BottomRight);

    let mut dx = raw_delta.x;
    let mut dy = raw_delta.y;
    let mut guides = Vec::new();
    let min_side = 8.0;

    if moves_left {
        let raw = original.x + raw_delta.x;
        let (adj, gs) = snap_edge(GuideAxis::Vertical, true, raw, original.y, original.bottom(), siblings, ctx);
        if raw + adj <= original.right() - min_side {
            dx += adj;
            guides.extend(gs);
        }
    } else if moves_right {
        let raw = original.right() + raw_delta.x;
        let (adj, gs) = snap_edge(GuideAxis::Vertical, false, raw, original.y, original.bottom(), siblings, ctx);
        if raw + adj >= original.x + min_side {
            dx += adj;
            guides.extend(gs);
        }
    }

    let next_left = if moves_left { original.x + dx } else { original.x };
    let next_right = if moves_right { original.right() + dx } else { original.right() };

    if moves_top {
        let raw = original.y + raw_delta.y;
        let (adj, gs) = snap_edge(GuideAxis::Horizontal, true, raw, next_left, next_right, siblings, ctx);
        if raw + adj <= original.bottom() - min_side {
            dy += adj;
            guides.extend(gs);
        }
    } else if moves_bottom {
        let raw = original.bottom() + raw_delta.y;
        let (adj, gs) = snap_edge(GuideAxis::Horizontal, false, raw, next_left, next_right, siblings, ctx);
        if raw + adj >= original.y + min_side {
            dy += adj;
            guides.extend(gs);
        }
    }

    (Point::new(dx, dy), dedup_guides(guides))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx() -> SnapContext {
        SnapContext {
            canvas: Rect::new(0.0, 0.0, 800.0, 600.0),
            padding: 0.0,
            threshold: 6.0,
            sibling_gap: 8.0,
            label_scale: 1.0,
        }
    }

    #[test]
    fn snaps_to_sibling_edges_centers_and_canvas_center() {
        let sib = Rect::new(100.0, 100.0, 120.0, 80.0);
        // Moving within 4px of sibling's left edge snaps flush to x=100.
        let (adj, guides) = snap_move_rect(Rect::new(104.0, 260.0, 80.0, 50.0), &[sib], &ctx());
        assert_eq!(adj.x, -4.0);
        assert!(guides.iter().any(|g| g.axis == GuideAxis::Vertical && (g.position - 100.0).abs() < 0.01 && g.kind == GuideKind::SiblingEdge));

        // Moving within 3px of canvas center (400, 300) snaps both axes to canvas center.
        let (adj, guides) = snap_move_rect(Rect::new(353.0, 272.0, 100.0, 50.0), &[], &ctx());
        assert_eq!(adj, Point::new(-3.0, 3.0));
        assert!(guides.iter().any(|g| g.axis == GuideAxis::Vertical && g.kind == GuideKind::CanvasCenter));
        assert!(guides.iter().any(|g| g.axis == GuideAxis::Horizontal && g.kind == GuideKind::CanvasCenter));
    }

    #[test]
    fn snaps_to_equal_spacing_between_and_beside_siblings() {
        let a = Rect::new(100.0, 100.0, 80.0, 60.0); // right = 180
        let b = Rect::new(204.0, 100.0, 80.0, 60.0); // gap = 24, right = 284
        // Dragging C near b.right() + 24 = 308 snaps to 308 with two 24px gap guides!
        let (adj, guides) = snap_move_rect(Rect::new(311.0, 102.0, 80.0, 60.0), &[a, b], &ctx());
        assert_eq!(adj.x, -3.0);
        assert_eq!(adj.y, -2.0);
        let gap_guides: Vec<_> = guides.iter().filter(|g| g.kind == GuideKind::SiblingGap).collect();
        assert_eq!(gap_guides.len(), 2);
        assert!(gap_guides.iter().all(|g| g.label.as_deref() == Some("24px")));
    }

    #[test]
    fn snaps_resize_edges_against_siblings() {
        let sib = Rect::new(100.0, 80.0, 200.0, 60.0); // right = 300
        let orig = Rect::new(100.0, 200.0, 120.0, 60.0); // right = 220
        // Drag right handle by +77 -> proposed right = 297, within 3px of sib.right()=300!
        let (delta, guides) = snap_resize_handle(orig, Handle::Right, Point::new(77.0, 0.0), &[sib], &ctx());
        assert_eq!(delta.x, 80.0);
        assert!(guides.iter().any(|g| g.axis == GuideAxis::Vertical && (g.position - 300.0).abs() < 0.01));
    }
}
