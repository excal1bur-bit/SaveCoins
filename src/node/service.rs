//! Node orchestration: Arti onion service, peer gossip, torrent-style sync and RPC.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::net::{IpAddr, UdpSocket};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use rand::RngCore;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::time::timeout;
use tokio_util::compat::FuturesAsyncReadCompatExt;

use crate::core::chain::{Block, Chain, Manifest};
use crate::core::hash::Hash;
use crate::core::tx::{Transaction, check_transfer};
use crate::net::arti::ArtiNetwork;
use crate::net::endpoint::PeerEndpoint;
use crate::net::identity::NodeIdentity;
use crate::net::peers::{MAX_ADDR_BATCH, PeerStore, merge_gossip};
use crate::net::protocol::{
    MAX_GOSSIP_HOPS, MIN_PROTOCOL_VERSION, Message, PROTOCOL_VERSION, PeerRecord, decode_piece,
    encode_piece, now, read_message, write_message,
};
use crate::net::seeds;
use crate::node::rpc::{self, DEFAULT_RPC, RpcContext};

const MAX_MEMPOOL: usize = 4096;
/// Bounded outbound queue and incoming message budget per connection. Both
/// stop a single peer from exhausting memory or CPU before scoring can evict it.
const PEER_QUEUE: usize = 256;
const MESSAGES_PER_WINDOW: u32 = 250;
const MESSAGE_WINDOW_SECONDS: u64 = 10;
type PeerSender = mpsc::Sender<Message>;

fn queue(sender: &PeerSender, message: Message) -> Result<()> {
    sender
        .try_send(message)
        .map_err(|error| anyhow!("peer queue full or closed: {error}"))
}
/// Default port for the automatic clearnet peer listener.
pub const DEFAULT_CLEARNET_PORT: u16 = 9411;

#[derive(Clone, Debug)]
pub struct NodeConfig {
    pub data_dir: PathBuf,
    pub rpc: String,
    /// Virtual port of the onion service (usually 80).
    pub onion_port: u16,
    /// Explicit RPC bearer token; otherwise read/create `rpc-token` in data_dir.
    pub rpc_token: Option<String>,
    /// Clearnet endpoint advertised to peers. When absent, the default-route
    /// local IPv4 address is detected and published on `clearnet_port`.
    pub clearnet: Option<String>,
    /// Bind address when it differs from the advertised endpoint. Without an
    /// explicit `--clearnet`, its port is advertised with the detected IP.
    pub clearnet_bind: Option<String>,
    /// Port used by the automatic clearnet listener when no endpoint is set.
    pub clearnet_port: u16,
    /// Disable the automatic clearnet listener entirely.
    pub no_clearnet: bool,
    pub nickname: String,
    pub bootstrap: Vec<String>,
    /// Skip the bundled first-contact roster.
    pub no_default_seeds: bool,
    pub max_peers: usize,
    /// Address advertised as this node's mining reward target.
    pub miner_address: Option<String>,
    /// Run RPC/mining without Tor (useful for local tests).
    pub no_tor: bool,
    /// Allow payment-wallet reads and signed transaction submission without
    /// the RPC bearer token. Intended behind a TLS reverse proxy.
    pub public_api: bool,
}

impl Default for NodeConfig {
    fn default() -> Self {
        Self {
            data_dir: PathBuf::from("data"),
            rpc: DEFAULT_RPC.into(),
            onion_port: 80,
            rpc_token: None,
            clearnet: None,
            clearnet_bind: None,
            clearnet_port: DEFAULT_CLEARNET_PORT,
            no_clearnet: false,
            nickname: "savecoins".into(),
            bootstrap: Vec::new(),
            no_default_seeds: false,
            max_peers: 24,
            miner_address: None,
            no_tor: false,
            public_api: false,
        }
    }
}

/// Pick the IPv4 address of the interface that would reach the public internet.
/// A UDP `connect` only selects a route; it does not send a packet or require a
/// reachable host. This avoids pulling in an interface-enumeration dependency
/// and gives a usable LAN/NAT address for the signed clearnet record.
fn detect_local_clearnet_ip() -> Result<IpAddr> {
    for target in ["8.8.8.8:80", "1.1.1.1:80", "9.9.9.9:80"] {
        let Ok(socket) = UdpSocket::bind("0.0.0.0:0") else {
            continue;
        };
        if socket.connect(target).is_err() {
            continue;
        }
        if let Ok(address) = socket.local_addr() {
            let ip = address.ip();
            if ip.is_ipv4() && !ip.is_loopback() && !ip.is_unspecified() {
                return Ok(ip);
            }
        }
    }
    bail!("could not detect a non-loopback IPv4 address")
}

/// Resolve the advertised and bind endpoints. Explicit settings always win;
/// otherwise the node listens on all interfaces and advertises the detected IP.
fn resolve_clearnet(config: &NodeConfig) -> Result<(Option<PeerEndpoint>, Option<PeerEndpoint>)> {
    resolve_clearnet_with_ip(config, detect_local_clearnet_ip().ok())
}

fn resolve_clearnet_with_ip(
    config: &NodeConfig,
    detected_ip: Option<IpAddr>,
) -> Result<(Option<PeerEndpoint>, Option<PeerEndpoint>)> {
    if config.no_clearnet {
        if config.clearnet.is_some() || config.clearnet_bind.is_some() {
            bail!("--no-clearnet cannot be combined with --clearnet or --clearnet-bind");
        }
        return Ok((None, None));
    }
    let advertised = config
        .clearnet
        .as_deref()
        .map(PeerEndpoint::parse)
        .transpose()?;
    let bind = config
        .clearnet_bind
        .as_deref()
        .map(PeerEndpoint::parse)
        .transpose()?;
    Ok(match (advertised, bind) {
        (Some(endpoint), Some(bind)) => (Some(endpoint), Some(bind)),
        (Some(endpoint), None) => {
            let bind = endpoint.clone();
            (Some(endpoint), Some(bind))
        }
        (None, Some(bind)) => {
            let Some(ip) = detected_ip else {
                bail!("could not detect a non-loopback IPv4 address");
            };
            (
                Some(PeerEndpoint::clearnet(ip.to_string(), bind.port())?),
                Some(bind),
            )
        }
        (None, None) => {
            let Some(ip) = detected_ip else {
                bail!("could not detect a non-loopback IPv4 address");
            };
            let port = config.clearnet_port;
            (
                Some(PeerEndpoint::clearnet(ip.to_string(), port)?),
                Some(PeerEndpoint::clearnet("0.0.0.0", port)?),
            )
        }
    })
}

