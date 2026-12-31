//! Arti transport: every node is an onion service, every connection is a Tor stream.
//!
//! We use Arti directly as a library (no `tor.exe`, no SOCKS proxy). Peer streams
//! are normal bidirectional `DataStream`s, bridged to Tokio via `tokio-util`.

use std::fs;
use std::path::Path;
use std::str::FromStr;
use std::sync::Arc;

use anyhow::{Context, Result};
use arti_client::{DataStream, TorClient, config::TorClientConfigBuilder};
use futures::StreamExt;
use safelog::DisplayRedacted;
use tokio::sync::mpsc;
use tor_cell::relaycell::msg::Connected;
use tor_hscrypto::pk::HsId;
use tor_hsservice::{OnionServiceConfig, RunningOnionService, handle_rend_requests};
use tor_persist::hsnickname::HsNickname;
use tor_rtcompat::PreferredRuntime;

/// Arti refuses state directories that are readable by group or others.
fn private_dir(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))
            .with_context(|| format!("securing {}", path.display()))?;
    }
    Ok(())
}

pub struct ArtiNetwork {
    client: Arc<TorClient<PreferredRuntime>>,
    /// Holding the service keeps the onion descriptor published.
    _service: Arc<RunningOnionService>,
    pub onion: String,
    pub port: u16,
    inbound: Option<mpsc::Receiver<DataStream>>,
}

impl ArtiNetwork {
    /// Start an embedded Tor client and publish a v3 onion service.
    pub async fn launch(data_dir: &Path, nickname: &str, port: u16) -> Result<Self> {
        // Arti constructs its rustls runtime with the process-wide provider and
        // panics if none is installed. ring is already in the tree and cross
        // compiles to Android; an existing provider (e.g. from ureq) wins.
        // Newer rustls deprecates the ring provider over missing post-quantum
        // algorithms; we keep it deliberately for portable NDK builds (Tor's
        // own relay cryptography is independent of this TLS provider).
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();

        let state_dir = data_dir.join("arti-state");
        let cache_dir = data_dir.join("arti-cache");
        fs::create_dir_all(&state_dir)?;
        fs::create_dir_all(&cache_dir)?;
        private_dir(&state_dir)?;
        private_dir(&cache_dir)?;
        let config = TorClientConfigBuilder::from_directories(state_dir, cache_dir)
            .build()
            .context("invalid Arti configuration")?;

        // Bootstrapping is on-demand: the first connect (or descriptor publish)
        // starts it. create_unbootstrapped_async must run inside a Tokio runtime.
        let client = TorClient::builder()
            .config(config)
            .create_unbootstrapped_async()
            .await?;

        let hs_nickname =
            HsNickname::from_str(nickname).context("invalid onion service nickname")?;
        let service_config = OnionServiceConfig::builder()
            .nickname(hs_nickname)
            .enabled(true)
            .build()?;
        let (service, rend_requests) = client
            .launch_onion_service(service_config)?
            .context("onion service is disabled in the Arti configuration")?;

        let onion = service
            .onion_address()
            .context("onion service did not generate an identity key")?
            .display_unredacted()
            .to_string();
        HsId::from_str(&onion).context("Arti returned an invalid v3 onion address")?;

        let (sender, receiver) = mpsc::channel::<DataStream>(128);
        tokio::spawn(async move {
            let mut stream_requests = Box::pin(handle_rend_requests(rend_requests));
            while let Some(request) = stream_requests.next().await {
                match request.accept(Connected::new_empty()).await {
                    Ok(stream) => {
                        if sender.send(stream).await.is_err() {
                            break;
                        }
                    }
                    Err(error) => tracing::warn!("rejecting onion stream: {error}"),
                }
            }
        });

        Ok(Self {
            client,
            _service: service,
            onion,
            port,
            inbound: Some(receiver),
        })
    }

    /// Take the inbound stream receiver once, so accepting never blocks connects.
    pub fn take_inbound(&mut self) -> Option<mpsc::Receiver<DataStream>> {
        self.inbound.take()
    }

    pub async fn connect(&self, endpoint: &str) -> Result<DataStream> {
        let stream = self.client.connect(endpoint.to_string()).await?;
        Ok(stream)
    }

    pub async fn next_inbound(&mut self) -> Option<DataStream> {
        match self.inbound.as_mut() {
            Some(receiver) => receiver.recv().await,
            None => None,
        }
    }
}
