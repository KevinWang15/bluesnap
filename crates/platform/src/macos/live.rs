//! Native screen and camera inputs. Only the camera may move from preview to recording.
//! The Objective-C delegates retain the latest sample on their own queues.

use std::{ffi::c_void, ptr::NonNull};

use anyhow::{Context, Result, ensure};

use crate::{Image, PixelRect, recording::Target};

unsafe extern "C" {
    fn bluesnap_screen_open(
        display: u32,
        window: u32,
        x: i32,
        y: i32,
        width: u32,
        height: u32,
        scale: f64,
        fps: u32,
        exclude: *const u32,
        count: usize,
    ) -> *mut c_void;
    fn bluesnap_camera_access() -> bool;
    fn bluesnap_camera_open() -> *mut c_void;
    fn bluesnap_video_read(handle: *mut c_void, dst: *mut u8, width: u32, height: u32) -> bool;
    fn bluesnap_video_close(handle: *mut c_void);
}

struct Input(NonNull<c_void>);

impl Input {
    fn read(&mut self, image: &mut Image) -> Result<bool> {
        let len = (image.width as usize)
            .checked_mul(image.height as usize)
            .and_then(|n| n.checked_mul(4))
            .context("Invalid capture size")?;
        image.bgrx.resize(len, 0);
        // SAFETY: this input owns a retained handle. The buffer above and
        // the bridge use the same current width * height * 4 byte length.
        Ok(unsafe { bluesnap_video_read(self.0.as_ptr(), image.bgrx.as_mut_ptr(), image.width, image.height) })
    }
}

impl Drop for Input {
    fn drop(&mut self) {
        // SAFETY: transfer our only retained reference back to the bridge.
        unsafe { bluesnap_video_close(self.0.as_ptr()) }
    }
}

pub(crate) struct Stream(Input);

impl Stream {
    pub(crate) fn open(target: &Target, exclude: &[u32], fps: u32) -> Result<Option<Self>> {
        // Until macOS 14, independent window streams include the drop shadow.
        // Keep the exact selection bounds on those systems with Quartz.
        if !objc2::available!(macos = 12.3) || (target.window.is_some() && !objc2::available!(macos = 14.0)) {
            return Ok(None);
        }
        let r = target.rect;
        let display = &target.display;
        ensure!(fps > 0 && display.scale_factor > 0., "Invalid recording configuration");
        let window = match target.window {
            Some(w) => {
                ensure!(w.window_id != 0, "The selected window is unavailable");
                w.window_id
            }
            None => 0,
        };
        // SAFETY: the bridge reads the exclusion slice synchronously and
        // returns either null or a retained Objective-C object.
        let raw = unsafe {
            bluesnap_screen_open(
                display.id.try_into()?,
                window,
                r.x,
                r.y,
                r.width.try_into()?,
                r.height.try_into()?,
                f64::from(display.scale_factor),
                fps,
                exclude.as_ptr(),
                exclude.len(),
            )
        };
        let input = NonNull::new(raw).context(
            "Could not start ScreenCaptureKit. Check Screen Recording access and that the source is still available.",
        )?;
        Ok(Some(Self(Input(input))))
    }

    pub(crate) fn read(&mut self, target: &Target, image: &mut Image) -> Result<PixelRect> {
        let mut rect = target.rect;
        if let Some(window) = target.window {
            let p = super::window_origin(&window).context("The recorded window closed or changed size")?;
            let display = &target.display;
            let scale = f64::from(display.scale_factor);
            rect.x = ((p.x - display.bounds.x) * scale).round() as i32;
            rect.y = ((p.y - display.bounds.y) * scale).round() as i32;
        }
        ensure!(self.0.read(image)?, "Screen sharing ended or the video format changed");
        Ok(rect)
    }
}

/// Camera pixels are reused while the screen refreshes faster than the camera.
pub struct Camera {
    input: Input,
    image: Image,
}

// SAFETY: The preview worker relinquishes the sole handle before the
// recording worker uses it. Its AVCaptureSession has no UI or thread-bound
// objects. The delegate protects shared frames with NSCondition, and all
// reads, resizes and teardown are serialized by exclusive Rust ownership.
unsafe impl Send for Camera {}

impl Camera {
    pub fn open(edge: u32, active: impl FnOnce() -> bool) -> Result<Self> {
        ensure!(edge > 0, "Empty camera overlay");
        // SAFETY: the synchronous permission check takes no pointers.
        let granted = unsafe { bluesnap_camera_access() };
        ensure!(granted, "Allow BlueSnap under System Settings → Privacy & Security → Camera and try again.");
        // The user may have closed setup while macOS was asking permission.
        ensure!(active(), "Camera preview closed");
        // SAFETY: the bridge transfers one retained reference on success.
        let handle = unsafe { bluesnap_camera_open() };
        let input = Input(
            NonNull::new(handle)
                .context("Could not start the camera. Check the connection and close other camera apps.")?,
        );
        Ok(Self { input, image: Image { width: edge, height: edge, bgrx: Vec::new() } })
    }

    pub fn resize(&mut self, edge: u32) -> Result<()> {
        ensure!(edge > 0, "Empty camera overlay");
        self.image.width = edge;
        self.image.height = edge;
        Ok(())
    }

    pub fn frame(&mut self) -> Result<&[u8]> {
        ensure!(self.input.read(&mut self.image)?, "Camera disconnected or stopped delivering frames");
        Ok(&self.image.bgrx)
    }
}
