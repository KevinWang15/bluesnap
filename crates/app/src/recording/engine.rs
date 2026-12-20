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
use bluesnap_platform::{
    Platform,
    recording::{Audio, ShortcutMonitor},
};

use super::camera::{Camera, Session};
use super::effects::{self, Effects, relative_pointer};
use super::media::{self, Track};
use super::save::Clip;
use super::scratch::Scratch;
use super::zoom::{self, FrameSample, PostRender};
use super::{AudioSource, CAPTURE_FPS, CameraShape, Options, Target, Zoom};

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
    Rendering,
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
    first_packet: bool,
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
            first_packet: true,
        })
    }

    // On a mute change or resume, discard queued audio and start a fresh
    // segment. The recording clock excludes paused time.
    fn boundary(&mut self, elapsed: Duration) -> Result<()> {
        self.drain(None)?;
        self.written = frames(elapsed, self.track.rate);
        self.first_packet = true;
        self.output.set_len(self.written * 4)?;
        self.output.seek(SeekFrom::Start(self.written * 4))?;
        Ok(())
    }

    fn drain(&mut self, elapsed: Option<Duration>) -> Result<u8> {
        self.samples.clear();
        self.device.drain(&mut self.samples)?;
        let Some(elapsed) = elapsed else { return Ok(0) };
        // An empty poll says nothing about the audio timeline. A device can
        // deliver 100 ms or more of contiguous sound in a single callback.
        if self.samples.is_empty() {
            return Ok(0);
        }
        ensure!(self.samples.len().is_multiple_of(2), "Incomplete stereo audio frame");
        let count = self.samples.len() as u64 / 2;
        let end = frames(elapsed, self.track.rate);
        // A callback can straddle start, unmute or resume. Only the first
        // packet may contain samples from before the active segment.
        let count =
            if std::mem::take(&mut self.first_packet) { count.min(end.saturating_sub(self.written)) } else { count };
        if self.device.skips_silence() {
            // WASAPI loopback can omit whole periods of silence. Infer a gap
            // only once the next packet arrives, accounting for its duration.
            let start = end.saturating_sub(count);
            if start > self.written + u64::from(self.track.rate) / 15 {
                self.output.seek(SeekFrom::Start(start * 4))?;
                self.written = start;
            }
        }
        let samples = &self.samples[self.samples.len() - count as usize * 2..];
        // Supported hosts are little-endian. No padding inside a slice of i16.
        let bytes =
            unsafe { std::slice::from_raw_parts(samples.as_ptr().cast::<u8>(), std::mem::size_of_val(samples)) };
        self.output.write_all(bytes)?;
        self.written += count;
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
    camera: Option<Session>,
    mut status: impl FnMut(Status),
) -> Result<Option<Clip>> {
    let mut inputs = Inputs { camera, muted: [false; 2] };
    loop {
        // Drop the previous encoder, inputs and staging directory before restarting.
        match record_take(&target, options, &fonts, &directory, &commands, &mut status, &mut inputs)? {
            Take::Restart => continue,
            Take::Cancelled => return Ok(None),
            Take::Finished(clip) => return Ok(Some(clip)),
        }
    }
}

struct Inputs {
    camera: Option<Session>,
    muted: [bool; 2],
}

enum Take {
    Restart,
    Cancelled,
    Finished(Clip),
}

struct CameraTrack {
    path: PathBuf,
    edge: u32,
    encoder: media::Process,
    scratch: Vec<u8>,
}

/// Separate raw + camera tracks and frame telemetry collected when click-zoom
/// is enabled so overlays and camera are composited cleanly after zooming.
struct PostCapture {
    raw_video: PathBuf,
    camera: Option<CameraTrack>,
    samples: Vec<FrameSample>,
    live_shortcut: Option<(f64, String)>,
}

impl PostCapture {
    fn open(dir: &Path, camera_edge: Option<u32>) -> Result<Self> {
        let camera = match camera_edge {
            Some(edge) => {
                let path = dir.join("camera.mp4");
                let encoder = media::encoder(CAPTURE_FPS, (edge, edge), &path)?;
                Some(CameraTrack { path, edge, encoder, scratch: Vec::new() })
            }
            None => None,
        };
        Ok(Self { raw_video: dir.join("raw.mp4"), camera, samples: Vec::new(), live_shortcut: None })
    }

