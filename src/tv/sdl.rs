//! The window, its drawing and the remote control, through the SDL2 and
//! SDL2_ttf libraries that come with the TV.
//!
//! The window fills the screen and sits above the video, which the decoder
//! draws on a layer underneath. Wherever the window is see-through the video
//! shows; the overlay is drawn on top of that.
//!
//! All of this must be used from the one thread that opened the window.

use super::libs::Library;
use anyhow::{Result, bail};
use std::ffi::{CStr, CString, c_char, c_int, c_void};

const INIT_VIDEO: u32 = 0x20;
const FULLSCREEN: u32 = 0x1;
const BLEND: c_int = 1;

const EVENT_QUIT: u32 = 0x100;
const EVENT_KEY_DOWN: u32 = 0x300;
const EVENT_MOUSE_DOWN: u32 = 0x401;

/// Keys of the remote, as SDL numbers them (its "scancodes").
pub mod key {
    pub const RETURN: i32 = 40;
    pub const ESCAPE: i32 = 41;
    pub const BACKSPACE: i32 = 42;
    pub const RIGHT: i32 = 79;
    pub const LEFT: i32 = 80;
    pub const DOWN: i32 = 81;
    pub const UP: i32 = 82;
    pub const KEYPAD_ENTER: i32 = 88;
    /// The remote's Back button, on LG's build of SDL.
    pub const BACK: i32 = 482;
    pub const RED: i32 = 486;
    pub const GREEN: i32 = 487;
}

/// Something the person with the remote did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    /// The TV wants the app closed.
    Quit,
    Key(i32),
    /// A click of the pointer, in window pixels.
    Click(i32, i32),
}

/// Room for any SDL event.
#[repr(C, align(8))]
struct RawEvent {
    bytes: [u8; 64],
}

impl RawEvent {
    fn u32_at(&self, offset: usize) -> u32 {
        u32::from_ne_bytes(self.bytes[offset..offset + 4].try_into().unwrap_or_default())
    }

    fn i32_at(&self, offset: usize) -> i32 {
        self.u32_at(offset) as i32
    }
}

/// A rectangle in whole pixels, as SDL wants it.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PixelRect {
    pub x: c_int,
    pub y: c_int,
    pub w: c_int,
    pub h: c_int,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Rgba {
    r: u8,
    g: u8,
    b: u8,
    a: u8,
}

/// The start of SDL's surface structure: enough to read a picture's size.
#[repr(C)]
struct Surface {
    flags: u32,
    format: *mut c_void,
    w: c_int,
    h: c_int,
}

/// A piece of rendered text, ready to be drawn. Freed with `Sdl::free`.
#[derive(Clone, Copy)]
pub struct Picture {
    texture: *mut c_void,
    pub width: i32,
    pub height: i32,
}

/// An open font at one size.
#[derive(Clone, Copy)]
pub struct Face(*mut c_void);

type Renderer = *mut c_void;

pub struct Sdl {
    renderer: Renderer,
    set_colour: unsafe extern "C" fn(Renderer, u8, u8, u8, u8) -> c_int,
    clear: unsafe extern "C" fn(Renderer) -> c_int,
    fill_rects: unsafe extern "C" fn(Renderer, *const PixelRect, c_int) -> c_int,
    present: unsafe extern "C" fn(Renderer),
    poll: unsafe extern "C" fn(*mut RawEvent) -> c_int,
    output_size: unsafe extern "C" fn(Renderer, *mut c_int, *mut c_int) -> c_int,
    set_clip: unsafe extern "C" fn(Renderer, *const PixelRect) -> c_int,
    copy: unsafe extern "C" fn(Renderer, *mut c_void, *const PixelRect, *const PixelRect) -> c_int,
    texture_from_surface: unsafe extern "C" fn(Renderer, *mut Surface) -> *mut c_void,
    free_surface: unsafe extern "C" fn(*mut Surface),
    destroy_texture: unsafe extern "C" fn(*mut c_void),
    texture_colour: unsafe extern "C" fn(*mut c_void, u8, u8, u8) -> c_int,
    texture_opacity: unsafe extern "C" fn(*mut c_void, u8) -> c_int,
    open_font: unsafe extern "C" fn(*const c_char, c_int) -> *mut c_void,
    render_text: unsafe extern "C" fn(*mut c_void, *const c_char, Rgba) -> *mut Surface,
    text_size: unsafe extern "C" fn(*mut c_void, *const c_char, *mut c_int, *mut c_int) -> c_int,
    has_glyph: unsafe extern "C" fn(*mut c_void, u16) -> c_int,
}

