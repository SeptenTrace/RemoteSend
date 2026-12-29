//! File protocol for one authenticated, approved bidirectional stream.
//!
//! A batch has a bounded number of files. For each offer, the receiver returns
//! the length and BLAKE3 of its private partial. The sender verifies that prefix
//! before selecting a nonzero offset. Exactly `size - offset` raw bytes follow.
//! The receiver acknowledges each file only after durable, no-clobber publication.
//! Retrying the same batch safely skips files whose receipts still match on disk.

mod checkpoints;
mod storage;
#[cfg(test)]
mod tests;

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use tokio::{
    fs::File,
    io::{AsyncRead, AsyncReadExt, AsyncSeekExt, AsyncWrite, AsyncWriteExt},
    time::{Instant, timeout},
};

pub type Progress = Arc<dyn Fn(&str, u64, u64) + Send + Sync>;
/// A missing offset means the file is still being prepared.
pub(crate) type FileProgress = Arc<dyn Fn(&str, u64, u64, Option<u64>) + Send + Sync>;
fn plain(progress: Progress) -> FileProgress {
    Arc::new(move |name, done, total, _| progress(name, done, total))
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Receipt {
    /// Actual name on the receiving device, including any collision suffix.
    pub name: String,
    pub size: u64,
    pub blake3: String,
    /// Bytes already present and verified when this transfer began.
    pub resumed: u64,
}

const MAX_FILES: usize = 1024;
const MAX_BATCH_BYTES: u64 = 16 * 1024 * 1024 * 1024 * 1024;
const MAX_FRAME: usize = 4096;
const BUFFER: usize = 256 * 1024;
const IDLE: Duration = Duration::from_secs(90);
const MAX_PREPARATION: Duration = Duration::from_secs(2 * 60 * 60);

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Offer {
    name: String,
    size: u64,
    blake3: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum Frame {
    Batch { count: usize },
    Offer(Offer),
    Resume { offset: u64, prefix: String },
    Start { offset: u64 },
    Stored(Receipt),
    Working,
    Rejected,
}

async fn write_frame<W: AsyncWrite + Unpin>(w: &mut W, frame: Frame) -> Result<()> {
    let json = serde_json::to_vec(&frame)?;
    ensure!(json.len() <= MAX_FRAME, "control frame too large");
    timeout(IDLE, async {
        w.write_u32(json.len() as u32).await?;
        w.write_all(&json).await?;
        w.flush().await
    })
    .await
    .context("control write timed out")??;
    Ok(())
}

async fn read_frame<R: AsyncRead + Unpin>(r: &mut R) -> Result<Frame> {
    timeout(MAX_PREPARATION, async {
        loop {
            let frame = timeout(IDLE, async {
                let len = r.read_u32().await? as usize;
                ensure!(
                    (1..=MAX_FRAME).contains(&len),
                    "invalid control frame length"
                );
                let mut buf = vec![0u8; len];
                r.read_exact(&mut buf).await?;
                Ok::<Frame, anyhow::Error>(serde_json::from_slice(&buf)?)
            })
            .await
            .context("control read timed out")??;
            match frame {
                Frame::Working => continue,
                Frame::Rejected => bail!("peer rejected file or failed verification"),
                frame => return Ok(frame),
            }
        }
    })
    .await
    .context("file preparation timed out")?
}

// Hashing a large file on a phone can outlast both the stream and transport's
// idle timers. Keep the other side informed only at frame boundaries.
async fn prepare<W, T>(w: &mut W, work: impl Future<Output = Result<T>>) -> Result<T>
where
    W: AsyncWrite + Unpin,
{
    tokio::pin!(work);
    loop {
        tokio::select! {
            result = &mut work => return result,
            _ = tokio::time::sleep(Duration::from_secs(10)) => {
                write_frame(w, Frame::Working).await?;
            }
        }
    }
}

async fn hash_prefix(file: &mut File, remaining: u64, buf: &mut [u8]) -> Result<blake3::Hasher> {
    file.rewind().await?;
    let mut hasher = blake3::Hasher::new();
    advance_hash(file, &mut hasher, remaining, buf).await?;
    Ok(hasher)
}

async fn advance_hash(
    file: &mut (impl AsyncRead + Unpin),
    hasher: &mut blake3::Hasher,
    mut remaining: u64,
    buf: &mut [u8],
) -> Result<()> {
    while remaining > 0 {
        let n = remaining.min(buf.len() as u64) as usize;
        file.read_exact(&mut buf[..n]).await?;
        hasher.update(&buf[..n]);
        remaining -= n as u64;
    }
    Ok(())
}

fn validate_count(count: usize) -> Result<()> {
    ensure!(
        (1..=MAX_FILES).contains(&count),
        "expected 1 to {MAX_FILES} files"
    );
    Ok(())
}

fn account(total: &mut u64, size: u64) -> Result<()> {
    ensure!(
        size <= MAX_BATCH_BYTES - *total,
        "batch exceeds the 16 TiB limit"
    );
    *total += size;
    Ok(())
}

fn source_name(path: &Path) -> Result<&str> {
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .context("invalid UTF-8 filename")?;
    storage::validate_name(name)?;
    Ok(name)
}

/// The receiver approves these limits before the first file is offered.
/// Never trust the declared summary without binding it to the data stream.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Summary {
    pub count: usize,
    pub bytes: u64,
    pub first: String,
}

impl Summary {
    pub fn validate(&self) -> Result<()> {
        validate_count(self.count)?;
        ensure!(self.bytes <= MAX_BATCH_BYTES, "invalid transfer size");
        storage::validate_name(&self.first)
    }
}

/// Reopening a source during a reconnect must not silently select a replacement.
/// Pin identity where the OS exposes it, plus size and modification time. The
/// full content hash of the outstanding offer is checked on every new stream.
#[derive(Debug, PartialEq, Eq)]
struct Source {
    size: u64,
    modified: Option<std::time::SystemTime>,
    #[cfg(unix)]
    id: (u64, u64),
}

impl Source {
    fn from_metadata(meta: &std::fs::Metadata) -> Self {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Self {
            size: meta.len(),
            modified: meta.modified().ok(),
            #[cfg(unix)]
            id: (meta.dev(), meta.ino()),
        }
    }
}

pub(crate) struct SendState<'a> {
    paths: &'a [PathBuf],
    sources: Vec<Source>,
    pending: Option<blake3::Hash>,
    pub receipts: Vec<Receipt>,
    pub payload_bytes_written: u64,
}

