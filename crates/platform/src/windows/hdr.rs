//! HDR-aware Windows screen capture via DXGI Desktop Duplication (`DuplicateOutput1`).
//!
//! Legacy GDI `BitBlt` and `PrintWindow` capture into an 8-bit `BI_RGB` DIB without
//! HDR-to-SDR tone mapping or SDR white-level normalization, which washes out HDR-enabled
//! apps (such as Chrome playing HDR video or HDR games) on Windows HDR displays.
//!
//! When the target monitor is in HDR10 mode (`DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020`),
//! this module captures DWM's 16-bit floating-point linear scRGB desktop surface
//! (`DXGI_FORMAT_R16G16B16A16_FLOAT`), normalizes by the monitor's Windows SDR content
//! brightness (`DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL`), converts to Rec.2020
//! linear space so wide-gamut colors stay non-negative, applies a fast C1-continuous
//! rational highlight shoulder, converts back to sRGB, and encodes to 8-bit BGRX.

use std::mem::{size_of, zeroed};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use windows::Win32::Devices::Display::{
    DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO, DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL,
    DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_HEADER,
    DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO, DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO,
    DISPLAYCONFIG_SDR_WHITE_LEVEL, DISPLAYCONFIG_SOURCE_DEVICE_NAME, DisplayConfigGetDeviceInfo,
    GetDisplayConfigBufferSizes, QDC_ONLY_ACTIVE_PATHS, QueryDisplayConfig,
};
use windows::Win32::Foundation::{ERROR_SUCCESS, HMODULE};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BOX, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020, DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM,
    DXGI_FORMAT_B8G8R8X8_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_MODE_ROTATION,
    DXGI_MODE_ROTATION_IDENTITY, DXGI_MODE_ROTATION_ROTATE90, DXGI_MODE_ROTATION_ROTATE180,
    DXGI_MODE_ROTATION_ROTATE270, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
    IDXGIAdapter1, IDXGIFactory1, IDXGIOutput5, IDXGIOutput6, IDXGIOutputDuplication,
};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, HMONITOR, MONITORINFOEXW};
use windows::core::Interface;

use crate::{Image, PixelRect};

/// Reference scRGB 1.0 luminance in nits (Windows DWM scRGB specification).
const SCRGB_REFERENCE_NITS: f32 = 80.0;

/// Drop cached region-capture DXGI duplicators after this much inactivity so
/// idle BlueSnap sessions never hold Desktop Duplication open.
const CACHE_IDLE_TIMEOUT: Duration = Duration::from_secs(2);

/// How often continuous region capture re-checks Windows DisplayConfig HDR state
/// (avoids running 3 DisplayConfig syscalls 60 times per second during recording).
const DISPLAY_CONFIG_REFRESH: Duration = Duration::from_secs(1);

/// Shoulder start in SDR-normalized linear light (`0.60` linear ≈ `203/255` sRGB).
/// Shadows and midtones up to `0.60` stay 1:1 untouched; values above `0.60` follow a
/// C1-continuous rational roll-off in Rec.2020 space (`f(k) = k`, `f'(k) = 1`, `lim = 1`),
/// keeping SDR white crisp (~231/255) while preserving ~24 sRGB steps for 1x..35x HDR peaks.
const SHOULDER_KNEE: f32 = 0.60;
const SHOULDER_HEADROOM: f32 = 1.0 - SHOULDER_KNEE;

/// Fast-path query: returns `Some(sdr_white_scale)` iff `monitor` has Windows
/// Advanced Color (HDR/WCG) enabled according to `DisplayConfig`.
/// Returns `None` immediately on standard SDR displays so SDR capture stays
/// on zero-overhead GDI `BitBlt`.
fn query_display_config_hdr(monitor: HMONITOR) -> Option<f32> {
    unsafe {
        let mut mon_info: MONITORINFOEXW = zeroed();
        mon_info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        if !GetMonitorInfoW(monitor, &mut mon_info.monitorInfo).as_bool() {
            return None;
        }
        let target_device = mon_info.szDevice;

        let (mut path_count, mut mode_count) = (0u32, 0u32);
        if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut path_count, &mut mode_count)
            != ERROR_SUCCESS
            || path_count == 0
        {
            return None;
        }

        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); path_count as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); mode_count as usize];
        if QueryDisplayConfig(
            QDC_ONLY_ACTIVE_PATHS,
            &mut path_count,
            paths.as_mut_ptr(),
            &mut mode_count,
            modes.as_mut_ptr(),
            None,
        ) != ERROR_SUCCESS
        {
            return None;
        }
        paths.truncate(path_count as usize);

        for path in &paths {
            let mut source_name = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
                header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                    r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                    size: size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
                    adapterId: path.sourceInfo.adapterId,
                    id: path.sourceInfo.id,
                },
                ..Default::default()
            };
            if DisplayConfigGetDeviceInfo(&mut source_name.header) != 0 {
                continue;
            }
            if !wide_eq(&source_name.viewGdiDeviceName, &target_device) {
                continue;
            }

            let mut color_info = DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO {
                header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                    r#type: DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO,
                    size: size_of::<DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO>() as u32,
                    adapterId: path.targetInfo.adapterId,
                    id: path.targetInfo.id,
                },
                ..Default::default()
            };
            if DisplayConfigGetDeviceInfo(&mut color_info.header) != 0 {
                return None;
            }
            // Bit 1 of `DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO::Anonymous::value` is `advancedColorEnabled`.
            let advanced_enabled = (color_info.Anonymous.value & 0x2) != 0;
            if !advanced_enabled {
                return None;
            }

            let mut white_level = DISPLAYCONFIG_SDR_WHITE_LEVEL {
                header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                    r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL,
                    size: size_of::<DISPLAYCONFIG_SDR_WHITE_LEVEL>() as u32,
                    adapterId: path.targetInfo.adapterId,
                    id: path.targetInfo.id,
                },
                SDRWhiteLevel: 1000,
            };
            let sdr_scale = if DisplayConfigGetDeviceInfo(&mut white_level.header) == 0
                && white_level.SDRWhiteLevel >= 1000
            {
                (white_level.SDRWhiteLevel as f32 / 1000.0).clamp(1.0, 12.5)
            } else {
                1.0
            };
            return Some(sdr_scale);
        }
        None
    }
}

