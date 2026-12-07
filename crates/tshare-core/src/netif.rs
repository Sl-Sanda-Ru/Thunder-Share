//! Network interface enumeration and Thunderbolt / USB4 adapter detection.
//!
//! * **Linux:** sysfs. An interface is Thunderbolt when its driver is `thunderbolt-net`
//!   (module `thunderbolt_net`) or its name starts with `thunderbolt`. Link details
//!   come from the parent XDomain device in `/sys/bus/thunderbolt/devices/<x>/`.
//! * **Windows:** `GetAdaptersAddresses`. An adapter is Thunderbolt when its description
//!   starts with `USB4(TM) P2P Network Adapter` (inbox USB4NET driver) or
//!   `Thunderbolt(TM) Networking` (legacy Intel TB3 driver).

use serde::{Deserialize, Serialize};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum IfaceKind {
    Thunderbolt,
    Loopback,
    Other,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct LinkInfo {
    /// e.g. "20.0 Gb/s" per lane (Linux) or the adapter-reported speed (Windows).
    pub rx_speed: Option<String>,
    pub tx_speed: Option<String>,
    pub rx_lanes: Option<u32>,
    pub tx_lanes: Option<u32>,
    /// Adapter-reported link speed in bit/s. Not reliable for USB4NET on Windows.
    pub reported_bps: Option<u64>,
    /// Remote host name as advertised over XDomain (Linux only).
    pub peer_device_name: Option<String>,
    pub peer_vendor_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NetInterface {
    pub name: String,
    pub description: String,
    pub index: u32,
    /// IPv6 scope / multicast index. Windows may use a different IPv4 index.
    #[serde(default)]
    pub ipv6_index: u32,
    pub kind: IfaceKind,
    pub up: bool,
    pub mtu: Option<u32>,
    pub addrs: Vec<IpAddr>,
    /// IPv4 addresses with their on-link prefix length (used for directed broadcast).
    pub v4_prefixes: Vec<(std::net::Ipv4Addr, u8)>,
    /// IPv6 addresses with their on-link prefix length (empty when the OS does not say).
    #[serde(default)]
    pub v6_prefixes: Vec<(std::net::Ipv6Addr, u8)>,
    pub link: Option<LinkInfo>,
}

impl NetInterface {
    pub fn scope_index(&self) -> u32 {
        if self.ipv6_index != 0 {
            self.ipv6_index
        } else {
            self.index
        }
    }
    pub fn is_thunderbolt(&self) -> bool {
        self.kind == IfaceKind::Thunderbolt
    }
    pub fn ipv6_link_local(&self) -> Option<std::net::Ipv6Addr> {
        self.addrs.iter().find_map(|a| match a {
            IpAddr::V6(v6) if (v6.segments()[0] & 0xffc0) == 0xfe80 => Some(*v6),
            _ => None,
        })
    }
    /// Directed broadcast addresses of the interface's IPv4 subnets.
    pub fn v4_broadcasts(&self) -> Vec<std::net::Ipv4Addr> {
        self.v4_prefixes
            .iter()
            .filter(|(_, p)| *p > 0 && *p < 31)
            .map(|(a, p)| {
                let mask = u32::MAX << (32 - *p as u32);
                std::net::Ipv4Addr::from(u32::from(*a) | !mask)
            })
            .collect()
    }
    pub fn ipv4(&self) -> Option<std::net::Ipv4Addr> {
        self.addrs.iter().find_map(|a| match a {
            IpAddr::V4(v4) => Some(*v4),
            _ => None,
        })
    }
}

/// True if a Windows adapter description identifies a Thunderbolt/USB4 host-to-host adapter.
pub fn is_tb_description(desc: &str) -> bool {
    let d = desc.to_ascii_lowercase();
    d.starts_with("usb4(tm) p2p network adapter")
        || d.starts_with("thunderbolt(tm) networking")
        || (d.contains("usb4") && d.contains("p2p"))
}

/// Enumerate interfaces.
pub fn list_interfaces() -> Vec<NetInterface> {
    let mut v = imp::list();
    v.sort_by_key(|a| (a.kind != IfaceKind::Thunderbolt, a.index));
    v
}

pub fn thunderbolt_interfaces() -> Vec<NetInterface> {
    list_interfaces().into_iter().filter(|i| i.is_thunderbolt()).collect()
}

fn unmap(a: SocketAddr) -> SocketAddr {
    match a {
        SocketAddr::V6(v6) => match v6.ip().to_ipv4_mapped() {
            Some(v4) => SocketAddr::new(IpAddr::V4(v4), v6.port()),
            None => a,
        },
        _ => a,
    }
}

fn is_link_local_v6(ip: &Ipv6Addr) -> bool {
    (ip.segments()[0] & 0xffc0) == 0xfe80
}

fn v4_in(net: Ipv4Addr, prefix: u8, ip: Ipv4Addr) -> bool {
    if prefix == 0 || prefix > 32 {
        return false;
    }
    let m = u32::MAX << (32 - prefix as u32);
    (u32::from(net) & m) == (u32::from(ip) & m)
}

fn v6_in(net: Ipv6Addr, prefix: u8, ip: Ipv6Addr) -> bool {
    if prefix == 0 || prefix > 128 {
        return false;
    }
    let m = u128::MAX << (128 - prefix as u32);
    (u128::from(net) & m) == (u128::from(ip) & m)
}

/// The Thunderbolt/USB4 interface that carries a TCP connection between `local` (our
/// socket address) and `remote` (the peer's), if both ends sit on the same Thunderbolt link.
///
/// Checking only the local address is not enough: with the weak host model (Linux, and
/// Windows for forwarded traffic) a host on Wi-Fi or Ethernet can reach our Thunderbolt
/// address through another interface. So the remote address must also be on the link:
///
/// * IPv4: `local` is an address of an up Thunderbolt interface whose on-link prefix
///   length is known, and `remote` lies inside that prefix. Unknown prefix → `None`.
/// * IPv6 link-local: `remote` is link-local with a scope ID equal to the interface's
///   index, and `local` is an address of that interface (with the same scope if set).
/// * Other IPv6: as IPv4, using the interface's IPv6 on-link prefixes.
///
/// Anything else (mixed families, unknown prefix, no matching interface) fails closed.
pub fn thunderbolt_link_of<'a>(local: &SocketAddr, remote: &SocketAddr, ifaces: &'a [NetInterface]) -> Option<&'a NetInterface> {
    let (local, remote) = (unmap(*local), unmap(*remote));
    let tb = || ifaces.iter().filter(|i| i.kind == IfaceKind::Thunderbolt && i.up);
    match (local, remote) {
        (SocketAddr::V4(l), SocketAddr::V4(r)) => {
            if l.ip() == r.ip() {
                return None;
            }
            tb().find(|i| i.v4_prefixes.iter().any(|(a, p)| a == l.ip() && v4_in(*a, *p, *r.ip())))
        }
        (SocketAddr::V6(l), SocketAddr::V6(r)) => {
            if l.ip() == r.ip() {
                return None;
            }
            if is_link_local_v6(r.ip()) {
                if r.scope_id() == 0 || !is_link_local_v6(l.ip()) {
                    return None;
                }
                tb().find(|i| {
                    i.scope_index() == r.scope_id()
                        && (l.scope_id() == 0 || l.scope_id() == r.scope_id())
                        && i.addrs.contains(&IpAddr::V6(*l.ip()))
                })
            } else {
                tb().find(|i| i.v6_prefixes.iter().any(|(a, p)| a == l.ip() && v6_in(*a, *p, *r.ip())))
            }
        }
        _ => None,
    }
}

