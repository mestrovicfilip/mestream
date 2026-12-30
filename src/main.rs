//! Mestream runs on Windows (handhelds and PCs) and on LG TVs. Signing in,
//! the session and the connection to the console are shared; what shows the
//! picture and plays the sound is separate for each. A Windows PC can also be
//! the one that streams, to a TV on the same network (see `pc`).

// The TV version does not use everything the shared code offers yet.
#![cfg_attr(not(windows), allow(dead_code))]

/// Prints a status line to the terminal and adds it to the start-up screen's
/// log (on the TV: to the log file).
#[macro_export]
macro_rules! status {
    ($($arg:tt)*) => {{
        let line = format!($($arg)*);
        eprintln!("{line}");
        $crate::overlay::log(&line);
        #[cfg(not(windows))]
        $crate::tv::log(&line);
    }};
}

mod app;
mod audio;
mod auth;
mod console;
mod input;
mod lifecycle;
mod options;
mod overlay;
mod pacing;
mod pc;
mod resend;
mod session;
mod settings;
mod store;
mod stream;
mod text;
mod window;
mod xhome;

#[cfg(windows)]
mod gamepad;
#[cfg(windows)]
mod preview;
#[cfg(windows)]
mod video;
#[cfg(windows)]
mod wasapi;

#[cfg(not(windows))]
mod tv;
// The TV's way of showing the picture stands in for the Windows one.
#[cfg(not(windows))]
use tv::video;

use anyhow::Result;
use options::PlayOptions;
use std::sync::atomic::Ordering;

#[cfg(not(windows))]
#[tokio::main]
async fn main() -> Result<()> {
    tv::start()?;
    let result = app::run(PlayOptions::parse(&[], true)?).await;
    lifecycle::CLEANED_UP.store(true, Ordering::Relaxed);
    if let Err(error) = &result {
        status!("[app] stopped: {error:#}");
    }
    result
}

#[cfg(windows)]
const USAGE: &str = "\
mestream - Xbox remote play client

  mestream                       same as `mestream play`
  mestream play [options]        stream the console fullscreen
      --windowed                 use a window instead of fullscreen
      --seconds N                stop after N seconds
      --no-audio                 do not play sound
      --plain                    let the graphics driver convert and scale the picture
      --screenshot FILE.bmp      save one frame, 5 seconds in
    These replace a setting for this run only (the menu changes them for good):
      --1080p                    ask for 1080p instead of 720p
      --bitrate KBPS             video bitrate limit
      --smooth MS                most delay the picture smoothing may add (0 = off)
      --tearing                  show pictures at once instead of waiting for the
                                 display refresh (lowest latency, may tear without VRR)
      --sharpen N                sharpening, 0 (off) to 1
      --saturation N             colour intensity, 1 = unchanged
      --contrast N               contrast, 1 = unchanged
      --pc ADDRESS               show a PC that runs `mestream host` instead of an Xbox
    For testing:
      --test-input               press d-pad right once, 3 seconds in
      --test-drop N              drop the stream once after N seconds
      --test-loss PERCENT        pretend this share of the video packets is lost

  mestream host                  stream this PC's screen and sound to Mestream on a TV
  mestream allow-wifi-restart [off]
                                 let the TV restart this PC's Wi-Fi card, or stop
                                 letting it (run as administrator)

  mestream login                 sign in from the terminal with a Microsoft device code
  mestream logout                forget the stored sign-in
  mestream consoles              list consoles available for remote play
  mestream diagnose              ask the Xbox service what state the consoles are in
  mestream restart-console       restart the console and wait until it is back
  mestream probe [options]       connect without a window and measure the stream
      --seconds N                how long to measure (default 15)
      --dump FILE                save the raw H.264 video to FILE
  mestream decode-file FILE [--screenshot OUT.bmp] [--frame N] [--fullscreen]
                                 play a saved H.264 file through the decoder

While streaming: tap the picture, press Esc, or hold both sticks down to open
the settings menu. View + Menu together act as the Xbox button.
";

#[cfg(windows)]
#[tokio::main]
async fn main() -> Result<()> {
    video::enable_dpi_awareness();
    lifecycle::install_console_handler();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = run_command(&args).await;
    // Anyone waiting to end the process may now do so.
    lifecycle::CLEANED_UP.store(true, Ordering::Relaxed);
    result
}

#[cfg(windows)]
async fn run_command(args: &[String]) -> Result<()> {
    let rest = args.get(1..).unwrap_or_default();
    match args.first().map(String::as_str) {
        None => app::run(PlayOptions::parse(&[], true)?).await,
        Some("play") => app::run(PlayOptions::parse(rest, true)?).await,
        Some("probe") => app::run(PlayOptions::parse(rest, false)?).await,
        Some("host") => {
            app::release_own_console();
            // Runs its own threads and blocks until sharing is stopped.
            tokio::task::spawn_blocking(pc::host::run).await?
        }
        Some(pc::wifi::COMMAND) => pc::wifi::set_allowed(rest.first().is_none_or(|word| word != "off")),
        Some("login") => login().await,
        Some("logout") => {
            store::clear()?;
            println!("Signed out.");
            Ok(())
        }
        Some("consoles") => consoles().await,
        Some("diagnose") => console::print_diagnosis().await,
        Some("restart-console") => {
            // Never closes: there is no window here.
            let (_keep, never_closed) = tokio::sync::watch::channel(false);
            let console_id = settings::get().console_id;
            console::restart_and_wait(&never_closed, console_id.as_deref()).await?;
            println!("The console is back.");
            Ok(())
        }
        Some("decode-file") => preview::run(rest),
        _ => {
            print!("{USAGE}");
            Ok(())
        }
    }
}

#[cfg(windows)]
async fn login() -> Result<()> {
    let http = session::http_client()?;
    let code = auth::begin_login(&http).await?;
    println!("Open {} and enter the code: {}", code.verification_uri, code.user_code);
    println!("Waiting for approval (valid for {} minutes)...", code.expires_in / 60);
    auth::finish_login(&http, &code).await?;
    println!("Signed in. The sign-in is stored encrypted for this Windows user.");
    Ok(())
}

#[cfg(windows)]
async fn consoles() -> Result<()> {
    let http = session::http_client()?;
    let account = auth::sign_in(&http).await?;
    let list = session::service(&http, &account).consoles().await?;
    if list.is_empty() {
        println!("No consoles found. Enable remote features on the Xbox (Settings > Devices & connections > Remote features).");
    }
    for console in list {
        println!(
            "{}  [{}]  power: {}  id: {}",
            console.device_name, console.console_type, console.power_state, console.server_id
        );
    }
    Ok(())
}
