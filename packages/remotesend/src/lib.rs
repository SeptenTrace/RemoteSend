//! One engine for the native app and the CLI. LAN protocol v2 remains separate.
mod activity;
#[cfg(unix)]
pub mod local;
mod path;
mod store;
pub mod transfer;
mod upload;
mod wire;
use activity::{Activity, Job};
use anyhow::{Context, Result, bail, ensure};
use iroh::{
    Endpoint, EndpointAddr, EndpointId, RelayMode, RelayUrl, TransportAddr,
    endpoint::{BindError, Connection, RecvStream, SendStream, presets},
};
use path::{Path, ipv6_hints, refreshed_addr, wait_direct};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use store::{Peer, Store, label};
use tokio::{
    sync::{Semaphore, oneshot},
    task::JoinSet,
    time::{sleep, timeout},
};
use tokio_util::sync::CancellationToken;
use transfer::Summary;
pub use upload::DirectRequired;
use wire::{ALPN, Hello, Reply, Ticket};

const INVITE: Duration = Duration::from_secs(300);
const CONNECT: Duration = Duration::from_secs(18);
const CONTROL: Duration = Duration::from_secs(10);
const DECIDE: Duration = Duration::from_secs(75);

#[derive(Clone, Deserialize, PartialEq, Eq)]
pub struct Config {
    pub home: PathBuf,
    pub inbox: PathBuf,
    pub name: String,
    #[serde(default)]
    pub relay: Option<String>,
    #[serde(default)]
    pub relay_only: bool,
}

struct Invite {
    token: [u8; 32],
    expires: Instant,
    auto: bool,
}
struct Request {
    peer: EndpointId,
    summary: Summary,
    decision: oneshot::Sender<bool>,
}
struct Access {
    db: Store,
    invite: Option<Invite>,
    preparing_invite: CancellationToken,
    pending: HashMap<String, Request>,
    seen: HashMap<EndpointId, (Instant, Path)>,
}
/// A device's stored trust is necessary but never sufficient to enable uploads.
/// Short-lived CLI commands explicitly select a narrower lifetime policy.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Incoming {
    Disabled,
    PairingOnly,
    Receive,
}

pub struct Node {
    incoming: Incoming,
    ipv6_only: bool,
    pub config: Config,
    ep: Endpoint,
    relays: RelayMode,
    access: Mutex<Access>,
    activity: Arc<Mutex<Activity>>,
    stop: CancellationToken,
    workers: Mutex<Vec<tokio::task::JoinHandle<()>>>,
    network_changed: tokio::sync::Notify,
}

impl Node {
    pub async fn start(config: Config, monitor: bool) -> Result<Arc<Self>> {
        Self::start_with_policy(config, monitor, Incoming::Receive).await
    }

    pub async fn start_with_policy(
        config: Config,
        monitor: bool,
        incoming: Incoming,
    ) -> Result<Arc<Self>> {
        Self::start_inner(config, monitor, incoming, false, false).await
    }

    /// A diagnostic sender with no IPv4 socket, public discovery or relay.
    /// It can only reach stored IPv6 addresses for already paired receivers.
    pub async fn start_ipv6_sender(mut config: Config) -> Result<Arc<Self>> {
        ensure!(
            !config.relay_only
                && matches!(config.relay.as_deref(), None | Some("auto" | "off" | "")),
            "IPv6-only is incompatible with a forced or custom relay"
        );
        config.relay = Some("off".into());
        Self::start_inner(config, false, Incoming::Disabled, true, false).await
    }

