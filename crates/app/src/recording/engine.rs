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
use super::media::{self, Track};
use super::save::Clip;
use super::scratch::Scratch;
use super::{AudioSource, CAPTURE_FPS, CameraShape, Options, Target};

#[derive(Clone, Copy, PartialEq)]
pub enum Command {
    Pause,
    Resume,
    Shortcuts(bool),
    Mute(AudioSource, bool),
    Restart,
    Stop,
    Cancel,
}

#[derive(PartialEq)]
pub enum Status {
    Countdown(u32),
    Starting,
    Live { seconds: u64, levels: [u8; 2], shortcut: Option<String> },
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
    source: AudioSource,
    device: Box<dyn Audio>,
    track: Track,
    output: File,
    samples: Vec<i16>,
    written: u64,
}

impl Sound {
    fn open(source: AudioSource, dir: &Path) -> Result<Self> {
        let device = bluesnap_platform::native().recording_audio(source == AudioSource::Computer)?;
        Self::from_device(source, dir, device)
    }

    fn from_device(source: AudioSource, dir: &Path, device: Box<dyn Audio>) -> Result<Self> {
        let system = source == AudioSource::Computer;
        let rate = device.sample_rate();
        let path = dir.join(if system { "system.pcm" } else { "microphone.pcm" });
        Ok(Self {
            source,
            device,
            output: File::create(&path)?,
            track: Track { path, rate },
            samples: vec![],
            written: 0,
        })
    }

