//! FFmpeg is optional. Only the recorder starts it. All arguments are passed
//! directly, including device names and paths with spaces or non-ASCII text.

use std::ffi::OsStr;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;

use anyhow::{Context, Result, bail, ensure};

use super::{Format, Options, Quality};

pub fn ffmpeg() -> Result<Command> {
    let name = if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" };
    let exe = if let Some(path) = std::env::var_os("BLUESNAP_FFMPEG") {
        PathBuf::from(path)
    } else {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let sidecar = std::env::current_exe()?.with_file_name(name);
        let extra = if cfg!(target_os = "macos") { &["/opt/homebrew/bin", "/usr/local/bin"][..] } else { &[] };
        std::iter::once(sidecar)
            .chain(extra.iter().map(|p| Path::new(p).join(name)))
            .chain(std::env::split_paths(&path).filter(|p| p.is_absolute()).map(|p| p.join(name)))
            .find(|p| p.is_file())
            .context("Install FFmpeg with libx264 to record MP4 or GIF. Put it on PATH or set BLUESNAP_FFMPEG to the executable, then restart BlueSnap.")?
    };
    let mut command = Command::new(exe);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000); // CREATE_NO_WINDOW
    }
    // FFmpeg can otherwise start a filter pool per logical CPU, including
    // for the camera and for each single-frame preview.
    command.args(["-hide_banner", "-nostdin", "-loglevel", "error", "-y", "-filter_threads", "2"]);
    Ok(command)
}

/// Drain stderr concurrently so a full pipe cannot stop capture. Always reap
/// the child, including on cancellation, a failed write or camera setup error.
pub struct Process {
    pub child: Child,
    errors: Option<thread::JoinHandle<String>>,
}

impl Process {
    pub fn spawn(command: &mut Command) -> Result<Self> {
        let mut child = command.stderr(Stdio::piped()).spawn().context("Could not launch FFmpeg")?;
        let mut stderr = child.stderr.take().unwrap();
        let errors = thread::spawn(move || {
            let mut bytes = [0; 2048];
            let mut message = Vec::new();
            while let Ok(n) = stderr.read(&mut bytes) {
                if n == 0 {
                    break;
                }
                if message.len() < 4096 {
                    message.extend_from_slice(&bytes[..n]);
                }
            }
            String::from_utf8_lossy(&message).trim().to_owned()
        });
        Ok(Self { child, errors: Some(errors) })
    }

    pub fn finish(mut self) -> Result<()> {
        drop(self.child.stdin.take());
        let status = self.child.wait()?;
        let message = self.errors.take().unwrap().join().unwrap_or_default();
        ensure!(status.success(), "FFmpeg exited with {status}. {message}");
        Ok(())
    }