    async fn start_inner(
        mut config: Config,
        monitor: bool,
        incoming: Incoming,
        ipv6_only: bool,
        existing: bool,
    ) -> Result<Arc<Self>> {
        config.name = label(&config.name)?;
        ensure!(config.inbox.is_absolute(), "inbox must be an absolute path");
        let (mut db, key) = Store::open(&config.home, existing)?;
        if incoming == Incoming::Receive {
            std::fs::create_dir_all(&config.inbox)?;
            ensure!(config.inbox.symlink_metadata()?.is_dir(), "invalid inbox");
            ensure!(
                !config
                    .home
                    .canonicalize()?
                    .starts_with(config.inbox.canonicalize()?),
                "keep the profile outside the inbox"
            );
        }
        let relays = match config.relay.as_deref().unwrap_or("auto") {
            "auto" | "" => RelayMode::Default,
            "off" => RelayMode::Disabled,
            value => {
                let url: RelayUrl = value.parse().context("invalid relay URL")?;
                ensure!(
                    url.scheme() == "https"
                        && url.host().is_some()
                        && url.username().is_empty()
                        && url.password().is_none()
                        && url.query().is_none()
                        && url.fragment().is_none(),
                    "use a trusted HTTPS relay URL without credentials, query or fragment"
                );
                RelayMode::custom([url])
            }
        };
        ensure!(
            !(config.relay_only && matches!(relays, RelayMode::Disabled)),
            "relay-only needs a relay"
        );
        let builder = || {
            let builder = if matches!(relays, RelayMode::Default) {
                Endpoint::builder(presets::N0)
            } else {
                Endpoint::builder(presets::Minimal)
            };
            let builder = builder
                .secret_key(key.clone())
                .alpns(if incoming == Incoming::Disabled {
                    vec![]
                } else {
                    vec![ALPN.to_vec()]
                })
                .relay_mode(relays.clone());
            if config.relay_only || ipv6_only {
                builder.clear_ip_transports()
            } else {
                builder
            }
        };
        // Keep both families reachable at the ports advertised during pairing.
        // An occupied port must not permanently disable the other family. The
        // default builder uses an optional ephemeral IPv6 socket on v4-only hosts.
        let v4 = db.state.port;
        let v6 = db.state.port_v6;
        let bind = |port4: u16, port6: u16| {
            let mut b = builder();
            if port4 != 0 && !ipv6_only {
                b = b.bind_addr((std::net::Ipv4Addr::UNSPECIFIED, port4))?;
            }
            if port6 != 0 || ipv6_only {
                b = b.bind_addr((std::net::Ipv6Addr::UNSPECIFIED, port6))?;
            }
            Ok::<_, anyhow::Error>(b)
        };
        let preferred_v4 = if ipv6_only { 0 } else { v4 };
        let ep = if config.relay_only {
            builder().bind().await?
        } else if (preferred_v4, v6) == (0, 0) {
            bind(0, 0)?.bind().await?
        } else {
            // Closing a QUIC endpoint drains connections, but the runtime may
            // still be releasing the last socket reference. Don't rotate a
            // paired port on a transient EADDRINUSE during a quick restart.
            let mut attempts = [15, 40, 80].into_iter();
            loop {
                match bind(preferred_v4, v6)?.bind().await {
                    Ok(ep) => break ep,
                    Err(BindError::Sockets { source, .. }) => {
                        if source.kind() == std::io::ErrorKind::AddrInUse
                            && let Some(delay) = attempts.next()
                        {
                            sleep(Duration::from_millis(delay)).await;
                            continue;
                        }
                        if preferred_v4 != 0 && v6 != 0 {
                            if let Ok(ep) = bind(preferred_v4, 0)?.bind().await {
                                break ep;
                            }
                            if let Ok(ep) = bind(0, v6)?.bind().await {
                                break ep;
                            }
                        }
                        break bind(0, 0)?.bind().await?;
                    }
                    Err(e) => return Err(e.into()),
                }
            }
        };
        let sockets = ep.bound_sockets();
        let port = sockets
            .iter()
            .find(|a| a.is_ipv4())
            .map_or(v4, |a| a.port());
        let port_v6 = sockets
            .iter()
            .find(|a| a.is_ipv6())
            .map_or(v6, |a| a.port());
        if (port, port_v6) != (v4, v6) {
            db.update(|d| {
                d.port = port;
                d.port_v6 = port_v6;
            })?;
        }
        let node = Arc::new(Self {
            incoming,
            ipv6_only,
            config,
            ep,
            relays,
            access: Mutex::new(Access {
                db,
                invite: None,
                preparing_invite: CancellationToken::new(),
                pending: HashMap::new(),
                seen: HashMap::new(),
            }),
            activity: Arc::default(),
            stop: CancellationToken::new(),
            workers: Mutex::default(),
            network_changed: tokio::sync::Notify::new(),
        });
        if incoming != Incoming::Disabled {
            node.workers
                .lock()
                .unwrap()
                .push(tokio::spawn(node.clone().listen()));
        }
        if monitor {
            node.workers
                .lock()
                .unwrap()
                .push(tokio::spawn(node.clone().monitor()));
        }
        Ok(node)
    }

    pub fn id(&self) -> EndpointId {
        self.ep.id()
    }
    /// Android notifies us explicitly on Wi-Fi / mobile transitions. Preserve
    /// trust and ongoing transfers, then recheck reachability on the new network.
    pub async fn network_change(&self) {
        self.ep.network_change().await;
        self.network_changed.notify_one();
    }

    pub async fn close(&self) {
        self.stop.cancel();
        {
            let mut access = self.access.lock().unwrap();
            access.invite = None;
            access.pending.clear();
        }
        self.ep.close().await;
        let workers = std::mem::take(&mut *self.workers.lock().unwrap());
        for worker in workers {
            let _ = worker.await;
        }
    }

    fn clean(&self, mut addr: EndpointAddr) -> Result<EndpointAddr> {
        ensure!(addr.id != self.id(), "cannot pair with yourself");
        ensure!(addr.addrs.len() <= 32, "too many address hints");
        let allowed = self.relays.relay_map();
        addr.addrs.retain(|a| match a {
            TransportAddr::Relay(url) => allowed.contains(url),
            TransportAddr::Ip(sa) => {
                let ip = sa.ip().to_canonical();
                !self.config.relay_only
                    && (!self.ipv6_only || ip.is_ipv6())
                    && sa.port() != 0
                    && !ip.is_unspecified()
                    && !ip.is_multicast()
                    && !ip.is_loopback()
                    && !matches!(ip, std::net::IpAddr::V6(v6) if v6.is_unicast_link_local())
            }
            _ => false,
        });
        if let RelayMode::Custom(map) = &self.relays {
            for url in map.urls::<Vec<_>>() {
                addr = addr.with_relay_url(url);
                if addr.addrs.len() > 32 {
                    let ip = addr.ip_addrs().next().copied().context("too many relays")?;
                    addr.addrs.remove(&TransportAddr::Ip(ip));
                }
            }
        }
        Ok(addr)
    }