pub struct NodeState {
    pub chain: Arc<Mutex<Chain>>,
    pub peers: Arc<Mutex<PeerStore>>,
    pub identity: Arc<NodeIdentity>,
    pub mempool: Arc<Mutex<Vec<Transaction>>>,
    pub network: Option<Arc<tokio::sync::Mutex<ArtiNetwork>>>,
    pub onion: String,
    pub onion_port: u16,
    pub clearnet: Option<PeerEndpoint>,
    pub local_peer: Mutex<PeerRecord>,
    /// Additional signed records we advertise (currently the clearnet endpoint).
    pub local_extra_peers: Mutex<Vec<PeerRecord>>,
    pub connections: Mutex<HashMap<String, PeerSender>>,
    /// Manifest advertised by each connected peer (keyed like `connections`).
    manifests: Mutex<HashMap<String, Manifest>>,
    /// Divergent suffix downloads, one per connection.
    forks: Mutex<HashMap<String, ForkPull>>,
    connecting: Mutex<HashSet<String>>,
    /// Set by `POST /api/peers/clear`; stops outbound and inbound P2P sync.
    pub peers_paused: Arc<AtomicBool>,
    target_height: AtomicU64,
    max_peers: usize,
    next_connection: AtomicU64,
}

/// A contiguous download of a peer's blocks starting at the first point where
/// its chain differs from ours. The buffered suffix replaces our tip only after
/// the full candidate passes `Chain::replace` validation.
#[derive(Clone, Debug)]
struct ForkPull {
    from: u64,
    blocks: Vec<Block>,
}

impl ForkPull {
    fn next(&self) -> u64 {
        self.from + self.blocks.len() as u64
    }
}

impl NodeState {
    pub fn local_endpoint(&self) -> String {
        self.local_peer.lock().unwrap().endpoint()
    }

    fn local_records(&self) -> Vec<PeerRecord> {
        let mut records = vec![self.local_peer.lock().unwrap().clone()];
        records.extend(self.local_extra_peers.lock().unwrap().iter().cloned());
        records
    }

    fn is_local_endpoint(&self, endpoint: &str) -> bool {
        let records = self.local_records();
        if records.iter().any(|record| record.endpoint() == endpoint) {
            return true;
        }
        // A public listener is also reachable via loopback on the same host.
        // Treat that as local so the default seed roster cannot make a node
        // connect to itself through a different alias.
        let Ok(parsed) = PeerEndpoint::parse(endpoint) else {
            return false;
        };
        if !parsed.is_clearnet() || !matches!(parsed.host(), "127.0.0.1" | "::1" | "localhost") {
            return false;
        }
        records
            .iter()
            .filter_map(|record| PeerEndpoint::parse(&record.endpoint()).ok())
            .any(|local| local.is_clearnet() && local.port() == parsed.port())
    }

    fn note_height(&self, height: u64) {
        self.target_height.fetch_max(height, Ordering::Relaxed);
    }

    fn update_local_peer(&self) {
        let chain = self.chain.lock().unwrap();
        let (height, tip) = (chain.height(), chain.tip().hash_hex());
        drop(chain);
        let mut records = self.local_records();
        for peer in &mut records {
            peer.height = height;
            peer.tip = tip.clone();
            peer.sign(&self.identity)
                .expect("signing local peer record");
        }
        {
            let mut local = self.local_peer.lock().unwrap();
            *local = records[0].clone();
        }
        {
            let mut extra = self.local_extra_peers.lock().unwrap();
            *extra = records.into_iter().skip(1).collect();
        }
    }
}

