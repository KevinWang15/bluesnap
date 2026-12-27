//! FFmpeg is optional. Only the recorder starts it. All arguments are passed
//! directly, including device names and paths with spaces or non-ASCII text.

use std::ffi::OsStr;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;

use anyhow::{Context, Result, bail, ensure};

use bluesnap_platform::{PixelRect, recording::Format};

use super::scratch::Scratch;

/// Geometry and timing of the encoded file, including single-pixel padding.
#[derive(Clone)]
pub(super) struct Source {
    pub path: PathBuf,
    pub duration: f64,
    pub fps: u32,
    pub size: (u32, u32),
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Quality {
    Compact,
    Balanced,
    Full,
}

/// Only resolve FFmpeg when a recording operation needs it. Do not cache
/// misses: a user can install it while the tray app is running.
pub(super) fn ffmpeg_path() -> Option<PathBuf> {
    let name = if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" };
    let sidecar = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_owned));
    let path = std::env::var_os("PATH").unwrap_or_default();
    let live_path = bluesnap_platform::live_path_dirs();
    // The tray app may have inherited PATH before FFmpeg was installed.
    // Combine process PATH, live OS Registry PATH (Windows), and common install folders.
    #[cfg(windows)]
    let extra = [
        dirs::data_local_dir().map(|p| p.join("Microsoft/WinGet/Links")),
        std::env::var_os("ProgramFiles").map(|p| PathBuf::from(p).join("WinGet/Links")),
        dirs::data_local_dir().map(|p| p.join("Programs/FFmpeg/bin")),
        dirs::home_dir().map(|p| p.join("scoop/shims")),
        std::env::var_os("ProgramData").map(|p| PathBuf::from(p).join("chocolatey/bin")),
    ]
    .into_iter()
    .flatten();
    #[cfg(target_os = "macos")]
    let extra = ["/opt/homebrew/bin", "/usr/local/bin"].into_iter().map(PathBuf::from);
    #[cfg(not(any(windows, target_os = "macos")))]
    let extra = std::iter::empty();
    let dirs = sidecar.into_iter().chain(std::env::split_paths(&path)).chain(live_path).chain(extra);
    find_ffmpeg(bluesnap_platform::live_env_var("BLUESNAP_FFMPEG").map(PathBuf::from), dirs, name)
}

fn find_ffmpeg(custom: Option<PathBuf>, dirs: impl IntoIterator<Item = PathBuf>, name: &str) -> Option<PathBuf> {
    let usable = |path: &PathBuf| {
        let Ok(meta) = path.metadata() else { return false };
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if meta.permissions().mode() & 0o111 == 0 {
                return false;
            }
        }
        meta.is_file()
    };
    // An explicit override is authoritative, including when it is broken.
    if let Some(file) = custom {
        return Some(file).filter(usable);
    }
    dirs.into_iter().filter(|p| p.is_absolute()).map(|p| p.join(name)).find(usable)
}

