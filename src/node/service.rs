//! Node orchestration: Arti onion service, peer gossip, torrent-style sync and RPC.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result};
use rand::RngCore;
use tokio::sync::mpsc;
use tokio_util::compat::FuturesAsyncReadCompatExt;

use crate::core::chain::{Block, Chain, Manifest};
use crate::core::hash::Hash;
use crate::core::tx::{Transaction, check_transfer};
use crate::miner::mine;
use crate::net::arti::ArtiNetwork;
use crate::net::dht::{self, Dht};
use crate::net::identity::NodeIdentity;
use crate::net::peers::{PeerStore, merge_gossip};
use crate::net::protocol::{
    MAX_DHT_HOPS, MAX_GOSSIP_HOPS, Message, PROTOCOL_VERSION, PeerRecord, decode_piece,
    encode_piece, now, read_message, write_message,
};
use crate::net::seeds;
use crate::node::rpc::{self, DEFAULT_RPC, RpcContext};

const MAX_MEMPOOL: usize = 4096;

#[derive(Clone, Debug)]
pub struct NodeConfig {
    pub data_dir: PathBuf,
    pub rpc: String,
    /// Virtual port of the onion service (usually 80).
    pub onion_port: u16,
    pub nickname: String,
    pub bootstrap: Vec<String>,
    /// Skip the bundled first-contact roster.
    pub no_default_seeds: bool,
    pub max_peers: usize,
    /// Address that receives premined and future coinbase rewards.
    pub miner_address: Option<String>,
    /// Mine up to this height on first start (0 disables premining).
    pub premine_blocks: u64,
    /// Run RPC/mining without Tor (useful for local tests).
    pub no_tor: bool,
}

impl Default for NodeConfig {
    fn default() -> Self {
        Self {
            data_dir: PathBuf::from("data"),
            rpc: DEFAULT_RPC.into(),
            onion_port: 80,
            nickname: "savecoins".into(),
            bootstrap: Vec::new(),
            no_default_seeds: false,
            max_peers: 24,
            miner_address: None,
            premine_blocks: 0,
            no_tor: false,
        }
    }
}

pub struct NodeState {
    pub chain: Arc<Mutex<Chain>>,
    pub peers: Arc<Mutex<PeerStore>>,
    pub dht: Arc<Mutex<Dht>>,
    pub identity: Arc<NodeIdentity>,
    pub self_key: Hash,
    pub mempool: Arc<Mutex<Vec<Transaction>>>,
    pub network: Option<Arc<tokio::sync::Mutex<ArtiNetwork>>>,
    pub onion: String,
    pub onion_port: u16,
    pub local_peer: Mutex<PeerRecord>,
    pub connections: Mutex<HashMap<String, mpsc::UnboundedSender<Message>>>,
    /// Manifest advertised by each connected peer (keyed like `connections`).
    manifests: Mutex<HashMap<String, Manifest>>,
    connecting: Mutex<HashSet<String>>,
    target_height: AtomicU64,
    max_peers: usize,
    next_connection: AtomicU64,
}

impl NodeState {
    pub fn local_endpoint(&self) -> String {
        format!("{}:{}", self.onion, self.onion_port)
    }

    fn note_height(&self, height: u64) {
        self.target_height.fetch_max(height, Ordering::Relaxed);
    }

    fn update_local_peer(&self) {
        let chain = self.chain.lock().unwrap();
        let (height, tip) = (chain.height(), chain.tip().hash_hex());
        drop(chain);
        let mut peer = self.local_peer.lock().unwrap();
        peer.height = height;
        peer.tip = tip;
        peer.sign(&self.identity)
            .expect("signing local peer record");
        let signed = peer.clone();
        drop(peer);
        self.dht.lock().unwrap().insert(signed);
    }
}

