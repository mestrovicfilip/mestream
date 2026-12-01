//! Running a stream: the window, sound, controller and the once-a-second
//! report, until the stream ends.

use super::{Closed, close_leftover_session, choose_console, ensure_signed_in, http_client, negotiate, provision, service, unless_closed};
use crate::options::PlayOptions;
use crate::window::Window;
use crate::xhome::{StreamSession, XHome};
use crate::{audio, auth, input, lifecycle, overlay, settings, store, stream};
use anyhow::Result;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// How a stream ended.
#[derive(Debug, PartialEq, Eq)]
pub enum Ended {
    /// The user left, or the requested time was up.
    Finished,
    /// It stopped by itself (or the machine went to sleep): reconnect.
    Lost,
    /// The user asked for something that needs the stream closed first.
    Requested(overlay::Action),
}

/// Connects and streams until the stream ends. `account` keeps the sign-in
/// between calls so a reconnect does not have to repeat it.
pub async fn connect_and_stream(
    options: &PlayOptions,
    window: Option<&mut Window>,
    closed: &Closed,
    account: &mut Option<auth::Session>,
) -> Result<Ended> {
    let http = http_client()?;
    let started = Instant::now();
    let signed_in = ensure_signed_in(&http, closed, account).await?;
    stream_on_console(options, window, closed, signed_in, &http, started).await
}

async fn stream_on_console(
    options: &PlayOptions,
    window: Option<&mut Window>,
    closed: &Closed,
    account: &auth::Session,
    http: &reqwest::Client,
    started: Instant,
) -> Result<Ended> {
    let api = service(http, account);
    close_leftover_session(http, account).await;

    let consoles = unless_closed(closed, api.consoles()).await?;
    let console = choose_console(&consoles, window.is_some())?;
    crate::status!("[console] {} ({}), power: {}", console.device_name, console.console_type, console.power_state);
    overlay::set_console_name(&console.device_name);
    if window.is_some() && settings::get().console_id.as_deref() != Some(&console.server_id) {
        let id = console.server_id.clone();
        settings::update(|s| s.console_id = Some(id));
    }

    let session = provision(&api, console, account, http, closed).await?;
    crate::status!("[session] console ready ({} ms since start)", started.elapsed().as_millis());
    let result = run_stream(options, &api, &session, started, window, closed).await;
    match session.stop().await {
        Ok(()) => store::clear_session(),
        // Leave the record: the next launch will try again.
        Err(e) => crate::status!("[session] could not stop the session cleanly: {e}"),
    }
    lifecycle::SESSION_CLOSED.store(true, Ordering::Relaxed);
    result
}

/// Raises the given flags when dropped, so helper threads stop however the
/// stream function is left.
struct StopOnDrop(Vec<Arc<AtomicBool>>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        for flag in &self.0 {
            flag.store(true, Ordering::Relaxed);
        }
    }
}

/// Tells the overlay a stream is running for as long as this lives.
struct Streaming;

impl Streaming {
    fn begin() -> Self {
        overlay::set_streaming(true);
        Self
    }
}

impl Drop for Streaming {
    fn drop(&mut self) {
        overlay::set_streaming(false);
    }
}

/// Watchdog: how late does a 5 ms timer fire? Large values mean the async
/// runtime itself stalled, which would explain a stutter the network cannot.
fn watch_runtime_lag() -> (Arc<AtomicU64>, tokio::task::JoinHandle<()>) {
    let lag_us = Arc::new(AtomicU64::new(0));
    let lag = lag_us.clone();
    let task = tokio::spawn(async move {
        loop {
            let before = Instant::now();
            tokio::time::sleep(Duration::from_millis(5)).await;
            let late = before.elapsed().saturating_sub(Duration::from_millis(5));
            lag.fetch_max(late.as_micros() as u64, Ordering::Relaxed);
        }
    });
    (lag_us, task)
}

/// Presses d-pad right once, three seconds in (`--test-input`).
fn send_test_input(pad_events: tokio::sync::mpsc::UnboundedSender<input::InputEvent>) {
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(3)).await;
        let mut pad = input::GamepadState { buttons: input::button::DPAD_RIGHT, ..Default::default() };
        let _ = pad_events.send(input::InputEvent::Pad(pad));
        tokio::time::sleep(Duration::from_millis(100)).await;
        pad.buttons = 0;
        let _ = pad_events.send(input::InputEvent::Pad(pad));
        crate::status!("[test] sent d-pad right");
    });
}

