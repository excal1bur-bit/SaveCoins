//! JNI entrypoints for the embedded `svc-node` inside the Android APK.
//!
//! `SvcNodeService` calls `start` with the app's private files directory and
//! the RPC bearer token. The native node publishes a v3 Arti onion service,
//! bootstraps from `node.savecoin.eu:9411`, registers its signed onion peer
//! record with the bootstrap peer, and syncs peer lists and blocks over Tor.
//! Its loopback JSON RPC is served on `127.0.0.1:9500` for the wallet UI.

use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use jni::JNIEnv;
use jni::objects::{JClass, JString};
use jni::sys::jstring;
use tokio::runtime::{Builder, Runtime};
use tokio::sync::oneshot;

use crate::node::rpc::resolve_rpc_token;
use crate::node::service::{self, NodeConfig};

pub const ANDROID_RPC: &str = "127.0.0.1:9500";
pub const ANDROID_BOOTSTRAP: &str = "node.savecoin.eu:9411";

static NODE_RUNTIME: Mutex<Option<Runtime>> = Mutex::new(None);
static NODE_SHUTDOWN: Mutex<Option<oneshot::Sender<()>>> = Mutex::new(None);

fn java_string(env: &mut JNIEnv, value: &str) -> jstring {
    env.new_string(value)
        .map(|string| string.into_raw())
        .unwrap_or(std::ptr::null_mut())
}

fn read_string(env: &mut JNIEnv, value: JString) -> Result<String, String> {
    env.get_string(&value)
        .map(|string| string.into())
        .map_err(|error| error.to_string())
}

/// Start the embedded node if it is not already running. Returns a JSON string
/// so Java can display start errors without a crash.
#[unsafe(no_mangle)]
pub extern "system" fn Java_eu_savecoin_wallet_SvcNative_start(
    mut env: JNIEnv,
    _class: JClass,
    data_dir: JString,
    rpc_token: JString,
) -> jstring {
    let result = (|| -> Result<(), String> {
        let _ = tracing_subscriber::fmt()
            .with_env_filter(
                tracing_subscriber::EnvFilter::try_from_default_env()
                    .unwrap_or_else(|_| "savecoins=info".into()),
            )
            .try_init();
        {
            let runtime = NODE_RUNTIME.lock().map_err(|error| error.to_string())?;
            if runtime.is_some() {
                return Ok(());
            }
        }
        let dir = PathBuf::from(read_string(&mut env, data_dir)?);
        let explicit_token = read_string(&mut env, rpc_token)?;
        let token = match explicit_token.as_str() {
            "" => resolve_rpc_token(&dir, None).map_err(|error| error.to_string())?,
            _ => explicit_token.clone(),
        };
        let config = NodeConfig {
            data_dir: dir,
            rpc: ANDROID_RPC.into(),
            onion_port: 80,
            rpc_token: Some(token),
            clearnet: None,
            clearnet_bind: None,
            clearnet_port: service::DEFAULT_CLEARNET_PORT,
            no_clearnet: true,
            nickname: "savecoins-android".into(),
            bootstrap: vec![ANDROID_BOOTSTRAP.into()],
            no_default_seeds: false,
            max_peers: 12,
            miner_address: None,
            no_tor: false,
            public_api: false,
        };
        let runtime = Builder::new_multi_thread()
            .enable_all()
            .build()
            .map_err(|error| error.to_string())?;
        let (shutdown, signal) = oneshot::channel();
        runtime.spawn(async move {
            if let Err(error) = service::run_with_shutdown(config, async {
                let _ = signal.await;
            })
            .await
            {
                tracing::error!("embedded node stopped: {error:#}");
            }
        });
        *NODE_SHUTDOWN.lock().map_err(|error| error.to_string())? = Some(shutdown);
        *NODE_RUNTIME.lock().map_err(|error| error.to_string())? = Some(runtime);
        Ok(())
    })();
    let response = match result {
        Ok(()) => r#"{"ok":true}"#.to_string(),
        Err(error) => format!("{{\"ok\":false,\"error\":{:?}}}", error),
    };
    java_string(&mut env, &response)
}

/// Stop the embedded node and release its listening sockets.
#[unsafe(no_mangle)]
pub extern "system" fn Java_eu_savecoin_wallet_SvcNative_stop(_env: JNIEnv, _class: JClass) {
    if let Ok(mut shutdown) = NODE_SHUTDOWN.lock()
        && let Some(shutdown) = shutdown.take()
    {
        let _ = shutdown.send(());
    }
    if let Ok(mut runtime) = NODE_RUNTIME.lock()
        && let Some(runtime) = runtime.take()
    {
        runtime.shutdown_timeout(Duration::from_secs(5));
    }
}