    pub fn write(&mut self, pixels: &[u8]) -> Result<()> {
        if let Err(error) = self.child.stdin.as_mut().unwrap().write_all(pixels) {
            let message = self.errors.take().unwrap().join().unwrap_or_default();
            bail!("Video encoding failed ({error}). {message}");
        }
        Ok(())
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn h264(cmd: &mut Command, options: Options, height: u32) {
    let crf = match options.quality {
        Quality::Compact => "26",
        Quality::Balanced => "22",
        Quality::High => "15",
    };
    // Frame threads and lookahead each retain full-resolution pictures.
    // Keep B frames for compression, with a short queue for live capture.
    let limit = if options.fps > 30 || height > 1080 { 6 } else { 3 };
    let threads = thread::available_parallelism().map_or(2, |n| n.get()).min(limit);
    cmd.args(["-c:v", "libx264", "-preset", "veryfast", "-crf", crf, "-threads:v", &threads.to_string()]);
    cmd.args(["-x264-params", "rc-lookahead=4:sync-lookahead=1", "-pix_fmt", "yuv420p", "-movflags", "+faststart"]);
}

pub fn encoder(options: Options, size: (u32, u32), path: &Path) -> Result<Process> {
    let mut cmd = ffmpeg()?;
    let (width, height) = size;
    let (w, h) = options.output_size(size);
    cmd.args([
        "-f",
        "rawvideo",
        "-pix_fmt",
        "bgr0",
        "-s",
        &format!("{width}x{height}"),
        "-framerate",
        &options.fps.to_string(),
        "-i",
        "pipe:0",
    ]);
    // Avoid copying every frame through a pad filter when the source is
    // already even. When padding is needed never capture outside the crop.
    if w < width || h < height {
        cmd.args(["-vf", &format!("scale={w}:{h}:flags=lanczos,setsar=1")]);
    } else if (w, h) != size {
        cmd.args(["-vf", &format!("pad={w}:{h}")]);
    }
    h264(&mut cmd, options, h);
    Process::spawn(cmd.arg(path).stdin(Stdio::piped()).stdout(Stdio::null()))
}

pub fn retime(source: &Path, ratio: f64, path: &Path) -> Result<()> {
    let mut cmd = ffmpeg()?;
    cmd.args(["-itsscale", &ratio.to_string(), "-i"]).arg(source).args(["-c:v", "copy", "-movflags", "+faststart"]);
    Process::spawn(cmd.arg(path))?.finish()
}

pub struct Track {
    pub path: PathBuf,
    pub rate: u32,
}

fn aac(cmd: &mut Command, mono: bool) {
    cmd.args(["-c:a", "aac", "-b:a", if mono { "96k" } else { "128k" }]);
}

pub fn mux(source: &Path, tracks: &[Track], mono: bool, path: &Path) -> Result<()> {
    let mut cmd = ffmpeg()?;
    cmd.arg("-i").arg(source);
    for track in tracks {
        cmd.args(["-f", "s16le", "-ar", &track.rate.to_string(), "-ac", "2", "-i"]).arg(&track.path);
    }
    if tracks.len() == 2 {
        cmd.args([
            "-filter_complex_threads",
            "2",
            "-filter_complex",
            "[1:a][2:a]amix=inputs=2:duration=longest[mix]",
            "-map",
            "0:v",
            "-map",
            "[mix]",
        ]);
    } else {
        cmd.args(["-map", "0:v", "-map", "1:a"]);
    }
    if mono {
        cmd.args(["-ac", "1"]);
    }
    aac(&mut cmd, mono);
    cmd.args(["-c:v", "copy", "-movflags", "+faststart"]);
    Process::spawn(cmd.arg(path))?.finish()
}

#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub enum Aspect {
    #[default]
    Original,
    Wide,
    Square,
    Portrait,
}

#[derive(Clone, Copy, PartialEq)]
pub struct Edit {
    pub start: f64,
    pub end: f64,
    pub volume: u32,
    pub blur_frames: u8,
    pub aspect: Aspect,
    pub background: Option<u32>,
    pub format: Format,
}

impl Edit {
    pub fn new(duration: f64, format: Format) -> Self {
        Self {
            start: 0.,
            end: duration,
            volume: 100,
            blur_frames: 1,
            aspect: Aspect::Original,
            background: None,
            format,
        }
    }

