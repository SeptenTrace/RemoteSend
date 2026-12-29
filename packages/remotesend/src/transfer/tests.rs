use super::*;
use std::fs;
use tempfile::tempdir;
use tokio::io::{DuplexStream, duplex, split};

const PEER: &str = "authenticated-test-peer";

fn progress() -> Progress {
    Arc::new(|_, done, total| assert!(done <= total))
}

async fn transfer(paths: &[PathBuf], inbox: &Path) -> Vec<Receipt> {
    let (client, server) = duplex(8192);
    let tx = async move {
        let (mut r, mut w) = split(client);
        send(&mut r, &mut w, paths, progress()).await
    };
    let rx = async move {
        let (mut r, mut w) = split(server);
        receive(&mut r, &mut w, inbox, PEER, progress()).await
    };
    let (sent, received) = timeout(Duration::from_secs(10), async { tokio::join!(tx, rx) })
        .await
        .unwrap();
    let received = received.unwrap();
    assert_eq!(sent.unwrap(), received);
    received
}

fn offer(name: &str, data: &[u8]) -> Offer {
    Offer {
        name: name.into(),
        size: data.len() as u64,
        blake3: blake3::hash(data).to_hex().to_string(),
    }
}

async fn partial_upload(inbox: &Path, name: &str, original: &[u8], body: &[u8]) {
    // Write exactly part of a real stream, then signal EOF before completion.
    let (mut client, server) = duplex(8192);
    let sender = async {
        write_frame(&mut client, Frame::Batch { count: 1 })
            .await
            .unwrap();
        write_frame(&mut client, Frame::Offer(offer(name, original)))
            .await
            .unwrap();
        assert!(matches!(
            read_frame(&mut client).await.unwrap(),
            Frame::Resume { offset: 0, .. }
        ));
        write_frame(&mut client, Frame::Start { offset: 0 })
            .await
            .unwrap();
        client.write_all(body).await.unwrap();
        client.shutdown().await.unwrap();
        assert!(read_frame(&mut client).await.is_err());
    };
    let ((), result) = tokio::join!(sender, receive_from(server, inbox));
    assert!(result.is_err());
    assert!(!inbox.join(name).exists());
}

async fn receive_from(server: DuplexStream, inbox: &Path) -> Result<Vec<Receipt>> {
    let (mut r, mut w) = split(server);
    receive(&mut r, &mut w, inbox, PEER, progress()).await
}

#[tokio::test]
async fn transfers_batches_empty_files_and_unicode_without_overwriting() {
    let dir = tempdir().unwrap();
    let inbox = dir.path().join("inbox");
    fs::create_dir(&inbox).unwrap();
    let one = dir.path().join("风景.jpg");
    let two = dir.path().join("empty");
    let bytes = (0..BUFFER * 4 + 13).map(|i| i as u8).collect::<Vec<_>>();
    fs::write(&one, &bytes).unwrap();
    fs::write(&two, []).unwrap();
    fs::write(inbox.join("风景.jpg"), b"keep").unwrap();
    let files = [one, two];
    let receipts = transfer(&files, &inbox).await;
    assert_eq!(receipts[0].name, "风景 (1).jpg");
    assert_eq!(receipts[0].blake3, blake3::hash(&bytes).to_hex().as_str());
    assert_eq!(receipts[1].size, 0);
    assert_eq!(fs::read(inbox.join("风景.jpg")).unwrap(), b"keep");
    assert_eq!(fs::read(inbox.join("风景 (1).jpg")).unwrap(), bytes);
    assert_eq!(fs::metadata(inbox.join("empty")).unwrap().len(), 0);

    // Covers retries after lost receipts, including empty files and collisions.
    let retried = transfer(&files, &inbox).await;
    assert_eq!(retried[0].name, receipts[0].name);
    assert_eq!(retried[0].resumed, bytes.len() as u64);
    assert_eq!(retried[1], receipts[1]);
    assert!(!inbox.join("风景 (2).jpg").exists());

    fs::write(inbox.join("风景 (1).jpg"), vec![0; bytes.len()]).unwrap();
    let edited = transfer(&files, &inbox).await;
    assert_eq!(edited[0].name, "风景 (2).jpg");
    assert_eq!(edited[0].resumed, 0);
    assert_eq!(
        fs::read(inbox.join("风景 (1).jpg")).unwrap(),
        vec![0; bytes.len()]
    );
}

