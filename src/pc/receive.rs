//! The receiving end: finds sharing PCs, asks one for its stream and hands
//! the pictures and sound to the same threads that play an Xbox stream.

use super::assembler::Assembler;
use super::protocol::{PORT, Reply, Request, WISH_EVERY_MS, Wish};
use crate::settings;
use crate::stream::{AccessUnit, Stats, VideoSink};
use crate::text::text;
use anyhow::{Context, Result, bail};
use bytes::Bytes;
use std::io::ErrorKind;
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// A PC on this network that is sharing its screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pc {
    pub name: String,
    pub address: SocketAddr,
}

/// True for the ways a read can come back empty-handed that are no reason to stop.
fn is_harmless(kind: ErrorKind) -> bool {
    // Windows reports a refused earlier send as an error of the next read.
    matches!(kind, ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::ConnectionReset | ErrorKind::Interrupted)
}

/// Looks for sharing PCs. Keep it and call `look` until satisfied.
pub struct Finder {
    socket: UdpSocket,
    asked: Option<Instant>,
    found: Vec<Pc>,
}

impl Finder {
    pub fn new() -> Result<Self> {
        let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).context("no network")?;
        socket.set_broadcast(true)?;
        socket.set_nonblocking(true)?;
        Ok(Self { socket, asked: None, found: Vec::new() })
    }

    /// Asks again if it is time to, and returns every PC that has answered so far.
    pub fn look(&mut self) -> &[Pc] {
        if self.asked.is_none_or(|at| at.elapsed() > Duration::from_millis(500)) {
            self.asked = Some(Instant::now());
            // Fails while the network is still coming up; the next call tries again.
            let _ = self.socket.send_to(&Request::Find.encode(), (Ipv4Addr::BROADCAST, PORT));
        }
        let mut datagram = [0u8; 256];
        while let Ok((size, address)) = self.socket.recv_from(&mut datagram) {
            if let Some(Reply::Here { name }) = Reply::decode(&datagram[..size])
                && !self.found.iter().any(|pc| pc.name == name)
            {
                self.found.push(Pc { name, address });
            }
        }
        &self.found
    }
}

/// Has the PC restart its Wi-Fi card. Keeps asking for a while, because the
/// reason to want this is a network that loses things.
pub fn restart_wifi(address: SocketAddr) -> Result<()> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).context("no network")?;
    socket.connect(address).context("could not reach the PC")?;
    socket.set_read_timeout(Some(Duration::from_millis(300)))?;
    let begun = Instant::now();
    let mut datagram = [0u8; 2048];
    while begun.elapsed() < Duration::from_secs(8) {
        let _ = socket.send(&Request::RestartWifi.encode());
        while let Ok(size) = socket.recv(&mut datagram) {
            match Reply::decode(&datagram[..size]) {
                Some(Reply::Wifi { restarting: true }) => return Ok(()),
                Some(Reply::Wifi { restarting: false }) => bail!(text().wifi_not_allowed),
                Some(Reply::Refused) => bail!(text().pc_refused),
                _ => {}
            }
        }
    }
    bail!(text().pc_silent)
}

/// The stream as the settings ask for it.
fn wish() -> Wish {
    let s = settings::get();
    Wish { height: s.resolution as u16, kbps: s.bitrate_kbps, sound: s.pc_sound }
}

/// What only a PC stream can tell about itself.
#[derive(Default)]
pub struct PcStats {
    /// Sum over the received pictures of the time the PC took to capture and encode, in microseconds.
    pub preparation_us: AtomicU64,
    /// Pictures made whole with spare parts.
    pub repaired: AtomicU64,
    /// The PC said no.
    pub refused: AtomicBool,
}

/// A running stream from a PC. Dropping it tells the PC to stop.
pub struct Receiver {
    pub stats: Arc<Stats>,
    pub pc_stats: Arc<PcStats>,
    quit: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Receiver {
    pub fn start(address: SocketAddr, sink: VideoSink) -> Result<Self> {
        let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).context("no network")?;
        socket.connect(address).context("could not reach the PC")?;
        // The TV holds back too little by itself (see `tv::network`).
        #[cfg(not(windows))]
        crate::tv::network::make_room_for_bursts();
        let stats = Arc::new(Stats::default());
        let pc_stats = Arc::new(PcStats::default());
        let quit = Arc::new(AtomicBool::new(false));
        let thread = {
            let (stats, pc_stats, quit) = (stats.clone(), pc_stats.clone(), quit.clone());
            std::thread::spawn(move || {
                let mut intake = Intake { socket, sink, stats, pc_stats, assembler: Assembler::default(), heard: None };
                if let Err(error) = intake.run(&quit) {
                    crate::status!("[pc] receiving stopped: {error:#}");
                }
                let _ = intake.socket.send(&Request::Stop.encode());
            })
        };
        Ok(Self { stats, pc_stats, quit, thread: Some(thread) })
    }
}

