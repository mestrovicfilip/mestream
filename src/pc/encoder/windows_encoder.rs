//! Any graphics card's encoder through Windows' own interface, Media
//! Foundation.
//!
//! Hardware encoders work on their own time: they announce when they can take
//! a picture and when one is done. A thread listens to those announcements
//! and passes finished pictures on at once.

use super::{Encoded, without_filler};
use crate::pc::capture::clock;
use anyhow::{Context, Result, anyhow, bail};
use std::collections::VecDeque;
use std::mem::ManuallyDrop;
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::thread::JoinHandle;
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree};
use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST};
use windows::Win32::System::Variant::VARIANT;
use windows::core::{GUID, Interface};

/// Encoders may be called from any thread, which their Rust types do not say.
struct Shared(IMFTransform);
// SAFETY: asynchronous Media Foundation transforms are free-threaded.
unsafe impl Send for Shared {}

pub struct WindowsEncoder {
    transform: IMFTransform,
    controls: ICodecAPI,
    /// How many pictures the encoder has said it can take.
    room: Arc<AtomicU32>,
    failed: Arc<AtomicBool>,
    /// When each picture the encoder is working on was handed to it.
    begun: Arc<Mutex<VecDeque<i64>>>,
    thread: Option<JoinHandle<()>>,
}

unsafe fn hardware_encoder() -> Result<IMFTransform> {
    unsafe {
        let kind = |subtype| MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: subtype };
        let (input, output) = (kind(MFVideoFormat_NV12), kind(MFVideoFormat_H264));
        let mut list = std::ptr::null_mut();
        let mut count = 0;
        MFTEnumEx(
            MFT_CATEGORY_VIDEO_ENCODER,
            MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
            Some(&input),
            Some(&output),
            &mut list,
            &mut count,
        )?;
        let mut found = None;
        for index in 0..count as usize {
            let candidate = std::ptr::read(list.add(index));
            if let (None, Some(candidate)) = (&found, candidate) {
                found = candidate.ActivateObject::<IMFTransform>().ok();
            }
        }
        CoTaskMemFree(Some(list as *const _));
        found.ok_or_else(|| anyhow!("this PC has no hardware H.264 encoder"))
    }
}

fn pair(high: u32, low: u32) -> u64 {
    u64::from(high) << 32 | u64::from(low)
}

unsafe fn picture_format(subtype: GUID, size: (u32, u32), fps: u32) -> Result<IMFMediaType> {
    unsafe {
        let format = MFCreateMediaType()?;
        format.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        format.SetGUID(&MF_MT_SUBTYPE, &subtype)?;
        format.SetUINT64(&MF_MT_FRAME_SIZE, pair(size.0, size.1))?;
        format.SetUINT64(&MF_MT_FRAME_RATE, pair(fps, 1))?;
        format.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pair(1, 1))?;
        format.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        format.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
        format.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
        format.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
        format.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32)?;
        Ok(format)
    }
}

impl WindowsEncoder {
    /// Starts the encoder. `deliver` is called with every finished picture,
    /// from the encoder's own thread.
    pub fn start(
        device: &ID3D11Device,
        size: (u32, u32),
        fps: u32,
        kbps: u32,
        deliver: impl FnMut(Encoded) + Send + 'static,
    ) -> Result<Self> {
        unsafe {
            MFStartup(MF_VERSION, MFSTARTUP_FULL)?;
            let transform = hardware_encoder()?;
            let attributes = transform.GetAttributes()?;
            attributes.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
            let _ = attributes.SetUINT32(&MF_LOW_LATENCY, 1);

            let mut token = 0u32;
            let mut manager = None;
            MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
            let manager = manager.ok_or_else(|| anyhow!("no DXGI device manager"))?;
            manager.ResetDevice(device, token)?;
            transform
                .ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)
                .context("the encoder rejected the graphics card")?;

            let controls: ICodecAPI = transform.cast()?;
            let set = |name: &str, what: &GUID, value: VARIANT| {
                if let Err(error) = controls.SetValue(what, &value) {
                    crate::status!("[encoder] {name} is not adjustable: {}", error.message());
                }
            };
            let bits_per_second = kbps * 1000;
            set("rate control", &CODECAPI_AVEncCommonRateControlMode, (eAVEncCommonRateControlMode_CBR.0 as u32).into());
            set("bitrate", &CODECAPI_AVEncCommonMeanBitRate, bits_per_second.into());
            // Room for about three pictures' worth of bits: a sudden change may
            // take a little more than its share, but never a long time to send.
            set("buffer size", &CODECAPI_AVEncCommonBufferSize, (bits_per_second / fps * 3).into());
            // The difference is hard to see at these bitrates; the time it takes is not.
            set("speed", &CODECAPI_AVEncCommonQualityVsSpeed, 0u32.into());
            set("low latency", &CODECAPI_AVLowLatencyMode, true.into());
            set("picture reordering", &CODECAPI_AVEncMPVDefaultBPictureCount, 0u32.into());

            let output = picture_format(MFVideoFormat_H264, size, fps)?;
            output.SetUINT32(&MF_MT_AVG_BITRATE, bits_per_second)?;
            output.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32)?;
            transform.SetOutputType(0, &output, 0).context("the encoder rejected the output format")?;
            transform
                .SetInputType(0, &picture_format(MFVideoFormat_NV12, size, fps)?, 0)
                .context("the encoder rejected the picture format")?;
            // Complete pictures are large. They come when the TV asks, and
            // otherwise as rarely as the encoder permits.
            set("keyframe distance", &CODECAPI_AVEncMPVGOPSize, (fps * 600).into());

            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;