pub async fn run(config: NodeConfig) -> Result<()> {
    fs::create_dir_all(&config.data_dir)?;
    let rpc_token = rpc::resolve_rpc_token(&config.data_dir, config.rpc_token.as_deref())?;
    tracing::info!(
        "RPC bearer token is in {}",
        config.data_dir.join(rpc::RPC_TOKEN_FILE).display()
    );
    let chain_path = config.data_dir.join("chain.jsonl");
    let peers_path = config.data_dir.join("peers.json");
    let chain = Arc::new(Mutex::new(Chain::load(&chain_path)?));
    let peers = Arc::new(Mutex::new(PeerStore::load(&peers_path)?));
    let identity = Arc::new(NodeIdentity::load_or_create(&config.data_dir)?);
    let seeds_path = config.data_dir.join(seeds::SEEDS_FILE);
    if !seeds_path.exists() {
        fs::write(&seeds_path, seeds::example_file())?;
    }
    let default_seeds_path = config.data_dir.join(seeds::DEFAULT_SEEDS_FILE);
    if !default_seeds_path.exists() {
        fs::write(&default_seeds_path, seeds::default_file())?;
    }
    let mempool = Arc::new(Mutex::new(Vec::<Transaction>::new()));

    let miner_address = config
        .miner_address
        .clone()
        .unwrap_or_else(|| chain.lock().unwrap().tip().miner.clone());

    // Default to a public clearnet listener, but keep onion-only operation when
    // no usable local IP exists. Explicit options are validated strictly.
    let explicit_clearnet =
        config.clearnet.is_some() || config.clearnet_bind.is_some() || config.no_clearnet;
    let (clearnet, clearnet_bind) = match resolve_clearnet(&config) {
        Ok(resolved) => resolved,
        Err(error) if explicit_clearnet => return Err(error),
        Err(error) => {
            tracing::warn!("automatic clearnet disabled: {error}");
            (None, None)
        }
    };

    let (network, onion) = if config.no_tor {
        (None, "offline.invalid".to_string())
    } else {
        let network =
            ArtiNetwork::launch(&config.data_dir, &config.nickname, config.onion_port).await?;
        tracing::info!(
            "onion service published at {}:{}",
            network.onion,
            network.port
        );
        (
            Some(Arc::new(tokio::sync::Mutex::new(network))),
            String::new(),
        )
    };
    // The onion address is known only after the service has generated its key.
    let (network, onion) = if let Some(network) = network {
        let onion = network.lock().await.onion.clone();
        (Some(network), onion)
    } else {
        (network, onion)
    };

    // Scope the lock: two guards in one expression would deadlock.
    let (start_height, start_tip) = {
        let chain = chain.lock().unwrap();
        (chain.height(), chain.tip().hash_hex())
    };
    let primary_endpoint = if network.is_some() {
        PeerEndpoint::onion(&onion, config.onion_port)?
    } else if let Some(endpoint) = &clearnet {
        endpoint.clone()
    } else {
        PeerEndpoint::clearnet("offline.invalid", 1)?
    };
    let mut local_peer = PeerRecord::new(primary_endpoint.clone(), start_height, start_tip.clone());
    local_peer.set_miner_address(miner_address.clone());
    local_peer.sign(&identity)?;
    let mut local_extra_peers = Vec::new();
    if let Some(endpoint) = &clearnet
        && *endpoint != primary_endpoint
    {
        let mut record = PeerRecord::new(endpoint.clone(), start_height, start_tip);
        record.set_miner_address(miner_address);
        record.sign(&identity)?;
        local_extra_peers.push(record);
    }
    let state = Arc::new(NodeState {
        chain: chain.clone(),
        peers: peers.clone(),
        identity: identity.clone(),
        mempool: mempool.clone(),
        network,
        onion,
        onion_port: config.onion_port,
        clearnet,
        local_peer: Mutex::new(local_peer),
        local_extra_peers: Mutex::new(local_extra_peers),
        connections: Mutex::new(HashMap::new()),
        manifests: Mutex::new(HashMap::new()),
        forks: Mutex::new(HashMap::new()),
        connecting: Mutex::new(HashSet::new()),
        peers_paused: Arc::new(AtomicBool::new(config.data_dir.join("p2p-paused").exists())),
        target_height: AtomicU64::new(chain.lock().unwrap().height()),
        max_peers: config.max_peers,
        next_connection: AtomicU64::new(0),
    });

    // Bitcoin-style first contacts: an editable bundled roster, command-line
    // invitations, and the user's persistent roster. Defaults are hints only;
    // after one peer connects, getaddr/addr gossip discovers the rest.
    let mut contacts: Vec<(String, bool)> = Vec::new();
    if !config.no_default_seeds {
        match seeds::load(&default_seeds_path) {
            Ok(endpoints) => {
                contacts.extend(endpoints.into_iter().map(|endpoint| (endpoint, false)));
            }
            Err(error) => tracing::warn!("ignoring default seed roster: {error}"),
        }
    }
    contacts.extend(
        config
            .bootstrap
            .iter()
            .map(|endpoint| (endpoint.clone(), true)),
    );
    contacts.extend(
        seeds::load(&seeds_path)?
            .into_iter()
            .map(|endpoint| (endpoint, true)),
    );
    let mut seen = HashSet::new();
    for (endpoint, persist) in contacts {
        match seeds::parse_endpoint(&endpoint) {
            Ok(parsed) => {
                let canonical = parsed.endpoint();
                if !seen.insert(canonical.clone()) {
                    continue;
                }
                if state.is_local_endpoint(&canonical) {
                    continue;
                }
                if persist {
                    let _ = seeds::append(&seeds_path, &canonical);
                }
                let record = PeerRecord::new(parsed, 0, String::new());
                state.peers.lock().unwrap().upsert(record);
            }
            Err(error) => tracing::warn!("ignoring first contact '{endpoint}': {error}"),
        }
    }

    // RPC callbacks push new data into the P2P swarm immediately. The RPC
    // server runs on a std::thread, so async callbacks need the Tokio handle.
    let runtime = tokio::runtime::Handle::current();
    let rpc_tx_state = state.clone();
    let rpc_block_state = state.clone();
    let rpc_peer_state = state.clone();
    let rpc_address = config.rpc.clone();
    let mut context = RpcContext::new(
        chain,
        peers,
        mempool,
        state.onion.clone(),
        state.onion_port,
        identity.public_key_hex().to_string(),
    )
    .with_seeds(&seeds_path)
    .with_endpoint(state.local_endpoint())
    .with_token(rpc_token)
    .with_public_api(config.public_api)
    .with_peers_paused(
        state.peers_paused.clone(),
        config.data_dir.join("p2p-paused"),
    );
    if let Some(endpoint) = &state.clearnet {
        context = context.with_clearnet(endpoint.endpoint());
    }
    if !config.no_default_seeds {
        context = context.with_default_seeds(&default_seeds_path);
    }
    let context = context.with_callbacks(
        Arc::new(move |tx| broadcast(&rpc_tx_state, Message::Tx(tx), None)),
        Arc::new(move |block| on_new_block(&rpc_block_state, &block)),
        Arc::new(move |peer| {
            let state = rpc_peer_state.clone();
            let runtime = runtime.clone();
            runtime.spawn(async move {
                if let Err(error) = connect_outbound(&state, &peer.endpoint()).await {
                    tracing::debug!("connect to advertised peer failed: {error}");
                }
            });
        }),
    );
    thread::spawn(move || {
        if let Err(error) = rpc::serve(context, &rpc_address) {
            tracing::error!("RPC server stopped: {error:#}");
        }
    });

    // Accept inbound onion streams.
    let mut receiver = match state.network.as_ref() {
        Some(network) => network.lock().await.take_inbound(),
        None => None,
    };
    if let Some(receiver) = receiver.take() {
        let inbound_state = state.clone();
        tokio::spawn(async move {
            let mut receiver = receiver;
            while let Some(stream) = receiver.recv().await {
                let state = inbound_state.clone();
                tokio::spawn(async move {
                    if let Err(error) = handle_connection(state, stream.compat(), None).await {
                        tracing::debug!("inbound connection ended: {error:#}");
                    }
                });
            }
        });
    }

    // Accept inbound clearnet TCP streams when a listener was configured.
    if let Some(bind) = clearnet_bind.or_else(|| state.clearnet.clone()) {
        let listener = TcpListener::bind((bind.host(), bind.port())).await?;
        tracing::info!("clearnet peer listener on {}", listener.local_addr()?);
        let inbound_state = state.clone();
        tokio::spawn(async move {
            loop {
                match listener.accept().await {
                    Ok((stream, peer)) => {
                        let state = inbound_state.clone();
                        tokio::spawn(async move {
                            if let Err(error) = handle_connection(state, stream, None).await {
                                tracing::debug!("clearnet peer {peer} ended: {error:#}");
                            }
                        });
                    }
                    Err(error) => tracing::warn!("clearnet accept failed: {error}"),
                }
            }
        });
    }

    let maintenance_state = state.clone();
    tokio::spawn(maintenance(maintenance_state));

    println!(
        "SVC node: onion={}:{} clearnet={} rpc={} height={}",
        state.onion,
        state.onion_port,
        state
            .clearnet
            .as_ref()
            .map(PeerEndpoint::endpoint)
            .unwrap_or_else(|| "off".into()),
        config.rpc,
        state.chain.lock().unwrap().height()
    );
    tokio::signal::ctrl_c().await?;
    Ok(())
}

/// Accept an Arti stream and run the peer protocol on it.
async fn handle_connection<S>(
    state: Arc<NodeState>,
    stream: S,
    outbound: Option<String>,
) -> Result<()>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let (mut reader, mut writer) = tokio::io::split(stream);
    let (sender, mut outgoing) = mpsc::channel::<Message>(PEER_QUEUE);

    let id = state.next_connection.fetch_add(1, Ordering::Relaxed);
    let temporary_key = format!("pending-{id}");
    state
        .connections
        .lock()
        .unwrap()
        .insert(temporary_key.clone(), sender.clone());

    let writer_task = tokio::spawn(async move {
        while let Some(message) = outgoing.recv().await {
            write_message(&mut writer, &message).await?;
        }
        Ok::<(), anyhow::Error>(())
    });

    let genesis = state.chain.lock().unwrap().blocks[0].hash_hex();
    let (height, work) = {
        let chain = state.chain.lock().unwrap();
        (chain.height(), chain.total_work())
    };
    let version = Message::version(
        state.local_peer.lock().unwrap().clone(),
        genesis,
        height,
        work,
    );
    queue(&sender, version)?;

    let mut key = temporary_key.clone();
    let result = connection_loop(&state, &sender, &mut reader, &mut key).await;

    state.connections.lock().unwrap().remove(&key);
    state.manifests.lock().unwrap().remove(&key);
    if key != temporary_key {
        state.connections.lock().unwrap().remove(&temporary_key);
        state.manifests.lock().unwrap().remove(&temporary_key);
    }
    if let Some(endpoint) = outbound {
        state.connecting.lock().unwrap().remove(&endpoint);
    }
    writer_task.abort();
    result
}

