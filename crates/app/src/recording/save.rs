//! The preview and editor transfer ownership of one clip, including its
//! temporary files. Only a successful save or explicit discard releases it.
use std::fs::{self, File};
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use bluesnap_platform::{Platform, WindowRef, recording::Format};
use gpui::{App, AsyncApp};

use super::media::{self, Edit, Source};
use super::scratch::Scratch;
use crate::clipboard::EditorClipboard;

struct Draft {
    name: String,
    work: Scratch,
    saved: bool,
}

pub(super) struct Clip {
    pub source: Source,
    pub folder: PathBuf,
    pub audio: bool,
    pub warning: Option<String>,
    draft: Option<Box<Draft>>,
}

impl Clip {
    pub fn new(
        mut source: Source,
        folder: PathBuf,
        audio: bool,
        warning: Option<String>,
        work: Scratch,
    ) -> Result<Self> {
        source.path = work.finish_take(&source.path)?;
        let name = chrono::Local::now().format("Recording %Y-%m-%d %H-%M-%S").to_string();
        let draft = Draft { name, work, saved: false };
        Ok(Self { source, folder, audio, warning, draft: Some(Box::new(draft)) })
    }

    pub fn original(&self) -> Edit {
        Edit::new(self.source.duration)
    }

    pub fn name(&self) -> Option<&str> {
        self.draft.as_ref().map(|d| d.name.as_str())
    }

    pub fn unsaved(&self) -> bool {
        self.draft.as_ref().is_some_and(|d| !d.saved)
    }

    /// Keep the UI readable while the next window or save task owns the file.
    pub fn transfer(&mut self) -> Self {
        Self {
            source: self.source.clone(),
            folder: self.folder.clone(),
            audio: self.audio,
            warning: self.warning.clone(),
            draft: self.draft.take(),
        }
    }

    pub fn discard(&mut self) {
        self.draft = None;
    }

    /// Clipboard references must outlive the window.
    pub fn copy_original(&mut self, cx: &mut App) -> impl Future<Output = Result<()>> + use<> {
        self.keep_original();
        cx.default_global::<EditorClipboard>().copy_file(self.source.path.clone())
    }

    pub fn keep_original(&mut self) {
        let Some(draft) = self.draft.take() else { return };
        match publish(&self.source.path, &self.folder, &draft.name) {
            Ok(path) => self.source.path = path,
            Err(e) => {
                log::error!("Could not name recording. {e:#}");
                draft.work.preserve();
                self.warning = Some("Could not rename the recording. Use Show in folder to locate it.".into());
            }
        }
    }

    /// The editor keeps the original for additional exports. The corner
    /// preview switches to the file the user just saved.
    pub fn show_saved(&mut self, path: PathBuf, edit: Edit) {
        if Format::from_path(&path) == Some(Format::Gif) {
            self.audio = false;
            self.source.fps = edit.gif_fps.min(self.source.fps);
        }
        if let Some(folder) = path.parent() {
            self.folder = folder.to_owned();
        }
        self.source.path = path;
        self.draft = None;
    }

    pub async fn save_as(
        &mut self,
        edit: Edit,
        owner: Option<WindowRef>,
        cx: &mut AsyncApp,
    ) -> Result<Option<PathBuf>> {
        let folder = &self.folder;
        let stem = self.name().map(str::to_owned).unwrap_or_else(|| {
            let stem = self.source.path.file_stem().unwrap_or_default().to_string_lossy();
            format!("{stem} - edited")
        });
        // Native modal loops re-enter GPUI. Open the dialog outside an App borrow.
        let choice = match bluesnap_platform::native().save_recording_dialog(owner, folder, &stem)? {
            Some(choice) => choice,
            None => {
                let name = format!("{stem}.mp4");
                let picker = cx.update(|cx| cx.prompt_for_new_path(folder, Some(&name)));
                picker.await.context("Save dialog closed")??.map(|path| {
                    let format = Format::from_path(&path).unwrap_or(Format::Mp4);
                    (path, format)
                })
            }
        };
        let Some((path, format)) = choice else { return Ok(None) };
        let source = self.source.clone();
        let saved =
            cx.background_executor().spawn(async move { media::save_copy(&source, edit, format, &path) }).await?;
        self.mark_saved();
        Ok(Some(saved))
    }

    fn mark_saved(&mut self) {
        if let Some(draft) = &mut self.draft {
            draft.saved = true;
        }
    }
}

impl Drop for Clip {
    fn drop(&mut self) {
        // A new capture can dismiss the preview before the user chooses Save.
        if self.unsaved() {
            self.keep_original();
        }
    }
}

/// Preserve an unsaved MP4 without replacing an existing file.
fn publish(path: &Path, dir: &Path, name: &str) -> Result<PathBuf> {
    for n in 0..1000 {
        let suffix = if n == 0 { String::new() } else { format!(" ({n})") };
        let dest = dir.join(format!("{name}{suffix}.mp4"));
        match publish_one(path, &dest) {
            Ok(()) => return Ok(dest),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.into()),
        }
    }
    anyhow::bail!("Could not choose a unique recording name")
}

