use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use if_addrs::IfAddr;
use mdns_sd::{ServiceDaemon, ServiceEvent, ServiceInfo};
use serde::{Deserialize, Serialize};
use tokio::{net::UdpSocket, time};
use uuid::Uuid;

use crate::{Device, Store, endpoint::usable_ip, lan::DEFAULT_PORT, pace::Pace};

const SERVICE: &str = "_n4tsuclip._tcp.local.";
const MAGIC: &[u8] = b"N4TSUCLIP/1 ";
const DISCOVERY_TTL: Duration = Duration::from_secs(95);
const ANNOUNCE: Duration = Duration::from_secs(5);
const RESTING_ANNOUNCE: Duration = Duration::from_secs(60);
const MAX_NEARBY: usize = 120;
const MAX_CANDIDATES: usize = 8;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Interface {
    pub name: String,
    pub address: IpAddr,
    pub prefix: u8,
    pub preferred: bool,
    pub virtual_adapter: bool,
    broadcast: Option<Ipv4Addr>,
}

impl Interface {
    fn contains(&self, address: Ipv4Addr) -> bool {
        let IpAddr::V4(local) = self.address else {
            return false;
        };
        let mask = u32::MAX
            .checked_shl(32 - u32::from(self.prefix))
            .unwrap_or(0);
        u32::from(address) & mask == u32::from(local) & mask
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum DiscoveryMethod {
    Mdns,
    Broadcast,
    Subnet,
}

impl DiscoveryMethod {
    pub fn label(self) -> &'static str {
        match self {
            Self::Mdns => "mDNS",
            Self::Broadcast => "Broadcast",
            Self::Subnet => "Unicast",
        }
    }
}

#[derive(Clone, Debug)]
pub struct NearbyDevice {
    pub device: Device,
    pub addresses: Vec<SocketAddr>,
    pub methods: BTreeSet<DiscoveryMethod>,
}

type Sightings = BTreeMap<SocketAddr, (Instant, BTreeSet<DiscoveryMethod>)>;

struct Observation {
    device: Device,
    addresses: Sightings,
}

pub(crate) struct Discovery {
    own_id: Uuid,
    pub(crate) links: Mutex<Vec<Interface>>,
    nearby: Mutex<HashMap<Uuid, Observation>>,
    pub(crate) mdns: Mutex<String>,
    pub(crate) broadcast: Mutex<String>,
    pub(crate) scan: Mutex<String>,
}

impl Discovery {
    pub(crate) fn new(own_id: Uuid) -> Self {
        Self {
            own_id,
            links: Mutex::new(interfaces()),
            nearby: Mutex::new(HashMap::new()),
            mdns: Mutex::new("Inactive".into()),
            broadcast: Mutex::new("Inactive".into()),
            scan: Mutex::new(String::new()),
        }
    }

    fn observe(&self, device: Device, address: SocketAddr, method: DiscoveryMethod) {
        if device.id == self.own_id
            || !device.valid()
            || address.port() == 0
            || !self.allows(address.ip())
        {
            return;
        }
        let mut nearby = self.nearby.lock().expect("nearby devices");
        prune(&mut nearby);
        if nearby.len() >= MAX_NEARBY && !nearby.contains_key(&device.id) {
            return;
        }
        let entry = nearby.entry(device.id).or_insert_with(|| Observation {
            device: device.clone(),
            addresses: BTreeMap::new(),
        });
        entry.device = device;
        if entry.addresses.len() < MAX_CANDIDATES || entry.addresses.contains_key(&address) {
            let (at, methods) = entry
                .addresses
                .entry(address)
                .or_insert_with(|| (Instant::now(), BTreeSet::new()));
            *at = Instant::now();
            methods.insert(method);
        }
    }

    pub(crate) fn nearby(&self) -> Vec<NearbyDevice> {
        let mut nearby = self.nearby.lock().expect("nearby devices");
        prune(&mut nearby);
        let mut devices: Vec<_> = nearby
            .values()
            .map(|entry| NearbyDevice {
                device: entry.device.clone(),
                addresses: entry.addresses.keys().copied().collect(),
                methods: entry
                    .addresses
                    .values()
                    .flat_map(|(_, methods)| methods.iter().copied())
                    .collect(),
            })
            .collect();
        devices.sort_by(|left, right| {
            left.device
                .name
                .to_lowercase()
                .cmp(&right.device.name.to_lowercase())
        });
        devices
    }

