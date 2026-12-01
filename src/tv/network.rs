//! Network settings the TV needs that the connection library does not offer.

use std::ffi::c_int;

/// How much arriving data the system should hold for us before we read it.
/// The system grants what it allows, which on this TV is about a megabyte.
const RECEIVE_BUFFER_BYTES: c_int = 4 * 1024 * 1024;

fn socket_option(socket: c_int, option: c_int) -> Option<c_int> {
    let mut value: c_int = 0;
    let mut size = size_of::<c_int>() as libc::socklen_t;
    // SAFETY: `value` and `size` describe a c_int that lives for the call.
    let outcome = unsafe { libc::getsockopt(socket, libc::SOL_SOCKET, option, (&raw mut value).cast(), &mut size) };
    (outcome == 0).then_some(value)
}

/// Enlarges the receive buffer of every UDP socket this program has open.
///
/// A keyframe arrives as a burst of a few hundred packets. The TV's processor
/// does not read them as fast as they come in, and with the system's usual
/// buffer the rest were thrown away before we saw them. That called for
/// another keyframe, which overflowed the buffer again, every few seconds.
///
/// The connection library opens its sockets itself and has no setting for
/// this, so the sockets are found among the program's open files instead.
pub fn make_room_for_bursts() {
    let Ok(open_files) = std::fs::read_dir("/proc/self/fd") else { return };
    let mut granted = None;
    for file in open_files.flatten() {
        let Some(socket) = file.file_name().to_str().and_then(|name| name.parse::<c_int>().ok()) else { continue };
        // Anything that is not a socket fails this question and is skipped.
        if socket_option(socket, libc::SO_TYPE) != Some(libc::SOCK_DGRAM) {
            continue;
        }
        let wanted = RECEIVE_BUFFER_BYTES;
        // SAFETY: the value is a c_int that lives for the call.
        unsafe {
            libc::setsockopt(
                socket,
                libc::SOL_SOCKET,
                libc::SO_RCVBUF,
                (&raw const wanted).cast(),
                size_of::<c_int>() as libc::socklen_t,
            );
        }
        granted = socket_option(socket, libc::SO_RCVBUF).max(granted);
    }
    if let Some(bytes) = granted {
        crate::status!("[webrtc] receive buffer: {} KB", bytes / 1024);
    }
}