    fn filter(&self) -> String {
        let mut filters = vec!["pad=ceil(iw/2)*2:ceil(ih/2)*2".to_owned()];
        let color = self.background.unwrap_or(0);
        if self.background.is_some() {
            filters.push(format!("pad=iw+80:ih+80:40:40:0x{color:06x}"));
        }
        if self.aspect != Aspect::Original {
            let ratio = match self.aspect {
                Aspect::Wide => "16/9",
                Aspect::Portrait => "9/16",
                _ => "1",
            };
            filters.push(format!("pad=w='ceil(max(iw,ih*({ratio}))/2)*2':h='ceil(max(ih,iw/({ratio}))/2)*2':x=(ow-iw)/2:y=(oh-ih)/2:color=0x{color:06x}"));
        }
        filters.join(",")
    }
}

fn audio_edit(cmd: &mut Command, volume: u32, mono: bool) {
    if volume == 0 {
        cmd.arg("-an");
    } else {
        if volume != 100 {
            cmd.args(["-af", &format!("volume={:.2}", volume as f32 / 100.)]);
        }
        aac(cmd, mono);
    }
}

/// Per-frame palettes keep memory bounded even for a long recording. A
/// single global palette with split/palettegen buffers every decoded frame.
pub fn export(source: &Path, edit: Edit, options: Options, path: &Path) -> Result<()> {
    ensure!(edit.start >= 0. && edit.end > edit.start, "Select a non-empty time range");
    let mut cmd = ffmpeg()?;
    cmd.args(["-ss", &format!("{:.6}", edit.start), "-threads:v", "2", "-i"])
        .arg(source)
        .args(["-t", &format!("{:.6}", edit.end - edit.start)]);
    // Temporal blending on export keeps stationary content sharp. The trim
    // preview decodes a single still, so it only applies the spatial filters.
    let filter = match edit.blur_frames {
        2 => format!("tmix=frames=2:weights='1 3',{}", edit.filter()),
        3 => format!("tmix=frames=3:weights='1 2 3',{}", edit.filter()),
        _ => edit.filter(),
    };
    match edit.format {
        Format::Gif => {
            let colors = match options.quality {
                Quality::Compact => 64,
                Quality::Balanced => 128,
                Quality::High => 256,
            };
            let fps = options.fps.min(24);
            let graph = format!(
                "{filter},fps={fps}:round=up,split[a][b];[a]palettegen=stats_mode=single:max_colors={colors}:reserve_transparent=0[p];[b][p]paletteuse=new=1:dither=bayer"
            );
            cmd.args(["-an", "-filter_complex_threads", "1", "-filter_complex", &graph, "-loop", "0", "-f", "gif"]);
        }
        Format::Mp4 => {
            cmd.args(["-vf", &filter]);
            h264(&mut cmd, options, options.max_height);
            audio_edit(&mut cmd, edit.volume, options.mono);
            cmd.args(["-f", "mp4"]);
        }
    }
    Process::spawn(cmd.arg(path))?.finish()
}

/// Stage edits separately and only replace a file explicitly named in the save dialog.
pub fn save_copy(source: &Path, edit: Edit, options: Options, selected: &Path, duration: f64) -> Result<PathBuf> {
    let destination = with_extension(selected.to_owned(), edit.format)?;
    if destination.try_exists()? {
        ensure!(
            destination.canonicalize()? != source.canonicalize()?,
            "Choose a different name to keep the original recording"
        );
        ensure!(destination == selected, "That file already exists. Select it explicitly or choose a different name");
    }
    let parent = destination.parent().context("Missing destination folder")?;
    let tmp = tempfile::NamedTempFile::new_in(parent)?.into_temp_path();
    let original = Edit::new(duration, options.format);
    if edit == original {
        std::fs::copy(source, &tmp)?;
    } else if edit.format == Format::Mp4 && edit == (Edit { volume: edit.volume, ..original }) {
        // Changing only the volume can preserve the H.264 stream byte for byte.
        let mut cmd = ffmpeg()?;
        cmd.arg("-i").arg(source).args(["-c:v", "copy", "-movflags", "+faststart", "-f", "mp4"]);
        audio_edit(&mut cmd, edit.volume, options.mono);
        Process::spawn(cmd.arg(&tmp))?.finish()?;
    } else {
        export(source, edit, options, &tmp)?;
    }
    if destination == selected {
        tmp.persist(&destination)?;
    } else {
        tmp.persist_noclobber(&destination)?;
    }
    Ok(destination)
}

/// Seek only the current preview frame. Raw BGRA is GPUI's texture format.
pub fn preview(source: &Path, time: f64, edit: Edit) -> Result<Vec<u8>> {
    let filter = format!(
        "{},scale=640:320:force_original_aspect_ratio=decrease,pad=640:320:(ow-iw)/2:(oh-ih)/2:0x14171c",
        edit.filter()
    );
    let output = ffmpeg()?
        .args(["-ss", &format!("{time:.6}"), "-threads:v", "2", "-i"])
        .arg(source)
        .args(["-frames:v", "1", "-vf", &filter, "-pix_fmt", "bgra", "-threads:v", "1", "-f", "rawvideo", "pipe:1"])
        .output()?;
    ensure!(output.status.success() && output.stdout.len() == 640 * 320 * 4, "Could not decode preview");
    Ok(output.stdout)
}

fn with_extension(path: PathBuf, format: Format) -> Result<PathBuf> {
    let ext = format.extension();
    match path.extension().and_then(OsStr::to_str) {
        None => Ok(path.with_extension(ext)),
        Some(actual) if actual.eq_ignore_ascii_case(ext) => Ok(path),
        _ => bail!("Choose a file with the .{ext} extension"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn never_change_an_explicit_extension_silently() {
        let p = |s: &str| PathBuf::from(s);
        assert_eq!(with_extension(p("Demo"), Format::Gif).unwrap(), p("Demo.gif"));
        assert_eq!(with_extension(p("Demo.MP4"), Format::Mp4).unwrap(), p("Demo.MP4"));
        assert!(with_extension(p("Demo.png"), Format::Gif).is_err());
    }

    #[test]
    fn export_preserves_original_and_unconfirmed_destinations() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let original = folder.path().join("original.mp4");
        let copy = folder.path().join("copy");
        std::fs::write(&original, b"clip")?;
        let save = |path: &Path| save_copy(&original, Edit::new(1., Format::Mp4), Options::default(), path, 1.);
        assert!(save(&original).is_err());
        let saved = save(&copy)?;
        assert_eq!(std::fs::read(&saved)?, b"clip");
        std::fs::write(&saved, b"existing")?;
        assert!(save(&copy).is_err());
        assert_eq!(std::fs::read(saved)?, b"existing");
        Ok(())
    }

    // Run explicitly on a machine with the optional recording dependency.
    #[test]
    #[ignore = "needs FFmpeg with libx264 and ffprobe on PATH"]
    fn recording_media_round_trip() -> Result<()> {
        use std::fs;
        let folder = tempfile::tempdir()?;
        let path = |name: &str| folder.path().join(name);
        let probe = |file: &Path| {
            let output = Command::new("ffprobe")
                .args([
                    "-v",
                    "error",
                    "-show_entries",
                    "stream=codec_name,width,height,duration,channels,pix_fmt",
                    "-of",
                    "json",
                ])
                .arg(file)
                .output()
                .unwrap();
            assert!(output.status.success());
            serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap()["streams"].clone()
        };
        let src = path("odd size.mp4");
        let options = Options { fps: 15, ..Options::default() };
        let mut video = encoder(options, (121, 77), &src)?;
        for frame in 0..30 {
            video.write(&[frame * 7, 40, 120, 0].repeat(121 * 77))?;
        }
        video.finish()?;
        let streams = probe(&src);
        assert_eq!(streams[0]["codec_name"], "h264");
        assert_eq!(streams[0]["pix_fmt"], "yuv420p");
        assert_eq!(streams[0]["width"], 122);
        assert_eq!(streams[0]["height"], 78);
        let original = Edit::new(2., Format::Mp4);
        assert_ne!(preview(&src, 0., original)?, preview(&src, 1., original)?);

        let tone = |rate: u32| -> Result<Track> {
            let path = path(&format!("tone-{rate}.pcm"));
            let mut audio = fs::File::create(&path)?;
            let samples = (0..rate * 2)
                .flat_map(|i| {
                    let v = ((i as f64 / rate as f64 * 2764.6).sin() * 6000.) as i16;
                    [v.to_le_bytes(), v.to_le_bytes()].concat()
                })
                .collect::<Vec<_>>();
            audio.write_all(&samples)?;
            Ok(Track { path, rate })
        };
        let mix = path("mixed.mp4");
        mux(&src, &[tone(48000)?, tone(44100)?], true, &mix)?;
        let streams = probe(&mix);
        assert_eq!(streams[1]["codec_name"], "aac");
        assert_eq!(streams[1]["channels"], 1);
        let duration = |v: &serde_json::Value| v["duration"].as_str().unwrap().parse::<f64>().unwrap();
        assert!((duration(&streams[1]) - 2.).abs() < 0.1, "{streams}");
        let timed = path("timed.mp4");
        retime(&src, 1.5, &timed)?;
        assert!((duration(&probe(&timed)[0]) - 3.).abs() < 0.1);
        let single = path("single.mp4");
        mux(&src, &[tone(48000)?], false, &single)?;
        assert_eq!(probe(&single)[1]["channels"], 2);

        let bitstream = |file: &Path| -> Result<Vec<u8>> {
            let output =
                ffmpeg()?.arg("-i").arg(file).args(["-c:v", "copy", "-an", "-f", "h264", "pipe:1"]).output()?;
            ensure!(output.status.success() && !output.stdout.is_empty());
            Ok(output.stdout)
        };
        for volume in [0, 50] {
            let output = path(&format!("volume-{volume}.mp4"));
            save_copy(&single, Edit { volume, ..original }, options, &output, 2.)?;
            assert_eq!(probe(&output).as_array().unwrap().len(), if volume == 0 { 1 } else { 2 });
            assert!(bitstream(&output)? == bitstream(&single)?);
        }

        let mut edit = Edit::new(1.5, Format::Mp4);
        edit.start = 0.5;
        edit.volume = 0;
        edit.blur_frames = 3;
        edit.aspect = Aspect::Square;
        edit.background = Some(0x336fea);
        let trimmed = path("trimmed.mp4");
        save_copy(&mix, edit, options, &trimmed, 2.)?;
        let streams = probe(&trimmed);
        assert_eq!(streams.as_array().unwrap().len(), 1);
        assert_eq!(streams[0]["height"], 202);
        assert_eq!(streams[0]["width"], 202);
        assert!((duration(&streams[0]) - 1.).abs() < 0.1);

        let gif = path("loop.gif");
        edit.format = Format::Gif;
        export(&mix, edit, options, &gif)?;
        let streams = probe(&gif);
        assert_eq!(streams[0]["codec_name"], "gif");
        assert!(fs::read(&gif)?.windows(11).any(|w| w == b"NETSCAPE2.0"));
        assert!((duration(&streams[0]) - 1.).abs() < 0.15);
        assert_eq!(preview(&gif, 0.4, original)?.len(), 640 * 320 * 4);
        let second = path("trimmed.gif");
        export(&gif, Edit::new(0.45, Format::Gif), options, &second)?;
        assert!((duration(&probe(&second)[0]) - 0.45).abs() < 0.15);
        Ok(())
    }
}