    pub(crate) fn candidates(&self, id: Uuid) -> Vec<SocketAddr> {
        let mut nearby = self.nearby.lock().expect("nearby devices");
        prune(&mut nearby);
        nearby
            .get(&id)
            .map_or_else(Vec::new, |entry| entry.addresses.keys().copied().collect())
    }

    pub(crate) fn allows(&self, address: IpAddr) -> bool {
        if !usable_ip(address) {
            return false;
        }
        let IpAddr::V4(address) = address else {
            return matches!(address, IpAddr::V6(ip) if ip.is_loopback() || ip.is_unique_local());
        };
        let links = self.links.lock().expect("interfaces");
        if links.iter().any(|link| link.broadcast == Some(address)) {
            return false;
        }
        address.is_private()
            || matches!(address.octets(), [100, 64..=127, _, _])
            || address.is_link_local()
            || address.is_loopback()
            || links.iter().any(|link| link.contains(address))
    }

    /// Returns whether an adapter or address changed since the last check.
    pub(crate) fn refresh(&self) -> bool {
        let current = interfaces();
        let mut links = self.links.lock().expect("interfaces");
        let changed = *links != current;
        *links = current;
        changed
    }

    pub(crate) fn is_own_address(&self, address: IpAddr) -> bool {
        address.is_loopback()
            || self
                .links
                .lock()
                .expect("interfaces")
                .iter()
                .any(|link| link.address == address)
    }

    pub(crate) async fn run_mdns(
        self: Arc<Self>,
        daemon: ServiceDaemon,
        store: Arc<Store>,
        port: u16,
        pace: Pace,
    ) {
        let events = match daemon.browse(SERVICE) {
            Ok(events) => events,
            Err(error) => {
                *self.mdns.lock().expect("mDNS status") = format!("Unavailable · {error}");
                return;
            }
        };
        let mut last = None;
        let mut previous = None;
        let mut announced = Instant::now();
        loop {
            tokio::select! {
                _ = pace.wait(last, ANNOUNCE, RESTING_ANNOUNCE) => {
                    last = Some(time::Instant::now());
                    let seconds = if pace.resting() { RESTING_ANNOUNCE } else { ANNOUNCE }.as_secs();
                    let _ = daemon.set_ip_check_interval(seconds as u32);
                    let Ok(device) = store.device() else { continue };
                    let addresses = self.links.lock().expect("interfaces").iter()
                        .filter(|iface| iface.address.is_ipv4() && iface.broadcast.is_some())
                        .map(|iface| iface.address.to_string()).collect::<Vec<_>>().join(",");
                    if addresses.is_empty() {
                        if previous.take().is_some() {
                            let _ = daemon.unregister(&format!("clip-{}.{}", device.id.simple(), SERVICE));
                        }
                        *self.mdns.lock().expect("mDNS status") = "No active IPv4 adapter".into();
                        continue;
                    }
                    let state = (device.name.clone(), addresses.clone());
                    if previous.as_ref() == Some(&state) && announced.elapsed() < Duration::from_secs(45) {
                        continue;
                    }
                    let instance = format!("clip-{}", device.id.simple());
                    let host = format!("{instance}.local.");
                    let props = [
                        ("id", device.id.to_string()),
                        ("name", device.name),
                        ("os", device.platform),
                    ];
                    let result = ServiceInfo::new(SERVICE, &instance, &host, addresses.as_str(), port, &props[..])
                        .and_then(|info| daemon.register(info));
                    *self.mdns.lock().expect("mDNS status") = match result {
                        Ok(()) => {
                            previous = Some(state);
                            announced = Instant::now();
                            "Browsing and advertising".into()
                        }
                        Err(error) => format!("Unavailable · {error}"),
                    };
                }
                event = events.recv_async() => {
                    match event {
                        Ok(ServiceEvent::ServiceResolved(service)) => {
                            let Some(id) = service.get_property_val_str("id").and_then(|id| id.parse().ok()) else { continue };
                            let Some(name) = service.get_property_val_str("name") else { continue };
                            let platform = service.get_property_val_str("os").unwrap_or("Unknown");
                            let device = Device { id, name: name.to_owned(), platform: platform.to_owned() };
                            for address in service.get_addresses_v4() {
                                self.observe(device.clone(), SocketAddrV4::new(address, service.get_port()).into(), DiscoveryMethod::Mdns);
                            }
                        }
                        Ok(_) => {}
                        Err(_) => break,
                    }
                }
            }
        }
    }