pub fn ffmpeg() -> Result<Command> {
    let exe =
        ffmpeg_path().context("FFmpeg is unavailable. See the FFmpeg installation guide in the BlueSnap README.")?;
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

/// Standard Rec.709 limited-range color tags and web-ready MP4 atom placement.
const MP4_COLOR_FLAGS: &[&str] = &[
    "-color_range",
    "tv",
    "-colorspace",
    "bt709",
    "-color_primaries",
    "bt709",
    "-color_trc",
    "bt709",
    "-movflags",
    "+faststart",
];

fn h264(cmd: &mut Command, quality: Quality, fps: u32, height: u32) {
    let crf = match quality {
        Quality::Compact => "26",
        Quality::Balanced => "22",
        Quality::Full => "15",
    };
    // Frame threads and lookahead each retain full-resolution pictures.
    // Keep B frames for compression, with a short queue for live capture.
    let limit = if fps > 30 || height == 0 || height > 1080 { 6 } else { 3 };
    let threads = thread::available_parallelism().map_or(2, |n| n.get()).min(limit);
    cmd.args(["-c:v", "libx264", "-preset", "veryfast", "-crf", crf, "-threads:v", &threads.to_string()]);
    cmd.args(["-x264-params", "rc-lookahead=4:sync-lookahead=1", "-pix_fmt", "yuv420p"]);
    cmd.args(MP4_COLOR_FLAGS);
}

pub fn encoded_size((w, h): (u32, u32)) -> (u32, u32) {
    (w.next_multiple_of(2), h.next_multiple_of(2))
}

#[derive(Clone, Copy, Debug)]
enum LiveEncoder {
    X264,
    #[cfg(any(target_os = "macos", test))]
    VideoToolbox,
    #[cfg(windows)]
    Nvenc,
    #[cfg(windows)]
    Qsv,
    #[cfg(windows)]
    Amf,
}

impl LiveEncoder {
    fn configure(self, cmd: &mut Command, fps: u32, size: (u32, u32), input: &str) {
        let (width, height) = size;
        let (w, h) = encoded_size(size);
        cmd.args([
            "-f",
            "rawvideo",
            "-pix_fmt",
            "bgr0",
            "-s",
            &format!("{width}x{height}"),
            "-framerate",
            &fps.to_string(),
            "-i",
            input,
        ]);
        // Pad only the right/bottom edge of an odd selection. No pixels
        // outside the selected area may enter the encoder. Convert RGB -> YUV
        // explicitly with BT.709 limited-range coefficients to match the stream tags.
        let vf = if (w, h) != size {
            format!("pad={w}:{h},scale=out_color_matrix=bt709:out_range=tv")
        } else {
            "scale=out_color_matrix=bt709:out_range=tv".to_owned()
        };
        cmd.args(["-vf", &vf]);
        self.configure_codec(cmd, fps, h);
    }

    fn configure_codec(self, cmd: &mut Command, fps: u32, h: u32) {
        match self {
            Self::X264 => h264(cmd, Quality::Full, fps, h),
            #[cfg(any(target_os = "macos", test))]
            Self::VideoToolbox => {
                // Request hardware explicitly. If unavailable, use our bounded
                // x264 settings instead of Apple's implicit software fallback.
                cmd.args(["-c:v", "h264_videotoolbox", "-allow_sw", "0", "-realtime", "1", "-q:v", "80", "-pix_fmt", "nv12"]);
                cmd.args(MP4_COLOR_FLAGS);
            }
            #[cfg(windows)]
            Self::Nvenc => {
                cmd.args(["-c:v", "h264_nvenc", "-preset", "p4", "-tune", "ll", "-rc", "vbr", "-cq", "18", "-b:v", "0", "-pix_fmt", "nv12"]);
                cmd.args(MP4_COLOR_FLAGS);
            }
            #[cfg(windows)]
            Self::Qsv => {
                cmd.args(["-c:v", "h264_qsv", "-preset", "veryfast", "-global_quality", "18", "-pix_fmt", "nv12"]);
                cmd.args(MP4_COLOR_FLAGS);
            }
            #[cfg(windows)]
            Self::Amf => {
                cmd.args(["-c:v", "h264_amf", "-quality", "speed", "-rc", "cqp", "-qp_i", "18", "-qp_p", "18", "-pix_fmt", "nv12"]);
                cmd.args(MP4_COLOR_FLAGS);
            }
        }
    }

    /// A codec in FFmpeg's list does not guarantee the current hardware can
    /// encode the selected size. Exercise the actual path with one black frame
    /// before the recording clock starts, without writing a temporary file.
    #[cfg(any(windows, target_os = "macos", all(test, unix)))]
    fn probe(self, fps: u32, size: (u32, u32)) -> bool {
        use std::time::{Duration, Instant};
        let Ok(mut cmd) = ffmpeg() else { return false };
        #[cfg(windows)]
        {
            let (w, h) = encoded_size(size);
            cmd.args(["-f", "lavfi", "-i", &format!("color=c=black:s={w}x{h}:r={fps}:d=0.05")]);
            cmd.args(["-vf", "format=bgr0,scale=out_color_matrix=bt709:out_range=tv"]);
            self.configure_codec(&mut cmd, fps, h);
            cmd.args(["-frames:v", "1", "-f", "h264", "NUL"]).stdin(Stdio::null()).stdout(Stdio::null());
        }
        #[cfg(not(windows))]
        {
            self.configure(&mut cmd, fps, size, "/dev/zero");
            cmd.args(["-frames:v", "1", "-f", "h264", "pipe:1"]).stdin(Stdio::null()).stdout(Stdio::null());
        }
        let Ok(mut process) = Process::spawn(&mut cmd) else { return false };
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            match process.child.try_wait() {
                Ok(Some(status)) => return status.success(),
                Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(10)),
                _ => return false, // Process::drop terminates and reaps a stuck probe.
            }
        }
    }

    fn select(fps: u32, size: (u32, u32)) -> Self {
        #[cfg(target_os = "macos")]
        if Self::VideoToolbox.probe(fps, size) {
            return Self::VideoToolbox;
        }
        #[cfg(windows)]
        for candidate in [Self::Nvenc, Self::Qsv, Self::Amf] {
            if candidate.probe(fps, size) {
                return candidate;
            }
        }
        let _ = (fps, size);
        Self::X264
    }
}

