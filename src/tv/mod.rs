//! Mestream on an LG TV (webOS).
//!
//! This first version shows the picture and plays the sound: it signs in,
//! has the console start a stream and hands every picture to the TV's
//! hardware decoder. There is no menu and no controller support yet; a
//! controller connected straight to the console keeps working.

mod decoder;
mod libs;
pub mod sound;
mod window;

use crate::session::{self, Closed};
use crate::input::{FrameTiming, InputEvent};
use crate::stream::{self, AccessUnit, InputQueue};
use crate::pacing::VideoPacer;
use crate::{audio, auth, input, settings, store};
use anyhow::{Context, Result};
use std::fs::File;
use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const APP_ID: &str = "com.mestapps.mestream";
/// The most delay the picture smoothing may add. A TV on a wireless network
/// gets its pictures in bursts, so this is more generous than on a handheld.
const MAX_SMOOTHING_MS: f64 = 40.0;
/// A picture due further ahead than this is shown at once: the timing has gone wrong.
const LONGEST_HOLD_MS: f64 = 100.0;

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

/// What the picture thread measured since it was last asked.
#[derive(Default)]
struct Shown {
    pictures: AtomicU64,
    refused: AtomicU64,
    /// Time pictures spent between arriving from the network and being handed
    /// to the decoder, added up, in microseconds.
    waited_us: AtomicU64,
    longest_wait_us: AtomicU64,
    /// The delay the smoothing currently adds, in microseconds.
    smoothing_us: AtomicU64,
}

