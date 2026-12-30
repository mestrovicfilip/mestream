//! `mestream host`: waits for a TV and streams the screen to it.
//!
//! Nothing is captured until a TV asks, so sharing costs nothing while no one
//! is watching. One thread listens to the network; the picture and the sound
//! each get their own for as long as they are wanted.

use super::capture::{Screen, clock};
use super::encoder::Encoder;
use super::protocol::{self, FORGET_AFTER_MS, PORT, Request, Wish};
use super::sender::Sender;
use super::{home, hush, loopback, tray, wifi};
use crate::lifecycle;
use crate::text::{fill, text};
use anyhow::{Result, bail};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::Win32::Media::timeBeginPeriod;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use windows::Win32::System::Power::{
    ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED, SetThreadExecutionState,
};
use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST};

const FPS: u32 = 60;
/// All times here are in units of 100 ns, like the capture clock.
const MILLISECOND: i64 = 10_000;
const FRAME: i64 = 10_000_000 / FPS as i64;
/// A screen that stands still is sent again this often. It sharpens what the
/// last change left blurry and shows the TV that the PC is still there.
const STILL: i64 = 50 * MILLISECOND;

/// The Wi-Fi card is not restarted again this soon.
const WIFI_REST: Duration = Duration::from_secs(20);

/// Decides when a new picture of the screen is sent. Only the average is held
/// to `FPS`, and no picture is ever kept waiting for its turn: that delay
/// would stay for good, because a screen's rhythm never quite catches up with
/// ours. A picture that comes too soon is left for the next one to replace.
struct Rhythm {
    turn: i64,
}

impl Rhythm {
    /// How far ahead of an even rhythm a picture may be. With less than a
    /// whole picture's worth, a leftover would make the next one late too.
    const SLACK: i64 = FRAME;
    /// A picture nothing replaced (the last of a movement) is sent after this.
    const LEFTOVER: i64 = FRAME * 6 / 5;

    /// When to send a picture that has just appeared.
    fn send_at(&self, now: i64) -> i64 {
        if now >= self.turn { now } else { now + Self::LEFTOVER }
    }

    fn sent(&mut self, now: i64) {
        self.turn = self.turn.max(now - Self::SLACK) + FRAME;
    }
}

/// A picture of the screen that is to be sent.
#[derive(Clone, Copy)]
struct Waiting {
    taken_at: i64,
    send_at: i64,
}