    pub(crate) async fn run_udp(
        self: Arc<Self>,
        socket: Arc<UdpSocket>,
        store: Arc<Store>,
        port: u16,
        pace: Pace,
    ) {
        let mut last = None;
        let mut buffer = [0u8; 513];
        let mut last_reply = Instant::now() - Duration::from_secs(1);
        loop {
            tokio::select! {
                _ = pace.wait(last, ANNOUNCE, RESTING_ANNOUNCE) => {
                    last = Some(time::Instant::now());
                    let Ok(device) = store.device() else { continue };
                    let Ok(packet) = encode(device, port, Mode::Broadcast) else { continue };
                    let targets: BTreeSet<_> = self.links.lock().expect("interfaces").iter()
                        .filter_map(|link| link.broadcast).collect();
                    let mut sent = 0;
                    for address in &targets {
                        if socket.send_to(&packet, SocketAddrV4::new(*address, DEFAULT_PORT)).await.is_ok() {
                            sent += 1;
                        }
                    }
                    *self.broadcast.lock().expect("broadcast status") = match (sent, targets.len()) {
                        (_, 0) => "No broadcast-capable adapter".into(),
                        (0, _) => "Broadcast blocked on active adapters".into(),
                        (count, _) => format!("Listening · {count} adapter(s)"),
                    };
                }
                result = socket.recv_from(&mut buffer) => {
                    let Ok((length, SocketAddr::V4(from))) = result else { continue };
                    if length > 512 || !self.allows(IpAddr::V4(*from.ip())) { continue; }
                    let Some(body) = buffer[..length].strip_prefix(MAGIC) else { continue };
                    let Ok(beacon) = serde_json::from_slice::<Beacon>(body) else { continue };
                    if beacon.device.id == self.own_id || !beacon.device.valid() || beacon.port == 0 { continue; }
                    let method = match beacon.mode {
                        Mode::Broadcast => DiscoveryMethod::Broadcast,
                        Mode::Search | Mode::Reply => DiscoveryMethod::Subnet,
                    };
                    self.observe(beacon.device, SocketAddrV4::new(*from.ip(), beacon.port).into(), method);
                    if beacon.mode == Mode::Search
                        && last_reply.elapsed() >= Duration::from_millis(40)
                        && let Ok(device) = store.device()
                        && let Ok(reply) = encode(device, port, Mode::Reply)
                    {
                        last_reply = Instant::now();
                        let _ = socket.send_to(&reply, from).await;
                    }
                }
            }
        }
    }

