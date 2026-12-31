//! Local sender API. The running desktop owns the profile lock and receiver.
//! The socket is inside a mode 0700 profile. Check credentials in both directions.
use super::*;
use std::{
    fs,
    os::unix::fs::{FileTypeExt, MetadataExt},
    path::Path as FsPath,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{UnixListener, UnixStream},
};

const SOCKET: &str = "sender-v1.sock";
const MAX: usize = 1024 * 1024;

#[derive(serde::Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    Identity,
    Devices,
    Probe {
        to: String,
        wait: u64,
    },
    Send {
        to: String,
        files: Vec<PathBuf>,
        require_direct_start: bool,
    },
}

fn private(home: &FsPath) -> Result<()> {
    let m = home.symlink_metadata()?;
    // SAFETY: geteuid has no preconditions.
    ensure!(
        m.is_dir() && m.uid() == unsafe { libc::geteuid() } && m.mode() & 0o077 == 0,
        "shared profile must be private (0700)"
    );
    Ok(())
}
fn check(stream: &UnixStream) -> Result<()> {
    // SAFETY: geteuid has no preconditions.
    ensure!(
        stream.peer_cred()?.uid() == unsafe { libc::geteuid() },
        "wrong sender uid"
    );
    Ok(())
}
async fn read(s: &mut UnixStream) -> Result<Value> {
    let n = s.read_u32().await? as usize;
    ensure!((1..=MAX).contains(&n), "invalid local frame");
    let mut data = vec![0; n];
    s.read_exact(&mut data).await?;
    Ok(serde_json::from_slice(&data)?)
}
async fn write(s: &mut UnixStream, v: &Value) -> Result<()> {
    let data = serde_json::to_vec(v)?;
    ensure!(data.len() <= MAX, "local frame too large");
    s.write_u32(data.len() as u32).await?;
    s.write_all(&data).await?;
    Ok(())
}

impl Node {
    /// Never create a fresh identity when a selected profile has gone missing.
    pub async fn start_shared(config: Config) -> Result<Arc<Self>> {
        private(&config.home)?;
        let node = Self::start_inner(config, true, Incoming::Receive, false, true).await?;
        if let Err(error) = node.share() {
            node.close().await;
            return Err(error);
        }
        Ok(node)
    }

    fn share(self: &Arc<Self>) -> Result<()> {
        let home = &self.config.home;
        private(home)?;
        let path = home.join(SOCKET);
        let mut workers = self.workers.lock().unwrap();
        ensure!(!self.stop.is_cancelled(), "node stopped");
        if let Ok(m) = path.symlink_metadata() {
            ensure!(m.file_type().is_socket(), "invalid socket entry");
            fs::remove_file(&path)?;
        }
        let listener = UnixListener::bind(&path)?;
        let node = self.clone();
        workers.push(tokio::spawn(node.serve(listener, path)));
        Ok(())
    }

    async fn serve(self: Arc<Self>, listener: UnixListener, path: PathBuf) {
        let mut tasks = JoinSet::new();
        loop {
            tokio::select! {
                _ = self.stop.cancelled() => break,
                Some(_) = tasks.join_next(), if !tasks.is_empty() => {},
                accepted = listener.accept(), if tasks.len() < 16 => {
                    let Ok((stream,_)) = accepted else { break };
                    tasks.spawn(self.clone().handle_sender(stream));
                }
            }
        }
        tasks.shutdown().await;
        let _ = fs::remove_file(path);
    }

    async fn handle_sender(self: Arc<Self>, mut stream: UnixStream) -> Result<()> {
        check(&stream)?;
        let v = timeout(Duration::from_secs(300), read(&mut stream)).await??;
        let result = tokio::select! {
            result = self.sender_request(v) => result,
            _ = stream.read_u8() => return Ok(()),
        };
        let reply = match result {
            Ok(data) => json!({"data":data}),
            Err(e) => json!({"error":format!("{e:#}"),"direct_required":e.is::<DirectRequired>()}),
        };
        timeout(Duration::from_secs(5), write(&mut stream, &reply)).await??;
        Ok(())
    }

    async fn sender_request(self: &Arc<Self>, v: Value) -> Result<Value> {
        let req: Request = serde_json::from_value(v["request"].clone())?;
        if !matches!(req, Request::Identity) {
            let relay = self
                .config
                .relay
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or("auto");
            ensure!(
                v["relay"] == relay && !self.config.relay_only && !self.ipv6_only,
                "incompatible shared relay policy"
            );
        }
        match req {
            Request::Identity => Ok(json!({"id":self.id().to_string(),"name":self.config.name})),
            Request::Devices => {
                self.refresh().await;
                let status = self.status();
                Ok(
                    json!({"id":status["id"],"name":status["name"],"peers":status["peers"],"relay_connected":status["relay_connected"]}),
                )
            }
            Request::Probe { to, wait } => {
                ensure!((1..=8).contains(&wait), "invalid wait");
                self.probe(&to, Duration::from_secs(wait)).await
            }
            Request::Send {
                to,
                files,
                require_direct_start,
            } => {
                ensure!((1..=128).contains(&files.len()), "invalid file count");
                let home = self.config.home.canonicalize()?;
                for file in &files {
                    let canonical = file.canonicalize()?;
                    let relative = canonical.strip_prefix(&home)?;
                    ensure!(
                        relative.components().count() == 3
                            && relative
                                .iter()
                                .next()
                                .unwrap()
                                .to_string_lossy()
                                .starts_with(".sender-")
                            && canonical.is_file(),
                        "invalid staged file"
                    );
                }
                self.send_with_policy(&to, &files, require_direct_start)
                    .await
            }
        }
    }
}

#[cfg(feature = "cli")]
pub async fn call(home: &FsPath, relay: &str, mut request: Request) -> Result<Option<Value>> {
    let socket = home.join(SOCKET);
    if !socket.try_exists()? {
        return Ok(None);
    }
    private(home)?;
    let mut stream = match UnixStream::connect(socket).await {
        Ok(stream) => stream,
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
            ) =>
        {
            return Ok(None);
        }
        Err(e) => return Err(e.into()),
    };
    check(&stream)?;
    let mut stage = None;
    if let Request::Send { files, .. } = &mut request {
        ensure!((1..=128).contains(&files.len()), "invalid file count");
        let dir = tempfile::Builder::new()
            .prefix(".sender-")
            .tempdir_in(home)?;
        for (i, file) in files.iter_mut().enumerate() {
            ensure!(file.symlink_metadata()?.is_file(), "expected regular file");
            let parent = dir.path().join(i.to_string());
            fs::create_dir(&parent)?;
            let staged = parent.join(file.file_name().context("missing filename")?);
            if fs::hard_link(&*file, &staged).is_err() {
                fs::copy(&*file, &staged)?;
            }
            *file = staged;
        }
        stage = Some(dir);
    }
    write(&mut stream, &json!({"relay":relay,"request":request})).await?;
    let mut reply = read(&mut stream).await?;
    drop(stage);
    if reply["direct_required"] == true {
        return Err(DirectRequired.into());
    }
    if let Some(error) = reply["error"].as_str() {
        bail!("{error}")
    }
    ensure!(reply.get("data").is_some(), "missing local result");
    Ok(Some(reply["data"].take()))
}
