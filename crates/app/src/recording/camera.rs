//! The camera pipe only retains its most recent frame. A slow screen encoder
//! must never cause the camera to queue seconds of stale video.

use std::io::Read;
use std::process::Stdio;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use bluesnap_platform::Image;

use super::media::{Process, ffmpeg};
use super::{CameraShape, Options};

#[cfg(windows)]
fn device() -> Result<Vec<String>> {
    let output = ffmpeg()?
        .args(["-loglevel", "info", "-list_devices", "true", "-f", "dshow", "-i", "dummy"])
        .output()
        .context("Could not list cameras")?;
    let devices = String::from_utf8_lossy(&output.stderr);
    let name = first_camera(&devices).context("No DirectShow camera found")?;
    Ok(vec!["-f".into(), "dshow".into(), "-i".into(), format!("video={name}")])
}

// Older FFmpeg releases group devices by type instead of labeling each line.
#[cfg(any(windows, test))]
fn first_camera(devices: &str) -> Option<&str> {
    let mut video_section = false;
    for line in devices.lines().filter(|line| line.starts_with("[dshow")) {
        if line.contains("DirectShow video devices") {
            video_section = true;
        } else if line.contains("DirectShow audio devices") {
            video_section = false;
        } else if (video_section || line.contains("(video)"))
            && !line.contains("Alternative name")
            && let Some(name) = line.split('"').nth(1)
        {
            return Some(name);
        }
    }
    None
}

#[test]
fn selects_video_devices_across_directshow_list_formats() {
    let mixed = "[dshow @ 1] \"Mic\" (audio)\n[dshow @ 1] \"USB Camera\" (video)";
    assert_eq!(first_camera(mixed), Some("USB Camera"));
    let old = "[dshow @ 1] DirectShow video devices\n[dshow @ 1]  \"内置摄像头\"";
    assert_eq!(first_camera(old), Some("内置摄像头"));
    assert_eq!(first_camera("[dshow @ 1] DirectShow audio devices\n[dshow @ 1] \"Mic\""), None);
}

#[cfg(target_os = "macos")]
fn device() -> Result<Vec<String>> {
    Ok(["-f", "avfoundation", "-framerate", "30", "-i", "default:none"].map(String::from).to_vec())
}

#[cfg(target_os = "linux")]
fn device() -> Result<Vec<String>> {
    // Linux's demo desktop uses a synthetic camera as well.
    ensure!(std::env::var_os("BLUESNAP_DEMO_SCREEN").is_some(), "No demo camera");
    Ok(["-re", "-f", "lavfi", "-i", "testsrc2=s=320x240:r=24"].map(String::from).to_vec())
}

#[derive(Default)]
struct Frame {
    pixels: Vec<u8>,
    last: Option<Instant>,
    closed: bool,
}

pub struct Camera {
    _process: Process,
    latest: Arc<(Mutex<Frame>, Condvar)>,
    width: u32,
    height: u32,
}

impl Camera {
    pub fn open(options: Options, (w, h): (u32, u32)) -> Result<Self> {
        let full = options.camera == CameraShape::Full;
        let edge = (w.min(h) * options.camera_percent / 100).max(2);
        let (width, height) = if full { (w, h) } else { (edge, edge) };
        let mut cmd = ffmpeg()?;
        // A rounded chroma-subsampled crop would desynchronize read_exact on odd dimensions.
        let filter =
            format!("scale={width}:{height}:force_original_aspect_ratio=increase,crop={width}:{height}:exact=1,hflip");
        cmd.args(["-threads:v", "2"]).args(device()?).args([
            "-an",
            "-vf",
            &filter,
            "-pix_fmt",
            "bgr0",
            "-threads:v",
            "1",
            "-f",
            "rawvideo",
            "pipe:1",
        ]);
        let mut process = Process::spawn(cmd.stdout(Stdio::piped()))?;
        let mut pipe = process.child.stdout.take().unwrap();
        let latest = Arc::new((Mutex::new(Frame::default()), Condvar::new()));
        let writer = latest.clone();
        std::thread::spawn(move || {
            let mut bytes = vec![0; (width * height * 4) as usize];
            let (lock, ready) = &*writer;
            while pipe.read_exact(&mut bytes).is_ok() {
                let mut frame = lock.lock().unwrap();
                std::mem::swap(&mut frame.pixels, &mut bytes);
                frame.last = Some(Instant::now());
                ready.notify_one();
                drop(frame);
                bytes.resize((width * height * 4) as usize, 0);
            }
            lock.lock().unwrap().closed = true;
            ready.notify_one();
        });
        let (lock, ready) = &*latest;
        let (frame, _) = ready
            .wait_timeout_while(lock.lock().unwrap(), Duration::from_secs(12), |frame| {
                !frame.closed && frame.last.is_none()
            })
            .unwrap();
        if frame.closed {
            process.finish().context("Could not start camera. Check camera permissions and close other camera apps")?;
            bail!("Camera disconnected");
        }
        ensure!(frame.last.is_some(), "Timed out waiting for the camera. Check camera permissions.");
        drop(frame);
        Ok(Self { _process: process, latest, width, height })
    }

    pub fn draw(&self, image: &mut Image, options: Options) -> Result<()> {
        let frame = self.latest.0.lock().unwrap();
        ensure!(
            !frame.closed && frame.last.is_some_and(|t| t.elapsed() < Duration::from_secs(3)),
            "Camera disconnected"
        );
        let (w, h) = (self.width, self.height);
        let (x, y) = options.camera_position.origin(image.width, image.height, w, h);
        for row in 0..h {
            let inset = if options.camera == CameraShape::Circle {
                let radius = w as f32 * 0.5;
                let dy = row as f32 + 0.5 - radius;
                (radius - (radius * radius - dy * dy).sqrt()).round() as u32
            } else {
                0
            };
            let dst = (((y + row) * image.width + x + inset) * 4) as usize;
            let src = ((row * w + inset) * 4) as usize;
            let len = ((w - 2 * inset) * 4) as usize;
            image.bgrx[dst..dst + len].copy_from_slice(&frame.pixels[src..src + len]);
        }
        Ok(())
    }
}