pub fn encoder(fps: u32, size: (u32, u32), path: &Path) -> Result<Process> {
    let mut cmd = ffmpeg()?;
    let codec = LiveEncoder::select(fps, size);
    log::debug!("Recording {}×{} at {fps} fps with {codec:?}", size.0, size.1);
    codec.configure(&mut cmd, fps, size, "pipe:0");
    Process::spawn(cmd.arg(path).stdin(Stdio::piped()).stdout(Stdio::null()))
}

/// Streams raw BGRX frames from an encoded MP4 one frame at a time so
/// post-processing stays O(1) in memory regardless of recording length.
pub struct Decoder {
    process: Process,
    stdout: std::process::ChildStdout,
}

impl Decoder {
    pub fn open(path: &Path, size: (u32, u32)) -> Result<Self> {
        let mut cmd = ffmpeg()?;
        cmd.args(["-threads:v", "2", "-i"]).arg(path);
        // Convert out of 4:2:0 before stripping single-pixel encoder padding so
        // odd dimensions are never rounded down to the chroma grid.
        if encoded_size(size) != size {
            cmd.args(["-vf", &format!("format=bgr0,crop={}:{}:0:0:exact=1", size.0, size.1)]);
        }
        cmd.args(["-an", "-pix_fmt", "bgr0", "-threads:v", "1", "-f", "rawvideo", "pipe:1"]);
        let mut process = Process::spawn(cmd.stdin(Stdio::null()).stdout(Stdio::piped()))?;
        let stdout = process.child.stdout.take().unwrap();
        Ok(Self { process, stdout })
    }

    /// Reads the next full BGRX frame into `buf`. Returns `Ok(false)` at clean EOF.
    pub fn read_frame(&mut self, buf: &mut [u8]) -> Result<bool> {
        let mut filled = 0;
        while filled < buf.len() {
            match self.stdout.read(&mut buf[filled..]) {
                Ok(0) => {
                    if filled == 0 {
                        return Ok(false);
                    }
                    bail!("Truncated video frame while decoding ({filled}/{} bytes)", buf.len());
                }
                Ok(n) => filled += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e).context("Could not read decoded video frame"),
            }
        }
        Ok(true)
    }

    pub fn finish(self) -> Result<()> {
        drop(self.stdout);
        self.process.finish()
    }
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

fn aac(cmd: &mut Command) {
    cmd.args(["-c:a", "aac", "-b:a", "128k"]);
}

pub fn mux(source: &Path, tracks: &[Track], path: &Path) -> Result<()> {
    let mut cmd = ffmpeg()?;
    cmd.arg("-i").arg(source);
    for track in tracks {
        cmd.args(["-f", "s16le", "-ar", &track.rate.to_string(), "-ac", "2", "-i"]).arg(&track.path);
    }
    if tracks.len() == 2 {
        // Preserve the level of one input when the other is silent or muted.
        // One millisecond of lookahead limits peaks on overlapping inputs.
        cmd.args([
            "-filter_complex_threads",
            "2",
            "-filter_complex",
            "[1:a][2:a]amix=inputs=2:duration=longest:normalize=0,alimiter=limit=0.95:level=0:attack=1[mix]",
            "-map",
            "0:v",
            "-map",
            "[mix]",
        ]);
    } else {
        cmd.args(["-map", "0:v", "-map", "1:a"]);
    }
    aac(&mut cmd);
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
    pub aspect: Aspect,
    /// Relative position along the one axis that can be cropped.
    pub crop_position: f32,
    pub quality: Quality,
    pub max_height: u32,
    pub mp4_fps: u32,
    pub gif_fps: u32,
}

impl Edit {
    pub fn new(duration: f64) -> Self {
        Self {
            start: 0.,
            end: duration,
            volume: 100,
            aspect: Aspect::Original,
            crop_position: 0.5,
            quality: Quality::Full,
            max_height: 0,
            mp4_fps: 0,
            gif_fps: 15,
        }
    }

    /// Both the editor and FFmpeg use this rectangle in source pixels.
    /// Align the cut to the 4:2:0 chroma grid and keep the full shorter side.
    pub fn crop(&self, (w, h): (u32, u32)) -> Option<PixelRect> {
        let (rw, rh) = match self.aspect {
            Aspect::Original => return None,
            Aspect::Wide => (16, 9),
            Aspect::Square => (1, 1),
            Aspect::Portrait => (9, 16),
        };
        let even = |n: u32, d: u32| ((n + d) / (2 * d)).max(1) * 2;
        let width = w.min(even(h * rw, rh));
        let height = h.min(even(w * rh, rw));
        if (width, height) == (w, h) {
            return None;
        }
        let offset = |span| (span as f32 * self.crop_position.clamp(0., 1.) / 2.).round() as i32 * 2;
        Some(PixelRect { x: offset(w - width), y: offset(h - height), width: width as i32, height: height as i32 })
    }

