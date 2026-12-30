//! The parts of a streaming session every platform shares: signing in,
//! finding the console, having it provisioned and connecting to it.

use crate::text::text;
use crate::xhome::{Console, Resolution, StreamSession, XHome};
use crate::{auth, settings, store, stream};
use anyhow::{Result, anyhow};
use std::time::{Duration, Instant};
use webrtc::peer_connection::peer_connection_state::RTCPeerConnectionState;

mod play;
pub use play::{Ended, connect_and_stream, stream_from_pc};

/// Becomes true when the window is closed or the process is being ended.
pub type Closed = tokio::sync::watch::Receiver<bool>;

/// Something the user has to settle before a stream can start.
#[derive(Debug, PartialEq, Eq)]
pub enum Need {
    /// Several consoles and none chosen yet.
    ConsoleChoice,
    /// The account has no console set up for remote play.
    Console,
}

impl std::fmt::Display for Need {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Need::ConsoleChoice => "there are several consoles on this account and none has been chosen",
            Need::Console => "no console is registered for remote play",
        })
    }
}

impl std::error::Error for Need {}

#[cfg(windows)]
pub fn http_client() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder().timeout(Duration::from_secs(20)).build()?)
}

/// Off Windows there is no system TLS to lean on: the program brings its own
/// encryption and its own list of trusted certificate authorities.
#[cfg(not(windows))]
pub fn http_client() -> Result<reqwest::Client> {
    // Fails only if a provider is already installed, which is fine.
    let _ = rustls::crypto::ring::default_provider().install_default();
    let trusted = webpki_root_certs::TLS_SERVER_ROOT_CERTS
        .iter()
        .filter_map(|certificate| reqwest::Certificate::from_der(certificate).ok());
    Ok(reqwest::Client::builder().timeout(Duration::from_secs(20)).tls_certs_only(trusted).build()?)
}

/// Runs a step of connecting, giving up at once if the window was closed.
pub async fn unless_closed<T>(closed: &Closed, step: impl Future<Output = Result<T>>) -> Result<T> {
    let mut closed = closed.clone();
    tokio::select! {
        result = step => result,
        _ = closed.wait_for(|c| *c) => Err(anyhow!("the window was closed")),
    }
}

fn resolution() -> Resolution {
    if settings::get().resolution == 1080 { Resolution::P1080 } else { Resolution::P720 }
}

/// The streaming service for a signed-in account.
pub fn service(http: &reqwest::Client, account: &auth::Session) -> XHome {
    XHome::new(http.clone(), account.base_uri.clone(), account.gs_token.clone(), resolution())
}

/// Signs in unless `account` already holds a sign-in from earlier.
pub async fn ensure_signed_in<'a>(
    http: &reqwest::Client,
    closed: &Closed,
    account: &'a mut Option<auth::Session>,
) -> Result<&'a auth::Session> {
    if account.is_none() {
        let started = Instant::now();
        crate::status!("[auth] signing in");
        *account = Some(unless_closed(closed, auth::sign_in(http)).await?);
        crate::status!("[auth] signed in ({} ms)", started.elapsed().as_millis());
    }
    Ok(account.as_ref().expect("signed in above"))
}

/// Closes a session that an earlier launch left open because it died without
/// the chance to. The console would otherwise stay "in use" until it timed out.
pub async fn close_leftover_session(http: &reqwest::Client, account: &auth::Session) {
    let Some((base_uri, path)) = store::leftover_session() else { return };
    // The record is only ever replayed against the service we signed in to.
    if base_uri == account.base_uri {
        match service(http, account).delete_session(&path).await {
            Ok(()) => crate::status!("[session] closed a session left over from last time"),
            Err(_) => crate::status!("[session] last time's session had already ended"),
        }
    }
    store::clear_session();
}

/// The console to play on: the remembered one, or the only one there is.
pub fn choose_console(consoles: &[Console], may_ask: bool) -> Result<&Console> {
    let remembered = settings::get().console_id;
    let found = remembered.and_then(|id| consoles.iter().find(|c| c.server_id == id));
    match (found, consoles) {
        (Some(console), _) => Ok(console),
        (None, []) => Err(Need::Console.into()),
        (None, [only]) => Ok(only),
        // Without a window there is nobody to ask.
        (None, [first, ..]) if !may_ask => Ok(first),
        (None, _) => Err(Need::ConsoleChoice.into()),
    }
}

/// Asks the console for a session and waits until it is ready to connect.
/// The Xbox service sometimes cannot reach the console on the first try (it
/// is still waking up or re-registering); that clears up within seconds.
pub async fn provision<'a>(
    api: &'a XHome,
    console: &Console,
    account: &auth::Session,
    http: &reqwest::Client,
    closed: &Closed,
) -> Result<StreamSession<'a>> {
    const ATTEMPTS: u32 = 4;
    for attempt in 1..=ATTEMPTS {
        let session = unless_closed(closed, api.start(&console.server_id)).await?;
        store::save_session(&account.base_uri, session.path());
        let ready = unless_closed(closed, session.wait_provisioned(|| account.transfer_token(http))).await;
        let Err(error) = ready else { return Ok(session) };
        if session.stop().await.is_ok() {
            store::clear_session();
        }
        let unreachable = format!("{error:#}").contains("WNSError");
        if !unreachable || *closed.borrow() {
            return Err(error);
        }
        if attempt == ATTEMPTS {
            return Err(error.context(text().console_unreachable));
        }
        crate::status!("[session] console not reachable yet, retrying ({}/{ATTEMPTS})", attempt + 1);
        unless_closed(closed, async {
            tokio::time::sleep(Duration::from_secs(4)).await;
            Ok(())
        })
        .await?;
    }
    unreachable!("the last attempt returns")
}

async fn wait_until_connected(stream: &stream::Stream) -> Result<()> {
    let mut state = stream.state();
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            match *state.borrow_and_update() {
                RTCPeerConnectionState::Connected => return Ok(()),
                RTCPeerConnectionState::Failed | RTCPeerConnectionState::Closed => {
                    return Err(anyhow!("WebRTC connection to the console failed"));
                }
                _ => {}
            }
            if state.changed().await.is_err() {
                return Err(anyhow!("WebRTC connection closed unexpectedly"));
            }
        }
    })
    .await
    .map_err(|_| anyhow!("timed out connecting to the console over the network"))?
}

/// Agrees the connection with the console and waits until it is up.
pub async fn negotiate(stream: &stream::Stream, session: &StreamSession<'_>, closed: &Closed) -> Result<()> {
    let offer = stream.create_offer(settings::get().bitrate_kbps).await?;
    let answer = unless_closed(closed, session.exchange_sdp(&offer)).await?;
    stream.set_answer(answer).await?;
    let local = unless_closed(closed, stream.local_candidates()).await?;
    let remote = unless_closed(closed, session.exchange_ice(local)).await?;
    stream.add_remote_candidates(remote).await?;
    wait_until_connected(stream).await?;
    #[cfg(not(windows))]
    crate::tv::network::make_room_for_bursts();
    Ok(())
}
