//! One engine for the native app and the CLI. LAN protocol v2 remains separate.
mod activity;
mod store;
pub mod transfer;
mod wire;
use activity::{Activity, Job, route};
use anyhow::{Context, Result, bail, ensure};
use iroh::{
    Endpoint, EndpointAddr, EndpointId, RelayMode, RelayUrl, TransportAddr,
    endpoint::{Connection, RecvStream, SendStream, presets},
};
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
    seen: HashMap<EndpointId, (Instant, &'static str)>,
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
    pub config: Config,
    ep: Endpoint,
    relays: RelayMode,
    access: Mutex<Access>,
    activity: Arc<Mutex<Activity>>,
    stop: CancellationToken,
    workers: Mutex<Vec<tokio::task::JoinHandle<()>>>,
}

impl Node {
    pub async fn start(config: Config, monitor: bool) -> Result<Arc<Self>> {
        Self::start_with_policy(config, monitor, Incoming::Receive).await
    }

    pub async fn start_with_policy(
        mut config: Config,
        monitor: bool,
        incoming: Incoming,
    ) -> Result<Arc<Self>> {
        config.name = label(&config.name)?;
        ensure!(config.inbox.is_absolute(), "inbox must be an absolute path");
        let (mut db, key) = Store::open(&config.home)?;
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
            if config.relay_only {
                builder.clear_ip_transports()
            } else {
                builder
            }
        };
        // Reuse the UDP port across restarts so paired LAN peers can reconnect
        // without relying on any external discovery service.
        let ep = if db.state.port != 0 && !config.relay_only {
            match builder()
                .bind_addr(format!("0.0.0.0:{}", db.state.port).as_str())?
                .bind()
                .await
            {
                Ok(ep) => ep,
                Err(_) => builder().bind().await?,
            }
        } else {
            builder().bind().await?
        };
        if let Some(addr) = ep.bound_sockets().iter().find(|a| a.is_ipv4())
            && addr.port() != db.state.port
        {
            db.update(|d| d.port = addr.port())?;
        }
        let node = Arc::new(Self {
            incoming,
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
                !self.config.relay_only
                    && sa.port() != 0
                    && !sa.ip().is_unspecified()
                    && !sa.ip().is_multicast()
                    && !sa.ip().is_loopback()
            }
            _ => false,
        });
        if let RelayMode::Custom(map) = &self.relays {
            for url in map.urls::<Vec<_>>() {
                addr = addr.with_relay_url(url);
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
        };
        Self::remember(&mut access, peer)?;
        access.invite = None;
        Ok(())
    }

    async fn connect(&self, addr: EndpointAddr) -> Result<Connection> {
        let addr = self.clean(addr)?;
        let conn = timeout(CONNECT, self.ep.connect(addr, ALPN))
            .await
            .context("device did not answer")??;
        Ok(conn)
    }

    async fn request(
        &self,
        addr: EndpointAddr,
        hello: Hello,
        deadline: Duration,
    ) -> Result<(Connection, SendStream, RecvStream, Reply)> {
        let conn = self.connect(addr).await?;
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
        self.mark(&conn);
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
        };
        let mut a = self.access.lock().unwrap();
        Self::remember(&mut a, peer)?;
        a.seen.insert(id, (Instant::now(), route(&conn)));
        let _ = tx.finish();
        Ok(json!({"id":id.to_string(),"name":name,"route":route(&conn)}))
    }

    fn mark(&self, conn: &Connection) {
        let mut a = self.access.lock().unwrap();
        let id = conn.remote_id();
        if a.db.state.peers.contains_key(&id) {
            a.seen.insert(id, (Instant::now(), route(conn)));
        }
    }

    pub fn status(&self) -> Value {
        let a = self.access.lock().unwrap();
        let peers=a.db.state.peers.iter().map(|(id,p)|{
            let seen=a.seen.get(id).filter(|(at,_)|at.elapsed()<Duration::from_secs(55));
            json!({"id":id.to_string(),"name":p.name,"auto_accept":p.auto_accept,"online":seen.is_some(),
                "route":seen.map_or("unknown",|(_,r)|r)})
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

    pub fn change(&self, peer: &str, auto: Option<bool>) -> Result<()> {
        let mut a = self.access.lock().unwrap();
        let id = a.db.resolve(peer)?.addr.id;
        a.db.update(|d| {
            if let Some(value) = auto {
                d.peers.get_mut(&id).unwrap().auto_accept = value;
            } else {
                d.peers.remove(&id);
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
        Ok(())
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

    async fn approved(&self, id: EndpointId, conn: &Connection, summary: &Summary) -> bool {
        let request = format!("{:032x}", rand::random::<u128>());
        let (tx, rx) = oneshot::channel();
        {
            let mut a = self.access.lock().unwrap();
            let Some(peer) = a.db.state.peers.get(&id) else {
                return false;
            };
            if peer.auto_accept {
                return true;
            }
            if a.pending.len() >= 8 || a.pending.values().any(|req| req.peer == id) {
                return false;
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
        allow
    }

    fn job(&self, id: EndpointId, direction: &'static str) -> Result<Job> {
        let a = self.access.lock().unwrap();
        ensure!(a.db.state.peers.contains_key(&id), "unpaired device");
        Job::begin(&self.activity, id, direction, self.stop.child_token())
    }

    /// After abrupt network loss a receiver may still be draining the old
    /// stream. Never retry a denial. Only retry an authenticated busy response.
    async fn open_upload(
        &self,
        addr: EndpointAddr,
        summary: Summary,
    ) -> Result<(Connection, SendStream, RecvStream)> {
        let mut backoff = 1;
        let start = Instant::now();
        loop {
            let (conn, mut tx, rx, reply) = self
                .request(
                    addr.clone(),
                    Hello::Send {
                        summary: summary.clone(),
                    },
                    DECIDE + CONTROL,
                )
                .await?;
            match reply {
                Reply::Ok => return Ok((conn, tx, rx)),
                Reply::Busy if start.elapsed() < Duration::from_secs(60) => {
                    let _ = tx.finish();
                    drop((conn, rx, tx));
                    sleep(Duration::from_secs(backoff)).await;
                    backoff = (backoff * 2).min(8);
                }
                Reply::Busy => bail!("receiver is busy, retry the same files to resume"),
                _ => bail!("unexpected response"),
            }
        }
    }

    pub async fn send(&self, peer: &str, paths: &[PathBuf]) -> Result<Value> {
        let addr = self.access.lock().unwrap().db.resolve(peer)?.addr;
        let summary = Summary::inspect(paths).await?;
        let job = self.job(addr.id, "send")?;
        let result = tokio::select! {
            biased;
            _=job.stop.cancelled()=>Err(anyhow::anyhow!("transfer cancelled")),
            result=self.open_upload(addr,summary)=>result,
        };
        let (conn, mut tx, mut rx) = match result {
            Ok(streams) => streams,
            Err(error) => {
                job.finish(&Err(anyhow::anyhow!("{error:#}")), None);
                return Err(error);
            }
        };
        // Let Iroh select a direct path before the first payload where possible.
        if !self.config.relay_only && route(&conn) == "relay" {
            let _ = timeout(
                Duration::from_millis(900),
                conn.paths_stream().wait_any(|p| p.is_ip()),
            )
            .await;
        }
        let outcome = tokio::select! {
            biased;
            _=job.stop.cancelled()=>Err(anyhow::anyhow!("transfer cancelled")),
            result=transfer::send(&mut rx,&mut tx,paths,job.progress(&conn))=>result,
        };
        let _ = tx.finish();
        self.mark(&conn);
        job.finish(&outcome, Some(&conn));
        Ok(json!({"peer":conn.remote_id().to_string(),"route":route(&conn),"files":outcome?}))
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
            Hello::Ping => {
                if self.access.lock().unwrap().db.state.peers.contains_key(&id) {
                    Reply::Ok
                } else {
                    Reply::Denied
                }
            }
            Hello::Send { .. } if self.incoming != Incoming::Receive => Reply::Denied,
            Hello::Send { summary } => {
                summary.validate()?;
                if self.activity.lock().unwrap().receiving(id) {
                    Reply::Busy
                } else if !self.approved(id, &conn, &summary).await {
                    Reply::Denied
                } else if let Ok(slot) = self.job(id, "receive") {
                    job = Some((slot, summary));
                    Reply::Ok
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
                result=transfer::receive_checked(&mut rx,&mut tx,&self.config.inbox,&peer,job.progress(&conn),Some(&summary))=>result,
            };
            job.finish(&outcome, Some(&conn));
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
        let peers = self.access.lock().unwrap().db.state.peers.clone();
        let mut pending = JoinSet::new();
        for (id, p) in peers {
            if pending.len() >= 8 {
                pending.join_next().await;
            }
            if self.stop.is_cancelled() {
                break;
            }
            let node = self.clone();
            pending.spawn(async move {
                let when = Instant::now();
                let reply = tokio::select! {
                    _ = node.stop.cancelled() => return,
                    result = node.request(p.addr, Hello::Ping, CONTROL) => result,
                };
                if let Ok((conn, mut tx, _, Reply::Ok)) = reply {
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
            // Drain the refresh JoinSet on shutdown so no detached probe can
            // retain this profile's file lock after close() returns.
            self.refresh().await;
            tokio::select! {
                _=self.stop.cancelled()=>break,
                _=sleep(Duration::from_secs(20))=>{},
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iroh::endpoint::QuicTransportConfig;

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
            client.request(addr, Hello::Ping, CONTROL),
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