    pub fn cropped_size(&self, size: (u32, u32)) -> (u32, u32) {
        self.crop(size).map_or(size, |r| (r.width as u32, r.height as u32))
    }

    pub fn output_size(&self, size: (u32, u32)) -> (u32, u32) {
        let (w, h) = self.cropped_size(size);
        if self.max_height == 0 || self.max_height >= h {
            return (w, h);
        }
        let width = (w as f64 * self.max_height as f64 / h as f64 / 2.).round() as u32;
        (width.max(1) * 2, self.max_height)
    }

    // Match the encoder's effective choices before deciding if a stream
    // can be reused. A limit above the source must never force a transcode.
    pub fn effective(mut self, source: &Source, format: Format) -> Self {
        if self.crop(source.size).is_none() {
            self.aspect = Aspect::Original;
            self.crop_position = 0.5;
        }
        if self.max_height >= self.cropped_size(source.size).1 {
            self.max_height = 0;
        }
        if format == Format::Mp4 {
            self.gif_fps = Self::new(source.duration).gif_fps;
            if self.mp4_fps >= source.fps {
                self.mp4_fps = 0;
            }
        } else {
            self.mp4_fps = 0;
            self.volume = 100;
        }
        self
    }

    fn filter(&self, size: (u32, u32)) -> String {
        let mut filters = Vec::new();
        if let Some(PixelRect { x, y, width, height }) = self.crop(size) {
            filters.push(format!("crop={width}:{height}:{x}:{y}"));
        }
        let (w, h) = self.output_size(size);
        if h < self.cropped_size(size).1 {
            filters.push(format!("scale={w}:{h}:flags=lanczos,setsar=1"));
        }
        if filters.is_empty() { "null".to_owned() } else { filters.join(",") }
    }
}

fn audio_edit(cmd: &mut Command, volume: u32) {
    if volume == 0 {
        cmd.arg("-an");
    } else {
        if volume != 100 {
            cmd.args(["-af", &format!("volume={:.2}", volume as f32 / 100.)]);
        }
        aac(cmd);
    }
}

/// Per-frame palettes keep memory bounded even for a long recording. A
/// single global palette with split/palettegen buffers every decoded frame.
fn export(source: &Source, edit: Edit, format: Format, path: &Path) -> Result<()> {
    ensure!(edit.start >= 0. && edit.end > edit.start, "Select a non-empty time range");
    let mut cmd = ffmpeg()?;
    cmd.args(["-ss", &format!("{:.6}", edit.start), "-threads:v", "2", "-i"])
        .arg(&source.path)
        .args(["-t", &format!("{:.6}", edit.end - edit.start)]);
    let mut filter = edit.filter(source.size);
    match format {
        Format::Gif => {
            let colors = match edit.quality {
                Quality::Compact => 64,
                Quality::Balanced => 128,
                Quality::Full => 256,
            };
            let fps = edit.gif_fps.min(source.fps);
            let graph = format!(
                "{filter},fps={fps}:round=up,split[a][b];[a]palettegen=stats_mode=single:max_colors={colors}:reserve_transparent=0[p];[b][p]paletteuse=new=1:dither=bayer"
            );
            cmd.args(["-an", "-filter_complex_threads", "1", "-filter_complex", &graph, "-loop", "0", "-f", "gif"]);
        }
        Format::Mp4 => {
            let mut fps = source.fps;
            if edit.mp4_fps > 0 && edit.mp4_fps < fps {
                fps = edit.mp4_fps;
                filter.push_str(&format!(",fps={fps}:round=up"));
            }
            cmd.args(["-vf", &filter]);
            h264(&mut cmd, edit.quality, fps, edit.max_height);
            audio_edit(&mut cmd, edit.volume);
            cmd.args(["-f", "mp4"]);
        }
    }
    Process::spawn(cmd.arg(path))?.finish()
}

/// Stage edits separately and only replace a file explicitly named in the save dialog.
fn check_destination(source: &Path, selected: &Path, format: Format) -> Result<PathBuf> {
    // Some native dialogs leave the initial MP4 extension on a GIF choice.
    // Never replace a different path than the one confirmed in the dialog.
    let destination = match Format::from_path(selected) {
        Some(ext) if ext != format => selected.with_extension(format.extension()),
        _ => with_extension(selected.to_owned(), format)?,
    };
    if destination.try_exists()? {
        ensure!(
            destination.canonicalize()? != source.canonicalize()?,
            "Choose a different name to keep the original recording"
        );
        ensure!(destination == selected, "That file already exists. Select it explicitly or choose a different name");
    }
    Ok(destination)
}