fn byte(part: f32) -> u8 {
    (part.clamp(0.0, 1.0) * 255.0).round() as u8
}

impl Sdl {
    /// Opens the full-screen window.
    pub fn open() -> Result<Self> {
        let sdl = Library::open(c"libSDL2-2.0.so.0")?;
        let ttf = Library::open(c"libSDL2_ttf-2.0.so.0")?;
        let set_hint: unsafe extern "C" fn(*const c_char, *const c_char) -> c_int = sdl.function(c"SDL_SetHint")?;
        let init: unsafe extern "C" fn(u32) -> c_int = sdl.function(c"SDL_Init")?;
        let error: unsafe extern "C" fn() -> *const c_char = sdl.function(c"SDL_GetError")?;
        let create_window: unsafe extern "C" fn(*const c_char, c_int, c_int, c_int, c_int, u32) -> *mut c_void =
            sdl.function(c"SDL_CreateWindow")?;
        let create_renderer: unsafe extern "C" fn(*mut c_void, c_int, u32) -> Renderer =
            sdl.function(c"SDL_CreateRenderer")?;
        let set_blend: unsafe extern "C" fn(Renderer, c_int) -> c_int = sdl.function(c"SDL_SetRenderDrawBlendMode")?;
        let ttf_init: unsafe extern "C" fn() -> c_int = ttf.function(c"TTF_Init")?;
        // SAFETY: SDL returns its own zero-terminated buffer.
        let reason = || unsafe { CStr::from_ptr(error()) }.to_string_lossy().into_owned();

        // SAFETY: plain SDL start-up calls with valid arguments, checked for failure.
        unsafe {
            // Without this the remote's Back button closes the app instead of reaching it.
            set_hint(c"SDL_WEBOS_ACCESS_POLICY_KEYS_BACK".as_ptr(), c"true".as_ptr());
            if init(INIT_VIDEO) != 0 {
                bail!("SDL did not start: {}", reason());
            }
            let window = create_window(c"Mestream".as_ptr(), 0, 0, 1920, 1080, FULLSCREEN);
            if window.is_null() {
                bail!("no window: {}", reason());
            }
            let renderer = create_renderer(window, -1, 0);
            if renderer.is_null() {
                bail!("nothing to draw the window with: {}", reason());
            }
            set_blend(renderer, BLEND);
            if ttf_init() != 0 {
                bail!("the text library did not start: {}", reason());
            }
            Ok(Self {
                renderer,
                set_colour: sdl.function(c"SDL_SetRenderDrawColor")?,
                clear: sdl.function(c"SDL_RenderClear")?,
                fill_rects: sdl.function(c"SDL_RenderFillRects")?,
                present: sdl.function(c"SDL_RenderPresent")?,
                poll: sdl.function(c"SDL_PollEvent")?,
                output_size: sdl.function(c"SDL_GetRendererOutputSize")?,
                set_clip: sdl.function(c"SDL_RenderSetClipRect")?,
                copy: sdl.function(c"SDL_RenderCopy")?,
                texture_from_surface: sdl.function(c"SDL_CreateTextureFromSurface")?,
                free_surface: sdl.function(c"SDL_FreeSurface")?,
                destroy_texture: sdl.function(c"SDL_DestroyTexture")?,
                texture_colour: sdl.function(c"SDL_SetTextureColorMod")?,
                texture_opacity: sdl.function(c"SDL_SetTextureAlphaMod")?,
                open_font: ttf.function(c"TTF_OpenFont")?,
                render_text: ttf.function(c"TTF_RenderUTF8_Blended")?,
                text_size: ttf.function(c"TTF_SizeUTF8")?,
                has_glyph: ttf.function(c"TTF_GlyphIsProvided")?,
            })
        }
    }

    /// The size of what is drawn on, in pixels.
    pub fn size(&self) -> (i32, i32) {
        let (mut width, mut height) = (0, 0);
        // SAFETY: both numbers live for the call.
        unsafe { (self.output_size)(self.renderer, &mut width, &mut height) };
        if width > 0 && height > 0 { (width, height) } else { (1920, 1080) }
    }

