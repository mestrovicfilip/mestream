//! The datagrams a TV and a PC exchange. Every datagram starts with the same
//! two letters, a version and a kind; numbers are little-endian.

use super::repair;
#[cfg(windows)]
use std::net::IpAddr;

/// The UDP port a sharing PC listens on.
pub const PORT: u16 = 47_811;
/// Picture bytes per datagram, small enough never to be split on the way.
pub const PART_BYTES: usize = 1200;
/// The TV repeats what it wants this often ...
pub const WISH_EVERY_MS: u64 = 400;
/// ... and the PC stops when it has not heard from the TV for this long.
pub const FORGET_AFTER_MS: u64 = 3_000;
/// Stands for "every part" in a request to send parts again.
pub const ALL_PARTS: u16 = u16::MAX;
/// Most parts one request may name.
const MAX_ASKED: usize = 256;

const MARK: [u8; 3] = [b'M', b'S', 2];
const HEADER: usize = MARK.len() + 1;
pub const VIDEO_HEADER: usize = HEADER + 19;

mod kind {
    pub const FIND: u8 = 0;
    pub const WISH: u8 = 1;
    pub const RESEND: u8 = 2;
    pub const KEYFRAME: u8 = 3;
    pub const STOP: u8 = 4;
    pub const RESTART_WIFI: u8 = 5;
    pub const HERE: u8 = 10;
    pub const VIDEO: u8 = 11;
    pub const AUDIO: u8 = 12;
    pub const REFUSED: u8 = 13;
    pub const WIFI: u8 = 14;
}

/// The stream a TV wants. Sent over and over, so a lost one does not matter
/// and a change made while playing simply shows up in the next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Wish {
    pub height: u16,
    pub kbps: u32,
    pub sound: bool,
}

/// What a TV says to a PC.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    /// Is there a PC here?
    Find,
    Wish(Wish),
    /// These parts of a picture did not arrive.
    Resend { frame: u32, parts: Vec<u16> },
    /// The picture cannot be continued: start over with a complete one.
    Keyframe,
    Stop,
    /// Restart the PC's Wi-Fi card.
    RestartWifi,
}

/// What comes with every part of a picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Part {
    pub frame: u32,
    /// Numbers from `count` on are spare parts (see `repair`).
    pub index: u16,
    /// How many parts the picture itself has.
    pub count: u16,
    /// How many bytes the picture has.
    pub size: u32,
    /// When the picture was taken, on a 90 kHz clock.
    pub timestamp: u32,
    /// From the picture appearing on the PC to it being sent, in tenths of a millisecond.
    pub preparation: u16,
    pub keyframe: bool,
}

/// What a PC says to a TV.
#[derive(Debug, PartialEq, Eq)]
pub enum Reply<'a> {
    Here { name: String },
    Video(Part, &'a [u8]),
    Audio { sequence: u32, packet: &'a [u8] },
    /// The PC will not stream here: this is not its home network, or another
    /// TV is already watching.
    Refused,
    /// The answer to `RestartWifi`: about to happen, or not allowed on the PC.
    Wifi { restarting: bool },
}

fn datagram(kind: u8, capacity: usize) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(HEADER + capacity);
    bytes.extend_from_slice(&MARK);
    bytes.push(kind);
    bytes
}

/// Reads numbers off the front of a datagram; `None` once it runs out.
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
        let (head, rest) = self.0.split_first_chunk::<N>()?;
        self.0 = rest;
        Some(*head)
    }

    fn u8(&mut self) -> Option<u8> {
        self.take::<1>().map(|[byte]| byte)
    }

    fn u16(&mut self) -> Option<u16> {
        self.take().map(u16::from_le_bytes)
    }

    fn u32(&mut self) -> Option<u32> {
        self.take().map(u32::from_le_bytes)
    }
}

/// The kind of one of our datagrams and what follows it.
fn open(datagram: &[u8]) -> Option<(u8, Reader<'_>)> {
    let mut reader = Reader(datagram.strip_prefix(&MARK)?);
    Some((reader.u8()?, reader))
}