fn stage_copy(source: &Source, edit: Edit, format: Format, stage: &Scratch) -> Result<tempfile::TempPath> {
    let tmp = stage.export_file()?.into_temp_path();
    let edit = edit.effective(source, format);
    let original = Edit::new(source.duration);
    let same_format = Format::from_path(&source.path) == Some(format);
    if same_format && edit == original {
        std::fs::copy(&source.path, &tmp)?;
    } else if same_format && format == Format::Mp4 && edit == (Edit { volume: edit.volume, ..original }) {
        // Changing only the volume can preserve the H.264 stream byte for byte.
        let mut cmd = ffmpeg()?;
        cmd.arg("-i").arg(&source.path).args(["-c:v", "copy", "-movflags", "+faststart", "-f", "mp4"]);
        audio_edit(&mut cmd, edit.volume);
        Process::spawn(cmd.arg(&tmp))?.finish()?;
    } else {
        export(source, edit, format, &tmp)?;
    }
    Ok(tmp)
}

pub fn render_mp4(source: &Source, edit: Edit, stage: &Scratch) -> Result<PathBuf> {
    let file = stage_copy(source, edit, Format::Mp4, stage)?;
    Ok(stage.finish_take(&file)?)
}

fn publish_copy(tmp: tempfile::TempPath, selected: &Path, destination: &Path) -> Result<()> {
    if destination == selected {
        tmp.persist(destination)?;
    } else {
        tmp.persist_noclobber(destination)?;
    }
    Ok(())
}

pub fn save_copy(source: &Source, edit: Edit, format: Format, selected: &Path) -> Result<PathBuf> {
    let destination = check_destination(&source.path, selected, format)?;
    let parent = destination.parent().context("Missing destination folder")?;
    let stage = Scratch::new(parent)?;
    let tmp = stage_copy(source, edit, format, &stage)?;
    publish_copy(tmp, selected, &destination)?;
    Ok(destination)
}

/// Decode the original frame once per seek. Changing the crop only moves
/// the overlay, so the image stays still and dragging never starts FFmpeg.
pub fn preview(source: &Source, time: f64) -> Result<(u32, u32, Vec<u8>)> {
    preview_crop(source, time, None)
}

pub fn preview_crop(source: &Source, time: f64, crop: Option<PixelRect>) -> Result<(u32, u32, Vec<u8>)> {
    let (w, h) = crop.map_or(source.size, |r| (r.width as u32, r.height as u32));
    let scale = (960. / w as f64).min(540. / h as f64).min(1.);
    let scaled = |n| (n as f64 * scale).round().max(1.) as u32;
    let (width, height) = (scaled(w), scaled(h));
    let scale = format!("scale={width}:{height}");
    let filter = match crop {
        Some(r) => format!("crop={}:{}:{}:{},{scale}", r.width, r.height, r.x, r.y),
        None => scale,
    };
    let pixels = decode_frame(&source.path, time, &filter, (width * height * 4) as usize)?;
    Ok((width, height, pixels))
}

pub fn thumbnail(source: &Path, time: f64) -> Result<Vec<u8>> {
    decode_frame(source, time, "scale=128:80:force_original_aspect_ratio=increase,crop=128:80", 128 * 80 * 4)
}

