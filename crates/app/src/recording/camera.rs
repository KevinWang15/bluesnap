//! The native Mac camera and the FFmpeg camera pipe retain only the latest
//! frame. Both use the same placement and shape when drawing the overlay.

use anyhow::Result;
use bluesnap_platform::Image;

use super::{CameraShape, Options};
#[cfg(any(not(target_os = "macos"), test))]
use {
    super::media::{Process, ffmpeg},
    anyhow::{Context, bail, ensure},
    std::io::Read,
    std::process::Stdio,
    std::sync::{Arc, Condvar, Mutex},
    std::time::{Duration, Instant},
};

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

// FFmpeg can log the list under either the demuxer (dshow) or input (in#0).
// Older releases group devices by type instead of labeling each line.
#[cfg(any(windows, test))]
fn first_camera(devices: &str) -> Option<&str> {
    let mut video_section = false;
    for line in devices.lines() {
        let mut entry = line.trim();
        while let Some((_, rest)) = entry.strip_prefix('[').and_then(|s| s.split_once(']')) {
            entry = rest.trim_start();
        }
        if entry.starts_with("DirectShow video devices") {
            video_section = true;
        } else if entry.starts_with("DirectShow audio devices") {
            video_section = false;
        }
        // Exclude alternative names, and never infer the type from the device name.
        let Some((name, suffix)) = entry.strip_prefix('"').and_then(|s| s.rsplit_once('"')) else { continue };
        let video = match suffix.trim() {
            "" => video_section,
            types => types
                .strip_prefix('(')
                .and_then(|s| s.strip_suffix(')'))
                .is_some_and(|s| s.split(',').any(|t| t.trim() == "video")),
        };
        if video && !name.is_empty() {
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

#[test]
fn directshow_uses_the_media_types_after_the_name_regardless_of_log_prefix() {
    let devices = r#"[in#0 @ 1] "Mic (video)" (audio)
[in#0 @ 1]   Alternative name "@device_cm_1"
[in#0 @ 1] "USB 摄像头" (video)
[in#0 @ 1] "Spare" (video)"#;
    assert_eq!(first_camera(devices), Some("USB 摄像头"));
    assert_eq!(first_camera(r#"[dshow @ 1] "Capture card" (audio, video)"#), Some("Capture card"));
    assert_eq!(first_camera(r#"[dshow @ 1] "Mic (video)" (audio)"#), None);
}

#[cfg(target_os = "linux")]
fn device() -> Result<Vec<String>> {
    if bluesnap_platform::demo_mode() {
        return Ok(demo_input());
    }
    let camera = bluesnap_platform::camera_device()?;
    Ok(vec!["-f".into(), "v4l2".into(), "-i".into(), camera])
}

#[cfg(any(target_os = "linux", test))]
fn demo_input() -> Vec<String> {
    ["-re", "-f", "lavfi", "-i", "testsrc2=s=320x240:r=24"].map(String::from).to_vec()
}

#[cfg(any(not(target_os = "macos"), test))]
#[derive(Default)]
struct Frame {
    pixels: Vec<u8>,
    last: Option<Instant>,
    closed: bool,
}

enum Feed {
    #[cfg(target_os = "macos")]
    Native(bluesnap_platform::Camera),
    #[cfg(any(not(target_os = "macos"), test))]
    Pipe { _process: Process, latest: Arc<(Mutex<Frame>, Condvar)> },
}

pub struct Camera {
    feed: Feed,
    edge: u32,
}

impl Camera {
    pub fn open(options: Options, (w, h): (u32, u32)) -> Result<Self> {
        let edge = options.camera_edge(w, h);
        #[cfg(target_os = "macos")]
        {
            Ok(Self { edge, feed: Feed::Native(bluesnap_platform::Camera::open(edge)?) })
        }
        #[cfg(not(target_os = "macos"))]
        Self::from_input(edge, device()?)
    }

    #[cfg(any(not(target_os = "macos"), test))]
    fn from_input(edge: u32, input: Vec<String>) -> Result<Self> {
        let frame_bytes = edge as usize * edge as usize * 4;
        let mut cmd = ffmpeg()?;
        // A rounded chroma-subsampled crop would desynchronize read_exact on odd dimensions.
        let filter =
            format!("scale={edge}:{edge}:force_original_aspect_ratio=increase,crop={edge}:{edge}:exact=1,hflip");
        cmd.args(["-threads:v", "2"]).args(input).args([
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
            let mut bytes = vec![0; frame_bytes];
            let (lock, ready) = &*writer;
            while pipe.read_exact(&mut bytes).is_ok() {
                let mut frame = lock.lock().unwrap();
                std::mem::swap(&mut frame.pixels, &mut bytes);
                frame.last = Some(Instant::now());
                ready.notify_one();
                drop(frame);
                bytes.resize(frame_bytes, 0);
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
        Ok(Self { feed: Feed::Pipe { _process: process, latest }, edge })
    }

    pub fn draw(&mut self, image: &mut Image, options: Options) -> Result<()> {
        #[cfg(any(not(target_os = "macos"), test))]
        let frame;
        let pixels = match &mut self.feed {
            #[cfg(target_os = "macos")]
            Feed::Native(camera) => camera.frame()?,
            #[cfg(any(not(target_os = "macos"), test))]
            Feed::Pipe { latest, .. } => {
                frame = latest.0.lock().unwrap();
                ensure!(
                    !frame.closed && frame.last.is_some_and(|t| t.elapsed() < Duration::from_secs(3)),
                    "Camera disconnected"
                );
                frame.pixels.as_slice()
            }
        };
        let edge = self.edge;
        let (x, y) = options.camera_position.origin(image.width, image.height, edge, edge);
        for row in 0..edge {
            let inset = if options.camera == CameraShape::Circle {
                let radius = edge as f32 * 0.5;
                let dy = row as f32 + 0.5 - radius;
                (radius - (radius * radius - dy * dy).sqrt()).round() as u32
            } else {
                0
            };
            let dst = (((y + row) * image.width + x + inset) * 4) as usize;
            let src = ((row * edge + inset) * 4) as usize;
            let len = ((edge - 2 * inset) * 4) as usize;
            image.bgrx[dst..dst + len].copy_from_slice(&pixels[src..src + len]);
        }
        Ok(())
    }
}

#[test]
#[ignore = "needs FFmpeg with the testsrc2 filter"]
fn camera_pipe_updates_both_shapes_without_drawing_outside_the_overlay() -> Result<()> {
    let (width, height) = (305, 223);
    let mut options = Options::default();
    let edge = options.camera_edge(width, height);
    assert_eq!(edge, 53); // Odd dimensions exercise exact cropping of chroma-subsampled frames.
    let mut camera = Camera::from_input(edge, demo_input())?;
    let (left, top) = options.camera_position.origin(width, height, edge, edge);
    let mut draw = |options| -> Result<Vec<u8>> {
        let mut image = Image { width, height, bgrx: vec![80; (width * height * 4) as usize] };
        camera.draw(&mut image, options)?;
        Ok(image.bgrx)
    };
    for shape in [CameraShape::Circle, CameraShape::Square] {
        options.camera = shape;
        let pixels = draw(options)?;
        let changed = |x, y| {
            let i = ((y * width + x) * 4) as usize;
            pixels[i..i + 3] != [80; 3]
        };
        assert!(changed(left + edge / 2, top + edge / 2));
        assert_eq!(changed(left, top), shape == CameraShape::Square);
        assert!(!changed(left - 1, top + edge / 2));
        assert!(!changed(left + edge, top + edge / 2));
        let start = Instant::now();
        while draw(options)? == pixels {
            ensure!(start.elapsed() < Duration::from_secs(2), "Camera stopped updating");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    Ok(())
}
