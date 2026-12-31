//! Narrow, versioned boundary for the optional Internet engine. The app calls
//! it from worker isolates; no stream data or identity secret crosses this ABI.
use anyhow::{Context, Result, bail, ensure};
use remotesend::{Config, Node};
use serde_json::{Value, json};
use std::{
    ffi::{CStr, CString, c_char},
    sync::{Arc, LazyLock},
};
use tokio::{
    runtime::Runtime,
    sync::{Mutex, watch},
};

static RUNTIME: LazyLock<Runtime> = LazyLock::new(|| {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(3)
        .enable_all()
        .build()
        .expect("RemoteSend runtime")
});
struct Running {
    node: Arc<Node>,
    // One receiver per command. Shutdown wakes pending commands, then waits
    // until they have dropped the old profile before permitting a restart.
    shutdown: watch::Sender<()>,
}

static NODE: Mutex<Option<Running>> = Mutex::const_new(None);

#[cfg(target_os = "android")]
static APP: std::sync::OnceLock<jni::objects::GlobalRef> = std::sync::OnceLock::new();

async fn command(v: Value) -> Result<Value> {
    let op = v["op"].as_str().context("missing op")?;
    let mut slot = NODE.lock().await;
    if op == "start" {
        #[cfg(target_os = "android")]
        ensure!(
            APP.get().is_some(),
            "Android network context is not initialized"
        );
        #[cfg(target_os = "macos")]
        let shared = v["shared"].as_bool() == Some(true);
        let mut config: Config = serde_json::from_value(v)?;
        config.name = config.name.trim().to_owned();
        if let Some(active) = &*slot {
            ensure!(
                active.node.config == config,
                "stop RemoteSend before changing settings"
            );
            return Ok(active.node.status());
        }
        #[cfg(target_os = "macos")]
        let node = if shared {
            Node::start_shared(config).await?
        } else {
            Node::start(config, true).await?
        };
        #[cfg(not(target_os = "macos"))]
        let node = Node::start(config, true).await?;
        let result = node.status();
        *slot = Some(Running {
            node,
            shutdown: watch::channel(()).0,
        });
        return Ok(result);
    }
    if op == "stop" {
        if let Some(active) = slot.take() {
            active.shutdown.send_replace(());
            tokio::join!(active.node.close(), active.shutdown.closed());
        }
        return Ok(json!({}));
    }
    if op == "status" && slot.is_none() {
        return Ok(json!({"running":false}));
    }
    let active = slot.as_ref().context("RemoteSend is stopped")?;
    let mut shutdown = active.shutdown.subscribe();
    let node = active.node.clone();
    drop(slot);
    // Keep lifecycle operations serialized without blocking status, consent
    // or cancellation behind a potentially long-running send.
    let result = tokio::select! {
        biased;
        _ = shutdown.changed() => Err(anyhow::anyhow!("RemoteSend is stopped")),
        result = dispatch(&node, op, &v) => result,
    };
    drop(node);
    drop(shutdown);
    result
}

async fn dispatch(node: &Node, op: &str, v: &Value) -> Result<Value> {
    let text = |key: &str| v[key].as_str().with_context(|| format!("missing {key}"));
    let auto = v["auto_accept"].as_bool().unwrap_or(false);
    match op {
        "status" => Ok(node.status()),
        "network_change" => {
            node.network_change().await;
            Ok(json!({}))
        }
        "cancel_invite" => {
            node.cancel_invite();
            Ok(json!({}))
        }
        "cancel" => {
            node.cancel(text("peer")?)?;
            Ok(json!({}))
        }
        "invite" => node.invite(auto).await,
        "pair" => {
            node.pair(text("ticket")?, v["name"].as_str().unwrap_or(""), auto)
                .await
        }
        "send" => {
            let paths: Vec<std::path::PathBuf> = serde_json::from_value(v["paths"].clone())?;
            node.send(text("peer")?, &paths).await
        }
        "link_lan" => {
            node.link_lan(text("peer")?, Some(text("fingerprint")?))?;
            Ok(json!({}))
        }
        "unlink_lan" => {
            node.link_lan(text("peer")?, None)?;
            Ok(json!({}))
        }
        "trust" | "forget" => {
            node.change(text("peer")?, (op == "trust").then_some(auto))?;
            Ok(json!({}))
        }
        "decide" => {
            node.decide(text("id")?, v["accept"].as_bool().unwrap_or(false))?;
            Ok(json!({}))
        }
        _ => bail!("unsupported operation"),
    }
}

/// # Safety
/// Input must remain a valid NUL-terminated UTF-8 string until return. Free
/// the returned allocation once with remotesend_free_v1.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn remotesend_command_v1(input: *const c_char) -> *mut c_char {
    let result = std::panic::catch_unwind(|| -> Result<Value> {
        ensure!(!input.is_null(), "empty request");
        let bytes = unsafe { CStr::from_ptr(input) }.to_bytes();
        ensure!(bytes.len() <= 4 * 1024 * 1024, "request too large");
        RUNTIME.block_on(command(serde_json::from_slice(bytes)?))
    });
    let value = match result {
        Ok(Ok(data)) => json!({"ok":true,"data":data}),
        Ok(Err(error)) => json!({"ok":false,"error":format!("{error:#}")}),
        Err(_) => json!({"ok":false,"error":"RemoteSend internal error"}),
    };
    CString::new(value.to_string())
        .expect("JSON contains no raw NUL")
        .into_raw()
}

