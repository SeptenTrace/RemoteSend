//! Narrow, versioned boundary for the optional Internet engine. The app calls
//! it from worker isolates; no stream data or identity secret crosses this ABI.
use anyhow::{Context, Result, bail, ensure};
use remotesend::{Config, Node};
use serde_json::{Value, json};
use std::{
    ffi::{CStr, CString, c_char},
    sync::{Arc, LazyLock},
};
use tokio::{runtime::Runtime, sync::Mutex};

static RUNTIME: LazyLock<Runtime> = LazyLock::new(|| {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(3)
        .enable_all()
        .build()
        .expect("RemoteSend runtime")
});
static NODE: Mutex<Option<Arc<Node>>> = Mutex::const_new(None);

async fn command(v: Value) -> Result<Value> {
    let text = |key: &str| v[key].as_str().with_context(|| format!("missing {key}"));
    let op = text("op")?;
    let mut slot = NODE.lock().await;
    if op == "start" {
        let config: Config = serde_json::from_value(v)?;
        if let Some(node) = &*slot {
            ensure!(node.config.home == config.home, "another profile is active");
            return Ok(node.status());
        }
        let node = Node::start(config, true).await?;
        let result = node.status();
        *slot = Some(node);
        return Ok(result);
    }
    if op == "stop" {
        if let Some(node) = slot.take() {
            node.close().await;
        }
        return Ok(json!({}));
    }
    if op == "status" && slot.is_none() {
        return Ok(json!({"running":false}));
    }
    let node = slot.clone().context("RemoteSend is stopped")?;
    drop(slot);
    let auto = v["auto_accept"].as_bool().unwrap_or(false);
    match op {
        "status" => Ok(node.status()),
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
    use jni::objects::GlobalRef;
    static APP: std::sync::OnceLock<Option<GlobalRef>> = std::sync::OnceLock::new();
    APP.get_or_init(|| {
        let vm = env.get_java_vm().ok()?;
        let reference = env.new_global_ref(application).ok()?;
        // SAFETY: OnceLock serializes initialization. Both handles outlive all
        // endpoints, including the worker threads attached by Iroh.
        unsafe {
            ndk_context::initialize_android_context(
                vm.get_java_vm_pointer().cast(),
                reference.as_obj().as_raw().cast(),
            );
        }
        Some(reference)
    })
    .is_some() as jni::sys::jboolean
}
