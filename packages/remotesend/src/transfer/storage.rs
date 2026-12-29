//! The inbox is selected locally. A peer controls only one portable filename,
//! never a directory, a staging key, a local lock path or an overwrite policy.

use super::{Offer, hash_prefix};
use anyhow::{Context, Result, bail, ensure};
use std::{
    fs::Metadata,
    io::ErrorKind,
    path::{Path, PathBuf},
};
use tempfile::TempPath;
use tokio::{
    fs::{self, File, OpenOptions},
    io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt},
};

const STATE: &str = ".remotesend-v1";
const MAX_NAME: usize = 255;
const MAX_COLLISIONS: usize = 1000;

pub(super) fn validate_name(name: &str) -> Result<()> {
    ensure!(
        !name.is_empty()
            && name.len() <= MAX_NAME
            && !name.ends_with(['.', ' '])
            && !name.eq_ignore_ascii_case(STATE)
            && !name.chars().any(|c| c.is_control()
                || matches!(c, '/' | '\\' | ':' | '<' | '>' | '"' | '|' | '?' | '*' |
                    '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')),
        "unsafe or unsupported filename"
    );
    // Reject Windows device names even on Unix, including names with extensions.
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    let numbered = stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"));
    ensure!(
        !matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        ) && !matches!(
            numbered,
            Some("1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³")
        ),
        "reserved filename"
    );
    Ok(())
}

fn candidate(name: &str, index: usize) -> String {
    if index == 0 {
        return name.into();
    }
    let suffix = format!(" ({index})");
    let (stem, ext) = match name.rfind('.') {
        Some(dot) if dot > 0 && name.len() - dot <= 32 => name.split_at(dot),
        _ => (name, ""),
    };
    let limit = MAX_NAME - suffix.len() - ext.len();
    let cut = stem.floor_char_boundary(limit.min(stem.len()));
    format!("{}{suffix}{ext}", &stem[..cut])
}

fn plain_path(metadata: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // Reject junctions and other reparse points as well as symlinks.
        if metadata.file_attributes() & 0x400 != 0 {
            return false;
        }
    }
    !metadata.is_symlink()
}

fn private(metadata: &Metadata) -> Result<()> {
    ensure!(plain_path(metadata), "invalid private state path");
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(
            metadata.mode() & 0o077 == 0,
            "insecure private state permissions"
        );
        ensure!(
            metadata.is_dir() || metadata.nlink() == 1,
            "linked private file"
        );
    }
    Ok(())
}

async fn state_dir(inbox: &Path) -> Result<PathBuf> {
    fs::create_dir_all(inbox).await?;
    let meta = fs::symlink_metadata(inbox).await?;
    ensure!(meta.is_dir() && plain_path(&meta), "invalid inbox");
    let state = inbox.join(STATE);
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    builder.mode(0o700);
    if let Err(e) = builder.create(&state).await
        && e.kind() != ErrorKind::AlreadyExists
    {
        return Err(e.into());
    }
    let meta = fs::symlink_metadata(&state).await?;
    ensure!(meta.is_dir(), "invalid private state directory");
    private(&meta)?;
    Ok(state)
}

fn options() -> OpenOptions {
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .mode(0o600);
    #[cfg(windows)]
    opts.custom_flags(0x0020_0000); // FILE_FLAG_OPEN_REPARSE_POINT
    opts
}

pub(super) async fn open_source(path: &Path) -> Result<File> {
    let file = options().open(path).await?;
    let meta = file.metadata().await?;
    ensure!(
        meta.is_file() && plain_path(&meta),
        "expected a regular file"
    );
    Ok(file)
}

async fn locked(path: &Path) -> Result<File> {
    let file = options()
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .await?;
    let meta = file.metadata().await?;
    ensure!(meta.is_file(), "invalid private state file");
    private(&meta)?;
    let file = file.into_std().await;
    file.try_lock().context("file already being received")?;
    Ok(File::from_std(file))
}

// The peer ID is authenticated by the transport. Key the staging area to both
// the peer and the proposed content, so no other peer can inspect its prefix.
fn key(peer: &str, offer: &Offer) -> String {
    let mut h = blake3::Hasher::new();
    h.update(blake3::hash(peer.as_bytes()).as_bytes());
    h.update(&offer.size.to_be_bytes());
    h.update(offer.blake3.as_bytes());
    h.update(offer.name.as_bytes());
    h.finalize().to_hex().to_string()
}

