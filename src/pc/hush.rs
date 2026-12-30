//! Keeps the PC quiet while its sound is played on the TV, so the game is
//! never heard from two places at once.
//!
//! This is Windows' own mute. A recording of what the PC plays is taken
//! before it, so the TV still gets everything.

use crate::settings;
use anyhow::Result;
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use windows::core::HSTRING;

unsafe fn volume(device: &IMMDevice) -> Result<IAudioEndpointVolume> {
    Ok(unsafe { device.Activate(CLSCTX_ALL, None)? })
}

/// A muted output device. Dropping this lets it be heard again.
pub struct Hush {
    volume: IAudioEndpointVolume,
}

impl Hush {
    /// Mutes the device. `None` if the user has already done so, in which
    /// case it is not ours to undo later.
    ///
    /// # Safety
    /// COM must be initialised on this thread.
    pub unsafe fn begin(device: &IMMDevice, id: &str) -> Result<Option<Self>> {
        unsafe {
            let volume = volume(device)?;
            if volume.GetMute()?.as_bool() {
                return Ok(None);
            }
            // Noted first: should this program be ended by force, its next
            // start undoes the mute.
            settings::update(|s| s.muted_output = Some(id.to_owned()));
            volume.SetMute(true, std::ptr::null())?;
            Ok(Some(Self { volume }))
        }
    }
}

impl Drop for Hush {
    fn drop(&mut self) {
        // SAFETY: a valid interface, used on the thread that made it.
        if let Err(error) = unsafe { self.volume.SetMute(false, std::ptr::null()) } {
            crate::status!("[sound] could not be turned back on: {error}");
            return;
        }
        settings::update(|s| s.muted_output = None);
    }
}

/// Undoes a mute that an earlier run was ended too abruptly to undo.
///
/// # Safety
/// COM must be initialised on this thread.
pub unsafe fn undo_leftover() {
    let Some(id) = settings::get().muted_output else { return };
    let undone: Result<()> = unsafe {
        (|| {
            let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            volume(&devices.GetDevice(&HSTRING::from(id))?)?.SetMute(false, std::ptr::null())?;
            Ok(())
        })()
    };
    match undone {
        Ok(()) => settings::update(|s| s.muted_output = None),
        // The device may just be unplugged: try again next time.
        Err(error) => crate::status!("[sound] an output is still muted from last time: {error:#}"),
    }
}