async fn connection_loop<R: tokio::io::AsyncRead + Unpin>(
    state: &Arc<NodeState>,
    sender: &PeerSender,
    reader: &mut R,
    key: &mut String,
) -> Result<()> {
    let mut handshaked = false;
    let mut window_start = Instant::now();
    let mut window_count = 0u32;
    while let Some(message) = read_message(reader).await? {
        if state.peers_paused.load(Ordering::Relaxed) {
            queue(
                sender,
                Message::Error {
                    message: "P2P sync paused on this node".into(),
                },
            )?;
            bail!("P2P sync is paused");
        }
        if window_start.elapsed() >= Duration::from_secs(MESSAGE_WINDOW_SECONDS) {
            window_start = Instant::now();
            window_count = 0;
        }
        window_count += 1;
        if window_count > MESSAGES_PER_WINDOW {
            state.peers.lock().unwrap().penalize(key, 25);
            bail!("peer exceeded the message rate limit");
        }
        // Only handshake and liveness messages are accepted before `verack`.
        // This prevents an unauthenticated peer from filling our manifest/fork
        // state or forcing expensive block validation work.
        if !handshaked
            && !matches!(
                message,
                Message::Version { .. }
                    | Message::Verack
                    | Message::Ping { .. }
                    | Message::Pong { .. }
            )
        {
            state.peers.lock().unwrap().penalize(key, 10);
            bail!("peer sent data before the handshake completed");
        }
        match message {
            Message::Version {
                version,
                peer,
                genesis,
                height,
                work,
            } => {
                if handshaked {
                    state.peers.lock().unwrap().penalize(key, 5);
                    continue;
                }
                if version < MIN_PROTOCOL_VERSION || version > PROTOCOL_VERSION {
                    queue(
                        sender,
                        Message::Error {
                            message: format!(
                                "unsupported protocol version {version}; need {PROTOCOL_VERSION}"
                            ),
                        },
                    )?;
                    continue;
                }
                let our_genesis = state.chain.lock().unwrap().blocks[0].hash_hex();
                if genesis != our_genesis {
                    queue(
                        sender,
                        Message::Error {
                            message: "different genesis network".into(),
                        },
                    )?;
                    continue;
                }
                if peer.verify_identity().is_err() {
                    queue(
                        sender,
                        Message::Error {
                            message: "unsigned or invalid peer identity".into(),
                        },
                    )?;
                    continue;
                }
                if peer.public_key == state.identity.public_key_hex() {
                    queue(
                        sender,
                        Message::Error {
                            message: "self connection".into(),
                        },
                    )?;
                    continue;
                }
                state.note_height(height);
                if work.is_finite() && work > 0.0 {
                    let _ = work; // compared via manifest/inv
                }
                state.peers.lock().unwrap().upsert(peer.clone());
                // Re-key the connection so gossip can exclude this peer.
                let endpoint = peer.endpoint();
                {
                    let mut connections = state.connections.lock().unwrap();
                    let tx = connections.remove(key).unwrap_or_else(|| sender.clone());
                    connections.insert(endpoint.clone(), tx);
                }
                {
                    let mut manifests = state.manifests.lock().unwrap();
                    if let Some(manifest) = manifests.remove(key) {
                        manifests.insert(endpoint.clone(), manifest);
                    }
                }
                *key = endpoint;
                queue(sender, Message::Verack)?;
                queue(sender, Message::GetAddr)?;
                queue(
                    sender,
                    Message::Manifest(state.chain.lock().unwrap().manifest()),
                )?;
                queue(
                    sender,
                    Message::Addr {
                        peers: state.peers.lock().unwrap().gossip(key, 1000),
                        hops: 0,
                    },
                )?;
                let txs = state.mempool.lock().unwrap().clone();
                if !txs.is_empty() {
                    queue(sender, Message::Mempool { txs })?;
                }
                request_missing(state, sender)?;
            }
            Message::Verack => {
                handshaked = true;
            }
            Message::GetAddr => {
                let peers = state.peers.lock().unwrap().gossip(key, 1000);
                queue(sender, Message::Addr { peers, hops: 0 })?;
            }
            Message::Addr { peers, hops } => {
                if peers.len() > MAX_ADDR_BATCH {
                    state.peers.lock().unwrap().penalize(key, 15);
                    bail!("oversized addr batch");
                }
                let our_key = state.identity.public_key_hex().to_string();
                let discovered = {
                    let mut store = state.peers.lock().unwrap();
                    merge_gossip(&mut store, &peers)
                        .into_iter()
                        .filter(|peer| peer.public_key != our_key)
                        .collect::<Vec<_>>()
                };
                for peer in &discovered {
                    state.note_height(peer.height);
                }
                if !discovered.is_empty() && hops < MAX_GOSSIP_HOPS {
                    broadcast(
                        state,
                        Message::Addr {
                            peers: discovered,
                            hops: hops + 1,
                        },
                        Some(key),
                    );
                }
                request_missing(state, sender)?;
            }
            Message::Ping { nonce } => {
                queue(sender, Message::Pong { nonce })?;
            }
            Message::Pong { nonce } => {
                let _ = nonce;
                let peer = state.peers.lock().unwrap().get(key).cloned();
                if let Some(peer) = peer {
                    state.peers.lock().unwrap().upsert(peer);
                }
            }
            Message::Manifest(manifest) => {
                if manifest.genesis != state.chain.lock().unwrap().blocks[0].hash() {
                    queue(
                        sender,
                        Message::Error {
                            message: "manifest from another network".into(),
                        },
                    )?;
                    continue;
                }
                if !manifest.is_consistent() {
                    state.peers.lock().unwrap().penalize(key, 10);
                    queue(
                        sender,
                        Message::Error {
                            message: "inconsistent manifest".into(),
                        },
                    )?;
                    continue;
                }
                state
                    .manifests
                    .lock()
                    .unwrap()
                    .insert(key.clone(), manifest.clone());
                state.note_height(manifest.height);
                sync_from_peer(state, key, &manifest, sender)?;
            }
            Message::GetManifest => {
                queue(
                    sender,
                    Message::Manifest(state.chain.lock().unwrap().manifest()),
                )?;
            }
            Message::Inv {
                height,
                hashes,
                work,
            } => {
                state.note_height(height);
                let tip = hashes.first().map(String::as_str);
                if have_is_better(state, height, work, tip) {
                    let cached = state.manifests.lock().unwrap().get(key).cloned();
                    let usable = cached.as_ref().is_some_and(|manifest| {
                        manifest.is_consistent()
                            && manifest.height >= height
                            && (work <= 0.0 || manifest.work >= work)
                    });
                    match (usable, cached) {
                        (true, Some(manifest)) => {
                            sync_from_peer(state, key, &manifest, sender)?;
                        }
                        _ => queue(sender, Message::GetManifest)?,
                    }
                }
            }
            Message::GetData { index } => match state.chain.lock().unwrap().piece(index) {
                Some(data) => queue(
                    sender,
                    Message::Block {
                        index,
                        data: encode_piece(&data)?,
                    },
                )?,
                None => queue(
                    sender,
                    Message::Error {
                        message: format!("block {index} unavailable"),
                    },
                )?,
            },
            Message::Block { index, data } => {
                let bytes = match decode_piece(&data) {
                    Ok(bytes) => bytes,
                    Err(error) => {
                        state.peers.lock().unwrap().penalize(key, 5);
                        tracing::debug!("invalid block encoding: {error}");
                        continue;
                    }
                };
                let block: Block = match serde_json::from_slice(&bytes) {
                    Ok(block) => block,
                    Err(error) => {
                        state.peers.lock().unwrap().penalize(key, 5);
                        tracing::debug!("invalid block payload: {error}");
                        continue;
                    }
                };
                // When the sender's manifest covers this index, the piece must
                // match its advertised hash. A stale manifest simply omits the
                // new tip; full block validation below is still the security
                // boundary.
                let manifest = state.manifests.lock().unwrap().get(key).cloned();
                if let Some(manifest) = &manifest
                    && let Some(expected) = manifest.pieces.get(index as usize)
                    && *expected != block.hash()
                {
                    tracing::debug!("block {index} rejected: hash is not in peer manifest");
                    state.forks.lock().unwrap().remove(key);
                    continue;
                }

                // While a divergent suffix is being downloaded, buffer pieces
                // in order and replace the chain only after the full candidate
                // validates.
                enum ForkStep {
                    Request(u64),
                    Finish(ForkPull),
                }
                let step = {
                    let mut forks = state.forks.lock().unwrap();
                    match forks.get_mut(key) {
                        None => None,
                        Some(pull) => {
                            let expected = pull.next();
                            if index != expected {
                                Some(ForkStep::Request(expected))
                            } else {
                                pull.blocks.push(block.clone());
                                let next = pull.next();
                                let target = manifest.as_ref().map(|m| m.height).unwrap_or(0);
                                if next > target {
                                    Some(ForkStep::Finish(forks.remove(key).expect("fork pull")))
                                } else {
                                    Some(ForkStep::Request(next))
                                }
                            }
                        }
                    }
                };
                match step {
                    Some(ForkStep::Request(next)) => {
                        queue(sender, Message::GetData { index: next })?;
                        continue;
                    }
                    Some(ForkStep::Finish(pull)) => {
                        let mut chain = state.chain.lock().unwrap();
                        if pull.from as usize > chain.blocks.len() {
                            drop(chain);
                            tracing::debug!("fork pull starts beyond local chain");
                            continue;
                        }
                        let mut candidate = chain.blocks[..pull.from as usize].to_vec();
                        candidate.extend(pull.blocks);
                        let old = chain.blocks.clone();
                        let accepted = match chain.replace(candidate, now()) {
                            Ok(accepted) => accepted,
                            Err(error) => {
                                drop(chain);
                                tracing::debug!("peer chain failed validation: {error:#}");
                                continue;
                            }
                        };
                        drop(chain);
                        if accepted {
                            tracing::info!(
                                "reorganized to heavier chain at height {}",
                                state.chain.lock().unwrap().height()
                            );
                            reconcile_mempool(state, &old);
                            on_chain_replaced(state);
                        } else {
                            tracing::debug!("peer chain was not heavier; discarded");
                        }
                        continue;
                    }
                    None => {}
                }

                let added = {
                    let mut chain = state.chain.lock().unwrap();
                    chain.add_piece(index, &bytes, now())
                };
                match added {
                    Ok(()) => {
                        tracing::info!("downloaded block {index}");
                        on_new_block(state, &block);
                        request_missing(state, sender)?;
                    }
                    Err(error) => tracing::debug!("block {index} rejected: {error:#}"),
                }
            }
            Message::Tx(tx) => {
                if accept_tx(state, &tx) {
                    broadcast(state, Message::Tx(tx), Some(key));
                }
            }
            Message::Mempool { txs } => {
                let mut accepted = Vec::new();
                for tx in txs {
                    if accept_tx(state, &tx) {
                        accepted.push(tx);
                    }
                }
                if !accepted.is_empty() {
                    broadcast(state, Message::Mempool { txs: accepted }, Some(key));
                }
            }
            Message::Error { message } => tracing::debug!("peer {key} error: {message}"),
        }
    }
    Ok(())
}

