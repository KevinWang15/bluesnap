//! Runtime-only GStreamer 1.x bridge. X11 desktops do not need GStreamer
//! installed. Only a single most-recent frame is queued, even while paused.
use std::ffi::{CString, c_char, c_void};
use std::ptr::null_mut;
use std::sync::OnceLock;

use crate::{Image, PixelRect};
use anyhow::{Context, Result, bail, ensure};

type Ptr = *mut c_void;
dlib::dlopen_external_library!(Gst,
    functions:
    fn gst_init_check(Ptr,Ptr,Ptr)->i32,
    fn gst_parse_launch(*const c_char,*mut Ptr)->Ptr,
    fn g_error_free(Ptr)->(),
    fn gst_object_unref(Ptr)->(),
    fn gst_bin_get_by_name(Ptr,*const c_char)->Ptr,
    fn gst_pipeline_use_clock(Ptr,Ptr)->(),
    fn gst_element_set_state(Ptr,i32)->i32,
    fn gst_element_get_bus(Ptr)->Ptr,
    fn gst_bus_pop_filtered(Ptr,u32)->Ptr,
    fn gst_message_unref(Ptr)->(),
    fn gst_app_sink_try_pull_sample(Ptr,u64)->Ptr,
    fn gst_sample_unref(Ptr)->(),
    fn gst_sample_get_caps(Ptr)->Ptr,
    fn gst_caps_get_structure(Ptr,u32)->Ptr,
    fn gst_structure_get_int(Ptr,*const c_char,*mut i32)->i32,
    fn gst_sample_get_buffer(Ptr)->Ptr,
    fn gst_buffer_get_size(Ptr)->usize,
    fn gst_buffer_extract(Ptr,usize,Ptr,usize)->usize,
);

const SETUP: &str = "Wayland capture needs GStreamer, its base plugins and the PipeWire plugin (gstreamer1.0-pipewire)";
const NULL: i32 = 1;
const PLAYING: i32 = 4;
const EOS_OR_ERROR: u32 = 3;

pub(super) fn init() -> Result<&'static Gst> {
    static GST: OnceLock<Option<Gst>> = OnceLock::new();
    // SAFETY: The library and its dependencies use the stable GStreamer 1
    // ABI. Never unload them while registered plugins can hold references.
    GST.get_or_init(|| unsafe {
        let api = Gst::open("libgstapp-1.0.so.0").ok()?;
        ((api.gst_init_check)(null_mut(), null_mut(), null_mut()) != 0).then_some(api)
    })
    .as_ref()
    .context(SETUP)
}

pub(super) struct Pipeline {
    api: &'static Gst,
    pipeline: Ptr,
    sink: Ptr,
    bus: Ptr,
    sample: Ptr,
    size: Option<(i32, i32)>,
}

// SAFETY: GStreamer pipelines and appsinks support cross-thread use. The
// caller serializes all access, including release of the current sample.
unsafe impl Send for Pipeline {}

impl Pipeline {
    pub(super) fn new(source: &str) -> Result<Self> {
        let api = init()?;
        let text = CString::new(format!(
            "{source} ! videoconvert ! video/x-raw,format=BGRx ! appsink name=frames max-buffers=1 drop=true sync=false enable-last-sample=false"
        ))?;
        // SAFETY: parse only an internally constructed pipeline. Own one
        // reference to each returned element, including on a partial parse.
        unsafe {
            let mut error = null_mut();
            let pipeline = (api.gst_parse_launch)(text.as_ptr(), &mut error);
            if !error.is_null() {
                (api.g_error_free)(error);
                if !pipeline.is_null() {
                    (api.gst_object_unref)(pipeline)
                }
                bail!(SETUP)
            }
            ensure!(!pipeline.is_null(), SETUP);
            let this = Self {
                api,
                pipeline,
                sink: (api.gst_bin_get_by_name)(pipeline, c"frames".as_ptr()),
                bus: (api.gst_element_get_bus)(pipeline),
                sample: null_mut(),
                size: None,
            };
            ensure!(!this.sink.is_null() && !this.bus.is_null(), SETUP);
            // BlueSnap samples the latest frame on its own monotonic clock.
            // Some PipeWire sources switch from zero to absolute uptime PTS
            // after the first frame. Disable source scheduling too, otherwise
            // GstBaseSrc may wait hours even with a non-syncing appsink.
            (api.gst_pipeline_use_clock)(pipeline, null_mut());
            ensure!((api.gst_element_set_state)(pipeline, PLAYING) != 0, "Could not start the shared screen");
            Ok(this)
        }
    }

