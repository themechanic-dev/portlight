//! The bridge's own network: which addresses it may reach (only private ones: the bridge is a way into the
//! owner's home or office, never out to the internet), this computer's network cards, and Wake-on-LAN.

use std::net::{IpAddr, Ipv4Addr, SocketAddr, ToSocketAddrs as _, UdpSocket};

use anyhow::{Context as _, Result, bail};
use pl_proto::Nic;

/// "host", "host:port", "[v6]" or "[v6]:port" (`default` when none).
pub fn split_address(address: &str, default: u16) -> Result<(String, u16)> {
    let a = address.trim().trim_start_matches("https://").trim_end_matches('/');
    let a = a.split('/').next().unwrap_or("");
    if a.is_empty() {
        bail!("no address");
    }
    if let Some(rest) = a.strip_prefix('[') {
        let (host, after) = rest.split_once(']').context("an IPv6 address in [ ] has no closing ]")?;
        let port = match after.strip_prefix(':') {
            Some(p) => p.parse().with_context(|| format!("not a port: {p}"))?,
            None => default,
        };
        return Ok((host.to_owned(), port));
    }
    match a.rsplit_once(':') {
        // One colon: host and port. More: a bare IPv6 address.
        Some((host, port)) if !host.contains(':') => Ok((host.to_owned(), port.parse().with_context(|| format!("not a port: {port}"))?)),
        _ => Ok((a.to_owned(), default)),
    }
}

/// A private, local, or link-local address: the bridge reaches only those.
pub fn private(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_private() || v4.is_loopback() || v4.is_link_local(),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return private(IpAddr::V4(v4));
            }
            let first = v6.segments()[0];
            v6.is_loopback() || (first & 0xFE00) == 0xFC00 || (first & 0xFFC0) == 0xFE80
        }
    }
}

/// `host`'s address on this computer's own network: every address the name has must be private, or none is
/// taken (a name could point somewhere else on the internet).
pub fn on_own_network(host: &str, port: u16) -> Result<SocketAddr> {
    let addrs: Vec<SocketAddr> = (host, port).to_socket_addrs().with_context(|| format!("no address for {host}"))?.collect();
    if addrs.is_empty() {
        bail!("no address for {host}");
    }
    if let Some(a) = addrs.iter().find(|a| !private(a.ip())) {
        bail!("{} is not on this computer's own network (the bridge reaches only private addresses)", a.ip());
    }
    Ok(addrs[0])
}

/// "aa:bb:cc:dd:ee:ff" from any common way of writing it.
pub fn normalize_mac(mac: &str) -> Result<String> {
    let hex: String = mac.chars().filter(|c| c.is_ascii_hexdigit()).collect();
    let seps = mac.chars().filter(|c| !c.is_ascii_hexdigit()).all(|c| matches!(c, ':' | '-' | '.'));
    if hex.len() != 12 || !seps {
        bail!("not a MAC address: {mac}");
    }
    let lower = hex.to_ascii_lowercase();
    Ok((0..6).map(|i| &lower[i * 2..i * 2 + 2]).collect::<Vec<_>>().join(":"))
}

/// The "magic packet": six 0xFF bytes, then the MAC address sixteen times.
pub fn magic_packet(mac: &str) -> Result<Vec<u8>> {
    let m = normalize_mac(mac)?;
    let raw: Vec<u8> = m.split(':').map(|h| u8::from_str_radix(h, 16).expect("hex")).collect();
    let mut p = vec![0xFF; 6];
    for _ in 0..16 {
        p.extend_from_slice(&raw);
    }
    Ok(p)
}

/// The broadcast address of `ip`/`prefix`.
pub fn broadcast(ip: Ipv4Addr, prefix: u8) -> Ipv4Addr {
    let mask = if prefix == 0 { 0 } else { u32::MAX << (32 - u32::from(prefix.min(32))) };
    Ipv4Addr::from(u32::from(ip) | !mask)
}

/// Wake the computer with this MAC address: the magic packet on every network of this computer (each card's
/// broadcast address, on ports 9 and 7, the two customary ones). Works on the local network only: routers do
/// not pass broadcasts on. How many sendings went out.
pub fn wake(mac: &str) -> Result<usize> {
    let packet = magic_packet(mac)?;
    let mut sent = 0;
    let mut last_error = None;
    for nic in nics() {
        for net in &nic.ipv4 {
            let Some((ip, prefix)) = net.split_once('/').and_then(|(i, p)| Some((i.parse::<Ipv4Addr>().ok()?, p.parse::<u8>().ok()?)))
            else {
                continue;
            };
            let socket = match UdpSocket::bind((ip, 0)).and_then(|s| s.set_broadcast(true).map(|_| s)) {
                Ok(s) => s,
                Err(e) => {
                    last_error = Some(e);
                    continue;
                }
            };
            for target in [broadcast(ip, prefix), Ipv4Addr::BROADCAST] {
                for port in [9u16, 7] {
                    match socket.send_to(&packet, (target, port)) {
                        Ok(_) => sent += 1,
                        Err(e) => last_error = Some(e),
                    }
                }
            }
        }
    }
    if sent == 0 {
        match last_error {
            Some(e) => bail!("the wake-up could not be sent: {e}"),
            None => bail!("this computer has no network to send the wake-up on"),
        }
    }
    Ok(sent)
}