/// True when `remote` would also be on-link through an up interface that is *not*
/// Thunderbolt (for example APIPA on both Wi-Fi and the Thunderbolt adapter). Routing is
/// ambiguous then, so the connection cannot be attributed to the cable.
pub fn reachable_off_thunderbolt(remote: &SocketAddr, ifaces: &[NetInterface]) -> bool {
    let others = || ifaces.iter().filter(|i| i.kind == IfaceKind::Other && i.up);
    match unmap(*remote) {
        SocketAddr::V4(r) => others().any(|i| i.v4_prefixes.iter().any(|(a, p)| v4_in(*a, *p, *r.ip()))),
        SocketAddr::V6(r) if is_link_local_v6(r.ip()) => others().any(|i| i.scope_index() == r.scope_id()),
        SocketAddr::V6(r) => others().any(|i| i.v6_prefixes.iter().any(|(a, p)| v6_in(*a, *p, *r.ip()))),
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use super::*;
    use std::collections::HashMap;
    use std::fs;
    use std::path::Path;

    fn read_trim(p: &Path) -> Option<String> {
        fs::read_to_string(p).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
    }

    pub(super) fn xdomain_link(dev: &Path) -> Option<LinkInfo> {
        // /sys/class/net/thunderbolt0/device -> .../0-1/0-1.0 ; parent is the XDomain.
        let real = fs::canonicalize(dev).ok()?;
        let xd = real.parent()?;
        if !xd.join("rx_speed").exists() && !xd.join("device_name").exists() {
            return None;
        }
        Some(LinkInfo {
            rx_speed: read_trim(&xd.join("rx_speed")),
            tx_speed: read_trim(&xd.join("tx_speed")),
            rx_lanes: read_trim(&xd.join("rx_lanes")).and_then(|s| s.parse().ok()),
            tx_lanes: read_trim(&xd.join("tx_lanes")).and_then(|s| s.parse().ok()),
            reported_bps: None,
            peer_device_name: read_trim(&xd.join("device_name")),
            peer_vendor_name: read_trim(&xd.join("vendor_name")),
        })
    }

    pub(super) fn list() -> Vec<NetInterface> {
        let mut addrs: HashMap<String, Vec<IpAddr>> = HashMap::new();
        let mut v4p: HashMap<String, Vec<(std::net::Ipv4Addr, u8)>> = HashMap::new();
        let mut v6p: HashMap<String, Vec<(std::net::Ipv6Addr, u8)>> = HashMap::new();
        if let Ok(list) = if_addrs::get_if_addrs() {
            for i in list {
                match &i.addr {
                    if_addrs::IfAddr::V4(v4) => {
                        v4p.entry(i.name.clone()).or_default().push((v4.ip, u32::from(v4.netmask).count_ones() as u8))
                    }
                    if_addrs::IfAddr::V6(v6) => {
                        v6p.entry(i.name.clone()).or_default().push((v6.ip, u128::from(v6.netmask).count_ones() as u8))
                    }
                }
                addrs.entry(i.name.clone()).or_default().push(i.ip());
            }
        }
        let mut out = Vec::new();
        let Ok(rd) = fs::read_dir("/sys/class/net") else { return out };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let base = e.path();
            let index = read_trim(&base.join("ifindex")).and_then(|s| s.parse().ok()).unwrap_or(0);
            let ty: u32 = read_trim(&base.join("type")).and_then(|s| s.parse().ok()).unwrap_or(0);
            let oper = read_trim(&base.join("operstate")).unwrap_or_default();
            let flags = read_trim(&base.join("flags")).and_then(|s| u32::from_str_radix(s.trim_start_matches("0x"), 16).ok()).unwrap_or(0);
            let driver = fs::read_link(base.join("device/driver"))
                .ok()
                .and_then(|p| p.file_name().map(|s| s.to_string_lossy().into_owned()))
                .unwrap_or_default();
            let is_tb = driver == "thunderbolt-net" || driver == "thunderbolt_net" || name.starts_with("thunderbolt");
            let kind = if is_tb {
                IfaceKind::Thunderbolt
            } else if ty == 772 || name == "lo" {
                IfaceKind::Loopback
            } else {
                IfaceKind::Other
            };
            let link = if is_tb { xdomain_link(&base.join("device")) } else { None };
            out.push(NetInterface {
                description: if driver.is_empty() { name.clone() } else { driver },
                index,
                ipv6_index: index,
                kind,
                // IFF_UP = 0x1; operstate may be "unknown" for virtual links that are up.
                up: oper == "up" || (oper == "unknown" && flags & 1 == 1),
                mtu: read_trim(&base.join("mtu")).and_then(|s| s.parse().ok()),
                addrs: addrs.remove(&name).unwrap_or_default(),
                v4_prefixes: v4p.remove(&name).unwrap_or_default(),
                v6_prefixes: v6p.remove(&name).unwrap_or_default(),
                link,
                name,
            });
        }
        out
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::net::{Ipv4Addr, Ipv6Addr};
    use windows_sys::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, NO_ERROR};
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GetAdaptersAddresses, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST, IP_ADAPTER_ADDRESSES_LH,
    };
    use windows_sys::Win32::Networking::WinSock::{AF_INET, AF_INET6, AF_UNSPEC, SOCKADDR_IN, SOCKADDR_IN6};

    unsafe fn wstr(p: *const u16) -> String {
        if p.is_null() {
            return String::new();
        }
        let mut n = 0usize;
        // SAFETY: GetAdaptersAddresses returns NUL-terminated UTF-16 strings.
        unsafe {
            while *p.add(n) != 0 {
                n += 1;
            }
            String::from_utf16_lossy(std::slice::from_raw_parts(p, n))
        }
    }

    pub(super) fn list() -> Vec<NetInterface> {
        let mut out = Vec::new();
        let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
        let mut size: u32 = 16 * 1024;
        let mut buf: Vec<u64> = Vec::new();
        for _ in 0..4 {
            buf = vec![0u64; (size as usize).div_ceil(8)];
            // SAFETY: buffer is sized to `size` bytes and 8-byte aligned.
            let r = unsafe {
                GetAdaptersAddresses(AF_UNSPEC as u32, flags, std::ptr::null(), buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH, &mut size)
            };
            if r == NO_ERROR {
                break;
            }
            if r != ERROR_BUFFER_OVERFLOW {
                return out;
            }
        }
        let mut p = buf.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
        while !p.is_null() {
            // SAFETY: p walks the linked list returned by GetAdaptersAddresses inside `buf`.
            let a = unsafe { &*p };
            let description = unsafe { wstr(a.Description) };
            let name = unsafe { wstr(a.FriendlyName) };
            let index = unsafe { a.Anonymous1.Anonymous.IfIndex };
            let index = if index != 0 { index } else { a.Ipv6IfIndex };
            let mut addrs = Vec::new();
            let mut v4_prefixes = Vec::new();
            let mut v6_prefixes = Vec::new();
            let mut u = a.FirstUnicastAddress;
            while !u.is_null() {
                // SAFETY: unicast list nodes and their sockaddrs live in `buf`.
                let ua = unsafe { &*u };
                let sa = ua.Address.lpSockaddr;
                if !sa.is_null() {
                    let fam = unsafe { (*sa).sa_family };
                    if fam == AF_INET {
                        let s4 = unsafe { &*(sa as *const SOCKADDR_IN) };
                        let b = unsafe { s4.sin_addr.S_un.S_addr }.to_ne_bytes();
                        addrs.push(IpAddr::V4(Ipv4Addr::from(b)));
                        v4_prefixes.push((Ipv4Addr::from(b), ua.OnLinkPrefixLength));
                    } else if fam == AF_INET6 {
                        let s6 = unsafe { &*(sa as *const SOCKADDR_IN6) };
                        let b = unsafe { s6.sin6_addr.u.Byte };
                        addrs.push(IpAddr::V6(Ipv6Addr::from(b)));
                        v6_prefixes.push((Ipv6Addr::from(b), ua.OnLinkPrefixLength));
                    }
                }
                u = ua.Next;
            }
            let is_tb = is_tb_description(&description);
            // IF_TYPE_SOFTWARE_LOOPBACK = 24, IfOperStatusUp = 1
            let kind = if is_tb {
                IfaceKind::Thunderbolt
            } else if a.IfType == 24 {
                IfaceKind::Loopback
            } else {
                IfaceKind::Other
            };
            let speed = a.TransmitLinkSpeed.max(a.ReceiveLinkSpeed);
            out.push(NetInterface {
                name,
                description,
                index,
                ipv6_index: a.Ipv6IfIndex,
                kind,
                up: a.OperStatus == 1,
                mtu: Some(a.Mtu),
                addrs,
                v4_prefixes,
                v6_prefixes,
                link: if is_tb {
                    Some(LinkInfo { reported_bps: if speed == u64::MAX || speed == 0 { None } else { Some(speed) }, ..Default::default() })
                } else {
                    None
                },
            });
            p = a.Next;
        }
        out
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
mod imp {
    use super::*;
    pub(super) fn list() -> Vec<NetInterface> {
        let mut map: std::collections::BTreeMap<String, NetInterface> = Default::default();
        if let Ok(list) = if_addrs::get_if_addrs() {
            for i in list {
                let e = map.entry(i.name.clone()).or_insert_with(|| NetInterface {
                    name: i.name.clone(),
                    description: i.name.clone(),
                    index: i.index.unwrap_or(0),
                    ipv6_index: i.index.unwrap_or(0),
                    kind: if i.is_loopback() { IfaceKind::Loopback } else { IfaceKind::Other },
                    up: true,
                    mtu: None,
                    addrs: vec![],
                    v4_prefixes: vec![],
                    v6_prefixes: vec![],
                    link: None,
                });
                e.addrs.push(i.ip());
            }
        }
        map.into_values().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn descriptions() {
        assert!(is_tb_description("USB4(TM) P2P Network Adapter"));
        assert!(is_tb_description("USB4(TM) P2P Network Adapter #2"));
        assert!(is_tb_description("Thunderbolt(TM) Networking"));
        assert!(!is_tb_description("Intel(R) Ethernet Controller I225-V"));
    }
    #[test]
    fn broadcast_calc() {
        let i = NetInterface {
            name: "tb".into(),
            description: String::new(),
            index: 1,
            ipv6_index: 1,
            kind: IfaceKind::Thunderbolt,
            up: true,
            mtu: None,
            addrs: vec![],
            v4_prefixes: vec![("169.254.10.20".parse().unwrap(), 16), ("10.1.2.3".parse().unwrap(), 24)],
            v6_prefixes: vec![],
            link: None,
        };
        assert_eq!(i.v4_broadcasts(), vec!["169.254.255.255".parse::<std::net::Ipv4Addr>().unwrap(), "10.1.2.255".parse().unwrap()]);
    }

    fn iface(name: &str, kind: IfaceKind, index: u32, v4: &[(&str, u8)], v6: &[(&str, u8)]) -> NetInterface {
        let v4: Vec<(Ipv4Addr, u8)> = v4.iter().map(|(a, p)| (a.parse().unwrap(), *p)).collect();
        let v6: Vec<(Ipv6Addr, u8)> = v6.iter().map(|(a, p)| (a.parse().unwrap(), *p)).collect();
        NetInterface {
            name: name.into(),
            description: String::new(),
            index,
            ipv6_index: index,
            kind,
            up: true,
            mtu: None,
            addrs: v4.iter().map(|a| IpAddr::V4(a.0)).chain(v6.iter().map(|a| IpAddr::V6(a.0))).collect(),
            v4_prefixes: v4,
            v6_prefixes: v6,
            link: None,
        }
    }

    fn sa(s: &str) -> SocketAddr {
        s.parse().unwrap()
    }

    fn v6s(ip: &str, port: u16, scope: u32) -> SocketAddr {
        SocketAddr::V6(std::net::SocketAddrV6::new(ip.parse().unwrap(), port, 0, scope))
    }

    #[test]
    fn thunderbolt_link_requires_both_ends_on_the_link() {
        let ifs = vec![
            iface("thunderbolt0", IfaceKind::Thunderbolt, 7, &[("169.254.10.20", 16)], &[("fe80::1", 64), ("fd00:7::1", 64)]),
            iface("wlan0", IfaceKind::Other, 3, &[("192.168.1.10", 24)], &[("fe80::2", 64)]),
        ];
        let local = sa("169.254.10.20:47100");
        // Peer on the cable.
        assert_eq!(thunderbolt_link_of(&local, &sa("169.254.99.1:5000"), &ifs).map(|i| i.index), Some(7));
        // IPv4-mapped form from a dual-stack listener.
        assert!(thunderbolt_link_of(&sa("[::ffff:169.254.10.20]:47100"), &sa("[::ffff:169.254.3.4]:1"), &ifs).is_some());
        // Weak host model: a LAN host reaching the Thunderbolt address over Wi-Fi.
        assert!(thunderbolt_link_of(&local, &sa("192.168.1.50:5000"), &ifs).is_none());
        // Local address on Wi-Fi.
        assert!(thunderbolt_link_of(&sa("192.168.1.10:47100"), &sa("192.168.1.50:5000"), &ifs).is_none());
        // Same address on both ends (loopback through the TB address).
        assert!(thunderbolt_link_of(&local, &sa("169.254.10.20:5000"), &ifs).is_none());
        // IPv6 link-local: remote scope must be the Thunderbolt interface.
        assert!(thunderbolt_link_of(&v6s("fe80::1", 47100, 7), &v6s("fe80::99", 1, 7), &ifs).is_some());
        assert!(thunderbolt_link_of(&v6s("fe80::1", 47100, 0), &v6s("fe80::99", 1, 7), &ifs).is_some());
        assert!(thunderbolt_link_of(&v6s("fe80::1", 47100, 7), &v6s("fe80::99", 1, 3), &ifs).is_none());
        assert!(thunderbolt_link_of(&v6s("fe80::1", 47100, 3), &v6s("fe80::99", 1, 7), &ifs).is_none());
        assert!(thunderbolt_link_of(&v6s("fe80::1", 47100, 7), &v6s("fe80::99", 1, 0), &ifs).is_none());
        // Global/ULA IPv6 uses the on-link prefix.
        assert!(thunderbolt_link_of(&sa("[fd00:7::1]:47100"), &sa("[fd00:7::5]:1"), &ifs).is_some());
        assert!(thunderbolt_link_of(&sa("[fd00:7::1]:47100"), &sa("[fd00:8::5]:1"), &ifs).is_none());
        // Mixed families never match.
        assert!(thunderbolt_link_of(&local, &v6s("fe80::99", 1, 7), &ifs).is_none());
        // Unknown prefix length fails closed.
        let mut noprefix = ifs.clone();
        noprefix[0].v4_prefixes.clear();
        assert!(thunderbolt_link_of(&local, &sa("169.254.99.1:5000"), &noprefix).is_none());
        // Interface down.
        let mut down = ifs.clone();
        down[0].up = false;
        assert!(thunderbolt_link_of(&local, &sa("169.254.99.1:5000"), &down).is_none());
        // Off-link ambiguity: APIPA on Wi-Fi as well.
        assert!(!reachable_off_thunderbolt(&sa("169.254.99.1:5000"), &ifs));
        let mut apipa = ifs.clone();
        apipa[1].v4_prefixes.push(("169.254.50.50".parse().unwrap(), 16));
        assert!(reachable_off_thunderbolt(&sa("169.254.99.1:5000"), &apipa));
        assert!(reachable_off_thunderbolt(&v6s("fe80::99", 1, 3), &ifs));
        assert!(!reachable_off_thunderbolt(&v6s("fe80::99", 1, 7), &ifs));
    }

    #[test]
    fn enumerates_loopback() {
        let l = list_interfaces();
        assert!(l.iter().any(|i| i.kind == IfaceKind::Loopback), "{l:?}");
    }
    #[cfg(target_os = "linux")]
    #[test]
    fn xdomain_sysfs_parsing() {
        // Simulated sysfs: <xd>/{rx_speed,...}, <xd>/<svc>, netdev "device" symlink to svc.
        let d = tempfile::tempdir().unwrap();
        let xd = d.path().join("0-1");
        let svc = xd.join("0-1.0");
        std::fs::create_dir_all(&svc).unwrap();
        std::fs::write(xd.join("rx_speed"), "20.0 Gb/s\n").unwrap();
        std::fs::write(xd.join("tx_speed"), "20.0 Gb/s\n").unwrap();
        std::fs::write(xd.join("rx_lanes"), "2\n").unwrap();
        std::fs::write(xd.join("device_name"), "peer-host\n").unwrap();
        std::fs::write(xd.join("vendor_name"), "Linux\n").unwrap();
        let link = d.path().join("device");
        std::os::unix::fs::symlink(&svc, &link).unwrap();
        let li = imp::xdomain_link(&link).unwrap();
        assert_eq!(li.rx_speed.as_deref(), Some("20.0 Gb/s"));
        assert_eq!(li.rx_lanes, Some(2));
        assert_eq!(li.peer_device_name.as_deref(), Some("peer-host"));
    }
}
