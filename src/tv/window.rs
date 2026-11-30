//! A full-screen, see-through window.
//!
//! The decoder draws the video on a layer underneath the program's window, and
//! the TV only shows that layer for the program in front. So the window exists
//! to be in front, and it is kept transparent so the video shows through.
//!
//! It uses the SDL2 library that comes with the TV.

use super::libs::Library;
use anyhow::{Result, bail};
use std::ffi::{CStr, c_char, c_int, c_void};

const INIT_VIDEO: u32 = 0x20;
const FULLSCREEN: u32 = 0x1;
const EVENT_QUIT: u32 = 0x100;

/// Room for any SDL event; only its first field, the kind, is read.
#[repr(C, align(8))]
struct Event {
    kind: u32,
    rest: [u8; 60],
}

/// Fully see-through: the video underneath shows.
pub const CLEAR: [u8; 4] = [0, 0, 0, 0];
/// What the window shows while there is no picture yet.
pub const WAITING: [u8; 4] = [16, 44, 28, 255];

pub struct Window {
    renderer: *mut c_void,
    set_colour: unsafe extern "C" fn(*mut c_void, u8, u8, u8, u8) -> c_int,
    clear: unsafe extern "C" fn(*mut c_void) -> c_int,
    present: unsafe extern "C" fn(*mut c_void),
    poll: unsafe extern "C" fn(*mut Event) -> c_int,
}

impl Window {
    pub fn open() -> Result<Self> {
        let sdl = Library::open(c"libSDL2-2.0.so.0")?;
        let init: unsafe extern "C" fn(u32) -> c_int = sdl.function(c"SDL_Init")?;
        let error: unsafe extern "C" fn() -> *const c_char = sdl.function(c"SDL_GetError")?;
        let create_window: unsafe extern "C" fn(*const c_char, c_int, c_int, c_int, c_int, u32) -> *mut c_void =
            sdl.function(c"SDL_CreateWindow")?;
        let create_renderer: unsafe extern "C" fn(*mut c_void, c_int, u32) -> *mut c_void =
            sdl.function(c"SDL_CreateRenderer")?;
        // SAFETY: SDL returns its own zero-terminated buffer.
        let reason = || unsafe { CStr::from_ptr(error()) }.to_string_lossy().into_owned();

        // SAFETY: plain SDL start-up calls with valid arguments, checked for failure.
        unsafe {
            if init(INIT_VIDEO) != 0 {
                bail!("SDL did not start: {}", reason());
            }
            let window = create_window(c"Mestream probe".as_ptr(), 0, 0, 1920, 1080, FULLSCREEN);
            if window.is_null() {
                bail!("no window: {}", reason());
            }
            let renderer = create_renderer(window, -1, 0);
            if renderer.is_null() {
                bail!("nothing to draw the window with: {}", reason());
            }
            let mut open = Self {
                renderer,
                set_colour: sdl.function(c"SDL_SetRenderDrawColor")?,
                clear: sdl.function(c"SDL_RenderClear")?,
                present: sdl.function(c"SDL_RenderPresent")?,
                poll: sdl.function(c"SDL_PollEvent")?,
            };
            open.fill(WAITING);
            Ok(open)
        }
    }

    /// Paints the whole window one colour, given as red, green, blue and opacity.
    pub fn fill(&mut self, colour: [u8; 4]) {
        let [red, green, blue, opacity] = colour;
        // SAFETY: the renderer stays valid for as long as the program runs.
        unsafe {
            (self.set_colour)(self.renderer, red, green, blue, opacity);
            (self.clear)(self.renderer);
            (self.present)(self.renderer);
        }
    }

    /// Handles what the TV sent the window; true if it asked the program to close.
    pub fn wants_to_close(&mut self) -> bool {
        let mut event = Event { kind: 0, rest: [0; 60] };
        let mut close = false;
        // SAFETY: `event` is big enough for any SDL event.
        while unsafe { (self.poll)(&mut event) } != 0 {
            close |= event.kind == EVENT_QUIT;
        }
        close
    }
}