fn wide_eq(a: &[u16], b: &[u16]) -> bool {
    let a_len = a.iter().position(|&c| c == 0).unwrap_or(a.len());
    let b_len = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    a[..a_len] == b[..b_len]
}

struct StagingSurface {
    width: u32,
    height: u32,
    format: DXGI_FORMAT,
    texture: ID3D11Texture2D,
}

struct DuplicatorSession {
    monitor: isize,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    dupl: IDXGIOutputDuplication,
    rotation: DXGI_MODE_ROTATION,
    sdr_white_scale: f32,
    config_checked_at: Instant,
    last_used: Instant,
    /// Reused CPU-readable staging surface (avoids per-frame GPU allocation stalls).
    staging: Option<StagingSurface>,
    /// Last converted BGRX frame for zero-copy reuse when `AcquireNextFrame(0)`
    /// reports no desktop update (`DXGI_ERROR_WAIT_TIMEOUT`) during 60 fps recording.
    last_frame: Option<(PixelRect, Vec<u8>)>,
}

// SAFETY: `DuplicatorSession` is only accessed while holding the `REGION_CACHE` mutex;
// D3D11 immediate context + DXGI interfaces are safe to move between threads when externally synchronized.
unsafe impl Send for DuplicatorSession {}

impl DuplicatorSession {
    fn open(monitor: HMONITOR, sdr_white_scale: f32) -> anyhow::Result<Option<Self>> {
        // `IDXGIOutput5::DuplicateOutput1` requires Per-Monitor-V2 DPI awareness on the
        // calling thread; otherwise DXGI rejects it with `DXGI_ERROR_UNSUPPORTED`.
        super::with_per_monitor_dpi(|| unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1().context("CreateDXGIFactory1 failed")?;
            let mut adapter_index = 0u32;
            while let Ok(adapter) = factory.EnumAdapters1(adapter_index) {
                adapter_index += 1;
                let mut output_index = 0u32;
                while let Ok(output) = adapter.EnumOutputs(output_index) {
                    output_index += 1;
                    let Ok(desc) = output.GetDesc() else { continue };
                    if desc.Monitor != monitor {
                        continue;
                    }

                    // Only engage the HDR pipeline when the output is actually driving HDR10 (PQ/BT.2020),
                    // not non-HDR Windows 11 Auto Color Management (WCG/sRGB).
                    let Ok(output6) = output.cast::<IDXGIOutput6>() else { return Ok(None) };
                    let desc1 = output6.GetDesc1().context("IDXGIOutput6::GetDesc1 failed")?;
                    if desc1.ColorSpace != DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020 {
                        return Ok(None);
                    }

                    let (device, context) = create_d3d11_device(&adapter)?;
                    let output5: IDXGIOutput5 = output.cast().context("IDXGIOutput5 unavailable")?;
                    let formats = [DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_B8G8R8A8_UNORM];
                    let dupl = output5
                        .DuplicateOutput1(&device, 0, &formats)
                        .context("IDXGIOutput5::DuplicateOutput1 failed")?;
                    let dupl_desc = dupl.GetDesc();
                    let now = Instant::now();
                    return Ok(Some(Self {
                        monitor: monitor.0 as isize,
                        device,
                        context,
                        dupl,
                        rotation: dupl_desc.Rotation,
                        sdr_white_scale,
                        config_checked_at: now,
                        last_used: now,
                        staging: None,
                        last_frame: None,
                    }));
                }
            }
            Ok(None)
        })
    }

    fn ensure_staging(&mut self, width: u32, height: u32, format: DXGI_FORMAT) -> anyhow::Result<&ID3D11Texture2D> {
        let reuse = matches!(
            &self.staging,
            Some(s) if s.width == width && s.height == height && s.format == format
        );
        if !reuse {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: width,
                Height: height,
                MipLevels: 1,
                ArraySize: 1,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
            };
            let mut tex = None;
            unsafe {
                self.device
                    .CreateTexture2D(&desc, None, Some(&mut tex))
                    .context("CreateTexture2D (staging) failed")?;
            }
            self.staging = Some(StagingSurface {
                width,
                height,
                format,
                texture: tex.context("staging texture missing")?,
            });
        }
        Ok(&self.staging.as_ref().unwrap().texture)
    }

    /// Acquires a desktop frame and converts `crop` (or the whole monitor when `None`)
    /// directly from a reused staging texture.
    ///
    /// - When `wait_for_frame` is `true` (screenshots or initial recording frame), waits up
    ///   to 300 ms for DWM to deliver a populated desktop frame (`LastPresentTime != 0 ||
    ///   AccumulatedFrames > 0`), skipping initial empty acquires from a fresh duplicator.
    /// - When `wait_for_frame` is `false` (subsequent 60 fps recording frames), polls
    ///   non-blockingly (`timeout = 0`) and immediately returns the cached BGRX frame when
    ///   the desktop hasn't changed (`DXGI_ERROR_WAIT_TIMEOUT`).
    /// - When `save_cache` is `true`, saves the converted BGRX frame for reuse on timeouts.
    fn capture(
        &mut self,
        crop: Option<PixelRect>,
        wait_for_frame: bool,
        save_cache: bool,
        adaptive_peak: bool,
    ) -> anyhow::Result<Image> {
        unsafe {
            let max_attempts = if wait_for_frame { 6 } else { 1 };
            let timeout_ms = if wait_for_frame { 50 } else { 0 };
            for _attempt in 0..max_attempts {
                let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
                let mut resource = None;
                match self.dupl.AcquireNextFrame(timeout_ms, &mut info, &mut resource) {
                    Ok(()) => {
                        let has_image = info.LastPresentTime != 0 || info.AccumulatedFrames > 0;
                        let copy_meta = if has_image {
                            (|| -> anyhow::Result<(PixelRect, u32, u32, DXGI_FORMAT, bool)> {
                                let res = resource.context("AcquireNextFrame returned no resource")?;
                                let src: ID3D11Texture2D =
                                    res.cast().context("desktop resource is not Texture2D")?;
                                let mut desc = D3D11_TEXTURE2D_DESC::default();
                                src.GetDesc(&mut desc);
                                let (tex_w, tex_h) = (desc.Width, desc.Height);
                                let (desk_w, desk_h) = desktop_dims(tex_w, tex_h, self.rotation);
                                let region = match crop {
                                    Some(r) => {
                                        anyhow::ensure!(
                                            r.x >= 0
                                                && r.y >= 0
                                                && r.width > 0
                                                && r.height > 0
                                                && (r.x + r.width) as u32 <= desk_w
                                                && (r.y + r.height) as u32 <= desk_h,
                                            "capture region out of monitor bounds"
                                        );
                                        r
                                    }
                                    None => PixelRect { x: 0, y: 0, width: desk_w as i32, height: desk_h as i32 },
                                };
                                let sub_copy = self.rotation == DXGI_MODE_ROTATION_IDENTITY;
                                let (stage_w, stage_h) = if sub_copy {
                                    (region.width as u32, region.height as u32)
                                } else {
                                    (tex_w, tex_h)
                                };
                                let staging = self.ensure_staging(stage_w, stage_h, desc.Format)?.clone();
                                if sub_copy && (stage_w != tex_w || stage_h != tex_h) {
                                    let src_box = D3D11_BOX {
                                        left: region.x as u32,
                                        top: region.y as u32,
                                        front: 0,
                                        right: (region.x + region.width) as u32,
                                        bottom: (region.y + region.height) as u32,
                                        back: 1,
                                    };
                                    self.context.CopySubresourceRegion(
                                        &staging,
                                        0,
                                        0,
                                        0,
                                        0,
                                        &src,
                                        0,
                                        Some(&src_box),
                                    );
                                } else {
                                    self.context.CopyResource(&staging, &src);
                                }
                                Ok((region, stage_w, stage_h, desc.Format, sub_copy))
                            })()
                        } else {
                            Ok((PixelRect { x: 0, y: 0, width: 0, height: 0 }, 0, 0, DXGI_FORMAT::default(), true))
                        };
                        if has_image {
                            let (region, stage_w, stage_h, format, sub_copy) = match copy_meta {
                                Ok(m) => m,
                                Err(e) => {
                                    let _ = self.dupl.ReleaseFrame();
                                    return Err(e);
                                }
                            };
                            let staging = &self.staging.as_ref().unwrap().texture;
                            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                            let map_res = self.context.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped));
                            let _ = self.dupl.ReleaseFrame();
                            map_res.context("ID3D11DeviceContext::Map failed")?;
                            let pitch = mapped.RowPitch as usize;
                            let bytes = std::slice::from_raw_parts(mapped.pData.cast::<u8>(), pitch * stage_h as usize);
                            let convert_region = if sub_copy {
                                PixelRect { x: 0, y: 0, width: region.width, height: region.height }
                            } else {
                                region
                            };
                            let convert_rot = if sub_copy { DXGI_MODE_ROTATION_IDENTITY } else { self.rotation };
                            let image = convert_surface(
                                bytes,
                                pitch,
                                stage_w,
                                stage_h,
                                format,
                                convert_rot,
                                convert_region,
                                self.sdr_white_scale,
                                adaptive_peak,
                            );
                            self.context.Unmap(staging, 0);
                            let image = image?;
                            self.last_used = Instant::now();
                            if save_cache {
                                self.last_frame = Some((region, image.bgrx.clone()));
                            }
                            return Ok(image);
                        }
                        let _ = self.dupl.ReleaseFrame();

                        if !wait_for_frame && let Some(cached) = self.reuse_cached_frame(crop) {
                            self.last_used = Instant::now();
                            return Ok(cached);
                        }
                    }
                    Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => {
                        if !wait_for_frame && let Some(cached) = self.reuse_cached_frame(crop) {
                            self.last_used = Instant::now();
                            return Ok(cached);
                        }
                        if !wait_for_frame {
                            bail!("DXGI desktop duplication timed out before first frame");
                        }
                    }
                    Err(e) => {
                        return Err(anyhow::Error::new(e).context("AcquireNextFrame failed"));
                    }
                }
            }
            bail!("DXGI desktop duplication did not produce a populated desktop frame");
        }
    }

    fn reuse_cached_frame(&self, crop: Option<PixelRect>) -> Option<Image> {
        let (cached_rect, cached_bgrx) = self.last_frame.as_ref()?;
        match crop {
            Some(r) if r.width == cached_rect.width && r.height == cached_rect.height => Some(Image {
                width: r.width as u32,
                height: r.height as u32,
                bgrx: cached_bgrx.clone(),
            }),
            None => Some(Image {
                width: cached_rect.width as u32,
                height: cached_rect.height as u32,
                bgrx: cached_bgrx.clone(),
            }),
            _ => None,
        }
    }
}