    pub(crate) async fn scan_subnet(&self, socket: &UdpSocket, device: Device, port: u16) {
        let targets = {
            let interfaces = self.links.lock().expect("interfaces");
            scan_targets(&interfaces)
        };
        let Ok(packet) = encode(device, port, Mode::Search) else {
            return;
        };
        let mut sent = 0;
        for target in targets {
            if socket
                .send_to(&packet, SocketAddrV4::new(target, DEFAULT_PORT))
                .await
                .is_ok()
            {
                sent += 1;
            }
            time::sleep(Duration::from_millis(2)).await;
        }
        *self.scan.lock().expect("scan status") = if sent == 0 {
            "No eligible local IPv4 subnet could be searched".into()
        } else {
            format!("Unicast discovery sent to {sent} local addresses")
        };
    }
}

pub(crate) fn interfaces() -> Vec<Interface> {
    let mut interfaces: Vec<_> = if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter(|interface| !interface.is_loopback() && interface.is_oper_up())
        .filter_map(|interface| {
            let (address, prefix, broadcast) = match interface.addr {
                IfAddr::V4(link) if !link.ip.is_unspecified() && link.prefixlen > 0 => (
                    IpAddr::V4(link.ip),
                    link.prefixlen,
                    link.broadcast
                        .filter(|_| link.prefixlen < 31 && !interface.is_p2p),
                ),
                IfAddr::V6(link) if link.ip.is_unique_local() && link.prefixlen > 0 => {
                    (IpAddr::V6(link.ip), link.prefixlen, None)
                }
                _ => return None,
            };
            let name = interface.name;
            let lower = name.to_ascii_lowercase();
            let virtual_adapter = interface.is_p2p
                || lower.starts_with("wg")
                || lower.starts_with("zt")
                || [
                    "docker",
                    "veth",
                    "virbr",
                    "vbox",
                    "vmnet",
                    "tailscale",
                    "utun",
                    "tun",
                    "wsl",
                    "vethernet",
                    "wireguard",
                    "zerotier",
                    "vpn",
                    "hamachi",
                    "radmin",
                    "nebula",
                ]
                .iter()
                .any(|prefix| lower.contains(prefix));
            Some(Interface {
                name,
                address,
                prefix,
                broadcast,
                virtual_adapter,
                preferred: !virtual_adapter
                    && matches!(address, IpAddr::V4(ip) if !ip.is_link_local()),
            })
        })
        .collect();
    interfaces.sort_by_key(|iface| (!iface.preferred, iface.name.clone(), iface.address));
    interfaces
}

fn scan_targets(interfaces: &[Interface]) -> BTreeSet<Ipv4Addr> {
    let local_addresses: BTreeSet<_> = interfaces.iter().map(|iface| iface.address).collect();
    let mut targets = BTreeSet::new();
    for iface in interfaces
        .iter()
        .filter(|iface| iface.preferred && iface.broadcast.is_some())
    {
        // Limit the search on a large network to the directly attached /24.
        let mask = u32::MAX
            .checked_shl(32 - u32::from(iface.prefix.max(24)))
            .unwrap_or(0);
        let IpAddr::V4(address) = iface.address else {
            continue;
        };
        let network = u32::from(address) & mask;
        let broadcast = network | !mask;
        for value in network.saturating_add(1)..broadcast {
            let target = Ipv4Addr::from(value);
            if !local_addresses.contains(&IpAddr::V4(target)) {
                targets.insert(target);
            }
            if targets.len() >= 600 {
                return targets;
            }
        }
    }
    targets
}

fn prune(nearby: &mut HashMap<Uuid, Observation>) {
    nearby.retain(|_, entry| {
        entry
            .addresses
            .retain(|_, (last_seen, _)| last_seen.elapsed() < DISCOVERY_TTL);
        !entry.addresses.is_empty()
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permits_private_and_vpn_routes() {
        let discovery = Discovery::new(Uuid::nil());
        discovery.links.lock().unwrap().clear();
        for address in [
            "192.168.18.42",
            "100.64.0.1",
            "100.127.255.254",
            "fd7a:115c:a1e0::1",
            "::1",
        ] {
            assert!(discovery.allows(address.parse().unwrap()), "{address}");
        }
        for address in [
            "100.63.255.255",
            "100.128.0.1",
            "255.255.255.255",
            "ff02::1",
            "::",
        ] {
            assert!(!discovery.allows(address.parse().unwrap()), "{address}");
        }
    }
}

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq)]
enum Mode {
    Broadcast,
    Search,
    Reply,
}

#[derive(Serialize, Deserialize)]
struct Beacon {
    device: Device,
    port: u16,
    mode: Mode,
}

fn encode(device: Device, port: u16, mode: Mode) -> serde_json::Result<Vec<u8>> {
    let mut packet = MAGIC.to_vec();
    serde_json::to_writer(&mut packet, &Beacon { device, port, mode })?;
    Ok(packet)
}