impl<'a> SendState<'a> {
    pub async fn inspect(paths: &'a [PathBuf]) -> Result<Self> {
        validate_count(paths.len())?;
        let mut bytes = 0;
        let mut sources = Vec::with_capacity(paths.len());
        for path in paths {
            source_name(path)?;
            let meta = tokio::fs::symlink_metadata(path).await?;
            ensure!(meta.is_file(), "select regular files only");
            account(&mut bytes, meta.len())?;
            sources.push(Source::from_metadata(&meta));
        }
        Ok(Self {
            paths,
            sources,
            receipts: Vec::with_capacity(paths.len()),
            pending: None,
            payload_bytes_written: 0,
        })
    }

    pub fn remaining(&self) -> Result<Summary> {
        let start = self.receipts.len();
        let paths = &self.paths[start..];
        validate_count(paths.len())?;
        Ok(Summary {
            count: paths.len(),
            bytes: self.sources[start..].iter().map(|source| source.size).sum(),
            first: source_name(&paths[0])?.into(),
        })
    }
}

pub async fn send<R, W>(
    read: &mut R,
    write: &mut W,
    paths: &[PathBuf],
    progress: Progress,
) -> Result<Vec<Receipt>>
where
    R: AsyncRead + Unpin + Send,
    W: AsyncWrite + Unpin + Send,
{
    let mut state = SendState::inspect(paths).await?;
    send_when_ready(
        read,
        write,
        &mut state,
        plain(progress),
        std::future::ready(Ok(())),
        |_| {},
    )
    .await?;
    Ok(state.receipts)
}

