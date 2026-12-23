use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fmt::Display,
    net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener as StdListener, UdpSocket as StdUdp},
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime},
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use mdns_sd::ServiceDaemon;
use socket2::{Domain, Protocol, Socket, Type};
use tokio::{
    net::{TcpListener, TcpStream, UdpSocket},
    runtime::{Builder, Runtime},
    sync::{Notify, Semaphore, broadcast, oneshot},
    task::JoinSet,
    time::{self, timeout},
};
use uuid::Uuid;

use crate::{
    Check, Device, Endpoint, Kind, MAX_FILE_BYTES, Peer, Store,
    discovery::{Discovery, Interface, NearbyDevice},
    endpoint::{MAX_ADDRESSES, canonical_address},
    model::now,
    online::{Online, OnlineAction, OnlineReply, OnlineStatus},
    pace::Pace,
    parse_endpoint,
    store::{Outgoing, RETAIN_CHECKS},
    wire::{CHUNK_SIZE, Channel, Header, Reply, Request},
};

pub const DEFAULT_PORT: u16 = 47473;
/// Covers two lost TCP connection packets on a weak wireless link.
const HANDSHAKE_TIME: Duration = Duration::from_secs(5);
const REQUEST_TIME: Duration = Duration::from_secs(35);
/// Transfers have no overall limit while data keeps moving.
const IDLE_TIME: Duration = Duration::from_secs(20);
/// The receiver checks and saves a whole payload before it acknowledges.
const SAVE_TIME: Duration = Duration::from_secs(90);
const EXCHANGE_TIME: Duration = Duration::from_secs(2 * 60 * 60);
const PAIR_TIME: Duration = Duration::from_secs(120);
const HEARTBEAT: Duration = Duration::from_secs(7);
const PRESENT_FOR: Duration = Duration::from_secs(24);
/// One missed heartbeat is common on Wi-Fi. Two in a row need a recent sign of life.
const MISSED_HEARTBEATS: u32 = 2;
const RECENT: Duration = Duration::from_secs(12);
/// A phone with its app closed. The other device calls it, so its radio wakes once a minute.
const RESTING_HEARTBEAT: Duration = Duration::from_secs(60);
const RESTING_PRESENT_FOR: Duration = Duration::from_secs(150);
/// A resting device that nobody can call has to collect its items itself.
const RESTING_PULL: Duration = Duration::from_secs(20);
/// How often to try calling a device that so far only reaches this one.
const REDIAL_TIME: Duration = Duration::from_secs(60);
const MAX_TRANSFERS: usize = 4;
const MAX_PULLED: usize = 32;
const BUSY: &str = "Receiver is busy. The outbox will retry.";
const RESUME_BYTES: usize = 256 * 1024;
const RESUME_FOR: Duration = Duration::from_secs(20 * 60);
const FALLBACK_PORTS: u16 = 9;

#[derive(Clone, Debug)]
pub enum Event {
    PairRequested,
    Paired(String),
    PairFailed(String),
    Incoming {
        row: i64,
        peer: Uuid,
        name: String,
        kind: Kind,
        /// The other device copied this, so it may go on the clipboard here.
        clipboard: bool,
    },
    Delivered,
    /// Another device put a copy from here on its clipboard.
    Applied,
    ConversationChanged,
    ServiceError(String),
}

#[derive(Clone, Debug)]
pub struct PairRequest {
    pub id: Uuid,
    pub device: Device,
    pub address: SocketAddr,
    pub code: String,
    pub incoming: bool,
    pub confirmed: bool,
}

#[derive(Clone, Debug)]
pub struct PeerPresence {
    pub reachable: bool,
    pub address: SocketAddr,
    pub last_error: Option<String>,
}

/// What this device knows about reaching one peer.
struct Link {
    address: SocketAddr,
    /// The last authenticated exchange in either direction.
    seen: Option<Instant>,
    /// The last heartbeat the peer opened itself and offered to collect items with.
    pulled: Option<Instant>,
    /// When the peer last came back after being out of reach.
    returned: Option<Instant>,
    answered: Option<Instant>,
    dialed: Option<Instant>,
    /// The last heartbeat or item that the peer sent by calling this device.
    called: Option<Instant>,
    /// The peer saves battery and is quiet for longer.
    resting: bool,
    misses: u32,
    last_error: Option<String>,
}

impl Link {
    fn new(address: SocketAddr) -> Self {
        Self {
            address,
            seen: None,
            pulled: None,
            returned: None,
            answered: None,
            dialed: None,
            called: None,
            resting: false,
            misses: 0,
            last_error: None,
        }
    }

    fn reachable(&self) -> bool {
        self.seen.is_some_and(|at| {
            let quiet = at.elapsed();
            quiet < RECENT || quiet < self.present_for() && self.misses < MISSED_HEARTBEATS
        })
    }

    fn present_for(&self) -> Duration {
        if self.resting {
            RESTING_PRESENT_FOR
        } else {
            PRESENT_FOR
        }
    }

    /// Whether a heartbeat to the peer is due, when `resting` tells about this device.
    fn due(&self, resting: bool) -> bool {
        let since = |at: Option<Instant>, wait| at.is_none_or(|at| at.elapsed() >= wait);
        if resting {
            since(self.called, RESTING_PRESENT_FOR)
        } else {
            !self.resting || since(self.answered.max(self.dialed), RESTING_HEARTBEAT)
        }
    }

    /// The peer connects here, and calls to it fail. A firewall or NAT usually causes this.
    fn collects(&self) -> bool {
        self.misses >= MISSED_HEARTBEATS
            && self
                .pulled
                .is_some_and(|at| at.elapsed() < self.present_for())
            && self.dialed.is_some_and(|at| at.elapsed() < REDIAL_TIME)
    }
}

/// The first part of an interrupted payload, kept so the sender can continue it.
struct Partial {
    digest: [u8; 32],
    size: usize,
    data: Vec<u8>,
    at: Instant,
}

/// The peer answered and declined, as opposed to a connection that broke.
#[derive(Debug)]
struct Refused(String);

impl Display for Refused {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for Refused {}

type Busy = Mutex<BTreeSet<Uuid>>;

struct Claim<'a>(&'a Busy, Uuid);