/// # Safety
/// Only pass a live allocation from remotesend_command_v1, exactly once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn remotesend_free_v1(ptr: *mut c_char) {
    if !ptr.is_null() {
        drop(unsafe { CString::from_raw(ptr) })
    }
}

// Iroh reads the active network's DNS servers and device interfaces via JNI.
// An Activity can be recreated. Retain exactly one process-lifetime Application
// reference, never a borrowed Activity or a thread-local JNIEnv.
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_localsend_localsend_1app_MainActivity_installRemoteContext(
    env: jni::JNIEnv<'_>,
    _activity: jni::objects::JObject<'_>,
    application: jni::objects::JObject<'_>,
) -> jni::sys::jboolean {
    use jni::sys::{JNI_FALSE, JNI_TRUE};
    if APP.get().is_some() {
        return JNI_TRUE;
    }
    // A failed first call must be retryable after Activity recreation. JNI
    // can also return a null global reference without a Rust error.
    if application.is_null() {
        return JNI_FALSE;
    }
    let Ok(vm) = env.get_java_vm() else {
        return JNI_FALSE;
    };
    let Ok(reference) = env.new_global_ref(application) else {
        return JNI_FALSE;
    };
    if reference.as_obj().is_null() {
        return JNI_FALSE;
    }
    APP.get_or_init(|| {
        // SAFETY: OnceLock serializes initialization. Both handles outlive all
        // endpoints, including the worker threads attached by Iroh.
        unsafe {
            ndk_context::initialize_android_context(
                vm.get_java_vm_pointer().cast(),
                reference.as_obj().as_raw().cast(),
            );
        }
        reference
    });
    JNI_TRUE
}

#[cfg(all(test, not(target_os = "android")))]
mod tests {
    use super::*;
    use std::{net::TcpListener, time::Duration};
    use tokio::time::timeout;

    #[tokio::test]
    async fn lifecycle_serializes_settings_and_drains_pending_commands() -> Result<()> {
        // Hold a loopback port open without completing TLS. An invite must
        // stay pending while status and stop still get immediate service.
        let stalled = TcpListener::bind("127.0.0.1:0")?;
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir(&dir)?;
        let start = json!({
            "op":"start", "name":" Receiver ", "home":dir.join("profile"),
            "inbox":dir.join("inbox"), "relay":format!("https://{}/", stalled.local_addr()?),
            "relay_only":true,
        });
        let status = command(start.clone()).await?;
        assert_eq!(status["name"], "Receiver");
        assert_eq!(command(start.clone()).await?["id"], status["id"]);
        for (key, value) in [
            ("name", json!("Other")),
            ("home", json!(dir.join("other"))),
            ("inbox", json!(dir.join("changed"))),
            ("relay", json!("off")),
            ("relay_only", json!(false)),
        ] {
            let mut changed = start.clone();
            changed[key] = value;
            assert!(command(changed).await.is_err(), "ignored change to {key}");
        }

        let invite = tokio::spawn(command(json!({"op":"invite", "auto_accept":true})));
        timeout(Duration::from_secs(2), async {
            while NODE
                .lock()
                .await
                .as_ref()
                .unwrap()
                .shutdown
                .receiver_count()
                == 0
            {
                tokio::task::yield_now().await;
            }
        })
        .await?;
        let current = timeout(Duration::from_secs(1), command(json!({"op":"status"}))).await??;
        assert_eq!(current["id"], status["id"]);
        assert_eq!(current["inbox"], start["inbox"]);
        timeout(Duration::from_secs(3), command(json!({"op":"stop"}))).await??;

        let mut restart = start;
        restart["relay"] = json!("off");
        restart["relay_only"] = json!(false);
        restart["inbox"] = json!(dir.join("changed"));
        // Restart before joining the old request. No profile lock can be left
        // behind, even when the original isolate has not collected its result.
        let fresh = command(restart.clone()).await?;
        assert_eq!(fresh["id"], status["id"]);
        assert_eq!(fresh["inbox"], restart["inbox"]);
        assert!(invite.await?.is_err());
        assert_eq!(fresh["inviting"], false);
        command(json!({"op":"network_change"})).await?;
        assert_eq!(command(json!({"op":"status"})).await?["id"], fresh["id"]);
        command(json!({"op":"stop"})).await?;
        assert!(command(json!({"op":"network_change"})).await.is_err());
        command(json!({"op":"stop"})).await?;
        assert_eq!(command(json!({"op":"status"})).await?["running"], false);
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn malformed_native_calls_return_owned_json_errors() {
        for input in [std::ptr::null(), c"invalid".as_ptr(), c"[]".as_ptr()] {
            // SAFETY: input is null or a static C string. Copy and release
            // the response exactly as a Dart caller would.
            let data = unsafe {
                let output = remotesend_command_v1(input);
                let data = CStr::from_ptr(output).to_bytes().to_owned();
                remotesend_free_v1(output);
                data
            };
            let value: Value = serde_json::from_slice(&data).unwrap();
            assert_eq!(value["ok"], false);
            assert!(value["error"].is_string());
        }
    }
}