#[tokio::test]
async fn interruption_resumes_verified_blocks_only() {
    let dir = tempdir().unwrap();
    let inbox = dir.path().join("inbox");
    let path = dir.path().join("film.mp4");
    let bytes = vec![42; BUFFER * 3 + 1];
    fs::write(&path, &bytes).unwrap();
    partial_upload(&inbox, "film.mp4", &bytes, &bytes[..BUFFER + 3]).await;
    let receipts = transfer(&[path], &inbox).await;
    assert_eq!(receipts[0].resumed, BUFFER as u64);
    assert_eq!(fs::read(inbox.join("film.mp4")).unwrap(), bytes);
}

#[tokio::test]
async fn interrupted_files_beyond_a_checkpoint_still_require_a_matching_prefix() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("video.bin");
    let cutoff = 5 * 1024 * 1024;
    let bytes = vec![42; cutoff + BUFFER + 127];
    fs::write(&path, &bytes).unwrap();
    let files = [path];
    let mut partial = bytes[..cutoff + 13].to_vec();
    for (name, expected) in [("clean", cutoff as u64), ("damaged", 0)] {
        let inbox = dir.path().join(name);
        partial_upload(&inbox, "video.bin", &bytes, &partial).await;
        let receipts = transfer(&files, &inbox).await;
        assert_eq!(receipts[0].resumed, expected);
        assert_eq!(fs::read(inbox.join("video.bin")).unwrap(), bytes);
        partial[0] ^= 1;
    }
}

#[tokio::test]
async fn corrupt_body_is_never_published_and_stale_prefix_restarts() {
    let dir = tempdir().unwrap();
    let inbox = dir.path().join("inbox");
    let path = dir.path().join("data.bin");
    let bytes = vec![42; BUFFER + 5];
    fs::write(&path, &bytes).unwrap();
    partial_upload(&inbox, "data.bin", &bytes, &vec![13; bytes.len()]).await;
    let receipts = transfer(&[path], &inbox).await;
    assert_eq!(receipts[0].resumed, 0);
    assert_eq!(fs::read(inbox.join("data.bin")).unwrap(), bytes);
}

#[tokio::test]
async fn malformed_batch_and_frame_lengths_are_rejected_before_allocation() {
    let temp = tempdir().unwrap();
    for count in [0, MAX_FILES + 1, usize::MAX] {
        let (mut tx, rx) = duplex(8192);
        write_frame(&mut tx, Frame::Batch { count }).await.unwrap();
        assert!(receive_from(rx, temp.path()).await.is_err());
    }
    for len in [0, MAX_FRAME as u32 + 1, u32::MAX] {
        let (mut tx, rx) = duplex(8192);
        tx.write_u32(len).await.unwrap();
        assert!(receive_from(rx, temp.path()).await.is_err());
    }
    assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 0);
}