impl<'a> Claim<'a> {
    fn new(busy: &'a Busy, peer: Uuid) -> Option<Self> {
        let claimed = busy.lock().expect("busy peers").insert(peer);
        // Build the claim only when it is held, because dropping one releases the peer.
        claimed.then(|| Self(busy, peer))
    }
}

impl Drop for Claim<'_> {
    fn drop(&mut self) {
        self.0.lock().expect("busy peers").remove(&self.1);
    }
}

pub struct LanStatus {
    pub interfaces: Vec<Interface>,
    pub ipv6: bool,
    pub nearby: Vec<NearbyDevice>,
    pub mdns: String,
    pub broadcast: String,
    pub scan: String,
    pub checks: Vec<Check>,
}

struct Pending {
    request: PairRequest,
    answer: Option<oneshot::Sender<bool>>,
}

struct Inner {
    store: Arc<Store>,
    private_key: [u8; 32],
    id: Uuid,
    port: u16,
    ipv6: bool,
    discovery: Arc<Discovery>,
    pending: Mutex<BTreeMap<Uuid, Pending>>,
    links: Mutex<BTreeMap<Uuid, Link>>,
    sending: Busy,
    beating: Busy,
    beat_again: Busy,
    partials: Mutex<BTreeMap<(Uuid, Uuid), Partial>>,
    checks: Mutex<VecDeque<Check>>,
    events: broadcast::Sender<Event>,
    connections: Arc<Semaphore>,
    transfers: Semaphore,
    pairing: Arc<Semaphore>,
    wake: Notify,
    conversation_wake: Notify,
    pace: Pace,
}

/// Starts pending work at once, from any thread.
pub struct Waker {
    inner: Arc<Inner>,
    online: Arc<Online>,
}

impl Waker {
    pub fn outbox(&self) {
        self.inner.wake.notify_one();
        self.online.nudge();
    }

    /// Sends seen messages, reactions, and applied copies to the other devices.
    pub fn statuses(&self) {
        self.inner.conversation_wake.notify_one();
        self.online.nudge();
    }
}

pub struct Lan {
    runtime: Runtime,
    inner: Arc<Inner>,
    online: Arc<Online>,
    mdns: Option<ServiceDaemon>,
    udp: Option<Arc<UdpSocket>>,
    scanning: Arc<Semaphore>,
}

fn listen_ipv6(port: u16) -> std::io::Result<StdListener> {
    let socket = Socket::new(Domain::IPV6, Type::STREAM, Some(Protocol::TCP))?;
    socket.set_only_v6(true)?;
    #[cfg(unix)]
    socket.set_reuse_address(true)?;
    socket.set_nonblocking(true)?;
    socket.bind(&SocketAddr::new(Ipv6Addr::UNSPECIFIED.into(), port).into())?;
    socket.listen(128)?;
    Ok(socket.into())
}

impl Lan {
    /// With discovery off, manual pairing and all encrypted LAN operations remain available.
    pub fn start(store: Arc<Store>, port: u16, discover: bool) -> Result<Self> {
        let socket = StdListener::bind((Ipv4Addr::UNSPECIFIED, port))
            .with_context(|| format!("Could not open LAN TCP port {port}"))?;
        socket.set_nonblocking(true)?;
        Self::start_agent(store, Some(socket), discover)
    }

    /// Starts on a nearby port when another program holds this one. Peers learn the new port
    /// from discovery and heartbeats.
    pub fn start_near(store: Arc<Store>, port: u16, discover: bool) -> Result<Self> {
        let mut first_error = None;
        // A previous instance can still be closing its listener.
        for offset in [0, 0, 0].into_iter().chain(1..=FALLBACK_PORTS) {
            let port = port.saturating_add(offset);
            match StdListener::bind((Ipv4Addr::UNSPECIFIED, port)) {
                Ok(socket) => {
                    socket.set_nonblocking(true)?;
                    return Self::start_agent(store, Some(socket), discover);
                }
                Err(error) => {
                    if first_error.is_none() {
                        first_error = Some(error);
                    }
                    if offset == 0 {
                        std::thread::sleep(Duration::from_millis(400));
                    }
                }
            }
        }
        Err(first_error.expect("a failed listener"))
            .with_context(|| format!("Could not open LAN TCP port {port}"))
    }

    pub fn start_online_only(store: Arc<Store>) -> Result<Self> {
        Self::start_agent(store, None, false)
    }

    fn start_agent(store: Arc<Store>, socket: Option<StdListener>, discover: bool) -> Result<Self> {
        let port = socket
            .as_ref()
            .map(StdListener::local_addr)
            .transpose()?
            .map_or(0, |address| address.port());
        let runtime = Builder::new_multi_thread()
            .worker_threads(3)
            .enable_all()
            .build()?;
        let enter = runtime.enter();
        let listener = socket.map(TcpListener::from_std).transpose()?;
        let ipv6_listener = if listener.is_some() {
            listen_ipv6(port).and_then(TcpListener::from_std).ok()
        } else {
            None
        };
        let id = store.device()?.id;
        let discovery = Arc::new(Discovery::new(id));
        let (events, _) = broadcast::channel(128);
        let online = Arc::new(Online::new(Arc::clone(&store), events.clone()));
        let checks = store.recent_checks()?;
        let inner = Arc::new(Inner {
            private_key: store.private_key()?,
            store,
            id,
            port,
            ipv6: ipv6_listener.is_some(),
            discovery,
            pending: Mutex::new(BTreeMap::new()),
            links: Mutex::new(BTreeMap::new()),
            sending: Mutex::new(BTreeSet::new()),
            beating: Mutex::new(BTreeSet::new()),
            beat_again: Mutex::new(BTreeSet::new()),
            partials: Mutex::new(BTreeMap::new()),
            checks: Mutex::new(checks.into()),
            events,
            connections: Arc::new(Semaphore::new(64)),
            transfers: Semaphore::new(MAX_TRANSFERS),
            pairing: Arc::new(Semaphore::new(3)),
            wake: Notify::new(),
            conversation_wake: Notify::new(),
            pace: Pace::new(),
        });
        if let Some(listener) = listener {
            runtime.spawn(Arc::clone(&inner).serve(listener));
            if let Some(listener) = ipv6_listener {
                runtime.spawn(Arc::clone(&inner).serve(listener));
            }
            runtime.spawn(Arc::clone(&inner).run_outbox());
            runtime.spawn(Arc::clone(&inner).run_heartbeats());
        }
        runtime.spawn(Arc::clone(&inner).run_archives());
        runtime.spawn(Arc::clone(&online).run(inner.pace.clone()));

        let mut mdns = None;
        let mut udp = None;
        if discover {
            match ServiceDaemon::new() {
                Ok(daemon) => {
                    runtime.spawn(Arc::clone(&inner.discovery).run_mdns(
                        daemon.clone(),
                        Arc::clone(&inner.store),
                        port,
                        inner.pace.clone(),
                    ));
                    mdns = Some(daemon);
                }
                Err(error) => {
                    *inner.discovery.mdns.lock().expect("mDNS status") =
                        format!("Unavailable · {error}")
                }
            }
            let udp_socket = StdUdp::bind((Ipv4Addr::UNSPECIFIED, port)).and_then(|socket| {
                socket.set_nonblocking(true)?;
                socket.set_broadcast(true)?;
                UdpSocket::from_std(socket)
            });
            match udp_socket {
                Ok(socket) => {
                    let socket = Arc::new(socket);
                    runtime.spawn(Arc::clone(&inner.discovery).run_udp(
                        Arc::clone(&socket),
                        Arc::clone(&inner.store),
                        port,
                        inner.pace.clone(),
                    ));
                    udp = Some(socket);
                }
                Err(error) => {
                    *inner.discovery.broadcast.lock().expect("broadcast status") =
                        format!("Unavailable · {error}")
                }
            }
        }
        drop(enter);
        Ok(Self {
            runtime,
            inner,
            online,
            mdns,
            udp,
            scanning: Arc::new(Semaphore::new(1)),
        })
    }