    /// The next thing the remote did, if anything is waiting.
    pub fn next_event(&self) -> Option<Event> {
        let mut raw = RawEvent { bytes: [0; 64] };
        // SAFETY: `raw` is big enough for any SDL event.
        while unsafe { (self.poll)(&mut raw) } != 0 {
            // Where the fields sit is fixed by SDL's event structures.
            match raw.u32_at(0) {
                EVENT_QUIT => return Some(Event::Quit),
                EVENT_KEY_DOWN => return Some(Event::Key(raw.i32_at(16))),
                EVENT_MOUSE_DOWN => return Some(Event::Click(raw.i32_at(20), raw.i32_at(24))),
                _ => {}
            }
        }
        None
    }

    /// Paints everything one colour, replacing what was there (opacity included).
    pub fn wipe(&self, red: f32, green: f32, blue: f32, opacity: f32) {
        // SAFETY: the renderer stays valid for as long as the program runs.
        unsafe {
            (self.set_colour)(self.renderer, byte(red), byte(green), byte(blue), byte(opacity));
            (self.clear)(self.renderer);
        }
    }

    /// Fills rectangles with a colour, blended over what is there.
    pub fn fill(&self, rects: &[PixelRect], red: f32, green: f32, blue: f32, opacity: f32) {
        if rects.is_empty() {
            return;
        }
        // SAFETY: the pointer and count describe `rects`.
        unsafe {
            (self.set_colour)(self.renderer, byte(red), byte(green), byte(blue), byte(opacity));
            (self.fill_rects)(self.renderer, rects.as_ptr(), rects.len() as c_int);
        }
    }

    /// Puts what was drawn on screen.
    pub fn show(&self) {
        // SAFETY: the renderer stays valid for as long as the program runs.
        unsafe { (self.present)(self.renderer) };
    }

    /// Opens a font file at a height in pixels.
    pub fn font(&self, file: &CStr, pixels: i32) -> Option<Face> {
        // SAFETY: the path is zero-terminated.
        let face = unsafe { (self.open_font)(file.as_ptr(), pixels.max(6)) };
        (!face.is_null()).then_some(Face(face))
    }

    /// True if the font can draw this character.
    pub fn can_draw(&self, face: Face, character: char) -> bool {
        // SAFETY: the face is open.
        u16::try_from(u32::from(character)).is_ok_and(|code| unsafe { (self.has_glyph)(face.0, code) } != 0)
    }

    /// How wide a line of text would be, in pixels.
    pub fn width_of(&self, face: Face, text: &str) -> i32 {
        let Ok(text) = CString::new(text) else { return 0 };
        let (mut width, mut height) = (0, 0);
        // SAFETY: the face is open, the text zero-terminated, the numbers live for the call.
        unsafe { (self.text_size)(face.0, text.as_ptr(), &mut width, &mut height) };
        width
    }

    /// Renders a line of text in white; it is tinted when drawn.
    pub fn render(&self, face: Face, text: &str) -> Option<Picture> {
        let text = CString::new(text).ok()?;
        // SAFETY: the face is open and the text zero-terminated; the surface
        // is checked, read and freed before returning.
        unsafe {
            let surface = (self.render_text)(face.0, text.as_ptr(), Rgba { r: 255, g: 255, b: 255, a: 255 });
            if surface.is_null() {
                return None;
            }
            let (width, height) = ((*surface).w, (*surface).h);
            let texture = (self.texture_from_surface)(self.renderer, surface);
            (self.free_surface)(surface);
            (!texture.is_null()).then_some(Picture { texture, width, height })
        }
    }

    pub fn free(&self, picture: Picture) {
        // SAFETY: the texture came from `render` and is not used again.
        unsafe { (self.destroy_texture)(picture.texture) };
    }

    /// Draws rendered text with its top-left corner at (x, y), tinted, and
    /// cut off at the edges of `within`.
    pub fn draw(&self, picture: Picture, x: i32, y: i32, tint: (f32, f32, f32, f32), within: &PixelRect) {
        let target = PixelRect { x, y, w: picture.width, h: picture.height };
        // SAFETY: the texture is alive and the rectangles live for the calls.
        unsafe {
            (self.texture_colour)(picture.texture, byte(tint.0), byte(tint.1), byte(tint.2));
            (self.texture_opacity)(picture.texture, byte(tint.3));
            (self.set_clip)(self.renderer, within);
            (self.copy)(self.renderer, picture.texture, std::ptr::null(), &target);
            (self.set_clip)(self.renderer, std::ptr::null());
        }
    }
}
