//! Offline click-zoom planner, critically-damped spring camera physics,
//! zero-phase cursor smoothing, and high-quality Catmull-Rom + velocity
//! motion-blur resampling.

use std::path::Path;

use anyhow::Result;
use bluesnap_core::Fonts;
use bluesnap_platform::{
    Image,
    recording::{ZoomRenderer, ZoomViewport},
};

use super::camera;
use super::effects::Effects;
use super::media;
use super::Options;

/// Per-frame telemetry recorded alongside raw unzoomed video when zoom is on.
#[derive(Clone, Debug)]
pub struct FrameSample {
    pub time: f64,
    pub pointer: Option<(f32, f32)>,
    pub pressed: bool,
    pub shortcut: Option<String>,
    pub shortcuts_enabled: bool,
}

/// Critically-damped harmonic oscillator (`zeta = 1.0`) stepped analytically.
/// Unconditionally stable for any positive `dt`, with zero overshoot on step
/// targets and continuous velocity when retargeted mid-flight.
#[derive(Clone, Copy, Debug)]
pub struct Spring {
    pub pos: f32,
    pub vel: f32,
}

impl Spring {
    pub fn new(pos: f32) -> Self {
        Self { pos, vel: 0.0 }
    }

    pub fn step(&mut self, target: f32, omega: f32, dt: f32) {
        if dt <= 0.0 || omega <= 0.0 {
            return;
        }
        let x0 = self.pos - target;
        let v0 = self.vel;
        let e = (-omega * dt).exp();
        let c = v0 + omega * x0;
        self.pos = target + (x0 + c * dt) * e;
        self.vel = (v0 - omega * c * dt) * e;
    }
}

pub fn full_viewport(width: u32, height: u32) -> ZoomViewport {
    ZoomViewport { left: 0.0, top: 0.0, width: width as f32, height: height as f32 }
}

fn is_identity(view: ZoomViewport, width: u32, height: u32) -> bool {
    view.left.abs() < 0.05
        && view.top.abs() < 0.05
        && (view.width - width as f32).abs() < 0.1
        && (view.height - height as f32).abs() < 0.1
}

/// Default motion-blur shutter fraction (45% of one frame interval).
const MOTION_BLUR_SHUTTER: f32 = 0.45;

// Camera pacing tuned for crisp tutorials without whiplash.
const ANTICIPATION: f64 = 0.25;
const PAN_ANTICIPATION: f64 = 0.12;
const HOLD_AFTER_CLICK: f64 = 1.65;
const MERGE_PADDING: f64 = 0.45;
const DOUBLE_CLICK_TIME: f64 = 0.35;
const DOUBLE_CLICK_DIST_SQ: f32 = 48.0 * 48.0;
const DEAD_ZONE_HALF: f32 = 0.28;
const OMEGA_ZOOM_IN: f32 = 7.2;
const OMEGA_ZOOM_OUT: f32 = 5.4;
const OMEGA_PAN: f32 = 6.8;

#[derive(Clone, Copy, Debug)]
struct ClickAction {
    time: f64,
    release_time: f64,
    x: f32,
    y: f32,
}

#[derive(Debug)]
struct ZoomSegment {
    start: f64,
    end: f64,
    first_click_time: f64,
    clicks: Vec<ClickAction>,
}

fn extract_clicks(samples: &[FrameSample]) -> Vec<ClickAction> {
    let mut clicks: Vec<ClickAction> = Vec::new();
    let mut active_drag = false;
    for sample in samples {
        if sample.pressed {
            if !active_drag {
                if let Some((x, y)) = sample.pointer {
                    // Merge rapid double-clicks near the same spot so the camera stays rock-steady.
                    if let Some(last) = clicks.last_mut()
                        && sample.time - last.time <= DOUBLE_CLICK_TIME
                        && (x - last.x).powi(2) + (y - last.y).powi(2) <= DOUBLE_CLICK_DIST_SQ
                    {
                        last.release_time = last.release_time.max(sample.time);
                    } else {
                        clicks.push(ClickAction { time: sample.time, release_time: sample.time, x, y });
                    }
                    active_drag = true;
                }
            } else if let Some(last) = clicks.last_mut() {
                last.release_time = last.release_time.max(sample.time);
            }
        } else {
            active_drag = false;
        }
    }
    clicks
}