    pub fn port(&self) -> u16 {
        self.inner.port
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.inner.events.subscribe()
    }

    pub fn status(&self) -> LanStatus {
        let discovery = &self.inner.discovery;
        LanStatus {
            interfaces: discovery.links.lock().expect("interfaces").clone(),
            ipv6: self.inner.ipv6,
            nearby: discovery.nearby(),
            mdns: discovery.mdns.lock().expect("mDNS status").clone(),
            broadcast: discovery
                .broadcast
                .lock()
                .expect("broadcast status")
                .clone(),
            scan: discovery.scan.lock().expect("scan status").clone(),
            checks: self
                .inner
                .checks
                .lock()
                .expect("connection checks")
                .iter()
                .cloned()
                .collect(),
        }
    }

    pub fn presence(&self, peer: Uuid) -> Option<PeerPresence> {
        let links = self.inner.links.lock().expect("peer links");
        let link = links.get(&peer)?;
        let reachable = link.reachable();
        Some(PeerPresence {
            reachable,
            address: link.address,
            last_error: link.last_error.clone().filter(|_| !reachable),
        })
    }

    pub fn wake_outbox(&self) {
        self.inner.wake.notify_one();
        self.online.nudge();
    }

    /// Saves battery while nobody looks at the app. Items still leave and arrive at once where
    /// the other device can call this one.
    pub fn rest(&self, resting: bool) {
        if self.inner.pace.resting() != resting {
            self.inner.pace.rest(resting);
            // Tells the other devices.
            self.inner.conversation_wake.notify_one();
        }
    }

    /// Reconnect now, for example when the device wakes up or joins another network.
    pub fn reconnect(&self) {
        self.inner.discovery.refresh();
        self.inner.network_changed();
        self.inner.conversation_wake.notify_one();
        self.online.nudge();
    }

    pub fn online_status(&self) -> OnlineStatus {
        self.online.status()
    }

    pub fn online_action(
        &self,
        action: OnlineAction,
        result: impl FnOnce(Result<OnlineReply>) + Send + 'static,
    ) {
        let online = Arc::clone(&self.online);
        self.runtime
            .spawn(async move { result(online.perform(action).await) });
    }

    pub fn online_action_blocking(&self, action: OnlineAction) -> Result<OnlineReply> {
        self.runtime.block_on(self.online.perform(action))
    }

    pub fn waker(&self) -> Waker {
        Waker {
            inner: Arc::clone(&self.inner),
            online: Arc::clone(&self.online),
        }
    }

    pub fn wake_conversations(&self) {
        self.inner.conversation_wake.notify_one();
    }

    pub fn pair(&self, addresses: Vec<SocketAddr>, expected: Option<Uuid>) -> Result<()> {
        ensure!(
            addresses.iter().any(|address| self
                .inner
                .discovery
                .allows(canonical_address(*address).ip())),
            "No local or VPN address is available for this device"
        );
        self.schedule_pair(addresses, expected, None)
    }

    pub fn pair_endpoint(&self, endpoint: Endpoint) -> Result<()> {
        self.schedule_pair(Vec::new(), None, Some(endpoint))
    }

    fn schedule_pair(
        &self,
        addresses: Vec<SocketAddr>,
        expected: Option<Uuid>,
        endpoint: Option<Endpoint>,
    ) -> Result<()> {
        ensure!(
            self.inner.port != 0,
            "Enable local network access to pair by LAN."
        );
        let permit = Arc::clone(&self.inner.pairing)
            .try_acquire_owned()
            .context("Too many pairing requests are in progress")?;
        let inner = Arc::clone(&self.inner);
        self.runtime.spawn(async move {
            let _permit = permit;
            let result = async {
                let addresses = if let Some(endpoint) = &endpoint {
                    inner.resolve(endpoint).await?
                } else {
                    addresses
                };
                inner
                    .initiate_pair(addresses, expected, endpoint.as_ref())
                    .await
            }
            .await;
            if let Err(error) = result {
                let _ = inner.events.send(Event::PairFailed(format!("{error:#}")));
            }
        });
        Ok(())
    }

    pub fn pair_requests(&self) -> Vec<PairRequest> {
        self.inner
            .pending
            .lock()
            .expect("pair requests")
            .values()
            .map(|pending| pending.request.clone())
            .collect()
    }

    pub fn answer_pair(&self, id: Uuid, accepted: bool) -> Result<()> {
        let mut requests = self.inner.pending.lock().expect("pair requests");
        let pending = requests
            .get_mut(&id)
            .context("This pairing request has expired")?;
        let sender = pending
            .answer
            .take()
            .context("Your response was already sent")?;
        pending.request.confirmed = accepted;
        sender
            .send(accepted)
            .map_err(|_| anyhow!("This pairing request has expired"))
    }

