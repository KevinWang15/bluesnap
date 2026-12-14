//! Pick a video capture node, skipping metadata, output and codec devices.
//! QUERYCAP does not start streaming. Only invoked after Record with camera on.
use std::fs::{self, File};

use anyhow::{Result, bail};
use rustix::ioctl::{Getter, ioctl, opcode};

#[repr(C)]
struct Capability {
    driver: [u8; 16],
    card: [u8; 32],
    bus_info: [u8; 32],
    version: u32,
    capabilities: u32,
    device_caps: u32,
    reserved: [u32; 3],
}

fn video_capture(capabilities: u32, device_caps: u32) -> bool {
    const DEVICE_CAPS: u32 = 0x80000000;
    const VIDEO_CAPTURE: u32 = 1;
    // A single camera can expose a second /dev/videoN for metadata.
    // The device-wide flags alone would incorrectly select both nodes.
    let caps = if capabilities & DEVICE_CAPS != 0 { device_caps } else { capabilities };
    caps & VIDEO_CAPTURE != 0
}

pub fn camera_device() -> Result<String> {
    let mut indices: Vec<u32> = fs::read_dir("/dev")?
        .filter_map(|entry| entry.ok()?.file_name().to_str()?.strip_prefix("video")?.parse().ok())
        .collect();
    indices.sort_unstable();
    let mut denied = false;
    for number in indices {
        let path = format!("/dev/video{number}");
        let file = match File::open(&path) {
            Ok(file) => file,
            Err(e) => {
                denied |= e.kind() == std::io::ErrorKind::PermissionDenied;
                continue;
            }
        };
        type Query = Getter<{ opcode::read::<Capability>(b'V', 0) }, Capability>;
        // SAFETY: VIDIOC_QUERYCAP is _IOR('V', 0, struct v4l2_capability)
        // in linux/videodev2.h. Capability has that fixed, pointer-free ABI.
        let Ok(info) = (unsafe { ioctl(&file, Query::new()) }) else { continue };
        if video_capture(info.capabilities, info.device_caps) {
            return Ok(path);
        }
    }
    if denied {
        bail!("Cannot open the camera. Check your access to /dev/video devices.")
    }
    bail!("No V4L2 camera found. Connect a camera and try again.")
}

#[test]
fn selects_capture_nodes_on_modern_and_legacy_drivers() {
    assert_eq!(std::mem::size_of::<Capability>(), 104);
    assert!(video_capture(1, 0));
    assert!(video_capture(0x8000_0001, 1));
    assert!(!video_capture(0x8080_0001, 0x0080_0000));
    assert!(!video_capture(2, 0));
}
