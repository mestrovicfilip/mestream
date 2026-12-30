//! The stream window together with the threads that serve it. It is opened
//! before anything else so the start-up screen is visible while connecting,
//! and it outlives individual streams: a reconnect draws into the same window.

use crate::options::PlayOptions;
use crate::{input, lifecycle, stream, video};
use anyhow::Result;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

#[derive(Default)]
pub struct VideoStats {
    pub decoded: AtomicU64,
    pub presented: AtomicU64,
    pub skipped: AtomicU64,
    /// Sum of (present time - packet arrival) in microseconds, for presented frames.
    pub latency_us: AtomicU64,
    pub width: AtomicU64,
    pub height: AtomicU64,
    /// Sum over presented frames of |interval to the previous present - one frame time|, microseconds.
    pub cadence_error_us: AtomicU64,
    /// Current adaptive smoothing delay in microseconds.
    pub smoothing_us: AtomicU64,
    /// Sum of the pictures that were still waiting inside the TV each time it
    /// was handed another, how often it said, and the most since the last read.
    pub tv_waiting: AtomicU64,
    pub tv_waiting_known: AtomicU64,
    pub tv_waiting_most: AtomicU64,
    /// The picture can no longer be shown on this stream (a TV took its
    /// decoder away): the stream has to be opened again.
    pub failed: AtomicBool,
}

pub struct VideoOptions {
    pub fullscreen: bool,
    /// Save the Nth presented frame as a BMP (used to verify the pipeline).
    pub screenshot: Option<(PathBuf, u64)>,
    /// Per-frame timing reports for the console's stream adaptation.
    pub timings: Option<tokio::sync::mpsc::UnboundedSender<input::InputEvent>>,
    /// Use our own shader (bicubic upscale, sharpening, exact colour maths).
    /// When false the graphics driver's video processor does the conversion.
    pub enhance: bool,
}

pub struct Window {
    /// Encoded pictures for the window to decode and show.
    pub frames: std::sync::mpsc::Sender<stream::AccessUnit>,
    pub stats: Arc<VideoStats>,
    /// Controller states and frame timings on their way to the console.
    pub input_tx: tokio::sync::mpsc::UnboundedSender<input::InputEvent>,
    pub input_rx: stream::InputQueue,
    quit: Arc<AtomicBool>,
    quit_gamepad: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    /// How the window thread ended, once it has.
    result: Arc<Mutex<Option<Result<()>>>>,
}

impl Window {
    /// Opens the window. `closed` is told when it goes away for any reason.
    pub fn open(options: &PlayOptions, closed: Arc<tokio::sync::watch::Sender<bool>>) -> Self {
        let (frames, frames_rx) = std::sync::mpsc::channel();
        let (input_tx, input_rx) = tokio::sync::mpsc::unbounded_channel();
        let stats = Arc::new(VideoStats::default());
        let quit = Arc::new(AtomicBool::new(false));
        let result = Arc::new(Mutex::new(None));
        let video_options = VideoOptions {
            fullscreen: options.fullscreen,
            screenshot: options.screenshot.clone().map(|path| (path, 300)),
            timings: Some(input_tx.clone()),
            enhance: options.enhance,
        };
        let thread = {
            let (stats, quit, result) = (stats.clone(), quit.clone(), result.clone());
            std::thread::spawn(move || {
                *result.lock().unwrap() = Some(video::run(frames_rx, video_options, stats, quit));
                let _ = closed.send(true);
            })
        };
        let quit_gamepad = Arc::new(AtomicBool::new(false));
        // On a TV the controller talks to the console directly for now.
        #[cfg(windows)]
        {
            let (events, quit) = (input_tx.clone(), quit_gamepad.clone());
            std::thread::spawn(move || crate::gamepad::run(events, quit));
        }
        Self {
            frames,
            stats,
            input_tx,
            input_rx: Arc::new(tokio::sync::Mutex::new(input_rx)),
            quit,
            quit_gamepad,
            thread: Some(thread),
            result,
        }
    }

    /// Closes the window (if it is still open) and reports how its thread ended.
    pub fn close(&mut self) -> Result<()> {
        self.quit.store(true, Ordering::Relaxed);
        self.quit_gamepad.store(true, Ordering::Relaxed);
        // When Windows is ending the process, the window thread is itself
        // waiting for this clean-up to finish, so it cannot be waited for.
        let ending = lifecycle::SHUTDOWN_REQUESTED.load(Ordering::Relaxed);
        if let Some(thread) = self.thread.take().filter(|_| !ending) {
            let _ = thread.join();
        }
        self.result.lock().unwrap().take().unwrap_or(Ok(()))
    }
}
