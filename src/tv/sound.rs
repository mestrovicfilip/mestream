//! Sound output on the TV, through the SDL2 library that comes with it.
//!
//! SDL asks for samples a block at a time from its own thread; they come
//! from the same buffer the Windows version plays from.

use super::libs::Library;
use crate::audio::{AudioStats, CHANNELS, SAMPLE_RATE, player};
use crate::pacing::AudioBuffer;
use anyhow::{Result, bail};
use std::ffi::{CStr, c_char, c_int, c_void};
use std::sync::{Arc, Mutex};

const INIT_AUDIO: u32 = 0x10;
/// 32-bit float samples, little-endian.
const FORMAT_F32: u16 = 0x8120;
/// Frames SDL asks for at a time: about 10 ms. Smaller blocks wake the
/// processor more often than this TV keeps up with.
const BLOCK_FRAMES: u16 = 512;

/// What SDL calls to get more sound.
type Fill = Box<dyn FnMut(&mut [f32]) + Send>;

/// SDL's description of a sound format, laid out as its C header has it.
#[repr(C)]
struct Spec {
    rate: c_int,
    format: u16,
    channels: u8,
    silence: u8,
    block_frames: u16,
    padding: u16,
    size: u32,
    callback: Option<extern "C" fn(*mut c_void, *mut u8, c_int)>,
    userdata: *mut c_void,
}

extern "C" fn fill_block(userdata: *mut c_void, block: *mut u8, bytes: c_int) {
    // SAFETY: `userdata` is the `Fill` handed over in `open`, alive until the
    // device is closed, and SDL calls this from one thread at a time. `block`
    // holds `bytes` bytes of f32 samples, which SDL allocates aligned.
    unsafe {
        let fill = &mut *userdata.cast::<Fill>();
        let samples = std::slice::from_raw_parts_mut(block.cast::<f32>(), bytes as usize / size_of::<f32>());
        fill(samples);
    }
}

/// The open sound output. Dropping it stops the sound.
pub struct Output {
    device: u32,
    close: unsafe extern "C" fn(u32),
    fill: *mut Fill,
}

// The pointer is only ever used by SDL's sound thread and freed after the device is closed.
unsafe impl Send for Output {}

impl Output {
    pub fn open(buffer: &Arc<Mutex<AudioBuffer>>, stats: &Arc<AudioStats>) -> Result<Self> {
        let sdl = Library::open(c"libSDL2-2.0.so.0")?;
        let init: unsafe extern "C" fn(u32) -> c_int = sdl.function(c"SDL_InitSubSystem")?;
        let error: unsafe extern "C" fn() -> *const c_char = sdl.function(c"SDL_GetError")?;
        let open: unsafe extern "C" fn(*const c_char, c_int, *const Spec, *mut Spec, c_int) -> u32 =
            sdl.function(c"SDL_OpenAudioDevice")?;
        let pause: unsafe extern "C" fn(u32, c_int) = sdl.function(c"SDL_PauseAudioDevice")?;
        let close: unsafe extern "C" fn(u32) = sdl.function(c"SDL_CloseAudioDevice")?;
        // SAFETY: SDL returns its own zero-terminated buffer.
        let reason = || unsafe { CStr::from_ptr(error()) }.to_string_lossy().into_owned();

        let fill: *mut Fill = Box::into_raw(Box::new(Box::new(player(buffer.clone(), stats.clone()))));
        let wanted = Spec {
            rate: SAMPLE_RATE as c_int,
            format: FORMAT_F32,
            channels: CHANNELS as u8,
            silence: 0,
            block_frames: BLOCK_FRAMES,
            padding: 0,
            size: 0,
            callback: Some(fill_block),
            userdata: fill.cast(),
        };
        // SAFETY: plain SDL calls with valid arguments; `fill` outlives the device.
        unsafe {
            if init(INIT_AUDIO) != 0 {
                drop(Box::from_raw(fill));
                bail!("SDL sound did not start: {}", reason());
            }
            let mut got: Spec = std::mem::zeroed();
            // No changes allowed: SDL converts if the TV wants another format.
            let device = open(std::ptr::null(), 0, &wanted, &mut got, 0);
            if device == 0 {
                drop(Box::from_raw(fill));
                bail!("no sound output: {}", reason());
            }
            crate::status!(
                "[audio] SDL output, {} frames a block ({:.1} ms)",
                got.block_frames,
                f32::from(got.block_frames) * 1000.0 / SAMPLE_RATE as f32
            );
            pause(device, 0);
            Ok(Self { device, close, fill })
        }
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        // SAFETY: closing waits for the sound thread to leave the callback,
        // after which nothing uses `fill` any more.
        unsafe {
            (self.close)(self.device);
            drop(Box::from_raw(self.fill));
        }
    }
}