/// Owns the window and the decoder: hands over pictures as they arrive and
/// notices when the TV asks the app to close.
///
/// The window opens at once, before there is anything to show: the TV closes
/// a program that has not put up a window a few seconds after starting it.
/// The decoder starts with the first picture.
fn show_pictures(
    frames: Receiver<AccessUnit>,
    size: (u32, u32),
    shown: Arc<Shown>,
    timings: tokio::sync::mpsc::UnboundedSender<InputEvent>,
    close: tokio::sync::watch::Sender<bool>,
) {
    // The TV only shows a program's video while that program has a window in front.
    let mut window = match window::Window::open() {
        Ok(window) => Some(window),
        Err(error) => {
            crate::status!("[video] no window ({error:#}); the picture may stay hidden");
            None
        }
    };
    let mut decoder = None;
    let mut pacer = VideoPacer::new(MAX_SMOOTHING_MS);
    let mut last_clear = Instant::now();
    loop {
        match frames.recv_timeout(Duration::from_millis(50)) {
            Ok(unit) => {
                if decoder.is_none() {
                    match decoder::Decoder::open(APP_ID, size.0 as i32, size.1 as i32) {
                        Ok(opened) => decoder = Some(opened),
                        Err(error) => {
                            crate::status!("[video] {error:#}");
                            let _ = close.send(true);
                            return;
                        }
                    }
                }
                let Some(decoder) = decoder.as_ref() else { continue };
                // Pictures arrive in bursts; hold each until its slot in the
                // console's steady rhythm so they are shown evenly.
                let show_at_ms = pacer.schedule(input::instant_ms(unit.arrival), unit.rtp_timestamp);
                shown.smoothing_us.store((pacer.delay_ms() * 1000.0) as u64, Ordering::Relaxed);
                let hold_ms = show_at_ms - input::now_ms();
                if hold_ms > 0.0 && hold_ms < LONGEST_HOLD_MS {
                    std::thread::sleep(Duration::from_secs_f64(hold_ms / 1000.0));
                }
                let waited = unit.arrival.elapsed().as_micros() as u64;
                shown.waited_us.fetch_add(waited, Ordering::Relaxed);
                shown.longest_wait_us.fetch_max(waited, Ordering::Relaxed);
                let handed_over = decoder.feed(&unit.data, decoder.clock_ms());
                // The console wants to hear how each picture fared. Without
                // these reports it takes the client for gone and hangs up
                // after about a minute.
                let arrival_ms = input::instant_ms(unit.arrival) as u32;
                let now_ms = input::now_ms() as u32;
                let _ = timings.send(InputEvent::Frame(FrameTiming {
                    server_data_key: unit.rtp_timestamp,
                    first_packet_arrival_ms: arrival_ms,
                    submitted_ms: arrival_ms,
                    decoded_ms: now_ms,
                    rendered_ms: now_ms,
                }));
                match handed_over {
                    Ok(()) => shown.pictures.fetch_add(1, Ordering::Relaxed),
                    Err(error) => {
                        if shown.refused.fetch_add(1, Ordering::Relaxed) < 3 {
                            crate::status!("[video] the decoder refused a picture: {error:#}");
                        }
                        0
                    }
                };
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        if let Some(open) = window.as_mut() {
            if open.wants_to_close() {
                crate::status!("[video] closed from the remote");
                let _ = close.send(true);
                break;
            }
            // Until there is a picture the window is a plain dark colour, so it
            // is clear the app is running. After that it is kept see-through,
            // so the video under it stays visible.
            if last_clear.elapsed() > Duration::from_millis(500) {
                last_clear = Instant::now();
                open.fill(if decoder.is_some() { window::CLEAR } else { window::WAITING });
            }
        }
    }
}

/// Signs in with the stored sign-in, or walks through a new one. Without a
/// sign-in screen yet, the code to enter is written to the log.
async fn sign_in(http: &reqwest::Client) -> Result<auth::Session> {
    match auth::sign_in(http).await {
        Err(error) if error.is::<auth::NotSignedIn>() => {}
        other => return other,
    }
    let code = auth::begin_login(http).await?;
    crate::status!("[auth] SIGN IN: open {} and enter the code {}", code.verification_uri, code.user_code);
    auth::finish_login(http, &code).await?;
    crate::status!("[auth] approved");
    auth::sign_in(http).await
}

/// Becomes true when the TV asks the program to stop.
fn closed_on_signal(close: tokio::sync::watch::Sender<bool>) -> Result<()> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut terminate = signal(SignalKind::terminate())?;
    tokio::spawn(async move {
        terminate.recv().await;
        crate::status!("[app] asked to stop");
        let _ = close.send(true);
    });
    Ok(())
}

async fn stream(
    http: &reqwest::Client,
    account: &auth::Session,
    closed: &Closed,
    frames: std::sync::mpsc::Sender<AccessUnit>,
    reports: InputQueue,
    shown: &Shown,
) -> Result<()> {
    let started = Instant::now();
    let api = session::service(http, account);
    session::close_leftover_session(http, account).await;

    let consoles = session::unless_closed(closed, api.consoles()).await?;
    let console = session::choose_console(&consoles, false)?;
    crate::status!("[console] {} ({}), power: {}", console.device_name, console.console_type, console.power_state);
    let streaming = session::provision(&api, console, account, http, closed).await?;
    crate::status!("[session] console ready ({} ms since start)", started.elapsed().as_millis());

    let outcome = watch(&api, &streaming, closed, frames, reports, shown, started).await;
    match streaming.stop().await {
        Ok(()) => store::clear_session(),
        Err(error) => crate::status!("[session] could not stop the session cleanly: {error}"),
    }
    outcome
}

/// Connects, then reports once a second until the app is closed or the stream dies.
async fn watch(
    api: &crate::xhome::XHome,
    streaming: &crate::xhome::StreamSession<'_>,
    closed: &Closed,
    frames: std::sync::mpsc::Sender<AccessUnit>,
    reports: InputQueue,
    shown: &Shown,
    started: Instant,
) -> Result<()> {
    let (packets, incoming) = std::sync::mpsc::channel();
    let sound = Arc::new(audio::AudioStats::default());
    let quiet = Arc::new(AtomicBool::new(false));
    let sound_thread = {
        let (sound, quiet) = (sound.clone(), quiet.clone());
        std::thread::spawn(move || {
            if let Err(error) = audio::run(incoming, sound, quiet) {
                crate::status!("[audio] disabled: {error:#}");
            }
        })
    };
    let sink = stream::VideoSink { dump: None, frames: Some(frames), audio: Some(packets) };
    crate::status!("[webrtc] negotiating");
    let connection = stream::Stream::new(api.resolution(), sink, reports).await?;
    session::negotiate(&connection, streaming, closed).await?;
    crate::status!("[webrtc] connected ({} ms since start)", started.elapsed().as_millis());

    let mut closed = closed.clone();
    let mut ticker = tokio::time::interval(Duration::from_secs(1));
    ticker.tick().await;
    let (mut second, mut silent_seconds, mut last_bytes, mut last_packets) = (0u64, 0, 0u64, 0u64);
    let mut last_keepalive = Instant::now();
    loop {
        tokio::select! {
            _ = ticker.tick() => {}
            _ = closed.wait_for(|closed| *closed) => break,
        }
        second += 1;
        let stats = &connection.stats;
        let (bytes, packets) = (stats.video_bytes.load(Ordering::Relaxed), stats.video_packets.load(Ordering::Relaxed));
        let pictures = shown.pictures.swap(0, Ordering::Relaxed);
        let waited = shown.waited_us.swap(0, Ordering::Relaxed) as f64 / pictures.max(1) as f64 / 1000.0;
        crate::status!(
            "{second:>3}s  video {:>5.2} Mbit/s  shown {pictures:>3} fps  max gap {:>5.1} ms  receive-to-decoder {waited:.2} ms (longest {:.1}, smoothing {:.1})  lost {}  refused {}  | audio waiting {} ms (reserve {})  underruns {}",
            (bytes - last_bytes) as f64 * 8.0 / 1e6,
            stats.video_max_gap_us.swap(0, Ordering::Relaxed) as f64 / 1000.0,
            shown.longest_wait_us.swap(0, Ordering::Relaxed) as f64 / 1000.0,
            shown.smoothing_us.load(Ordering::Relaxed) as f64 / 1000.0,
            stats.video_lost.load(Ordering::Relaxed),
            shown.refused.load(Ordering::Relaxed),
            sound.buffered_ms.load(Ordering::Relaxed),
            sound.reserve_ms.load(Ordering::Relaxed),
            sound.underruns.load(Ordering::Relaxed),
        );
        silent_seconds = if packets == last_packets { silent_seconds + 1 } else { 0 };
        (last_bytes, last_packets) = (bytes, packets);
        if silent_seconds >= 4 {
            crate::status!("[webrtc] no video for 4 seconds");
            break;
        }
        if last_keepalive.elapsed() > Duration::from_secs(30) {
            last_keepalive = Instant::now();
            if let Err(error) = streaming.keepalive().await {
                crate::status!("[session] keepalive failed: {error}");
            }
        }
    }
    connection.close().await;
    quiet.store(true, Ordering::Relaxed);
    let _ = sound_thread.join();
    Ok(())
}

pub async fn run() -> Result<()> {
    open_log();
    crate::status!("mestream {} on webOS", env!("CARGO_PKG_VERSION"));
    // The TV is a big screen on a wired or fast wireless network: ask for the full picture.
    settings::override_with(|settings| settings.resolution = 1080);

    let (close, closed) = tokio::sync::watch::channel(false);
    closed_on_signal(close.clone())?;
    let (frames, incoming) = std::sync::mpsc::channel();
    let shown = Arc::new(Shown::default());
    // Only picture reports travel this way for now: there is no controller
    // support yet, a controller talks to the console directly.
    let (timings, reports) = tokio::sync::mpsc::unbounded_channel();
    let reports: InputQueue = Arc::new(tokio::sync::Mutex::new(reports));
    let pictures = {
        let (shown, size) = (shown.clone(), (1920, 1080));
        std::thread::spawn(move || show_pictures(incoming, size, shown, timings, close))
    };

    let outcome = async {
        let http = session::http_client()?;
        let account = session::unless_closed(&closed, sign_in(&http)).await.context("signing in")?;
        crate::status!("[auth] signed in");
        stream(&http, &account, &closed, frames, reports, &shown).await
    }
    .await;
    // Dropping the last sender above ends the picture thread.
    let _ = pictures.join();
    match &outcome {
        Ok(()) => crate::status!("[app] finished"),
        Err(error) => crate::status!("[app] stopped: {error:#}"),
    }
    outcome
}