    pub fn test_connection(&self, target: Endpoint) {
        let inner = Arc::clone(&self.inner);
        self.runtime.spawn(async move {
            let result = timeout(HANDSHAKE_TIME * 3, async {
                let addresses = inner.resolve(&target).await?;
                let (address, mut channel) = inner.dial_candidates(addresses, None, false).await?;
                channel.send_control(&Request::Probe).await?;
                expect_ready(channel.read_control().await?)?;
                Ok::<_, anyhow::Error>(address)
            })
            .await
            .context("Connection timed out")
            .and_then(|result| result);
            match result {
                Ok(address) => inner.log(
                    target,
                    true,
                    format!("N4TSUCLIP answered over encrypted TCP at {address}"),
                ),
                Err(error) => inner.log(target, false, format!("{error:#}")),
            }
        });
    }

    pub fn scan_subnet(&self) -> Result<()> {
        let socket = Arc::clone(self.udp.as_ref().context("UDP discovery is unavailable")?);
        let permit = Arc::clone(&self.scanning)
            .try_acquire_owned()
            .context("Search is already running")?;
        let inner = Arc::clone(&self.inner);
        let device = inner.store.device()?;
        *inner.discovery.scan.lock().expect("scan status") =
            "Searching local IPv4 addresses…".into();
        self.runtime.spawn(async move {
            let _permit = permit;
            inner.discovery.refresh();
            inner
                .discovery
                .scan_subnet(&socket, device, inner.port)
                .await;
        });
        Ok(())
    }
}

impl Drop for Lan {
    fn drop(&mut self) {
        if let Some(daemon) = &self.mdns {
            let _ = daemon.shutdown();
        }
    }
}

impl Inner {
    async fn resolve(&self, endpoint: &Endpoint) -> Result<Vec<SocketAddr>> {
        timeout(
            HANDSHAKE_TIME,
            endpoint.resolve(|ip| self.discovery.allows(ip)),
        )
        .await
        .with_context(|| format!("Address lookup timed out for {endpoint}"))?
    }

    async fn serve(self: Arc<Self>, listener: TcpListener) {
        loop {
            let (stream, source) = match listener.accept().await {
                Ok((stream, source)) => (stream, canonical_address(source)),
                Err(error) => {
                    let _ = self
                        .events
                        .send(Event::ServiceError(format!("LAN listener · {error}")));
                    time::sleep(Duration::from_secs(1)).await;
                    continue;
                }
            };
            if !self.discovery.allows(source.ip()) {
                continue;
            }
            let Ok(permit) = Arc::clone(&self.connections).try_acquire_owned() else {
                continue;
            };
            let this = Arc::clone(&self);
            tokio::spawn(async move {
                let _permit = permit;
                let Ok(Ok(mut channel)) = timeout(
                    HANDSHAKE_TIME * 2,
                    Channel::open(stream, &this.private_key, false),
                )
                .await
                else {
                    return;
                };
                let Ok(Ok(request)) = timeout(HANDSHAKE_TIME, channel.read_control()).await else {
                    return;
                };
                let result = match request {
                    Request::Pair { device, port } => {
                        let mut address = source;
                        address.set_port(port);
                        this.respond_pair(&mut channel, device, address).await
                    }
                    request => {
                        let deadline = match &request {
                            Request::Transfer { .. } | Request::Ping { pull: true, .. } => {
                                EXCHANGE_TIME
                            }
                            _ => REQUEST_TIME,
                        };
                        timeout(deadline, this.handle_request(&mut channel, source, request))
                            .await
                            .context("LAN request timed out")
                            .and_then(|result| result)
                    }
                };
                if let Err(error) = result {
                    let reply = Reply::Error(error.to_string());
                    let _ = timeout(Duration::from_secs(1), channel.send_control(&reply)).await;
                }
            });
        }
    }

    async fn handle_request(
        &self,
        channel: &mut Channel,
        source: SocketAddr,
        request: Request,
    ) -> Result<()> {
        match request {
            Request::Probe => channel.send_control(&Reply::Ready).await,
            Request::Ping {
                from,
                port,
                updates,
                removals,
                pull,
                applied,
                resting,
            } => {
                let peer = self.store.authenticate(from, &channel.remote_key)?;
                self.heard_from(&peer, source, port, pull)?;
                self.note_resting(peer.device.id, resting);
                let mut changed = false;
                if let Some(updates) = updates.as_deref().filter(|updates| !updates.is_empty()) {
                    changed |= self.store.receive_updates(&peer, updates)?;
                }
                let reply = if !removals.is_empty() {
                    changed |= self.store.receive_removals(&peer, &removals)?;
                    Reply::UpdatedWithRemovals
                } else if updates.is_some() {
                    Reply::Updated
                } else {
                    Reply::Ready
                };
                if changed {
                    let _ = self.events.send(Event::ConversationChanged);
                }
                self.note_applied(peer.device.id, &applied)?;
                channel.send_control(&reply).await?;
                if pull {
                    // Older devices never ask, so they always see a single reply.
                    let _ = self.offer_items(channel, &peer).await;
                    let applied = self.store.pending_applied(from)?;
                    if !applied.is_empty() {
                        channel
                            .send_control(&Reply::Applied(applied.clone()))
                            .await?;
                        self.store.acknowledge_applied(from, &applied)?;
                    }
                    let end = if self.pace.resting() {
                        Reply::Resting
                    } else {
                        Reply::Nothing
                    };
                    let _ = channel.send_control(&end).await;
                }
                Ok(())
            }
            Request::Transfer {
                from,
                port,
                header,
                resume,
            } => {
                let peer = self.store.authenticate(from, &channel.remote_key)?;
                self.receive_transfer(channel, &peer, header, resume)
                    .await?;
                self.heard_from(&peer, source, port, false)?;
                channel.send_control(&Reply::Received).await
            }
            Request::Pair { .. } => bail!("Unexpected pairing request"),
        }
    }