/// Let address discovery run during hashing and resume negotiation. A fully
/// resumed batch needs no payload and never spends time waiting for a route.
pub(crate) async fn send_when_ready<R, W>(
    read: &mut R,
    write: &mut W,
    state: &mut SendState<'_>,
    progress: FileProgress,
    ready: impl Future<Output = Result<()>> + Send,
    mut confirmed: impl FnMut(&Receipt) + Send,
) -> Result<()>
where
    R: AsyncRead + Unpin + Send,
    W: AsyncWrite + Unpin + Send,
{
    let mut ready = Some(ready);
    let start = state.receipts.len();
    let paths = &state.paths[start..];
    write_frame(write, Frame::Batch { count: paths.len() }).await?;
    let mut buf = vec![0; BUFFER];
    for (path, source) in paths.iter().zip(&state.sources[start..]) {
        let name = source_name(path)?;
        let mut file = storage::open_source(path).await?;
        ensure!(
            &Source::from_metadata(&file.metadata().await?) == source,
            "source file changed"
        );
        let size = source.size;
        progress(name, 0, size, None);
        let hashes = prepare(
            write,
            checkpoints::SourceHashes::scan(&mut file, size, &mut buf),
        )
        .await?;
        let digest = hashes.digest;
        ensure!(
            *state.pending.get_or_insert(digest) == digest,
            "source changed before reconnect"
        );
        write_frame(
            write,
            Frame::Offer(Offer {
                name: name.into(),
                size,
                blake3: digest.to_hex().to_string(),
            }),
        )
        .await?;
        let Frame::Resume { offset, prefix } = read_frame(read).await? else {
            bail!("expected resume frame");
        };
        let prefix = blake3::Hash::from_hex(&prefix)?;
        let offset = prepare(write, hashes.resume(&mut file, offset, prefix, &mut buf)).await?;
        write_frame(write, Frame::Start { offset }).await?;
        let mut done = offset;
        progress(name, done, size, Some(offset));
        let mut reported = Instant::now();
        while done < size {
            let n = (size - done).min(BUFFER as u64) as usize;
            file.read_exact(&mut buf[..n])
                .await
                .context("source file changed")?;
            // Check the route after reading the first chunk. Control frames and
            // a slow disk must not consume the caller's direct-start check.
            if let Some(wait) = ready.take() {
                wait.await?;
            }
            timeout(IDLE, async {
                let mut bytes = &buf[..n];
                while !bytes.is_empty() {
                    let written = write.write(bytes).await?;
                    ensure!(written > 0, "upload stream closed");
                    state.payload_bytes_written += written as u64;
                    bytes = &bytes[written..];
                }
                Ok::<_, anyhow::Error>(())
            })
            .await
            .context("upload timed out")??;
            done += n as u64;
            if done == size || reported.elapsed() >= Duration::from_millis(100) {
                progress(name, done, size, Some(offset));
                reported = Instant::now();
            }
        }
        timeout(IDLE, write.flush())
            .await
            .context("upload flush timed out")??;
        let Frame::Stored(receipt) = read_frame(read).await? else {
            bail!("missing file receipt");
        };
        storage::validate_name(&receipt.name)?;
        ensure!(
            receipt.size == size
                && receipt.resumed == offset
                && receipt.blake3 == digest.to_hex().as_str(),
            "incorrect file receipt"
        );
        confirmed(&receipt);
        state.receipts.push(receipt);
        state.pending = None;
    }
    Ok(())
}

pub async fn receive<R, W>(
    read: &mut R,
    write: &mut W,
    inbox: &Path,
    peer: &str,
    progress: Progress,
) -> Result<Vec<Receipt>>
where
    R: AsyncRead + Unpin + Send,
    W: AsyncWrite + Unpin + Send,
{
    receive_checked(read, write, inbox, peer, plain(progress), None, |_| {}).await
}