impl Request {
    pub fn encode(&self) -> Vec<u8> {
        match self {
            Request::Find => datagram(kind::FIND, 0),
            Request::Wish(wish) => {
                let mut bytes = datagram(kind::WISH, 7);
                bytes.extend_from_slice(&wish.height.to_le_bytes());
                bytes.extend_from_slice(&wish.kbps.to_le_bytes());
                bytes.push(u8::from(wish.sound));
                bytes
            }
            Request::Resend { frame, parts } => {
                let mut bytes = datagram(kind::RESEND, 4 + parts.len() * 2);
                bytes.extend_from_slice(&frame.to_le_bytes());
                for part in parts.iter().take(MAX_ASKED) {
                    bytes.extend_from_slice(&part.to_le_bytes());
                }
                bytes
            }
            Request::Keyframe => datagram(kind::KEYFRAME, 0),
            Request::Stop => datagram(kind::STOP, 0),
            Request::RestartWifi => datagram(kind::RESTART_WIFI, 0),
        }
    }

    pub fn decode(datagram: &[u8]) -> Option<Self> {
        let (kind, mut reader) = open(datagram)?;
        Some(match kind {
            kind::FIND => Request::Find,
            kind::WISH => Request::Wish(Wish {
                height: if reader.u16()? >= 1080 { 1080 } else { 720 },
                kbps: reader.u32()?.clamp(2_000, 40_000),
                sound: reader.u8()? != 0,
            }),
            kind::RESEND => {
                let frame = reader.u32()?;
                let parts = std::iter::from_fn(|| reader.u16()).take(MAX_ASKED).collect();
                Request::Resend { frame, parts }
            }
            kind::KEYFRAME => Request::Keyframe,
            kind::STOP => Request::Stop,
            kind::RESTART_WIFI => Request::RestartWifi,
            _ => return None,
        })
    }
}

pub fn here(name: &str) -> Vec<u8> {
    let mut bytes = datagram(kind::HERE, name.len());
    bytes.extend_from_slice(name.as_bytes());
    bytes
}

pub fn refused() -> Vec<u8> {
    datagram(kind::REFUSED, 0)
}

pub fn wifi(restarting: bool) -> Vec<u8> {
    let mut bytes = datagram(kind::WIFI, 1);
    bytes.push(u8::from(restarting));
    bytes
}

pub fn audio(sequence: u32, packet: &[u8]) -> Vec<u8> {
    let mut bytes = datagram(kind::AUDIO, 4 + packet.len());
    bytes.extend_from_slice(&sequence.to_le_bytes());
    bytes.extend_from_slice(packet);
    bytes
}

/// Cuts an encoded picture into datagrams and adds the spare ones.
pub fn video(frame: u32, timestamp: u32, preparation: u16, keyframe: bool, picture: &[u8]) -> Vec<Vec<u8>> {
    let parts = picture.chunks(PART_BYTES);
    let count = parts.len() as u16;
    let spares = repair::spares(parts.clone());
    parts
        .chain(spares.iter().map(Vec::as_slice))
        .enumerate()
        .map(|(index, part)| {
            let mut bytes = datagram(kind::VIDEO, VIDEO_HEADER - HEADER + part.len());
            bytes.extend_from_slice(&frame.to_le_bytes());
            bytes.extend_from_slice(&(index as u16).to_le_bytes());
            bytes.extend_from_slice(&count.to_le_bytes());
            bytes.extend_from_slice(&(picture.len() as u32).to_le_bytes());
            bytes.extend_from_slice(&timestamp.to_le_bytes());
            bytes.extend_from_slice(&preparation.to_le_bytes());
            bytes.push(u8::from(keyframe));
            bytes.extend_from_slice(part);
            bytes
        })
        .collect()
}