/// Running totals from the last report, to turn counters into per-second rates.
#[derive(Default)]
struct Totals {
    bytes: u64,
    frames: u64,
    packets: u64,
    presented: u64,
    latency_us: u64,
    cadence_us: u64,
}

/// Prints the once-a-second measurement line and feeds the on-screen statistics.
struct Reporter {
    last: Totals,
    video: Arc<crate::window::VideoStats>,
    audio: Arc<audio::AudioStats>,
    runtime_lag_us: Arc<AtomicU64>,
    with_window: bool,
}

impl Reporter {
    fn report(&mut self, second: u64, s: &stream::Stats) {
        let now = Totals {
            bytes: s.video_bytes.load(Ordering::Relaxed),
            frames: s.video_frames.load(Ordering::Relaxed),
            packets: s.video_packets.load(Ordering::Relaxed),
            presented: self.video.presented.load(Ordering::Relaxed),
            latency_us: self.video.latency_us.load(Ordering::Relaxed),
            cadence_us: self.video.cadence_error_us.load(Ordering::Relaxed),
        };
        let megabits = (now.bytes - self.last.bytes) as f64 * 8.0 / 1e6;
        let mut line = format!(
            "{second:>3}s  video {megabits:>6.2} Mbit/s  {:>3} fps  max gap {:>5.1} ms  {:>4} pkt/s  keyframes {}  lost {}  audio pkts {}",
            now.frames - self.last.frames,
            s.video_max_gap_us.swap(0, Ordering::Relaxed) as f64 / 1000.0,
            now.packets - self.last.packets,
            s.video_keyframes.load(Ordering::Relaxed),
            s.video_lost.load(Ordering::Relaxed),
            s.audio_packets.load(Ordering::Relaxed),
        );
        line += &format!("  runtime lag {:.1} ms", self.runtime_lag_us.swap(0, Ordering::Relaxed) as f64 / 1000.0);
        if self.with_window {
            let shown = now.presented - self.last.presented;
            let per_frame_ms = |total_us: u64| total_us as f64 / shown.max(1) as f64 / 1000.0;
            let delay_ms = per_frame_ms(now.latency_us - self.last.latency_us);
            line += &format!(
                "  | shown {shown:>3} fps  skipped {}  receive-to-screen {delay_ms:.2} ms (smoothing {:.1})  cadence error {:.2} ms",
                self.video.skipped.load(Ordering::Relaxed),
                self.video.smoothing_us.load(Ordering::Relaxed) as f64 / 1000.0,
                per_frame_ms(now.cadence_us - self.last.cadence_us),
            );
            line += &format!(
                "  | audio played {:.1} s  peak {:.3}  waiting {} ms (reserve {})  underruns {}  caught up {} ms",
                self.audio.played_frames.load(Ordering::Relaxed) as f64 / 48000.0,
                f64::from(self.audio.peak_milli.swap(0, Ordering::Relaxed)) / 1000.0,
                self.audio.buffered_ms.load(Ordering::Relaxed),
                self.audio.reserve_ms.load(Ordering::Relaxed),
                self.audio.underruns.load(Ordering::Relaxed),
                self.audio.skipped_frames.load(Ordering::Relaxed) / 48,
            );
            overlay::set_stats(format!("{shown} fps   {megabits:.1} Mbit/s   {delay_ms:.1} ms"));
        }
        println!("{line}");
        // The TV has no terminal: keep the measurements in its log file.
        #[cfg(not(windows))]
        crate::tv::log(&line);
        self.last = now;
    }

    /// Packets counted since the previous report.
    fn packets_since_last(&self, s: &stream::Stats) -> u64 {
        s.video_packets.load(Ordering::Relaxed) - self.last.packets
    }
}

