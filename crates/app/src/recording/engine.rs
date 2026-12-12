//! One worker owns the devices, encoder and temporary directory. The GPUI
//! window sends commands and receives status changes, never video frames.

use std::fs::{self, File};
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use bluesnap_core::Fonts;
use bluesnap_platform::{Platform, recording::Audio};

use super::camera::Camera;
use super::effects::Effects;
use super::media::{self, Edit, Track};
use super::{Format, Options, Target};

pub struct Movie {
    pub path: PathBuf,
    pub duration: f64,
    pub audio: bool,
    pub warning: Option<String>,
    pub options: Options,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Command {
    Pause,
    Resume,
    Stop,
    Cancel,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Status {
    Countdown(u32),
    Starting,
    Live { seconds: u64, level: u8 },
    Paused(u64),
    Saving,
}

#[derive(Default)]
struct Clock {
    elapsed: Duration,
    running: Option<Instant>,
}

impl Clock {
    fn resume(&mut self, now: Instant) {
        self.running.get_or_insert(now);
    }

    fn pause(&mut self, now: Instant) {
        if let Some(start) = self.running.take() {
            self.elapsed += now.duration_since(start);
        }
    }

    fn elapsed(&self, now: Instant) -> Duration {
        self.elapsed + self.running.map(|start| now.duration_since(start)).unwrap_or_default()
    }
}

struct Sound {
    device: Box<dyn Audio>,
    track: Track,
    output: File,
    samples: Vec<i16>,
    written: u64,
}

impl Sound {
    fn open(system: bool, dir: &Path) -> Result<Self> {
        let device = bluesnap_platform::native().recording_audio(system)?;
        let rate = device.sample_rate();
        let path = dir.join(if system { "system.pcm" } else { "microphone.pcm" });
        Ok(Self { device, output: File::create(&path)?, track: Track { path, rate }, samples: vec![], written: 0 })
    }

    fn drain(&mut self, elapsed: Option<Duration>) -> Result<u8> {
        self.samples.clear();
        self.device.drain(&mut self.samples)?;
        let Some(elapsed) = elapsed else { return Ok(0) };
        let rate = u64::from(self.track.rate);
        let end = frames(elapsed, self.track.rate);
        let count = self.samples.len() as u64 / 2;
        // WASAPI loopback delivers no packets during silence. Leave a silent
        // gap, but tolerate normal callback jitter without chopping syllables.
        let start = end.saturating_sub(count);
        if start > self.written + rate / 15 {
            self.output.seek(SeekFrom::Start(start * 4))?;
            self.written = start;
        }
        let skip = if self.written > start + rate / 15 { (self.written - start).min(count) } else { 0 };
        let samples = &self.samples[skip as usize * 2..];
        // Supported hosts are little-endian. No padding inside a slice of i16.
        let bytes =
            unsafe { std::slice::from_raw_parts(samples.as_ptr().cast::<u8>(), std::mem::size_of_val(samples)) };
        self.output.write_all(bytes)?;
        self.written += count - skip;
        let peak = samples.iter().map(|v| v.unsigned_abs()).max().unwrap_or(0);
        Ok((peak as f32 / 32768. * 100.) as u8)
    }

    fn finish(self, duration: f64) -> Result<Track> {
        self.output.set_len((duration * self.track.rate as f64).ceil() as u64 * 4)?;
        Ok(self.track)
    }
}

fn frames(elapsed: Duration, fps: u32) -> u64 {
    (elapsed.as_nanos() * u128::from(fps) / 1_000_000_000) as u64
}

fn interrupted(rx: &Receiver<Command>, delay: Duration) -> bool {
    !matches!(rx.recv_timeout(delay), Err(RecvTimeoutError::Timeout))
}

pub fn run(
    target: Target,
    options: Options,
    fonts: Arc<Fonts>,
    directory: PathBuf,
    commands: Receiver<Command>,
    mut status: impl FnMut(Status),
) -> Result<Option<Movie>> {
    let platform = bluesnap_platform::native();
    let size = (target.rect.width as u32, target.rect.height as u32);
    ensure!(size.0 >= 2 && size.1 >= 2, "Select a larger area");
    let directory = std::path::absolute(directory)?;
    fs::create_dir_all(&directory).with_context(|| format!("Cannot create {}", directory.display()))?;
    let mut builder = tempfile::Builder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    let work = builder.prefix(".bluesnap-").tempdir_in(&directory)?;
    let dir = work.path();
    let source = dir.join("video.mp4");
    // Wait for the overlay and settings window to leave the compositor.
    if interrupted(&commands, Duration::from_millis(180)) {
        return Ok(None);
    }
    for count in (1..=options.countdown).rev() {
        status(Status::Countdown(count));
        if interrupted(&commands, Duration::from_secs(1)) {
            return Ok(None);
        }
    }
    status(Status::Starting);
    let camera = (options.camera != super::CameraShape::Off).then(|| Camera::open(options, size)).transpose()?;
    let mut audio = Vec::new();
    if options.format == Format::Mp4 {
        for (system, enabled, name) in [(false, options.mic, "microphone"), (true, options.system, "computer audio")] {
            if enabled {
                audio.push(Sound::open(system, dir).with_context(|| format!("Cannot record {name}"))?);
            }
        }
    }
    let mut encoder = media::encoder(options, size, &source)?;
    let mut clock = Clock::default();
    let mut effects = Effects::default();
    let mut written: u64 = 0;
    let mut warning = None;
    let mut next_status = Instant::now();
    let mut level = 0;
    for sound in &mut audio {
        sound.drain(None)?;
    }
    clock.resume(Instant::now());
    'capture: loop {
        let now = Instant::now();
        let elapsed = clock.elapsed(now);
        let running = clock.running.is_some();
        for sound in &mut audio {
            match sound.drain(running.then_some(elapsed)) {
                Ok(peak) => level = level.max(peak),
                Err(e) if written > 0 => {
                    warning = Some(format!("Stopped early. Audio input failed. {e:#}"));
                    break 'capture;
                }
                Err(e) => return Err(e),
            }
        }
        if now >= next_status {
            status(if running {
                Status::Live { seconds: elapsed.as_secs(), level }
            } else {
                Status::Paused(elapsed.as_secs())
            });
            next_status = now + Duration::from_millis(120);
            level = 0;
        }
        let deadline = Duration::from_secs_f64(written as f64 / options.fps as f64);
        let wait = if running { deadline.saturating_sub(elapsed) } else { Duration::from_millis(25) };
        match commands.recv_timeout(wait.min(Duration::from_millis(10))) {
            Ok(Command::Stop) => break,
            Ok(Command::Cancel) | Err(RecvTimeoutError::Disconnected) => return Ok(None),
            Ok(Command::Pause) => {
                clock.pause(Instant::now());
                effects = Effects::default();
                continue;
            }
            Ok(Command::Resume) => {
                for sound in &mut audio {
                    if let Err(e) = sound.drain(None) {
                        warning = Some(format!("Stopped early. Audio input failed. {e:#}"));
                        break 'capture;
                    }
                }
                clock.resume(Instant::now());
                continue;
            }
            Err(RecvTimeoutError::Timeout) if !running || !wait.is_zero() => continue,
            Err(RecvTimeoutError::Timeout) => {}
        }
        let capture = (|| -> Result<_> {
            let mut frame = if options.camera == super::CameraShape::Full {
                // A camera-only take must never read desktop pixels or keys.
                bluesnap_platform::Image {
                    width: size.0,
                    height: size.1,
                    bgrx: vec![0; size.0 as usize * size.1 as usize * 4],
                }
            } else {
                let (mut frame, rect) = if let Some(window) = target.window {
                    platform.record_window(&target.display, window)?
                } else {
                    (platform.capture_region(&target.display, target.rect)?, target.rect)
                };
                ensure!(
                    (frame.width, frame.height) == size && frame.bgrx.len() == size.0 as usize * size.1 as usize * 4,
                    "The recorded area changed size"
                );
                let input = platform.recording_input(&target.display, options.shortcuts);
                effects.draw(&mut frame, rect, input, options, elapsed.as_secs_f64(), &fonts);
                frame
            };
            if let Some(ref camera) = camera {
                camera.draw(&mut frame, options)?;
            }
            Ok(frame)
        })();
        let frame = match capture {
            Ok(frame) => frame,
            Err(e) if written > 0 => {
                warning = Some(format!("Stopped early. {e:#}"));
                break;
            }
            Err(e) => return Err(e),
        };
        // FFmpeg's raw pipe has a fixed time base. Repeat missed slots, but
        // never queue a backlog of full-resolution frames in memory.
        let due = frames(elapsed, options.fps) + 1;
        for _ in 0..due.saturating_sub(written).clamp(1, 4) {
            encoder.write(&frame.bgrx)?;
            written += 1;
        }
    }
    drop(camera);
    if written == 0 {
        return Ok(None);
    }
    status(Status::Saving);
    let encoded = written as f64 / options.fps as f64;
    // If a sustained overload prevented the encoder from catching up, scale
    // the timestamps during remux instead of truncating the end of the audio.
    let duration = clock.elapsed(Instant::now()).as_secs_f64().max(encoded);
    let duration = if duration - encoded > 0.1 { duration } else { encoded };
    let tracks = audio.into_iter().map(|a| a.finish(duration)).collect::<Result<Vec<_>>>()?;
    encoder.finish()?;
    let mut options = options;
    let mut has_audio = !tracks.is_empty();
    let finalize = || -> Result<PathBuf> {
        let video = if duration > encoded {
            let timed = dir.join("timed.mp4");
            media::retime(&source, duration / encoded, &timed)?;
            timed
        } else {
            source.clone()
        };
        if options.format == Format::Gif {
            let gif = dir.join("screen.gif");
            media::export(&video, Edit::new(duration, Format::Gif), options, &gif)?;
            Ok(gif)
        } else if !tracks.is_empty() {
            let mp4 = dir.join("screen.mp4");
            media::mux(&video, &tracks, options.mono, &mp4)?;
            Ok(mp4)
        } else {
            Ok(video)
        }
    };
    let (path, duration) = match finalize() {
        Ok(path) => (path, duration),
        Err(e) => {
            // Keep the screen recording playable even when a filter or AAC
            // encoder is missing from the local FFmpeg build.
            log::error!("Recording export failed. {e:#}");
            warning = Some("Export failed. Saved the original silent MP4 instead.".into());
            options.format = Format::Mp4;
            has_audio = false;
            (source, encoded)
        }
    };
    let name = chrono::Local::now().format("Recording %Y-%m-%d %H.%M.%S").to_string();
    let path = publish(&path, &directory, &name, options.format.extension())?;
    Ok(Some(Movie { path, duration, audio: has_audio, options, warning }))
}

/// A hard link publishes the entire completed file without ever overwriting
/// another take. Temp and output share a filesystem. Fall back to an exclusive
/// copy on filesystems without hard links (exFAT, network drives).
fn publish(path: &Path, dir: &Path, name: &str, ext: &str) -> Result<PathBuf> {
    use std::io::ErrorKind::AlreadyExists;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }
    for n in 0..1000 {
        let suffix = if n == 0 { String::new() } else { format!(" ({n})") };
        let dest = dir.join(format!("{name}{suffix}.{ext}"));
        match fs::hard_link(path, &dest) {
            Ok(_) => return Ok(dest),
            Err(e) if e.kind() == AlreadyExists => continue,
            Err(_) => {
                let mut file = tempfile::NamedTempFile::new_in(dir)?;
                std::io::copy(&mut File::open(path)?, &mut file)?;
                match file.persist_noclobber(&dest) {
                    Ok(_) => return Ok(dest),
                    Err(e) if e.error.kind() == AlreadyExists => continue,
                    Err(e) => return Err(e.into()),
                }
            }
        }
    }
    anyhow::bail!("Could not choose a unique recording name")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pauses_never_advance_the_recording_clock() {
        let mut clock = Clock::default();
        let t = Instant::now();
        let later = |seconds| t + Duration::from_secs(seconds);
        clock.resume(t);
        clock.pause(later(2));
        clock.pause(later(7));
        assert_eq!(frames(clock.elapsed(later(10)), 30), 60);
        clock.resume(later(11));
        clock.resume(later(12));
        assert_eq!(frames(clock.elapsed(later(13)), 30), 120);
    }