fn cluster_segments(clicks: Vec<ClickAction>) -> Vec<ZoomSegment> {
    let mut segments: Vec<ZoomSegment> = Vec::new();
    for click in clicks {
        let start = (click.time - ANTICIPATION).max(0.0);
        let end = click.release_time + HOLD_AFTER_CLICK;
        if let Some(seg) = segments.last_mut()
            && start <= seg.end + MERGE_PADDING
        {
            seg.end = seg.end.max(end);
            seg.clicks.push(click);
        } else {
            segments.push(ZoomSegment { start, end, first_click_time: click.time, clicks: vec![click] });
        }
    }
    segments
}

/// Computes a smooth, aspect-preserving, boundary-safe camera viewport for
/// every frame in `samples`.
fn plan_camera(samples: &[FrameSample], size: (u32, u32), zoom_factor: f32) -> Vec<ZoomViewport> {
    let (w, h) = (size.0 as f32, size.1 as f32);
    let identity = full_viewport(size.0, size.1);
    if samples.is_empty() || zoom_factor <= 1.01 || size.0 < 2 || size.1 < 2 {
        return vec![identity; samples.len()];
    }

    let clicks = extract_clicks(samples);
    if clicks.is_empty() {
        return vec![identity; samples.len()];
    }
    let segments = cluster_segments(clicks);

    let min_vw = (w / zoom_factor).max(2.0);
    let min_vh = min_vw * (h / w);
    let mut spring_cx = Spring::new(w * 0.5);
    let mut spring_cy = Spring::new(h * 0.5);
    let mut spring_vw = Spring::new(w);

    let mut seg_idx = 0usize;
    let mut click_cursor = 0usize;
    let mut active_seg: Option<usize> = None;
    let mut focus = (w * 0.5, h * 0.5);

    let mut out = Vec::with_capacity(samples.len());
    for (i, sample) in samples.iter().enumerate() {
        let t = sample.time;
        let dt = if i == 0 { 0.0 } else { (t - samples[i - 1].time).clamp(1e-4, 0.1) as f32 };

        while seg_idx < segments.len() && t > segments[seg_idx].end {
            seg_idx += 1;
        }
        let in_seg = (seg_idx < segments.len() && t >= segments[seg_idx].start).then_some(seg_idx);

        let (target_cx, target_cy, target_vw) = if let Some(idx) = in_seg {
            let seg = &segments[idx];
            if active_seg != Some(idx) {
                active_seg = Some(idx);
                click_cursor = 0;
                focus = (seg.clicks[0].x, seg.clicks[0].y);
            }
            while click_cursor + 1 < seg.clicks.len() && t >= seg.clicks[click_cursor + 1].time - PAN_ANTICIPATION {
                click_cursor += 1;
                focus = (seg.clicks[click_cursor].x, seg.clicks[click_cursor].y);
            }
            // Gently follow the pointer only after the click lands and only
            // when it leaves the central dead-zone (e.g. drags or menus).
            if t >= seg.first_click_time
                && let Some((px, py)) = sample.pointer
            {
                let cur_cx = focus.0.clamp(min_vw * 0.5, w - min_vw * 0.5);
                let cur_cy = focus.1.clamp(min_vh * 0.5, h - min_vh * 0.5);
                let dead_x = min_vw * DEAD_ZONE_HALF;
                let dead_y = min_vh * DEAD_ZONE_HALF;
                if px < cur_cx - dead_x {
                    focus.0 = px + dead_x;
                } else if px > cur_cx + dead_x {
                    focus.0 = px - dead_x;
                }
                if py < cur_cy - dead_y {
                    focus.1 = py + dead_y;
                } else if py > cur_cy + dead_y {
                    focus.1 = py - dead_y;
                }
            }
            let cx = focus.0.clamp(min_vw * 0.5, w - min_vw * 0.5);
            let cy = focus.1.clamp(min_vh * 0.5, h - min_vh * 0.5);
            (cx, cy, min_vw)
        } else {
            active_seg = None;
            (w * 0.5, h * 0.5, w)
        };

        let omega = if target_vw < spring_vw.pos - 0.5 {
            OMEGA_ZOOM_IN
        } else if target_vw > spring_vw.pos + 0.5 {
            OMEGA_ZOOM_OUT
        } else {
            OMEGA_PAN
        };

        // Use one shared angular frequency for (cx, cy, vw) so viewport corners
        // move along straight, kink-free trajectories without hitting borders.
        spring_vw.step(target_vw, omega, dt);
        spring_cx.step(target_cx, omega, dt);
        spring_cy.step(target_cy, omega, dt);

        if target_vw >= w - 0.5
            && (w - spring_vw.pos).abs() < 0.35
            && spring_vw.vel.abs() < 1.5
            && (spring_cx.pos - w * 0.5).abs() < 0.35
            && (spring_cy.pos - h * 0.5).abs() < 0.35
        {
            spring_vw = Spring::new(w);
            spring_cx = Spring::new(w * 0.5);
            spring_cy = Spring::new(h * 0.5);
            out.push(identity);
            continue;
        }

        let vw = spring_vw.pos.clamp(min_vw, w);
        let vh = vw * (h / w);
        let left = (spring_cx.pos - vw * 0.5).clamp(0.0, (w - vw).max(0.0));
        let top = (spring_cy.pos - vh * 0.5).clamp(0.0, (h - vh).max(0.0));
        out.push(ZoomViewport { left, top, width: vw, height: vh });
    }
    out
}