    // Drain the device while muted but never put those samples on disk.
    // Seeking exactly to the transition preserves even gaps shorter than the
    // normal jitter tolerance. The recording clock excludes paused time.
    fn mute_boundary(&mut self, elapsed: Duration) -> Result<()> {
        self.drain(None)?;
        self.written = frames(elapsed, self.track.rate);
        self.output.set_len(self.written * 4)?;
        self.output.seek(SeekFrom::Start(self.written * 4))?;
        Ok(())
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
        // Approximately -48, -30, -18 and -6 dBFS. Normal speech should
        // visibly register without needing to approach clipping.
        Ok([130, 1036, 4126, 16423].into_iter().filter(|threshold| peak >= *threshold).count() as u8)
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
    options: &mut Options,
    fonts: Arc<Fonts>,
    directory: PathBuf,
    commands: Receiver<Command>,
    mut status: impl FnMut(Status),
) -> Result<Option<Clip>> {
    let mut muted = [false; 2];
    loop {
        // Drop the previous encoder, inputs and staging directory before restarting.
        match record_take(&target, options, &fonts, &directory, &commands, &mut status, &mut muted)? {
            Take::Restart => continue,
            Take::Cancelled => return Ok(None),
            Take::Finished(clip) => return Ok(Some(clip)),
        }
    }
}

enum Take {
    Restart,
    Cancelled,
    Finished(Clip),
}

fn record_take(
    target: &Target,
    options: &mut Options,
    fonts: &Fonts,
    directory: &Path,
    commands: &Receiver<Command>,
    status: &mut impl FnMut(Status),
    muted: &mut [bool; 2],
) -> Result<Take> {
    let platform = bluesnap_platform::native();
    let size = (target.rect.width as u32, target.rect.height as u32);
    ensure!(size.0 >= 2 && size.1 >= 2, "Select a larger area");
    let directory = std::path::absolute(directory)?;
    fs::create_dir_all(&directory).with_context(|| format!("Cannot create {}", directory.display()))?;
    let work = Scratch::new(&directory)?;
    let dir = work.path();
    let source = dir.join("video.mp4");
    // Wait for the selection overlay to leave the compositor.
    if interrupted(commands, Duration::from_millis(180)) {
        return Ok(Take::Cancelled);
    }
    for count in (1..=options.countdown).rev() {
        status(Status::Countdown(count));
        if interrupted(commands, Duration::from_secs(1)) {
            return Ok(Take::Cancelled);
        }
    }
    status(Status::Starting);
    let camera = (options.camera != CameraShape::Off).then(|| Camera::open(*options, size)).transpose()?;
    let mut audio = Vec::new();
    for source in AudioSource::ALL {
        if options.audio[source as usize] {
            audio.push(Sound::open(source, dir).with_context(|| format!("Cannot record {}", source.label()))?);
        }
    }
    let mut encoder = media::encoder(CAPTURE_FPS, size, &source)?;
    let mut clock = Clock::default();
    let mut effects = Effects::default();
    options.shortcuts &= options.camera != CameraShape::Full;
    let mut shortcut = None;
    let mut written: u64 = 0;
    let mut warning = None;
    let mut next_status = Instant::now();
    let mut levels = [0; 2];
    for sound in &mut audio {
        sound.drain(None)?;
    }
    clock.resume(Instant::now());
    'capture: loop {
        let now = Instant::now();
        let elapsed = clock.elapsed(now);
        let running = clock.running.is_some();
        for sound in &mut audio {
            let index = sound.source as usize;
            match sound.drain((running && !muted[index]).then_some(elapsed)) {
                Ok(peak) => levels[index] = levels[index].max(peak),
                Err(e) if written > 0 => {
                    warning = Some(format!("Stopped early. Audio input failed. {e:#}"));
                    break 'capture;
                }
                Err(e) => return Err(e),
            }
        }
        if now >= next_status {
            status(if running {
                Status::Live {
                    seconds: elapsed.as_secs(),
                    levels,
                    // Only report a label actually rendered on the video frame.
                    shortcut: effects.shown_shortcut().map(str::to_owned),
                }
            } else {
                Status::Paused(elapsed.as_secs())
            });
            next_status = now + Duration::from_millis(120);
            levels = [0; 2];
        }
        // While waiting for the next video frame, retain one short-lived
        // shortcut for that frame. No extra thread or input history.
        if running && options.shortcuts && shortcut.is_none() {
            shortcut = platform.recording_shortcut();
        }
        let deadline = Duration::from_secs_f64(written as f64 / CAPTURE_FPS as f64);
        let wait = if running { deadline.saturating_sub(elapsed) } else { Duration::from_millis(25) };
        match commands.recv_timeout(wait.min(Duration::from_millis(10))) {
            Ok(Command::Stop) => break,
            Ok(Command::Restart) => return Ok(Take::Restart),
            Ok(Command::Mute(source, mute)) => {
                if let Some(sound) = audio.iter_mut().find(|s| s.source == source) {
                    if let Err(e) = sound.mute_boundary(clock.elapsed(Instant::now())) {
                        warning = Some(format!("Stopped early. Audio input failed. {e:#}"));
                        break;
                    }
                    muted[source as usize] = mute;
                    levels[source as usize] = 0;
                    next_status = Instant::now();
                }
                continue;
            }
            Ok(Command::Shortcuts(enabled)) => {
                options.shortcuts = enabled && options.camera != CameraShape::Full;
                shortcut = None;
                effects.clear_shortcut();
                continue;
            }
            Ok(Command::Cancel) | Err(RecvTimeoutError::Disconnected) => return Ok(Take::Cancelled),
            Ok(Command::Pause) => {
                clock.pause(Instant::now());
                effects = Effects::default();
                shortcut = None;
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
            let mut frame = if options.camera == CameraShape::Full {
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
                let input = platform.recording_input(&target.display);
                effects.draw(&mut frame, rect, input, *options, elapsed.as_secs_f64());
                frame
            };
            if let Some(ref camera) = camera {
                camera.draw(&mut frame, *options)?;
            }
            effects.shortcut(&mut frame, shortcut.take(), *options, elapsed.as_secs_f64(), fonts);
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
        let due = frames(elapsed, CAPTURE_FPS) + 1;
        // A sustained slowdown needs timestamp correction below. Feeding
        // four duplicate 4K frames per capture would compound the slowdown.
        let copies = match due.saturating_sub(written) {
            count @ 2..=4 => count,
            _ => 1,
        };
        for _ in 0..copies {
            encoder.write(&frame.bgrx)?;
            written += 1;
        }
    }
    drop(camera);
    if written == 0 {
        return Ok(Take::Cancelled);
    }
    status(Status::Saving);
    let encoded = written as f64 / CAPTURE_FPS as f64;
    // If a sustained overload prevented the encoder from catching up, scale
    // the timestamps during remux instead of truncating the end of the audio.
    let duration = clock.elapsed(Instant::now()).as_secs_f64().max(encoded);
    let duration = if duration - encoded > 0.1 { duration } else { encoded };
    let tracks = audio.into_iter().map(|a| a.finish(duration)).collect::<Result<Vec<_>>>()?;
    encoder.finish()?;
    let mut has_audio = !tracks.is_empty();
    let finalize = || -> Result<PathBuf> {
        let video = if duration > encoded {
            let timed = dir.join("timed.mp4");
            media::retime(&source, duration / encoded, &timed)?;
            timed
        } else {
            source.clone()
        };
        if !tracks.is_empty() {
            let mp4 = dir.join("screen.mp4");
            media::mux(&video, &tracks, &mp4)?;
            Ok(mp4)
        } else {
            Ok(video)
        }
    };
    let (path, duration) = match finalize() {
        Ok(path) => (path, duration),
        Err(e) => {
            // Keep the screen recording playable even when a timing or AAC
            // encoder is missing from the local FFmpeg build.
            log::error!("Recording export failed. {e:#}");
            warning = Some("Export failed. Saved the original silent MP4 instead.".into());
            has_audio = false;
            (source, encoded)
        }
    };
    let source = media::Source { path, duration, fps: CAPTURE_FPS, size: media::encoded_size(size) };
    Ok(Take::Finished(Clip::new(source, directory, has_audio, warning, work)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mute_preserves_short_silences_and_discards_queued_samples() -> Result<()> {
        struct Packets(i16);
        impl Audio for Packets {
            fn sample_rate(&self) -> u32 {
                1000
            }
            fn drain(&mut self, samples: &mut Vec<i16>) -> Result<()> {
                self.0 += 2000;
                samples.extend([self.0; 20]);
                Ok(())
            }
        }
        let folder = tempfile::tempdir()?;
        let mut mic = Sound::from_device(AudioSource::Mic, folder.path(), Box::new(Packets(0)))?;
        let at = Duration::from_millis;
        assert_eq!(mic.drain(Some(at(10)))?, 2);
        mic.mute_boundary(at(10))?;
        assert_eq!(mic.drain(None)?, 0);
        mic.mute_boundary(at(20))?;
        assert_eq!(mic.drain(Some(at(30)))?, 3);
        let samples = fs::read(mic.finish(0.030)?.path)?;
        let decoded = samples.as_chunks::<2>().0.iter().copied().map(i16::from_le_bytes).collect::<Vec<_>>();
        assert_eq!(decoded, [[2000; 20], [0; 20], [10000; 20]].concat());
        Ok(())
    }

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

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "needs FFmpeg and BLUESNAP_DEMO_SCREEN pointing at a PNG at least 320 × 240"]
    fn demo_recording_session() -> Result<()> {
        use std::sync::mpsc;
        let capture = bluesnap_platform::native().capture_display_under_cursor()?;
        let target = Target {
            screen: (capture.image.width as i32, capture.image.height as i32),
            // The 24% camera overlay also has an odd edge (53 px).
            rect: bluesnap_platform::PixelRect { x: 8, y: 4, width: 305, height: 223 },
            display: capture.display,
            window: None,
        };
        let mut options = Options { countdown: 0, camera: CameraShape::Circle, ..Options::default() };
        let fonts = Arc::new(Fonts::empty());
        let dir = tempfile::tempdir()?;
        let (tx, rx) = mpsc::channel();
        let mut paused = false;
        let mut start = None;
        let mut clip =
            run(target.clone(), &mut options, fonts.clone(), dir.path().into(), rx, |status| match status {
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
        clip.keep_original();
        assert!(paused);
        assert!((0.75..1.6).contains(&clip.source.duration), "duration {}", clip.source.duration);
        assert!(clip.warning.is_none());
        assert_eq!(clip.source.size, (306, 224));
        assert_ne!(media::preview(&clip.source, 0.)?, media::preview(&clip.source, 0.8)?);
        // Restart tears down the first encoder. Only the second take is saved.
        let (tx, rx) = mpsc::channel();
        let mut starts = 0;
        let mut ticks = 0;
        let mut screen_only = Options { camera: CameraShape::Off, ..options };
        let mut restarted =
            run(target.clone(), &mut screen_only, fonts.clone(), dir.path().into(), rx, |status| match status {
                Status::Starting => {
                    starts += 1;
                    ticks = 0;
                }
                Status::Live { .. } => {
                    ticks += 1;
                    if starts == 1 && ticks == 1 {
                        tx.send(Command::Shortcuts(true)).unwrap();
                    }
                    if ticks == 3 {
                        tx.send(if starts == 1 { Command::Restart } else { Command::Stop }).unwrap();
                    }
                }
                _ => {}
            })?
            .unwrap();
        restarted.keep_original();
        assert_eq!(starts, 2);
        assert!(screen_only.shortcuts);
        assert_ne!(clip.source.path, restarted.source.path);
        assert_eq!(fs::read_dir(dir.path())?.count(), 2);
        fs::remove_file(&restarted.source.path)?;
        // Cancelling an active session and a countdown must publish nothing,
        // and neither path can leave the staging directory or encoder alive.
        for countdown in [0, 3] {
            let (tx, rx) = mpsc::channel();
            let mut options = Options { countdown, camera: CameraShape::Off, ..options };
            let result = run(target.clone(), &mut options, fonts.clone(), dir.path().into(), rx, |status| {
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