fn create_d3d11_device(adapter: &IDXGIAdapter1) -> anyhow::Result<(ID3D11Device, ID3D11DeviceContext)> {
    unsafe {
        let levels = [D3D_FEATURE_LEVEL_11_0];
        let mut device = None;
        let mut context = None;
        D3D11CreateDevice(
            adapter,
            D3D_DRIVER_TYPE_UNKNOWN,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&levels),
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )
        .context("D3D11CreateDevice failed")?;
        Ok((device.context("missing D3D11 device")?, context.context("missing D3D11 context")?))
    }
}

fn desktop_dims(tex_w: u32, tex_h: u32, rot: DXGI_MODE_ROTATION) -> (u32, u32) {
    if rot == DXGI_MODE_ROTATION_ROTATE90 || rot == DXGI_MODE_ROTATION_ROTATE270 {
        (tex_h, tex_w)
    } else {
        (tex_w, tex_h)
    }
}

/// Maps desktop-oriented pixel `(dx, dy)` to native surface pixel `(sx, sy)`.
#[inline]
fn map_rotation(dx: u32, dy: u32, tex_w: u32, tex_h: u32, rot: DXGI_MODE_ROTATION) -> (u32, u32) {
    if rot == DXGI_MODE_ROTATION_ROTATE90 {
        (dy, tex_h - 1 - dx)
    } else if rot == DXGI_MODE_ROTATION_ROTATE180 {
        (tex_w - 1 - dx, tex_h - 1 - dy)
    } else if rot == DXGI_MODE_ROTATION_ROTATE270 {
        (tex_w - 1 - dy, dx)
    } else {
        (dx, dy)
    }
}

