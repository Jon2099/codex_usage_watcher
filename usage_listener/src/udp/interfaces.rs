use std::net::Ipv4Addr;

use anyhow::{Context, Result};
use if_addrs::IfAddr;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PhysicalInterface {
    pub name: String,
    pub index: u32,
    pub address: Ipv4Addr,
    pub netmask: Ipv4Addr,
    pub broadcast: Ipv4Addr,
}

impl PhysicalInterface {
    pub fn contains(&self, address: Ipv4Addr) -> bool {
        same_subnet(self.address, address, self.netmask)
    }
}

pub fn enumerate_physical_ipv4() -> Result<Vec<PhysicalInterface>> {
    let mut result = Vec::new();
    for interface in if_addrs::get_if_addrs().context("failed to enumerate network interfaces")? {
        let IfAddr::V4(address) = interface.addr else {
            continue;
        };
        let Some(index) = interface.index else {
            continue;
        };
        if address.prefixlen == 0
            || address.prefixlen > 30
            || address.ip.is_loopback()
            || address.ip.is_unspecified()
            || address.ip.is_multicast()
            || address.ip.is_link_local()
            || is_known_virtual_name(&interface.name)
            || !is_physical_interface(index, &interface.name)
        {
            continue;
        }

        let broadcast = Ipv4Addr::from(u32::from(address.ip) | !u32::from(address.netmask));
        let candidate = PhysicalInterface {
            name: interface.name,
            index,
            address: address.ip,
            netmask: address.netmask,
            broadcast,
        };
        if !result.iter().any(|existing: &PhysicalInterface| {
            existing.index == candidate.index && existing.address == candidate.address
        }) {
            result.push(candidate);
        }
    }
    Ok(result)
}

fn same_subnet(left: Ipv4Addr, right: Ipv4Addr, mask: Ipv4Addr) -> bool {
    u32::from(left) & u32::from(mask) == u32::from(right) & u32::from(mask)
}

fn is_known_virtual_name(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    [
        "loopback",
        "virtual",
        "vmware",
        "virtualbox",
        "hyper-v",
        "vethernet",
        "wsl",
        "docker",
        "container",
        "tailscale",
        "zerotier",
        "wireguard",
        "openvpn",
        "tunnel",
        "tap-",
        "tun-",
        "hamachi",
    ]
    .iter()
    .any(|token| name.contains(token))
}

#[cfg(windows)]
fn is_physical_interface(index: u32, _name: &str) -> bool {
    use windows_sys::Win32::NetworkManagement::{
        IpHelper::{GetIfEntry2, IF_TYPE_IEEE80211, MIB_IF_ROW2, MIB_IF_TYPE_ETHERNET},
        Ndis::IfOperStatusUp,
    };

    let mut row = MIB_IF_ROW2 {
        InterfaceIndex: index,
        ..Default::default()
    };
    // SAFETY: row points to a valid, writable MIB_IF_ROW2 with InterfaceIndex initialized.
    let status = unsafe { GetIfEntry2(&mut row) };
    status == 0
        && row.OperStatus == IfOperStatusUp
        && matches!(row.Type, MIB_IF_TYPE_ETHERNET | IF_TYPE_IEEE80211)
        && row.PhysicalAddressLength > 0
        && row.InterfaceAndOperStatusFlags._bitfield & 0x01 != 0
}

#[cfg(not(windows))]
fn is_physical_interface(_index: u32, name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    if cfg!(target_os = "macos") {
        name.starts_with("en")
    } else {
        ["eth", "en", "wl"]
            .iter()
            .any(|prefix| name.starts_with(prefix))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calculates_and_matches_subnet() {
        let interface = PhysicalInterface {
            name: "wifi".into(),
            index: 1,
            address: Ipv4Addr::new(192, 168, 31, 25),
            netmask: Ipv4Addr::new(255, 255, 255, 0),
            broadcast: Ipv4Addr::new(192, 168, 31, 255),
        };
        assert!(interface.contains(Ipv4Addr::new(192, 168, 31, 88)));
        assert!(!interface.contains(Ipv4Addr::new(10, 8, 0, 2)));
    }

    #[test]
    fn filters_common_virtual_interfaces() {
        assert!(is_known_virtual_name("vEthernet (WSL)"));
        assert!(is_known_virtual_name("Tailscale Tunnel"));
        assert!(!is_known_virtual_name("Intel(R) Wi-Fi 7"));
    }
}