impl<'a> Reply<'a> {
    pub fn decode(datagram: &'a [u8]) -> Option<Self> {
        let (kind, mut reader) = open(datagram)?;
        Some(match kind {
            kind::HERE => {
                // The name ends up on screen: keep it short and printable.
                let name = String::from_utf8_lossy(reader.0);
                Reply::Here { name: name.chars().filter(|c| !c.is_control()).take(40).collect() }
            }
            kind::VIDEO => {
                let part = Part {
                    frame: reader.u32()?,
                    index: reader.u16()?,
                    count: reader.u16()?,
                    size: reader.u32()?,
                    timestamp: reader.u32()?,
                    preparation: reader.u16()?,
                    keyframe: reader.u8()? != 0,
                };
                let (index, count) = (usize::from(part.index), usize::from(part.count));
                let consistent =
                    count > 0 && (part.size as usize).div_ceil(PART_BYTES) == count && reader.0.len() <= PART_BYTES;
                if index >= count + repair::spares_for(count) || !consistent {
                    return None;
                }
                Reply::Video(part, reader.0)
            }
            kind::AUDIO => Reply::Audio { sequence: reader.u32()?, packet: reader.0 },
            kind::REFUSED => Reply::Refused,
            kind::WIFI => Reply::Wifi { restarting: reader.u8()? != 0 },
            _ => return None,
        })
    }
}

/// True for addresses that only exist inside a home or office network.
#[cfg(windows)]
pub fn is_private(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(v4) => v4.is_private() || v4.is_link_local() || v4.is_loopback(),
        IpAddr::V6(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_survive_the_trip() {
        for request in [
            Request::Find,
            Request::Wish(Wish { height: 1080, kbps: 20_000, sound: true }),
            Request::Resend { frame: 77, parts: vec![0, 5, ALL_PARTS] },
            Request::Keyframe,
            Request::Stop,
            Request::RestartWifi,
        ] {
            assert_eq!(Request::decode(&request.encode()), Some(request));
        }
    }

    #[test]
    fn a_picture_is_cut_into_parts_that_describe_themselves() {
        let picture: Vec<u8> = (0..PART_BYTES * 2 + 10).map(|i| i as u8).collect();
        let datagrams = video(9, 1234, 56, true, &picture);
        assert_eq!(datagrams.len(), 4, "three parts and a spare");
        let mut joined = Vec::new();
        for (index, datagram) in datagrams.iter().enumerate() {
            assert!(datagram.len() <= VIDEO_HEADER + PART_BYTES);
            let Some(Reply::Video(part, bytes)) = Reply::decode(datagram) else { panic!("not video") };
            let expected = Part {
                frame: 9,
                index: index as u16,
                count: 3,
                size: picture.len() as u32,
                timestamp: 1234,
                preparation: 56,
                keyframe: true,
            };
            assert_eq!(part, expected);
            if index < 3 {
                joined.extend_from_slice(bytes);
            }
        }
        assert_eq!(joined, picture);
    }

    #[test]
    fn anything_else_on_the_port_is_ignored() {
        assert_eq!(Request::decode(b""), None);
        assert_eq!(Request::decode(b"MS\x02"), None);
        assert_eq!(Request::decode(b"XX\x02\x00"), None);
        assert_eq!(Request::decode(b"MS\x02\x01\x38"), None, "a wish cut short");
        assert_eq!(Reply::decode(b"MS\x02\x0b\x00"), None, "video cut short");
        let mut out_of_range = video(1, 0, 0, false, &[1]).remove(0);
        out_of_range[HEADER + 4] = 9; // part 9 of 1
        assert_eq!(Reply::decode(&out_of_range), None);
    }

    #[test]
    fn a_wish_is_kept_within_what_the_pc_can_do() {
        let wish = Request::Wish(Wish { height: 9999, kbps: u32::MAX, sound: false });
        let within = Request::Wish(Wish { height: 1080, kbps: 40_000, sound: false });
        assert_eq!(Request::decode(&wish.encode()), Some(within));
    }

    #[cfg(windows)]
    #[test]
    fn only_home_addresses_are_private() {
        for home in ["192.168.1.20", "10.0.0.2", "172.16.4.4", "127.0.0.1"] {
            assert!(is_private(home.parse().unwrap()), "{home}");
        }
        for elsewhere in ["8.8.8.8", "26.10.20.30", "172.32.0.1", "2001:db8::1"] {
            assert!(!is_private(elsewhere.parse().unwrap()), "{elsewhere}");
        }
    }
}