    fn finish_and_render(self, output: &Path, size: (u32, u32), options: Options, fonts: &Fonts) -> Result<()> {
        let camera_video = match self.camera {
            Some(track) => {
                track.encoder.finish()?;
                Some((track.path, track.edge))
            }
            None => None,
        };
        zoom::render_post(PostRender {
            raw_video: &self.raw_video,
            camera_video: camera_video.as_ref().map(|(p, edge)| (p.as_path(), *edge)),
            output,
            size,
            fps: CAPTURE_FPS,
            samples: &self.samples,
            options,
            fonts,
        })
    }
}

fn record_take(
    target: &Target,
    options: &mut Options,
    fonts: &Fonts,
    directory: &Path,
    commands: &Receiver<Command>,
    status: &mut impl FnMut(Status),
    inputs: &mut Inputs,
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
    let muted = &mut inputs.muted;
    let mut camera = if options.camera == CameraShape::Off {
        None
    } else {
        let edge = options.camera_edge(size.0, size.1);
        Some(match inputs.camera.take() {
            Some(session) => session.into_camera(edge)?,
            None => Camera::open(edge)?,
        })
    };
    let mut audio = Vec::new();
    for source in AudioSource::ALL {
        if options.audio[source as usize] {
            audio.push(Sound::open(source, dir).with_context(|| format!("Cannot record {}", source.label()))?);
        }
    }
    let mut screen = target.open(CAPTURE_FPS)?;
    let mut post =
        (options.zoom != Zoom::Off).then(|| PostCapture::open(dir, camera.as_ref().map(Camera::edge))).transpose()?;
    let mut encoder = media::encoder(CAPTURE_FPS, size, post.as_ref().map_or(&source, |p| &p.raw_video))?;
    let mut clock = Clock::default();
    let mut effects = Effects::default();
    let mut shortcut_monitor: Option<Box<dyn ShortcutMonitor>> =
        options.shortcuts.then(|| platform.recording_shortcuts());
    let mut shortcut_batch: Vec<String> = Vec::new();
    let mut shortcut = None;
    let mut written: u64 = 0;
    let mut captured: u64 = 0;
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
        // Drain newly pressed shortcuts from the event-driven monitor (or platform poll).
        if running && options.shortcuts && let Some(monitor) = &mut shortcut_monitor {
            shortcut_batch.clear();
            monitor.drain(&mut shortcut_batch);
            if let Some(next) = shortcut_batch.pop() {
                if let Some(post) = &mut post {
                    post.live_shortcut = Some((elapsed.as_secs_f64(), next.clone()));
                }
                shortcut = Some(next);
            }
        }
        if let Some(post) = &mut post
            && let Some((at, _)) = &post.live_shortcut
            && elapsed.as_secs_f64() - at >= effects::SHORTCUT_DURATION
        {
            post.live_shortcut = None;
        }
        if now >= next_status {
            let shown = match &post {
                Some(post) => post.live_shortcut.as_ref().map(|(_, s)| s.clone()),
                None => effects.shown_shortcut().map(str::to_owned),
            };
            status(if running {
                Status::Live { seconds: elapsed.as_secs(), levels, shortcut: shown }
            } else {
                Status::Paused(elapsed.as_secs())
            });
            next_status = now + Duration::from_millis(120);
            levels = [0; 2];
        }
        let deadline = Duration::from_secs_f64(written as f64 / CAPTURE_FPS as f64);
        let wait = if running { deadline.saturating_sub(elapsed) } else { Duration::from_millis(25) };
        match commands.recv_timeout(wait.min(Duration::from_millis(10))) {
            Ok(Command::Stop) => break,
            Ok(Command::Restart) => return Ok(Take::Restart),
            Ok(Command::Mute(source, mute)) => {
                if let Some(sound) = audio.iter_mut().find(|s| s.source == source) {
                    if let Err(e) = sound.boundary(clock.elapsed(Instant::now())) {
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
                options.shortcuts = enabled;
                shortcut = None;
                if let Some(post) = &mut post {
                    post.live_shortcut = None;
                }
                effects.clear_shortcut();
                shortcut_monitor = enabled.then(|| platform.recording_shortcuts());
                continue;
            }
            Ok(Command::Cancel) | Err(RecvTimeoutError::Disconnected) => return Ok(Take::Cancelled),
            Ok(Command::Pause) => {
                clock.pause(Instant::now());
                effects = Effects::default();
                shortcut = None;
                if let Some(post) = &mut post {
                    post.live_shortcut = None;
                }
                shortcut_monitor = None;
                continue;
            }
            Ok(Command::Resume) => {
                let boundary = clock.elapsed(Instant::now());
                for sound in &mut audio {
                    if let Err(e) = sound.boundary(boundary) {
                        warning = Some(format!("Stopped early. Audio input failed. {e:#}"));
                        break 'capture;
                    }
                }
                if options.shortcuts {
                    shortcut_monitor = Some(platform.recording_shortcuts());
                }
                clock.resume(Instant::now());
                continue;
            }
            Err(RecvTimeoutError::Timeout) if !running || !wait.is_zero() => continue,
            Err(RecvTimeoutError::Timeout) => {}
        }
        let frame_time = elapsed.as_secs_f64();
        let mut captured_input: Option<(Option<(f32, f32)>, bool)> = None;
        let capture = screen.frame().and_then(|(frame, rect)| {
            ensure!(
                (frame.width, frame.height) == size && frame.bgrx.len() == size.0 as usize * size.1 as usize * 4,
                "The recorded area changed size"
            );
            let input = platform.recording_input(&target.display);
            if let Some(post) = &mut post {
                captured_input = Some((relative_pointer(input.pointer, rect), input.pressed));
                if let (Some(camera), Some(track)) = (&mut camera, &mut post.camera) {
                    camera.read_frame(&mut track.scratch)?;
                }
            } else {
                effects.draw(frame, rect, input, *options, frame_time);
                if let Some(camera) = &mut camera {
                    camera.draw(frame, *options)?;
                }
                effects.shortcut(frame, shortcut.take(), *options, frame_time, fonts);
            }
            Ok(frame)
        });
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
        captured += 1;
        let due = frames(elapsed, CAPTURE_FPS) + 1;
        // A sustained slowdown needs timestamp correction below. Feeding
        // four duplicate 4K frames per capture would compound the slowdown.
        let copies = match due.saturating_sub(written) {
            count @ 2..=4 => count,
            _ => 1,
        };
        let mut frame_shortcut = if post.is_some() { shortcut.take() } else { None };
        for copy in 0..copies {
            encoder.write(&frame.bgrx)?;
            if let Some(post) = &mut post {
                if let Some(track) = &mut post.camera {
                    track.encoder.write(&track.scratch)?;
                }
                if let Some((pointer, pressed)) = captured_input {
                    post.samples.push(FrameSample {
                        time: frame_time + copy as f64 / CAPTURE_FPS as f64,
                        pointer,
                        pressed,
                        shortcut: frame_shortcut.take(),
                        shortcuts_enabled: options.shortcuts,
                    });
                }
            }
            written += 1;
        }
    }
    let elapsed = clock.elapsed(Instant::now());
    drop(shortcut_monitor);
    drop(screen);
    drop(camera);
    if written == 0 {
        return Ok(Take::Cancelled);
    }
    log::debug!("Collected {captured} frames in {elapsed:.2?} of active recording, repeated {}", written - captured);
    let encoded = written as f64 / CAPTURE_FPS as f64;
    // If a sustained overload prevented the encoder from catching up, scale
    // the timestamps during remux instead of truncating the end of the audio.
    let duration = elapsed.as_secs_f64().max(encoded);
    let duration = if duration - encoded > 0.1 { duration } else { encoded };
    let tracks = audio.into_iter().map(|a| a.finish(duration)).collect::<Result<Vec<_>>>()?;
    encoder.finish()?;
    if let Some(post) = post {
        status(Status::Rendering);
        post.finish_and_render(&source, size, *options, fonts)?;
    }
    status(Status::Saving);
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
    fn delayed_audio_callbacks_keep_every_sample_across_empty_polls() -> Result<()> {
        struct Batched(u32);
        impl Audio for Batched {
            fn sample_rate(&self) -> u32 {
                48000
            }
            fn drain(&mut self, samples: &mut Vec<i16>) -> Result<()> {
                self.0 += 1;
                // Four 100 ms buffers with one late callback followed by a catch-up.
                if matches!(self.0, 10 | 28 | 30 | 40) {
                    samples.resize(4800 * 2, self.0 as i16);
                }
                Ok(())
            }
        }
        let folder = tempfile::tempdir()?;
        for source in AudioSource::ALL {
            let mut sound = Sound::from_device(source, folder.path(), Box::new(Batched(0)))?;
            for poll in 1..=40 {
                sound.drain(Some(Duration::from_millis(poll * 10)))?;
            }
            let pcm = fs::read(sound.finish(0.4)?.path)?;
            let (blocks, tail) = pcm.as_chunks::<{ 4800 * 4 }>();
            assert!(tail.is_empty());
            assert_eq!(blocks.len(), 4);
            for (block, expected) in blocks.iter().zip([10i16, 28, 30, 40]) {
                let wrong = block.as_chunks::<2>().0.iter().filter(|s| **s != expected.to_le_bytes()).count();
                assert_eq!(wrong, 0, "mismatched samples in {} callback {expected}", source.label());
            }
        }
        Ok(())
    }

    #[test]
    fn loopback_silence_stays_between_packets() -> Result<()> {
        struct Loopback(u32);
        impl Audio for Loopback {
            fn sample_rate(&self) -> u32 {
                1000
            }
            fn skips_silence(&self) -> bool {
                true
            }
            fn drain(&mut self, samples: &mut Vec<i16>) -> Result<()> {
                self.0 += 1;
                if matches!(self.0, 1 | 21) {
                    samples.extend([2000; 20]);
                }
                Ok(())
            }
        }
        let folder = tempfile::tempdir()?;
        let mut sound = Sound::from_device(AudioSource::Computer, folder.path(), Box::new(Loopback(0)))?;
        for poll in 1..=21 {
            sound.drain(Some(Duration::from_millis(poll * 10)))?;
        }
        let pcm = fs::read(sound.finish(0.21)?.path)?;
        let samples = pcm.as_chunks::<2>().0.iter().copied().map(i16::from_le_bytes).collect::<Vec<_>>();
        assert_eq!(samples, [&[2000; 20][..], &[0; 380], &[2000; 20]].concat());
        Ok(())
    }

    #[test]
    #[ignore = "needs FFmpeg with H.264 and AAC"]
    fn mixed_audio_survives_delayed_callbacks_in_the_original_mp4() -> Result<()> {
        // Give each input its own stereo channel so one can't conceal a gap
        // in the other after resampling, mixing and AAC compression.
        struct Tone {
            mic: bool,
            polls: u32,
        }
        impl Audio for Tone {
            fn sample_rate(&self) -> u32 {
                if self.mic { 44100 } else { 48000 }
            }
            fn drain(&mut self, samples: &mut Vec<i16>) -> Result<()> {
                self.polls += 1;
                // Mic sends 100 ms at a time, sometimes 80 ms late. Computer
                // audio delivers 20 ms blocks on an independent schedule.
                let (period, hz) = if self.mic { (10, 440.) } else { (2, 900.) };
                let ready = if self.mic {
                    matches!(self.polls % 40, 10 | 28 | 30 | 0)
                } else {
                    self.polls.is_multiple_of(period)
                };
                if !ready {
                    return Ok(());
                }
                let rate = self.sample_rate();
                for i in 0..rate * period / 100 {
                    let s = (8000. * (std::f32::consts::TAU * hz * i as f32 / rate as f32).sin()) as i16;
                    samples.extend(if self.mic { [s, 0] } else { [0, s] });
                }
                Ok(())
            }
        }
        let folder = tempfile::tempdir()?;
        let dir = folder.path();
        let mut mic = Sound::from_device(AudioSource::Mic, dir, Box::new(Tone { mic: true, polls: 0 }))?;
        let mut computer = Sound::from_device(AudioSource::Computer, dir, Box::new(Tone { mic: false, polls: 0 }))?;
        for poll in 1..=200 {
            let at = Some(Duration::from_millis(poll * 10));
            mic.drain(at)?;
            computer.drain(at)?;
        }
        let video = dir.join("video.mp4");
        let saved = dir.join("screen.mp4");
        let mut encoder = media::encoder(30, (160, 120), &video)?;
        let frame = vec![0; 160 * 120 * 4];
        for _ in 0..60 {
            encoder.write(&frame)?;
        }
        encoder.finish()?;
        media::mux(&video, &[mic.finish(2.)?, computer.finish(2.)?], &saved)?;
        let decoded = media::ffmpeg()?
            .arg("-i")
            .arg(saved)
            .args(["-map", "0:a", "-ac", "2", "-ar", "48000", "-f", "s16le", "pipe:1"])
            .output()?;
        ensure!(decoded.status.success(), "{}", String::from_utf8_lossy(&decoded.stderr));
        let windows = decoded.stdout.as_chunks::<{ 480 * 4 }>().0;
        assert!(windows.len() >= 199);
        for (i, block) in windows.iter().enumerate().take(199).skip(1) {
            for channel in 0..2 {
                let energy = block
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .skip(channel)
                    .step_by(2)
                    .map(|&bytes| f64::from(i16::from_le_bytes(bytes)).powi(2))
                    .sum::<f64>();
                assert!((energy / 480.).sqrt() > 2000., "dropout in channel {channel} at {} ms", i * 10);
            }
        }
        Ok(())
    }

    #[test]
    fn first_packet_after_unmute_excludes_the_muted_prefix() -> Result<()> {
        struct Microphone(u32);
        impl Audio for Microphone {
            fn sample_rate(&self) -> u32 {
                1000
            }
            fn drain(&mut self, samples: &mut Vec<i16>) -> Result<()> {
                self.0 += 1;
                if self.0 == 3 {
                    // The device's 100 ms buffer began 80 ms before unmute.
                    samples.extend([1234; 80 * 2]);
                    samples.extend([5678; 20 * 2]);
                }
                Ok(())
            }
        }
        let folder = tempfile::tempdir()?;
        let mut mic = Sound::from_device(AudioSource::Mic, folder.path(), Box::new(Microphone(0)))?;
        mic.boundary(Duration::from_millis(80))?;
        mic.drain(Some(Duration::from_millis(90)))?;
        mic.drain(Some(Duration::from_millis(100)))?;
        let pcm = fs::read(mic.finish(0.1)?.path)?;
        let samples = pcm.as_chunks::<2>().0.iter().copied().map(i16::from_le_bytes).collect::<Vec<_>>();
        assert_eq!(samples, [&[0; 160][..], &[5678; 40]].concat());
        Ok(())
    }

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
        mic.boundary(at(10))?;
        assert_eq!(mic.drain(None)?, 0);
        mic.boundary(at(20))?;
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
        let target = Target::new(
            capture.display,
            (capture.image.width as i32, capture.image.height as i32),
            // The 24% camera overlay also has an odd edge (53 px).
            bluesnap_platform::PixelRect { x: 8, y: 4, width: 305, height: 223 },
            None,
        );
        let mut options = Options { countdown: 0, camera: CameraShape::Circle, ..Options::default() };
        let fonts = Arc::new(Fonts::empty());
        let dir = tempfile::tempdir()?;
        let (tx, rx) = mpsc::channel();
        let mut paused = false;
        let mut start = None;
        let camera = Session::start(options.camera_edge(305, 223));
        futures::executor::block_on(camera.preview())?;
        let mut clip = run(
            target.clone(),
            &mut options,
            fonts.clone(),
            dir.path().into(),
            rx,
            Some(camera),
            |status| match status {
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
            },
        )?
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
            run(target.clone(), &mut screen_only, fonts.clone(), dir.path().into(), rx, None, |status| match status {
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
            let result = run(target.clone(), &mut options, fonts.clone(), dir.path().into(), rx, None, |status| {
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
