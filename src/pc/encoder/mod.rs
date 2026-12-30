//! The graphics card's H.264 encoder, set up for the least delay: no pictures
//! held back, no reordering, and complete pictures only when somebody asks
//! for one.

mod amd;
mod windows_encoder;

use amd::AmdEncoder;
use anyhow::Result;
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D};
use windows_encoder::WindowsEncoder;

/// A finished picture.
pub struct Encoded {
    pub data: Vec<u8>,
    /// The time given to `encode`.
    pub taken_at: i64,
    pub keyframe: bool,
    /// How long the encoder had the picture, in units of 100 ns.
    pub encoding: i64,
}

pub enum Encoder {
    Amd(AmdEncoder),
    Windows(WindowsEncoder),
}

impl Encoder {
    /// Starts the fastest encoder this PC has. `deliver` is called with every
    /// finished picture, from the encoder's own thread.
    pub fn start(
        device: &ID3D11Device,
        size: (u32, u32),
        fps: u32,
        kbps: u32,
        deliver: impl FnMut(Encoded) + Send + Clone + 'static,
    ) -> Result<Self> {
        match AmdEncoder::start(device, size, fps, kbps, deliver.clone()) {
            Ok(encoder) => return Ok(Self::Amd(encoder)),
            Err(error) => crate::status!("[encoder] using Windows' interface: {error:#}"),
        }
        Ok(Self::Windows(WindowsEncoder::start(device, size, fps, kbps, deliver)?))
    }

    pub fn has_room(&self) -> bool {
        match self {
            Self::Amd(encoder) => encoder.has_room(),
            Self::Windows(encoder) => encoder.has_room(),
        }
    }

    /// Hands over a picture; it comes out through `deliver` a few milliseconds later.
    pub fn encode(&self, picture: &ID3D11Texture2D, taken_at: i64, fps: u32, keyframe: bool) -> Result<()> {
        match self {
            Self::Amd(encoder) => encoder.encode(picture, taken_at, keyframe),
            Self::Windows(encoder) => encoder.encode(picture, taken_at, fps, keyframe),
        }
    }
}

/// Copies a picture, leaving out the padding some encoders add to reach the
/// asked-for bitrate even when the picture does not need it.
fn without_filler(picture: &[u8]) -> Vec<u8> {
    const FILLER: u8 = 12;
    let mut kept = Vec::with_capacity(picture.len());
    let mut from = 0; // start of what has not been copied yet
    let mut at = 0;
    let mut in_filler = false;
    while at + 3 < picture.len() {
        if picture[at + 2] > 1 {
            at += 3; // no start code can include this byte
            continue;
        }
        if picture[at..at + 3] != [0, 0, 1] {
            at += 1;
            continue;
        }
        // The start code may have one more zero in front.
        let start = if at > from && picture[at - 1] == 0 { at - 1 } else { at };
        if !in_filler {
            kept.extend_from_slice(&picture[from..start]);
        }
        in_filler = picture[at + 3] & 0x1f == FILLER;
        from = start;
        at += 3;
    }
    if !in_filler {
        kept.extend_from_slice(&picture[from..]);
    }
    kept
}

#[cfg(test)]
mod tests {
    use super::without_filler;

    #[test]
    fn padding_is_left_out_and_the_rest_untouched() {
        let slice = [0, 0, 0, 1, 0x41, 7, 0, 0, 3, 1, 9, 0x80];
        let filler = [0, 0, 0, 1, 12, 0xff, 0xff, 0xff, 0x80];
        let short_code = [0, 0, 1, 0x65, 1, 2];
        assert_eq!(without_filler(&slice), slice);
        assert_eq!(without_filler(&[&slice[..], &filler].concat()), slice);
        assert_eq!(without_filler(&[&filler[..], &slice, &filler, &short_code].concat()), [&slice[..], &short_code].concat());
        assert!(without_filler(&[]).is_empty());
    }
}
