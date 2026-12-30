//! The TV's window thread: hands pictures to the hardware decoder, draws the
//! overlay over them and listens to the remote. It stands in for the Windows
//! renderer, so the rest of the program does not care which one it talks to.

use super::canvas::SdlCanvas;
use super::decoder::Decoder;
use super::sdl::{Event, Sdl, key};
use crate::input::{self, FrameTiming, InputEvent};
use crate::overlay::{self, Nav, Painter, Scene};
use crate::pacing::VideoPacer;
use crate::stream::AccessUnit;
use crate::window::{VideoOptions, VideoStats};
use crate::{lifecycle, settings};
use anyhow::{Result, bail};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

/// The start-up screen fades out over this long once there is video.
const LOADER_FADE_SECONDS: f32 = 0.6;
/// The overlay is redrawn this often; the video underneath has its own pace.
const OVERLAY_FRAME: Duration = Duration::from_millis(33);
/// A picture due further ahead than this is shown at once: the timing has gone wrong.
const LONGEST_HOLD_MS: f64 = 100.0;

/// What a key of the remote means while the overlay is up.
fn navigation(code: i32) -> Option<Nav> {
    Some(match code {
        key::UP => Nav::Up,
        key::DOWN => Nav::Down,
        key::LEFT => Nav::Left,
        key::RIGHT => Nav::Right,
        key::RETURN | key::KEYPAD_ENTER => Nav::Accept,
        key::BACK | key::ESCAPE | key::BACKSPACE => Nav::Back,
        key::RED => Nav::PreviousTab,
        key::GREEN => Nav::NextTab,
        _ => return None,
    })
}

fn handle_key(code: i32) {
    match navigation(code) {
        Some(nav) if overlay::wants_input() => overlay::navigate(nav),
        // With only the picture on screen, OK or Back brings up the menu.
        Some(Nav::Accept | Nav::Back) => overlay::open_menu(),
        Some(_) => {}
        None => crate::status!("[remote] key {code} does nothing"),
    }
}

/// The decoder for the stream that is running, and when its video started.
#[derive(Default)]
struct Playing {
    decoder: Option<Decoder>,
    first_video_at: Option<Instant>,
}

impl Playing {
    /// Starts over, for a new stream.
    fn stop(&mut self) {
        *self = Self::default();
    }

    /// Hands one picture to the decoder, starting the decoder if need be.
    fn show(&mut self, unit: &AccessUnit, stats: &VideoStats) -> Result<()> {
        if self.decoder.is_none() {
            let height = settings::get().resolution as i32;
            self.decoder = Some(Decoder::open(super::APP_ID, height * 16 / 9, height)?);
        }
        let decoder = self.decoder.as_ref().expect("opened above");
        if decoder.has_failed() {
            bail!("the TV stopped the decoder");
        }
        // One still waiting now has already been there for a whole picture's time.
        if let Some(waiting) = decoder.waiting_pictures() {
            let waiting = waiting.max(0) as u64;
            stats.tv_waiting.fetch_add(waiting, Ordering::Relaxed);
            stats.tv_waiting_known.fetch_add(1, Ordering::Relaxed);
            stats.tv_waiting_most.fetch_max(waiting, Ordering::Relaxed);
        }
        decoder.feed(&unit.data, decoder.clock_ms())?;
        if self.first_video_at.is_none() {
            self.first_video_at = Some(Instant::now());
            overlay::end_reconnect();
        }
        Ok(())
    }

    /// How much of the start-up screen is still showing, 1 (all) to 0.
    fn loader(&self) -> f32 {
        let Some(since) = self.first_video_at else { return 1.0 };
        let fade = (since.elapsed().as_secs_f32() / LOADER_FADE_SECONDS).clamp(0.0, 1.0);
        (1.0 - fade) * (1.0 - fade)
    }
}