    pub async fn invite(&self, auto: bool) -> Result<Value> {
        ensure!(self.incoming != Incoming::Disabled, "invitations disabled");
        let cancel = self.stop.child_token();
        {
            let mut access = self.access.lock().unwrap();
            access.preparing_invite.cancel();
            access.preparing_invite = cancel.clone();
            access.invite = None;
        }
        if !matches!(self.relays, RelayMode::Disabled) {
            tokio::select! {
                _ = cancel.cancelled() => bail!("invitation cancelled"),
                _ = timeout(Duration::from_secs(5), self.ep.online()) => {},
            }
        }
        let addr = self.ep.addr();
        ensure!(!addr.is_empty(), "no available network path");
        let token = rand::random();
        let ticket = Ticket { addr, token }.encode()?;
        let mut access = self.access.lock().unwrap();
        ensure!(!cancel.is_cancelled(), "invitation cancelled");
        access.invite = Some(Invite {
            token,
            expires: Instant::now() + INVITE,
            auto,
        });
        Ok(json!({"ticket":ticket,"expires_in":INVITE.as_secs(),"id":self.id().to_string()}))
    }

    pub fn inviting(&self) -> bool {
        self.access
            .lock()
            .unwrap()
            .invite
            .as_ref()
            .is_some_and(|i| i.expires > Instant::now())
    }

    fn remember(access: &mut Access, peer: Peer) -> Result<()> {
        let id = peer.addr.id;
        // A fresh invitation can repair one-sided pairing after a lost response.
        // Never carry auto-accept forward from a previous invitation.
        ensure!(
            access.db.state.peers.contains_key(&id) || access.db.state.peers.len() < 128,
            "too many paired devices"
        );
        access.db.update(|d| {
            d.lan.remove(&id);
            d.peers.insert(id, peer);
        })
    }

    fn accept_pair(
        &self,
        id: EndpointId,
        addr: EndpointAddr,
        name: &str,
        token: [u8; 32],
    ) -> Result<()> {
        ensure!(id == addr.id, "identity mismatch");
        let addr = self.clean(addr)?;
        let name = label(name)?;
        let mut access = self.access.lock().unwrap();
        let inv = access.invite.as_ref().context("not inviting")?;
        ensure!(
            inv.expires > Instant::now() && blake3::hash(&inv.token) == blake3::hash(&token),
            "invalid invitation"
        );
        let peer = Peer {
            addr,
            name,
            auto_accept: inv.auto,
            resume_epoch: rand::random(),
        };
        Self::remember(&mut access, peer)?;
        access.invite = None;
        Ok(())
    }

    async fn connect(&self, addr: EndpointAddr) -> Result<Connection> {
        let addr = self.clean(addr)?;
        ensure!(
            !self.ipv6_only || !addr.is_empty(),
            "no paired IPv6 address available"
        );
        let conn = timeout(CONNECT, self.ep.connect(addr, ALPN))
            .await
            .context(upload::ConnectTimeout)??;
        Ok(conn)
    }

    async fn request(
        &self,
        addr: EndpointAddr,
        hello: Hello,
        deadline: Duration,
    ) -> Result<(Connection, SendStream, RecvStream, Reply)> {
        let conn = self.connect(addr).await?;
        self.request_on(conn, hello, deadline).await
    }

    async fn request_on(
        &self,
        conn: Connection,
        hello: Hello,
        deadline: Duration,
    ) -> Result<(Connection, SendStream, RecvStream, Reply)> {
        let (mut tx, mut rx) = timeout(CONTROL, conn.open_bi())
            .await
            .context("timed out opening control stream")??;
        timeout(CONTROL, wire::write(&mut tx, &hello)).await??;
        let reply: Reply = timeout(deadline, wire::read(&mut rx))
            .await
            .context("no response from device")??;
        ensure!(
            !matches!(reply, Reply::Denied),
            "request denied or invitation expired"
        );
        let advertised = match (&hello, &reply) {
            (Hello::Ping { refresh_ipv6: true }, Reply::Ok { ipv6, .. }) => ipv6.as_slice(),
            _ => &[],
        };
        self.observe(&conn, advertised);
        Ok((conn, tx, rx, reply))
    }