            let room = Arc::new(AtomicU32::new(0));
            let failed = Arc::new(AtomicBool::new(false));
            let begun = Arc::new(Mutex::new(VecDeque::new()));
            let thread = {
                let (shared, room, failed, begun) = (Shared(transform.clone()), room.clone(), failed.clone(), begun.clone());
                std::thread::spawn(move || {
                    if let Err(error) = listen(shared, &room, &begun, deliver) {
                        crate::status!("[encoder] {error:#}");
                    }
                    failed.store(true, Ordering::Relaxed);
                })
            };
            Ok(Self { transform, controls, room, failed, begun, thread: Some(thread) })
        }
    }

    pub fn has_room(&self) -> bool {
        self.room.load(Ordering::Acquire) > 0
    }

    /// Hands over a picture; it comes out through `deliver` a few milliseconds later.
    pub fn encode(&self, picture: &ID3D11Texture2D, taken_at: i64, fps: u32, keyframe: bool) -> Result<()> {
        if self.failed.load(Ordering::Relaxed) {
            bail!("the encoder has stopped");
        }
        unsafe {
            if keyframe {
                self.controls
                    .SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &1u32.into())
                    .context("the encoder cannot start over")?;
            }
            let buffer = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, picture, 0, false)?;
            buffer.SetCurrentLength(buffer.cast::<IMF2DBuffer>()?.GetContiguousLength()?)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(taken_at)?;
            sample.SetSampleDuration(10_000_000 / i64::from(fps))?;
            self.room.fetch_sub(1, Ordering::AcqRel);
            self.begun.lock().unwrap().push_back(clock());
            self.transform.ProcessInput(0, &sample, 0).context("the encoder rejected a picture")?;
            Ok(())
        }
    }
}

impl Drop for WindowsEncoder {
    fn drop(&mut self) {
        unsafe {
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            // Ends the thread's wait for the next announcement.
            if let Ok(shutdown) = self.transform.cast::<IMFShutdown>() {
                let _ = shutdown.Shutdown();
            }
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
            let _ = MFShutdown();
        }
    }
}

fn listen(
    transform: Shared,
    room: &AtomicU32,
    begun: &Mutex<VecDeque<i64>>,
    mut deliver: impl FnMut(Encoded),
) -> Result<()> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
        let transform = transform.0;
        let events: IMFMediaEventGenerator = transform.cast()?;
        loop {
            let event = match events.GetEvent(MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(0)) {
                Ok(event) => event,
                Err(error) if error.code() == MF_E_SHUTDOWN => return Ok(()),
                Err(error) => return Err(error).context("the encoder stopped"),
            };
            match MF_EVENT_TYPE(event.GetType()? as i32) {
                kind if kind == METransformNeedInput => {
                    room.fetch_add(1, Ordering::AcqRel);
                }
                kind if kind == METransformHaveOutput => {
                    if let Some(mut encoded) = finished_picture(&transform)? {
                        encoded.encoding = begun.lock().unwrap().pop_front().map_or(0, |at| clock() - at);
                        deliver(encoded);
                    }
                }
                _ => event.GetStatus()?.ok().context("the encoder reported a failure")?,
            }
        }
    }
}

unsafe fn finished_picture(transform: &IMFTransform) -> Result<Option<Encoded>> {
    unsafe {
        let about = transform.GetOutputStreamInfo(0)?;
        let provides = (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32;
        let mut out = [MFT_OUTPUT_DATA_BUFFER::default()];
        if about.dwFlags & provides == 0 {
            let sample = MFCreateSample()?;
            sample.AddBuffer(&MFCreateMemoryBuffer(about.cbSize)?)?;
            out[0].pSample = ManuallyDrop::new(Some(sample));
        }
        let mut status = 0u32;
        let outcome = transform.ProcessOutput(0, &mut out, &mut status);
        let sample = ManuallyDrop::take(&mut out[0].pSample);
        drop(ManuallyDrop::take(&mut out[0].pEvents));
        match outcome {
            Ok(()) => {}
            Err(error) if error.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                let format = transform.GetOutputAvailableType(0, 0)?;
                transform.SetOutputType(0, &format, 0)?;
                return Ok(None);
            }
            Err(error) => return Err(error).context("the encoder did not hand over its picture"),
        }
        let Some(sample) = sample else { return Ok(None) };
        let buffer = sample.ConvertToContiguousBuffer()?;
        let mut start = std::ptr::null_mut();
        let mut length = 0u32;
        buffer.Lock(&mut start, None, Some(&mut length))?;
        let data = without_filler(std::slice::from_raw_parts(start, length as usize));
        buffer.Unlock()?;
        Ok(Some(Encoded {
            data,
            taken_at: sample.GetSampleTime()?,
            keyframe: sample.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0,
            encoding: 0,
        }))
    }
}