    async fn receive_transfer(
        &self,
        channel: &mut Channel,
        peer: &Peer,
        header: Header,
        resume: bool,
    ) -> Result<()> {
        header.validate()?;
        if self.store.already_received(peer, &header)? {
            return Ok(());
        }
        let _permit = timeout(IDLE_TIME, self.transfers.acquire())
            .await
            .context(BUSY)??;
        let key = (peer.device.id, header.id);
        let mut data = resume
            .then(|| self.take_partial(key, &header))
            .flatten()
            .unwrap_or_default();
        channel
            .send_control(&if data.is_empty() {
                Reply::SendData
            } else {
                Reply::SendFrom(data.len())
            })
            .await?;
        data.reserve_exact(header.size - data.len());
        if let Err(error) = self
            .receive_payload(channel, peer.device.id, &mut data, header.size)
            .await
        {
            if data.len() >= RESUME_BYTES {
                self.keep_partial(key, &header, data);
            }
            return Err(error);
        }
        let store = Arc::clone(&self.store);
        let peer = peer.clone();
        let (kind, clipboard) = (header.kind, header.for_clipboard());
        let row = tokio::task::spawn_blocking({
            let peer = peer.clone();
            move || {
                ensure!(
                    blake3::hash(&data).as_bytes() == &header.digest,
                    "Payload checksum did not match"
                );
                let item = header.item(data)?;
                store.record_incoming(&peer, &header, &item)
            }
        })
        .await??;
        if let Some(row) = row {
            let _ = self.events.send(Event::Incoming {
                row,
                peer: peer.device.id,
                name: peer.device.name,
                kind,
                clipboard,
            });
        }
        Ok(())
    }

    async fn receive_payload(
        &self,
        channel: &mut Channel,
        peer: Uuid,
        data: &mut Vec<u8>,
        size: usize,
    ) -> Result<()> {
        let mut noted = Instant::now();
        while data.len() < size {
            let remaining = size - data.len();
            let chunk = timeout(IDLE_TIME, channel.read(remaining.min(CHUNK_SIZE)))
                .await
                .context("The transfer stopped arriving")??;
            ensure!(!chunk.is_empty(), "Empty transfer frame");
            data.extend_from_slice(chunk);
            self.note_progress(peer, &mut noted);
        }
        Ok(())
    }

    /// Sends the payload the peer asked for and waits until it is saved there.
    async fn send_payload(
        &self,
        channel: &mut Channel,
        delivery: &Outgoing,
        reply: Reply,
        bytes: &[u8],
    ) -> Result<()> {
        let start = match reply {
            Reply::Received => return Ok(()),
            Reply::SendData => 0,
            Reply::SendFrom(start) => start,
            _ => bail!("Device declined the transfer"),
        };
        let rest = bytes.get(start..).context("Invalid resume position")?;
        let mut noted = Instant::now();
        for chunk in rest.chunks(CHUNK_SIZE) {
            timeout(IDLE_TIME, channel.send(chunk))
                .await
                .context("The transfer stopped moving")??;
            self.note_progress(delivery.peer, &mut noted);
        }
        if matches!(delivery.kind, Kind::Chat | Kind::File)
            && self.store.mark_dispatched(delivery.row)?
        {
            let _ = self.events.send(Event::ConversationChanged);
        }
        let reply = timeout(SAVE_TIME, channel.read_control())
            .await
            .context("Device did not confirm the transfer")??;
        ensure!(
            matches!(checked_reply(reply)?, Reply::Received),
            "Device did not acknowledge the transfer"
        );
        Ok(())
    }

    /// Hands queued items to a peer that connected here, for networks where this device cannot
    /// open a connection to it.
    async fn offer_items(&self, channel: &mut Channel, peer: &Peer) -> Result<()> {
        // A call to an address the peer just left can hold the claim for a few seconds.
        let mut claim = Claim::new(&self.sending, peer.device.id);
        for _ in 0..20 {
            if claim.is_some() {
                break;
            }
            time::sleep(Duration::from_millis(200)).await;
            claim = Claim::new(&self.sending, peer.device.id);
        }
        let Some(_claim) = claim else {
            return Ok(());
        };
        for _ in 0..MAX_PULLED {
            let Some(delivery) = self.store.next_for(peer.device.id)? else {
                break;
            };
            let Some((header, bytes)) = self.store.outgoing_payload(delivery.row)? else {
                break;
            };
            let result = async {
                timeout(IDLE_TIME, channel.send_control(&Reply::Offer(header))).await??;
                let reply = timeout(IDLE_TIME * 2, channel.read_control())
                    .await
                    .context("Device did not answer the offer")??;
                self.send_payload(channel, &delivery, checked_reply(reply)?, &bytes)
                    .await
            }
            .await;
            if let Err(error) = result {
                self.postpone(&delivery, &error);
                return Err(error);
            }
            self.store.acknowledge(delivery.row)?;
            let _ = self.events.send(Event::Delivered);
        }
        Ok(())
    }

    /// Collects what the peer has queued for this device over an open heartbeat.
    async fn pull_items(&self, channel: &mut Channel, peer: &Peer) {
        while let Ok(Ok(next)) = timeout(IDLE_TIME, channel.read_control()).await {
            let header = match next {
                Reply::Offer(header) => header,
                Reply::Applied(ids) => {
                    let _ = self.note_applied(peer.device.id, &ids);
                    continue;
                }
                end => {
                    self.note_resting(peer.device.id, matches!(end, Reply::Resting));
                    break;
                }
            };
            let reply = match self.receive_transfer(channel, peer, header, true).await {
                Ok(()) => Reply::Received,
                Err(error) => Reply::Error(error.to_string()),
            };
            let failed = matches!(reply, Reply::Error(_));
            if !matches!(
                timeout(IDLE_TIME, channel.send_control(&reply)).await,
                Ok(Ok(()))
            ) || failed
            {
                break;
            }
        }
    }

    fn note_resting(&self, peer: Uuid, resting: bool) {
        if let Some(link) = self.links.lock().expect("peer links").get_mut(&peer) {
            link.resting = resting;
        }
    }

    fn note_applied(&self, peer: Uuid, ids: &[Uuid]) -> Result<()> {
        if !ids.is_empty() && self.store.receive_applied(peer, ids)? {
            let _ = self.events.send(Event::Applied);
        }
        Ok(())
    }

    fn take_partial(&self, key: (Uuid, Uuid), header: &Header) -> Option<Vec<u8>> {
        let mut partials = self.partials.lock().expect("partial transfers");
        partials.retain(|_, partial| partial.at.elapsed() < RESUME_FOR);
        partials
            .remove(&key)
            .filter(|partial| {
                partial.digest == header.digest
                    && partial.size == header.size
                    && partial.data.len() < header.size
            })
            .map(|partial| partial.data)
    }

