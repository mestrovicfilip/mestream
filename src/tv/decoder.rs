//! The TV's hardware video decoder, reached through LG's DirectMedia library.
//!
//! LG does not document this library. The structure layouts and the order of
//! calls follow what the open-source moonlight-tv and punktfunk clients found
//! to work (webOS 5 and newer).
//!
//! There is one decoder for the whole program, and it both decodes and shows:
//! a picture handed over is on screen as soon as the TV gets to it.

use super::libs::Library;
use anyhow::{Result, bail};
use std::ffi::{CStr, CString, c_char, c_int, c_longlong, c_uint, c_void};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

const H264: c_int = 1;

#[repr(C)]
struct VideoInfo {
    width: c_int,
    height: c_int,
    codec: c_int,
    unknown: c_int,
}

/// Sound settings. All zeroes means the program plays no sound through the decoder.
#[repr(C, align(8))]
struct AudioInfo {
    bytes: [u8; 32],
}

#[repr(C)]
struct MediaInfo {
    video: VideoInfo,
    audio: AudioInfo,
}

type StateChanged = extern "C" fn(c_int, c_longlong, *const c_char);

/// The state the TV reports when the decoder has stopped for good, for
/// example because the TV gave its video hardware to something else.
const STATE_ERROR: c_int = 0x12;

/// Set when the TV reports that the decoder has stopped for good.
static FAILED: AtomicBool = AtomicBool::new(false);

/// Called by the TV as the decoder starts up or runs into trouble.
extern "C" fn state_changed(state: c_int, number: c_longlong, text: *const c_char) {
    let text = if text.is_null() {
        String::new()
    } else {
        // SAFETY: the TV passes a zero-terminated string that lives for this call.
        unsafe { CStr::from_ptr(text) }.to_string_lossy().into_owned()
    };
    crate::status!("[video] decoder state {state:#x} ({number}) {}", text.trim_end());
    if state == STATE_ERROR {
        FAILED.store(true, Ordering::Relaxed);
    }
}

pub struct Decoder {
    unload: unsafe extern "C" fn() -> c_int,
    quit: unsafe extern "C" fn() -> c_int,
    error: unsafe extern "C" fn() -> *const c_char,
    video_play: unsafe extern "C" fn(*mut c_void, c_uint, c_longlong) -> c_int,
    waiting: unsafe extern "C" fn(*mut c_int) -> c_int,
    loaded: Instant,
}

impl Decoder {
    /// Starts the decoder for an H.264 stream of the given size.
    pub fn open(app_id: &str, width: i32, height: i32) -> Result<Self> {
        let library = Library::open(c"libNDL_directmedia.so.1")?;
        let init: unsafe extern "C" fn(*const c_char) -> c_int = library.function(c"NDL_DirectMediaInit")?;
        let load: unsafe extern "C" fn(*mut MediaInfo, Option<StateChanged>) -> c_int =
            library.function(c"NDL_DirectMediaLoad")?;
        let mut decoder = Self {
            unload: library.function(c"NDL_DirectMediaUnload")?,
            quit: library.function(c"NDL_DirectMediaQuit")?,
            error: library.function(c"NDL_DirectMediaGetError")?,
            video_play: library.function(c"NDL_DirectVideoPlay")?,
            waiting: library.function(c"NDL_DirectVideoGetRenderBufferLength")?,
            loaded: Instant::now(),
        };

        let app_id = CString::new(app_id)?;
        // SAFETY: the string is zero-terminated and lives for the call.
        if unsafe { init(app_id.as_ptr()) } != 0 {
            bail!("the decoder did not start: {}", decoder.last_error());
        }
        let mut info = MediaInfo {
            video: VideoInfo { width, height, codec: H264, unknown: 0 },
            audio: AudioInfo { bytes: [0; 32] },
        };
        FAILED.store(false, Ordering::Relaxed);
        // Timestamps given to the decoder count from this moment.
        decoder.loaded = Instant::now();
        // SAFETY: `info` is fully initialised and lives for the call.
        if unsafe { load(&mut info, Some(state_changed)) } != 0 {
            bail!("the decoder did not accept a {width}x{height} H.264 stream: {}", decoder.last_error());
        }
        crate::status!("[video] decoder accepted a {width}x{height} H.264 stream");
        Ok(decoder)
    }

    /// True once the TV has reported that this decoder will show nothing more.
    pub fn has_failed(&self) -> bool {
        FAILED.load(Ordering::Relaxed)
    }

    /// Milliseconds on the decoder's own clock.
    pub fn clock_ms(&self) -> i64 {
        self.loaded.elapsed().as_millis() as i64
    }

    /// Hands over one picture, to be shown at `show_at_ms` on the decoder's clock.
    pub fn feed(&self, unit: &[u8], show_at_ms: i64) -> Result<()> {
        // SAFETY: the decoder reads `unit` during the call and does not keep the pointer.
        let outcome = unsafe { (self.video_play)(unit.as_ptr().cast_mut().cast(), unit.len() as c_uint, show_at_ms) };
        if outcome != 0 {
            bail!("{} ({outcome})", self.last_error());
        }
        Ok(())
    }

    /// How many decoded pictures are waiting to be shown, if the TV says.
    pub fn waiting_pictures(&self) -> Option<i32> {
        let mut count: c_int = 0;
        // SAFETY: `count` lives for the call.
        (unsafe { (self.waiting)(&mut count) } == 0).then_some(count)
    }

    fn last_error(&self) -> String {
        // SAFETY: returns the library's own buffer, or null.
        let text = unsafe { (self.error)() };
        if text.is_null() {
            return "no reason given".to_owned();
        }
        // SAFETY: a zero-terminated string owned by the library, copied before returning.
        unsafe { CStr::from_ptr(text) }.to_string_lossy().into_owned()
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: neither call takes arguments.
        unsafe {
            (self.unload)();
            (self.quit)();
        }
    }
}