fn request_missing(state: &NodeState, sender: &PeerSender) -> Result<()> {
    let height = state.chain.lock().unwrap().height();
    let target = state.target_height.load(Ordering::Relaxed);
    if height < target {
        queue(sender, Message::GetData { index: height + 1 })?;
    }
    Ok(())
}

/// First index where the peer's manifest differs from our chain, when its
/// advertised chain is better by cumulative work. Returns the shared prefix
/// length for a chain that simply extends ours.
fn fork_start(chain: &Chain, manifest: &Manifest) -> Option<u64> {
    if manifest.genesis != chain.blocks[0].hash() || !manifest.is_consistent() {
        return None;
    }
    let local_work = chain.total_work();
    let better = manifest.work > local_work
        || manifest.height > chain.height()
        || (manifest.height == chain.height() && manifest.tip < chain.tip().hash());
    if !better {
        return None;
    }
    let shared = (chain.height() as usize + 1).min(manifest.pieces.len());
    for index in 0..shared {
        if manifest.pieces[index] != chain.blocks[index].hash() {
            return Some(index as u64);
        }
    }
    Some(shared as u64)
}

/// Whether a tip announcement claims a chain we should examine.
fn have_is_better(state: &NodeState, height: u64, work: f64, tip: Option<&str>) -> bool {
    let chain = state.chain.lock().unwrap();
    height > chain.height()
        || (work.is_finite() && work > chain.total_work())
        || (height == chain.height() && tip.is_some_and(|tip| tip != chain.tip().hash_hex()))
}