    fn keep_partial(&self, key: (Uuid, Uuid), header: &Header, data: Vec<u8>) {
        let mut partials = self.partials.lock().expect("partial transfers");
        partials.insert(
            key,
            Partial {
                digest: header.digest,
                size: header.size,
                data,
                at: Instant::now(),
            },
        );
        while partials
            .values()
            .map(|partial| partial.data.len())
            .sum::<usize>()
            > 2 * MAX_FILE_BYTES
        {
            let oldest = partials
                .iter()
                .min_by_key(|(_, partial)| partial.at)
                .map(|(key, _)| *key)
                .expect("a kept transfer");
            partials.remove(&oldest);
        }
    }

    async fn initiate_pair(
        &self,
        addresses: Vec<SocketAddr>,
        expected: Option<Uuid>,
        endpoint: Option<&Endpoint>,
    ) -> Result<()> {
        let (address, mut channel) = self.dial_candidates(addresses, None, true).await?;
        let exchange = async {
            timeout(
                HANDSHAKE_TIME,
                channel.send_control(&Request::Pair {
                    device: self.store.device()?,
                    port: self.port,
                }),
            )
            .await??;
            let reply = timeout(HANDSHAKE_TIME, channel.read_control())
                .await
                .context("Device did not answer the pairing request")??;
            let Reply::Pair { device, port } = checked_reply(reply)? else {
                bail!("Device did not accept the pairing request")
            };
            ensure!(
                expected.is_none_or(|id| device.id == id),
                "Discovered device identity changed"
            );
            ensure!(port != 0, "Invalid peer port");
            // Keep the reached port when the address goes through a port forward.
            self.verify_pair(&mut channel, device, address, false, endpoint)
                .await
        }
        .await;
        if let Err(error) = &exchange {
            self.log(address, false, error.to_string());
        }
        exchange
    }

    async fn respond_pair(
        self: &Arc<Self>,
        channel: &mut Channel,
        device: Device,
        address: SocketAddr,
    ) -> Result<()> {
        let _permit = self
            .pairing
            .try_acquire()
            .context("Too many pairing requests are in progress")?;
        let result = self.verify_pair(channel, device, address, true, None).await;
        if let Err(error) = &result {
            let _ = self.events.send(Event::PairFailed(error.to_string()));
        }
        result
    }

    async fn verify_pair(
        &self,
        channel: &mut Channel,
        device: Device,
        address: SocketAddr,
        incoming: bool,
        endpoint: Option<&Endpoint>,
    ) -> Result<()> {
        ensure!(
            device.valid() && device.id != self.id && address.port() != 0,
            "Invalid pairing identity"
        );
        if let Some(saved) = self.store.peer(device.id)? {
            ensure!(
                saved.public_key == channel.remote_key,
                "Device key changed. Remove the saved device before pairing again."
            );
        }
        let id = Uuid::new_v4();
        let (answer, decision) = oneshot::channel();
        {
            let mut requests = self.pending.lock().expect("pair requests");
            ensure!(
                !requests
                    .values()
                    .any(|request| request.request.device.id == device.id),
                "Pairing with this device is already in progress"
            );
            let request = PairRequest {
                id,
                device: device.clone(),
                address,
                code: channel.code.clone(),
                incoming,
                confirmed: false,
            };
            requests.insert(
                id,
                Pending {
                    request,
                    answer: Some(answer),
                },
            );
        }
        if incoming {
            let _ = self.events.send(Event::PairRequested);
        }
        let result = timeout(PAIR_TIME, async {
            if incoming {
                channel
                    .send_control(&Reply::Pair {
                        device: self.store.device()?,
                        port: self.port,
                    })
                    .await?;
            }
            let agreed = decision.await.context("Pairing request closed")?;
            channel.send_control(&Reply::Decision(agreed)).await?;
            ensure!(agreed, "Pairing declined");
            let reply = checked_reply(channel.read_control().await?)?;
            ensure!(
                matches!(reply, Reply::Decision(true)),
                "The other device declined pairing"
            );
            self.store
                .trust(&device, &channel.remote_key, address, endpoint)?;
            self.reached(device.id, address);
            self.log(address, true, format!("Paired with {}", device.name));
            self.wake.notify_one();
            let _ = self.events.send(Event::Paired(device.name));
            Ok(())
        })
        .await
        .context("Pairing expired")
        .and_then(|result| result);
        self.pending.lock().expect("pair requests").remove(&id);
        result
    }

    async fn dial_candidates(
        &self,
        addresses: Vec<SocketAddr>,
        pin: Option<[u8; 32]>,
        log: bool,
    ) -> Result<(SocketAddr, Channel)> {
        let mut tried = BTreeSet::new();
        let mut attempts = JoinSet::new();
        for address in addresses
            .into_iter()
            .map(canonical_address)
            .filter(|address| {
                address.port() != 0
                    && self.discovery.allows(address.ip())
                    // A peer behind NAT can appear at this device's own address.
                    && !(address.port() == self.port && self.discovery.is_own_address(address.ip()))
                    && tried.insert(*address)
            })
            .take(MAX_ADDRESSES + 4)
        {
            let secret = self.private_key;
            attempts.spawn(async move { (address, dial(address, &secret, pin).await) });
        }
        let mut errors = Vec::new();
        while let Some(result) = attempts.join_next().await {
            let (address, result) = result?;
            match result {
                Ok(channel) => return Ok((address, channel)),
                Err(error) => {
                    let reason = format!("{error:#}");
                    if log {
                        self.log(address, false, reason.clone());
                    }
                    errors.push(reason);
                }
            }
        }
        if errors.is_empty() {
            bail!("No usable local or VPN address");
        }
        bail!("{}", errors.join(" · "))
    }

    async fn dial_peer(&self, peer: &Peer, log: bool) -> Result<(SocketAddr, Channel)> {
        let mut addresses = vec![peer.address];
        addresses.extend(self.discovery.candidates(peer.device.id));
        if let Some(endpoint) = peer
            .endpoint
            .as_deref()
            .and_then(|value| parse_endpoint(value).ok())
            && let Ok(resolved) = self.resolve(&endpoint).await
        {
            addresses.extend(resolved);
        }
        addresses.extend(self.store.routes(peer.device.id)?);
        self.dial_candidates(addresses, Some(peer.public_key), log)
            .await
    }