struct Part {
    path: PathBuf,
    file: File,
}

enum Destination {
    Published(String),
    Partial(Part),
}

pub(super) struct Target {
    pub offset: u64,
    pub hasher: blake3::Hasher,
    // This lock also covers the interval in which the partial is renamed.
    marker: File,
    destination: Destination,
}

impl Target {
    pub async fn open(inbox: &Path, peer: &str, offer: &Offer, buf: &mut [u8]) -> Result<Self> {
        let base = state_dir(inbox).await?.join(key(peer, offer));
        let mut marker = locked(&base.with_extension("name")).await?;

        // Recheck the actual file. A stale marker must never count as delivery
        // after a user has edited, moved or deleted an earlier copy.
        let mut name = String::new();
        if marker.metadata().await?.len() <= MAX_NAME as u64
            && marker.read_to_string(&mut name).await.is_ok()
            && validate_name(&name).is_ok()
            && let Ok(mut file) = open_source(&inbox.join(&name)).await
            && file.metadata().await?.len() == offer.size
        {
            let hasher = hash_prefix(&mut file, offer.size, buf).await?;
            if hasher.finalize().to_hex().as_str() == offer.blake3 {
                return Ok(Self {
                    offset: offer.size,
                    hasher,
                    marker,
                    destination: Destination::Published(name),
                });
            }
        }

        let path = base.with_extension("part");
        let mut file = locked(&path).await?;
        if file.metadata().await?.len() > offer.size {
            file.set_len(0).await?;
        }
        let offset = file.metadata().await?.len();
        let hasher = hash_prefix(&mut file, offset, buf).await?;
        Ok(Self {
            offset,
            hasher,
            marker,
            destination: Destination::Partial(Part { path, file }),
        })
    }

    fn partial(&mut self) -> Result<&mut Part> {
        match &mut self.destination {
            Destination::Partial(part) => Ok(part),
            Destination::Published(_) => bail!("cannot modify a delivered file"),
        }
    }

    pub async fn restart(&mut self) -> Result<()> {
        let file = &mut self.partial()?.file;
        file.set_len(0).await?;
        file.rewind().await?;
        self.hasher.reset();
        self.offset = 0;
        Ok(())
    }

    pub async fn append(&mut self, bytes: &[u8]) -> Result<()> {
        self.partial()?.file.write_all(bytes).await?;
        self.hasher.update(bytes);
        self.offset += bytes.len() as u64;
        Ok(())
    }

    pub async fn publish(mut self, inbox: &Path, original: &str) -> Result<String> {
        let mut part = match self.destination {
            Destination::Published(name) => return Ok(name),
            Destination::Partial(part) => part,
        };
        part.file.flush().await?;
        ensure!(
            part.file.metadata().await?.len() == self.offset,
            "partial file size changed"
        );
        part.file.sync_all().await?;
        let mut path = TempPath::try_from_path(part.path)?;
        // Keep the verified partial on cancellation, a full disk or a failed
        // rename. Only a successful no-replace operation consumes it.
        path.disable_cleanup(true);
        for index in 0..=MAX_COLLISIONS {
            let name = candidate(original, index);
            let dest = inbox.join(&name);
            match fs::symlink_metadata(&dest).await {
                Ok(_) => continue,
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
            // Journal the intended name before publishing. If the connection
            // dies before the receipt, the next attempt rehashes this file.
            self.marker.rewind().await?;
            self.marker.set_len(0).await?;
            self.marker.write_all(name.as_bytes()).await?;
            self.marker.flush().await?;
            self.marker.sync_all().await?;
            match path.persist_noclobber(&dest) {
                Ok(()) => {
                    #[cfg(unix)]
                    File::open(inbox).await?.sync_all().await?;
                    return Ok(name);
                }
                Err(e) if e.error.kind() == ErrorKind::AlreadyExists => path = e.path,
                Err(e) => return Err(e.error.into()),
            }
        }
        bail!("too many filename collisions")
    }
}
