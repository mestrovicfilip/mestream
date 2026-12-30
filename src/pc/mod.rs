//! Streaming a Windows PC's screen and sound to a TV over the home network.
//!
//! The PC runs `mestream host` and waits. The TV asks the network who is
//! there, the user picks a PC, and the PC sends its picture and sound for as
//! long as the TV keeps asking. There is no server in between, no account and
//! nothing to set up. In return the PC only answers on the home network (see
//! `home`), and only to addresses that belong to a private network.
//!
//! Controllers stay connected to the PC, so nothing but these requests
//! travels the other way.

mod assembler;
pub mod protocol;
pub mod receive;
mod repair;

#[cfg(windows)]
mod capture;
#[cfg(windows)]
mod encoder;
#[cfg(windows)]
mod home;
#[cfg(windows)]
pub mod host;
#[cfg(windows)]
mod hush;
#[cfg(windows)]
mod loopback;
#[cfg(windows)]
mod sender;
#[cfg(windows)]
mod tray;
#[cfg(windows)]
pub mod wifi;
