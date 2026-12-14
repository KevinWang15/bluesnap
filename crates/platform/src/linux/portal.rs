//! The compositor selects and authorizes one source. Its remote fd stays
//! private to this process. No restore tokens, ambient PipeWire access or
//! fallback to XWayland's incomplete view of the desktop.
mod gst;

use anyhow::{Context, Result, ensure};
use ashpd::desktop::{
    Session,
    screencast::{CursorMode, Screencast, SelectSourcesOptions, SourceType},
};
use futures_lite::future::block_on;
use std::os::fd::{AsRawFd, OwnedFd};
use std::sync::Mutex;

use crate::{DisplayInfo, Image, NativeRect, PixelRect};

struct Grant(Session<Screencast>);

impl Drop for Grant {
    fn drop(&mut self) {
        let _ = block_on(self.0.close());
    }
}

pub(crate) struct Stream {
    pipeline: Mutex<gst::Pipeline>,
    _remote: OwnedFd,
    _grant: Grant,
}

pub(super) fn open() -> Result<(Stream, Image, DisplayInfo)> {
    gst::init()?;
    let proxy = block_on(Screencast::new())
        .context("Wayland capture needs xdg-desktop-portal and a ScreenCast backend for your desktop")?;
    let grant = Grant(block_on(proxy.create_session(Default::default()))?);
    let mut options =
        SelectSourcesOptions::default().set_multiple(false).set_sources(SourceType::Monitor | SourceType::Window);
    if block_on(proxy.available_cursor_modes()).is_ok_and(|m| m.contains(CursorMode::Embedded)) {
        options = options.set_cursor_mode(CursorMode::Embedded)
    }
    block_on(proxy.select_sources(&grant.0, options))?.response()?;
    let selection = block_on(proxy.start(&grant.0, None, Default::default()))?.response()?;
    let source = selection.streams().first().context("No screen selected")?;
    let remote = block_on(proxy.open_pipe_wire_remote(&grant.0, Default::default()))?;
    let mut pipeline =
        gst::Pipeline::new(&format!("pipewiresrc fd={} path={}", remote.as_raw_fd(), source.pipe_wire_node_id()))?;
    let image = pipeline.frame(None)?;
    let (x, y) = source.position().unwrap_or_default();
    let bounds = NativeRect { x: x.into(), y: y.into(), width: image.width.into(), height: image.height.into() };
    Ok((
        Stream { pipeline: Mutex::new(pipeline), _remote: remote, _grant: grant },
        image,
        DisplayInfo::new(0, bounds, 1.),
    ))
}

impl Stream {
    pub(super) fn read(&self, r: PixelRect) -> Result<Image> {
        ensure!(r.x >= 0 && r.y >= 0 && r.width > 0 && r.height > 0, "Empty capture region");
        self.pipeline.lock().unwrap().frame(Some(r))
    }
}