/// A thread that runs until told to stop.
struct Worker {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Worker {
    fn start(work: impl FnOnce(&AtomicBool) + Send + 'static) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        Self { stop, thread: Some(std::thread::spawn(move || work(&flag))) }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The TV that is watching.
struct Viewer {
    address: SocketAddr,
    heard: Instant,
    wish: Wish,
    keyframe: Arc<AtomicBool>,
    picture: Worker,
    sound: Option<Worker>,
}

fn start_picture(sender: &Arc<Sender>, wish: Wish, keyframe: &Arc<AtomicBool>) -> Worker {
    let (sender, keyframe) = (sender.clone(), keyframe.clone());
    Worker::start(move |stop| {
        while !stop.load(Ordering::Relaxed) {
            if let Err(error) = stream_screen(&sender, wish, &keyframe, stop) {
                // The lock screen or a change of graphics mode: it passes.
                crate::status!("[screen] {error:#}");
                std::thread::sleep(Duration::from_millis(500));
            }
        }
    })
}

fn start_sound(sender: &Arc<Sender>, wish: Wish) -> Option<Worker> {
    let sender = sender.clone();
    wish.sound.then(|| {
        Worker::start(move |stop| {
            if let Err(error) = loopback::run(&sender, stop) {
                crate::status!("[sound] not sent: {error:#}");
            }
        })
    })
}

impl Viewer {
    fn welcome(sender: &Arc<Sender>, address: SocketAddr, wish: Wish) -> Self {
        sender.set_viewer(Some(address));
        let keyframe = Arc::new(AtomicBool::new(true));
        let picture = start_picture(sender, wish, &keyframe);
        Self { address, heard: Instant::now(), wish, picture, keyframe, sound: start_sound(sender, wish) }
    }

    /// Changes only what the TV now wants differently.
    fn grant(&mut self, sender: &Arc<Sender>, wish: Wish) {
        self.heard = Instant::now();
        if (wish.height, wish.kbps) != (self.wish.height, self.wish.kbps) {
            // Stop the old one first: the graphics card may only have one encoder to give.
            self.picture = Worker::start(|_| {});
            self.keyframe.store(true, Ordering::Relaxed);
            self.picture = start_picture(sender, wish, &self.keyframe);
        }
        if wish.sound != self.wish.sound {
            self.sound = start_sound(sender, wish);
        }
        self.wish = wish;
    }
}

/// Captures, encodes and sends until `stop` is set or something breaks.
fn stream_screen(sender: &Arc<Sender>, wish: Wish, keyframe: &AtomicBool, stop: &AtomicBool) -> Result<()> {
    // SAFETY: plain settings for this thread.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
        // The PC must not doze off while someone plays on it from another room.
        SetThreadExecutionState(ES_CONTINUOUS | ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED);
    }
    let height = u32::from(wish.height);
    let size = (height * 16 / 9, height);
    let mut screen = Screen::open(size)?;
    let encoder = {
        let sender = sender.clone();
        Encoder::start(&screen.device, size, FPS, wish.kbps, move |picture| {
            let timestamp = (picture.taken_at * 9 / 1000) as u32; // 90 kHz
            let preparation = ((clock() - picture.taken_at) / 1000).clamp(0, i64::from(u16::MAX)) as u16;
            sender.encoding.fetch_add(picture.encoding as u64 / 1000, Ordering::Relaxed);
            sender.send_picture(&picture.data, timestamp, preparation, picture.keyframe);
        })?
    };
    crate::status!("[screen] streaming {}x{} at up to {} Mbit/s", size.0, size.1, wish.kbps / 1000);
    keyframe.store(true, Ordering::Relaxed);

    let mut waiting: Option<Waiting> = None;
    let mut last_sent = clock();
    let mut rhythm = Rhythm { turn: last_sent };
    while !stop.load(Ordering::Relaxed) {
        let now = clock();
        if waiting.is_none() && (now - last_sent >= STILL || keyframe.load(Ordering::Relaxed)) {
            waiting = Some(Waiting { taken_at: now, send_at: now });
        }
        if let Some(Waiting { taken_at, .. }) = waiting.filter(|w| now >= w.send_at)
            && encoder.has_room()
            && let Some(picture) = screen.picture()?
        {
            encoder.encode(&picture, taken_at, FPS, keyframe.swap(false, Ordering::Relaxed))?;
            waiting = None;
            last_sent = now;
            rhythm.sent(now);
            continue;
        }
        let until = waiting.map_or(last_sent + STILL, |w| w.send_at);
        let patience = ((until - now) / MILLISECOND).clamp(1, 50) as u32;
        if let Some(taken_at) = screen.wait_for_change(patience)? {
            waiting = Some(Waiting { taken_at, send_at: rhythm.send_at(clock()) });
        }
    }
    Ok(())
}

/// Counters at the last line in the log, to turn totals into rates.
#[derive(Default)]
struct Logged {
    pictures: u64,
    bytes: u64,
    preparation: u64,
    encoding: u64,
}

impl Logged {
    fn line(&mut self, sender: &Sender, seconds: f64) -> String {
        let pictures = sender.pictures.load(Ordering::Relaxed);
        let bytes = sender.bytes.load(Ordering::Relaxed);
        let preparation = sender.preparation.load(Ordering::Relaxed);
        let encoding = sender.encoding.load(Ordering::Relaxed);
        let count = pictures - self.pictures;
        let each = |tenths: u64| tenths as f64 / count.max(1) as f64 / 10.0;
        let line = format!(
            "{:.0} fps  {:.1} Mbit/s  screen-to-network {:.1} ms (encoder {:.1})  sent again {}",
            count as f64 / seconds,
            (bytes - self.bytes) as f64 * 8.0 / 1e6 / seconds,
            each(preparation - self.preparation),
            each(encoding - self.encoding),
            sender.sent_again.load(Ordering::Relaxed),
        );
        *self = Self { pictures, bytes, preparation, encoding };
        line
    }
}

/// The name other devices show for this PC.
fn pc_name() -> String {
    std::env::var("COMPUTERNAME").unwrap_or_else(|_| "PC".to_owned())
}

/// Runs until the user stops sharing.
pub fn run() -> Result<()> {
    let t = text();
    let Ok(socket) = UdpSocket::bind((IpAddr::V4(Ipv4Addr::UNSPECIFIED), PORT)) else {
        tray::alert(t.already_sharing);
        bail!("port {PORT} is taken");
    };
    socket.set_read_timeout(Some(Duration::from_millis(200)))?;
    let sender = Arc::new(Sender::new(socket.try_clone()?));
    // SAFETY: COM for this thread (`home` needs it) and finer timers for all.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        timeBeginPeriod(1);
        hush::undo_leftover();
    }
    tray::start();
    // The icon needs a moment to appear before it can say anything.
    std::thread::sleep(Duration::from_millis(300));
    tray::set_status(t.host_waiting, true);

