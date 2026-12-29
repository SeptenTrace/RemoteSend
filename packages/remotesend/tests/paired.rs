//! Use real QUIC endpoints on the host's local interfaces without contacting
//! public DNS or Internet relays. Peer policy belongs to the local receiver.
use anyhow::{Context, Result, ensure};
use remotesend::{Config, Node};
use std::{path::Path, sync::Arc, time::Duration};
use tempfile::tempdir;
use tokio::time::{sleep, timeout};

fn config(dir: &Path, name: &str) -> Config {
    Config {
        home: dir.join(name).join("profile"),
        inbox: dir.join(name).join("inbox"),
        name: name.to_string(),
        relay: Some("off".into()),
        relay_only: false,
    }
}
async fn ticket(node: &Node, auto: bool) -> Result<String> {
    let v = node.invite(auto).await?;
    Ok(v["ticket"].as_str().unwrap().to_owned())
}

#[tokio::test]
async fn single_use_pairing_and_delivery_survive_restarts() -> Result<()> {
    let dir = tempdir()?;
    let a = Node::start(config(dir.path(), "sender"), false).await?;
    let b = Node::start(config(dir.path(), "phone"), false).await?;
    let c = Node::start(config(dir.path(), "stranger"), false).await?;
    assert!(Node::start(b.config.clone(), false).await.is_err());
    let old = ticket(&b, true).await?;
    b.cancel_invite();
    assert!(!b.inviting());
    assert!(c.pair(&old, "", false).await.is_err());
    let t = ticket(&b, true).await?;
    assert!(b.pair(&t, "", true).await.is_err());
    a.pair(&t, "", false).await?;
    assert!(c.pair(&t, "", false).await.is_err());
    assert!(!b.inviting());
    assert_eq!(b.status()["peers"].as_array().unwrap().len(), 1);
    assert_eq!(a.status()["peers"][0]["auto_accept"], false);
    assert_eq!(b.status()["peers"][0]["auto_accept"], true);
    assert_eq!(b.status()["relay_connected"], false);
    let before = b.id();
    b.close().await;
    drop(b);
    let b = Node::start(config(dir.path(), "phone"), false).await?;
    assert_eq!(b.id(), before);
    a.refresh().await;
    assert_eq!(a.status()["peers"][0]["online"], true);
    let file = dir.path().join("卡片 🎴.txt");
    let empty = dir.path().join("empty");
    std::fs::write(&file, "hello")?;
    std::fs::write(&empty, "")?;
    let result = a.send("phone", &[file.clone(), empty]).await?;
    assert_eq!(result["route"], "direct");
    assert_eq!(result["files"].as_array().unwrap().len(), 2);
    assert_eq!(std::fs::read(b.config.inbox.join("卡片 🎴.txt"))?, b"hello");
    let retry = a
        .send(&before.to_string(), std::slice::from_ref(&file))
        .await?;
    assert_eq!(retry["files"][0]["resumed"], 5);
    b.change("sender", None)?;
    assert!(a.send("phone", &[file]).await.is_err());
    assert_eq!(a.status()["transfers"][0]["state"], "failed");
    assert_eq!(b.status()["peers"].as_array().unwrap().len(), 0);
    a.close().await;
    b.close().await;
    c.close().await;
    Ok(())
}

