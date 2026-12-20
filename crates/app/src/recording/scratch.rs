//! Keep temporary tracks beside the destination so exports can be published
//! atomically. A small, locked file in local app data identifies each job,
//! even after the user changes save folders or the app terminates abruptly.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context as _, Result};

const PREFIX: &str = ".bluesnap-recording-";
const ID_LENGTH: usize = 20;
const TRACKS: &[&str] =
    &["raw.mp4", "camera.mp4", "video.mp4", "timed.mp4", "screen.mp4", "microphone.pcm", "system.pcm"];
const CLIP: &str = "clip.mp4";
const EXPORT: &str = "export.tmp";

fn registry() -> Result<PathBuf> {
    Ok(dirs::data_local_dir().context("No local app data folder")?.join("bluesnap").join("recording-jobs"))
}

pub(super) struct Scratch {
    dir: PathBuf,
    ticket: PathBuf,
    lock: Option<File>,
}

impl Scratch {
    pub fn new(folder: &Path) -> Result<Self> {
        Self::create(folder, &registry()?)
    }

    fn create(folder: &Path, registry: &Path) -> Result<Self> {
        fs::create_dir_all(registry)?;
        let mut ticket = tempfile::Builder::new().prefix(PREFIX).rand_bytes(ID_LENGTH).tempfile_in(registry)?;
        ticket.as_file().try_lock()?;
        let parent = fs::canonicalize(folder)?;
        // Write the ticket before creating any media. Incomplete tickets can
        // never point to other filenames or cause a scan of a user's folder.
        serde_json::to_writer(&mut ticket, &parent)?;
        ticket.write_all(b"\n")?;
        ticket.as_file().sync_all()?;
        let dir = std::path::absolute(folder)?.join(ticket.path().file_name().unwrap());
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            fs::DirBuilder::new().mode(0o700).create(&dir)?;
        }
        #[cfg(not(unix))]
        fs::create_dir(&dir)?;
        let (file, ticket) = ticket.keep()?;
        Ok(Self { dir, ticket, lock: Some(file) })
    }

    pub fn path(&self) -> &Path {
        &self.dir
    }

    pub fn finish_take(&self, source: &Path) -> io::Result<PathBuf> {
        let clip = self.dir.join(CLIP);
        fs::rename(source, &clip)?;
        // Release large PCM and intermediate tracks while the preview is open.
        for name in TRACKS {
            let _ = fs::remove_file(self.dir.join(name));
        }
        Ok(clip)
    }

    pub fn export_file(&self) -> io::Result<tempfile::NamedTempFile> {
        tempfile::Builder::new().prefix(EXPORT).rand_bytes(0).tempfile_in(&self.dir)
    }

    /// If publishing the only copy fails, leave the clip for manual recovery.
    pub fn preserve(mut self) {
        drop(self.lock.take());
        let _ = fs::remove_file(&self.ticket);
    }

    fn clean(&self) -> io::Result<()> {
        let info = match fs::symlink_metadata(&self.dir) {
            Ok(info) => info,
            Err(e) if e.kind() == io::ErrorKind::NotFound && self.dir.parent().is_some_and(Path::is_dir) => {
                return Ok(());
            }
            Err(e) => return Err(e),
        };
        // Never recurse, follow links, or remove unrecognized files.
        if !info.is_dir() || info.is_symlink() {
            return Err(io::Error::other("Recording workspace changed"));
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if info.file_attributes() & 0x400 != 0 {
                return Err(io::Error::other("Recording workspace is a reparse point"));
            }
        }
        for name in TRACKS.iter().copied().chain([CLIP, EXPORT]) {
            let _ = fs::remove_file(self.dir.join(name));
        }
        fs::remove_dir(&self.dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if self.lock.is_none() {
            return;
        }
        // Leave the ticket for a later retry if e.g. a player still holds
        // the clip open on Windows or a removable drive was disconnected.
        if self.clean().is_ok() {
            drop(self.lock.take());
            let _ = fs::remove_file(&self.ticket);
        }
    }
}