/// Not a card of a network the owner's computers are on: the loopback, containers' and VMs' virtual cables,
/// tunnels.
#[cfg(target_os = "linux")]
fn virtual_card(name: &str) -> bool {
    name == "lo"
        || ["veth", "docker", "virbr", "br-", "tailscale", "tun", "tap", "wg", "vnet", "fwbr", "fwpr", "fwln"]
            .iter()
            .any(|p| name.starts_with(p))
}

/// This computer's network cards with a MAC address, and their IPv4 networks.
#[cfg(target_os = "linux")]
pub fn nics() -> Vec<Nic> {
    use std::collections::BTreeMap;
    let mut by_name: BTreeMap<String, Nic> = BTreeMap::new();
    // SAFETY: getifaddrs gives a list that stays valid until freeifaddrs; it is only read in between.
    unsafe {
        let mut list: *mut libc::ifaddrs = std::ptr::null_mut();
        if libc::getifaddrs(&mut list) != 0 {
            return Vec::new();
        }
        let mut at = list;
        while !at.is_null() {
            let ifa = &*at;
            at = ifa.ifa_next;
            if ifa.ifa_addr.is_null() || ifa.ifa_name.is_null() {
                continue;
            }
            let name = std::ffi::CStr::from_ptr(ifa.ifa_name).to_string_lossy().into_owned();
            if virtual_card(&name) {
                continue;
            }
            let entry = by_name.entry(name).or_insert_with(|| Nic { mac: String::new(), ipv4: Vec::new() });
            match i32::from((*ifa.ifa_addr).sa_family) {
                libc::AF_PACKET => {
                    let ll = &*(ifa.ifa_addr as *const libc::sockaddr_ll);
                    if ll.sll_halen == 6 {
                        entry.mac = ll.sll_addr[..6].iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(":");
                    }
                }
                libc::AF_INET => {
                    let a = &*(ifa.ifa_addr as *const libc::sockaddr_in);
                    let ip = Ipv4Addr::from(u32::from_be(a.sin_addr.s_addr));
                    let prefix = if ifa.ifa_netmask.is_null() {
                        32
                    } else {
                        let m = &*(ifa.ifa_netmask as *const libc::sockaddr_in);
                        u32::from_be(m.sin_addr.s_addr).count_ones()
                    };
                    entry.ipv4.push(format!("{ip}/{prefix}"));
                }
                _ => {}
            }
        }
        libc::freeifaddrs(list);
    }
    by_name.into_values().filter(|n| !n.mac.is_empty() && n.mac != "00:00:00:00:00:00").collect()
}