#[allow(clippy::too_many_arguments)]
fn convert_surface(
    src: &[u8],
    pitch: usize,
    tex_w: u32,
    tex_h: u32,
    format: DXGI_FORMAT,
    rotation: DXGI_MODE_ROTATION,
    region: PixelRect,
    sdr_white_scale: f32,
    adaptive_peak: bool,
) -> anyhow::Result<Image> {
    let (w, h) = (region.width as u32, region.height as u32);
    if format == DXGI_FORMAT_R16G16B16A16_FLOAT {
        let bgrx = convert_fp16_scrgb_to_bgrx(src, pitch, tex_w, tex_h, rotation, region, sdr_white_scale, adaptive_peak);
        return Ok(Image { width: w, height: h, bgrx });
    }
    if format == DXGI_FORMAT_B8G8R8A8_UNORM || format == DXGI_FORMAT_B8G8R8X8_UNORM {
        let mut bgrx = vec![0u8; w as usize * h as usize * 4];
        if rotation == DXGI_MODE_ROTATION_IDENTITY {
            let row_bytes = w as usize * 4;
            let x_off = region.x as usize * 4;
            for y in 0..h as usize {
                let s_off = (region.y as usize + y) * pitch + x_off;
                bgrx[y * row_bytes..(y + 1) * row_bytes].copy_from_slice(&src[s_off..s_off + row_bytes]);
            }
        } else {
            for y in 0..h {
                for x in 0..w {
                    let (sx, sy) = map_rotation(region.x as u32 + x, region.y as u32 + y, tex_w, tex_h, rotation);
                    let s_off = sy as usize * pitch + sx as usize * 4;
                    let d_off = (y * w + x) as usize * 4;
                    bgrx[d_off..d_off + 4].copy_from_slice(&src[s_off..s_off + 4]);
                }
            }
        }
        return Ok(Image { width: w, height: h, bgrx });
    }
    bail!("unsupported DXGI capture format: {format:?}");
}