/// Zero-phase bidirectional cursor smoothing for offline rendering.
/// Pins the cursor tightly around click timestamps so clicks always land on
/// the exact target pixel with zero visual lag.
fn smooth_pointers(samples: &[FrameSample], enabled: bool) -> Vec<Option<(f32, f32)>> {
    if !enabled {
        return samples.iter().map(|s| s.pointer).collect();
    }
    let mut out: Vec<Option<(f32, f32)>> = samples.iter().map(|s| s.pointer).collect();
    let click_times: Vec<f64> = samples
        .iter()
        .enumerate()
        .filter_map(|(i, s)| (s.pressed && (i == 0 || !samples[i - 1].pressed)).then_some(s.time))
        .collect();

    const TAU: f32 = 0.030;
    const CLICK_PIN_WINDOW: f64 = 0.09;

    // Smooth each contiguous span of visible pointer samples independently.
    let mut start = 0;
    while start < samples.len() {
        while start < samples.len() && samples[start].pointer.is_none() {
            start += 1;
        }
        let mut end = start;
        while end < samples.len() && samples[end].pointer.is_some() {
            end += 1;
        }
        if end - start >= 3 {
            let len = end - start;
            let mut fwd = vec![(0.0f32, 0.0f32); len];
            fwd[0] = samples[start].pointer.unwrap();
            for k in 1..len {
                let raw = samples[start + k].pointer.unwrap();
                let dt = (samples[start + k].time - samples[start + k - 1].time).clamp(1e-4, 0.1) as f32;
                let alpha = 1.0 - (-dt / TAU).exp();
                let prev = fwd[k - 1];
                fwd[k] = (prev.0 + (raw.0 - prev.0) * alpha, prev.1 + (raw.1 - prev.1) * alpha);
            }
            let mut bwd = vec![(0.0f32, 0.0f32); len];
            bwd[len - 1] = fwd[len - 1];
            for k in (0..len - 1).rev() {
                let dt = (samples[start + k + 1].time - samples[start + k].time).clamp(1e-4, 0.1) as f32;
                let alpha = 1.0 - (-dt / TAU).exp();
                let next = bwd[k + 1];
                let cur = fwd[k];
                bwd[k] = (next.0 + (cur.0 - next.0) * alpha, next.1 + (cur.1 - next.1) * alpha);
            }
            for k in 0..len {
                let raw = samples[start + k].pointer.unwrap();
                let smoothed = bwd[k];
                let t = samples[start + k].time;
                // Blend back to exact raw coordinates near clicks so click accuracy is exact.
                let pos = click_times.partition_point(|&ct| ct < t);
                let nearest = [pos.checked_sub(1), Some(pos)]
                    .into_iter()
                    .flatten()
                    .filter_map(|idx| click_times.get(idx))
                    .map(|&ct| (t - ct).abs())
                    .fold(f64::INFINITY, f64::min);
                let pin = if nearest < CLICK_PIN_WINDOW {
                    let u = 1.0 - (nearest / CLICK_PIN_WINDOW) as f32;
                    u * u * (3.0 - 2.0 * u)
                } else {
                    0.0
                };
                out[start + k] = Some((
                    smoothed.0 + (raw.0 - smoothed.0) * pin,
                    smoothed.1 + (raw.1 - smoothed.1) * pin,
                ));
            }
        }
        start = end;
    }
    out
}

/// Resampler choosing the native GPU renderer when available (Metal on macOS)
/// and falling back to multi-threaded CPU Catmull-Rom + velocity motion blur.
struct Resampler {
    gpu: Option<Box<dyn ZoomRenderer>>,
}

