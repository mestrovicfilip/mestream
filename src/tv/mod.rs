//! Mestream on an LG TV (webOS).
//!
//! Signing in, choosing a console, streaming and the settings menu are the
//! same code as on Windows. What is different lives here: pictures go to the
//! TV's hardware decoder, the overlay is drawn with SDL, sound plays through
//! SDL, and the remote control does the pointing. There is no controller
//! support yet; a controller connected straight to the console keeps working.

mod canvas;
mod decoder;
mod libs;
pub mod network;
mod sdl;
pub mod sound;
pub mod video;

use crate::{lifecycle, store};
use anyhow::Result;
use std::fs::File;
use std::io::Write;
use std::sync::Mutex;
use std::sync::atomic::Ordering;
use std::time::Instant;

pub const APP_ID: &str = "com.mestapps.mestream";

static LOG: Mutex<Option<(File, Instant)>> = Mutex::new(None);

/// Adds a line to the log file, with the seconds since the program started.
/// The TV has no terminal to print to.
pub fn log(line: &str) {
    if let Ok(mut log) = LOG.lock()
        && let Some((file, started)) = log.as_mut()
    {
        let _ = writeln!(file, "{:>7.1}  {line}", started.elapsed().as_secs_f32());
    }
}

fn open_log() {
    let file = store::dir().ok().and_then(|folder| File::create(folder.join("mestream.log")).ok());
    if let Ok(mut log) = LOG.lock() {
        *log = file.map(|file| (file, Instant::now()));
    }
}

/// Sets up what the TV version needs before the app proper starts: the log
/// file, and leaving cleanly when the TV asks the program to stop.
pub fn start() -> Result<()> {
    use tokio::signal::unix::{SignalKind, signal};
    open_log();
    crate::status!("mestream {} on webOS", env!("CARGO_PKG_VERSION"));
    let mut terminate = signal(SignalKind::terminate())?;
    tokio::spawn(async move {
        terminate.recv().await;
        crate::status!("[app] asked to stop");
        lifecycle::SHUTDOWN_REQUESTED.store(true, Ordering::Relaxed);
    });
    Ok(())
}