    async fn run_heartbeats(self: Arc<Self>) {
        let mut last = None;
        let mut checked = SystemTime::now();
        loop {
            let timed = tokio::select! {
                _ = self.pace.wait(last, HEARTBEAT, RESTING_PULL) => {
                    last = Some(time::Instant::now());
                    // Monotonic timers can stop during sleep, so compare the wall clock.
                    let slept = checked.elapsed().is_ok_and(|gap| gap > HEARTBEAT * 4);
                    checked = SystemTime::now();
                    if self.discovery.refresh() || slept {
                        self.network_changed();
                    }
                    true
                }
                _ = self.conversation_wake.notified() => false,
            };
            let Ok(peers) = self.store.peers() else {
                continue;
            };
            let resting = self.pace.resting();
            for peer in peers.into_iter().filter(|peer| !peer.is_online_peer()) {
                let links = self.links.lock().expect("peer links");
                if timed
                    && links
                        .get(&peer.device.id)
                        .is_some_and(|link| !link.due(resting))
                {
                    continue;
                }
                drop(links);
                // Each peer has its own task, so one that is offline never delays the others.
                tokio::spawn(Arc::clone(&self).heartbeat(peer));
            }
        }
    }

    async fn heartbeat(self: Arc<Self>, peer: Peer) {
        let id = peer.device.id;
        let Some(claim) = Claim::new(&self.beating, id) else {
            // Reactions and receipts made meanwhile go out as soon as this heartbeat ends.
            self.beat_again.lock().expect("busy peers").insert(id);
            return;
        };
        self.beat_again.lock().expect("busy peers").remove(&id);
        let result = timeout(HANDSHAKE_TIME * 3, async {
            let (address, mut channel) = self.dial_peer(&peer, false).await?;
            let mut updates = self.store.pending_updates(&peer)?;
            let removals = self.store.pending_removals(&peer)?;
            let applied = self.store.pending_applied(id)?;
            // Leave space in the LAN control frame for message removals and copy reports.
            if !removals.is_empty() {
                updates.truncate(16);
            }
            if !applied.is_empty() {
                updates.truncate(12);
            }
            channel
                .send_control(&Request::Ping {
                    from: self.id,
                    port: self.port,
                    updates: Some(updates.clone()),
                    removals: removals.clone(),
                    pull: true,
                    applied: applied.clone(),
                    resting: self.pace.resting(),
                })
                .await?;
            let reply = checked_reply(channel.read_control().await?)?;
            match reply {
                Reply::Updated | Reply::UpdatedWithRemovals => {
                    if !updates.is_empty() {
                        self.store.acknowledge_updates(&peer, &updates)?;
                    }
                    if matches!(reply, Reply::UpdatedWithRemovals) && !removals.is_empty() {
                        self.store.acknowledge_removals(&peer, &removals)?;
                    }
                }
                Reply::Ready => {}
                _ => bail!("Device did not acknowledge the heartbeat"),
            }
            self.store.acknowledge_applied(id, &applied)?;
            self.dialed(&peer, address)?;
            Ok(channel)
        })
        .await
        .context("Heartbeat timed out")
        .and_then(|result| result);
        match result {
            Ok(mut channel) => {
                self.pull_items(&mut channel, &peer).await;
                drop(claim);
                if self.beat_again.lock().expect("busy peers").remove(&id) {
                    self.conversation_wake.notify_one();
                }
            }
            Err(error) => self.missed(&peer, &error),
        }
    }

    /// Starts over with every address after sleep or a change of network.
    fn network_changed(&self) {
        for link in self.links.lock().expect("peer links").values_mut() {
            link.misses = 0;
            link.dialed = None;
            link.called = None;
        }
        if let Err(error) = self.store.retry_connections(None) {
            let _ = self
                .events
                .send(Event::ServiceError(format!("Update outbox · {error}")));
        }
        self.wake.notify_one();
    }

    async fn run_outbox(self: Arc<Self>) {
        let mut last = None;
        loop {
            tokio::select! {
                _ = self.wake.notified() => {}
                _ = self.pace.wait(last, Duration::from_millis(650), RESTING_PULL) => {}
            }
            last = Some(time::Instant::now());
            let deliveries = match self.store.due() {
                Ok(deliveries) => deliveries,
                Err(error) => {
                    let _ = self
                        .events
                        .send(Event::ServiceError(format!("Read outbox · {error}")));
                    time::sleep(Duration::from_secs(3)).await;
                    continue;
                }
            };
            for delivery in deliveries {
                if self
                    .sending
                    .lock()
                    .expect("busy peers")
                    .contains(&delivery.peer)
                    || self
                        .links
                        .lock()
                        .expect("peer links")
                        .get(&delivery.peer)
                        .is_some_and(Link::collects)
                {
                    continue;
                }
                let inner = Arc::clone(&self);
                // Peers send side by side, so a large file to one does not hold up the rest.
                tokio::spawn(async move {
                    let Some(claim) = Claim::new(&inner.sending, delivery.peer) else {
                        return;
                    };
                    let started = Instant::now();
                    let result = inner.deliver(&delivery).await;
                    if let Err(error) = &result {
                        inner.postpone(&delivery, error);
                    }
                    drop(claim);
                    // The peer may have come back while this attempt still called its old address.
                    if result.is_ok() || inner.returned_since(&delivery, started) {
                        inner.wake.notify_one();
                    }
                });
            }
        }
    }

    fn returned_since(&self, delivery: &Outgoing, started: Instant) -> bool {
        let returned = self
            .links
            .lock()
            .expect("peer links")
            .get(&delivery.peer)
            .and_then(|link| link.returned)
            .is_some_and(|at| at > started);
        returned && self.store.retry_connections(Some(delivery.peer)).is_ok()
    }

    fn postpone(&self, delivery: &Outgoing, error: &anyhow::Error) {
        let refused = error
            .downcast_ref::<Refused>()
            .is_some_and(|refused| !refused.0.starts_with("Receiver is busy"));
        let reason: String = error.to_string().chars().take(420).collect();
        if let Err(error) = self.store.retry_later(delivery, &reason, refused) {
            let _ = self
                .events
                .send(Event::ServiceError(format!("Update outbox · {error}")));
        }
    }