impl Resampler {
    fn new((width, height): (u32, u32)) -> Self {
        use bluesnap_platform::Platform;
        let gpu = bluesnap_platform::native().recording_zoom_renderer(width, height);
        if gpu.is_some() {
            log::debug!("Using GPU zoom resampler for {width}×{height}");
        }
        Self { gpu }
    }

    #[cfg(test)]
    fn cpu_only() -> Self {
        Self { gpu: None }
    }

    fn render(
        &mut self,
        src: &[u8],
        dst: &mut [u8],
        size: (u32, u32),
        curr: ZoomViewport,
        prev: ZoomViewport,
        shutter: f32,
    ) {
        let (width, height) = size;
        if is_identity(curr, width, height) && (shutter <= 0.0 || is_identity(prev, width, height)) {
            dst.copy_from_slice(src);
            return;
        }
        if let Some(gpu) = &mut self.gpu
            && gpu.render(src, dst, size, curr, prev, shutter)
        {
            return;
        }
        resample_cpu(src, dst, size, curr, prev, shutter);
    }
}

#[inline]
fn catmull_weights(f: f32) -> [f32; 4] {
    let f2 = f * f;
    let f3 = f2 * f;
    [
        -0.5 * f + f2 - 0.5 * f3,
        1.0 - 2.5 * f2 + 1.5 * f3,
        0.5 * f + 2.0 * f2 - 1.5 * f3,
        -0.5 * f2 + 0.5 * f3,
    ]
}

#[inline]
fn sample_catmull_rom(src: &[u8], w: usize, h: usize, px: f32, py: f32) -> [f32; 3] {
    let x = px - 0.5;
    let y = py - 0.5;
    let ix = x.floor() as i32;
    let iy = y.floor() as i32;
    let wx = catmull_weights(x - ix as f32);
    let wy = catmull_weights(y - iy as f32);
    let max_x = w as i32 - 1;
    let max_y = h as i32 - 1;
    let xs = [
        (ix - 1).clamp(0, max_x) as usize * 4,
        ix.clamp(0, max_x) as usize * 4,
        (ix + 1).clamp(0, max_x) as usize * 4,
        (ix + 2).clamp(0, max_x) as usize * 4,
    ];
    let stride = w * 4;
    let mut sum = [0.0f32; 3];
    for (row_idx, &wy_val) in wy.iter().enumerate() {
        let row = (iy + row_idx as i32 - 1).clamp(0, max_y) as usize * stride;
        let mut r_b = 0.0f32;
        let mut r_g = 0.0f32;
        let mut r_r = 0.0f32;
        for (col_idx, &wx_val) in wx.iter().enumerate() {
            let off = row + xs[col_idx];
            r_b += src[off] as f32 * wx_val;
            r_g += src[off + 1] as f32 * wx_val;
            r_r += src[off + 2] as f32 * wx_val;
        }
        sum[0] += r_b * wy_val;
        sum[1] += r_g * wy_val;
        sum[2] += r_r * wy_val;
    }
    [sum[0].clamp(0.0, 255.0), sum[1].clamp(0.0, 255.0), sum[2].clamp(0.0, 255.0)]
}

#[inline]
fn sample_bilinear(src: &[u8], w: usize, h: usize, px: f32, py: f32) -> [f32; 3] {
    let x = px - 0.5;
    let y = py - 0.5;
    let ix = x.floor() as i32;
    let iy = y.floor() as i32;
    let fx = x - ix as f32;
    let fy = y - iy as f32;
    let max_x = w as i32 - 1;
    let max_y = h as i32 - 1;
    let x0 = ix.clamp(0, max_x) as usize * 4;
    let x1 = (ix + 1).clamp(0, max_x) as usize * 4;
    let stride = w * 4;
    let y0 = iy.clamp(0, max_y) as usize * stride;
    let y1 = (iy + 1).clamp(0, max_y) as usize * stride;
    let w00 = (1.0 - fx) * (1.0 - fy);
    let w10 = fx * (1.0 - fy);
    let w01 = (1.0 - fx) * fy;
    let w11 = fx * fy;
    let mut out = [0.0f32; 3];
    for c in 0..3 {
        out[c] = src[y0 + x0 + c] as f32 * w00
            + src[y0 + x1 + c] as f32 * w10
            + src[y1 + x0 + c] as f32 * w01
            + src[y1 + x1 + c] as f32 * w11;
    }
    out
}

