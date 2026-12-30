//! Sends pictures and sound to the TV that is watching, and remembers the
//! last pictures so that parts lost on the way can be sent again.

use super::protocol::{self, ALL_PARTS};
use std::collections::VecDeque;
use std::net::{SocketAddr, UdpSocket};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::Duration;

/// Pictures kept for sending again: about half a second. The TV gives up sooner.
const KEPT_PICTURES: usize = 30;
/// A large picture goes out in bursts of this many parts with a breath in
/// between, so it does not overrun the router's or the TV's buffers.
const BURST: usize = 48;
const BREATH: Duration = Duration::from_micros(500);

pub struct Sender {
    socket: UdpSocket,
    viewer: Mutex<Option<SocketAddr>>,
    sent: Mutex<VecDeque<(u32, Vec<Vec<u8>>)>>,
    next_picture: AtomicU32,
    next_sound: AtomicU32,
    last_sound: Mutex<Vec<u8>>,
    /// Totals for the log.
    pub pictures: AtomicU64,
    pub bytes: AtomicU64,
    pub sent_again: AtomicU64,
    /// Sum of the time from a picture appearing to it being sent, in tenths of a millisecond.
    pub preparation: AtomicU64,
    /// The encoder's part of that.
    pub encoding: AtomicU64,
}

impl Sender {
    pub fn new(socket: UdpSocket) -> Self {
        Self {
            socket,
            viewer: Mutex::new(None),
            sent: Mutex::new(VecDeque::new()),
            next_picture: AtomicU32::new(0),
            next_sound: AtomicU32::new(0),
            last_sound: Mutex::new(Vec::new()),
            pictures: AtomicU64::new(0),
            bytes: AtomicU64::new(0),
            sent_again: AtomicU64::new(0),
            preparation: AtomicU64::new(0),
            encoding: AtomicU64::new(0),
        }
    }

    pub fn set_viewer(&self, viewer: Option<SocketAddr>) {
        *self.viewer.lock().unwrap() = viewer;
        self.sent.lock().unwrap().clear();
    }

    /// Sends an encoded picture. `preparation` is how long it took to get
    /// here, in tenths of a millisecond.
    pub fn send_picture(&self, data: &[u8], timestamp: u32, preparation: u16, keyframe: bool) {
        let Some(viewer) = *self.viewer.lock().unwrap() else { return };
        let number = self.next_picture.fetch_add(1, Ordering::Relaxed);
        let parts = protocol::video(number, timestamp, preparation, keyframe, data);
        for (index, burst) in parts.chunks(BURST).enumerate() {
            if index > 0 {
                std::thread::sleep(BREATH);
            }
            for part in burst {
                // A failure here is the same as a loss on the way.
                let _ = self.socket.send_to(part, viewer);
            }
        }
        self.pictures.fetch_add(1, Ordering::Relaxed);
        self.bytes.fetch_add(data.len() as u64, Ordering::Relaxed);
        self.preparation.fetch_add(u64::from(preparation), Ordering::Relaxed);
        let mut sent = self.sent.lock().unwrap();
        if sent.len() == KEPT_PICTURES {
            sent.pop_front();
        }
        sent.push_back((number, parts));
    }

    pub fn send_again(&self, picture: u32, wanted: &[u16]) {
        let Some(viewer) = *self.viewer.lock().unwrap() else { return };
        let sent = self.sent.lock().unwrap();
        let Some((_, parts)) = sent.iter().find(|(number, _)| *number == picture) else { return };
        let everything = wanted.contains(&ALL_PARTS);
        for (index, part) in parts.iter().enumerate() {
            if everything || wanted.contains(&(index as u16)) {
                let _ = self.socket.send_to(part, viewer);
                self.sent_again.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    /// Sends a packet of sound, and the one before it once more in case it was
    /// lost. Sound is too small for that to matter and cannot wait to be asked for.
    pub fn send_sound(&self, packet: &[u8]) {
        let Some(viewer) = *self.viewer.lock().unwrap() else { return };
        let number = self.next_sound.fetch_add(1, Ordering::Relaxed);
        let datagram = protocol::audio(number, packet);
        let mut last = self.last_sound.lock().unwrap();
        for datagram in [&*last, &datagram].into_iter().filter(|datagram| !datagram.is_empty()) {
            let _ = self.socket.send_to(datagram, viewer);
        }
        *last = datagram;
    }

    pub fn reply(&self, datagram: &[u8], to: SocketAddr) {
        let _ = self.socket.send_to(datagram, to);
    }
}