/// Drops any cached region/recording `IDXGIOutputDuplication` session.
///
/// Windows DXGI only allows one `IDXGIOutputDuplication` per output per process,
/// so the cached session MUST be dropped before opening a fresh duplicator (e.g.
/// when starting a new screenshot overlay or reopening after idle timeout/recording end).
pub(crate) fn release_cached_duplicator() {
    if let Some(cache) = REGION_CACHE.get() {
        *cache.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

/// Captures the full HDR monitor once (creating and immediately dropping Desktop
/// Duplication so idle BlueSnap never holds GPU capture sessions open).
///
/// Returns `Ok(None)` if the monitor is not in HDR mode (caller should use GDI `BitBlt`).
pub(super) fn capture_monitor_if_hdr(monitor: isize, exp_w: u32, exp_h: u32) -> anyhow::Result<Option<Image>> {
    // Release any leftover region/recording duplicator first; otherwise DXGI rejects
    // a second DuplicateOutput1 on the same output from the same process.
    release_cached_duplicator();
    let hmon = HMONITOR(monitor as *mut _);
    let Some(sdr_scale) = query_display_config_hdr(hmon) else {
        return Ok(None);
    };
    let Some(mut session) = DuplicatorSession::open(hmon, sdr_scale)? else {
        return Ok(None);
    };
    let image = session.capture(None, true, false, true)?;
    if image.width != exp_w || image.height != exp_h {
        bail!("DXGI capture size {}x{} did not match monitor {}x{}", image.width, image.height, exp_w, exp_h);
    }
    log::debug!(
        "captured HDR monitor {}x{} via DXGI (sdr_white={} nits)",
        image.width,
        image.height,
        (session.sdr_white_scale * SCRGB_REFERENCE_NITS).round(),
    );
    Ok(Some(image))
}

static REGION_CACHE: OnceLock<Mutex<Option<DuplicatorSession>>> = OnceLock::new();

/// Captures a region of an HDR monitor for scrolling screenshots or live recording.
/// Reuses the `IDXGIOutputDuplication` session, staging texture, DisplayConfig query,
/// and unchanged frames so 60 fps 4K recording stays fast and smooth.
///
/// Returns `Ok(None)` if the monitor is not in HDR mode (caller should use GDI `BitBlt`).
pub(super) fn capture_region_if_hdr(monitor: isize, rect: PixelRect) -> anyhow::Result<Option<Image>> {
    let hmon = HMONITOR(monitor as *mut _);
    let cache = REGION_CACHE.get_or_init(|| Mutex::new(None));
    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());

    // Refresh DisplayConfig only on session creation or once per second while recording.
    let need_config = match guard.as_ref() {
        Some(s) => {
            s.monitor != monitor
                || s.last_used.elapsed() > CACHE_IDLE_TIMEOUT
                || s.config_checked_at.elapsed() >= DISPLAY_CONFIG_REFRESH
        }
        None => true,
    };

    if need_config {
        let Some(sdr_scale) = query_display_config_hdr(hmon) else {
            *guard = None;
            return Ok(None);
        };
        let reopen = match guard.as_mut() {
            Some(s) if s.monitor == monitor && s.last_used.elapsed() <= CACHE_IDLE_TIMEOUT => {
                s.sdr_white_scale = sdr_scale;
                s.config_checked_at = Instant::now();
                false
            }
            _ => true,
        };
        if reopen {
            // Drop the existing IDXGIOutputDuplication BEFORE calling DuplicateOutput1,
            // because DXGI forbids two duplicators on the same output in one process.
            *guard = None;
            *guard = DuplicatorSession::open(hmon, sdr_scale)?;
        }
    }

    let Some(session) = guard.as_mut() else {
        return Ok(None);
    };

    let first_frame = session.last_frame.is_none();
    match session.capture(Some(rect), first_frame, true, false) {
        Ok(image) => Ok(Some(image)),
        Err(err) => {
            let is_access_lost = err
                .chain()
                .any(|c| c.downcast_ref::<windows::core::Error>().is_some_and(|e| e.code() == DXGI_ERROR_ACCESS_LOST));
            let sdr_scale = session.sdr_white_scale;
            *guard = None;
            if is_access_lost {
                *guard = DuplicatorSession::open(hmon, sdr_scale)?;
                if let Some(reopened) = guard.as_mut() {
                    return Ok(Some(reopened.capture(Some(rect), true, true, false)?));
                }
                return Ok(None);
            }
            Err(err)
        }
    }
}

/// Captures a window rectangle on an HDR display (used by `record_window` so recording
/// an HDR Chrome/game window doesn't fall back to washed-out GDI `PrintWindow`).
/// Handles windows that extend slightly past the monitor edges by clipping to the
/// visible monitor bounds and padding off-screen margins with opaque black.
pub(super) fn capture_window_rect_if_hdr(
    monitor: isize,
    rect: PixelRect,
    display_w: i32,
    display_h: i32,
) -> anyhow::Result<Option<Image>> {
    if rect.width <= 0 || rect.height <= 0 || display_w <= 0 || display_h <= 0 {
        return Ok(None);
    }
    let vis_left = rect.x.max(0);
    let vis_top = rect.y.max(0);
    let vis_right = (rect.x + rect.width).min(display_w);
    let vis_bottom = (rect.y + rect.height).min(display_h);
    if vis_right <= vis_left || vis_bottom <= vis_top {
        return Ok(None);
    }
    let vis = PixelRect {
        x: vis_left,
        y: vis_top,
        width: vis_right - vis_left,
        height: vis_bottom - vis_top,
    };
    let Some(captured) = capture_region_if_hdr(monitor, vis)? else {
        return Ok(None);
    };
    if vis == rect {
        return Ok(Some(captured));
    }
    let (w, h) = (rect.width as usize, rect.height as usize);
    let mut bgrx = vec![0u8; w * h * 4];
    let dst_x = (vis.x - rect.x) as usize;
    let dst_y = (vis.y - rect.y) as usize;
    let copy_row = vis.width as usize * 4;
    for y in 0..vis.height as usize {
        let s_off = y * copy_row;
        let d_off = ((dst_y + y) * w + dst_x) * 4;
        bgrx[d_off..d_off + copy_row].copy_from_slice(&captured.bgrx[s_off..s_off + copy_row]);
    }
    Ok(Some(Image { width: rect.width as u32, height: rect.height as u32, bgrx }))
}

// ============================================================================
// HDR (scRGB FP16) -> SDR (sRGB BGRX8) Color Pipeline
// ============================================================================

/// IEEE 754 binary16 (half-precision float) to `f32`.
/// Non-finite values (`NaN`, `±Inf`) are mapped to `0.0`.
#[inline]
pub(crate) fn f16_to_f32(bits: u16) -> f32 {
    let sign = ((bits & 0x8000) as u32) << 16;
    let exp = ((bits >> 10) & 0x1F) as u32;
    let mant = (bits & 0x03FF) as u32;

    let out_bits = match exp {
        0 => {
            if mant == 0 {
                sign
            } else {
                // Subnormal binary16: normalize to binary32.
                let shift = mant.leading_zeros() - 21; // 1..=10
                let norm_exp = (127 - 14 - shift) << 23;
                let norm_mant = ((mant << shift) & 0x03FF) << 13;
                sign | norm_exp | norm_mant
            }
        }
        31 => return 0.0, // Inf or NaN -> safe 0.0
        _ => sign | ((exp + (127 - 15)) << 23) | (mant << 13),
    };
    f32::from_bits(out_bits)
}

/// Rec.2020 C1 rational shoulder tone mapper for Windows scRGB FP16 frames.
///
/// - Normalizes linear scRGB by the monitor's Windows SDR white scale (`sdr_white_scale`).
/// - Converts to Rec.2020 linear space so wide-gamut HDR colors with negative scRGB
///   channels keep their true saturation.
/// - Leaves tones `<= SHOULDER_KNEE` (`0.60` linear ≈ `203/255` sRGB) 1:1 untouched, and
///   rolls off HDR highlights smoothly into `[0.60, 1.0]` with C1 continuity (`f(k) = k`,
///   `f'(k) = 1.0`) and zero `powf` overhead before converting back to Rec.709 / sRGB.
#[derive(Clone, Copy)]
struct ToneMapper {
    inv_sdr_scale: f32,
    /// When `false` (pure SDR frame on an HDR desktop), clamps directly to `[0, 1]`
    /// so SDR white stays exact `255/255`.
    active: bool,
}

impl ToneMapper {
    fn new(sdr_white_scale: f32, has_hdr_highlights: bool) -> Self {
        Self { inv_sdr_scale: 1.0 / sdr_white_scale.max(1.0), active: has_hdr_highlights }
    }

    /// Maps linear scRGB `(r_raw, g_raw, b_raw)` (where `1.0 = 80 nits`) into
    /// display-referred linear sRGB `[0.0, 1.0]^3`.
    ///
    /// Tone mapping runs in Rec.2020 linear space (matching OBS Studio / ITU-R BT.2408)
    /// so wide-gamut HDR colors with negative scRGB channels keep their true saturation
    /// instead of getting crushed before tone mapping.
    #[inline]
    fn map_rgb(self, r_raw: f32, g_raw: f32, b_raw: f32) -> [f32; 3] {
        let r = r_raw * self.inv_sdr_scale;
        let g = g_raw * self.inv_sdr_scale;
        let b = b_raw * self.inv_sdr_scale;

        if !self.active {
            return [r.clamp(0.0, 1.0), g.clamp(0.0, 1.0), b.clamp(0.0, 1.0)];
        }

        // Convert linear scRGB (Rec.709 primaries) -> linear Rec.2020 so valid wide-gamut
        // HDR colors are non-negative during tone mapping.
        let r20 = (0.6274039 * r + 0.329_283 * g + 0.0433131 * b).max(0.0);
        let g20 = (0.0690973 * r + 0.9195404 * g + 0.0113623 * b).max(0.0);
        let b20 = (0.0163914 * r + 0.0880133 * g + 0.8955953 * b).max(0.0);

        let max_c = r20.max(g20).max(b20);
        if max_c <= 0.0 {
            return [0.0, 0.0, 0.0];
        }
        let (tr, tg, tb) = if max_c <= SHOULDER_KNEE {
            (r20, g20, b20)
        } else {
            // Hue-preserving C1 rational highlight shoulder: f(k) = k, f'(k) = 1, lim = 1.
            let u = max_c - SHOULDER_KNEE;
            let out_max = SHOULDER_KNEE + SHOULDER_HEADROOM * (u / (u + SHOULDER_HEADROOM));
            let scale = out_max / max_c;
            (r20 * scale, g20 * scale, b20 * scale)
        };

        // Convert back linear Rec.2020 -> linear Rec.709 / sRGB.
        let r709 = 1.660_491 * tr - 0.5876411 * tg - 0.0728499 * tb;
        let g709 = -0.1245505 * tr + 1.1328999 * tg - 0.0083494 * tb;
        let b709 = -0.0181508 * tr - 0.1005789 * tg + 1.1187297 * tb;
        [r709.clamp(0.0, 1.0), g709.clamp(0.0, 1.0), b709.clamp(0.0, 1.0)]
    }
}

/// 4096-entry linear `[0, 1]` -> 8-bit sRGB lookup table (exact to ±0 LSB, 4 KB fits in L1).
const SRGB_LUT_LEN: usize = 4096;

fn srgb_lut() -> &'static [u8; SRGB_LUT_LEN + 1] {
    static LUT: OnceLock<[u8; SRGB_LUT_LEN + 1]> = OnceLock::new();
    LUT.get_or_init(|| {
        let mut table = [0u8; SRGB_LUT_LEN + 1];
        for (i, slot) in table.iter_mut().enumerate() {
            let v = i as f32 / SRGB_LUT_LEN as f32;
            let s = if v <= 0.0031308 { 12.92 * v } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 };
            *slot = (s * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
        }
        table
    })
}