/// Multi-threaded CPU Catmull-Rom bicubic + velocity motion-blur resampler.
fn resample_cpu(
    src: &[u8],
    dst: &mut [u8],
    (width, height): (u32, u32),
    curr: ZoomViewport,
    prev: ZoomViewport,
    shutter: f32,
) {
    let (w, h) = (width as usize, height as usize);
    let inv_w = 1.0 / width as f32;
    let inv_h = 1.0 / height as f32;
    let threads = std::thread::available_parallelism().map_or(2, |n| n.get()).min(h.max(1));
    let rows_per_band = h.div_ceil(threads);
    let stride = w * 4;

    std::thread::scope(|scope| {
        for (band_idx, band) in dst.chunks_mut(rows_per_band * stride).enumerate() {
            let y_start = band_idx * rows_per_band;
            scope.spawn(move || {
                let band_rows = band.len() / stride;
                for local_y in 0..band_rows {
                    let y = y_start + local_y;
                    let v = (y as f32 + 0.5) * inv_h;
                    let py_curr = curr.top + v * curr.height;
                    let py_prev = prev.top + v * prev.height;
                    let dy = (py_curr - py_prev) * shutter;
                    let row_out = &mut band[local_y * stride..(local_y + 1) * stride];
                    for x in 0..w {
                        let u = (x as f32 + 0.5) * inv_w;
                        let px_curr = curr.left + u * curr.width;
                        let px_prev = prev.left + u * prev.width;
                        let mut dx = (px_curr - px_prev) * shutter;
                        let mut dy_pix = dy;
                        let mut blur_len = (dx * dx + dy_pix * dy_pix).sqrt();
                        let rgb = if blur_len < 0.65 {
                            sample_catmull_rom(src, w, h, px_curr, py_curr)
                        } else {
                            if blur_len > 28.0 {
                                let scale = 28.0 / blur_len;
                                dx *= scale;
                                dy_pix *= scale;
                                blur_len = 28.0;
                            }
                            let samples = ((blur_len * 1.1).ceil() as usize | 1).clamp(3, 9);
                            let inv_span = 1.0 / (samples - 1) as f32;
                            let mut acc = [0.0f32; 3];
                            for k in 0..samples {
                                let t = k as f32 * inv_span - 0.5;
                                let sx = px_curr + dx * t;
                                let sy = py_curr + dy_pix * t;
                                let c = if samples <= 5 {
                                    sample_catmull_rom(src, w, h, sx, sy)
                                } else {
                                    sample_bilinear(src, w, h, sx, sy)
                                };
                                acc[0] += c[0];
                                acc[1] += c[1];
                                acc[2] += c[2];
                            }
                            let inv_n = 1.0 / samples as f32;
                            [
                                (acc[0] * inv_n).clamp(0.0, 255.0),
                                (acc[1] * inv_n).clamp(0.0, 255.0),
                                (acc[2] * inv_n).clamp(0.0, 255.0),
                            ]
                        };
                        let off = x * 4;
                        row_out[off] = rgb[0].round() as u8;
                        row_out[off + 1] = rgb[1].round() as u8;
                        row_out[off + 2] = rgb[2].round() as u8;
                        row_out[off + 3] = 255;
                    }
                }
            });
        }
    });
}

pub struct PostRender<'a> {
    pub raw_video: &'a Path,
    pub camera_video: Option<(&'a Path, u32)>,
    pub output: &'a Path,
    pub size: (u32, u32),
    pub fps: u32,
    pub samples: &'a [FrameSample],
    pub options: Options,
    pub fonts: &'a Fonts,
}