    pub async fn pair(&self, text: &str, name: &str, auto: bool) -> Result<Value> {
        let ticket = Ticket::parse(text)?;
        let id = ticket.addr.id;
        let local = if name.trim().is_empty() {
            None
        } else {
            Some(label(name)?)
        };
        let hello = Hello::Pair {
            token: ticket.token,
            name: self.config.name.clone(),
            addr: self.ep.addr(),
        };
        let (conn, mut tx, _, reply) = self.request(ticket.addr, hello, CONTROL).await?;
        let Reply::Paired { name, addr } = reply else {
            bail!("invalid pairing response")
        };
        ensure!(
            addr.id == id && conn.remote_id() == id,
            "pairing identity mismatch"
        );
        let name = local.unwrap_or(label(&name)?);
        let peer = Peer {
            addr: self.clean(addr)?,
            name: name.clone(),
            auto_accept: auto,
            resume_epoch: rand::random(),
        };
        let mut a = self.access.lock().unwrap();
        Self::remember(&mut a, peer)?;
        let path = Path::selected(&conn);
        a.seen.insert(id, (Instant::now(), path));
        let _ = tx.finish();
        Ok(json!({"id":id.to_string(),"name":name,"route":path.route(),"path":path}))
    }

    fn mark(&self, conn: &Connection) {
        self.observe(conn, &[]);
    }

    fn observe(&self, conn: &Connection, advertised: &[std::net::SocketAddrV6]) {
        let id = conn.remote_id();
        let mut a = self.access.lock().unwrap();
        let Some(peer) = a.db.state.peers.get(&id) else {
            return;
        };
        let selected =
            conn.paths()
                .iter()
                .find(|p| p.is_selected())
                .and_then(|p| match p.remote_addr() {
                    TransportAddr::Ip(std::net::SocketAddr::V6(sa)) => Some(*sa),
                    _ => None,
                });
        if let Some(next) = refreshed_addr(&peer.addr, selected, advertised) {
            // Failure to cache a hint cannot invalidate a verified receipt.
            let _ = a.db.update(|d| d.peers.get_mut(&id).unwrap().addr = next);
        }
        a.seen.insert(id, (Instant::now(), Path::selected(conn)));
    }

    fn ping(&self) -> Hello {
        Hello::Ping {
            refresh_ipv6: !self.config.relay_only,
        }
    }

    pub fn status(&self) -> Value {
        let a = self.access.lock().unwrap();
        let peers=a.db.state.peers.iter().map(|(id,p)|{
            let seen=a.seen.get(id).filter(|(at,_)|at.elapsed()<Duration::from_secs(55));
            let path = seen.map(|(_,path)| *path).unwrap_or_default();
            json!({"id":id.to_string(),"name":p.name,"auto_accept":p.auto_accept,"online":seen.is_some(),
                "route":path.route(),"path":path,"lan":a.db.state.lan.get(id)})
        }).collect::<Vec<_>>();
        let pending = a
            .pending
            .iter()
            .map(|(id, req)| json!({"id":id,"peer":req.peer.to_string(),"count":req.summary.count,"bytes":req.summary.bytes,"first":req.summary.first}))
            .collect::<Vec<_>>();
        let activity = self.activity.lock().unwrap();
        json!({"running":!self.stop.is_cancelled(),"id":self.id().to_string(),"name":self.config.name,
            "inviting":a.invite.as_ref().is_some_and(|i|i.expires>Instant::now()),"inbox":self.config.inbox,"relay_connected":self.ep.addr().relay_urls().next().is_some(),
            "peers":peers,"pending":pending,"transfers":activity.list()})
    }