    #[test]
    fn publication_never_replaces_a_previous_take() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("source");
        fs::write(&src, "movie").unwrap();
        fs::write(dir.path().join("clip.mp4"), "old").unwrap();
        let path = publish(&src, dir.path(), "clip", "mp4").unwrap();
        assert_eq!(path, dir.path().join("clip (1).mp4"));
        assert_eq!(fs::read_to_string(dir.path().join("clip.mp4")).unwrap(), "old");
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "needs FFmpeg and BLUESNAP_DEMO_SCREEN pointing at a PNG at least 320 × 240"]
    fn demo_recording_session() -> Result<()> {
        use super::super::CameraShape;
        use std::sync::mpsc;
        let capture = bluesnap_platform::native().capture_display_under_cursor()?;
        let target = Target {
            screen: (capture.image.width as i32, capture.image.height as i32),
            // The 24% camera overlay also has an odd edge (53 px).
            rect: bluesnap_platform::PixelRect { x: 8, y: 4, width: 305, height: 223 },
            display: capture.display,
            window: None,
        };
        let options = Options { countdown: 0, camera: CameraShape::Circle, fps: 15, ..Options::default() };
        let fonts = Arc::new(Fonts::empty());
        let dir = tempfile::tempdir()?;
        let (tx, rx) = mpsc::channel();
        let mut paused = false;
        let mut start = None;
        let movie = run(target.clone(), options, fonts.clone(), dir.path().into(), rx, |status| match status {
            Status::Live { .. } if start.is_none() => {
                start = Some(Instant::now());
                let tx = tx.clone();
                std::thread::spawn(move || {
                    for (delay, command) in [(550, Command::Pause), (1050, Command::Resume), (550, Command::Stop)] {
                        std::thread::sleep(Duration::from_millis(delay));
                        if tx.send(command).is_err() {
                            return;
                        }
                    }
                });
            }
            Status::Paused(_) => paused = true,
            _ => {}
        })?
        .unwrap();
        assert!(paused);
        assert!((0.75..1.6).contains(&movie.duration), "duration {}", movie.duration);
        assert!(movie.warning.is_none());
        let edit = Edit::new(movie.duration, Format::Mp4);
        assert_ne!(media::preview(&movie.path, 0., edit)?, media::preview(&movie.path, 0.8, edit)?);
        // Cancelling an active session and a countdown must publish nothing,
        // and neither path can leave the staging directory or encoder alive.
        for countdown in [0, 3] {
            let (tx, rx) = mpsc::channel();
            let options = Options { countdown, camera: CameraShape::Off, ..options };
            let result = run(target.clone(), options, fonts.clone(), dir.path().into(), rx, |status| {
                if matches!(status, Status::Live { .. } | Status::Countdown(_)) {
                    tx.send(Command::Cancel).unwrap();
                }
            })?;
            assert!(result.is_none());
            assert_eq!(fs::read_dir(dir.path())?.count(), 1);
        }
        Ok(())
    }
}