#[inline]
fn linear_to_srgb_u8(v: f32, lut: &[u8; SRGB_LUT_LEN + 1]) -> u8 {
    let idx = (v.clamp(0.0, 1.0) * SRGB_LUT_LEN as f32 + 0.5) as usize;
    lut[idx.min(SRGB_LUT_LEN)]
}

#[inline]
fn read_fp16_rgb(src: &[u8], offset: usize) -> (f32, f32, f32) {
    let r = f16_to_f32(u16::from_le_bytes([src[offset], src[offset + 1]]));
    let g = f16_to_f32(u16::from_le_bytes([src[offset + 2], src[offset + 3]]));
    let b = f16_to_f32(u16::from_le_bytes([src[offset + 4], src[offset + 5]]));
    (r, g, b)
}

/// Fast sub-sampled check for whether the captured FP16 surface actually contains
/// HDR highlights brighter than SDR paper white (`> 1.05 * sdr_white_scale`).
fn has_hdr_highlights(
    src: &[u8],
    pitch: usize,
    tex_w: u32,
    tex_h: u32,
    rotation: DXGI_MODE_ROTATION,
    region: PixelRect,
    sdr_white_scale: f32,
) -> bool {
    let threshold = sdr_white_scale * 1.05;
    let (w, h) = (region.width as u32, region.height as u32);
    let step = if (w as u64 * h as u64) > 256_000 { 4 } else { 1 };
    if rotation == DXGI_MODE_ROTATION_IDENTITY {
        let mut y = 0u32;
        while y < h {
            let row_off = (region.y as u32 + y) as usize * pitch + region.x as usize * 8;
            let mut x = 0u32;
            while x < w {
                let (r, g, b) = read_fp16_rgb(src, row_off + x as usize * 8);
                if r > threshold || g > threshold || b > threshold {
                    return true;
                }
                x += step;
            }
            y += step;
        }
    } else {
        let mut y = 0u32;
        while y < h {
            let mut x = 0u32;
            while x < w {
                let (sx, sy) = map_rotation(region.x as u32 + x, region.y as u32 + y, tex_w, tex_h, rotation);
                let (r, g, b) = read_fp16_rgb(src, sy as usize * pitch + sx as usize * 8);
                if r > threshold || g > threshold || b > threshold {
                    return true;
                }
                x += step;
            }
            y += step;
        }
    }
    false
}

