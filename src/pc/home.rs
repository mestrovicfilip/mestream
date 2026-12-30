//! Keeps sharing at home. There is no sign-in between the TV and the PC, so
//! on a hotel's or a café's network anyone could watch. The network the first
//! TV connects from is remembered as home, and requests that arrive over any
//! other network are turned down until the user says otherwise.

use crate::settings;
use std::net::{IpAddr, SocketAddr};
use windows::Win32::NetworkManagement::IpHelper::{
    ConvertInterfaceIndexToLuid, ConvertInterfaceLuidToGuid, GetBestInterface,
};
use windows::Win32::NetworkManagement::Ndis::NET_LUID_LH;
use windows::Win32::Networking::NetworkListManager::{INetworkConnection, INetworkListManager, NetworkListManager};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use windows::core::GUID;

/// The network card Windows would use to reach the address.
unsafe fn adapter_towards(address: IpAddr) -> Option<GUID> {
    let IpAddr::V4(address) = address else { return None };
    unsafe {
        let mut index = 0;
        // The address goes in as it travels on the network.
        if GetBestInterface(u32::from_ne_bytes(address.octets()), &mut index) != 0 {
            return None;
        }
        let mut luid = NET_LUID_LH::default();
        let mut adapter = GUID::zeroed();
        ConvertInterfaceIndexToLuid(index, &mut luid).ok().ok()?;
        ConvertInterfaceLuidToGuid(&luid, &mut adapter).ok().ok()?;
        Some(adapter)
    }
}

/// Windows' own identifier for the network that leads to the address. It
/// tells two networks apart even if both hand out the same addresses.
fn network_towards(address: IpAddr) -> Option<String> {
    // SAFETY: plain COM calls; the caller's thread has COM initialised.
    unsafe {
        let adapter = adapter_towards(address)?;
        let networks: INetworkListManager = CoCreateInstance(&NetworkListManager, None, CLSCTX_ALL).ok()?;
        let connections = networks.GetNetworkConnections().ok()?;
        loop {
            let mut connection: [Option<INetworkConnection>; 1] = [None];
            connections.Next(&mut connection, None).ok()?;
            let connection = connection[0].take()?;
            if connection.GetAdapterId().ok()? == adapter {
                return Some(format!("{:?}", connection.GetNetwork().ok()?.GetNetworkId().ok()?));
            }
        }
    }
}

/// Whether a TV at this address may watch. The first one ever settles which
/// network is home.
pub fn is_home(tv: SocketAddr) -> bool {
    if tv.ip().is_loopback() {
        return true; // this very PC, for testing
    }
    let Some(network) = network_towards(tv.ip()) else { return false };
    match settings::get().home_network {
        Some(home) => home == network,
        None => {
            settings::update(|s| s.home_network = Some(network));
            true
        }
    }
}

/// Lets the next TV that connects decide anew which network is home.
pub fn forget() {
    settings::update(|s| s.home_network = None);
}