async fn pending(b: &Node) -> Result<String> {
    timeout(Duration::from_secs(5), async {
        loop {
            if let Some(id) = b.status()["pending"][0]["id"].as_str() {
                return id.to_string();
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .context("consent was never requested")
}

#[tokio::test]
async fn manual_consent_is_one_batch_only_and_revocable() -> Result<()> {
    let dir = tempdir()?;
    let a = Node::start(config(dir.path(), "laptop"), false).await?;
    let b = Node::start(config(dir.path(), "phone"), false).await?;
    a.pair(&ticket(&b, false).await?, "", false).await?;
    let path = dir.path().join("hello.bin");
    std::fs::write(&path, b"original")?;
    let send = || {
        let a = Arc::clone(&a);
        let path = path.clone();
        tokio::spawn(async move { a.send("phone", &[path]).await })
    };
    let first = send();
    let id = pending(&b).await?;
    let prompt = b.status()["pending"][0].clone();
    assert_eq!(prompt["count"], 1);
    assert_eq!(prompt["bytes"], 8);
    assert_eq!(prompt["first"], "hello.bin");
    assert!(!b.config.inbox.join("hello.bin").exists());
    b.decide(&id, false)?;
    assert!(first.await?.is_err());
    assert!(b.decide(&id, true).is_err());
    let second = send();
    b.decide(&pending(&b).await?, true)?;
    second.await??;
    let third = send();
    let expired = pending(&b).await?;
    b.change("laptop", None)?;
    assert!(third.await?.is_err());
    assert!(b.decide(&expired, true).is_err());
    // A newly minted invitation repairs a one-sided pairing without inheriting trust.
    a.pair(&ticket(&b, true).await?, "", false).await?;
    send().await??;
    b.change("laptop", Some(false))?;
    let cancelled = send();
    pending(&b).await?;
    a.cancel("phone")?;
    ensure!(cancelled.await?.is_err(), "cancelled transfer completed");
    a.close().await;
    b.close().await;
    Ok(())
}

#[tokio::test]
async fn bad_profiles_and_unsafe_relays_fail_closed() -> Result<()> {
    let dir = tempdir()?;
    let config = config(dir.path(), "test");
    for endpoint in [
        "http://untrusted.example",
        "https://u:p@example.com",
        "https://example.com/?token=secret",
    ] {
        let mut test = config.clone();
        test.relay = Some(endpoint.into());
        assert!(Node::start(test, false).await.is_err());
    }
    let key = config.home.join("identity.key");
    std::fs::write(&key, b"broken")?;
    assert!(Node::start(config.clone(), false).await.is_err());
    assert_eq!(std::fs::read(&key)?, b"broken");
    #[cfg(unix)]
    {
        std::fs::remove_file(&key)?;
        std::os::unix::fs::symlink(dir.path().join("absent"), key)?;
        assert!(Node::start(config, false).await.is_err());
    }
    Ok(())
}

#[tokio::test]
async fn cancelling_an_invitation_interrupts_relay_discovery() -> Result<()> {
    // Keep discovery waiting on a loopback listener that never completes TLS.
    // The invitation must not silently reappear as a direct-only ticket.
    let stalled = std::net::TcpListener::bind("127.0.0.1:0")?;
    let dir = tempdir()?;
    let mut cfg = config(dir.path(), "offline");
    cfg.relay = Some(format!("https://{}/", stalled.local_addr()?));
    let node = Node::start(cfg, false).await?;
    let invite = node.invite(true);
    tokio::pin!(invite);
    assert!(
        timeout(Duration::from_millis(100), &mut invite)
            .await
            .is_err()
    );
    assert_eq!(node.status()["relay_connected"], false);
    node.cancel_invite();
    assert!(timeout(Duration::from_secs(1), invite).await?.is_err());
    assert!(!node.inviting());
    node.close().await;
    assert!(
        timeout(Duration::from_secs(1), node.invite(true))
            .await?
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn outbound_commands_never_enable_trusted_uploads() -> Result<()> {
    use remotesend::Incoming;
    let dir = tempdir()?;
    let a = Node::start(config(dir.path(), "sender"), false).await?;
    let receiver = config(dir.path(), "cli");
    let b = Node::start_with_policy(receiver.clone(), false, Incoming::PairingOnly).await?;
    a.pair(&ticket(&b, true).await?, "", true).await?;
    let source = dir.path().join("test.txt");
    std::fs::write(&source, b"file")?;
    let paths = std::slice::from_ref(&source);
    assert!(a.send("cli", paths).await.is_err());
    assert!(!receiver.inbox.exists());
    b.close().await;
    drop(b);

    let b = Node::start_with_policy(receiver.clone(), false, Incoming::Disabled).await?;
    assert!(b.invite(true).await.is_err());
    b.refresh().await;
    assert_eq!(b.status()["peers"][0]["online"], true);
    b.send("sender", paths).await?;
    assert_eq!(std::fs::read(a.config.inbox.join("test.txt"))?, b"file");
    assert!(a.send("cli", paths).await.is_err());
    assert!(!receiver.inbox.exists());
    b.close().await;
    a.close().await;
    Ok(())
}

#[tokio::test]
async fn probe_requires_pairing_and_never_requests_or_writes_a_file() -> Result<()> {
    use remotesend::Incoming;
    let dir = tempdir()?;
    let sender =
        Node::start_with_policy(config(dir.path(), "desktop"), false, Incoming::Disabled).await?;
    let receiver = Node::start(config(dir.path(), "phone"), false).await?;
    let wait = Duration::from_secs(2);
    let id = receiver.id().to_string();
    assert!(sender.probe(&id, wait).await.is_err());
    let paired = sender
        .pair(&ticket(&receiver, false).await?, "mobile", false)
        .await?;
    assert!(matches!(paired["path"].as_str(), Some("ipv4" | "ipv6")));
    assert!(sender.probe(&id, Duration::from_secs(9)).await.is_err());

    for target in ["mobile", id.as_str()] {
        let report = sender.probe(target, wait).await?;
        assert_eq!(report["peer"], id);
        assert_eq!(report["route"], "direct");
        assert!(matches!(report["path"].as_str(), Some("ipv4" | "ipv6")));
        assert!(matches!(
            report["initial_path"].as_str(),
            Some("ipv4" | "ipv6" | "unknown")
        ));
        assert!(report["elapsed_ms"].is_u64());
        assert!(report.get("files").is_none());
    }
    for node in [&sender, &receiver] {
        let state = node.status();
        assert_eq!(state["peers"][0]["online"], true);
        assert!(matches!(
            state["peers"][0]["path"].as_str(),
            Some("ipv4" | "ipv6")
        ));
        assert!(state["pending"].as_array().unwrap().is_empty());
        assert!(state["transfers"].as_array().unwrap().is_empty());
    }
    receiver.change("desktop", None)?;
    assert!(sender.probe("mobile", wait).await.is_err());
    assert!(!sender.config.inbox.exists());
    assert!(std::fs::read_dir(&receiver.config.inbox)?.next().is_none());
    sender.close().await;
    receiver.close().await;
    Ok(())
}
