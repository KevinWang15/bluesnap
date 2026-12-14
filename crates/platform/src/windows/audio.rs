//! Shared-mode WASAPI capture from the default microphone or render endpoint.

use std::ptr::null_mut;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize};

use crate::recording::Audio;

struct Apartment;

impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() }
    }
}

struct Stream {
    capture: IAudioCaptureClient,
    client: IAudioClient,
    loopback: bool,
    // Release COM interfaces before uninitializing the apartment.
    _apartment: Apartment,
}

pub(super) fn open(system: bool) -> anyhow::Result<Box<dyn Audio>> {
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        let apartment = Apartment;
        let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let device = devices.GetDefaultAudioEndpoint(if system { eRender } else { eCapture }, eConsole)?;
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
        let format = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: 2,
            nSamplesPerSec: 48000,
            nAvgBytesPerSec: 48000 * 4,
            nBlockAlign: 4,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        let mut flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        if system {
            flags |= AUDCLNT_STREAMFLAGS_LOOPBACK;
        }
        client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 2_000_000, 0, &format, None)?;
        let capture = client.GetService()?;
        client.Start()?;
        Ok(Box::new(Stream { capture, client, loopback: system, _apartment: apartment }))
    }
}

impl Audio for Stream {
    fn skips_silence(&self) -> bool {
        self.loopback
    }

    fn sample_rate(&self) -> u32 {
        48000
    }

    fn drain(&mut self, samples: &mut Vec<i16>) -> anyhow::Result<()> {
        unsafe {
            while self.capture.GetNextPacketSize()? > 0 {
                let (mut bytes, mut frames, mut flags) = (null_mut(), 0, 0);
                self.capture.GetBuffer(&mut bytes, &mut frames, &mut flags, None, None)?;
                let len = frames as usize * 2;
                if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || bytes.is_null() {
                    samples.resize(samples.len() + len, 0);
                } else {
                    // The negotiated format is stereo i16. The packet is valid
                    // until ReleaseBuffer and must not be held between polls.
                    samples.extend_from_slice(std::slice::from_raw_parts(bytes.cast::<i16>(), len));
                }
                self.capture.ReleaseBuffer(frames)?;
            }
        }
        Ok(())
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        unsafe { self.client.Stop().ok() };
    }
}
