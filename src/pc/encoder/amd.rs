//! AMD's encoder through AMD's own interface (AMF, part of the driver).
//!
//! Windows' general interface adds milliseconds of its own to every picture.
//! This one hands a finished picture over the moment the chip is done.
//!
//! AMF objects are C++ objects with a published C layout: a pointer to a table
//! of functions, called here by their place in that table.

use super::{Encoded, without_filler};
use crate::pc::capture::clock;
use anyhow::{Context, Result, anyhow, bail};
use std::collections::VecDeque;
use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::ptr::{NonNull, null_mut};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST};
use windows::core::{GUID, Interface, PCWSTR, s, w};

/// The oldest AMF this was written for (1.4.24); newer drivers accept it.
const VERSION: u64 = 1 << 48 | 4 << 32 | 24 << 16;
const DX11: i32 = 110;
const NV12: i32 = 1;
const BUFFER: GUID = GUID::from_u128(0xb04b7248_b6f0_4321_b691_baa4740f9fcb);

const OK: i32 = 0;
const REPEAT: i32 = 24;
const NEED_MORE_INPUT: i32 = 44;

/// Pictures the encoder may hold. The second lets it keep up when a game has
/// the graphics card busy; more would only be a queue.
const AT_ONCE: usize = 2;
/// How long the encoder may take before it counts as broken.
const PATIENCE: i64 = 10_000_000;

/// A value of a setting, laid out as AMF expects it.
#[repr(C)]
#[derive(Clone, Copy)]
struct Value {
    kind: i32,
    content: [u64; 2],
}

impl Value {
    const NONE: Self = Self { kind: 0, content: [0; 2] };

    fn bool(value: bool) -> Self {
        Self { kind: 1, content: [value.into(), 0] }
    }

    fn number(value: i64) -> Self {
        Self { kind: 2, content: [value as u64, 0] }
    }

    fn size(width: u32, height: u32) -> Self {
        Self { kind: 5, content: [u64::from(height) << 32 | u64::from(width), 0] }
    }

    fn rate(per_second: u32) -> Self {
        Self { kind: 7, content: [1 << 32 | u64::from(per_second), 0] }
    }
}

type Raw = *mut c_void;

/// A counted reference to an AMF object.
struct Object(NonNull<c_void>);
// SAFETY: AMF objects may be used from any thread.
unsafe impl Send for Object {}
unsafe impl Sync for Object {}

impl Object {
    fn new(raw: Raw) -> Result<Self> {
        NonNull::new(raw).map(Self).ok_or_else(|| anyhow!("AMF returned nothing"))
    }

    /// The function at `place` in the object's table.
    ///
    /// # Safety
    /// `F` must be that function's type.
    unsafe fn function<F: Copy>(&self, place: usize) -> F {
        const { assert!(size_of::<F>() == size_of::<usize>()) };
        unsafe {
            let table = *self.0.as_ptr().cast::<*const usize>();
            std::mem::transmute_copy(&*table.add(place))
        }
    }

    fn set(&self, name: PCWSTR, value: Value) -> i32 {
        unsafe { self.function::<unsafe extern "system" fn(Raw, PCWSTR, Value) -> i32>(3)(self.0.as_ptr(), name, value) }
    }

    fn get(&self, name: PCWSTR) -> Option<i64> {
        let mut value = Value::NONE;
        let get = unsafe { self.function::<unsafe extern "system" fn(Raw, PCWSTR, *mut Value) -> i32>(4) };
        (unsafe { get(self.0.as_ptr(), name, &mut value) } == OK).then_some(value.content[0] as i64)
    }

    /// Calls a function that takes nothing and returns a result.
    unsafe fn call(&self, place: usize) -> i32 {
        unsafe { self.function::<unsafe extern "system" fn(Raw) -> i32>(place)(self.0.as_ptr()) }
    }
}

impl Drop for Object {
    fn drop(&mut self) {
        unsafe { self.call(1) };
    }
}

fn check(result: i32, what: &str) -> Result<()> {
    if result != OK {
        bail!("{what} (AMF error {result})");
    }
    Ok(())
}

/// The driver's entry point. It belongs to the library and is not counted,
/// so it is never released.
struct Factory(ManuallyDrop<Object>);

