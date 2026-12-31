//! A profile is exclusively owned while its endpoint is alive. State is replaced
//! atomically; a damaged or unreadable secret must never rotate the identity.
use anyhow::{Context, Result, ensure};
use iroh::{EndpointAddr, EndpointId, SecretKey};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Peer {
    pub name: String,
    pub addr: EndpointAddr,
    pub auto_accept: bool,
    // Cancellation invalidates any in-flight reconnect, even across process
    // restarts. This counter never replaces authentication or the grant.
    #[serde(default)]
    pub resume_epoch: u64,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub(crate) struct State {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub lan: BTreeMap<EndpointId, String>,
    pub port: u16,
    #[serde(default)]
    pub port_v6: u16,
    pub peers: BTreeMap<EndpointId, Peer>,
}

pub(crate) struct Store {
    path: PathBuf,
    _lock: File,
    pub state: State,
}

pub(crate) fn label(name: &str) -> Result<String> {
    let name = name.trim();
    ensure!(
        !name.is_empty()
            && name.chars().count() <= 64
            && !name
                .chars()
                .any(|c| c.is_control()
                    || matches!(c, '\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')),
        "device name must have 1–64 visible characters"
    );
    Ok(name.into())
}

fn save(file: &Path, bytes: &[u8]) -> Result<()> {
    let dir = file.parent().context("missing profile directory")?;
    let mut tmp = NamedTempFile::new_in(dir)?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist(file)?;
    #[cfg(unix)]
    File::open(dir)?.sync_all()?;
    Ok(())
}

// std::fs::File::try_lock returns Unsupported on some Android toolchains.
// flock(2) provides the same nonblocking, open-file-description lifetime.
pub(crate) fn exclusive(file: &File) -> Result<()> {
    #[cfg(target_os = "android")]
    {
        use std::os::fd::AsRawFd;
        // SAFETY: file owns the descriptor for the whole call.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
    }
    #[cfg(not(target_os = "android"))]
    file.try_lock()?;
    Ok(())
}

fn check_profile(home: &Path) -> Result<()> {
    let dir = home.symlink_metadata()?;
    ensure!(dir.is_dir(), "profile must be a private directory");
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: geteuid has no preconditions.
        ensure!(
            dir.uid() == unsafe { libc::geteuid() } && dir.mode() & 0o022 == 0,
            "insecure profile owner or permissions"
        );
    }
    for name in ["identity.key", "devices.json", "running.lock"] {
        let m = match home.join(name).symlink_metadata() {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        };
        ensure!(m.is_file(), "invalid profile entry {name}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            ensure!(
                m.uid() == dir.uid()
                    && m.nlink() == 1
                    && (name == "running.lock" || m.mode() & 0o077 == 0),
                "insecure profile entry {name}"
            );
        }
    }
    Ok(())
}
impl Store {
    pub fn open(home: &Path, existing: bool) -> Result<(Self, SecretKey)> {
        ensure!(home.is_absolute(), "profile must use an absolute path");
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        if !existing {
            builder.recursive(true).create(home)?;
        }
        check_profile(home)?;
        let mut options = File::options();
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        }
        let lock = options
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(home.join("running.lock"))?;
        exclusive(&lock).context("cannot lock profile (is another instance running?)")?;
        let path = home.join("devices.json");
        let secret = home.join("identity.key");
        if existing {
            ensure!(
                secret.is_file() && path.is_file(),
                "missing shared identity or pairing database"
            );
        }
        let key = if secret.try_exists()? {
            let bytes: [u8; 32] = fs::read(secret)?
                .try_into()
                .map_err(|_| anyhow::anyhow!("invalid identity file"))?;
            SecretKey::from_bytes(&bytes)
        } else {
            ensure!(
                !path.try_exists()?,
                "identity file missing, restore the original profile"
            );
            let key = SecretKey::generate();
            save(&secret, &key.to_bytes())?;
            key
        };
        let state = if path.try_exists()? {
            serde_json::from_slice(&fs::read(&path)?)?
        } else {
            State::default()
        };
        ensure!(
            state
                .peers
                .iter()
                .all(|(id, p)| *id == p.addr.id && *id != key.public() && label(&p.name).is_ok()),
            "invalid paired device database"
        );
        Ok((
            Self {
                path,
                _lock: lock,
                state,
            },
            key,
        ))
    }

    pub fn update(&mut self, change: impl FnOnce(&mut State)) -> Result<()> {
        let mut next = self.state.clone();
        change(&mut next);
        save(&self.path, &serde_json::to_vec_pretty(&next)?)?;
        self.state = next;
        Ok(())
    }

    pub fn resolve(&self, selector: &str) -> Result<Peer> {
        let peers = &self.state.peers;
        if let Ok(id) = selector.parse::<EndpointId>() {
            return peers.get(&id).cloned().context("device ID is not paired");
        }
        // A malformed full ID supplied by an agent must never resolve to an
        // alias, even if a paired device chose that exact text as its name.
        ensure!(
            !(selector.len() == 64 && selector.bytes().all(|b| b.is_ascii_hexdigit())),
            "invalid device ID"
        );
        let mut matches = peers.values().filter(|p| p.name == selector);
        let peer = matches.next().context("device is not paired")?;
        ensure!(
            matches.next().is_none(),
            "ambiguous device name, specify the full device ID"
        );
        Ok(peer.clone())
    }
}