    /// A user-verified, one-to-one link. Never grant receive rights across transports.
    pub fn link_lan(&self, peer: &str, fingerprint: Option<&str>) -> Result<()> {
        let mut a = self.access.lock().unwrap();
        let id = a.db.resolve(peer)?.addr.id;
        ensure!(id.to_string() == peer, "use the full paired ID");
        if let Some(fp) = fingerprint {
            ensure!(
                fp.len() == 64
                    && fp
                        .bytes()
                        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_lowercase()),
                "invalid TLS fingerprint"
            );
            ensure!(
                !a.db
                    .state
                    .lan
                    .iter()
                    .any(|(key, value)| *key != id && value == fp),
                "certificate already linked"
            );
        }
        a.db.update(|d| {
            d.lan.remove(&id);
            if let Some(fp) = fingerprint {
                d.lan.insert(id, fp.to_owned());
            }
        })
    }

    pub fn change(&self, peer: &str, auto: Option<bool>) -> Result<()> {
        let mut a = self.access.lock().unwrap();
        let id = a.db.resolve(peer)?.addr.id;
        a.db.update(|d| {
            if let Some(value) = auto {
                let peer = d.peers.get_mut(&id).unwrap();
                if peer.auto_accept != value {
                    peer.resume_epoch = peer.resume_epoch.wrapping_add(1);
                    peer.auto_accept = value;
                }
            } else {
                d.peers.remove(&id);
                d.lan.remove(&id);
            }
        })?;
        if auto.is_none() {
            a.seen.remove(&id);
            a.pending.retain(|_, req| req.peer != id);
            self.activity.lock().unwrap().cancel(id);
        }
        Ok(())
    }

    pub fn cancel_invite(&self) {
        let mut access = self.access.lock().unwrap();
        access.preparing_invite.cancel();
        access.invite = None;
    }

    pub fn cancel(&self, peer: &str) -> Result<()> {
        let mut a = self.access.lock().unwrap();
        let id = a.db.resolve(peer)?.addr.id;
        a.pending.retain(|_, req| req.peer != id);
        self.activity.lock().unwrap().cancel(id);
        // A dropped network can also lose the remote cancellation signal.
        // Retire the generation before an automatic reconnect can arrive.
        let peer = a.db.state.peers.get_mut(&id).unwrap();
        peer.resume_epoch = peer.resume_epoch.wrapping_add(1);
        // Keep the local cancellation effective even on a storage failure.
        a.db.update(|_| {})
    }

    pub fn decide(&self, id: &str, accept: bool) -> Result<()> {
        let request = self
            .access
            .lock()
            .unwrap()
            .pending
            .remove(id)
            .context("request expired")?;
        request
            .decision
            .send(accept)
            .map_err(|_| anyhow::anyhow!("request expired"))
    }

    async fn approve_upload(
        &self,
        id: EndpointId,
        conn: &Connection,
        summary: &Summary,
        expected_epoch: Option<u64>,
    ) -> Option<(Job, Option<u64>)> {
        let request = format!("{:032x}", rand::random::<u128>());
        let (tx, rx) = oneshot::channel();
        {
            let mut a = self.access.lock().unwrap();
            let peer = a.db.state.peers.get(&id)?;
            if expected_epoch.is_some_and(|epoch| epoch != peer.resume_epoch) {
                return None;
            }
            if peer.auto_accept {
                // Check the current grant and reserve the slot under the same
                // lock. A reconnect can never trigger a second manual prompt.
                let job =
                    Job::begin(&self.activity, id, "receive", self.stop.child_token()).ok()?;
                return Some((job, Some(peer.resume_epoch)));
            }
            if expected_epoch.is_some() {
                return None;
            }
            if a.pending.len() >= 8 || a.pending.values().any(|req| req.peer == id) {
                return None;
            }
            a.pending.insert(
                request.clone(),
                Request {
                    peer: id,
                    decision: tx,
                    summary: summary.clone(),
                },
            );
        }
        let allow = tokio::select! {
            result=timeout(DECIDE,rx)=>matches!(result,Ok(Ok(true))),
            _=conn.closed()=>false,
            _=self.stop.cancelled()=>false,
        };
        self.access.lock().unwrap().pending.remove(&request);
        if allow {
            Some((self.job(id, "receive").ok()?, None))
        } else {
            None
        }
    }

    fn job(&self, id: EndpointId, direction: &'static str) -> Result<Job> {
        let a = self.access.lock().unwrap();
        ensure!(a.db.state.peers.contains_key(&id), "unpaired device");
        Job::begin(&self.activity, id, direction, self.stop.child_token())
    }

    /// Observe a paired connection without requesting a transfer. Send
    /// Ping after the wait so even older receivers keep the connection open.
    pub async fn probe(&self, peer: &str, wait: Duration) -> Result<Value> {
        ensure!(
            wait <= Duration::from_secs(8),
            "probe wait exceeds control budget"
        );
        let addr = self.access.lock().unwrap().db.resolve(peer)?.addr;
        let start = Instant::now();
        let conn = self.connect(addr.clone()).await?;
        let initial = Path::selected(&conn);
        if !self.config.relay_only {
            wait_direct(&conn, wait).await;
        }
        // A phone waking on a new route can finish the handshake but then
        // miss the first control response. Only the read-only ping is safe
        // to reissue. Never retry a denial, pairing or upload request here.
        let mut attempts = 1;
        let direct = Path::selected(&conn).route() == "direct";
        let ping = self.request_on(conn, self.ping(), CONTROL);
        let (conn, mut tx, _, reply) = if direct {
            let first = Duration::from_secs(2);
            match timeout(first, ping).await {
                Ok(result) => result?,
                Err(_) => {
                    attempts = 2;
                    timeout(CONTROL - first, self.request(addr, self.ping(), CONTROL))
                        .await
                        .context("no response from device on a fresh connection")??
                }
            }
        } else {
            ping.await?
        };
        ensure!(
            matches!(reply, Reply::Ok { .. }),
            "unexpected probe response"
        );
        let path = Path::selected(&conn);
        let _ = tx.finish();
        Ok(
            json!({"peer":conn.remote_id().to_string(),"route":path.route(),"path":path,
            "initial_path":initial,"attempts":attempts,"elapsed_ms":start.elapsed().as_millis()}),
        )
    }

    async fn handle(&self, conn: Connection) -> Result<()> {
        let id = conn.remote_id();
        let (mut tx, mut rx) = timeout(CONTROL, conn.accept_bi()).await??;
        let hello: Hello = timeout(CONTROL, wire::read(&mut rx)).await??;
        let mut job = None;
        let reply = match hello {
            Hello::Pair { token, name, addr } => {
                if self.accept_pair(id, addr, &name, token).is_ok() {
                    Reply::Paired {
                        name: self.config.name.clone(),
                        addr: self.ep.addr(),
                    }
                } else {
                    Reply::Denied
                }
            }
            Hello::Ping { refresh_ipv6 } => {
                if self.access.lock().unwrap().db.state.peers.contains_key(&id) {
                    let ipv6 = if refresh_ipv6 && !self.config.relay_only {
                        ipv6_hints(&self.ep.addr())
                    } else {
                        Vec::new()
                    };
                    Reply::Ok {
                        ipv6,
                        resume_epoch: None,
                    }
                } else {
                    Reply::Denied
                }
            }
            Hello::Send { .. } | Hello::Resume { .. } if self.incoming != Incoming::Receive => {
                Reply::Denied
            }
            Hello::Resume { attempt, .. } if !(2..=upload::MAX_ATTEMPTS).contains(&attempt) => {
                Reply::Denied
            }
            request => {
                let (summary, attempt, epoch) = match request {
                    Hello::Send { summary } => (summary, 1, None),
                    Hello::Resume {
                        summary,
                        attempt,
                        epoch,
                    } => (summary, attempt, Some(epoch)),
                    _ => unreachable!(),
                };
                summary.validate()?;
                if self.activity.lock().unwrap().receiving(id) {
                    Reply::Busy
                } else if let Some((slot, resume_epoch)) =
                    self.approve_upload(id, &conn, &summary, epoch).await
                {
                    slot.begin_attempt(attempt, false);
                    job = Some((slot, summary));
                    Reply::Ok {
                        ipv6: Vec::new(),
                        resume_epoch,
                    }
                } else {
                    Reply::Denied
                }
            }
        };
        if !matches!(reply, Reply::Denied) {
            self.mark(&conn);
        }
        timeout(CONTROL, wire::write(&mut tx, &reply)).await??;
        if let Some((job, summary)) = job {
            let peer = id.to_string();
            let outcome = tokio::select! {
                biased;
                _=job.stop.cancelled()=>Err(anyhow::anyhow!("transfer cancelled")),
                result=transfer::receive_checked(&mut rx,&mut tx,&self.config.inbox,&peer,job.progress(&conn),Some(&summary), |file| job.record(file, Path::selected(&conn)))=>result,
            };
            job.finish(outcome.as_ref().err());
            self.mark(&conn);
        }
        tx.finish()?;
        let _ = timeout(CONTROL, tx.stopped()).await;
        Ok(())
    }

    async fn listen(self: Arc<Self>) {
        let slots = Arc::new(Semaphore::new(32));
        let mut jobs = JoinSet::new();
        loop {
            tokio::select! {
                _=self.stop.cancelled()=>break,
                Some(_)=jobs.join_next(),if !jobs.is_empty()=>{},
                incoming=self.ep.accept()=>{
                    let Some(incoming)=incoming else{break};
                    let Ok(slot)=slots.clone().try_acquire_owned() else{incoming.refuse();continue};
                    let node=self.clone();
                    jobs.spawn(async move{
                        let _slot=slot;
                        if let Ok(Ok(conn))=timeout(CONTROL,incoming).await {let _=node.handle(conn).await;}
                    });
                }
            }
        }
        jobs.shutdown().await;
    }

    pub async fn refresh(self: &Arc<Self>) {
        self.refresh_until(self.stop.clone()).await;
    }

    async fn refresh_until(self: &Arc<Self>, cancel: CancellationToken) {
        let peers = self.access.lock().unwrap().db.state.peers.clone();
        let mut pending = JoinSet::new();
        for (id, p) in peers {
            if pending.len() >= 8 {
                pending.join_next().await;
            }
            if cancel.is_cancelled() {
                break;
            }
            let node = self.clone();
            let cancel = cancel.clone();
            pending.spawn(async move {
                let when = Instant::now();
                let reply = tokio::select! {
                    _ = cancel.cancelled() => return,
                    result = node.request(p.addr, node.ping(), CONTROL) => result,
                };
                if let Ok((conn, mut tx, _, Reply::Ok { .. })) = reply {
                    let _ = tx.finish();
                    node.mark(&conn);
                } else {
                    let mut a = node.access.lock().unwrap();
                    if a.seen.get(&id).is_some_and(|(instant, _)| *instant < when) {
                        a.seen.remove(&id);
                    }
                }
            });
        }
        while pending.join_next().await.is_some() {}
    }
    async fn monitor(self: Arc<Self>) {
        loop {
            // Stop stale probes promptly on handover. Always drain their JoinSet
            // before starting a new round or releasing the profile lock.
            let cancel = self.stop.child_token();
            let refresh = self.refresh_until(cancel.clone());
            tokio::pin!(refresh);
            tokio::select! {
                _ = self.network_changed.notified() => {
                    cancel.cancel();
                    refresh.await;
                }
                _ = &mut refresh => {
                    tokio::select! {
                        _ = self.stop.cancelled() => break,
                        _ = sleep(Duration::from_secs(20)) => continue,
                        _ = self.network_changed.notified() => {},
                    }
                }
            }
            // Give the native network monitor time to coalesce route events.
            tokio::select! {
                _ = self.stop.cancelled() => break,
                _ = sleep(Duration::from_millis(500)) => {},
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iroh::endpoint::QuicTransportConfig;

    fn test_config(dir: &tempfile::TempDir) -> Config {
        Config {
            home: dir.path().join("profile"),
            inbox: dir.path().join("inbox"),
            name: "sender".into(),
            relay: Some("off".into()),
            relay_only: false,
        }
    }

    #[cfg(all(unix, feature = "cli"))]
    #[tokio::test]
    async fn shared_desktop_and_sender() -> Result<()> {
        use local::{Request, call};
        let dir = tempfile::tempdir_in("/tmp")?;
        let phone_dir = tempfile::tempdir()?;
        let config = test_config(&dir);
        let home = &config.home;
        assert!(Node::start_shared(config.clone()).await.is_err());
        assert!(!home.exists());
        let desktop = Node::start(config.clone(), false).await?;
        let id = desktop.id().to_string();
        let phone = Node::start(test_config(&phone_dir), false).await?;
        let to = phone.id().to_string();
        let ticket = phone.invite(true).await?;
        desktop
            .pair(ticket["ticket"].as_str().unwrap(), "Phone", false)
            .await?;
        desktop.close().await;
        drop(desktop);
        let desktop = Node::start_shared(config.clone()).await?;
        assert!(Store::open(home, true).is_err());
        let (a, b) = tokio::join!(
            call(home, "off", Request::Identity),
            call(home, "off", Request::Devices)
        );
        assert_eq!(a?.unwrap()["id"], id);
        let devices = b?.unwrap();
        assert_eq!(devices["peers"][0]["id"], to);
        assert!(devices.get("pending").is_none());
        assert!(call(home, "auto", Request::Devices).await.is_err());
        assert!(
            serde_json::from_value::<Request>(json!({"op":"trust","auto_accept":true})).is_err()
        );
        assert!(desktop.link_lan("Phone", Some(&"A".repeat(64))).is_err());
        assert!(desktop.link_lan(&to, Some("short")).is_err());
        desktop.link_lan(&to, Some(&"A".repeat(64)))?;
        let file = dir.path().join("sample.bin");
        std::fs::write(&file, b"test")?;
        let reply = call(
            home,
            "off",
            Request::Send {
                to: to.clone(),
                files: vec![file],
                require_direct_start: true,
            },
        )
        .await?
        .unwrap();
        assert_eq!(reply["peer"], to);
        assert_eq!(
            std::fs::read(phone.config.inbox.join("sample.bin"))?,
            b"test"
        );
        desktop.close().await;
        drop(desktop);
        assert!(call(home, "off", Request::Identity).await?.is_none());
        let desktop = Node::start(config.clone(), false).await?;
        assert_eq!(desktop.id().to_string(), id);
        assert_eq!(desktop.status()["peers"][0]["lan"], "A".repeat(64));
        assert_eq!(desktop.status()["peers"][0]["auto_accept"], false);
        desktop.change(&to, None)?;
        assert!(desktop.access.lock().unwrap().db.state.lan.is_empty());
        desktop.close().await;
        phone.close().await;
        Ok(())
    }

    #[tokio::test]
    async fn profile_migration_and_port_conflict_preserve_the_other_family() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let config = test_config(&dir);
        let (mut db, key) = Store::open(&config.home, false)?;
        db.update(|_| {})?;
        drop(db);
        std::fs::write(
            config.home.join("devices.json"),
            br#"{"port":0,"peers":{}}"#,
        )?;
        let run = || Node::start_with_policy(config.clone(), false, Incoming::Disabled);
        let ports = |node: &Node| {
            let a = node.access.lock().unwrap();
            (a.db.state.port, a.db.state.port_v6)
        };
        let first = run().await?;
        assert_eq!(first.id(), key.public());
        let old = ports(&first);
        assert_ne!(old.0, 0);
        first.close().await;
        drop(first);
        let second = run().await?;
        assert_eq!(ports(&second), old);
        second.close().await;
        drop(second);
        if old.1 != 0 {
            let reserve = || async {
                timeout(Duration::from_secs(2), async {
                    loop {
                        match std::net::UdpSocket::bind((std::net::Ipv6Addr::UNSPECIFIED, old.1)) {
                            Ok(s) => return Ok(s),
                            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
                                sleep(Duration::from_millis(5)).await
                            }
                            Err(e) => return Err(e),
                        }
                    }
                })
                .await
            };
            let transient = reserve().await??;
            let release = tokio::spawn(async move {
                sleep(Duration::from_millis(25)).await;
                drop(transient);
            });
            let restarted = run().await?;
            release.await?;
            assert_eq!(ports(&restarted), old);
            restarted.close().await;
            drop(restarted);
            let _busy = reserve().await??;
            let third = run().await?;
            let fresh = ports(&third);
            assert_eq!(fresh.0, old.0);
            assert_ne!(fresh.1, old.1);
            assert_ne!(fresh.1, 0);
            assert_eq!(third.id(), key.public());
            third.close().await;
        }
        Ok(())
    }

    #[tokio::test]
    async fn strict_sender_rejects_incompatible_configs_and_filters_ipv4() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut config = test_config(&dir);
        config.relay_only = true;
        assert!(Node::start_ipv6_sender(config.clone()).await.is_err());
        config.relay_only = false;
        config.relay = Some("https://example.org".into());
        assert!(Node::start_ipv6_sender(config.clone()).await.is_err());
        if std::net::UdpSocket::bind("[::]:0").is_err() {
            return Ok(());
        }
        config.relay = None;
        let node = Node::start_ipv6_sender(config).await?;
        assert_eq!(node.ep.bound_sockets().len(), 1);
        assert!(node.ep.bound_sockets()[0].is_ipv6());
        let peer = EndpointAddr::new(iroh::SecretKey::generate().public())
            .with_ip_addr("192.0.2.1:42".parse()?)
            .with_ip_addr("[::ffff:192.0.2.1]:42".parse()?)
            .with_relay_url("https://example.org".parse()?);
        assert!(node.clean(peer.clone())?.is_empty());
        assert!(
            node.connect(peer)
                .await
                .unwrap_err()
                .to_string()
                .contains("no paired IPv6")
        );
        node.close().await;
        Ok(())
    }

    #[tokio::test]
    async fn custom_relay_keeps_a_full_set_of_hints_reusable() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut config = test_config(&dir);
        config.relay = Some("https://127.0.0.1:1".into());
        let node = Node::start_with_policy(config, false, Incoming::Disabled).await?;
        let mut addr = EndpointAddr::new(iroh::SecretKey::generate().public());
        for i in 1..=32 {
            addr = addr.with_ip_addr(format!("192.0.2.{i}:42").parse()?);
        }
        let clean = node.clean(addr)?;
        assert_eq!(clean.addrs.len(), 32);
        assert_eq!(clean.relay_urls().count(), 1);
        assert_eq!(node.clean(clean.clone())?, clean);
        let mapped = EndpointAddr::new(clean.id).with_ip_addr("[::ffff:127.0.0.1]:123".parse()?);
        assert_eq!(node.clean(mapped)?.ip_addrs().count(), 0);
        node.close().await;
        Ok(())
    }

    #[tokio::test]
    async fn only_a_stalled_read_only_probe_reconnects() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let client = Node::start_with_policy(test_config(&dir), false, Incoming::Disabled).await?;
        let peer = Endpoint::builder(presets::Minimal)
            .relay_mode(RelayMode::Disabled)
            .alpns(vec![ALPN.to_vec()])
            .bind()
            .await?;
        Node::remember(
            &mut client.access.lock().unwrap(),
            Peer {
                name: "phone".into(),
                addr: peer.addr(),
                auto_accept: false,
                resume_epoch: rand::random(),
            },
        )?;
        let answering = tokio::spawn(async move {
            let stalled = peer.accept().await.context("no first handshake")?.await?;
            let (_tx, mut rx) = stalled.accept_bi().await?;
            assert!(matches!(
                wire::read::<Hello>(&mut rx).await?,
                Hello::Ping { .. }
            ));
            // Keep the first stream open, withholding the reply. The retry
            // must authenticate a fresh connection and send only another ping.
            let fresh = peer.accept().await.context("no retry")?.await?;
            let (mut tx, mut rx) = fresh.accept_bi().await?;
            assert!(matches!(
                wire::read::<Hello>(&mut rx).await?,
                Hello::Ping { .. }
            ));
            wire::write(
                &mut tx,
                &Reply::Ok {
                    ipv6: Vec::new(),
                    resume_epoch: None,
                },
            )
            .await?;
            tx.finish()?;
            let _ = tx.stopped().await;
            Ok::<_, anyhow::Error>(())
        });
        let result = timeout(CONTROL, client.probe("phone", Duration::from_secs(1))).await??;
        assert_eq!(result["attempts"], 2);
        assert_eq!(result["route"], "direct");
        assert!(!client.config.inbox.exists());
        timeout(CONTROL, answering).await???;
        client.close().await;
        Ok(())
    }

    #[tokio::test]
    async fn peer_without_stream_credit_cannot_stall_control_requests() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let client = Node::start(
            Config {
                home: dir.path().join("profile"),
                inbox: dir.path().join("inbox"),
                name: "sender".into(),
                relay: Some("off".into()),
                relay_only: false,
            },
            false,
        )
        .await?;
        let peer = Endpoint::builder(presets::Minimal)
            .relay_mode(RelayMode::Disabled)
            .alpns(vec![ALPN.to_vec()])
            .transport_config(
                QuicTransportConfig::builder()
                    .max_concurrent_bidi_streams(0u32.into())
                    .build(),
            )
            .bind()
            .await?;
        let addr = peer.addr();
        let accepting = tokio::spawn(async move {
            let incoming = peer.accept().await.context("peer closed")?;
            let conn = incoming.await?;
            conn.closed().await;
            Ok::<_, anyhow::Error>(())
        });
        let result = timeout(
            CONTROL + Duration::from_secs(5),
            client.request(addr, client.ping(), CONTROL),
        )
        .await?;
        let error = result
            .err()
            .context("peer granted unexpected stream credit")?;
        assert_eq!(error.to_string(), "timed out opening control stream");
        client.close().await;
        timeout(Duration::from_secs(5), accepting).await???;
        Ok(())
    }
}
