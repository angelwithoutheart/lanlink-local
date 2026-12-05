use std::net::Ipv4Addr;
use windows::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, ERROR_NO_DATA};
use windows::Win32::NetworkManagement::IpHelper::{
    GetAdaptersAddresses, GAA_FLAG_INCLUDE_PREFIX, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER,
    GAA_FLAG_SKIP_MULTICAST, GET_ADAPTERS_ADDRESSES_FLAGS, IP_ADAPTER_ADDRESSES_LH,
};
use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows::Win32::Networking::WinSock::AF_INET;

const IF_TYPE_ETHERNET_CSMACD: u32 = 6;
const IF_TYPE_IEEE80211: u32 = 71;

#[derive(Clone, Debug)]
pub struct LanInterface {
    pub ip: Ipv4Addr,
    pub broadcast: Ipv4Addr,
}

pub fn lan_interfaces() -> Vec<LanInterface> {
    let flags = GET_ADAPTERS_ADDRESSES_FLAGS(
        GAA_FLAG_SKIP_ANYCAST.0
            | GAA_FLAG_SKIP_MULTICAST.0
            | GAA_FLAG_SKIP_DNS_SERVER.0
            | GAA_FLAG_INCLUDE_PREFIX.0,
    );
    let mut size = 16 * 1024u32;
    for _ in 0..3 {
        let mut buffer = vec![0u64; (size as usize).div_ceil(8)];
        let result = unsafe {
            GetAdaptersAddresses(
                AF_INET.0 as u32,
                flags,
                None,
                Some(buffer.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH),
                &mut size,
            )
        };
        if result == ERROR_BUFFER_OVERFLOW.0 {
            continue;
        }
        if result == ERROR_NO_DATA.0 {
            return Vec::new();
        }
        if result != 0 {
            crate::logging::error(&format!("GetAdaptersAddresses failed: {result}"));
            return Vec::new();
        }

        let mut interfaces = Vec::<LanInterface>::new();
        let mut candidates = Vec::<(LanInterface, bool)>::new();
        let mut adapter = buffer.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH;
        unsafe {
            while !adapter.is_null() {
                let current = &*adapter;
                if current.OperStatus == IfOperStatusUp
                    && matches!(current.IfType, IF_TYPE_ETHERNET_CSMACD | IF_TYPE_IEEE80211)
                {
                    let friendly = current.FriendlyName.to_string().unwrap_or_default();
                    let description = current.Description.to_string().unwrap_or_default();
                    let interface_name = if friendly.is_empty() {
                        description.clone()
                    } else {
                        friendly
                    };
                    let virtual_adapter =
                        is_virtual_adapter(&interface_name) || is_virtual_adapter(&description);
                    let mut unicast = current.FirstUnicastAddress;
                    while !unicast.is_null() {
                        let entry = &*unicast;
                        if entry.Address.lpSockaddr.is_null() {
                            unicast = entry.Next;
                            continue;
                        }
                        let sockaddr = &*entry.Address.lpSockaddr;
                        if sockaddr.sa_family == AF_INET {
                            let sin = &*(entry.Address.lpSockaddr
                                as *const windows::Win32::Networking::WinSock::SOCKADDR_IN);
                            let bytes = sin.sin_addr.S_un.S_un_b;
                            let ip = Ipv4Addr::new(bytes.s_b1, bytes.s_b2, bytes.s_b3, bytes.s_b4);
                            let prefix = entry.OnLinkPrefixLength;
                            if usable_ipv4(ip) && (1..=30).contains(&prefix) {
                                if let Some(broadcast) = directed_broadcast(ip, prefix) {
                                    let interface = LanInterface { ip, broadcast };
                                    candidates.push((interface, virtual_adapter));
                                }
                            }
                        }
                        unicast = entry.Next;
                    }
                }
                adapter = current.Next;
            }
        }

        interfaces.extend(
            candidates
                .iter()
                .filter(|(_, virtual_adapter)| !virtual_adapter)
                .map(|(interface, _)| interface.clone()),
        );
        if interfaces.is_empty() {
            interfaces.extend(candidates.into_iter().map(|(interface, _)| interface));
        }

        interfaces.sort_by_key(|interface| u32::from(interface.ip));
        interfaces.dedup_by_key(|interface| interface.ip);
        return interfaces;
    }
    Vec::new()
}

fn usable_ipv4(ip: Ipv4Addr) -> bool {
    !(ip.is_unspecified()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_multicast())
}

fn directed_broadcast(ip: Ipv4Addr, prefix: u8) -> Option<Ipv4Addr> {
    if !(1..=30).contains(&prefix) {
        return None;
    }
    let mask = u32::MAX << (32 - prefix);
    let broadcast = Ipv4Addr::from(u32::from(ip) | !mask);
    if broadcast == ip {
        None
    } else {
        Some(broadcast)
    }
}

fn is_virtual_adapter(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    [
        "wsl",
        "docker",
        "vethernet",
        "hyper-v",
        "virtualbox",
        "vmware",
        "vpn",
        "tap-",
        "tap adapter",
        "tailscale",
        "zerotier",
        "wireguard",
        "loopback",
        "npcap",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_directed_broadcast() {
        assert_eq!(
            directed_broadcast(Ipv4Addr::new(192, 168, 1, 23), 24),
            Some(Ipv4Addr::new(192, 168, 1, 255))
        );
        assert_eq!(
            directed_broadcast(Ipv4Addr::new(10, 0, 5, 4), 16),
            Some(Ipv4Addr::new(10, 0, 255, 255))
        );
        assert_eq!(directed_broadcast(Ipv4Addr::new(10, 0, 0, 1), 32), None);
    }

    #[test]
    fn filters_virtual_names() {
        assert!(is_virtual_adapter("vEthernet (WSL)"));
        assert!(is_virtual_adapter("Tailscale Tunnel"));
        assert!(!is_virtual_adapter("Realtek PCIe GbE Family Controller"));
    }
}