pub(crate) async fn receive_checked<R: AsyncRead + Unpin, W: AsyncWrite + Unpin>(
    read: &mut R,
    write: &mut W,
    inbox: &Path,
    peer: &str,
    progress: FileProgress,
    approved: Option<&Summary>,
    confirmed: impl FnMut(&Receipt) + Send,
) -> Result<Vec<Receipt>> {
    let result = receive_batch(read, write, inbox, peer, progress, approved, confirmed).await;
    if result.is_err() {
        // Never return local paths, private state or detailed filesystem errors.
        let _ = timeout(Duration::from_secs(2), write_frame(write, Frame::Rejected)).await;
    }
    result
}

async fn receive_batch<R: AsyncRead + Unpin, W: AsyncWrite + Unpin>(
    read: &mut R,
    write: &mut W,
    inbox: &Path,
    peer: &str,
    progress: FileProgress,
    approved: Option<&Summary>,
    mut confirmed: impl FnMut(&Receipt) + Send,
) -> Result<Vec<Receipt>> {
    let Frame::Batch { count } = read_frame(read).await? else {
        bail!("missing batch header");
    };
    validate_count(count)?;
    if let Some(summary) = approved {
        ensure!(summary.count == count, "file count changed after consent");
    }
    ensure!(!peer.is_empty(), "missing authenticated peer");
    let mut receipts = Vec::with_capacity(count);
    let mut total = 0;
    let mut buf = vec![0u8; BUFFER];
    for index in 0..count {
        let Frame::Offer(offer) = read_frame(read).await? else {
            bail!("expected file offer");
        };
        storage::validate_name(&offer.name)?;
        let digest = blake3::Hash::from_hex(&offer.blake3)?;
        ensure!(
            digest.to_hex().as_str() == offer.blake3,
            "noncanonical digest"
        );
        account(&mut total, offer.size)?;
        if let Some(summary) = approved {
            ensure!(
                index != 0 || summary.first == offer.name,
                "first file changed after consent"
            );
            ensure!(
                total <= summary.bytes && (index + 1 != count || total == summary.bytes),
                "size changed after consent"
            );
        }
        progress(&offer.name, 0, offer.size, None);
        let mut target =
            prepare(write, storage::Target::open(inbox, peer, &offer, &mut buf)).await?;
        let available = target.offset;
        write_frame(
            write,
            Frame::Resume {
                offset: available,
                prefix: target.hasher.finalize().to_hex().to_string(),
            },
        )
        .await?;
        let Frame::Start { offset } = read_frame(read).await? else {
            bail!("expected file data");
        };
        ensure!(
            offset == 0 || offset == available,
            "invalid starting offset"
        );
        if offset != available {
            target.restart().await?;
        }
        let mut done = offset;
        progress(&offer.name, done, offer.size, Some(offset));
        let mut reported = Instant::now();
        while done < offer.size {
            let n = (offer.size - done).min(BUFFER as u64) as usize;
            timeout(IDLE, read.read_exact(&mut buf[..n]))
                .await
                .context("download timed out")??;
            target.append(&buf[..n]).await?;
            done += n as u64;
            if reported.elapsed() >= Duration::from_millis(100) {
                progress(&offer.name, done, offer.size, Some(offset));
                reported = Instant::now();
            }
        }
        ensure!(
            target.hasher.finalize() == digest,
            "BLAKE3 verification failed"
        );
        let name = prepare(write, target.publish(inbox, &offer.name)).await?;
        let receipt = Receipt {
            name,
            size: offer.size,
            blake3: offer.blake3,
            resumed: offset,
        };
        progress(&receipt.name, offer.size, offer.size, Some(offset));
        confirmed(&receipt);
        write_frame(write, Frame::Stored(receipt.clone())).await?;
        receipts.push(receipt);
    }
    Ok(receipts)
}