#[tokio::test]
async fn rejects_invalid_offers_without_creating_files() {
    let dir = tempdir().unwrap();
    let inbox = dir.path().join("inbox");
    let mut oversized = offer("file", b"");
    oversized.size = u64::MAX;
    let mut malformed = offer("file", b"");
    malformed.blake3 = "f".into();
    for invalid in [oversized, malformed, offer("../escape", b"hello")] {
        let (mut tx, rx) = duplex(8192);
        write_frame(&mut tx, Frame::Batch { count: 1 })
            .await
            .unwrap();
        write_frame(&mut tx, Frame::Offer(invalid)).await.unwrap();
        assert!(receive_from(rx, &inbox).await.is_err());
    }
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn names_are_portable_and_cannot_address_private_state() {
    for invalid in [
        "",
        ".",
        "..",
        "../x",
        "/tmp/x",
        "C:\\name",
        "a:b",
        "x\0.bin",
        "a\nb",
        "a\u{202e}b",
        "a.",
        "a ",
        "COM1.txt",
        "LPT².z",
        "cOn",
        "aux .mp4",
        ".RemoteSend-v1",
        &"x".repeat(256),
    ] {
        assert!(storage::validate_name(invalid).is_err(), "{invalid:?}");
    }
    for valid in [
        ".env",
        "file.tar.gz",
        "风景图📸.jpg",
        "com10.mp3",
        &"x".repeat(255),
    ] {
        storage::validate_name(valid).unwrap();
    }
}

#[tokio::test]
async fn concurrent_same_name_different_contents_are_both_preserved() {
    let dir = tempdir().unwrap();
    let inbox = dir.path().join("inbox");
    let a = dir.path().join("file");
    let b = dir.path().join("other/file");
    fs::create_dir(dir.path().join("other")).unwrap();
    fs::write(&a, b"first").unwrap();
    fs::write(&b, b"second").unwrap();
    let (one, two) = ([a], [b]);
    let (first, second) = tokio::join!(transfer(&one, &inbox), transfer(&two, &inbox));
    assert_ne!(first[0].name, second[0].name);
    assert_eq!(fs::read(inbox.join(&first[0].name)).unwrap(), b"first");
    assert_eq!(fs::read(inbox.join(&second[0].name)).unwrap(), b"second");
}

#[tokio::test]
async fn partials_are_exclusive_and_bound_to_authenticated_peer() {
    let temp = tempdir().unwrap();
    let offer = offer("file", b"original");
    let mut buf = vec![0; BUFFER];
    let mut first = storage::Target::open(temp.path(), PEER, &offer, &mut buf)
        .await
        .unwrap();
    first.append(b"orig").await.unwrap();
    assert!(
        storage::Target::open(temp.path(), PEER, &offer, &mut buf)
            .await
            .is_err()
    );
    let other = storage::Target::open(temp.path(), "other", &offer, &mut buf)
        .await
        .unwrap();
    assert_eq!(other.offset, 0);
}

#[tokio::test]
async fn forged_acknowledgement_cannot_report_success() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("file");
    fs::write(&path, b"one").unwrap();
    let (client, mut server) = duplex(8192);
    let (mut r, mut w) = split(client);
    let fake = async {
        assert!(matches!(
            read_frame(&mut server).await.unwrap(),
            Frame::Batch { .. }
        ));
        assert!(matches!(
            read_frame(&mut server).await.unwrap(),
            Frame::Offer(_)
        ));
        write_frame(
            &mut server,
            Frame::Resume {
                offset: 0,
                prefix: blake3::hash(b"").to_hex().to_string(),
            },
        )
        .await
        .unwrap();
        assert!(matches!(
            read_frame(&mut server).await.unwrap(),
            Frame::Start { offset: 0 }
        ));
        let mut data = [0; 3];
        server.read_exact(&mut data).await.unwrap();
        assert_eq!(&data, b"one");
        write_frame(
            &mut server,
            Frame::Stored(Receipt {
                name: "file".into(),
                size: 3,
                resumed: 0,
                blake3: blake3::hash(b"two").to_hex().to_string(),
            }),
        )
        .await
        .unwrap();
    };
    let paths = [path];
    let ((), sent) = tokio::join!(fake, send(&mut r, &mut w, &paths, progress()));
    assert!(sent.is_err());
}

