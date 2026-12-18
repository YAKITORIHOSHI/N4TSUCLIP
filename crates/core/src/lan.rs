use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fmt::Display,
    net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener as StdListener, UdpSocket as StdUdp},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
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
    Check, Device, Endpoint, Kind, Peer, Store,
    discovery::{Discovery, Interface, NearbyDevice},
    endpoint::{MAX_ADDRESSES, canonical_address},
    model::now,
    online::{Online, OnlineAction, OnlineReply, OnlineStatus},
    parse_endpoint,
    store::{Outgoing, RETAIN_CHECKS},
    wire::{CHUNK_SIZE, Channel, Header, Reply, Request},
};

pub const DEFAULT_PORT: u16 = 47473;
const HANDSHAKE_TIME: Duration = Duration::from_secs(3);
const REQUEST_TIME: Duration = Duration::from_secs(35);
const FILE_TIME: Duration = Duration::from_secs(180);
const PAIR_TIME: Duration = Duration::from_secs(120);
const PRESENT_FOR: Duration = Duration::from_secs(24);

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
    },
    Delivered,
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
    checked: Instant,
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
    presence: Mutex<BTreeMap<Uuid, PeerPresence>>,
    checks: Mutex<VecDeque<Check>>,
    events: broadcast::Sender<Event>,
    connections: Arc<Semaphore>,
    transfers: Semaphore,
    pairing: Arc<Semaphore>,
    wake: Notify,
    conversation_wake: Notify,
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
            presence: Mutex::new(BTreeMap::new()),
            checks: Mutex::new(checks.into()),
            events,
            connections: Arc::new(Semaphore::new(16)),
            transfers: Semaphore::new(2),
            pairing: Arc::new(Semaphore::new(3)),
            wake: Notify::new(),
            conversation_wake: Notify::new(),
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
        runtime.spawn(Arc::clone(&online).run());

        let mut mdns = None;
        let mut udp = None;
        if discover {
            match ServiceDaemon::new() {
                Ok(daemon) => {
                    runtime.spawn(Arc::clone(&inner.discovery).run_mdns(
                        daemon.clone(),
                        Arc::clone(&inner.store),
                        port,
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
        let mut presence = self
            .inner
            .presence
            .lock()
            .expect("peer presence")
            .get(&peer)?
            .clone();
        presence.reachable &= presence.checked.elapsed() < PRESENT_FOR;
        Some(presence)
    }

    pub fn wake_outbox(&self) {
        self.inner.wake.notify_one();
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
                    HANDSHAKE_TIME,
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
                            Request::Transfer { header, .. } => transfer_time(header.kind),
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
            } => {
                let peer = self.store.authenticate(from, &channel.remote_key)?;
                self.peer_success(&peer, source, Some(port))?;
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
                channel.send_control(&reply).await
            }
            Request::Transfer { from, port, header } => {
                let peer = self.store.authenticate(from, &channel.remote_key)?;
                self.receive_transfer(channel, &peer, header).await?;
                self.peer_success(&peer, source, Some(port))?;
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
    ) -> Result<()> {
        header.validate()?;
        if self.store.already_received(peer, &header)? {
            return Ok(());
        }
        let _permit = self
            .transfers
            .try_acquire()
            .context("Receiver is busy. The outbox will retry.")?;
        channel.send_control(&Reply::SendData).await?;
        let mut data = Vec::with_capacity(header.size);
        while data.len() < header.size {
            let remaining = header.size - data.len();
            let chunk = channel.read(remaining.min(CHUNK_SIZE)).await?;
            ensure!(!chunk.is_empty(), "Empty transfer frame");
            data.extend_from_slice(chunk);
        }
        let store = Arc::clone(&self.store);
        let peer = peer.clone();
        let kind = header.kind;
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
            });
        }
        Ok(())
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
            self.mark_presence(device.id, address, None);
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
                address.port() != 0 && self.discovery.allows(address.ip()) && tried.insert(*address)
            })
            .take(MAX_ADDRESSES + 1)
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
        if let Some(endpoint) = peer
            .endpoint
            .as_deref()
            .and_then(|value| parse_endpoint(value).ok())
            && let Ok(resolved) = self.resolve(&endpoint).await
        {
            addresses.extend(resolved);
        }
        addresses.extend(self.discovery.candidates(peer.device.id));
        self.dial_candidates(addresses, Some(peer.public_key), log)
            .await
    }

    async fn run_heartbeats(self: Arc<Self>) {
        let mut interval = time::interval(Duration::from_secs(7));
        interval.set_missed_tick_behavior(time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = interval.tick() => self.discovery.refresh(),
                _ = self.conversation_wake.notified() => {}
            }
            let Ok(peers) = self.store.peers() else {
                continue;
            };
            for batch in peers.chunks(6) {
                let mut checks = JoinSet::new();
                for peer in batch.iter().filter(|peer| !peer.is_online_peer()).cloned() {
                    let inner = Arc::clone(&self);
                    checks.spawn(async move {
                        let result = timeout(HANDSHAKE_TIME * 2, async {
                            let (address, mut channel) = inner.dial_peer(&peer, false).await?;
                            let mut updates = inner.store.pending_updates(&peer)?;
                            let removals = inner.store.pending_removals(&peer)?;
                            if !removals.is_empty() {
                                // Leave space in the LAN control frame for message removals.
                                updates.truncate(16);
                            }
                            channel
                                .send_control(&Request::Ping {
                                    from: inner.id,
                                    port: inner.port,
                                    updates: Some(updates.clone()),
                                    removals: removals.clone(),
                                })
                                .await?;
                            let reply = checked_reply(channel.read_control().await?)?;
                            match reply {
                                Reply::Updated | Reply::UpdatedWithRemovals => {
                                    if !updates.is_empty() {
                                        inner.store.acknowledge_updates(&peer, &updates)?;
                                    }
                                    if matches!(reply, Reply::UpdatedWithRemovals)
                                        && !removals.is_empty()
                                    {
                                        inner.store.acknowledge_removals(&peer, &removals)?;
                                    }
                                }
                                Reply::Ready => {}
                                _ => bail!("Device did not acknowledge the heartbeat"),
                            }
                            inner.peer_success(&peer, address, None)
                        })
                        .await
                        .context("Heartbeat timed out")
                        .and_then(|result| result);
                        if let Err(error) = result {
                            inner.mark_presence(
                                peer.device.id,
                                peer.address,
                                Some(error.to_string()),
                            );
                        }
                    });
                }
                while checks.join_next().await.is_some() {}
            }
        }
    }

    async fn run_outbox(self: Arc<Self>) {
        let mut tick = time::interval(Duration::from_millis(650));
        loop {
            tokio::select! {
                _ = self.wake.notified() => {}
                _ = tick.tick() => {}
            }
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
            let mut batch = JoinSet::new();
            for delivery in deliveries {
                let inner = Arc::clone(&self);
                batch.spawn(async move {
                    let result = timeout(transfer_time(delivery.kind), inner.deliver(&delivery))
                        .await
                        .context("Transfer timed out")
                        .and_then(|result| result);
                    if let Err(error) = result {
                        let reason: String = error.to_string().chars().take(420).collect();
                        if let Err(error) = inner.store.retry_later(&delivery, &reason) {
                            let _ = inner
                                .events
                                .send(Event::ServiceError(format!("Update outbox · {error}")));
                        }
                    }
                });
            }
            while batch.join_next().await.is_some() {}
        }
    }

    async fn run_archives(self: Arc<Self>) {
        let mut tick = time::interval(Duration::from_millis(750));
        tick.set_missed_tick_behavior(time::MissedTickBehavior::Delay);
        let mut previous_error = None;
        loop {
            tick.tick().await;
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
        let (address, mut channel) = self.dial_peer(&peer, true).await?;
        let Some((header, bytes)) = self.store.outgoing_payload(delivery.row)? else {
            return Ok(());
        };
        let conversation = header.kind.is_conversation();
        channel
            .send_control(&Request::Transfer {
                from: self.id,
                port: self.port,
                header,
            })
            .await?;
        let reply = checked_reply(channel.read_control().await?)?;
        match reply {
            Reply::SendData => {
                for chunk in bytes.chunks(CHUNK_SIZE) {
                    channel.send(chunk).await?;
                }
                if conversation && self.store.mark_dispatched(delivery.row)? {
                    let _ = self.events.send(Event::ConversationChanged);
                }
                ensure!(
                    matches!(
                        checked_reply(channel.read_control().await?)?,
                        Reply::Received
                    ),
                    "Device did not acknowledge the transfer"
                );
            }
            Reply::Received => {}
            _ => bail!("Device declined the transfer"),
        }
        self.store.acknowledge(delivery.row)?;
        self.peer_success(&peer, address, None)?;
        let _ = self.events.send(Event::Delivered);
        Ok(())
    }

    fn peer_success(
        &self,
        peer: &Peer,
        mut address: SocketAddr,
        announced_port: Option<u16>,
    ) -> Result<()> {
        if let Some(port) = announced_port {
            ensure!(port > 0, "Invalid peer port");
            if peer.endpoint.is_some() {
                address = peer.address;
            } else {
                address.set_port(port);
            }
        }
        self.store.note_address(peer, address)?;
        self.mark_presence(peer.device.id, address, None);
        Ok(())
    }

    fn mark_presence(&self, id: Uuid, address: SocketAddr, last_error: Option<String>) {
        let presence = PeerPresence {
            reachable: last_error.is_none(),
            address,
            last_error,
            checked: Instant::now(),
        };
        self.presence
            .lock()
            .expect("peer presence")
            .insert(id, presence);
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

fn transfer_time(kind: Kind) -> Duration {
    if kind == Kind::File {
        FILE_TIME
    } else {
        REQUEST_TIME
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
        Reply::Error(reason) => bail!(
            "{}",
            reason
                .chars()
                .filter(|ch| !ch.is_control())
                .take(350)
                .collect::<String>()
        ),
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
