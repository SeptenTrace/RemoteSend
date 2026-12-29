//! An interrupted batch is one user action, even across connections. Only a
//! receiver which explicitly advertised an unattended grant can be retried.
use crate::{
    CONTROL, DECIDE, Node, Path, Summary,
    activity::Job,
    path::wait_direct,
    transfer::{self, SendState},
    wire::{Hello, Reply},
};
use anyhow::{Result, bail, ensure};
use iroh::{
    EndpointAddr,
    endpoint::{Connection, ConnectionError, ReadError, RecvStream, SendStream, WriteError},
};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::time::sleep;

pub(crate) const MAX_ATTEMPTS: u8 = 3;

#[derive(Debug)]
pub(crate) struct ConnectTimeout;

impl std::fmt::Display for ConnectTimeout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("device did not answer")
    }
}

/// The caller requested a direct payload start but no IP path was selected.
#[derive(Debug)]
pub struct DirectRequired;

impl std::fmt::Display for DirectRequired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("no direct path for payload start, retry when a direct connection is available")
    }
}
impl std::error::Error for DirectRequired {}

fn lost_connection(err: &anyhow::Error) -> bool {
    // Inspect the typed QUIC cause. An EOF, abort, stream reset, bad receipt,
    // rejection, local I/O timeout or protocol error must never trigger a send.
    fn lost(reason: &ConnectionError) -> bool {
        matches!(reason, ConnectionError::TimedOut | ConnectionError::Reset)
    }
    err.chain().any(|e| {
        if let Some(reason) = e.downcast_ref::<ConnectionError>() {
            return lost(reason);
        }
        let Some(inner) = e.downcast_ref::<std::io::Error>().and_then(std::io::Error::get_ref) else {
            return false;
        };
        matches!(inner.downcast_ref::<ReadError>(), Some(ReadError::ConnectionLost(reason)) if lost(reason))
            || matches!(inner.downcast_ref::<WriteError>(), Some(WriteError::ConnectionLost(reason)) if lost(reason))
    })
}

#[derive(Default)]
struct Observations {
    initial: Option<Path>,
    payload: Option<Path>,
    latest: Option<Path>,
    changes: u64,
}

impl Observations {
    fn sample(&mut self, path: Path) {
        self.initial.get_or_insert(path);
        if path != Path::Unknown && self.latest.replace(path).is_some_and(|prior| prior != path) {
            self.changes += 1;
        }
    }

    fn start(&mut self, path: Path, require_direct: bool) -> Result<()> {
        self.sample(path);
        if require_direct && path.route() != "direct" {
            return Err(DirectRequired.into());
        }
        Ok(())
    }
}

struct Upload {
    conn: Connection,
    tx: SendStream,
    rx: RecvStream,
    initial: Path,
    resume_epoch: Option<u64>,
}

