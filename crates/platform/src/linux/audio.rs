//! PulseAudio and PipeWire's Pulse server both expose the output monitor
//! separately from the default input. Never fall back to the other source.
use std::io::{ErrorKind, Read};
use std::process::{Child, Command, Stdio};

use crate::recording::Audio;
use anyhow::{Context, Result, bail, ensure};

const INSTALL: &str = "Install pulseaudio-utils and start PulseAudio or pipewire-pulse";

fn microphone(name: &str) -> Result<&str> {
    let name = name.trim();
    ensure!(
        !name.is_empty() && !name.ends_with(".monitor") && !name.starts_with('@'),
        "No microphone selected. Choose an input in Sound settings."
    );
    Ok(name)
}

pub(super) fn open(system: bool) -> Result<Box<dyn Audio>> {
    let source = if system {
        "@DEFAULT_MONITOR@".to_owned()
    } else {
        // With no microphone, Pulse can make an output monitor the default
        // source. Resolve and pin the input before opening the stream.
        let result = Command::new("pactl").arg("get-default-source").output().context(INSTALL)?;
        ensure!(result.status.success(), "Cannot find the default input. {INSTALL}");
        microphone(std::str::from_utf8(&result.stdout)?)?.to_owned()
    };
    let child = Command::new("parec")
        .args([
            "--client-name=BlueSnap",
            "--raw",
            "--format=s16le",
            "--rate=48000",
            "--channels=2",
            "--latency-msec=40",
            "--process-time-msec=10",
            "--device",
            &source,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .context(INSTALL)?;
    let stream = Stream { child, bytes: [0; 8192], pending: 0 };
    rustix::io::ioctl_fionbio(stream.child.stdout.as_ref().unwrap(), true)?;
    Ok(Box::new(stream))
}

struct Stream {
    child: Child,
    bytes: [u8; 8192],
    pending: usize,
}

impl Audio for Stream {
    fn sample_rate(&self) -> u32 {
        48000
    }

    fn drain(&mut self, samples: &mut Vec<i16>) -> Result<()> {
        let pipe = self.child.stdout.as_mut().unwrap();
        loop {
            match pipe.read(&mut self.bytes[self.pending..]) {
                Ok(0) => bail!("Audio stream closed. Check your sound device and PulseAudio connection."),
                Ok(n) => {
                    let end = self.pending + n;
                    let whole = end / 4 * 4;
                    samples.extend(self.bytes[..whole].as_chunks::<2>().0.iter().copied().map(i16::from_le_bytes));
                    self.bytes.copy_within(whole..end, 0);
                    self.pending = end - whole;
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => return Ok(()),
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) => return Err(e.into()),
            }
        }
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn microphone_never_falls_back_to_output_audio() {
    assert_eq!(microphone("alsa_input.usb-audio\n").unwrap(), "alsa_input.usb-audio");
    for name in ["", "\n", "alsa_output.usb-audio.monitor\n", "@DEFAULT_MONITOR@"] {
        assert!(microphone(name).is_err());
    }
}
