//! Local peer discovery with UDP beacons.
//!
//! * IPv6: link-local multicast to `ff02::7473:6872` on each eligible interface, using
//!   `IPV6_MULTICAST_IF`. This is the primary path because both Windows and Linux
//!   bring up an IPv6 link-local address on Thunderbolt/USB4 network adapters without
//!   any configuration.
//! * IPv4: directed broadcast to each eligible subnet (for example 169.254.255.255 on
//!   APIPA links).
//!
//! Beacons are only hints. They carry the device ID (certificate fingerprint), but
//! authentication always happens later in the TLS handshake.

use serde::{Deserialize, Serialize};
use socket2::{Domain, Protocol, Socket, Type};
use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::UdpSocket;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::config::NetworkMode;
use crate::identity::DeviceId;
use crate::netif::{IfaceKind, NetInterface};

pub const MULTICAST_V6: Ipv6Addr = Ipv6Addr::new(0xff02, 0, 0, 0, 0, 0, 0x7473, 0x6872);
pub const BEACON_MAGIC: [u8; 4] = *b"TSHB";
const MAX_BEACON: usize = 512;
pub const BEACON_INTERVAL: Duration = Duration::from_millis(1000);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Beacon {
    pub magic: [u8; 4],
    pub version: u16,
    pub device_id: DeviceId,
    pub name: String,
    pub tcp_port: u16,
    pub seq: u32,
}

impl Beacon {
    pub fn encode(&self) -> Vec<u8> {
        postcard::to_stdvec(self).expect("beacon encode")
    }
    pub fn decode(b: &[u8]) -> Option<Beacon> {
        if b.len() > MAX_BEACON {
            return None;
        }
        let (bc, rest) = postcard::take_from_bytes::<Beacon>(b).ok()?;
        if bc.magic != BEACON_MAGIC || !rest.is_empty() || bc.name.len() > crate::proto::MAX_NAME_BYTES || bc.tcp_port == 0 {
            return None;
        }
        Some(bc)
    }
}

/// A beacon received from a peer.
#[derive(Debug, Clone)]
pub struct Sighting {
    pub device_id: DeviceId,
    pub name: String,
    /// Address to connect to (source IP of the beacon, advertised TCP port, IPv6 scope).
    pub addr: SocketAddr,
    pub iface_index: u32,
    pub thunderbolt: bool,
}

pub fn iface_eligible(i: &NetInterface, mode: NetworkMode) -> bool {
    i.up && match mode {
        NetworkMode::ThunderboltOnly => i.kind == IfaceKind::Thunderbolt,
        NetworkMode::AllInterfaces => true,
    }
}

/// Which interface a received packet came from, if it is one we use.
fn classify_source(src: &SocketAddr, ifaces: &[NetInterface], mode: NetworkMode) -> Option<(u32, bool)> {
    match src {
        SocketAddr::V6(v6) if v6.scope_id() != 0 => {
            let i = ifaces.iter().find(|i| i.scope_index() == v6.scope_id())?;
            iface_eligible(i, mode).then_some((i.index, i.is_thunderbolt()))
        }
        SocketAddr::V6(v6) => {
            // Global-scope v6 or v4-mapped: only accept in AllInterfaces mode.
            if mode == NetworkMode::AllInterfaces {
                let ip = IpAddr::V6(*v6.ip());
                let i = ifaces.iter().find(|i| i.addrs.contains(&ip));
                Some((i.map(|i| i.index).unwrap_or(0), i.is_some_and(|i| i.is_thunderbolt())))
            } else {
                None
            }
        }
        SocketAddr::V4(v4) => {
            let ip = u32::from(*v4.ip());
            let i = ifaces.iter().filter(|i| iface_eligible(i, mode)).find(|i| {
                i.v4_prefixes.iter().any(|(a, p)| {
                    let mask = if *p == 0 { 0 } else { u32::MAX << (32 - *p as u32) };
                    (u32::from(*a) & mask) == (ip & mask)
                }) || (i.kind == IfaceKind::Loopback && v4.ip().is_loopback())
            });
            match i {
                Some(i) => Some((i.index, i.is_thunderbolt())),
                None if mode == NetworkMode::AllInterfaces => Some((0, false)),
                None => None,
            }
        }
    }
}

fn bind_v4(port: u16) -> std::io::Result<UdpSocket> {
    let s = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    s.set_reuse_address(true)?;
    #[cfg(all(unix, not(target_os = "solaris")))]
    s.set_reuse_port(true)?;
    s.set_broadcast(true)?;
    s.set_nonblocking(true)?;
    s.bind(&SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, port)).into())?;
    UdpSocket::from_std(s.into())
}

fn bind_v6(port: u16) -> std::io::Result<UdpSocket> {
    let s = Socket::new(Domain::IPV6, Type::DGRAM, Some(Protocol::UDP))?;
    s.set_only_v6(true)?;
    s.set_reuse_address(true)?;
    #[cfg(all(unix, not(target_os = "solaris")))]
    s.set_reuse_port(true)?;
    s.set_multicast_loop_v6(true)?;
    s.set_nonblocking(true)?;
    s.bind(&SocketAddr::V6(SocketAddrV6::new(Ipv6Addr::UNSPECIFIED, port, 0, 0)).into())?;
    UdpSocket::from_std(s.into())
}