impl Node {
    /// The receiver may still be draining an old connection. A Busy reply
    /// means it did not accept the request. Never retry an explicit denial.
    async fn open_upload(
        &self,
        addr: &EndpointAddr,
        summary: Summary,
        attempt: u8,
        expected_epoch: Option<u64>,
    ) -> Result<Upload> {
        let mut backoff = 1;
        let start = Instant::now();
        loop {
            let conn = self.connect(addr.clone()).await?;
            let initial = Path::selected(&conn);
            let hello = if attempt == 1 {
                Hello::Send {
                    summary: summary.clone(),
                }
            } else {
                Hello::Resume {
                    summary: summary.clone(),
                    attempt,
                    epoch: expected_epoch
                        .ok_or_else(|| anyhow::anyhow!("automatic resume not authorized"))?,
                }
            };
            let (conn, mut tx, rx, reply) = self.request_on(conn, hello, DECIDE + CONTROL).await?;
            match reply {
                Reply::Ok { resume_epoch, .. } => {
                    ensure!(
                        attempt == 1 || resume_epoch == expected_epoch,
                        "automatic resume not authorized"
                    );
                    return Ok(Upload {
                        conn,
                        tx,
                        rx,
                        initial,
                        resume_epoch,
                    });
                }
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
        self.send_with_policy(peer, paths, false).await
    }

    /// The optional gate allows relay-assisted discovery. Check on the actual
    /// upload connection before the first new payload of *each* attempt.
    /// Callers needing no relay traffic at all should use --relay off.
    pub async fn send_with_policy(
        &self,
        peer: &str,
        paths: &[PathBuf],
        require_direct_start: bool,
    ) -> Result<Value> {
        let start = Instant::now();
        let addr = self.access.lock().unwrap().db.resolve(peer)?.addr;
        let mut state = SendState::inspect(paths).await?;
        let job = self.job(addr.id, "send")?;
        let transfer = tokio::select! {
            biased;
            _ = job.stop.cancelled() => Err(anyhow::anyhow!("transfer cancelled")),
            result = self.upload(&addr, &job, &mut state, require_direct_start) => result,
        };
        job.finish(transfer.as_ref().err());
        let (attempt, path, observations) = transfer?;
        Ok(json!({
            "peer":addr.id.to_string(), "route":path.route(), "path":path,
            "initial_path":observations.initial, "payload_path":observations.payload,
            "path_changes":observations.changes, "attempts":attempt,
            "elapsed_ms":start.elapsed().as_millis(), "payload_bytes_written":state.payload_bytes_written,
            "files":state.receipts,
        }))
    }

    async fn upload(
        &self,
        addr: &EndpointAddr,
        job: &Job,
        state: &mut SendState<'_>,
        require_direct: bool,
    ) -> Result<(u8, Path, Observations)> {
        let observations = Arc::new(Mutex::new(Observations::default()));
        let mut attempt = 1;
        let mut expected_epoch = None;
        loop {
            if attempt > 1 {
                job.begin_attempt(attempt, true);
                sleep(Duration::from_secs(1 << (attempt - 2))).await;
            }
            let summary = state.remaining()?;
            let budget = if self.config.relay_only {
                Duration::ZERO
            } else if require_direct {
                Duration::from_secs(8)
            } else if summary.bytes >= 4 * 1024 * 1024 {
                Duration::from_secs(6)
            } else {
                Duration::from_millis(2500)
            };
            let Upload {
                conn,
                mut tx,
                mut rx,
                initial,
                resume_epoch,
            } = match self
                .open_upload(addr, summary, attempt, expected_epoch)
                .await
            {
                Err(e)
                    if attempt > 1
                        && attempt < MAX_ATTEMPTS
                        && (e.is::<ConnectTimeout>() || lost_connection(&e)) =>
                {
                    attempt += 1;
                    continue;
                }
                result => result?,
            };
            job.begin_attempt(attempt, false);
            observations.lock().unwrap().sample(initial);
            let start = Instant::now();
            let before = state.payload_bytes_written;
            let mut candidate = None;
            let ready = async {
                wait_direct(&conn, budget.saturating_sub(start.elapsed())).await;
                let path = Path::selected(&conn);
                observations.lock().unwrap().start(path, require_direct)?;
                candidate = Some(path);
                Ok(())
            };
            let progress = job.progress(&conn);
            let observed = observations.clone();
            let tracked = conn.clone();
            let outcome = transfer::send_when_ready(
                &mut rx,
                &mut tx,
                state,
                Arc::new(move |name, done, total, offset| {
                    observed.lock().unwrap().sample(Path::selected(&tracked));
                    progress(name, done, total, offset);
                }),
                ready,
                |file| {
                    let path = Path::selected(&conn);
                    observations.lock().unwrap().sample(path);
                    job.record(file, path);
                },
            )
            .await;
            let path = Path::selected(&conn);
            {
                let mut observations = observations.lock().unwrap();
                observations.sample(path);
                if state.payload_bytes_written > before && observations.payload.is_none() {
                    observations.payload = candidate;
                }
            }
            let _ = tx.finish();
            self.mark(&conn);
            match outcome {
                Ok(()) => {
                    return Ok((
                        attempt,
                        path,
                        std::mem::take(&mut *observations.lock().unwrap()),
                    ));
                }
                Err(e)
                    if resume_epoch.is_some() && attempt < MAX_ATTEMPTS && lost_connection(&e) =>
                {
                    expected_epoch = resume_epoch;
                    attempt += 1;
                }
                Err(e) => return Err(e),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Config, Incoming, wire};
    use std::io;
    use tokio::time::timeout;

    #[test]
    fn only_network_connection_loss_can_resume_a_trusted_upload() {
        for reason in [ConnectionError::TimedOut, ConnectionError::Reset] {
            let read: io::Error = ReadError::ConnectionLost(reason.clone()).into();
            let write: io::Error = WriteError::ConnectionLost(reason).into();
            for error in [read, write] {
                assert!(lost_connection(
                    &anyhow::Error::new(error).context("upload")
                ));
            }
        }
        for error in [
            io::Error::from(ReadError::Reset(1u32.into())),
            io::Error::from(WriteError::Stopped(0u32.into())),
            io::Error::from(ReadError::ConnectionLost(ConnectionError::LocallyClosed)),
            io::Error::from(io::ErrorKind::UnexpectedEof),
            io::Error::from(io::ErrorKind::TimedOut),
        ] {
            assert!(!lost_connection(&error.into()));
        }
        assert!(!lost_connection(&anyhow::anyhow!("peer rejected file")));
    }

    #[test]
    fn count_known_path_changes_and_fail_closed_on_uncertain_start() {
        let mut seen = Observations::default();
        for path in [Path::Relay, Path::Unknown, Path::Relay] {
            assert!(seen.start(path, true).unwrap_err().is::<DirectRequired>());
        }
        assert_eq!(seen.initial, Some(Path::Relay));
        assert_eq!(seen.changes, 0);
        seen.start(Path::Ipv4, true).unwrap();
        seen.start(Path::Ipv6, true).unwrap();
        seen.sample(Path::Unknown);
        seen.sample(Path::Ipv6);
        seen.start(Path::Relay, false).unwrap();
        assert_eq!(seen.changes, 3);
    }

    #[tokio::test]
    async fn cancelled_or_revoked_upload_cannot_reconnect_or_prompt_again() -> Result<()> {
        let root = tempfile::tempdir()?;
        let config = |name: &str| Config {
            home: root.path().join(name).join("profile"),
            inbox: root.path().join(name).join("inbox"),
            name: name.to_owned(),
            relay: Some("off".to_owned()),
            relay_only: false,
        };
        let sender = Node::start_with_policy(config("sender"), false, Incoming::Disabled).await?;
        let receiver = Node::start(config("receiver"), false).await?;
        let ticket = receiver.invite(true).await?;
        sender
            .pair(ticket["ticket"].as_str().unwrap(), "", false)
            .await?;
        let addr = receiver.ep.addr();
        let summary = Summary {
            count: 1,
            bytes: 7,
            first: "sample".into(),
        };
        let upload = sender.open_upload(&addr, summary.clone(), 1, None).await?;
        let epoch = upload.resume_epoch.unwrap();
        receiver.cancel("sender")?;
        drop(upload);
        receiver.close().await;
        drop(receiver);

        let receiver = Node::start(config("receiver"), false).await?;
        let attempt = |epoch| {
            let hello = Hello::Resume {
                summary: summary.clone(),
                attempt: 2,
                epoch,
            };
            sender.request(receiver.ep.addr(), hello, CONTROL)
        };
        let denied = |result: Result<(Connection, SendStream, RecvStream, wire::Reply)>| {
            let err = result.err().expect("unexpected resume");
            assert!(err.to_string().contains("denied"));
            assert!(receiver.status()["pending"].as_array().unwrap().is_empty());
        };
        denied(timeout(CONTROL, attempt(epoch)).await?);
        let current = receiver
            .access
            .lock()
            .unwrap()
            .db
            .resolve("sender")?
            .resume_epoch;
        assert_ne!(current, epoch);
        receiver.change("sender", Some(false))?;
        denied(timeout(CONTROL, attempt(current)).await?);
        receiver.change("sender", Some(true))?;
        denied(timeout(CONTROL, attempt(current)).await?);
        let source = root.path().join("sample");
        std::fs::write(&source, b"payload")?;
        let sent = sender.send_with_policy("receiver", &[source], true).await?;
        assert_eq!(sent["attempts"], 1);
        assert_eq!(sent["payload_bytes_written"], 7);
        assert_eq!(
            std::fs::read(receiver.config.inbox.join("sample"))?,
            b"payload"
        );
        sender.close().await;
        receiver.close().await;
        Ok(())
    }
}