#[cfg(unix)]
#[tokio::test]
async fn refuses_links_for_sources_and_state_and_never_overwrites_link_targets() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let dir = tempdir().unwrap();
    let inbox = dir.path().join("inbox");
    fs::create_dir(&inbox).unwrap();
    let victim = dir.path().join("victim");
    fs::write(&victim, b"keep").unwrap();
    fs::set_permissions(&victim, fs::Permissions::from_mode(0o600)).unwrap();
    symlink(&victim, inbox.join("file")).unwrap();
    assert!(storage::open_source(&inbox.join("file")).await.is_err());

    let data = dir.path().join("file");
    fs::write(&data, b"new").unwrap();
    let receipt = transfer(&[data], &inbox).await;
    assert_eq!(receipt[0].name, "file (1)");
    let state = inbox.join(".remotesend-v1");
    let marker = fs::read_dir(&state)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    assert_eq!(marker.extension().unwrap(), "name");
    let offered = offer("file", b"new");
    let mut buf = vec![0; BUFFER];
    fs::remove_file(&marker).unwrap();
    symlink(&victim, &marker).unwrap();
    assert!(
        storage::Target::open(&inbox, PEER, &offered, &mut buf)
            .await
            .is_err()
    );
    fs::remove_file(&marker).unwrap();
    fs::hard_link(&victim, &marker).unwrap();
    assert!(
        storage::Target::open(&inbox, PEER, &offered, &mut buf)
            .await
            .is_err()
    );
    fs::rename(&state, inbox.join("archived")).unwrap();
    symlink(dir.path(), &state).unwrap();
    assert!(
        storage::Target::open(&inbox, PEER, &offered, &mut buf)
            .await
            .is_err()
    );
    assert_eq!(fs::read(victim).unwrap(), b"keep");
}

#[cfg(unix)]
#[tokio::test]
async fn impossible_file_size_is_rejected_before_receiving_data() {
    let dir = tempdir().unwrap();
    let mut offered = offer("large", b"");
    offered.size = u64::MAX;
    let mut buf = vec![0; BUFFER];
    assert!(
        storage::Target::open(dir.path(), PEER, &offered, &mut buf)
            .await
            .is_err()
    );
}

/// Exercise the real stream and on-disk resume path beyond a 32-bit offset.
/// Run with `cargo test -p remotesend --release resumes_above_four_gib -- --ignored`.
#[tokio::test]
#[ignore = "writes over 4 GiB to the local filesystem"]
async fn resumes_above_four_gib() {
    use std::io::{Seek, SeekFrom, Write};

    const BOUNDARY: u64 = 1 << 32;
    const SIZE: u64 = BOUNDARY + (128 << 20) + 317;
    let dir = tempdir().unwrap();
    let source = dir.path().join("large.bin");
    let inbox = dir.path().join("inbox");
    let mut file = fs::File::create(&source).unwrap();
    file.set_len(SIZE).unwrap();
    for offset in [0, BOUNDARY - 4, BOUNDARY + (2 << 20), SIZE - 13] {
        file.seek(SeekFrom::Start(offset)).unwrap();
        file.write_all(b"unaligned-tag").unwrap();
    }
    drop(file);
    let files = [source];
    let (client, server) = duplex(BUFFER * 2);
    let sender = async {
        let (mut r, mut w) = split(client);
        send(&mut r, &mut w, &files, progress()).await
    };
    let interrupted = async {
        let (r, mut w) = split(server);
        // End the connection in the middle of a block after the 4 GiB boundary.
        let mut r = r.take(BOUNDARY + (1 << 20) + 65536);
        receive(&mut r, &mut w, &inbox, PEER, progress()).await
    };
    let (tx, rx) = tokio::join!(sender, interrupted);
    assert!(tx.is_err() && rx.is_err());
    assert!(!inbox.join("large.bin").exists());
    let partial = fs::read_dir(inbox.join(".remotesend-v1"))
        .unwrap()
        .map(|entry| entry.unwrap())
        .find(|entry| entry.path().extension() == Some(std::ffi::OsStr::new("part")))
        .unwrap()
        .metadata()
        .unwrap()
        .len();
    assert_eq!(partial, BOUNDARY + (1 << 20));

    let (client, server) = duplex(BUFFER * 2);
    let sender = async {
        let (mut r, mut w) = split(client);
        send(&mut r, &mut w, &files, progress()).await
    };
    let (sent, received) = tokio::join!(sender, receive_from(server, &inbox));
    let receipts = received.unwrap();
    assert_eq!(sent.unwrap(), receipts);
    assert_eq!(receipts[0].resumed, partial);
    assert_eq!(receipts[0].size, SIZE);
    for path in [&files[0], &inbox.join("large.bin")] {
        let mut file = fs::File::open(path).unwrap();
        let mut hasher = blake3::Hasher::new();
        assert_eq!(std::io::copy(&mut file, &mut hasher).unwrap(), SIZE);
        assert_eq!(hasher.finalize().to_hex().as_str(), receipts[0].blake3);
    }
}