fn sweep(registry: &Path) {
    let Ok(entries) = fs::read_dir(registry) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(id) = name.to_str().and_then(|s| s.strip_prefix(PREFIX)) else { continue };
        if id.len() != ID_LENGTH
            || !id.bytes().all(|c| c.is_ascii_alphanumeric())
            || !entry.file_type().is_ok_and(|t| t.is_file())
        {
            continue;
        }
        let ticket = entry.path();
        let Ok(mut lock) = File::options().read(true).write(true).open(&ticket) else { continue };
        if lock.try_lock().is_err() {
            continue;
        }
        let mut contents = String::new();
        if Read::by_ref(&mut lock).take(256 * 1024).read_to_string(&mut contents).is_err() || !contents.ends_with('\n')
        {
            continue;
        }
        let Ok(parent) = serde_json::from_str::<PathBuf>(&contents) else { continue };
        if parent.is_absolute() {
            drop(Scratch { dir: parent.join(name), ticket, lock: Some(lock) });
        }
    }
}

pub(crate) fn start_cleanup(cx: &gpui::App) {
    let Ok(registry) = registry() else { return };
    let executor = cx.background_executor().clone();
    cx.background_executor()
        .spawn(async move {
            loop {
                sweep(&registry);
                executor.timer(Duration::from_secs(300)).await;
            }
        })
        .detach();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleanup_reclaims_interrupted_jobs_and_skips_active_and_unrelated_files() -> Result<()> {
        let root = tempfile::tempdir()?;
        let registry = root.path().join("jobs");
        let media = root.path().join("other folder");
        fs::create_dir(&media)?;
        let saved = media.join("Saved.mp4");
        fs::write(&saved, b"saved")?;
        let unrelated = media.join(".bluesnap-untracked.mp4");
        fs::write(&unrelated, b"unrelated")?;
        let mut job = Scratch::create(&media, &registry)?;
        let dir = job.dir.clone();
        let ticket = job.ticket.clone();
        for name in TRACKS.iter().copied().chain([CLIP, EXPORT]) {
            fs::write(dir.join(name), b"temporary")?;
        }
        sweep(&registry);
        assert!(dir.join(CLIP).exists() && ticket.exists());
        // An abrupt shutdown releases the OS lock without running cleanup.
        drop(job.lock.take());
        drop(job);
        sweep(&registry);
        assert!(!dir.exists() && !ticket.exists());
        assert_eq!(fs::read(&saved)?, b"saved");
        assert_eq!(fs::read(&unrelated)?, b"unrelated");
        Ok(())
    }

    #[test]
    fn pending_cleanup_retries_without_removing_unknown_files() -> Result<()> {
        let root = tempfile::tempdir()?;
        let registry = root.path().join("jobs");
        let job = Scratch::create(root.path(), &registry)?;
        let dir = job.dir.clone();
        let other = dir.join("unrelated.txt");
        fs::write(&other, b"preserve")?;
        drop(job);
        sweep(&registry);
        assert_eq!(fs::read(&other)?, b"preserve");
        fs::remove_file(other)?;
        sweep(&registry);
        assert!(!dir.exists());
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn locked_playback_is_retried_after_the_player_closes() -> Result<()> {
        use std::os::windows::fs::OpenOptionsExt;
        let root = tempfile::tempdir()?;
        let registry = root.path().join("jobs");
        let job = Scratch::create(root.path(), &registry)?;
        let clip = job.dir.join(CLIP);
        fs::write(&clip, b"clip")?;
        let player = File::options().read(true).share_mode(1).open(&clip)?;
        drop(job);
        sweep(&registry);
        assert!(clip.exists());
        drop(player);
        sweep(&registry);
        assert!(!clip.exists());
        Ok(())
    }
}