impl Drop for Receiver {
    fn drop(&mut self) {
        self.quit.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct Intake {
    socket: UdpSocket,
    sink: VideoSink,
    stats: Arc<Stats>,
    pc_stats: Arc<PcStats>,
    assembler: Assembler,
    /// Number of the last sound packet passed on.
    heard: Option<u32>,
}

impl Intake {
    fn run(&mut self, quit: &AtomicBool) -> Result<()> {
        let mut datagram = [0u8; 2048];
        let mut wished: Option<(Instant, Wish)> = None;
        let mut last_picture = Instant::now();
        while !quit.load(Ordering::Relaxed) {
            // Repeated often, and at once when a setting changes.
            let now_wished = wish();
            let current = wished.is_some_and(|(at, before)| {
                before == now_wished && at.elapsed() < Duration::from_millis(WISH_EVERY_MS)
            });
            if !current {
                wished = Some((Instant::now(), now_wished));
                let _ = self.socket.send(&Request::Wish(now_wished).encode());
            }

            // Wake up soon when something is missing, to ask for it in time.
            let wait = if self.assembler.has_gaps() { 2 } else { 20 };
            self.socket.set_read_timeout(Some(Duration::from_millis(wait)))?;
            match self.socket.recv(&mut datagram) {
                Ok(size) => {
                    if !self.take(&datagram[..size], &mut last_picture) {
                        return Ok(()); // the window was closed
                    }
                }
                Err(error) if is_harmless(error.kind()) => {}
                Err(error) => return Err(error.into()),
            }
            for request in self.assembler.requests(Instant::now()) {
                let _ = self.socket.send(&request.encode());
            }
            self.stats.video_lost.store(self.assembler.lost, Ordering::Relaxed);
            self.pc_stats.repaired.store(self.assembler.repaired, Ordering::Relaxed);
        }
        Ok(())
    }

    /// Handles one datagram. False when there is nobody left to play for.
    fn take(&mut self, datagram: &[u8], last_picture: &mut Instant) -> bool {
        match Reply::decode(datagram) {
            Some(Reply::Video(part, bytes)) => {
                self.stats.video_packets.fetch_add(1, Ordering::Relaxed);
                self.stats.video_bytes.fetch_add(bytes.len() as u64, Ordering::Relaxed);
                for picture in self.assembler.add(part, bytes, Instant::now()) {
                    let gap = last_picture.elapsed().as_micros() as u64;
                    *last_picture = Instant::now();
                    self.stats.video_max_gap_us.fetch_max(gap, Ordering::Relaxed);
                    self.stats.video_frames.fetch_add(1, Ordering::Relaxed);
                    self.stats.video_keyframes.fetch_add(u64::from(picture.keyframe), Ordering::Relaxed);
                    let preparation_us = u64::from(picture.preparation) * 100;
                    self.pc_stats.preparation_us.fetch_add(preparation_us, Ordering::Relaxed);
                    let unit = AccessUnit {
                        data: picture.data,
                        arrival: picture.arrival,
                        rtp_timestamp: picture.timestamp,
                    };
                    if self.sink.frames.as_ref().is_some_and(|frames| frames.send(unit).is_err()) {
                        return false;
                    }
                }
            }
            Some(Reply::Audio { sequence, packet }) => {
                self.stats.audio_packets.fetch_add(1, Ordering::Relaxed);
                // Sound that was overtaken comes too late to be played.
                if self.heard.is_none_or(|heard| sequence > heard) {
                    self.heard = Some(sequence);
                    if let Some(audio) = &self.sink.audio {
                        let _ = audio.send(Bytes::copy_from_slice(packet));
                    }
                }
            }
            Some(Reply::Refused) => self.pc_stats.refused.store(true, Ordering::Relaxed),
            Some(Reply::Here { .. } | Reply::Wifi { .. }) | None => {}
        }
        true
    }
}