#[allow(clippy::too_many_arguments)]
fn convert_fp16_scrgb_to_bgrx(
    src: &[u8],
    pitch: usize,
    tex_w: u32,
    tex_h: u32,
    rotation: DXGI_MODE_ROTATION,
    region: PixelRect,
    sdr_white_scale: f32,
    adaptive_peak: bool,
) -> Vec<u8> {
    let (w, h) = (region.width as u32, region.height as u32);
    let use_shoulder = if adaptive_peak {
        has_hdr_highlights(src, pitch, tex_w, tex_h, rotation, region, sdr_white_scale)
    } else {
        true
    };
    let mapper = ToneMapper::new(sdr_white_scale, use_shoulder);
    let lut = srgb_lut();
    let row_bytes = w as usize * 4;
    let mut out = vec![0u8; row_bytes * h as usize];

    let threads = if out.len() < (1 << 20) {
        1
    } else {
        std::thread::available_parallelism().map_or(1, |n| n.get()).min(8)
    };
    let rows_per_band = (h as usize).div_ceil(threads).max(1);
    let band_bytes = rows_per_band * row_bytes;

    std::thread::scope(|scope| {
        for (band_idx, band) in out.chunks_mut(band_bytes).enumerate() {
            let y_start = (band_idx * rows_per_band) as u32;
            let band_rows = (band.len() / row_bytes) as u32;
            scope.spawn(move || {
                if rotation == DXGI_MODE_ROTATION_IDENTITY {
                    for dy in 0..band_rows {
                        let sy = (region.y as u32 + y_start + dy) as usize;
                        let src_row = sy * pitch + region.x as usize * 8;
                        let dst_row = dy as usize * row_bytes;
                        for x in 0..w as usize {
                            let (r, g, b) = read_fp16_rgb(src, src_row + x * 8);
                            let [lr, lg, lb] = mapper.map_rgb(r, g, b);
                            let d = dst_row + x * 4;
                            band[d] = linear_to_srgb_u8(lb, lut);
                            band[d + 1] = linear_to_srgb_u8(lg, lut);
                            band[d + 2] = linear_to_srgb_u8(lr, lut);
                            band[d + 3] = 255;
                        }
                    }
                } else {
                    for dy in 0..band_rows {
                        let out_y = region.y as u32 + y_start + dy;
                        let dst_row = dy as usize * row_bytes;
                        for x in 0..w {
                            let (sx, sy) = map_rotation(region.x as u32 + x, out_y, tex_w, tex_h, rotation);
                            let (r, g, b) = read_fp16_rgb(src, sy as usize * pitch + sx as usize * 8);
                            let [lr, lg, lb] = mapper.map_rgb(r, g, b);
                            let d = dst_row + x as usize * 4;
                            band[d] = linear_to_srgb_u8(lb, lut);
                            band[d + 1] = linear_to_srgb_u8(lg, lut);
                            band[d + 2] = linear_to_srgb_u8(lr, lut);
                            band[d + 3] = 255;
                        }
                    }
                }
            });
        }
    });

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn f16_decodes_normals_subnormals_negatives_and_non_finite() {
        assert_eq!(f16_to_f32(0x0000), 0.0);
        assert_eq!(f16_to_f32(0x8000), -0.0);
        assert_eq!(f16_to_f32(0x3C00), 1.0);
        assert_eq!(f16_to_f32(0xBC00), -1.0);
        assert_eq!(f16_to_f32(0x3800), 0.5);
        assert_eq!(f16_to_f32(0x4200), 3.0);
        assert_eq!(f16_to_f32(0x4A40), 12.5);
        let sub = f16_to_f32(0x0001);
        assert!((sub - 2.0f32.powi(-24)).abs() < 1e-10);
        assert_eq!(f16_to_f32(0x7C00), 0.0);
        assert_eq!(f16_to_f32(0xFC00), 0.0);
        assert_eq!(f16_to_f32(0x7E00), 0.0);
    }

    #[test]
    fn pure_sdr_content_on_hdr_desktop_maps_exact_one_to_one() {
        let mapper = ToneMapper::new(3.5, false);
        let lut = srgb_lut();
        let white = mapper.map_rgb(3.5, 3.5, 3.5);
        assert_eq!(linear_to_srgb_u8(white[0], lut), 255);
        let mid_lin = ((128.0 / 255.0 + 0.055) / 1.055f32).powf(2.4);
        let mid = mapper.map_rgb(mid_lin * 3.5, mid_lin * 3.5, mid_lin * 3.5);
        assert!((linear_to_srgb_u8(mid[0], lut) as i32 - 128).abs() <= 1);
    }

    #[test]
    fn hdr_shoulder_preserves_midtones_and_separates_high_nit_hdr_highlights() {
        // 280-nit SDR desktop (scale = 3.5) with active HDR content up to 9900 nits.
        let mapper = ToneMapper::new(3.5, true);
        let lut = srgb_lut();

        // Midtones up to 60% SDR (168 nits = 2.1 scRGB) stay 100% untouched.
        let mid = mapper.map_rgb(2.1, 2.1, 2.1);
        assert!((mid[0] - 0.6).abs() < 1e-4);

        // SDR white (280 nits = 3.5 scRGB) maps cleanly to ~231/255, leaving ~24 sRGB levels
        // of tonal separation for bright 1x..35x HDR video peaks.
        let sdr_white = mapper.map_rgb(3.5, 3.5, 3.5);
        let sdr_white_u8 = linear_to_srgb_u8(sdr_white[0], lut);
        assert!(sdr_white_u8 >= 228, "SDR white should stay bright, got {sdr_white_u8}");

        // Monotonic, well-separated highlight roll-off across real YouTube HDR levels:
        // 280 < 771 (2.75x) < 1396 (5x) < 9900 (35x) nits.
        let h771 = mapper.map_rgb(9.633, 9.633, 9.633)[0];
        let h1396 = mapper.map_rgb(17.45, 17.45, 17.45)[0];
        let h9900 = mapper.map_rgb(123.75, 123.75, 123.75)[0];
        assert!(sdr_white[0] < h771 && h771 < h1396 && h1396 < h9900 && h9900 <= 1.0);
        assert!(
            linear_to_srgb_u8(h1396, lut) - sdr_white_u8 >= 18,
            "HDR highlights should keep rich tonal separation above SDR white"
        );
    }

    #[test]
    fn negative_scrgb_wide_gamut_colors_preserve_saturation_in_rec2020() {
        let mapper = ToneMapper::new(1.0, true);
        let out = mapper.map_rgb(1.2, -0.1, 0.05);
        for c in out {
            assert!((0.0..=1.0).contains(&c), "channel out of gamut: {out:?}");
        }
        // Vivid Rec.2020 red stays bright red instead of collapsing to dark grey.
        assert!(out[0] > 0.8 && out[0] > out[2] && out[2] > out[1], "unexpected color: {out:?}");
    }

    #[test]
    #[ignore = "probes live Windows monitor HDR state and DXGI capture"]
    fn live_hdr_capture_probe() {
        use windows::Win32::Foundation::POINT;
        use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTOPRIMARY, MonitorFromPoint};
        crate::windows::with_per_monitor_dpi(|| {
            let hmon = unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) };
            let dc_sdr = query_display_config_hdr(hmon);
            println!("DisplayConfig advancedColorEnabled / sdr_white_scale = {dc_sdr:?}");
            if let Some(scale) = dc_sdr {
                let t0 = Instant::now();
                match DuplicatorSession::open(hmon, scale) {
                    Ok(Some(mut sess)) => {
                        println!(
                            "DXGI HDR opened in {:?}: sdr_white={} nits, rot={:?}",
                            t0.elapsed(),
                            sess.sdr_white_scale * SCRGB_REFERENCE_NITS,
                            sess.rotation
                        );
                        let t1 = Instant::now();
                        let img = sess.capture(None, true, false, true).expect("capture failed");
                        println!("Captured {}x{} in {:?}", img.width, img.height, t1.elapsed());
                        let non_zero = img.bgrx.as_chunks::<4>().0.iter().filter(|p| p[0] != 0 || p[1] != 0 || p[2] != 0).count();
                        println!("Non-black pixels: {non_zero} / {}", img.width as usize * img.height as usize);
                        drop(sess);
                        // Verify consecutive recording -> screenshot -> recording -> idle reopen all succeed
                        // without hitting DXGI's single-duplicator-per-process limit.
                        let crop = PixelRect { x: 0, y: 0, width: 640, height: 360 };
                        let r1 = capture_region_if_hdr(hmon.0 as isize, crop).expect("recording 1 failed");
                        assert!(r1.is_some(), "recording 1 should use DXGI HDR");
                        let m2 = capture_monitor_if_hdr(hmon.0 as isize, img.width, img.height)
                            .expect("overlay 2 failed");
                        assert!(m2.is_some(), "overlay 2 should use DXGI HDR");
                        let r2 = capture_region_if_hdr(hmon.0 as isize, crop).expect("recording 2 failed");
                        assert!(r2.is_some(), "recording 2 should use DXGI HDR");
                        std::thread::sleep(CACHE_IDLE_TIMEOUT + Duration::from_millis(100));
                        let r3 = capture_region_if_hdr(hmon.0 as isize, crop).expect("recording 3 reopen failed");
                        assert!(r3.is_some(), "recording 3 reopen should use DXGI HDR");
                        release_cached_duplicator();
                        println!("Consecutive rec1 -> overlay2 -> rec2 -> idle-reopen rec3 DXGI HDR handoff: OK");
                    }
                    Ok(None) => println!("DXGI output is not in HDR10 color space (e.g. WCG/ACM only)"),
                    Err(e) => panic!("DXGI open failed: {e:#}"),
                }
            }
        });
    }
}