/// Windows: the cards that are up, wired or Wi-Fi, with their IPv4 networks (GetAdaptersAddresses). Without them
/// a Windows computer that is a Proxmox VM showed twice in the app, as a computer and as a VM (23/11/2026).
#[cfg(windows)]
pub fn nics() -> Vec<Nic> {
    use windows::Win32::NetworkManagement::IpHelper::{
        GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST, GetAdaptersAddresses,
        IP_ADAPTER_ADDRESSES_LH,
    };
    use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
    use windows::Win32::Networking::WinSock::{AF_INET, AF_UNSPEC, SOCKADDR_IN};
    const ETHERNET: u32 = 6; // IF_TYPE_ETHERNET_CSMACD
    const WIFI: u32 = 71; // IF_TYPE_IEEE80211
    const ERROR_BUFFER_OVERFLOW: u32 = 111;
    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    let mut size: u32 = 16 * 1024;
    let mut buf: Vec<u64> = Vec::new(); // 8-byte aligned, as the list wants
    let mut done = false;
    for _ in 0..4 {
        buf = vec![0u64; (size as usize).div_ceil(8)];
        // SAFETY: `buf` holds `size` bytes, aligned; on overflow `size` becomes what is needed.
        let r = unsafe {
            GetAdaptersAddresses(u32::from(AF_UNSPEC.0), flags, None, Some(buf.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>()), &mut size)
        };
        if r == 0 {
            done = true;
            break;
        }
        if r != ERROR_BUFFER_OVERFLOW {
            return Vec::new();
        }
    }
    if !done {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut at = buf.as_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
    // SAFETY: a list GetAdaptersAddresses wrote into `buf`, read while `buf` lives; its pointers point into it.
    unsafe {
        while !at.is_null() {
            let a = &*at;
            at = a.Next;
            let description = if a.Description.is_null() { String::new() } else { a.Description.to_string().unwrap_or_default() };
            if a.OperStatus != IfOperStatusUp || !(a.IfType == ETHERNET || a.IfType == WIFI) || a.PhysicalAddressLength != 6
                || virtual_windows_card(&description)
            {
                continue;
            }
            let mac = a.PhysicalAddress[..6].iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(":");
            let mut ipv4 = Vec::new();
            let mut u = a.FirstUnicastAddress;
            while !u.is_null() {
                let ua = &*u;
                u = ua.Next;
                let sa = ua.Address.lpSockaddr;
                if !sa.is_null() && (*sa).sa_family == AF_INET {
                    let sin = &*sa.cast::<SOCKADDR_IN>();
                    let ip = Ipv4Addr::from(sin.sin_addr.S_un.S_addr.to_ne_bytes());
                    if !ip.is_loopback() && !ip.is_link_local() {
                        ipv4.push(format!("{ip}/{}", ua.OnLinkPrefixLength));
                    }
                }
            }
            if mac != "00:00:00:00:00:00" {
                out.push(Nic { mac, ipv4 });
            }
        }
    }
    out
}

/// A Windows card of no real network: Hyper-V's, VMware's and VirtualBox's host cards, VPN and tunnel cards.
#[cfg(windows)]
fn virtual_windows_card(description: &str) -> bool {
    let d = description.to_ascii_lowercase();
    ["hyper-v virtual", "virtual ethernet adapter for", "host-only", "tap-", "wireguard", "tailscale", "wintun", "vpn"]
        .iter()
        .any(|w| d.contains(w))
}

#[cfg(not(any(target_os = "linux", windows)))]
pub fn nics() -> Vec<Nic> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_split_into_host_and_port() {
        assert_eq!(split_address("192.0.2.5", 8006).unwrap(), ("192.0.2.5".into(), 8006));
        assert_eq!(split_address("pve.lan:8007", 8006).unwrap(), ("pve.lan".into(), 8007));
        assert_eq!(split_address("https://192.0.2.5:8006/", 1).unwrap(), ("192.0.2.5".into(), 8006));
        assert_eq!(split_address("[fd00::5]:8006", 1).unwrap(), ("fd00::5".into(), 8006));
        assert_eq!(split_address("fd00::5", 8006).unwrap(), ("fd00::5".into(), 8006));
        assert!(split_address("", 1).is_err());
        assert!(split_address("host:port", 1).is_err());
    }

    #[test]
    fn only_private_addresses_are_on_the_own_network() {
        for ok in ["192.168.0.10", "10.0.0.1", "172.20.1.1", "127.0.0.1", "169.254.3.3", "fd12::1", "fe80::1", "::1"] {
            assert!(private(ok.parse().unwrap()), "{ok}");
        }
        for no in ["8.8.8.8", "100.101.102.103", "172.32.0.1", "2001:db8::1"] {
            assert!(!private(no.parse().unwrap()), "{no}");
        }
        assert!(on_own_network("127.0.0.1", 8006).is_ok());
        assert!(on_own_network("1.1.1.1", 8006).is_err());
    }

    #[test]
    fn the_magic_packet_repeats_the_mac() {
        assert_eq!(normalize_mac("A0-B1-C2-D3-E4-F5").unwrap(), "a0:b1:c2:d3:e4:f5");
        assert_eq!(normalize_mac("a0b1c2d3e4f5").unwrap(), "a0:b1:c2:d3:e4:f5");
        assert!(normalize_mac("a0:b1:c2").is_err());
        let p = magic_packet("a0:b1:c2:d3:e4:f5").unwrap();
        assert_eq!(p.len(), 102);
        assert_eq!(&p[..6], &[0xFF; 6]);
        assert_eq!(&p[96..], &[0xA0, 0xB1, 0xC2, 0xD3, 0xE4, 0xF5]);
        assert_eq!(broadcast("192.168.0.84".parse().unwrap(), 24), Ipv4Addr::new(192, 168, 0, 255));
        assert_eq!(broadcast("10.1.2.3".parse().unwrap(), 8), Ipv4Addr::new(10, 255, 255, 255));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn this_computer_has_its_cards() {
        for n in nics() {
            assert_eq!(normalize_mac(&n.mac).unwrap(), n.mac);
            assert!(n.ipv4.iter().all(|a| a.contains('/')), "{n:?}");
        }
    }
    #[cfg(windows)]
    #[test]
    fn windows_virtual_cards_are_left_out() {
        assert!(virtual_windows_card("Hyper-V Virtual Ethernet Adapter"));
        assert!(virtual_windows_card("VirtualBox Host-Only Ethernet Adapter"));
        assert!(virtual_windows_card("VMware Virtual Ethernet Adapter for VMnet8"));
        assert!(virtual_windows_card("Tailscale Tunnel"));
        assert!(!virtual_windows_card("Red Hat VirtIO Ethernet Adapter"));
        assert!(!virtual_windows_card("Intel(R) Ethernet Connection (17) I219-V"));
        assert!(!virtual_windows_card("Intel(R) Wi-Fi 6E AX211 160MHz"));
        // This computer's cards: each with a real MAC.
        for n in nics() {
            assert_eq!(n.mac.len(), 17, "{n:?}");
        }
    }

}