    async fn run_archives(self: Arc<Self>) {
        let mut last = None;
        let mut previous_error = None;
        loop {
            self.pace
                .wait(last, Duration::from_millis(750), RESTING_HEARTBEAT)
                .await;
            last = Some(time::Instant::now());
            let store = Arc::clone(&self.store);
            let result = tokio::task::spawn_blocking(move || store.flush_archives())
                .await
                .context("Archive writer stopped")
                .and_then(|result| result);
            let error = result
                .err()
                .map(|error| format!("Save conversation archive · {error}"));
            if error != previous_error {
                if let Some(error) = &error {
                    let _ = self.events.send(Event::ServiceError(error.clone()));
                }
                previous_error = error;
            }
        }
    }

    async fn deliver(&self, delivery: &Outgoing) -> Result<()> {
        let Some(peer) = self
            .store
            .peer(delivery.peer)?
            .filter(|peer| !peer.is_online_peer())
        else {
            return Ok(());
        };
        // Repeated failures for an absent device would push useful checks out of the list.
        let (address, mut channel) = self
            .dial_peer(&peer, delivery.attempts < 2)
            .await
            .inspect_err(|error| self.missed(&peer, error))?;
        let Some((header, bytes)) = self.store.outgoing_payload(delivery.row)? else {
            return Ok(());
        };
        timeout(
            IDLE_TIME,
            channel.send_control(&Request::Transfer {
                from: self.id,
                port: self.port,
                header,
                resume: true,
            }),
        )
        .await??;
        let reply = timeout(IDLE_TIME * 2, channel.read_control())
            .await
            .context("Device did not answer the transfer")??;
        self.send_payload(&mut channel, delivery, checked_reply(reply)?, &bytes)
            .await?;
        self.store.acknowledge(delivery.row)?;
        self.dialed(&peer, address)?;
        let _ = self.events.send(Event::Delivered);
        Ok(())
    }

    /// A connection opened by the peer.
    fn heard_from(
        &self,
        peer: &Peer,
        mut address: SocketAddr,
        port: u16,
        pull: bool,
    ) -> Result<()> {
        ensure!(port > 0, "Invalid peer port");
        address.set_port(port);
        let known_good = {
            let mut links = self.links.lock().expect("peer links");
            let link = links
                .entry(peer.device.id)
                .or_insert_with(|| Link::new(peer.address));
            link.called = Some(Instant::now());
            if pull {
                link.pulled = link.called;
            }
            link.answered
                .is_some_and(|at| at.elapsed() < REDIAL_TIME && link.misses == 0)
        };
        // A NAT or second adapter can hide the address that works from this side.
        if peer.endpoint.is_none() && !known_good {
            self.store.note_address(peer, address)?;
            self.reached(peer.device.id, address);
        } else {
            self.reached(peer.device.id, peer.address);
        }
        Ok(())
    }

    /// The peer answered a connection from this device.
    fn dialed(&self, peer: &Peer, address: SocketAddr) -> Result<()> {
        self.store.note_address(peer, address)?;
        if let Some(link) = self
            .links
            .lock()
            .expect("peer links")
            .get_mut(&peer.device.id)
        {
            link.misses = 0;
            link.answered = Some(Instant::now());
        }
        self.reached(peer.device.id, address);
        Ok(())
    }

    fn reached(&self, id: Uuid, address: SocketAddr) {
        let returned = {
            let mut links = self.links.lock().expect("peer links");
            let link = links.entry(id).or_insert_with(|| Link::new(address));
            let returned = !link.reachable();
            link.address = address;
            link.seen = Some(Instant::now());
            if returned {
                link.returned = link.seen;
            }
            returned
        };
        // Deliver what waited for this device instead of sitting out the retry delay.
        if returned && self.store.retry_connections(Some(id)).is_ok() {
            self.wake.notify_one();
        }
    }

    fn missed(&self, peer: &Peer, error: &anyhow::Error) {
        let mut links = self.links.lock().expect("peer links");
        let link = links
            .entry(peer.device.id)
            .or_insert_with(|| Link::new(peer.address));
        link.misses = link.misses.saturating_add(1);
        link.dialed = Some(Instant::now());
        link.last_error = Some(error.to_string());
    }

    /// A long transfer proves the peer is there even when heartbeats wait their turn.
    fn note_progress(&self, peer: Uuid, noted: &mut Instant) {
        if noted.elapsed() >= Duration::from_secs(2) {
            *noted = Instant::now();
            if let Some(link) = self.links.lock().expect("peer links").get_mut(&peer) {
                link.seen = Some(Instant::now());
            }
        }
    }

    fn log(&self, target: impl Display, success: bool, message: String) {
        let target = target.to_string();
        let mut checks = self.checks.lock().expect("connection checks");
        if checks.front().is_some_and(|entry| {
            entry.target == target && entry.message == message && now() - entry.at < 4
        }) {
            return;
        }
        let check = Check {
            target,
            message: message.chars().take(420).collect(),
            success,
            at: now(),
        };
        if let Err(error) = self.store.record_check(&check) {
            let _ = self.events.send(Event::ServiceError(format!(
                "Cache connection check · {error}"
            )));
        }
        checks.push_front(check);
        checks.truncate(RETAIN_CHECKS);
    }
}

async fn dial(address: SocketAddr, secret: &[u8; 32], pin: Option<[u8; 32]>) -> Result<Channel> {
    timeout(HANDSHAKE_TIME, async {
        let stream = TcpStream::connect(address)
            .await
            .with_context(|| format!("TCP connection failed at {address}"))?;
        let channel = Channel::open(stream, secret, true)
            .await
            .with_context(|| format!("Encrypted handshake failed at {address}"))?;
        ensure!(
            pin.is_none_or(|key| key == channel.remote_key),
            "Paired device key changed at {address}"
        );
        Ok(channel)
    })
    .await
    .with_context(|| format!("No response from {address}"))?
}

fn checked_reply(reply: Reply) -> Result<Reply> {
    match reply {
        Reply::Error(reason) => Err(Refused(
            reason
                .chars()
                .filter(|ch| !ch.is_control())
                .take(350)
                .collect(),
        )
        .into()),
        reply => Ok(reply),
    }
}

fn expect_ready(reply: Reply) -> Result<()> {
    ensure!(
        matches!(checked_reply(reply)?, Reply::Ready),
        "Unexpected response from device"
    );
    Ok(())
}