    let mut viewer: Option<Viewer> = None;
    let mut logged = Logged::default();
    let mut logged_at = Instant::now();
    let mut turned_down: Option<Instant> = None;
    let mut wifi_restarted: Option<Instant> = None;
    let mut datagram = [0u8; 2048];
    while !tray::QUIT.load(Ordering::Relaxed) && !lifecycle::SHUTDOWN_REQUESTED.load(Ordering::Relaxed) {
        if tray::NEW_HOME.swap(false, Ordering::Relaxed) {
            home::forget();
            tray::set_status(t.host_waiting, true);
        }
        let received = socket.recv_from(&mut datagram);
        let forgotten = |v: &Viewer| v.heard.elapsed() > Duration::from_millis(FORGET_AFTER_MS);
        if viewer.as_ref().is_some_and(forgotten) {
            leave(&mut viewer, &sender);
        }
        if viewer.is_some() && logged_at.elapsed() > Duration::from_secs(5) {
            println!("{}", logged.line(&sender, logged_at.elapsed().as_secs_f64()));
            logged_at = Instant::now();
        }

        let Ok((length, from)) = received else { continue };
        let Some(request) = Request::decode(&datagram[..length]) else { continue };
        if !protocol::is_private(from.ip()) {
            continue;
        }
        let watching = viewer.as_ref().is_some_and(|v| v.address == from);
        match request {
            Request::Find => sender.reply(&protocol::here(&pc_name()), from),
            Request::Wish(wish) if watching => {
                if let Some(viewer) = &mut viewer {
                    viewer.grant(&sender, wish);
                }
            }
            Request::Wish(wish) => {
                // The same TV on a new connection takes over from its old one.
                let taken = viewer.as_ref().is_some_and(|v| v.address.ip() != from.ip());
                if taken || !home::is_home(from) {
                    sender.reply(&protocol::refused(), from);
                    // The TV keeps asking; say it once in a while.
                    if !taken && turned_down.is_none_or(|at| at.elapsed() > Duration::from_secs(30)) {
                        turned_down = Some(Instant::now());
                        tray::set_status(t.host_not_home, true);
                    }
                    continue;
                }
                // The old connection's threads end before the new ones begin.
                drop(viewer.take());
                viewer = Some(Viewer::welcome(&sender, from, wish));
                logged = Logged::default();
                logged.line(&sender, 1.0);
                logged_at = Instant::now();
                tray::set_status(&fill(t.host_streaming, &from.ip().to_string()), true);
            }
            Request::Resend { frame, parts } if watching => sender.send_again(frame, &parts),
            Request::Keyframe if watching => {
                if let Some(viewer) = &viewer {
                    viewer.keyframe.store(true, Ordering::Relaxed);
                }
            }
            Request::Stop if watching => leave(&mut viewer, &sender),
            Request::RestartWifi => {
                let taken = viewer.as_ref().is_some_and(|v| v.address.ip() != from.ip());
                if taken || !home::is_home(from) {
                    sender.reply(&protocol::refused(), from);
                    continue;
                }
                // The TV repeats itself until it hears an answer: answer
                // every time, but restart once.
                let begun = wifi_restarted.is_some_and(|at| at.elapsed() < WIFI_REST);
                let restarting = begun || wifi::is_allowed();
                sender.reply(&protocol::wifi(restarting), from);
                if !restarting {
                    tray::set_status(t.host_wifi_asked, true);
                } else if !begun {
                    wifi_restarted = Some(Instant::now());
                    restart_wifi(&sender, from);
                }
            }
            _ => {}
        }
    }
    drop(viewer);
    tray::remove();
    Ok(())
}

/// Restarts the Wi-Fi card once the TV has had a chance to hear that it will.
fn restart_wifi(sender: &Sender, tv: SocketAddr) {
    for _ in 0..5 {
        std::thread::sleep(Duration::from_millis(60));
        sender.reply(&protocol::wifi(true), tv);
    }
    std::thread::sleep(Duration::from_millis(200));
    match wifi::restart() {
        Ok(()) => tray::set_status(text().host_wifi_restarting, true),
        Err(error) => crate::status!("[wifi] not restarted: {error:#}"),
    }
}

fn leave(viewer: &mut Option<Viewer>, sender: &Sender) {
    *viewer = None;
    sender.set_viewer(None);
    tray::set_status(text().host_waiting, false);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Ten seconds of a screen that refreshes at `hertz`, starting at an
    /// awkward moment. Returns (pictures sent per second, longest wait in ms
    /// once it has had 0.3 s to settle).
    fn play(hertz: f64) -> (f64, f64) {
        let mut rhythm = Rhythm { turn: 0 };
        rhythm.sent(0);
        rhythm.sent(rhythm.turn); // no slack left
        let period = 1e7 / hertz;
        let (mut count, mut longest) = (0, 0);
        let mut waiting: Option<(i64, i64)> = None;
        for tick in 0..(hertz * 10.0) as i64 {
            let now = (tick as f64 * period) as i64 + 1000;
            if let Some((shown, send_at)) = waiting.take().filter(|(_, send_at)| *send_at < now) {
                if shown > 300 * MILLISECOND {
                    longest = longest.max(send_at - shown);
                }
                rhythm.sent(send_at);
                count += 1;
            }
            match rhythm.send_at(now) {
                at if at == now => {
                    rhythm.sent(now);
                    count += 1;
                }
                at => waiting = Some((now, at)),
            }
        }
        (count as f64 / 10.0, longest as f64 / 1e4)
    }

    #[test]
    fn pictures_go_out_as_they_appear_and_no_more_than_the_tv_can_show() {
        for hertz in [30.0, 40.0, 45.0, 50.0, 59.94, 60.0, 90.0, 120.0, 144.0] {
            let (sent, longest_wait_ms) = play(hertz);
            assert_eq!(longest_wait_ms, 0.0, "nothing waits at {hertz} Hz");
            assert!(sent <= 60.3, "{sent} a second at {hertz} Hz");
            assert!(sent >= hertz.min(58.0) - 0.5, "only {sent} a second at {hertz} Hz");
        }
    }
}
