//! Keep a bounded set of BLAKE3 states during the mandatory source scan.
//! They never leave this offer. The receiver still has to prove the exact
//! prefix, and publication still requires the digest of the entire file.

use super::{BUFFER, advance_hash};
use anyhow::{Result, ensure};
use blake3::{Hash, Hasher};
use std::io::SeekFrom;
use tokio::io::{AsyncRead, AsyncSeek, AsyncSeekExt};

const MIN_STRIDE: u64 = 4 * 1024 * 1024;
const MAX_STATES: u64 = 256;

fn stride(size: u64) -> u64 {
    // Keep reads aligned to the transfer buffer even for multi-terabyte files.
    size.div_ceil(MAX_STATES + 1)
        .next_multiple_of(BUFFER as u64)
        .max(MIN_STRIDE)
}

pub(super) struct SourceHashes {
    pub(super) digest: Hash,
    size: u64,
    states: Vec<Hasher>,
}

impl SourceHashes {
    /// Read the freshly opened source once. Neither the empty prefix nor EOF
    /// needs a stored state, so small files allocate no checkpoint buffer.
    pub(super) async fn scan(
        file: &mut (impl AsyncRead + Unpin),
        size: u64,
        buf: &mut [u8],
    ) -> Result<Self> {
        let stride = stride(size);
        let mut states = Vec::with_capacity((size.saturating_sub(1) / stride) as usize);
        let mut hasher = Hasher::new();
        let mut remaining = size;
        while remaining > stride {
            advance_hash(file, &mut hasher, stride, buf).await?;
            states.push(hasher.clone());
            remaining -= stride;
        }
        advance_hash(file, &mut hasher, remaining, buf).await?;
        Ok(Self {
            digest: hasher.finalize(),
            size,
            states,
        })
    }

    /// Consume the states before streaming the body. On success the source
    /// cursor is at the returned offset, including after a rejected prefix.
    pub(super) async fn resume(
        mut self,
        file: &mut (impl AsyncRead + AsyncSeek + Unpin),
        offset: u64,
        prefix: Hash,
        buf: &mut [u8],
    ) -> Result<u64> {
        ensure!(offset <= self.size, "invalid resume offset");
        if offset == self.size && prefix == self.digest {
            return Ok(offset);
        }
        if offset > 0 && offset < self.size {
            let index = (offset / stride(self.size)) as usize;
            let mut hasher = if index == 0 {
                Hasher::new()
            } else {
                self.states.swap_remove(index - 1)
            };
            let start = hasher.count();
            file.seek(SeekFrom::Start(start)).await?;
            advance_hash(file, &mut hasher, offset - start, buf).await?;
            if hasher.finalize() == prefix {
                return Ok(offset);
            }
        }
        file.rewind().await?;
        Ok(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transfer::MAX_BATCH_BYTES;
    use std::{
        io::{self, Cursor},
        pin::Pin,
        task::{Context, Poll},
    };
    use tokio::io::ReadBuf;

    struct Meter<'a> {
        inner: Cursor<&'a [u8]>,
        bytes: u64,
    }

    impl AsyncRead for Meter<'_> {
        fn poll_read(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            let before = buf.filled().len();
            let result = Pin::new(&mut self.inner).poll_read(cx, buf);
            self.bytes += (buf.filled().len() - before) as u64;
            result
        }
    }

    impl AsyncSeek for Meter<'_> {
        fn start_seek(mut self: Pin<&mut Self>, position: SeekFrom) -> io::Result<()> {
            Pin::new(&mut self.inner).start_seek(position)
        }

        fn poll_complete(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<u64>> {
            Pin::new(&mut self.inner).poll_complete(cx)
        }
    }

    #[test]
    fn checkpoint_allocation_stays_bounded_for_the_full_batch_limit() {
        assert!(size_of::<Hasher>() * MAX_STATES as usize <= 512 * 1024);
        let threshold = MIN_STRIDE * (MAX_STATES + 1);
        for size in [
            0,
            1,
            MIN_STRIDE,
            MIN_STRIDE + 1,
            threshold,
            threshold + 1,
            (1 << 32) + 123,
            MAX_BATCH_BYTES,
        ] {
            let step = stride(size);
            assert_eq!(step % BUFFER as u64, 0);
            assert!(step >= MIN_STRIDE);
            let count = size.saturating_sub(1) / step;
            assert!(count <= MAX_STATES);
            assert_eq!(count == 0, size <= MIN_STRIDE);
        }
    }

    #[tokio::test]
    async fn reads_only_the_checkpoint_tail_and_positions_the_payload() {
        let size = MIN_STRIDE * 2 + 317;
        let mut body = vec![0; size as usize];
        for (index, block) in body.chunks_mut(BUFFER).enumerate() {
            block.fill(index as u8);
        }
        let mut buf = vec![0; BUFFER];
        for offset in [
            0,
            1,
            MIN_STRIDE - 1,
            MIN_STRIDE,
            MIN_STRIDE + 1,
            MIN_STRIDE * 2 + 17,
            size,
        ] {
            let mut file = Meter {
                inner: Cursor::new(&body),
                bytes: 0,
            };
            let hashes = SourceHashes::scan(&mut file, size, &mut buf).await.unwrap();
            assert_eq!(file.bytes, size);
            assert_eq!(hashes.digest, blake3::hash(&body));
            let prefix = blake3::hash(&body[..offset as usize]);
            let resumed = hashes
                .resume(&mut file, offset, prefix, &mut buf)
                .await
                .unwrap();
            assert_eq!(resumed, offset);
            assert_eq!(file.inner.position(), offset);
            let reread = if offset == size {
                0
            } else {
                offset % MIN_STRIDE
            };
            assert_eq!(file.bytes - size, reread);
        }
    }

    #[tokio::test]
    async fn rejects_impossible_offsets_and_never_uses_a_bad_prefix() {
        let size = MIN_STRIDE + 53;
        let body = vec![7; size as usize];
        let mut file = Cursor::new(&body);
        let mut buf = vec![0; BUFFER];
        let bad = blake3::hash(b"stale");
        for offset in [MIN_STRIDE, MIN_STRIDE + 13, size] {
            let hashes = SourceHashes::scan(&mut file, size, &mut buf).await.unwrap();
            assert_eq!(
                hashes
                    .resume(&mut file, offset, bad, &mut buf)
                    .await
                    .unwrap(),
                0
            );
            assert_eq!(file.position(), 0);
        }
        let hashes = SourceHashes::scan(&mut file, size, &mut buf).await.unwrap();
        assert!(
            hashes
                .resume(&mut file, u64::MAX, bad, &mut buf)
                .await
                .is_err()
        );
    }
}