/// Parameters shared with the running discovery task.
#[derive(Clone)]
pub struct DiscoveryConfig {
    pub device_id: DeviceId,
    pub name: Arc<std::sync::RwLock<String>>,
    pub tcp_port: u16,
    pub udp_port: u16,
    pub mode: Arc<std::sync::RwLock<NetworkMode>>,
}

/// Run discovery until cancelled. Sightings are sent on `tx`.
pub async fn run(
    cfg: DiscoveryConfig,
    ifaces: Arc<std::sync::RwLock<Vec<NetInterface>>>,
    tx: mpsc::Sender<Sighting>,
    cancel: CancellationToken,
) {
    let v4 = bind_v4(cfg.udp_port).map_err(|e| tracing::warn!("discovery: IPv4 socket unavailable: {e}")).ok();
    let v6 = bind_v6(cfg.udp_port).map_err(|e| tracing::warn!("discovery: IPv6 socket unavailable: {e}")).ok();
    let v4 = v4.map(Arc::new);
    let v6 = v6.map(Arc::new);

    // Receivers.
    for sock in [v4.clone(), v6.clone()].into_iter().flatten() {
        let tx = tx.clone();
        let cancel = cancel.clone();
        let ifaces = ifaces.clone();
        let cfg = cfg.clone();
        tokio::spawn(async move {
            let mut buf = vec![0u8; 2048];
            loop {
                let r = tokio::select! {
                    _ = cancel.cancelled() => break,
                    r = sock.recv_from(&mut buf) => r,
                };
                let Ok((n, src)) = r else {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                };
                let Some(b) = Beacon::decode(&buf[..n]) else { continue };
                if b.device_id == cfg.device_id {
                    continue;
                }
                let mode = *cfg.mode.read().unwrap();
                let list = ifaces.read().unwrap().clone();
                let Some((idx, tb)) = classify_source(&src, &list, mode) else { continue };
                let addr = match src {
                    SocketAddr::V4(a) => SocketAddr::V4(SocketAddrV4::new(*a.ip(), b.tcp_port)),
                    SocketAddr::V6(a) => SocketAddr::V6(SocketAddrV6::new(*a.ip(), b.tcp_port, 0, a.scope_id())),
                };
                let _ = tx.try_send(Sighting { device_id: b.device_id, name: b.name, addr, iface_index: idx, thunderbolt: tb });
            }
        });
    }

    // Sender.
    let mut joined: HashSet<u32> = HashSet::new();
    let mut seq = 0u32;
    let mut tick = tokio::time::interval(BEACON_INTERVAL);
    loop {
        tokio::select! {
            _ = cancel.cancelled() => break,
            _ = tick.tick() => {}
        }
        seq = seq.wrapping_add(1);
        let mode = *cfg.mode.read().unwrap();
        let beacon = Beacon {
            magic: BEACON_MAGIC,
            version: crate::proto::PROTOCOL_VERSION,
            device_id: cfg.device_id,
            name: cfg.name.read().unwrap().clone(),
            tcp_port: cfg.tcp_port,
            seq,
        }
        .encode();
        let list: Vec<NetInterface> = ifaces.read().unwrap().iter().filter(|i| iface_eligible(i, mode)).cloned().collect();
        for i in &list {
            if let Some(s6) = &v6 {
                if i.ipv6_link_local().is_some() && i.scope_index() != 0 {
                    if !joined.contains(&i.scope_index()) {
                        let r = socket2::SockRef::from(s6.as_ref()).join_multicast_v6(&MULTICAST_V6, i.scope_index());
                        if r.is_ok() || r.as_ref().is_err_and(|e| e.kind() == std::io::ErrorKind::AddrInUse) {
                            joined.insert(i.scope_index());
                        }
                    }
                    let sr = socket2::SockRef::from(s6.as_ref());
                    if sr.set_multicast_if_v6(i.scope_index()).is_ok() {
                        let dst = SocketAddr::V6(SocketAddrV6::new(MULTICAST_V6, cfg.udp_port, 0, i.scope_index()));
                        if let Err(e) = s6.send_to(&beacon, dst).await {
                            tracing::trace!("beacon v6 on {} failed: {e}", i.name);
                        }
                    }
                }
            }
            if let Some(s4) = &v4 {
                for bc in i.v4_broadcasts() {
                    let dst = SocketAddr::V4(SocketAddrV4::new(bc, cfg.udp_port));
                    if let Err(e) = s4.send_to(&beacon, dst).await {
                        tracing::trace!("beacon v4 to {dst} failed: {e}");
                    }
                }
                if i.kind == IfaceKind::Loopback && mode == NetworkMode::AllInterfaces {
                    let _ = s4.send_to(&beacon, SocketAddr::from((Ipv4Addr::LOCALHOST, cfg.udp_port))).await;
                }
            }
        }
        // Forget memberships of interfaces that vanished (re-join if they come back).
        joined.retain(|idx| list.iter().any(|i| i.scope_index() == *idx));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn beacon_codec() {
        let b = Beacon { magic: BEACON_MAGIC, version: 1, device_id: DeviceId([3; 32]), name: "x".into(), tcp_port: 47100, seq: 9 };
        let e = b.encode();
        assert_eq!(Beacon::decode(&e), Some(b.clone()));
        let mut bad = e.clone();
        bad[0] = b'X';
        assert!(Beacon::decode(&bad).is_none());
        assert!(Beacon::decode(&e[..e.len() - 1]).is_none());
        assert!(Beacon::decode(&[0u8; 600]).is_none());
        let mut long = b.clone();
        long.name = "n".repeat(500);
        assert!(Beacon::decode(&long.encode()).is_none());
    }

    fn iface(kind: IfaceKind, idx: u32, v4: Option<(&str, u8)>) -> NetInterface {
        NetInterface {
            name: format!("if{idx}"),
            description: String::new(),
            index: idx,
            ipv6_index: idx,
            kind,
            up: true,
            mtu: None,
            addrs: vec![],
            v4_prefixes: v4.map(|(a, p)| vec![(a.parse().unwrap(), p)]).unwrap_or_default(),
            v6_prefixes: vec![],
            link: None,
        }
    }

    #[test]
    fn source_classification() {
        let ifs = vec![iface(IfaceKind::Thunderbolt, 7, Some(("169.254.1.1", 16))), iface(IfaceKind::Other, 2, Some(("192.168.1.5", 24)))];
        let tb6: SocketAddr = SocketAddr::V6(SocketAddrV6::new("fe80::1".parse().unwrap(), 1, 0, 7));
        let eth6: SocketAddr = SocketAddr::V6(SocketAddrV6::new("fe80::2".parse().unwrap(), 1, 0, 2));
        assert_eq!(classify_source(&tb6, &ifs, NetworkMode::ThunderboltOnly), Some((7, true)));
        assert_eq!(classify_source(&eth6, &ifs, NetworkMode::ThunderboltOnly), None);
        assert_eq!(classify_source(&eth6, &ifs, NetworkMode::AllInterfaces), Some((2, false)));
        let tb4: SocketAddr = "169.254.77.3:1".parse().unwrap();
        let lan4: SocketAddr = "192.168.1.9:1".parse().unwrap();
        assert_eq!(classify_source(&tb4, &ifs, NetworkMode::ThunderboltOnly), Some((7, true)));
        assert_eq!(classify_source(&lan4, &ifs, NetworkMode::ThunderboltOnly), None);
        assert_eq!(classify_source(&lan4, &ifs, NetworkMode::AllInterfaces), Some((2, false)));
    }

    #[test]
    fn ipv6_uses_its_own_interface_index() {
        let mut tb = iface(IfaceKind::Thunderbolt, 7, Some(("169.254.1.1", 16)));
        tb.ipv6_index = 41;
        let ifs = vec![tb];
        let correct: SocketAddr = "[fe80::1%41]:47100".parse().unwrap();
        let wrong: SocketAddr = "[fe80::1%7]:47100".parse().unwrap();
        assert_eq!(classify_source(&correct, &ifs, NetworkMode::ThunderboltOnly), Some((7, true)));
        assert_eq!(classify_source(&wrong, &ifs, NetworkMode::ThunderboltOnly), None);
        assert!(crate::node::addr_allowed(&correct, &ifs, NetworkMode::ThunderboltOnly));
        assert!(!crate::node::addr_allowed(&wrong, &ifs, NetworkMode::ThunderboltOnly));
    }

    #[tokio::test]
    async fn loopback_discovery() {
        // Two discovery instances on the same host, AllInterfaces mode, unique port.
        let port = 47900 + (std::process::id() % 50) as u16;
        let ifaces = Arc::new(std::sync::RwLock::new(crate::netif::list_interfaces()));
        let mk = |b: u8, n: &str| DiscoveryConfig {
            device_id: DeviceId([b; 32]),
            name: Arc::new(std::sync::RwLock::new(n.to_string())),
            tcp_port: 1234,
            udp_port: port,
            mode: Arc::new(std::sync::RwLock::new(NetworkMode::AllInterfaces)),
        };
        let cancel = CancellationToken::new();
        let (tx_a, mut rx_a) = mpsc::channel(64);
        let (tx_b, _rx_b) = mpsc::channel(64);
        tokio::spawn(run(mk(1, "a"), ifaces.clone(), tx_a, cancel.clone()));
        tokio::spawn(run(mk(2, "b"), ifaces.clone(), tx_b, cancel.clone()));
        let got = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let s = rx_a.recv().await.unwrap();
                if s.device_id == DeviceId([2; 32]) {
                    return s;
                }
            }
        })
        .await
        .expect("peer b should be discovered over loopback");
        assert_eq!(got.name, "b");
        assert_eq!(got.addr.port(), 1234);
        cancel.cancel();
    }
}