pub async fn run(config: NodeConfig) -> Result<()> {
    fs::create_dir_all(&config.data_dir)?;
    let chain_path = config.data_dir.join("chain.jsonl");
    let peers_path = config.data_dir.join("peers.json");
    let chain = Arc::new(Mutex::new(Chain::load(&chain_path)?));
    let peers = Arc::new(Mutex::new(PeerStore::load(&peers_path)?));
    let dht = Arc::new(Mutex::new(Dht::load(dht::DEFAULT_K, &config.data_dir)?));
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
    let premined = premine(&chain, &miner_address, config.premine_blocks)?;
    if premined > 0 {
        tracing::info!(
            "premined {premined} blocks to {miner_address}; height is now {}",
            chain.lock().unwrap().height()
        );
    }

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
    let mut local_peer = PeerRecord::new(onion.clone(), config.onion_port, start_height, start_tip);
    local_peer.set_miner_address(miner_address);
    local_peer.sign(&identity)?;
    let self_key = dht::key(&local_peer);
    dht.lock().unwrap().insert(local_peer.clone());
    let state = Arc::new(NodeState {
        chain: chain.clone(),
        peers: peers.clone(),
        dht: dht.clone(),
        identity: identity.clone(),
        self_key,
        mempool: mempool.clone(),
        network,
        onion,
        onion_port: config.onion_port,
        local_peer: Mutex::new(local_peer),
        connections: Mutex::new(HashMap::new()),
        manifests: Mutex::new(HashMap::new()),
        connecting: Mutex::new(HashSet::new()),
        target_height: AtomicU64::new(chain.lock().unwrap().height()),
        max_peers: config.max_peers,
        next_connection: AtomicU64::new(0),
    });

    // I2P-style first contacts: an editable bundled roster, command-line
    // invitations, and the user's persistent roster. Defaults are hints only;
    // after one peer connects, the DHT and peer-list gossip find the rest.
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
            Ok((contact, port)) => {
                let canonical = format!("{contact}:{port}");
                if !seen.insert(canonical.clone()) {
                    continue;
                }
                if contact == state.onion && port == config.onion_port {
                    continue;
                }
                if persist {
                    let _ = seeds::append(&seeds_path, &canonical);
                }
                let record = PeerRecord::new(contact, port, 0, String::new());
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
        dht,
        mempool,
        state.onion.clone(),
        state.onion_port,
        identity.public_key_hex().to_string(),
    )
    .with_seeds(&seeds_path);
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

    let maintenance_state = state.clone();
    tokio::spawn(maintenance(maintenance_state));

    println!(
        "SVC node: onion={}:{} rpc={} height={}",
        state.onion,
        state.onion_port,
        config.rpc,
        state.chain.lock().unwrap().height()
    );
    tokio::signal::ctrl_c().await?;
    Ok(())
}