impl Factory {
    fn open() -> Result<Self> {
        unsafe {
            let library = LoadLibraryExW(w!("amfrt64.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32)?;
            let init = GetProcAddress(library, s!("AMFInit")).ok_or_else(|| anyhow!("AMFInit is missing"))?;
            let init: unsafe extern "C" fn(u64, *mut Raw) -> i32 = std::mem::transmute(init);
            let mut factory = null_mut();
            check(init(VERSION, &mut factory), "the driver is too old")?;
            Ok(Self(ManuallyDrop::new(Object::new(factory)?)))
        }
    }

    fn context(&self) -> Result<Object> {
        let mut context = null_mut();
        unsafe {
            let create = self.0.function::<unsafe extern "system" fn(Raw, *mut Raw) -> i32>(0);
            check(create(self.0.0.as_ptr(), &mut context), "no context")?;
        }
        Object::new(context)
    }

    fn encoder(&self, context: &Object) -> Result<Object> {
        let mut encoder = null_mut();
        unsafe {
            let create = self.0.function::<unsafe extern "system" fn(Raw, Raw, PCWSTR, *mut Raw) -> i32>(1);
            let name = w!("AMFVideoEncoderVCE_AVC");
            check(create(self.0.0.as_ptr(), context.0.as_ptr(), name, &mut encoder), "no H.264 encoder")?;
        }
        Object::new(encoder)
    }
}

/// What the two threads share.
#[derive(Default)]
struct Work {
    /// When each picture the encoder is working on was handed to it.
    begun: VecDeque<i64>,
    ended: bool,
}

type Desk = Arc<(Mutex<Work>, Condvar)>;

pub struct AmdEncoder {
    context: Object,
    encoder: Arc<Object>,
    desk: Desk,
    thread: Option<JoinHandle<()>>,
}

impl AmdEncoder {
    pub fn start(
        device: &ID3D11Device,
        size: (u32, u32),
        fps: u32,
        kbps: u32,
        deliver: impl FnMut(Encoded) + Send + 'static,
    ) -> Result<Self> {
        let factory = Factory::open()?;
        let context = factory.context()?;
        unsafe {
            let init = context.function::<unsafe extern "system" fn(Raw, Raw, i32) -> i32>(18);
            check(init(context.0.as_ptr(), device.as_raw(), DX11), "the graphics card was rejected")?;
        }
        let encoder = factory.encoder(&context)?;
        let set = |name: PCWSTR, value: Value| {
            let result = encoder.set(name, value);
            if result != OK {
                crate::status!("[encoder] {} is not adjustable ({result})", unsafe { name.display() });
            }
        };
        let bits_per_second = i64::from(kbps) * 1000;
        // The usage comes first: it resets everything else.
        set(w!("Usage"), Value::number(1)); // ultra low latency
        set(w!("QualityPreset"), Value::number(1)); // speed
        set(w!("Profile"), Value::number(100)); // High
        set(w!("LowLatencyInternal"), Value::bool(true));
        set(w!("BPicturesPattern"), Value::number(0));
        set(w!("FrameSize"), Value::size(size.0, size.1));
        set(w!("FrameRate"), Value::rate(fps));
        set(w!("RateControlMethod"), Value::number(1)); // constant
        set(w!("TargetBitrate"), Value::number(bits_per_second));
        set(w!("PeakBitrate"), Value::number(bits_per_second));
        // Room for about three pictures' worth of bits: a sudden change may
        // take a little more than its share, but never a long time to send.
        set(w!("VBVBufferSize"), Value::number(bits_per_second / i64::from(fps) * 3));
        set(w!("EnforceHRD"), Value::bool(true));
        set(w!("FillerDataEnable"), Value::bool(false));
        // Complete pictures are large. They come only when the TV asks.
        set(w!("IDRPeriod"), Value::number(0));
        set(w!("OutColorProfile"), Value::number(1)); // BT.709
        set(w!("OutColorTransferChar"), Value::number(1));
        set(w!("OutColorPrimaries"), Value::number(1));
        // Lets the wait for a picture end the moment it is done.
        set(w!("QueryTimeout"), Value::number(50));
        unsafe {
            let init = encoder.function::<unsafe extern "system" fn(Raw, i32, i32, i32) -> i32>(17);
            check(init(encoder.0.as_ptr(), NV12, size.0 as i32, size.1 as i32), "the encoder rejected the format")?;
        }

        let encoder = Arc::new(encoder);
        let desk = Desk::default();
        let thread = {
            let (encoder, desk) = (encoder.clone(), desk.clone());
            std::thread::spawn(move || {
                if let Err(error) = collect(&encoder, &desk, deliver) {
                    crate::status!("[encoder] {error:#}");
                }
                desk.0.lock().unwrap().ended = true;
            })
        };
        Ok(Self { context, encoder, desk, thread: Some(thread) })
    }

    pub fn has_room(&self) -> bool {
        self.desk.0.lock().unwrap().begun.len() < AT_ONCE
    }

    pub fn encode(&self, picture: &ID3D11Texture2D, taken_at: i64, keyframe: bool) -> Result<()> {
        let mut surface = null_mut();
        unsafe {
            let wrap = self.context.function::<unsafe extern "system" fn(Raw, Raw, *mut Raw, Raw) -> i32>(49);
            let result = wrap(self.context.0.as_ptr(), picture.as_raw(), &mut surface, null_mut());
            check(result, "the encoder rejected a texture")?;
        }
        let surface = Object::new(surface)?;
        unsafe { surface.function::<unsafe extern "system" fn(Raw, i64)>(19)(surface.0.as_ptr(), taken_at) };
        if keyframe {
            surface.set(w!("ForcePictureType"), Value::number(2));
            surface.set(w!("InsertSPS"), Value::bool(true));
            surface.set(w!("InsertPPS"), Value::bool(true));
        }
        {
            let mut work = self.desk.0.lock().unwrap();
            if work.ended {
                bail!("the encoder has stopped");
            }
            work.begun.push_back(clock());
        }
        let submit = unsafe { self.encoder.function::<unsafe extern "system" fn(Raw, Raw) -> i32>(22) };
        let result = unsafe { submit(self.encoder.0.as_ptr(), surface.0.as_ptr()) };
        if result != OK {
            self.desk.0.lock().unwrap().begun.pop_back();
        }
        self.desk.1.notify_one();
        check(result, "the encoder rejected a picture")
    }
}

impl Drop for AmdEncoder {
    fn drop(&mut self) {
        self.desk.0.lock().unwrap().ended = true;
        self.desk.1.notify_one();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        unsafe {
            self.encoder.call(19);
            self.context.call(13);
        }
    }
}

/// Waits for each picture handed in and passes it on as soon as it is done.
fn collect(encoder: &Object, desk: &Desk, mut deliver: impl FnMut(Encoded)) -> Result<()> {
    let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) };
    let query = unsafe { encoder.function::<unsafe extern "system" fn(Raw, *mut Raw) -> i32>(23) };
    loop {
        let begun = {
            let work = desk.1.wait_while(desk.0.lock().unwrap(), |w| w.begun.is_empty() && !w.ended).unwrap();
            if work.ended {
                return Ok(());
            }
            work.begun[0]
        };
        let asked = clock();
        let mut data = null_mut();
        let result = unsafe { query(encoder.0.as_ptr(), &mut data) };
        if data.is_null() {
            if !matches!(result, OK | REPEAT | NEED_MORE_INPUT) {
                check(result, "the encoder stopped")?;
            }
            if clock() - begun > PATIENCE {
                bail!("the encoder does not answer");
            }
            if clock() - asked < 1_000 {
                // An older driver does not wait by itself.
                std::thread::sleep(Duration::from_micros(200));
            }
            continue;
        }
        let mut picture = finished_picture(&Object::new(data)?)?;
        desk.0.lock().unwrap().begun.pop_front();
        picture.encoding = clock() - begun;
        deliver(picture);
    }
}

fn finished_picture(data: &Object) -> Result<Encoded> {
    unsafe {
        let mut buffer = null_mut();
        let query = data.function::<unsafe extern "system" fn(Raw, *const GUID, *mut Raw) -> i32>(2);
        check(query(data.0.as_ptr(), &BUFFER, &mut buffer), "a picture without contents")?;
        let buffer = Object::new(buffer)?;
        let raw = buffer.0.as_ptr();
        let length = buffer.function::<unsafe extern "system" fn(Raw) -> usize>(24)(raw);
        let start = buffer.function::<unsafe extern "system" fn(Raw) -> *const u8>(25)(raw);
        let taken_at = buffer.function::<unsafe extern "system" fn(Raw) -> i64>(20)(raw);
        let start = NonNull::new(start.cast_mut()).context("a picture without contents")?;
        Ok(Encoded {
            data: without_filler(std::slice::from_raw_parts(start.as_ptr(), length)),
            taken_at,
            keyframe: buffer.get(w!("OutputDataType")) == Some(0),
            encoding: 0,
        })
    }
}