#[tokio::test]
async fn changed_consent_limits_are_rejected_before_writing() {
    let dir = tempdir().unwrap();
    let approved = Summary {
        count: 1,
        first: "photo.png".into(),
        bytes: 3,
    };
    for (count, name, body) in [
        (2, "photo.png", "abc"),
        (1, "other.png", "abc"),
        (1, "photo.png", "longer"),
    ] {
        let (mut client, server) = duplex(8192);
        write_frame(&mut client, Frame::Batch { count })
            .await
            .unwrap();
        write_frame(&mut client, Frame::Offer(offer(name, body.as_bytes())))
            .await
            .unwrap();
        let (mut r, mut w) = split(server);
        let result = timeout(
            Duration::from_secs(2),
            receive_checked(
                &mut r,
                &mut w,
                dir.path(),
                PEER,
                plain(progress()),
                Some(&approved),
                |_| panic!("rejected batch cannot have receipts"),
            ),
        )
        .await
        .unwrap();
        assert!(result.is_err());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}

#[tokio::test]
async fn gate_prevents_payload_and_retry_rejects_a_different_offer() -> Result<()> {
    let dir = tempdir()?;
    let inbox = dir.path().join("inbox");
    let paths = [dir.path().join("file.bin")];
    fs::write(&paths[0], b"payload")?;
    let mut state = SendState::inspect(&paths).await?;
    for changed in [false, true] {
        let (client, server) = duplex(2048);
        if changed {
            // Even a replacement with the same metadata must match the
            // original digest once an offer has gone out on an older stream.
            state.pending = Some(blake3::hash(b"another"));
        }
        let sender = async {
            let (mut r, mut w) = split(client);
            send_when_ready(
                &mut r,
                &mut w,
                &mut state,
                plain(progress()),
                async { Err(crate::DirectRequired.into()) },
                |_| panic!("no receipt should be accepted"),
            )
            .await
        };
        let (sent, received) = tokio::join!(sender, receive_from(server, &inbox));
        let err = sent.unwrap_err();
        if changed {
            assert!(err.to_string().contains("source changed"));
        } else {
            assert!(err.is::<crate::DirectRequired>());
        }
        assert!(received.is_err());
        assert!(!inbox.join("file.bin").exists());
        assert_eq!(state.payload_bytes_written, 0);
        assert!(state.receipts.is_empty());
        for entry in fs::read_dir(inbox.join(".remotesend-v1"))? {
            assert_eq!(entry?.metadata()?.len(), 0);
        }
    }
    Ok(())
}

#[tokio::test]
async fn no_payload_gate_for_a_fully_verified_duplicate() -> Result<()> {
    let dir = tempdir()?;
    let inbox = dir.path().join("inbox");
    let paths = [dir.path().join("file.bin")];
    fs::write(&paths[0], b"duplicate")?;
    transfer(&paths, &inbox).await;
    let mut state = SendState::inspect(&paths).await?;
    let (client, server) = duplex(2048);
    let sender = async {
        let (mut r, mut w) = split(client);
        send_when_ready(
            &mut r,
            &mut w,
            &mut state,
            plain(progress()),
            async { panic!("no payload to gate") },
            |_| {},
        )
        .await
    };
    let (sent, received) = tokio::join!(sender, receive_from(server, &inbox));
    sent?;
    assert_eq!(state.receipts, received?);
    assert_eq!(state.receipts[0].resumed, 9);
    assert_eq!(state.payload_bytes_written, 0);
    Ok(())
}