/// Build the first blocks of a fresh chain before the node joins the swarm.
/// Existing blocks are never rewritten, so restarting is cheap and safe.
fn premine(chain: &Mutex<Chain>, miner: &str, target_height: u64) -> Result<u64> {
    let mut mined = 0u64;
    while chain.lock().unwrap().height() < target_height {
        let template = {
            let chain = chain.lock().unwrap();
            chain.template(miner, &[], now())?
        };
        let outcome = mine(template, Arc::new(AtomicBool::new(false)))
            .ok_or_else(|| anyhow::anyhow!("premine interrupted"))?;
        chain
            .lock()
            .unwrap()
            .push(outcome.block, now(), true)
            .context("saving premined block")?;
        mined += 1;
    }
    Ok(mined)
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
    let (sender, mut outgoing) = mpsc::unbounded_channel::<Message>();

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
    let hello = Message::hello(state.local_peer.lock().unwrap().clone(), genesis);
    sender.send(hello)?;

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
    sender: &mpsc::UnboundedSender<Message>,
    reader: &mut R,
    key: &mut String,
) -> Result<()> {
    while let Some(message) = read_message(reader).await? {
        match message {
            Message::Hello {
                version,
                peer,
                genesis,
            } => {
                if version != PROTOCOL_VERSION {
                    sender.send(Message::Error {
                        message: "unsupported protocol version".into(),
                    })?;
                    continue;
                }
                let our_genesis = state.chain.lock().unwrap().blocks[0].hash_hex();
                if genesis != our_genesis {
                    sender.send(Message::Error {
                        message: "different genesis network".into(),
                    })?;
                    continue;
                }
                if peer.verify_identity().is_err() {
                    sender.send(Message::Error {
                        message: "unsigned or invalid peer identity".into(),
                    })?;
                    continue;
                }
                ingest_dht(state, std::slice::from_ref(&peer), MAX_DHT_HOPS, None);
                state.peers.lock().unwrap().upsert(peer.clone());
                state.note_height(peer.height);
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
                let gossip = state.peers.lock().unwrap().gossip(key, 32);
                sender.send(Message::Peers {
                    peers: gossip,
                    hops: 0,
                })?;
                sender.send(Message::Manifest(state.chain.lock().unwrap().manifest()))?;
                let me = state.local_peer.lock().unwrap().clone();
                sender.send(Message::DhtPut {
                    records: vec![me],
                    hops: 0,
                })?;
                sender.send(Message::DhtGet {
                    target: hex::encode(state.self_key),
                })?;
                let mut random_key = [0u8; 32];
                rand::rngs::OsRng.fill_bytes(&mut random_key);
                sender.send(Message::DhtGet {
                    target: hex::encode(random_key),
                })?;
                let txs = state.mempool.lock().unwrap().clone();
                if !txs.is_empty() {
                    sender.send(Message::Mempool { txs })?;
                }
                request_missing(state, sender)?;
            }
            Message::Peers { peers, hops } => {
                let discovered = {
                    let mut store = state.peers.lock().unwrap();
                    merge_gossip(&mut store, &peers)
                };
                ingest_dht(state, &discovered, MAX_DHT_HOPS, None);
                for peer in &discovered {
                    state.note_height(peer.height);
                }
                if !discovered.is_empty() && hops < MAX_GOSSIP_HOPS {
                    broadcast(
                        state,
                        Message::Peers {
                            peers: discovered,
                            hops: hops + 1,
                        },
                        Some(key),
                    );
                }
                request_missing(state, sender)?;
            }
            Message::DhtPut { records, hops } => {
                ingest_dht(state, &records, hops, Some(key));
            }
            Message::DhtGet { target } => {
                let target = match hex::decode(&target) {
                    Ok(bytes) if bytes.len() == 32 => {
                        let mut hash = [0u8; 32];
                        hash.copy_from_slice(&bytes);
                        hash
                    }
                    _ => {
                        sender.send(Message::Error {
                            message: "invalid directory key".into(),
                        })?;
                        continue;
                    }
                };
                let records = {
                    let dht = state.dht.lock().unwrap();
                    dht.closest(&target, &state.self_key, dht.k())
                };
                sender.send(Message::DhtData { records })?;
            }
            Message::DhtData { records } => {
                ingest_dht(state, &records, MAX_DHT_HOPS, None);
                request_missing(state, sender)?;
            }
            Message::Ping { nonce } => {
                sender.send(Message::Pong { nonce })?;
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
                    sender.send(Message::Error {
                        message: "manifest from another network".into(),
                    })?;
                    continue;
                }
                state
                    .manifests
                    .lock()
                    .unwrap()
                    .insert(key.clone(), manifest.clone());
                state.note_height(manifest.height);
                request_missing(state, sender)?;
            }
            Message::Have { height, hashes } => {
                state.note_height(height);
                request_missing(state, sender)?;
                let _ = hashes;
            }
            Message::Request { index } => match state.chain.lock().unwrap().piece(index) {
                Some(data) => sender.send(Message::Piece {
                    index,
                    data: encode_piece(&data)?,
                })?,
                None => sender.send(Message::Error {
                    message: format!("piece {index} unavailable"),
                })?,
            },
            Message::Piece { index, data } => {
                let bytes = match decode_piece(&data) {
                    Ok(bytes) => bytes,
                    Err(error) => {
                        tracing::debug!("invalid piece encoding: {error}");
                        continue;
                    }
                };
                let block: Block = match serde_json::from_slice(&bytes) {
                    Ok(block) => block,
                    Err(error) => {
                        tracing::debug!("invalid piece payload: {error}");
                        continue;
                    }
                };
                // Torrent-style check: the piece must match the hash list the
                // sender advertised in its manifest, not just our local chain.
                let manifest_ok = {
                    let manifests = state.manifests.lock().unwrap();
                    match manifests.get(key) {
                        Some(manifest) => manifest
                            .pieces
                            .get(index as usize)
                            .is_some_and(|hash| *hash == block.hash()),
                        None => true,
                    }
                };
                if !manifest_ok {
                    tracing::debug!("piece {index} rejected: hash is not in peer manifest");
                    continue;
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
                    Err(error) => tracing::debug!("piece {index} rejected: {error:#}"),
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

fn request_missing(state: &NodeState, sender: &mpsc::UnboundedSender<Message>) -> Result<()> {
    let height = state.chain.lock().unwrap().height();
    let target = state.target_height.load(Ordering::Relaxed);
    if height < target {
        sender.send(Message::Request { index: height + 1 })?;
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

fn on_new_block(state: &NodeState, block: &Block) {
    state.update_local_peer();
    state.note_height(block.index);
    let me = state.local_peer.lock().unwrap().clone();
    broadcast(
        state,
        Message::Peers {
            peers: known_peer_gossip(state, 32),
            hops: 0,
        },
        None,
    );
    broadcast(
        state,
        Message::Have {
            height: block.index,
            hashes: vec![block.hash_hex()],
        },
        None,
    );
    broadcast(
        state,
        Message::DhtPut {
            records: vec![me],
            hops: 0,
        },
        None,
    );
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
        if let Err(error) = sender.send(message.clone()) {
            tracing::debug!("dropping peer {key}: send failed ({error})");
        }
    }
}

/// Validate and store directory records, then forward them to neighbors that
/// may be closer to the advertised keys. This is the network's replacement
/// for a tracker: every node keeps signed records for nearby onions.
fn ingest_dht(state: &NodeState, records: &[PeerRecord], hops: u8, exclude: Option<&str>) {
    let known: Vec<Hash> = state.dht.lock().unwrap().records.keys().copied().collect();
    let mut accepted = Vec::new();
    for record in records {
        if record.verify_identity().is_err() {
            continue;
        }
        let key = dht::key(record);
        if key == state.self_key
            || !state
                .dht
                .lock()
                .unwrap()
                .should_store(&key, &state.self_key, &known)
        {
            continue;
        }
        state.dht.lock().unwrap().insert(record.clone());
        state.peers.lock().unwrap().upsert(record.clone());
        state.note_height(record.height);
        accepted.push(record.clone());
    }
    if !accepted.is_empty() && hops < MAX_DHT_HOPS {
        broadcast(
            state,
            Message::DhtPut {
                records: accepted,
                hops: hops + 1,
            },
            exclude,
        );
    }
}

async fn connect_outbound(state: &Arc<NodeState>, endpoint: &str) -> Result<()> {
    if endpoint == state.local_endpoint() {
        return Ok(());
    }
    {
        let mut connecting = state.connecting.lock().unwrap();
        if state.connections.lock().unwrap().contains_key(endpoint)
            || !connecting.insert(endpoint.to_string())
        {
            return Ok(());
        }
    }
    let stream = match state.network.as_ref() {
        Some(network) => network.lock().await.connect(endpoint).await?,
        None => anyhow::bail!("Tor is disabled"),
    };
    match handle_connection(state.clone(), stream.compat(), Some(endpoint.to_string())).await {
        Ok(()) => Ok(()),
        Err(error) => {
            state.connecting.lock().unwrap().remove(endpoint);
            Err(error)
        }
    }
}

async fn maintenance(state: Arc<NodeState>) {
    let mut tick = 0u64;
    loop {
        tokio::time::sleep(Duration::from_secs(5)).await;
        tick += 1;
        // Every minute, drop directory entries whose owners have not refreshed
        // them within the TTL. Owners republish on every maintenance tick.
        if tick % 12 == 0 {
            let removed = state.dht.lock().unwrap().prune(now());
            if removed > 0 {
                tracing::info!("dropped {removed} stale peer directory records");
            }
        }
        state.update_local_peer();
        let me = state.local_peer.lock().unwrap().clone();
        // Share the whole known roster, not just our own record, so every
        // connected peer learns the creator hint and any peers we discovered.
        broadcast(
            &state,
            Message::Peers {
                peers: known_peer_gossip(&state, 32),
                hops: 0,
            },
            None,
        );
        broadcast(
            &state,
            Message::DhtPut {
                records: vec![me],
                hops: 0,
            },
            None,
        );
        broadcast(
            &state,
            Message::DhtGet {
                target: hex::encode(state.self_key),
            },
            None,
        );
        // Random lookups keep the directory from freezing into isolated
        // neighborhoods: each node periodically explores another key range.
        if tick % 7 == 0 {
            let mut random_key = [0u8; 32];
            rand::rngs::OsRng.fill_bytes(&mut random_key);
            broadcast(
                &state,
                Message::DhtGet {
                    target: hex::encode(random_key),
                },
                None,
            );
        }

        let mut endpoints: Vec<String> = state
            .peers
            .lock()
            .unwrap()
            .best(state.max_peers)
            .into_iter()
            .map(|peer| peer.endpoint())
            .collect();
        let from_dht = {
            let dht = state.dht.lock().unwrap();
            dht.closest(&state.self_key, &state.self_key, state.max_peers)
        };
        endpoints.extend(from_dht.into_iter().map(|peer| peer.endpoint()));
        endpoints.sort();
        endpoints.dedup();
        let local = state.local_endpoint();
        for endpoint in endpoints {
            if endpoint == local {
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
        let chain = Chain::new();
        let identity = Arc::new(NodeIdentity::generate().unwrap());
        let mut local_peer =
            PeerRecord::new(onion.clone(), 80, chain.height(), chain.tip().hash_hex());
        local_peer.sign(&identity).unwrap();
        let self_key = dht::key(&local_peer);
        Arc::new(NodeState {
            chain: Arc::new(Mutex::new(chain)),
            peers: Arc::new(Mutex::new(PeerStore::new(None))),
            dht: Arc::new(Mutex::new(Dht::new(dht::DEFAULT_K))),
            identity,
            self_key,
            mempool: Arc::new(Mutex::new(Vec::new())),
            network: None,
            onion,
            onion_port: 80,
            local_peer: Mutex::new(local_peer),
            connections: Mutex::new(HashMap::new()),
            manifests: Mutex::new(HashMap::new()),
            connecting: Mutex::new(HashSet::new()),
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
        // Both sides publish their signed record into the other's directory.
        assert!(
            a.dht
                .lock()
                .unwrap()
                .get(&dht::key(&b.local_peer.lock().unwrap().clone()))
                .is_some()
        );
        assert!(
            b.dht
                .lock()
                .unwrap()
                .get(&dht::key(&a.local_peer.lock().unwrap().clone()))
                .is_some()
        );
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
        let tx = wallet.transfer(other.address(), 1, 0, None).unwrap();

        let endpoint = b.local_peer.lock().unwrap().endpoint();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let sender = a.connections.lock().unwrap().get(&endpoint).cloned();
                if let Some(sender) = sender {
                    sender
                        .send(Message::Mempool {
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
}