/// A hard link publishes a completed file without copying it. Fall back to
/// exclusive creation on filesystems without hard links.
fn publish_one(path: &Path, dest: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }
    match fs::hard_link(path, dest) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Err(e),
        Err(_) => {
            let temp = Scratch::new(dest.parent().unwrap()).map_err(std::io::Error::other)?;
            let mut file = temp.export_file()?;
            std::io::copy(&mut File::open(path)?, &mut file)?;
            file.persist_noclobber(dest).map(|_| ()).map_err(|e| e.error)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn publication_never_replaces_a_previous_take() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("source");
        fs::write(&src, "movie").unwrap();
        fs::write(dir.path().join("clip.mp4"), "old").unwrap();
        let path = publish(&src, dir.path(), "clip").unwrap();
        assert_eq!(path, dir.path().join("clip (1).mp4"));
        assert_eq!(fs::read_to_string(dir.path().join("clip.mp4")).unwrap(), "old");
    }

    fn draft(dir: &Path, name: &str, path: PathBuf) -> Result<Clip> {
        let source = Source { path, duration: 1., fps: 60, size: (1920, 1080) };
        let mut clip = Clip::new(source, dir.to_owned(), false, None, Scratch::new(dir)?)?;
        clip.draft.as_mut().unwrap().name = name.to_owned();
        Ok(clip)
    }

    #[test]
    fn dismissing_a_preview_defaults_to_mp4_without_overwrite() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let source = dir.path().join("pending.mp4");
        fs::write(&source, "video")?;
        fs::write(dir.path().join("clip.mp4"), "previous")?;
        drop(draft(dir.path(), "clip", source)?);
        assert_eq!(fs::read(dir.path().join("clip (1).mp4"))?, b"video");
        assert_eq!(fs::read(dir.path().join("clip.mp4"))?, b"previous");
        assert_eq!(fs::read_dir(dir.path())?.count(), 2);
        Ok(())
    }

    #[test]
    fn failed_save_keeps_the_draft_for_retry_and_discard_removes_it() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let src = dir.path().join("pending.mp4");
        fs::write(&src, b"clip")?;
        let mut clip = draft(dir.path(), "take", src)?;
        let result = media::save_copy(&clip.source, clip.original(), Format::Mp4, &dir.path().join("bad.png"));
        assert!(result.is_err() && clip.unsaved());
        assert_eq!(fs::read(&clip.source.path)?, b"clip");
        clip.discard();
        assert_eq!(fs::read_dir(dir.path())?.count(), 0);
        Ok(())
    }

    #[test]
    fn saving_to_a_custom_path_does_not_leave_an_extra_mp4() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let src = dir.path().join("pending.mp4");
        fs::write(&src, b"video")?;
        let mut clip = draft(dir.path(), "default", src)?;
        let path = dir.path().join("my clip.mp4");
        media::save_copy(&clip.source, clip.original(), Format::Mp4, &path)?;
        clip.mark_saved();
        assert!(clip.source.path.exists());
        drop(clip);
        assert_eq!(fs::read(&path)?, b"video");
        assert_eq!(fs::read_dir(dir.path())?.count(), 1);
        Ok(())
    }

    #[test]
    fn transferring_between_preview_and_editor_preserves_one_temporary_file() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let src = dir.path().join("pending.mp4");
        fs::write(&src, b"clip")?;
        let mut preview = draft(dir.path(), "take", src)?;
        let path = preview.source.path.clone();
        let mut editor = preview.transfer();
        drop(preview);
        assert_eq!(fs::read(&path)?, b"clip");
        let mut preview = editor.transfer();
        drop(editor);
        assert!(preview.unsaved());
        assert_eq!(preview.source.path, path);
        assert_eq!(fs::read_dir(dir.path())?.count(), 1);
        preview.keep_original();
        assert_eq!(preview.source.path, dir.path().join("take.mp4"));
        assert!(!path.exists());
        drop(preview);
        assert_eq!(fs::read_dir(dir.path())?.count(), 1);
        Ok(())
    }

    #[test]
    fn preview_of_saved_gif_uses_its_own_timing_and_releases_the_mp4() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let src = dir.path().join("pending.mp4");
        fs::write(&src, b"clip")?;
        let mut clip = draft(dir.path(), "take", src)?;
        clip.audio = true;
        let gif = dir.path().join("loop.gif");
        fs::write(&gif, b"gif")?;
        clip.show_saved(gif.clone(), clip.original());
        assert!(!clip.audio && !clip.unsaved());
        assert_eq!(clip.source.fps, 15);
        assert_eq!(clip.source.path, gif);
        assert_eq!(fs::read_dir(dir.path())?.count(), 1);
        Ok(())
    }
}