async fn run_stream(
    options: &PlayOptions,
    api: &XHome,
    session: &StreamSession<'_>,
    started: Instant,
    window: Option<&mut Window>,
    closed: &Closed,
) -> Result<Ended> {
    let mut sink = stream::VideoSink { dump: options.dump.clone(), frames: None, audio: None };
    let (video_stats, pad_events, input_queue) = match window.as_deref() {
        Some(window) => {
            sink.frames = Some(window.frames.clone());
            (window.stats.clone(), window.input_tx.clone(), window.input_rx.clone())
        }
        None => {
            let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
            (Arc::new(crate::window::VideoStats::default()), tx, Arc::new(tokio::sync::Mutex::new(rx)))
        }
    };
    // Input meant for an earlier stream must not be replayed into this one.
    if let Ok(mut queue) = input_queue.try_lock() {
        while queue.try_recv().is_ok() {}
    }

    let audio_stats = Arc::new(audio::AudioStats::default());
    let quit_audio = Arc::new(AtomicBool::new(false));
    let _stop_audio = StopOnDrop(vec![quit_audio.clone()]);
    let mut audio_thread = None;
    if window.is_some() && options.audio {
        let (tx, rx) = std::sync::mpsc::channel();
        sink.audio = Some(tx);
        let (stats, quit) = (audio_stats.clone(), quit_audio.clone());
        audio_thread = Some(std::thread::spawn(move || {
            if let Err(e) = audio::run(rx, stats, quit) {
                crate::status!("[audio] disabled: {e:#}");
            }
        }));
    }
    if options.test_input {
        send_test_input(pad_events);
    }

    crate::status!("[webrtc] negotiating");
    let stream = stream::Stream::new(api.resolution(), sink, input_queue).await?;
    negotiate(&stream, session, closed).await?;
    crate::status!("[webrtc] connected ({} ms since start)", started.elapsed().as_millis());

    let _streaming = Streaming::begin();
    let (runtime_lag_us, lag_watchdog) = watch_runtime_lag();
    let mut reporter = Reporter {
        // The window's counters keep running across reconnects: start from where they are.
        last: Totals {
            presented: video_stats.presented.load(Ordering::Relaxed),
            latency_us: video_stats.latency_us.load(Ordering::Relaxed),
            cadence_us: video_stats.cadence_error_us.load(Ordering::Relaxed),
            ..Totals::default()
        },
        video: video_stats,
        audio: audio_stats,
        runtime_lag_us,
        with_window: window.is_some(),
    };

    let mut ticker = tokio::time::interval(Duration::from_secs(1));
    ticker.tick().await;
    let mut last_keepalive = Instant::now();
    let mut window_closed = closed.clone();
    let mut ended = Ended::Finished;
    let mut silent_seconds = 0;
    lifecycle::SUSPEND_REQUESTED.store(false, Ordering::Relaxed);
    'stream: for second in 1..=options.seconds {
        loop {
            tokio::select! {
                _ = ticker.tick() => break,
                _ = tokio::signal::ctrl_c() => break 'stream,
                _ = window_closed.wait_for(|c| *c) => break 'stream,
                _ = tokio::time::sleep(Duration::from_millis(100)) => {
                    if lifecycle::SUSPEND_REQUESTED.swap(false, Ordering::Relaxed) {
                        crate::status!("[power] going to sleep, closing the session");
                        ended = Ended::Lost;
                        break 'stream;
                    }
                    if let Some(action) = overlay::take_action() {
                        ended = Ended::Requested(action);
                        break 'stream;
                    }
                    if reporter.video.failed.swap(false, Ordering::Relaxed) {
                        crate::status!("[video] the picture stopped, opening the stream again");
                        ended = Ended::Lost;
                        break 'stream;
                    }
                }
            }
        }
        static DROPPED_ONCE: AtomicBool = AtomicBool::new(false);
        if options.test_drop == Some(second) && !DROPPED_ONCE.swap(true, Ordering::Relaxed) {
            crate::status!("[test] simulating a lost stream");
            ended = Ended::Lost;
            break;
        }
        silent_seconds = if reporter.packets_since_last(&stream.stats) == 0 { silent_seconds + 1 } else { 0 };
        if silent_seconds >= 4 {
            crate::status!("[webrtc] no video for 4 seconds");
            ended = Ended::Lost;
            break;
        }
        reporter.report(second, &stream.stats);
        if last_keepalive.elapsed() > Duration::from_secs(30) {
            last_keepalive = Instant::now();
            if let Err(e) = session.keepalive().await {
                crate::status!("[session] keepalive failed: {e}");
            }
        }
    }

    lag_watchdog.abort();
    stream.close().await;
    quit_audio.store(true, Ordering::Relaxed);
    if let Some(thread) = audio_thread {
        let _ = thread.join();
    }
    // The window stays open: the caller either closes it or connects again into it.
    Ok(ended)
}