fn decode_frame(source: &Path, time: f64, filter: &str, bytes: usize) -> Result<Vec<u8>> {
    let output = ffmpeg()?
        .args(["-ss", &format!("{time:.6}"), "-threads:v", "2", "-i"])
        .arg(source)
        .args(["-frames:v", "1", "-vf", filter, "-pix_fmt", "bgra", "-threads:v", "1", "-f", "rawvideo", "pipe:1"])
        .output()?;
    ensure!(output.status.success() && output.stdout.len() == bytes, "Could not decode preview");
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
    fn hardware_and_software_paths_share_the_exact_capture_bounds() {
        let args = |codec: LiveEncoder, size| {
            let mut command = Command::new("ffmpeg");
            codec.configure(&mut command, 60, size, "pipe:0");
            command.get_args().map(|v| v.to_string_lossy()).collect::<Vec<_>>().join(" ")
        };
        let software = args(LiveEncoder::X264, (303, 205));
        let hardware = args(LiveEncoder::VideoToolbox, (303, 205));
        assert_eq!(hardware.split(" -c:v").next(), software.split(" -c:v").next());
        assert!(hardware.contains("-s 303x205 -framerate 60 -i pipe:0 -vf pad=304:206"));
        assert!(hardware.contains("-c:v h264_videotoolbox -allow_sw 0"));
        assert!(software.contains("-c:v libx264"));
        assert!(!args(LiveEncoder::VideoToolbox, (304, 206)).contains("pad="));
    }

    #[test]
    fn ffmpeg_can_be_installed_between_checks_and_an_override_never_falls_back() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let binary = folder.path().join("ffmpeg");
        let lookup = |custom| find_ffmpeg(custom, [folder.path().to_owned()], "ffmpeg");
        assert!(lookup(None).is_none());
        std::fs::write(&binary, b"test")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert!(lookup(None).is_none());
            std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755))?;
        }
        assert_eq!(lookup(None).as_ref(), Some(&binary));
        assert_eq!(find_ffmpeg(Some(binary), [], "ffmpeg"), lookup(None));
        assert!(lookup(Some(folder.path().to_owned())).is_none());
        assert!(lookup(Some(folder.path().join("missing"))).is_none());
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn live_windows_registry_path_finds_ffmpeg_without_process_path() {
        // Simulate a tray process that started with an empty/stale PATH before FFmpeg was installed.
        let found = find_ffmpeg(None, bluesnap_platform::live_path_dirs(), "ffmpeg.exe");
        if let Some(path) = found {
            assert!(path.is_file());
        }
    }

    #[test]
    fn full_quality_is_the_default_for_every_clip() {
        let edit = Edit::new(1.);
        assert!(edit.quality == Quality::Full);
        assert_eq!((edit.max_height, edit.mp4_fps), (0, 0));
        assert_eq!(edit.filter((1920, 1080)), "null");
    }

    #[test]
    fn crop_uses_the_largest_visible_region_and_allows_repositioning() {
        let mut edit = Edit::new(1.);
        let wide = (1920, 1080);
        let tall = (1080, 1920);
        assert_eq!(edit.crop(wide), None);
        edit.aspect = Aspect::Wide;
        assert_eq!(edit.crop(wide), None);
        edit.aspect = Aspect::Square;
        assert_eq!(edit.filter(wide), "crop=1080:1080:420:0");
        assert_eq!(edit.filter(tall), "crop=1080:1080:0:420");
        edit.crop_position = 0.;
        assert_eq!(edit.filter(tall), "crop=1080:1080:0:0");
        edit.crop_position = 1.;
        assert_eq!(edit.filter(tall), "crop=1080:1080:0:840");
        assert_eq!(edit.filter(wide), "crop=1080:1080:840:0");
        edit.aspect = Aspect::Portrait;
        assert_eq!(edit.filter(wide), "crop=608:1080:1312:0");
        edit.aspect = Aspect::Wide;
        assert_eq!(edit.filter(tall), "crop=1080:608:0:1312");
        edit.max_height = 720;
        assert_eq!(edit.filter(tall), "crop=1080:608:0:1312");
        assert_eq!(edit.output_size(tall), (1080, 608));
        assert_eq!(edit.output_size(wide), (1280, 720));
    }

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
        let source = Source { path: original.clone(), duration: 1., fps: 60, size: (1920, 1080) };
        // Adjusting GIF options must not cause an MP4 encode.
        let edit = Edit { gif_fps: 5, aspect: Aspect::Wide, ..Edit::new(1.) };
        let save = |path: &Path| save_copy(&source, edit, Format::Mp4, path);
        assert!(save(&original).is_err());
        let saved = save(&copy)?;
        assert_eq!(std::fs::read(&saved)?, b"clip");
        std::fs::write(&saved, b"existing")?;
        assert!(save(&copy).is_err());
        assert_eq!(std::fs::read(saved)?, b"existing");
        Ok(())
    }

    #[test]
    fn changing_the_dialog_filter_cannot_replace_an_unconfirmed_file() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let source = folder.path().join("original.mp4");
        let selected = folder.path().join("animation.mp4");
        let gif = folder.path().join("animation.gif");
        std::fs::write(&source, b"source")?;
        assert_eq!(check_destination(&source, &selected, Format::Gif)?, gif);
        std::fs::write(&gif, b"existing")?;
        assert!(check_destination(&source, &selected, Format::Gif).is_err());
        assert_eq!(check_destination(&source, &gif, Format::Gif)?, gif);
        assert_eq!(std::fs::read(&gif)?, b"existing");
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
                    "stream=codec_name,width,height,duration,channels,pix_fmt,r_frame_rate",
                    "-of",
                    "json",
                ])
                .arg(file)
                .output()
                .unwrap();
            assert!(output.status.success());
            serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap()["streams"].clone()
        };
        #[cfg(unix)]
        assert!(LiveEncoder::X264.probe(60, (303, 205)));
        #[cfg(target_os = "linux")]
        assert!(!LiveEncoder::VideoToolbox.probe(60, (303, 205)));
        let native = path("native.mp4");
        let mut source = encoder(super::super::CAPTURE_FPS, (1920, 1200), &native)?;
        let frame = vec![64u8; 1920 * 1200 * 4];
        for _ in 0..3 {
            source.write(&frame)?;
        }
        source.finish()?;
        let streams = probe(&native);
        assert_eq!(streams[0]["width"], 1920);
        assert_eq!(streams[0]["height"], 1200);
        assert_eq!(streams[0]["r_frame_rate"], "60/1");
        let src = path("odd size.mp4");
        let mut video = encoder(15, (121, 77), &src)?;
        for frame in 0..30 {
            let blue = if frame % 2 == 0 { 0 } else { 255 };
            // A green band marks the left edge. Only a right-aligned square
            // removes the whole band. The blue channel changes on every frame.
            let row = [[blue, 210, 120, 0].repeat(36), [blue, 40, 120, 0].repeat(85)].concat();
            video.write(&row.repeat(77))?;
        }
        video.finish()?;
        let streams = probe(&src);
        assert_eq!(streams[0]["codec_name"], "h264");
        assert_eq!(streams[0]["pix_fmt"], "yuv420p");
        assert_eq!(streams[0]["width"], 122);
        assert_eq!(streams[0]["height"], 78);
        let original = Edit::new(2.);
        let source = |path: &Path| Source { path: path.to_owned(), duration: 2., fps: 15, size: (122, 78) };
        assert_ne!(preview(&source(&src), 0.)?, preview(&source(&src), 1.)?);
        assert_ne!(thumbnail(&src, 0.)?, thumbnail(&src, 1.)?);

        // Put one source on each side so dropping either input is audible in the decoded mix.
        let tone = |rate: u32, channel: usize| -> Result<Track> {
            let path = path(&format!("tone-{rate}.pcm"));
            let mut audio = fs::File::create(&path)?;
            let samples = (0..rate * 2)
                .flat_map(|i| {
                    let mut frame = [0i16; 2];
                    let phase = i as f64 / rate as f64 * 440. * std::f64::consts::TAU;
                    frame[channel] = (phase.sin() * 6000.) as i16;
                    frame.into_iter().flat_map(i16::to_le_bytes)
                })
                .collect::<Vec<_>>();
            audio.write_all(&samples)?;
            Ok(Track { path, rate })
        };
        let mix = path("mixed.mp4");
        mux(&src, &[tone(48000, 0)?, tone(44100, 1)?], &mix)?;
        let streams = probe(&mix);
        assert_eq!(streams[1]["codec_name"], "aac");
        assert_eq!(streams[1]["channels"], 2);
        let duration = |v: &serde_json::Value| v["duration"].as_str().unwrap().parse::<f64>().unwrap();
        assert!((duration(&streams[1]) - 2.).abs() < 0.1, "{streams}");
        let timed = path("timed.mp4");
        retime(&src, 1.5, &timed)?;
        assert!((duration(&probe(&timed)[0]) - 3.).abs() < 0.1);
        let single = path("single.mp4");
        mux(&src, &[tone(48000, 0)?], &single)?;
        assert_eq!(probe(&single)[1]["channels"], 2);

        // Recording muted computer audio must not halve microphone volume.
        let silence = path("silence.pcm");
        fs::File::create(&silence)?.set_len(2 * 48000 * 4)?;
        let with_silence = path("mic and silent computer.mp4");
        mux(&src, &[tone(48000, 0)?, Track { path: silence, rate: 48000 }], &with_silence)?;
        let rms = |file: &Path| -> Result<[f64; 2]> {
            let output = ffmpeg()?.arg("-i").arg(file).args(["-vn", "-f", "s16le", "pipe:1"]).output()?;
            ensure!(output.status.success() && !output.stdout.is_empty());
            let frames = output.stdout.as_chunks::<4>().0;
            Ok([0, 2].map(|i| {
                let samples = frames.iter().map(|f| f64::from(i16::from_le_bytes([f[i], f[i + 1]])));
                (samples.map(|s| s * s).sum::<f64>() / frames.len() as f64).sqrt()
            }))
        };
        let [reference, quiet] = rms(&single)?;
        assert!(reference > 3500. && quiet < 100.);
        let [left, right] = rms(&mix)?;
        let [mic, muted] = rms(&with_silence)?;
        assert!(muted < 100.);
        for level in [left, right, mic] {
            assert!((0.95..=1.05).contains(&(level / reference)), "level {level}, expected {reference}");
        }

        let bitstream = |file: &Path| -> Result<Vec<u8>> {
            let output =
                ffmpeg()?.arg("-i").arg(file).args(["-c:v", "copy", "-an", "-f", "h264", "pipe:1"]).output()?;
            ensure!(output.status.success() && !output.stdout.is_empty());
            Ok(output.stdout)
        };
        let unedited = path("unedited.mp4");
        save_copy(&source(&single), original, Format::Mp4, &unedited)?;
        assert_eq!(fs::read(&single)?, fs::read(&unedited)?);
        let smaller = path("smaller.mp4");
        let reduced = Edit { max_height: 48, mp4_fps: 10, quality: Quality::Compact, ..original };
        save_copy(&source(&single), reduced, Format::Mp4, &smaller)?;
        let streams = probe(&smaller);
        assert_eq!(streams[0]["height"], 48);
        assert_eq!(streams[0]["width"], 76);
        assert_eq!(streams[0]["r_frame_rate"], "10/1");
        let small = path("keep-small.mp4");
        save_copy(&source(&single), Edit { max_height: 720, ..original }, Format::Mp4, &small)?;
        assert_eq!(probe(&small)[0]["height"], 78);
        assert_eq!(fs::read(&single)?, fs::read(&small)?);
        let compact = path("compact.mp4");
        save_copy(&source(&single), Edit { quality: Quality::Compact, ..original }, Format::Mp4, &compact)?;
        assert!(bitstream(&single)? != bitstream(&compact)?);
        for volume in [0, 50] {
            let output = path(&format!("volume-{volume}.mp4"));
            save_copy(&source(&single), Edit { volume, ..original }, Format::Mp4, &output)?;
            assert_eq!(probe(&output).as_array().unwrap().len(), if volume == 0 { 1 } else { 2 });
            if volume > 0 {
                assert_eq!(probe(&output)[1]["channels"], 2);
            }
            assert!(bitstream(&output)? == bitstream(&single)?);
        }

        let mut edit = Edit::new(1.5);
        edit.start = 0.5;
        edit.volume = 0;
        edit.aspect = Aspect::Square;
        edit.crop_position = 1.;
        let trimmed = path("trimmed.mp4");
        save_copy(&source(&mix), edit, Format::Mp4, &trimmed)?;
        let streams = probe(&trimmed);
        assert_eq!(streams.as_array().unwrap().len(), 1);
        assert_eq!(streams[0]["height"], 78);
        assert_eq!(streams[0]["width"], 78);
        assert!((duration(&streams[0]) - 1.).abs() < 0.1);

        // The player and clipboard must receive the same edited video as Save,
        // even after transferring a draft back to the corner preview.
        let input = path("draft.mp4");
        fs::copy(&mix, &input)?;
        let mut clip = super::super::save::Clip::new(
            source(&input),
            folder.path().into(),
            true,
            None,
            Scratch::new(folder.path())?,
        )?;
        clip.edit = edit;
        let mut draft = clip.transfer();
        let played = draft.prepare(false)?;
        assert_eq!(bitstream(&played)?, bitstream(&trimmed)?);
        assert_eq!(probe(&played).as_array().unwrap().len(), 1);
        let copied = draft.prepare(true)?;
        assert_eq!(draft.prepare(true)?, copied);
        assert_ne!(copied, draft.source.path);
        draft.discard();
        drop(draft);
        assert!(!played.exists());
        assert_eq!(bitstream(&copied)?, bitstream(&trimmed)?);

        let gif = path("loop.gif");
        assert_eq!(save_copy(&source(&mix), edit, Format::Gif, &gif)?, gif);
        let streams = probe(&gif);
        assert_eq!(streams[0]["codec_name"], "gif");
        assert!(fs::read(&gif)?.windows(11).any(|w| w == b"NETSCAPE2.0"));
        assert!((duration(&streams[0]) - 1.).abs() < 0.15);
        assert_eq!(streams[0]["width"], 78);
        assert_eq!(streams[0]["height"], 78);
        // Near the top left, padding would be black and a centered crop
        // would include the green band. Hard cuts must also stay sharp.
        for clip in [&trimmed, &gif] {
            let decoded = ffmpeg()?
                .arg("-i")
                .arg(clip)
                .args(["-vf", "crop=2:2:4:4", "-pix_fmt", "bgr24", "-f", "rawvideo", "pipe:1"])
                .output()?;
            ensure!(decoded.status.success());
            let (frames, remainder) = decoded.stdout.as_chunks::<12>();
            assert!(remainder.is_empty() && !frames.is_empty());
            for bgr in frames {
                assert!(bgr[1] < 85 && bgr[2] > 80, "Unexpected crop in {clip:?}: {bgr:?}");
            }
            let blue: Vec<_> = frames.iter().map(|frame| frame[0]).collect();
            assert!(blue.iter().any(|&v| v < 20));
            assert!(blue.iter().any(|&v| v > 235));
            assert!(blue.iter().all(|&v| !(20..=235).contains(&v)), "Blended frames in {clip:?}: {blue:?}");
        }
        let gif_source = Source { size: (78, 78), duration: 1., ..source(&gif) };
        assert_eq!(preview(&gif_source, 0.4)?.2.len(), 78 * 78 * 4);
        let second = path("trimmed.gif");
        export(&gif_source, Edit::new(0.45), Format::Gif, &second)?;
        assert!((duration(&probe(&second)[0]) - 0.45).abs() < 0.15);
        Ok(())
    }
}