    pub(super) fn frame(&mut self, rect: Option<PixelRect>) -> Result<Image> {
        let api = self.api;
        // SAFETY: appsink transfers a full sample reference. The borrowed
        // caps and buffer are only accessed while that reference is held.
        unsafe {
            let msg = (api.gst_bus_pop_filtered)(self.bus, EOS_OR_ERROR);
            if !msg.is_null() {
                (api.gst_message_unref)(msg);
                bail!("Screen sharing ended")
            }
            let timeout = if self.sample.is_null() { 8_000_000_000 } else { 0 };
            let next = (api.gst_app_sink_try_pull_sample)(self.sink, timeout);
            if !next.is_null() {
                if !self.sample.is_null() {
                    (api.gst_sample_unref)(self.sample)
                }
                self.sample = next;
            }
            ensure!(!self.sample.is_null(), "No frames from PipeWire. Check your desktop screen-sharing service.");
            let caps = (api.gst_sample_get_caps)(self.sample);
            let buffer = (api.gst_sample_get_buffer)(self.sample);
            ensure!(!caps.is_null() && !buffer.is_null(), "No video data");
            let fields = (api.gst_caps_get_structure)(caps, 0);
            let (mut w, mut h) = (0, 0);
            ensure!(
                !fields.is_null()
                    && (api.gst_structure_get_int)(fields, c"width".as_ptr(), &mut w) != 0
                    && (api.gst_structure_get_int)(fields, c"height".as_ptr(), &mut h) != 0
                    && w > 0
                    && h > 0,
                "Missing video dimensions"
            );
            ensure!(*self.size.get_or_insert((w, h)) == (w, h), "The shared screen changed size");
            let r = rect.unwrap_or(PixelRect { x: 0, y: 0, width: w, height: h });
            ensure!(
                r.x >= 0 && r.y >= 0 && r.width > 0 && r.height > 0 && r.x <= w - r.width && r.y <= h - r.height,
                "Selection outside shared screen"
            );
            let stride = w as usize * 4;
            ensure!((api.gst_buffer_get_size)(buffer) == stride * h as usize, "Unsupported PipeWire frame layout");
            let row = r.width as usize * 4;
            let mut pixels = vec![0u8; row * r.height as usize];
            let start = r.y as usize * stride + r.x as usize * 4;
            let chunk = if w == r.width { pixels.len() } else { row };
            for (i, dst) in pixels.chunks_exact_mut(chunk).enumerate() {
                ensure!(
                    (api.gst_buffer_extract)(buffer, start + i * stride, dst.as_mut_ptr().cast(), dst.len())
                        == dst.len(),
                    "Incomplete PipeWire frame"
                );
            }
            Ok(Image { width: r.width as u32, height: r.height as u32, bgrx: pixels })
        }
    }
}

impl Drop for Pipeline {
    fn drop(&mut self) {
        // SAFETY: All non-null handles below hold their own reference.
        unsafe {
            let api = self.api;
            if !self.sample.is_null() {
                (api.gst_sample_unref)(self.sample)
            }
            (api.gst_element_set_state)(self.pipeline, NULL);
            for p in [self.sink, self.bus, self.pipeline] {
                if !p.is_null() {
                    (api.gst_object_unref)(p)
                }
            }
        }
    }
}

#[test]
#[ignore = "needs GStreamer with the videotestsrc plugin"]
fn crops_stream_at_native_resolution() -> Result<()> {
    let mut pipeline = Pipeline::new(
        "videotestsrc pattern=red is-live=true timestamp-offset=3600000000000 ! video/x-raw,width=320,height=240",
    )?;
    assert_eq!(pipeline.frame(None)?.width, 320);
    let image = pipeline.frame(Some(PixelRect { x: 5, y: 21, width: 91, height: 17 }))?;
    assert_eq!(image.bgrx.len(), 91 * 17 * 4);
    assert!(image.bgrx.as_chunks::<4>().0.iter().all(|p| p[0] < 6 && p[1] < 6 && p[2] > 245));
    Ok(())
}