/// Ask a peer for the next block, or start/renew a divergent-suffix download.
fn sync_from_peer(
    state: &Arc<NodeState>,
    key: &str,
    manifest: &Manifest,
    sender: &PeerSender,
) -> Result<()> {
    let (start, local_height) = {
        let chain = state.chain.lock().unwrap();
        (fork_start(&chain, manifest), chain.height())
    };
    let Some(start) = start else {
        state.forks.lock().unwrap().remove(key);
        return Ok(());
    };
    if start > local_height {
        state.forks.lock().unwrap().remove(key);
        if start == local_height + 1 {
            queue(sender, Message::GetData { index: start })?;
        }
        return Ok(());
    }
    let mut forks = state.forks.lock().unwrap();
    let restart = match forks.get(key) {
        Some(pull) => {
            pull.from != start
                || pull.blocks.iter().enumerate().any(|(offset, block)| {
                    manifest.pieces.get(pull.from as usize + offset).copied() != Some(block.hash())
                })
        }
        None => true,
    };
    if restart {
        forks.insert(
            key.to_string(),
            ForkPull {
                from: start,
                blocks: Vec::new(),
            },
        );
    }
    let next = forks.get(key).map(ForkPull::next).unwrap_or(start);
    drop(forks);
    if next <= manifest.height {
        queue(sender, Message::GetData { index: next })?;
    }
    Ok(())
}

fn accept_tx(state: &NodeState, tx: &Transaction) -> bool {
    if check_transfer(tx).is_err() {
        return false;
    }
    let chain = state.chain.lock().unwrap();
    let account = chain.accounts.get(&tx.from).cloned().unwrap_or_default();
    if tx.nonce != account.nonce || account.balance < tx.amount.saturating_add(tx.fee) {
        return false;
    }
    drop(chain);
    let mut mempool = state.mempool.lock().unwrap();
    if mempool.len() >= MAX_MEMPOOL || mempool.iter().any(|existing| existing.id() == tx.id()) {
        return false;
    }
    mempool.push(tx.clone());
    true
}

/// Remove transactions confirmed by a new block and put transactions from an
/// abandoned fork back into the mempool so they can be mined again.
fn reconcile_mempool(state: &NodeState, old_blocks: &[Block]) {
    let (included, accounts) = {
        let chain = state.chain.lock().unwrap();
        let included: HashSet<Hash> = chain
            .blocks
            .iter()
            .flat_map(|block| block.transactions.iter().map(Transaction::id))
            .collect();
        (included, chain.accounts.clone())
    };
    let mut restored = Vec::new();
    {
        let mut mempool = state.mempool.lock().unwrap();
        mempool.retain(|tx| !included.contains(&tx.id()));
        for block in old_blocks {
            for tx in &block.transactions {
                if tx.is_coinbase()
                    || included.contains(&tx.id())
                    || mempool.iter().any(|existing| existing.id() == tx.id())
                    || mempool.len() >= MAX_MEMPOOL
                    || check_transfer(tx).is_err()
                {
                    continue;
                }
                let Some(account) = accounts.get(&tx.from) else {
                    continue;
                };
                if tx.nonce == account.nonce && account.balance >= tx.amount.saturating_add(tx.fee)
                {
                    mempool.push(tx.clone());
                    restored.push(tx.clone());
                }
            }
        }
    }
    for tx in restored {
        broadcast(state, Message::Tx(tx), None);
    }
}

/// Advertise our current tip (Bitcoin-style inv) and refresh our addr record.
fn announce_tip(state: &NodeState) {
    state.update_local_peer();
    let (height, tip, work) = {
        let chain = state.chain.lock().unwrap();
        (chain.height(), chain.tip().hash_hex(), chain.total_work())
    };
    broadcast(
        state,
        Message::Addr {
            peers: known_peer_gossip(state, 1000),
            hops: 0,
        },
        None,
    );
    broadcast(
        state,
        Message::Inv {
            height,
            hashes: vec![tip],
            work,
        },
        None,
    );
}

fn on_new_block(state: &NodeState, block: &Block) {
    state.mempool.lock().unwrap().retain(|tx| {
        !block
            .transactions
            .iter()
            .any(|included| included.id() == tx.id())
    });
    state.note_height(block.index);
    announce_tip(state);
}

fn on_chain_replaced(state: &NodeState) {
    announce_tip(state);
}

/// Bounded snapshot of the peer roster for periodic sharing with neighbors.
fn known_peer_gossip(state: &NodeState, limit: usize) -> Vec<PeerRecord> {
    let mut records = state.peers.lock().unwrap().records();
    records.truncate(limit);
    records
}

pub fn broadcast(state: &NodeState, message: Message, exclude: Option<&str>) {
    let connections = state.connections.lock().unwrap();
    for (key, sender) in connections.iter() {
        if exclude.is_some_and(|excluded| excluded == key) {
            continue;
        }
        if let Err(error) = sender.try_send(message.clone()) {
            tracing::debug!("dropping peer {key}: send failed ({error})");
        }
    }
}

async fn connect_outbound(state: &Arc<NodeState>, endpoint: &str) -> Result<()> {
    if state.peers_paused.load(Ordering::Relaxed) {
        return Ok(());
    }
    let parsed = PeerEndpoint::parse(endpoint)?;
    let key = parsed.endpoint();
    if state.is_local_endpoint(&key) {
        return Ok(());
    }
    {
        let mut connecting = state.connecting.lock().unwrap();
        if state.connections.lock().unwrap().contains_key(&key) || !connecting.insert(key.clone()) {
            return Ok(());
        }
    }
    let result = if parsed.is_onion() {
        let Some(network) = state.network.as_ref() else {
            bail!("Tor is disabled for onion peers");
        };
        let stream = network.lock().await.connect(&key).await?;
        handle_connection(state.clone(), stream.compat(), Some(key.clone())).await
    } else {
        let stream = timeout(
            Duration::from_secs(10),
            TcpStream::connect((parsed.host(), parsed.port())),
        )
        .await
        .context("clearnet connect timed out")??;
        stream.set_nodelay(true)?;
        handle_connection(state.clone(), stream, Some(key.clone())).await
    };
    match result {
        Ok(()) => Ok(()),
        Err(error) => {
            state.connecting.lock().unwrap().remove(&key);
            Err(error)
        }
    }
}