/// Streams `raw_video` (and optional `camera_video`) frame-by-frame, applies
/// offline clustered click-zoom + bicubic/motion-blur resampling, composites
/// crisp post-zoom vector overlays, and encodes directly to `output`.
pub fn render_post(job: PostRender<'_>) -> Result<()> {
    let viewports = plan_camera(job.samples, job.size, job.options.zoom.factor());
    let smoothed = smooth_pointers(job.samples, job.options.smooth);

    let mut decoder = media::Decoder::open(job.raw_video, job.size)?;
    let mut cam_decoder = match job.camera_video {
        Some((path, edge)) => Some((
            media::Decoder::open(path, (edge, edge))?,
            edge,
            vec![0u8; edge as usize * edge as usize * 4],
        )),
        None => None,
    };
    let mut encoder = media::encoder(job.fps, job.size, job.output)?;
    let mut resampler = Resampler::new(job.size);
    let mut effects = Effects::default();

    let byte_len = job.size.0 as usize * job.size.1 as usize * 4;
    let mut src_buf = vec![0u8; byte_len];
    let mut out_image = Image { width: job.size.0, height: job.size.1, bgrx: vec![0u8; byte_len] };

    let mut prev_view = full_viewport(job.size.0, job.size.1);
    let mut processed = 0usize;
    for (i, sample) in job.samples.iter().enumerate() {
        if !decoder.read_frame(&mut src_buf)? {
            break;
        }
        processed += 1;
        let curr_view = viewports[i];
        let prev = if i == 0 { curr_view } else { prev_view };
        resampler.render(&src_buf, &mut out_image.bgrx, job.size, curr_view, prev, MOTION_BLUR_SHUTTER);
        prev_view = curr_view;

        let frame_options = Options { shortcuts: sample.shortcuts_enabled, ..job.options };
        effects.draw_zoomed(&mut out_image, sample, smoothed[i], curr_view, frame_options);
        if let Some((cam_dec, edge, buf)) = &mut cam_decoder
            && cam_dec.read_frame(buf)?
        {
            camera::draw_overlay(&mut out_image, buf, *edge, frame_options);
        }
        effects.shortcut(&mut out_image, sample.shortcut.clone(), frame_options, sample.time, job.fonts);
        encoder.write(&out_image.bgrx)?;
    }

    if processed < job.samples.len() {
        decoder.finish()?;
    }
    anyhow::ensure!(processed > 0, "Could not decode recorded frames for zoom rendering");
    drop(cam_decoder);
    encoder.finish()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(time: f64, pointer: Option<(f32, f32)>, pressed: bool) -> FrameSample {
        FrameSample { time, pointer, pressed, shortcut: None, shortcuts_enabled: false }
    }

    #[test]
    fn spring_reaches_target_without_overshoot_and_keeps_velocity_on_retarget() {
        let mut s = Spring::new(0.0);
        for _ in 0..120 {
            s.step(100.0, 7.0, 1.0 / 60.0);
            assert!(s.pos >= 0.0 && s.pos <= 100.001, "unexpected overshoot {}", s.pos);
        }
        assert!((s.pos - 100.0).abs() < 0.05);

        // Retarget mid-flight: position must stay continuous (no snap-back).
        let mut mid = Spring::new(0.0);
        for _ in 0..15 {
            mid.step(100.0, 7.0, 1.0 / 60.0);
        }
        let before = mid.pos;
        mid.step(200.0, 7.0, 1.0 / 60.0);
        assert!(mid.pos > before && (mid.pos - before) < 15.0);
    }

    #[test]
    fn camera_clusters_nearby_clicks_anticipates_and_never_snaps_back() {
        // Two clicks 1.2s apart at opposite sides of a 1920x1080 screen.
        let fps = 60;
        let samples: Vec<_> = (0..360)
            .map(|i| {
                let t = i as f64 / fps as f64;
                if i == 60 {
                    sample(t, Some((300.0, 200.0)), true)
                } else if i == 132 {
                    sample(t, Some((1600.0, 800.0)), true)
                } else {
                    let p = if i < 100 { (300.0, 200.0) } else { (1600.0, 800.0) };
                    sample(t, Some(p), false)
                }
            })
            .collect();

        let path = plan_camera(&samples, (1920, 1080), 2.0);
        assert_eq!(path.len(), samples.len());

        // Pre-click anticipation: already zooming in before frame 60 (t = 1.0s).
        assert!(path[55].width < 1920.0, "expected anticipation before click, got {}", path[55].width);
        // Sustained zoom between clustered clicks: stays zoomed in at frame 132 (never snaps back to 1920).
        for (i, v) in path.iter().enumerate().take(180).skip(95) {
            assert!(v.width < 1150.0, "frame {i} unexpectedly zoomed out to width {}", v.width);
        }
        // Returns smoothly to full frame after hold expires.
        assert!(is_identity(*path.last().unwrap(), 1920, 1080));

        // Strict bounds and aspect ratio invariants on every frame.
        for (i, v) in path.iter().enumerate() {
            assert!(v.left >= -1e-3 && v.top >= -1e-3, "frame {i} negative origin {:?}", v);
            assert!(v.left + v.width <= 1920.05 && v.top + v.height <= 1080.05, "frame {i} out of bounds {:?}", v);
            let aspect = v.width / v.height;
            assert!((aspect - 1920.0 / 1080.0).abs() < 1e-3, "frame {i} aspect drift {aspect}");
            if i > 0 {
                let jump = (v.width - path[i - 1].width).abs();
                assert!(jump < 45.0, "frame {i} discontinuous zoom jump {jump}");
            }
        }
    }

    #[test]
    fn zero_phase_cursor_smoother_removes_jitter_while_pinning_clicks() {
        let samples: Vec<_> = (0..60)
            .map(|i| {
                let t = i as f64 / 60.0;
                let jitter = if i % 2 == 0 { 6.0 } else { -6.0 };
                let x = 100.0 + i as f32 * 5.0 + if i == 30 { 0.0 } else { jitter };
                sample(t, Some((x, 200.0)), i == 30)
            })
            .collect();
        let smoothed = smooth_pointers(&samples, true);
        // Click frame hits the exact clicked coordinate.
        assert_eq!(smoothed[30], Some((250.0, 200.0)));
        // Non-click frames have substantially lower frame-to-frame jitter.
        let raw_diff: f32 = (1..20).map(|i| (samples[i].pointer.unwrap().0 - samples[i - 1].pointer.unwrap().0).abs()).sum();
        let smooth_diff: f32 = (1..20).map(|i| (smoothed[i].unwrap().0 - smoothed[i - 1].unwrap().0).abs()).sum();
        assert!(smooth_diff < raw_diff * 0.6, "raw {raw_diff}, smooth {smooth_diff}");
    }

    #[test]
    fn cpu_catmull_rom_is_exact_on_identity_and_centers_on_zoom() {
        let (w, h) = (16u32, 12u32);
        let mut src = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) * 4) as usize;
                src[i] = (x * 16) as u8;
                src[i + 1] = (y * 20) as u8;
                src[i + 2] = 180;
                src[i + 3] = 255;
            }
        }
        let mut dst = vec![0u8; src.len()];
        let full = full_viewport(w, h);
        // Test raw Catmull-Rom path (bypassing identity memcpy) with tiny non-zero zoom diff:
        resample_cpu(&src, &mut dst, (w, h), full, full, 0.0);
        assert_eq!(dst, src, "Catmull-Rom must preserve integer grid pixels exactly");

        // Zoom 2x onto the bottom-right quadrant [8..16, 6..12].
        let zoomed = ZoomViewport { left: 8.0, top: 6.0, width: 8.0, height: 6.0 };
        let mut resampler = Resampler::cpu_only();
        resampler.render(&src, &mut dst, (w, h), zoomed, zoomed, 0.0);
        // Top-left pixel of zoomed image samples near (8.25, 6.25) -> B ~ 8*16 = 128, G ~ 6*20 = 120.
        assert!((dst[0] as i32 - 128).abs() <= 10, "got B={}", dst[0]);
        assert!((dst[1] as i32 - 120).abs() <= 12, "got G={}", dst[1]);
    }

    #[test]
    fn gpu_and_cpu_resamplers_agree_across_zoom_and_motion_blur() {
        let (w, h) = (64u32, 48u32);
        let mut src = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) * 4) as usize;
                src[i] = ((x * 4) % 255) as u8;
                src[i + 1] = ((y * 5) % 255) as u8;
                src[i + 2] = if x < w / 2 { 30 } else { 220 };
                src[i + 3] = 255;
            }
        }
        let mut gpu = Resampler::new((w, h));
        let mut cpu = Resampler::cpu_only();
        let mut dst_gpu = vec![0u8; src.len()];
        let mut dst_cpu = vec![0u8; src.len()];
        let cases = [
            (full_viewport(w, h), full_viewport(w, h), 0.0),
            (
                ZoomViewport { left: 10.5, top: 8.25, width: 32.0, height: 24.0 },
                ZoomViewport { left: 10.5, top: 8.25, width: 32.0, height: 24.0 },
                0.0,
            ),
            (
                ZoomViewport { left: 16.0, top: 10.0, width: 32.0, height: 24.0 },
                ZoomViewport { left: 6.0, top: 4.0, width: 42.0, height: 31.5 },
                MOTION_BLUR_SHUTTER,
            ),
        ];
        for (curr, prev, shutter) in cases {
            gpu.render(&src, &mut dst_gpu, (w, h), curr, prev, shutter);
            cpu.render(&src, &mut dst_cpu, (w, h), curr, prev, shutter);
            let max_diff = dst_gpu
                .iter()
                .zip(&dst_cpu)
                .map(|(&a, &b)| a.abs_diff(b))
                .max()
                .unwrap_or(0);
            assert!(max_diff <= 2, "GPU/CPU mismatch max_diff={max_diff} for curr={curr:?}, prev={prev:?}");
        }
    }

    #[test]
    fn edge_click_zoom_has_monotonic_viewport_with_no_kink() {
        // Click near top-right corner of 1920x1080 and hold.
        let samples: Vec<_> = (0..120)
            .map(|i| sample(i as f64 / 60.0, Some((1850.0, 50.0)), i == 30))
            .collect();
        let path = plan_camera(&samples, (1920, 1080), 2.0);
        // During zoom-in (frames 16..70), left should increase monotonically and top stay at 0.
        for i in 16..70 {
            assert!(path[i].left >= path[i - 1].left - 0.05, "frame {i} non-monotonic left");
            assert!(path[i].top <= 0.1, "frame {i} drifted top={}", path[i].top);
            assert!(path[i].width <= path[i - 1].width + 0.05, "frame {i} non-monotonic width");
        }
    }

    #[test]
    #[ignore = "needs FFmpeg with libx264/VideoToolbox"]
    fn post_zoom_round_trip_with_odd_dimensions_and_camera() -> Result<()> {
        use crate::recording::{CameraShape, Click, Cursor, Zoom};
        let dir = tempfile::tempdir()?;
        let size = (305u32, 223u32); // Odd dimensions test pad/crop symmetry.
        let edge = 53u32; // Odd camera edge.
        let raw_path = dir.path().join("raw.mp4");
        let cam_path = dir.path().join("camera.mp4");
        let out_path = dir.path().join("video.mp4");

        let mut raw_enc = media::encoder(30, size, &raw_path)?;
        let mut cam_enc = media::encoder(30, (edge, edge), &cam_path)?;
        let mut raw_frame = vec![0u8; (size.0 * size.1 * 4) as usize];
        for y in 0..size.1 {
            for x in 0..size.0 {
                let i = ((y * size.0 + x) * 4) as usize;
                raw_frame[i] = if x < size.0 / 2 { 20 } else { 220 };
                raw_frame[i + 1] = if y < size.1 / 2 { 40 } else { 200 };
                raw_frame[i + 2] = 120;
                raw_frame[i + 3] = 255;
            }
        }
        let cam_frame = vec![200u8; (edge * edge * 4) as usize];
        let mut samples = Vec::new();
        for f in 0..45 {
            raw_enc.write(&raw_frame)?;
            cam_enc.write(&cam_frame)?;
            samples.push(FrameSample {
                time: f as f64 / 30.0,
                pointer: Some((260.0, 180.0)),
                pressed: f == 12,
                shortcut: (f == 15).then(|| "Cmd + X".to_string()),
                shortcuts_enabled: true,
            });
        }
        raw_enc.finish()?;
        cam_enc.finish()?;

        let options = Options {
            zoom: Zoom::Close,
            cursor: Cursor::Normal,
            smooth: true,
            click: Click::Filled,
            camera: CameraShape::Circle,
            shortcuts: true,
            ..Options::default()
        };
        let fonts = Fonts::empty();
        render_post(PostRender {
            raw_video: &raw_path,
            camera_video: Some((&cam_path, edge)),
            output: &out_path,
            size,
            fps: 30,
            samples: &samples,
            options,
            fonts: &fonts,
        })?;

        // Decode first frame (unzoomed) vs peak zoom frame (around t=1.0s).
        let mut dec = media::Decoder::open(&out_path, size)?;
        let mut first = vec![0u8; raw_frame.len()];
        let mut peak = vec![0u8; raw_frame.len()];
        assert!(dec.read_frame(&mut first)?);
        for _ in 1..30 {
            assert!(dec.read_frame(&mut peak)?);
        }
        // Sample (60, 40): unzoomed it lies in the dark top-left quadrant (B~20, G~40);
        // zoomed 2x toward (260, 180) it shifts deep into the bright bottom-right quadrant (B~220, G~200).
        let probe = ((40 * size.0 + 60) * 4) as usize;
        assert!(first[probe] < 60 && first[probe + 1] < 80, "expected dark before zoom, got {:?}", &first[probe..probe + 3]);
        assert!(peak[probe] > 170 && peak[probe + 1] > 150, "expected bright after zoom, got {:?}", &peak[probe..probe + 3]);
        Ok(())
    }
}
