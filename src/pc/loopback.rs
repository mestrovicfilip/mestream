//! Records what the PC is playing, compresses it with Opus and sends it.
//!
//! Windows calls this loopback: a recording of everything mixed for the
//! current output device, headphones on the controller included. The device
//! itself is muted meanwhile (see `hush`).

use super::hush::Hush;
use super::sender::Sender;
use crate::audio::{CHANNELS, SAMPLE_RATE};
use anyhow::{Context, Result, anyhow};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree};
use windows::Win32::System::Threading::AvSetMmThreadCharacteristicsW;
use windows::core::w;

/// Sound per packet: 5 ms, so little of it is ever waiting to be sent.
const PACKET_FRAMES: usize = SAMPLE_RATE as usize / 200;
const BITS_PER_SECOND: u32 = 192_000;
const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
/// Windows delivers about every 10 ms; looking more often keeps the wait short.
const LOOK_EVERY: Duration = Duration::from_millis(2);

struct Recording {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    device: String,
    _hush: Option<Hush>,
}

unsafe fn output_device(devices: &IMMDeviceEnumerator) -> Result<(IMMDevice, String)> {
    unsafe {
        let device = devices.GetDefaultAudioEndpoint(eRender, eConsole).context("no sound output device")?;
        let id = device.GetId()?;
        let name = id.to_string().unwrap_or_default();
        CoTaskMemFree(Some(id.0 as *const _));
        Ok((device, name))
    }
}

impl Recording {
    unsafe fn start(devices: &IMMDeviceEnumerator) -> Result<Self> {
        unsafe {
            let (device, name) = output_device(devices)?;
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
            let frame_bytes = (CHANNELS * size_of::<f32>()) as u16;
            let format = WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_IEEE_FLOAT,
                nChannels: CHANNELS as u16,
                nSamplesPerSec: SAMPLE_RATE,
                nAvgBytesPerSec: SAMPLE_RATE * u32::from(frame_bytes),
                nBlockAlign: frame_bytes,
                wBitsPerSample: 32,
                cbSize: 0,
            };
            // Whatever the device plays in, Windows converts it for us.
            let flags = AUDCLNT_STREAMFLAGS_LOOPBACK
                | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
            client
                .Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 1_000_000, 0, &format, None)
                .context("the sound device cannot be recorded")?;
            let capture = client.GetService()?;
            client.Start()?;
            let hush = Hush::begin(&device, &name).unwrap_or_else(|error| {
                crate::status!("[sound] the PC stays audible: {error:#}");
                None
            });
            Ok(Self { client, capture, device: name, _hush: hush })
        }
    }

    /// Appends everything recorded since the last call.
    unsafe fn collect(&self, samples: &mut Vec<f32>) -> Result<()> {
        unsafe {
            while self.capture.GetNextPacketSize()? > 0 {
                let mut start = std::ptr::null_mut();
                let (mut frames, mut flags) = (0u32, 0u32);
                self.capture.GetBuffer(&mut start, &mut frames, &mut flags, None, None)?;
                let count = frames as usize * CHANNELS;
                if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 {
                    samples.resize(samples.len() + count, 0.0);
                } else {
                    samples.extend_from_slice(std::slice::from_raw_parts(start.cast::<f32>(), count));
                }
                self.capture.ReleaseBuffer(frames)?;
            }
            Ok(())
        }
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        // SAFETY: stopping a started stream.
        let _ = unsafe { self.client.Stop() };
    }
}

/// Sends the PC's sound until `stop` is set. Call from a dedicated thread.
pub fn run(sender: &Sender, stop: &AtomicBool) -> Result<()> {
    let opus = |what: &str, error| anyhow!("Opus {what}: {error:?}");
    let mut encoder =
        opusic_c::Encoder::new(opusic_c::Channels::Stereo, opusic_c::SampleRate::Hz48000, opusic_c::Application::LowDelay)
            .map_err(|e| opus("did not start", e))?;
    encoder.set_bitrate(opusic_c::Bitrate::Value(BITS_PER_SECOND)).map_err(|e| opus("bitrate", e))?;

    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let mut task = 0u32;
        let _ = AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut task);
        let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;

        let mut recording = None;
        let mut checked = Instant::now();
        let mut samples: Vec<f32> = Vec::new();
        let mut packet = [0u8; 1000];
        while !stop.load(Ordering::Relaxed) {
            let Some(current) = &recording else {
                match Recording::start(&devices) {
                    Ok(started) => {
                        crate::status!("[sound] recording what the PC plays");
                        recording = Some(started);
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(500)), // no device at the moment
                }
                continue;
            };
            let mut lost = current.collect(&mut samples).is_err();
            // Follow the user to another output, such as headphones just plugged in.
            if checked.elapsed() > Duration::from_secs(1) {
                checked = Instant::now();
                lost |= output_device(&devices).is_ok_and(|(_, name)| name != current.device);
            }
            if lost {
                recording = None;
                samples.clear();
                continue;
            }
            let whole = samples.len() / (PACKET_FRAMES * CHANNELS) * (PACKET_FRAMES * CHANNELS);
            for block in samples[..whole].chunks_exact(PACKET_FRAMES * CHANNELS) {
                let size = encoder.encode_float_to_slice(block, &mut packet).map_err(|e| opus("failed", e))?;
                sender.send_sound(&packet[..size]);
            }
            samples.drain(..whole);
            std::thread::sleep(LOOK_EVERY);
        }
    }
    Ok(())
}