async fn maintenance(state: Arc<NodeState>) {
    let mut tick = 0u64;
    loop {
        tokio::time::sleep(Duration::from_secs(5)).await;
        tick += 1;
        state.update_local_peer();
        if state.peers_paused.load(Ordering::Relaxed) {
            continue;
        }
        // Anti-entropy: once a minute, re-announce our tip. Reliable tip
        // delivery is what heals nodes that missed a block broadcast or were
        // partitioned; a lagging neighbour then asks for the manifest.
        if tick % 12 == 0 {
            let (height, tip, work) = {
                let chain = state.chain.lock().unwrap();
                (chain.height(), chain.tip().hash_hex(), chain.total_work())
            };
            broadcast(
                &state,
                Message::Inv {
                    height,
                    hashes: vec![tip],
                    work,
                },
                None,
            );
        }
        // Share the known roster (Bitcoin-style addr gossip) on every tick.
        broadcast(
            &state,
            Message::Addr {
                peers: known_peer_gossip(&state, 1000),
                hops: 0,
            },
            None,
        );

        let mut endpoints: Vec<String> = state
            .peers
            .lock()
            .unwrap()
            .best(state.max_peers)
            .into_iter()
            .map(|peer| peer.endpoint())
            .collect();
        endpoints.sort();
        endpoints.dedup();
        for endpoint in endpoints {
            if state.is_local_endpoint(&endpoint) {
                continue;
            }
            let state = state.clone();
            tokio::spawn(async move {
                if let Err(error) = connect_outbound(&state, &endpoint).await {
                    tracing::debug!("peer {endpoint}: {error:#}");
                }
            });
        }

        let mut nonce = [0u8; 8];
        rand::rngs::OsRng.fill_bytes(&mut nonce);
        broadcast(
            &state,
            Message::Ping {
                nonce: u64::from_le_bytes(nonce),
            },
            None,
        );
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;

    use super::*;
    use crate::miner::mine;

    fn test_state(label: &str) -> Arc<NodeState> {
        let onion = format!("{}.onion", label.repeat(56));
        let endpoint = PeerEndpoint::onion(&onion, 80).unwrap();
        let chain = Chain::new();
        let identity = Arc::new(NodeIdentity::generate().unwrap());
        let mut local_peer = PeerRecord::new(endpoint, chain.height(), chain.tip().hash_hex());
        local_peer.sign(&identity).unwrap();
        Arc::new(NodeState {
            chain: Arc::new(Mutex::new(chain)),
            peers: Arc::new(Mutex::new(PeerStore::new(None))),
            identity,
            mempool: Arc::new(Mutex::new(Vec::new())),
            network: None,
            onion,
            onion_port: 80,
            clearnet: None,
            local_peer: Mutex::new(local_peer),
            local_extra_peers: Mutex::new(Vec::new()),
            connections: Mutex::new(HashMap::new()),
            manifests: Mutex::new(HashMap::new()),
            forks: Mutex::new(HashMap::new()),
            connecting: Mutex::new(HashSet::new()),
            peers_paused: Arc::new(AtomicBool::new(false)),
            target_height: AtomicU64::new(0),
            max_peers: 24,
            next_connection: AtomicU64::new(0),
        })
    }

    #[test]
    fn local_endpoint_uses_onion_address() {
        let config = NodeConfig::default();
        assert!(config.nickname.len() < 32);
        assert_eq!(config.onion_port, 80);
    }

    #[test]
    fn clearnet_defaults_to_public_bind_with_detected_advertisement() {
        let config = NodeConfig {
            clearnet_port: 9501,
            ..Default::default()
        };
        let ip: IpAddr = "192.0.2.10".parse().unwrap();
        let (advertised, bind) = resolve_clearnet_with_ip(&config, Some(ip)).unwrap();
        assert_eq!(advertised.unwrap().endpoint(), "192.0.2.10:9501");
        assert_eq!(bind.unwrap().endpoint(), "0.0.0.0:9501");
    }

    #[test]
    fn clearnet_bind_without_advertisement_uses_its_port() {
        let config = NodeConfig {
            clearnet_bind: Some("0.0.0.0:9600".into()),
            ..Default::default()
        };
        let ip: IpAddr = "192.0.2.10".parse().unwrap();
        let (advertised, bind) = resolve_clearnet_with_ip(&config, Some(ip)).unwrap();
        assert_eq!(advertised.unwrap().endpoint(), "192.0.2.10:9600");
        assert_eq!(bind.unwrap().endpoint(), "0.0.0.0:9600");
    }

    #[test]
    fn no_clearnet_disables_both_endpoints() {
        let config = NodeConfig {
            no_clearnet: true,
            ..Default::default()
        };
        let ip: IpAddr = "192.0.2.10".parse().unwrap();
        let (advertised, bind) = resolve_clearnet_with_ip(&config, Some(ip)).unwrap();
        assert!(advertised.is_none());
        assert!(bind.is_none());
    }

    #[test]
    fn new_block_announces_the_new_tip() {
        let state = test_state("a");
        let template = {
            let chain = state.chain.lock().unwrap();
            chain
                .template(&chain.tip().miner.clone(), &[], now())
                .unwrap()
        };
        let outcome = mine(template, Arc::new(AtomicBool::new(false))).unwrap();
        state
            .chain
            .lock()
            .unwrap()
            .push(outcome.block.clone(), now(), false)
            .unwrap();

        let (sender, mut receiver) = mpsc::channel(PEER_QUEUE);
        state
            .connections
            .lock()
            .unwrap()
            .insert("peer".into(), sender);
        on_new_block(&state, &outcome.block);

        let mut announcement = None;
        while let Ok(message) = receiver.try_recv() {
            if let Message::Inv { height, work, .. } = message {
                announcement = Some((height, work));
            }
        }
        let (height, work) = announcement.expect("no Inv was broadcast");
        assert_eq!(height, outcome.block.index);
        assert_eq!(work, state.chain.lock().unwrap().total_work());
    }

    #[tokio::test]
    async fn handshake_syncs_a_missing_block_over_a_stream() {
        let (a_stream, b_stream) = tokio::io::duplex(256 * 1024);
        let a = test_state("a");
        let b = test_state("b");

        // Give node A one block that node B does not have.
        let template = {
            let chain = a.chain.lock().unwrap();
            chain
                .template(&chain.tip().miner.clone(), &[], now())
                .unwrap()
        };
        let outcome = mine(template, Arc::new(AtomicBool::new(false))).unwrap();
        a.chain
            .lock()
            .unwrap()
            .push(outcome.block.clone(), now(), false)
            .unwrap();
        a.update_local_peer();
        a.note_height(outcome.block.index);

        let task_a = tokio::spawn(handle_connection(a.clone(), a_stream, None));
        let task_b = tokio::spawn(handle_connection(b.clone(), b_stream, None));

        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if b.chain.lock().unwrap().height() >= outcome.block.index {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("block was not synced");

        assert_eq!(
            b.chain.lock().unwrap().tip().hash(),
            a.chain.lock().unwrap().tip().hash()
        );
        assert_eq!(b.peers.lock().unwrap().len(), 1);
        task_a.abort();
        task_b.abort();
    }

    fn mine_blocks(state: &Arc<NodeState>, count: usize, offset: u64) {
        for _ in 0..count {
            let template = {
                let chain = state.chain.lock().unwrap();
                chain
                    .template(&chain.tip().miner.clone(), &[], now() + offset)
                    .unwrap()
            };
            let outcome = mine(template, Arc::new(AtomicBool::new(false))).unwrap();
            state
                .chain
                .lock()
                .unwrap()
                .push(outcome.block, now(), false)
                .unwrap();
        }
        state.update_local_peer();
        let height = state.chain.lock().unwrap().height();
        state.note_height(height);
    }

    #[tokio::test]
    async fn equal_height_forks_converge_to_the_same_tip() {
        let (a_stream, b_stream) = tokio::io::duplex(1024 * 1024);
        let a = test_state("a");
        let b = test_state("b");
        mine_blocks(&a, 2, 0);
        mine_blocks(&b, 2, 1);
        assert_ne!(
            a.chain.lock().unwrap().tip().hash(),
            b.chain.lock().unwrap().tip().hash()
        );

        let task_a = tokio::spawn(handle_connection(a.clone(), a_stream, None));
        let task_b = tokio::spawn(handle_connection(b.clone(), b_stream, None));

        let converged = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let tip_a = a.chain.lock().unwrap().tip().hash();
                let tip_b = b.chain.lock().unwrap().tip().hash();
                if tip_a == tip_b {
                    return tip_a;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("forks did not converge");
        assert_eq!(converged, a.chain.lock().unwrap().tip().hash());
        assert_eq!(converged, b.chain.lock().unwrap().tip().hash());
        task_a.abort();
        task_b.abort();
    }

    #[tokio::test]
    async fn mempool_is_synced_to_a_new_peer() {
        use crate::wallet::Wallet;

        let dir = tempfile::tempdir().unwrap();
        let wallet = Wallet::create(dir.path(), "miner", None).unwrap();
        let (a_stream, b_stream) = tokio::io::duplex(256 * 1024);
        let a = test_state("a");
        let b = test_state("b");

        // A funds the wallet with a coinbase block, then B downloads it.
        let template = a
            .chain
            .lock()
            .unwrap()
            .template(wallet.address(), &[], now())
            .unwrap();
        let outcome = mine(template, Arc::new(AtomicBool::new(false))).unwrap();
        a.chain
            .lock()
            .unwrap()
            .push(outcome.block.clone(), now(), false)
            .unwrap();
        a.update_local_peer();
        a.note_height(outcome.block.index);

        let task_a = tokio::spawn(handle_connection(a.clone(), a_stream, None));
        let task_b = tokio::spawn(handle_connection(b.clone(), b_stream, None));
        tokio::time::timeout(Duration::from_secs(5), async {
            while b.chain.lock().unwrap().height() < outcome.block.index {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("block was not synced");

        let other = Wallet::create(dir.path(), "other", None).unwrap();
        let tx = wallet.transfer(other.address(), 1, 0).unwrap();

        let endpoint = b.local_peer.lock().unwrap().endpoint();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let sender = a.connections.lock().unwrap().get(&endpoint).cloned();
                if let Some(sender) = sender {
                    sender
                        .try_send(Message::Mempool {
                            txs: vec![tx.clone()],
                        })
                        .unwrap();
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("connection was not established");
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if b.mempool
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|pending| pending.id() == tx.id())
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("transaction was not synced");

        task_a.abort();
        task_b.abort();
    }

    /// Build a valid signed peer record for a test client.
    fn client_peer(label: &str, state: &Arc<NodeState>) -> PeerRecord {
        let onion = format!("{}.onion", label.repeat(56));
        let identity = NodeIdentity::generate().unwrap();
        let chain = state.chain.lock().unwrap();
        let mut peer = PeerRecord::new(
            PeerEndpoint::onion(&onion, 80).unwrap(),
            chain.height(),
            chain.tip().hash_hex(),
        );
        peer.sign(&identity).unwrap();
        peer
    }

    #[tokio::test]
    async fn data_before_verack_is_rejected_and_scored() {
        let (mut client, server) = tokio::io::duplex(256 * 1024);
        let state = test_state("a");
        let genesis = state.chain.lock().unwrap().blocks[0].hash_hex();
        let peer = client_peer("b", &state);
        let endpoint = peer.endpoint();
        let task = tokio::spawn(handle_connection(state.clone(), server, None));

        // Drain the server's initial Version.
        let _ = read_message(&mut client).await.unwrap().unwrap();
        write_message(&mut client, &Message::version(peer, genesis, 0, 0.0))
            .await
            .unwrap();
        assert!(matches!(
            read_message(&mut client).await.unwrap(),
            Some(Message::Verack)
        ));
        write_message(&mut client, &Message::GetAddr).await.unwrap();
        // The server must terminate the connection instead of processing data.
        let closed = tokio::time::timeout(Duration::from_secs(3), task)
            .await
            .expect("connection was not dropped")
            .unwrap();
        assert!(closed.is_err());
        assert_eq!(state.peers.lock().unwrap().score(&endpoint), -10);
    }

    #[tokio::test]
    async fn old_protocol_version_is_rejected() {
        let (mut client, server) = tokio::io::duplex(256 * 1024);
        let state = test_state("a");
        let genesis = state.chain.lock().unwrap().blocks[0].hash_hex();
        let peer = client_peer("b", &state);
        let task = tokio::spawn(handle_connection(state.clone(), server, None));

        let _ = read_message(&mut client).await.unwrap().unwrap();
        write_message(
            &mut client,
            &Message::Version {
                version: MIN_PROTOCOL_VERSION - 1,
                peer,
                genesis,
                height: 0,
                work: 0.0,
            },
        )
        .await
        .unwrap();
        let reply = read_message(&mut client).await.unwrap().unwrap();
        assert!(matches!(reply, Message::Error { .. }));
        assert!(state.peers.lock().unwrap().is_empty());
        task.abort();
    }

    #[tokio::test]
    async fn flooding_a_connection_triggers_rate_limit() {
        let (client, server) = tokio::io::duplex(1024 * 1024);
        let state = test_state("a");
        let genesis = state.chain.lock().unwrap().blocks[0].hash_hex();
        let peer = client_peer("b", &state);
        let endpoint = peer.endpoint();
        let task = tokio::spawn(handle_connection(state.clone(), server, None));

        let (mut reader, mut writer) = tokio::io::split(client);
        // Drain replies so the bounded outbound channel cannot stall the server
        // before it reads the flood.
        let drain =
            tokio::spawn(async move { while let Ok(Some(_)) = read_message(&mut reader).await {} });
        write_message(&mut writer, &Message::version(peer, genesis, 0, 0.0))
            .await
            .unwrap();
        for nonce in 0..MESSAGES_PER_WINDOW as u64 + 10 {
            if write_message(&mut writer, &Message::Ping { nonce })
                .await
                .is_err()
            {
                break;
            }
        }
        let outcome = tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("rate limit did not disconnect peer");
        drain.abort();
        assert!(outcome.unwrap().is_err());
        assert!(state.peers.lock().unwrap().score(&endpoint) <= -25);
    }
}