/// Runs until the app is asked to close or the sender side of `frames` is
/// dropped. Call from a dedicated thread.
pub fn run(
    frames: Receiver<AccessUnit>,
    options: VideoOptions,
    stats: Arc<VideoStats>,
    quit: Arc<AtomicBool>,
) -> Result<()> {
    let sdl = Rc::new(Sdl::open()?);
    let (width, height) = sdl.size();
    overlay::set_surface(width as f32, height as f32);
    let mut painter = Painter::new(SdlCanvas::new(sdl.clone()));
    let mut playing = Playing::default();
    let mut smoothing_ms = f64::from(settings::get().smoothing_ms);
    let mut pacer = VideoPacer::new(smoothing_ms);
    let mut last_paint: Option<Instant> = None;
    let mut overlay_on_screen = true;

    loop {
        while let Some(event) = sdl.next_event() {
            match event {
                Event::Quit => return Ok(()),
                Event::Key(code) => handle_key(code),
                Event::Click(x, y) => overlay::tap(x as f32, y as f32, width as f32, height as f32),
            }
        }
        let leaving = quit.load(Ordering::Relaxed)
            || overlay::quit_requested()
            || lifecycle::SHUTDOWN_REQUESTED.load(Ordering::Relaxed);
        if leaving {
            return Ok(());
        }

        match frames.recv_timeout(Duration::from_millis(4)) {
            Ok(unit) => {
                let wanted_ms = f64::from(settings::get().smoothing_ms);
                if wanted_ms != smoothing_ms {
                    smoothing_ms = wanted_ms;
                    pacer = VideoPacer::new(smoothing_ms);
                }
                // Pictures arrive in bursts; hold each until its slot in the
                // console's steady rhythm so they are shown evenly.
                let show_at_ms = pacer.schedule(input::instant_ms(unit.arrival), unit.rtp_timestamp);
                stats.smoothing_us.store((pacer.delay_ms() * 1000.0) as u64, Ordering::Relaxed);
                let hold_ms = show_at_ms - input::now_ms();
                if hold_ms > 0.0 && hold_ms < LONGEST_HOLD_MS {
                    std::thread::sleep(Duration::from_secs_f64(hold_ms / 1000.0));
                }

                match playing.show(&unit, &stats) {
                    Ok(()) => {
                        stats.decoded.fetch_add(1, Ordering::Relaxed);
                        stats.presented.fetch_add(1, Ordering::Relaxed);
                        stats.latency_us.fetch_add(unit.arrival.elapsed().as_micros() as u64, Ordering::Relaxed);
                    }
                    // The decoder cannot carry on with this stream. A new
                    // stream starts with a complete picture and a new decoder.
                    Err(error) => {
                        crate::status!("[video] {error:#}");
                        stats.failed.store(true, Ordering::Relaxed);
                        playing.stop();
                    }
                }
                // The console wants to hear how each picture fared. Without
                // these reports it takes the client for gone and hangs up
                // after about a minute.
                if let Some(timings) = &options.timings {
                    let arrival_ms = input::instant_ms(unit.arrival) as u32;
                    let now_ms = input::now_ms() as u32;
                    let _ = timings.send(InputEvent::Frame(FrameTiming {
                        server_data_key: unit.rtp_timestamp,
                        first_packet_arrival_ms: arrival_ms,
                        submitted_ms: arrival_ms,
                        decoded_ms: now_ms,
                        rendered_ms: now_ms,
                    }));
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                if overlay::reconnecting() {
                    pacer = VideoPacer::new(smoothing_ms); // new stream, new clock
                    playing.stop();
                }
            }
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
        }

        if last_paint.is_some_and(|at| at.elapsed() < OVERLAY_FRAME) {
            continue;
        }
        last_paint = Some(Instant::now());
        // Without video, or with a prompt up, the overlay is the whole screen.
        let clear = playing.first_video_at.is_none() || overlay::prompt_shown();
        let scene = Scene { clear, loader: if clear { 1.0 } else { playing.loader() } };
        let drew = painter.paint(width as f32, height as f32, &scene)?;
        if !drew && overlay_on_screen {
            // Nothing to draw any more: make the window see-through again.
            sdl.wipe(0.0, 0.0, 0.0, 0.0);
            sdl.show();
        }
        overlay_on_screen = drew;
    }
}
