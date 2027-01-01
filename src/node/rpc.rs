//! Small local HTTP/JSON RPC used by the CLI, miner and the browser dashboard.
//! It intentionally has no third-party HTTP dependencies.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use rand::RngCore;
use serde_json::{Value, json};

use crate::core::chain::{Block, CHECKPOINTS, Chain, difficulty, difficulty_bits};
use crate::core::hash::Hash;
use crate::core::spv::{Header, TxProof};
use crate::core::tx::{self, Transaction, check_transfer};
use crate::net::endpoint::PeerEndpoint;
use crate::net::peers::PeerStore;
use crate::net::protocol::{PROTOCOL_VERSION, PeerRecord, now};
use crate::net::seeds;

pub const DEFAULT_RPC: &str = "127.0.0.1:9400";
pub const RPC_TOKEN_FILE: &str = "rpc-token";
const MAX_MEMPOOL: usize = 4096;
/// Public transaction and block submissions allowed per source IP per minute
/// when `--public-api` is enabled. Wallets normally send one transaction at a time.
const PUBLIC_TX_PER_MINUTE: u32 = 30;
/// Backstop for unauthenticated public reads if the reverse proxy is bypassed.
/// Higher than the nginx budget so normal wallet polling is unaffected.
const PUBLIC_READ_PER_MINUTE: u32 = 1800;
/// Read-only endpoints that are always public.
const PUBLIC_GET: [&str; 12] = [
    "/api/health",
    "/api/status",
    "/api/tip",
    "/api/blocks",
    "/api/chain",
    "/api/peers",
    "/api/nodes/active",
    "/api/mempool",
    "/api/header",
    "/api/headers",
    "/api/proof",
    "/api/checkpoints",
];
/// Extra read-only endpoints unlocked by `--public-api` for payment wallets.
/// They expose chain history and account balances but never node control.
const PUBLIC_PAYMENT_GET: [&str; 6] = [
    "/api/block",
    "/api/manifest",
    "/api/balance",
    "/api/activity",
    "/api/help",
    "/api/template",
];

#[derive(Default)]
struct RateWindow {
    started: Option<Instant>,
    count: u32,
}

pub type NotifyTx = Arc<dyn Fn(Transaction) + Send + Sync>;
pub type NotifyBlock = Arc<dyn Fn(Block) + Send + Sync>;
pub type NotifyPeer = Arc<dyn Fn(PeerRecord) + Send + Sync>;
/// Live active-node directory snapshot supplied by the P2P service.
pub type ActiveNodesProvider = Arc<dyn Fn() -> Value + Send + Sync>;

/// Use an explicit token when supplied; otherwise read or create a random
/// 256-bit token in the node data directory. The file is mode 0600 on Unix.
pub fn resolve_rpc_token(data_dir: &Path, explicit: Option<&str>) -> Result<String> {
    if let Some(token) = explicit {
        let token = token.trim();
        if token.is_empty() {
            bail!("RPC token cannot be empty");
        }
        return Ok(token.to_string());
    }
    fs::create_dir_all(data_dir).with_context(|| format!("creating {}", data_dir.display()))?;
    let path = data_dir.join(RPC_TOKEN_FILE);
    if path.exists() {
        let token =
            fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
        let token = token.trim().to_string();
        if !token.is_empty() {
            return Ok(token);
        }
        bail!("empty RPC token in {}", path.display());
    }
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    let token = hex::encode(bytes);
    fs::write(&path, format!("{token}\n"))
        .with_context(|| format!("writing {}", path.display()))?;
    restrict_token_file(&path)?;
    Ok(token)
}

#[cfg(unix)]
fn restrict_token_file(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
        .with_context(|| format!("securing {}", path.display()))
}

#[cfg(not(unix))]
fn restrict_token_file(_path: &Path) -> Result<()> {
    Ok(())
}

#[derive(Clone)]
pub struct RpcContext {
    pub chain: Arc<Mutex<Chain>>,
    pub peers: Arc<Mutex<PeerStore>>,
    pub mempool: Arc<Mutex<Vec<Transaction>>>,
    pub onion: String,
    pub onion_port: u16,
    pub identity_public: String,
    pub endpoint: Option<String>,
    pub clearnet: Option<String>,
    pub seeds_path: Option<PathBuf>,
    pub default_seeds_path: Option<PathBuf>,
    token: String,
    /// When true, chain reads and signed transaction submission work without
    /// the bearer token. Node-control endpoints stay authenticated.
    public_api: bool,
    /// When true, this node is isolated from P2P sync (no outbound peers and
    /// no gossip accepted) and serves its local chain over RPC only.
    peers_paused: Arc<AtomicBool>,
    peers_paused_path: Option<PathBuf>,
    /// Set of completed P2P handshakes, so status reports live connections
    /// rather than the number of known address hints.
    connected_peers: Option<Arc<Mutex<HashSet<String>>>>,
    public_tx_rate: Arc<Mutex<HashMap<IpAddr, RateWindow>>>,
    public_read_rate: Arc<Mutex<HashMap<IpAddr, RateWindow>>>,
    on_tx: NotifyTx,
    on_block: NotifyBlock,
    on_peer: NotifyPeer,
    active_nodes: ActiveNodesProvider,
}

impl RpcContext {
    pub fn new(
        chain: Arc<Mutex<Chain>>,
        peers: Arc<Mutex<PeerStore>>,
        mempool: Arc<Mutex<Vec<Transaction>>>,
        onion: String,
        onion_port: u16,
        identity_public: String,
    ) -> Self {
        Self {
            chain,
            peers,
            mempool,
            onion,
            onion_port,
            identity_public,
            endpoint: None,
            clearnet: None,
            seeds_path: None,
            default_seeds_path: None,
            token: String::new(),
            public_api: false,
            peers_paused: Arc::new(AtomicBool::new(false)),
            peers_paused_path: None,
            connected_peers: None,
            public_tx_rate: Arc::new(Mutex::new(HashMap::new())),
            public_read_rate: Arc::new(Mutex::new(HashMap::new())),
            on_tx: Arc::new(|_| {}),
            on_block: Arc::new(|_| {}),
            on_peer: Arc::new(|_| {}),
            active_nodes: Arc::new(|| {
                json!({
                    "window_seconds": 300,
                    "count": 0,
                    "nodes": [],
                })
            }),
        }
    }

    pub fn with_seeds(mut self, path: impl Into<PathBuf>) -> Self {
        self.seeds_path = Some(path.into());
        self
    }

    pub fn with_default_seeds(mut self, path: impl Into<PathBuf>) -> Self {
        self.default_seeds_path = Some(path.into());
        self
    }

    pub fn with_endpoint(mut self, endpoint: impl Into<String>) -> Self {
        self.endpoint = Some(endpoint.into());
        self
    }

    pub fn with_clearnet(mut self, endpoint: impl Into<String>) -> Self {
        self.clearnet = Some(endpoint.into());
        self
    }

    pub fn with_token(mut self, token: impl Into<String>) -> Self {
        self.token = token.into();
        self
    }

    /// Expose payment-wallet reads and `POST /api/tx` without the bearer
    /// token. Intended for a node behind a TLS reverse proxy; administrative
    /// endpoints still require the token.
    pub fn with_public_api(mut self, public: bool) -> Self {
        self.public_api = public;
        self
    }

    /// Share the P2P pause switch with the node's connection loop and persist
    /// it in the node data directory so an admin isolation survives a restart.
    pub fn with_peers_paused(mut self, paused: Arc<AtomicBool>, path: impl Into<PathBuf>) -> Self {
        self.peers_paused = paused;
        self.peers_paused_path = Some(path.into());
        self
    }

    pub fn with_connected_peers(mut self, keys: Arc<Mutex<HashSet<String>>>) -> Self {
        self.connected_peers = Some(keys);
        self
    }

    /// Fixed one-minute window per source IP. Returns false when the caller
    /// has exceeded `limit` public requests in the current window.
    fn allow_public_request(
        windows: &Mutex<HashMap<IpAddr, RateWindow>>,
        peer: Option<IpAddr>,
        limit: u32,
    ) -> bool {
        let Some(peer) = peer else {
            return false;
        };
        let now = Instant::now();
        let mut windows = windows.lock().unwrap();
        if windows.len() > 4096 {
            windows.retain(|_, window| {
                window
                    .started
                    .is_none_or(|start| now.duration_since(start) < Duration::from_secs(120))
            });
        }
        let window = windows.entry(peer).or_default();
        match window.started {
            Some(start) if now.duration_since(start) < Duration::from_secs(60) => {
                if window.count >= limit {
                    return false;
                }
                window.count += 1;
            }
            _ => {
                window.started = Some(now);
                window.count = 1;
            }
        }
        true
    }

    fn allow_public_tx(&self, peer: Option<IpAddr>) -> bool {
        if !self.public_api {
            return true;
        }
        Self::allow_public_request(&self.public_tx_rate, peer, PUBLIC_TX_PER_MINUTE)
    }

    fn allow_public_read(&self, peer: Option<IpAddr>) -> bool {
        if !self.public_api {
            return true;
        }
        Self::allow_public_request(&self.public_read_rate, peer, PUBLIC_READ_PER_MINUTE)
    }

    pub fn with_callbacks(
        mut self,
        on_tx: NotifyTx,
        on_block: NotifyBlock,
        on_peer: NotifyPeer,
    ) -> Self {
        self.on_tx = on_tx;
        self.on_block = on_block;
        self.on_peer = on_peer;
        self
    }

    pub fn with_active_nodes(mut self, provider: ActiveNodesProvider) -> Self {
        self.active_nodes = provider;
        self
    }
}

/// Bind the RPC listener synchronously so a bad address or port conflict
/// fails node startup instead of leaving a headless P2P-only process.
pub fn bind_rpc(context: &RpcContext, address: &str) -> Result<TcpListener> {
    if context.token.is_empty() {
        bail!("RPC token is required; pass --rpc-token or keep rpc-token in the data directory");
    }
    let listener = TcpListener::bind(address)?;
    if context.public_api {
        tracing::info!(
            "RPC listening on http://{address} (public payment API enabled; admin endpoints still require the token)"
        );
    } else {
        tracing::info!("authenticated RPC listening on http://{address}");
    }
    Ok(listener)
}

pub fn serve(context: RpcContext, address: &str) -> Result<()> {
    let listener = bind_rpc(&context, address)?;
    serve_bound(context, listener)
}

pub fn serve_bound(context: RpcContext, listener: TcpListener) -> Result<()> {
    for stream in listener.incoming() {
        match stream {
            Ok(stream) => {
                let context = context.clone();
                thread::spawn(move || {
                    if let Err(error) = handle_stream(stream, context) {
                        tracing::warn!("RPC request failed: {error:#}");
                    }
                });
            }
            Err(error) => tracing::warn!("RPC accept failed: {error}"),
        }
    }
    Ok(())
}

fn handle_stream(stream: TcpStream, context: RpcContext) -> Result<()> {
    let peer = stream.peer_addr().ok().map(|address| address.ip());
    let mut reader = BufReader::new(stream);
    let mut request_line = String::new();
    reader.read_line(&mut request_line)?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("GET").to_string();
    let target = parts.next().unwrap_or("/").to_string();
    let (path, query) = target.split_once('?').unwrap_or((&target, ""));

    let mut headers = HashMap::new();
    let mut content_length = 0usize;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let name = name.trim().to_ascii_lowercase();
        let value = value.trim().to_string();
        if name == "content-length" {
            content_length = value.parse().unwrap_or(0);
        }
        headers.insert(name, value);
    }

    let cors = context.public_api;
    if method == "OPTIONS" && cors {
        write_response(reader.get_mut(), 204, "text/plain", "", true)?;
        return Ok(());
    }
    let authenticated = token_matches(&context, &headers);
    if requires_token(context.public_api, &method, path) && !authenticated {
        write_response(
            reader.get_mut(),
            401,
            "application/json",
            &json!({ "error": "RPC token required or invalid" }).to_string(),
            cors,
        )?;
        return Ok(());
    }
    // Only trust a forwarding header when the direct peer is the local reverse
    // proxy. A direct remote caller cannot spoof its way out of the limit.
    let rate_peer = if peer.is_some_and(|address| address.is_loopback()) {
        forwarded_ip(&headers).or(peer)
    } else {
        peer
    };
    // The public submission budget protects the permissionless endpoints from
    // remote spam. Local miners authenticate with the RPC token and must not be
    // throttled while difficulty is still climbing.
    if context.public_api
        && !authenticated
        && method == "POST"
        && (path == "/api/tx" || path == "/api/block")
        && !context.allow_public_tx(rate_peer)
    {
        write_response(
            reader.get_mut(),
            429,
            "application/json",
            &json!({ "error": "too many public submissions; retry in a minute" }).to_string(),
            cors,
        )?;
        return Ok(());
    }
    if context.public_api
        && !authenticated
        && method == "GET"
        && !context.allow_public_read(rate_peer)
    {
        write_response(
            reader.get_mut(),
            429,
            "application/json",
            &json!({ "error": "too many public requests; retry in a minute" }).to_string(),
            cors,
        )?;
        return Ok(());
    }
    if content_length > 16 * 1024 * 1024 {
        bail!("request body too large");
    }
    let mut body = vec![0u8; content_length];
    reader.read_exact(&mut body)?;

    let (status, content_type, payload) = route(&context, &method, path, query, &body);
    write_response(
        reader.get_mut(),
        status,
        content_type,
        &payload,
        context.public_api,
    )
}

fn requires_token(public_api: bool, method: &str, path: &str) -> bool {
    if !path.starts_with("/api/") {
        return false;
    }
    if public_api {
        if method == "GET" && (PUBLIC_GET.contains(&path) || PUBLIC_PAYMENT_GET.contains(&path)) {
            return false;
        }
        if method == "POST" && (path == "/api/tx" || path == "/api/block" || path == "/api/fee") {
            return false;
        }
    }
    method != "GET" || !PUBLIC_GET.contains(&path)
}

/// Client address supplied by a local TLS reverse proxy. Caddy and nginx both
/// emit `X-Forwarded-For`; `X-Real-IP` is accepted as a fallback.
fn forwarded_ip(headers: &HashMap<String, String>) -> Option<IpAddr> {
    if let Some(value) = headers.get("x-forwarded-for")
        && let Some(first) = value.split(',').next()
        && let Ok(address) = first.trim().parse()
    {
        return Some(address);
    }
    headers.get("x-real-ip")?.trim().parse().ok()
}

fn token_matches(context: &RpcContext, headers: &HashMap<String, String>) -> bool {
    let supplied = headers
        .get("authorization")
        .and_then(|value| {
            value
                .strip_prefix("Bearer ")
                .or_else(|| value.strip_prefix("bearer "))
        })
        .or_else(|| headers.get("x-svc-token").map(String::as_str));
    supplied == Some(context.token.as_str())
}

fn write_response(
    stream: &mut TcpStream,
    status: u16,
    content_type: &str,
    payload: &str,
    cors: bool,
) -> Result<()> {
    let reason = match status {
        200 => "OK",
        204 => "No Content",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        405 => "Method Not Allowed",
        429 => "Too Many Requests",
        _ => "Internal Server Error",
    };
    let cors_headers = if cors {
        "Access-Control-Allow-Origin: *\r\nAccess-Control-Allow-Headers: Content-Type, Authorization, X-SVC-Token\r\nAccess-Control-Allow-Methods: GET, POST, OPTIONS\r\n"
    } else {
        ""
    };
    let response = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n{cors_headers}Connection: close\r\n\r\n{payload}",
        payload.len()
    );
    stream.write_all(response.as_bytes())?;
    Ok(())
}

fn route(
    context: &RpcContext,
    method: &str,
    path: &str,
    query: &str,
    body: &[u8],
) -> (u16, &'static str, String) {
    let result = match (method, path) {
        ("GET", "/" | "/index.html") => {
            return (
                200,
                "text/html; charset=utf-8",
                include_str!("../../web/index.html").into(),
            );
        }
        ("GET", "/style.css") => {
            return (
                200,
                "text/css; charset=utf-8",
                include_str!("../../web/style.css").into(),
            );
        }
        ("GET", "/app.js") => {
            return (
                200,
                "text/javascript; charset=utf-8",
                include_str!("../../web/app.js").into(),
            );
        }
        ("GET", "/api/health") => Ok(json!({
            "ok": true,
            "network": tx::NETWORK,
            "protocol": PROTOCOL_VERSION,
            "height": context.chain.lock().unwrap().height(),
        })),
        ("GET", "/api/status") => status_json(context),
        ("GET", "/api/tip") => tip_json(context),
        ("GET", "/api/manifest") => Ok(json!(context.chain.lock().unwrap().manifest())),
        ("GET", "/api/peers") => peer_list_json(context.peers.lock().unwrap().records()),
        ("GET", "/api/nodes/active") => Ok((context.active_nodes)()),
        ("GET", "/api/peers/status") => Ok(json!({
            "peers": context.peers.lock().unwrap().len(),
            "connected": context
                .connected_peers
                .as_ref()
                .map(|keys| keys.lock().unwrap().len())
                .unwrap_or(0),
            "paused": context.peers_paused.load(Ordering::Relaxed),
        })),
        ("POST", "/api/peers/clear") => pause_peers(context),
        ("POST", "/api/peers/resume") => resume_peers(context),
        ("GET", "/api/identity") => identity_json(context),

        ("GET", "/api/seeds") => seeds_json(context),
        ("GET", "/api/mempool") => mempool_json(context),
        ("GET", "/api/template") => template_json(context, query),
        ("GET", "/api/blocks") => blocks_json(context, query),
        ("GET", "/api/chain") => {
            return match chain_jsonl(context, query) {
                Ok(payload) => (200, "application/x-ndjson; charset=utf-8", payload),
                Err(error) => (
                    400,
                    "application/json",
                    json!({ "error": error.to_string() }).to_string(),
                ),
            };
        }
        ("GET", "/api/block") => block_json(context, query),
        ("GET", "/api/header") => header_json(context, query),
        ("GET", "/api/headers") => headers_json(context, query),
        ("GET", "/api/proof") => proof_json(context, query),
        ("GET", "/api/checkpoints") => checkpoints_json(),
        ("GET", "/api/balance") => balance_json(context, query),
        ("GET", "/api/activity") => activity_json(context, query),
        ("POST", "/api/fee") => fee_json(context, body),
        ("POST", "/api/tx") => submit_tx(context, body),
        ("POST", "/api/block") => submit_block(context, body),
        ("POST", "/api/peers") => add_peer(context, body),
        ("GET", "/api/help") => Ok(help_json()),
        (_, _) => Err(anyhow!("not found")),
    };
    match result {
        Ok(value) => (200, "application/json", value.to_string()),
        Err(error) => (
            400,
            "application/json",
            json!({ "error": error.to_string() }).to_string(),
        ),
    }
}

fn self_record(context: &RpcContext) -> Result<PeerRecord> {
    match &context.endpoint {
        Some(endpoint) => Ok(PeerRecord::new(
            seeds::parse_endpoint(endpoint)?,
            0,
            String::new(),
        )),
        None => Ok(PeerRecord::new(
            PeerEndpoint::onion(&context.onion, context.onion_port)?,
            0,
            String::new(),
        )),
    }
}

fn peer_json(record: &PeerRecord) -> Result<Value> {
    let mut value = serde_json::to_value(record)?;
    value["endpoint"] = json!(record.endpoint());
    value["transport"] = json!(record.transport());
    Ok(value)
}

fn peer_list_json(records: Vec<PeerRecord>) -> Result<Value> {
    records.iter().map(peer_json).collect()
}

fn status_json(context: &RpcContext) -> Result<Value> {
    let self_record = self_record(context)?;
    let chain = context.chain.lock().unwrap();
    Ok(json!({
        "network": tx::NETWORK,
        "protocol": PROTOCOL_VERSION,
        "endpoint": context.endpoint.clone().unwrap_or_else(|| self_record.endpoint()),
        "onion": context.onion,
        "onion_port": context.onion_port,
        "clearnet": context.clearnet,
        "height": chain.height(),
        "tip": chain.tip().hash_hex(),
        "bits": difficulty_bits(&chain.tip().target),
        "next_bits": difficulty_bits(&chain.expected_target()),
        "difficulty": difficulty(&chain.tip().target),
        "next_difficulty": difficulty(&chain.expected_target()),
        "target": hex::encode(chain.tip().target),
        "next_target": hex::encode(chain.expected_target()),
        "genesis": chain.blocks[0].hash_hex(),
        "pieces": chain.blocks.len(),
        "peers": context.peers.lock().unwrap().len(),
        "connected_peers": context
            .connected_peers
            .as_ref()
            .map(|keys| keys.lock().unwrap().len())
            .unwrap_or(0),
        "p2p_paused": context.peers_paused.load(Ordering::Relaxed),
        "fee_policy": "congestion_to_block_miner",
        "min_relay_feerate_per_kvb": tx::MIN_RELAY_FEE_RATE_PER_KVB,
        "min_relay_feerate_sat_per_vb": (tx::MIN_RELAY_FEE_RATE_PER_KVB as f64) / 1000.0,
        "fee_rate_per_byte": tx::MIN_RELAY_FEE_RATE_PER_KVB, // compat alias (units/kvB)
        "max_supply": tx::MAX_SUPPLY,
        "max_supply_svc": tx::MAX_SUPPLY / tx::COIN,
        "mempool": context.mempool.lock().unwrap().len(),
        "version": env!("CARGO_PKG_VERSION"),
    }))
}

fn identity_json(context: &RpcContext) -> Result<Value> {
    let record = self_record(context)?;
    Ok(json!({
        "onion": context.onion,
        "port": record.port,
        "endpoint": record.endpoint(),
        "transport": record.transport(),
        "clearnet": context.clearnet,
        "public_key": context.identity_public,
    }))
}

fn seeds_json(context: &RpcContext) -> Result<Value> {
    let mut seeds = match &context.seeds_path {
        Some(path) => seeds::load(path)?,
        None => Vec::new(),
    };
    if let Some(path) = &context.default_seeds_path {
        for endpoint in seeds::load(path)? {
            if !seeds.contains(&endpoint) {
                seeds.push(endpoint);
            }
        }
    }
    Ok(json!(seeds))
}

fn tip_json(context: &RpcContext) -> Result<Value> {
    let chain = context.chain.lock().unwrap();
    Ok(json!({
        "height": chain.height(),
        "hash": chain.tip().hash_hex(),
        "bits": difficulty_bits(&chain.tip().target),
        "next_bits": difficulty_bits(&chain.expected_target()),
        "difficulty": difficulty(&chain.tip().target),
        "next_difficulty": difficulty(&chain.expected_target()),
        "target": hex::encode(chain.tip().target),
        "next_target": hex::encode(chain.expected_target()),
        "timestamp": chain.tip().timestamp,
    }))
}

fn mempool_json(context: &RpcContext) -> Result<Value> {
    let mempool = context.mempool.lock().unwrap();
    let mut items = Vec::with_capacity(mempool.len());
    for tx in mempool.iter() {
        let mut value = serde_json::to_value(tx)?;
        // Transaction ids are computed, not stored in the transaction itself.
        value["id"] = json!(tx.id_hex());
        items.push(value);
    }
    Ok(json!(items))
}

fn template_json(context: &RpcContext, query: &str) -> Result<Value> {
    let miner = query_param(query, "miner").ok_or_else(|| anyhow!("missing miner"))?;
    let chain = context.chain.lock().unwrap();
    let mempool = context.mempool.lock().unwrap();
    let template = chain.template(miner, &mempool, now())?;
    Ok(json!(template))
}

fn blocks_json(context: &RpcContext, query: &str) -> Result<Value> {
    let from: u64 = query_param(query, "from")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let count: usize = query_param(query, "count")
        .and_then(|v| v.parse().ok())
        .unwrap_or(50)
        .min(500);
    let chain = context.chain.lock().unwrap();
    let blocks: Vec<Value> = chain
        .blocks
        .iter()
        .skip(from as usize)
        .take(count)
        .map(|block| {
            json!({
                "index": block.index,
                "hash": block.hash_hex(),
                "timestamp": block.timestamp,
                "txs": block.transactions.len(),
                "miner": block.miner,
            })
        })
        .collect();
    Ok(json!(blocks))
}

fn block_json(context: &RpcContext, query: &str) -> Result<Value> {
    let index: u64 = query_param(query, "index")
        .and_then(|v| v.parse().ok())
        .ok_or_else(|| anyhow!("missing index"))?;
    let chain = context.chain.lock().unwrap();
    let block = chain.block(index).ok_or_else(|| anyhow!("unknown block"))?;
    Ok(json!(block))
}

fn header_json(context: &RpcContext, query: &str) -> Result<Value> {
    let index: u64 = query_param(query, "index")
        .and_then(|v| v.parse().ok())
        .ok_or_else(|| anyhow!("missing index"))?;
    let chain = context.chain.lock().unwrap();
    let block = chain.block(index).ok_or_else(|| anyhow!("unknown block"))?;
    Ok(serde_json::to_value(Header::from_block(block))?)
}

fn headers_json(context: &RpcContext, query: &str) -> Result<Value> {
    let from: u64 = query_param(query, "from")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let count: usize = query_param(query, "count")
        .and_then(|v| v.parse().ok())
        .unwrap_or(100)
        .min(1000);
    let chain = context.chain.lock().unwrap();
    let headers = chain
        .blocks
        .iter()
        .skip(from as usize)
        .take(count.max(1))
        .map(Header::from_block)
        .map(serde_json::to_value)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(json!(headers))
}

fn proof_json(context: &RpcContext, query: &str) -> Result<Value> {
    let txid = query_param(query, "txid").ok_or_else(|| anyhow!("missing txid"))?;
    let wanted: Hash = crate::core::hash::from_hex(txid)?;
    let chain = context.chain.lock().unwrap();
    for block in &chain.blocks {
        for (index, tx) in block.transactions.iter().enumerate() {
            if tx.id() == wanted {
                let proof = TxProof::from_block(block, index)
                    .ok_or_else(|| anyhow!("transaction proof unavailable"))?;
                return Ok(serde_json::to_value(proof)?);
            }
        }
    }
    bail!("unknown transaction id")
}

fn checkpoints_json() -> Result<Value> {
    Ok(json!(
        CHECKPOINTS
            .iter()
            .map(|(height, hash)| json!({ "height": height, "hash": hash }))
            .collect::<Vec<_>>()
    ))
}

/// Export the canonical chain as JSON Lines, one block per line.
///
/// The output matches the on-disk `chain.jsonl` format exactly, so a backup can
/// be validated by replaying it and then dropped into a fresh data directory.
fn chain_jsonl(context: &RpcContext, query: &str) -> Result<String> {
    let from: usize = query_param(query, "from")
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    let chain = context.chain.lock().unwrap();
    let mut payload = String::new();
    for block in chain.blocks.iter().skip(from) {
        payload.push_str(&serde_json::to_string(block)?);
        payload.push('\n');
    }
    Ok(payload)
}

/// Next usable nonce for an address: after the highest pending nonce, not just
/// the last confirmed one. This lets the GUI send several transactions before
/// the next block is mined.
fn next_nonce(address: &str, confirmed: u64, mempool: &[Transaction]) -> u64 {
    mempool
        .iter()
        .filter(|tx| tx.from == address)
        .map(|tx| tx.nonce.saturating_add(1))
        .fold(confirmed, u64::max)
}

fn balance_json(context: &RpcContext, query: &str) -> Result<Value> {
    let address = query_param(query, "address").ok_or_else(|| anyhow!("missing address"))?;
    let chain = context.chain.lock().unwrap();
    let account = chain.accounts.get(address).cloned().unwrap_or_default();
    drop(chain);
    let pending_nonce = {
        let mempool = context.mempool.lock().unwrap();
        next_nonce(address, account.nonce, &mempool)
    };
    Ok(json!({
        "address": address,
        "balance": account.balance,
        "nonce": account.nonce,
        "pending_nonce": pending_nonce,
        "fee_policy": "congestion_to_block_miner",
        "min_relay_feerate_per_kvb": tx::MIN_RELAY_FEE_RATE_PER_KVB,
        "min_relay_feerate_sat_per_vb": (tx::MIN_RELAY_FEE_RATE_PER_KVB as f64) / 1000.0,
        "fee_rate_per_byte": tx::MIN_RELAY_FEE_RATE_PER_KVB, // compat alias (units/kvB)
    }))
}

/// Confirmed and pending transactions involving any of the requested addresses
/// (`address=svc1…,svc1…`), newest first. Used by the GUI to sync wallet history.
fn activity_json(context: &RpcContext, query: &str) -> Result<Value> {
    let addresses: Vec<&str> = query_param(query, "address")
        .unwrap_or_default()
        .split(',')
        .filter(|address| !address.is_empty())
        .collect();
    let relevant = |tx: &Transaction| {
        addresses
            .iter()
            .any(|address| *address == tx.from || *address == tx.to)
    };
    let mut activity = Vec::new();
    let chain = context.chain.lock().unwrap();
    for block in chain.blocks.iter().rev() {
        for tx in block.transactions.iter().filter(|tx| relevant(tx)) {
            activity.push(json!({
                "block": block.index,
                "id": tx.id_hex(),
                "from": tx.from,
                "to": tx.to,
                "amount": tx.amount,
                "fee": tx.fee,
                "nonce": tx.nonce,
                "timestamp": tx.timestamp,
                "coinbase": tx.is_coinbase(),
                "pending": false,
            }));
        }
    }
    drop(chain);
    for tx in context
        .mempool
        .lock()
        .unwrap()
        .iter()
        .filter(|tx| relevant(tx))
    {
        activity.push(json!({
            "block": null,
            "id": tx.id_hex(),
            "from": tx.from,
            "to": tx.to,
            "amount": tx.amount,
            "fee": tx.fee,
            "nonce": tx.nonce,
            "timestamp": tx.timestamp,
            "coinbase": false,
            "pending": true,
        }));
    }
    Ok(json!(activity))
}

/// Bitcoin-style fee quote: the caller sends transaction fields (fee/signature
/// may be empty). The node estimates a congestion-based fee rate from mempool
/// state (like Bitcoin's fee estimation), with a 0.1-sat/vbyte minimum floor.
/// `target_blocks` (default 1) selects the confirmation horizon.
fn fee_json(context: &RpcContext, body: &[u8]) -> Result<Value> {
    let mut tx: Transaction = serde_json::from_slice(body)?;
    if !tx::is_valid_address(&tx.from) || !tx::is_valid_address(&tx.to) {
        bail!("invalid sender or recipient address");
    }
    if tx.public_key.len() != 134 {
        bail!("public_key must be a compressed P-521 key");
    }
    tx.fee = 0;
    tx.signature.clear();
    let mempool = context.mempool.lock().unwrap().clone();
    let target_blocks: u64 = 1;
    let rate = tx::estimate_feerate_per_kvb(&mempool, target_blocks);
    let fee = tx::fee_for_rate(&tx, rate);
    let min_fee = tx::min_fee_for_tx(&tx);
    tx.fee = fee;
    Ok(json!({
        "fee": fee,
        "min_fee": min_fee,
        "size": tx::serialized_size(&tx),
        "feerate_per_kvb": rate,
        "feerate_sat_per_vb": (rate as f64) / 1000.0,
        "min_feerate_per_kvb": tx::MIN_RELAY_FEE_RATE_PER_KVB,
        "target_blocks": target_blocks,
        "mempool_txs": mempool.len(),
        "fee_policy": "congestion_to_block_miner",
        "fee_rate_per_byte": tx::MIN_RELAY_FEE_RATE_PER_KVB
    }))
}

fn submit_tx(context: &RpcContext, body: &[u8]) -> Result<Value> {
    let tx: Transaction = serde_json::from_slice(body)?;
    check_transfer(&tx)?;
    let account = {
        let chain = context.chain.lock().unwrap();
        chain.accounts.get(&tx.from).cloned().unwrap_or_default()
    };
    let mut mempool = context.mempool.lock().unwrap();
    if mempool.iter().any(|existing| existing.id() == tx.id()) {
        return Ok(json!({ "ok": true, "id": tx.id_hex(), "duplicate": true }));
    }
    // Pending spends with lower nonces from the same sender are already
    // reserved, so do not let a second transaction spend them again.
    let committed: u64 = mempool
        .iter()
        .filter(|existing| existing.from == tx.from && existing.nonce < tx.nonce)
        .map(|existing| existing.amount.saturating_add(existing.fee))
        .sum();
    let needed = committed.saturating_add(tx.amount).saturating_add(tx.fee);
    if account.balance < needed {
        bail!("insufficient balance including pending sends");
    }
    // A transaction at the current pending nonce can be replaced by a higher
    // fee (replace-by-fee); otherwise nonces must be sequential with no gaps.
    let replacement = mempool
        .iter()
        .position(|existing| existing.from == tx.from && existing.nonce == tx.nonce);
    if let Some(index) = replacement {
        if tx.fee <= mempool[index].fee {
            bail!(
                "nonce {} already pending; replacement requires a higher fee",
                tx.nonce
            );
        }
        mempool.remove(index);
    } else if tx.nonce != next_nonce(&tx.from, account.nonce, &mempool) {
        bail!(
            "nonce {} does not match next pending nonce {}",
            tx.nonce,
            next_nonce(&tx.from, account.nonce, &mempool)
        );
    }
    if mempool.len() >= MAX_MEMPOOL {
        bail!("mempool is full");
    }
    mempool.push(tx.clone());
    drop(mempool);
    (context.on_tx)(tx.clone());
    Ok(json!({ "ok": true, "id": tx.id_hex() }))
}

fn submit_block(context: &RpcContext, body: &[u8]) -> Result<Value> {
    let block: Block = serde_json::from_slice(body)?;
    {
        let mut chain = context.chain.lock().unwrap();
        chain.push(block.clone(), now(), true)?;
    }
    let mut mempool = context.mempool.lock().unwrap();
    mempool.retain(|tx| {
        !block
            .transactions
            .iter()
            .any(|included| included.id() == tx.id())
    });
    drop(mempool);
    (context.on_block)(block.clone());
    Ok(json!({ "ok": true, "height": block.index, "hash": block.hash_hex() }))
}

fn add_peer(context: &RpcContext, body: &[u8]) -> Result<Value> {
    let payload: Value = serde_json::from_slice(body)?;
    let endpoint = payload
        .get("endpoint")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("missing endpoint"))?;
    let parsed = parse_endpoint(endpoint)?;
    if let Some(path) = &context.seeds_path {
        seeds::append(path, endpoint)?;
    }
    let chain = context.chain.lock().unwrap();
    let record = PeerRecord::new(parsed, chain.height(), chain.tip().hash_hex());
    drop(chain);
    let is_new = context.peers.lock().unwrap().upsert(record.clone());
    (context.on_peer)(record);
    Ok(json!({ "ok": true, "message": if is_new { "peer added" } else { "peer already known" } }))
}

/// Pause P2P sync without destroying the peer roster or seeds, so `resume`
/// immediately reconnects and catches up. The peer roster can no longer be
/// wiped over RPC: destructive resets require filesystem access to the data
/// directory. Token-only even when `--public-api` is enabled.
fn pause_peers(context: &RpcContext) -> Result<Value> {
    // Persist the pause marker first so a restart keeps the paused state.
    if let Some(path) = &context.peers_paused_path {
        let temporary = path.with_extension("paused.tmp");
        fs::write(&temporary, "paused\n")?;
        fs::rename(&temporary, path)?;
    }
    context.peers_paused.store(true, Ordering::Relaxed);
    let peers = context.peers.lock().unwrap().len();
    Ok(json!({
        "ok": true,
        "peers": peers,
        "paused": true,
        "message": "P2P sync paused; peer roster and seeds preserved (use POST /api/peers/resume to reconnect)"
    }))
}

fn resume_peers(context: &RpcContext) -> Result<Value> {
    if let Some(path) = &context.peers_paused_path
        && path.exists()
    {
        fs::remove_file(path)?;
    }
    context.peers_paused.store(false, Ordering::Relaxed);
    // Immediately redial known peers and seed files rather than waiting for
    // the next maintenance pass. Seeds are included so Resume reconnects even
    // after a destructive wipe or on a bootstrap node with an empty roster.
    let mut redial = context.peers.lock().unwrap().best(24);
    let mut seen: std::collections::HashSet<String> =
        redial.iter().map(|record| record.endpoint()).collect();
    let mut seed_endpoints = Vec::new();
    for path in [&context.seeds_path, &context.default_seeds_path]
        .into_iter()
        .flatten()
    {
        seed_endpoints.extend(seeds::load(path)?);
    }
    let (height, tip) = {
        let chain = context.chain.lock().unwrap();
        (chain.height(), chain.tip().hash_hex())
    };
    for endpoint in seed_endpoints {
        if seen.insert(endpoint.clone())
            && let Ok(parsed) = parse_endpoint(&endpoint)
        {
            redial.push(PeerRecord::new(parsed, height, tip.clone()));
        }
    }
    let count = redial.len();
    for record in redial {
        (context.on_peer)(record);
    }
    Ok(json!({ "ok": true, "paused": false, "redialing": count }))
}

pub fn parse_endpoint(endpoint: &str) -> Result<PeerEndpoint> {
    seeds::parse_endpoint(endpoint)
}

fn help_json() -> Value {
    json!({
        "endpoints": [
            "GET /api/health", "GET /api/status", "GET /api/tip", "GET /api/manifest",
            "GET /api/blocks?from=0&count=50", "GET /api/block?index=1",
            "GET /api/header?index=1", "GET /api/headers?from=0&count=100",
            "GET /api/proof?txid=<128 hex chars>", "GET /api/checkpoints",
            "GET /api/chain?from=0 (full chain as JSONL; drop the response into <data-dir>/chain.jsonl)",
            "GET /api/peers", "GET /api/peers/status", "GET /api/identity", "GET /api/seeds",
            "GET /api/mempool", "GET /api/balance?address=svc1… (balance, nonce, pending_nonce, fee_policy, min_relay_feerate_per_kvb)",
            "GET /api/activity?address=svc1…,svc1…",
            "POST /api/fee (transaction fields; returns the automatic size-based fee)",
            "POST /api/tx", "POST /api/block", "POST /api/peers {\"endpoint\":\"onion:80 | host:port\"}",
            "POST /api/peers/clear (non-destructive P2P pause)", "POST /api/peers/resume"
        ],
        "public_api": "SPV header/proof/checkpoint reads are always public. With --public-api: GET manifest/block/balance/activity/help/template and POST fee/tx/block work without a token; node-control endpoints still require it."
    })
}

fn query_param<'a>(query: &'a str, key: &str) -> Option<&'a str> {
    query.split('&').find_map(|part| {
        let (name, value) = part.split_once('=')?;
        (name == key).then_some(value)
    })
}

fn normalize_base(address: &str) -> String {
    let a = address.trim().trim_end_matches('/');
    if a.starts_with("http://") || a.starts_with("https://") {
        a.to_string()
    } else {
        format!("http://{a}")
    }
}

/// Parse a comma/whitespace-separated list of RPC endpoints.
pub fn parse_rpc_endpoints(input: &str) -> Vec<String> {
    let mut out = Vec::new();
    for part in input.split(|c: char| c == ',' || c.is_whitespace()) {
        let p = part.trim();
        if p.is_empty() {
            continue;
        }
        let base = normalize_base(p);
        if !out.contains(&base) {
            out.push(base);
        }
    }
    out
}

/// Synchronous HTTP/HTTPS client for the CLI binaries and the desktop GUI.
/// Accepts a single endpoint or a comma/whitespace-separated list. On failure
/// it fails over to the next endpoint. For GET requests it prefers a reachable
/// endpoint; for mutating POSTs it tries endpoints in order and returns the
/// first success.
pub fn call(
    address: &str,
    token: &str,
    method: &str,
    path: &str,
    body: Option<&str>,
) -> Result<Value> {
    for (_, value) in call_all(address, token, method, path, body) {
        if let Ok(value) = value {
            return Ok(value);
        }
    }
    bail!("all RPC endpoints failed")
}

/// Query every configured endpoint independently. Wallets use this to compare
/// tips instead of trusting one node's view of the chain.
pub fn call_all(
    address: &str,
    token: &str,
    method: &str,
    path: &str,
    body: Option<&str>,
) -> Vec<(String, Result<Value>)> {
    let endpoints = parse_rpc_endpoints(address);
    if endpoints.is_empty() {
        return vec![(String::new(), Err(anyhow!("no RPC endpoint configured")))];
    }
    let mut results = Vec::new();
    for base in &endpoints {
        results.push((base.clone(), call_one(base, token, method, path, body)));
    }
    results
}

/// Reusable HTTP agent with keep-alive connection pooling. Wallets make many
/// small RPC calls per poll, so sharing an agent avoids a fresh TLS handshake
/// for every header, balance and proof request.
pub fn http_agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(8))
        .timeout(Duration::from_secs(30))
        .build()
}

/// Query every configured endpoint with a shared agent.
pub fn call_agent_all(
    agent: &ureq::Agent,
    address: &str,
    token: &str,
    method: &str,
    path: &str,
    body: Option<&str>,
) -> Vec<(String, Result<Value>)> {
    let endpoints = parse_rpc_endpoints(address);
    if endpoints.is_empty() {
        return vec![(String::new(), Err(anyhow!("no RPC endpoint configured")))];
    }
    endpoints
        .into_iter()
        .map(|base| {
            let result = call_agent(agent, &base, token, method, path, body);
            (base, result)
        })
        .collect()
}

/// Perform one RPC call using a shared agent.
pub fn call_agent(
    agent: &ureq::Agent,
    base: &str,
    token: &str,
    method: &str,
    path: &str,
    body: Option<&str>,
) -> Result<Value> {
    let url = format!("{base}{path}");
    let mut request = agent.request(method, &url);
    if !token.is_empty() {
        request = request.set("Authorization", &format!("Bearer {token}"));
    }
    let response = match body {
        Some(payload) => request
            .set("Content-Type", "application/json")
            .send_string(payload),
        None => request.call(),
    };
    let response = match response {
        Ok(response) => response,
        Err(ureq::Error::Status(status, response)) => {
            let body = response.into_string().unwrap_or_default();
            bail!("node returned {status}: {body}");
        }
        Err(ureq::Error::Transport(error)) => {
            bail!("cannot reach node: {error}");
        }
    };
    let text = response.into_string()?;
    Ok(serde_json::from_str(&text)?)
}

fn call_one(
    base: &str,
    token: &str,
    method: &str,
    path: &str,
    body: Option<&str>,
) -> Result<Value> {
    call_agent(&http_agent(), base, token, method, path, body)
}

/// Fetch the full chain export (JSON Lines) from a running node (with failover).
///
/// The caller is responsible for validating the payload with
/// [`crate::core::chain::Chain::load`] before trusting it.
pub fn fetch_chain(address: &str) -> Result<String> {
    let endpoints = parse_rpc_endpoints(address);
    if endpoints.is_empty() {
        bail!("no RPC endpoint configured");
    }
    let mut errors = Vec::new();
    for base in &endpoints {
        let url = format!("{base}/api/chain");
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(8))
            .timeout(Duration::from_secs(300))
            .build();
        match agent.get(&url).call() {
            Ok(response) => match response.into_string() {
                Ok(text) => return Ok(text),
                Err(e) => errors.push(format!("{base}: {e}")),
            },
            Err(e) => errors.push(format!("{base}: {e}")),
        }
    }
    bail!("all RPC endpoints failed: {}", errors.join(" | "))
}

/// Best-effort: ask reachable endpoints for their known peers and return any
/// additional `http://host:9411`-style candidates as RPC endpoints is not
/// reliable (RPC ports differ). Instead return the active peer P2P endpoints
/// for display/bootstrapping.
pub fn discover_peers(address: &str, token: &str) -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(v) = call(address, token, "GET", "/api/peers", None)
        && let Some(arr) = v.as_array()
    {
        for p in arr {
            if let Some(ep) = p.get("endpoint").and_then(|x| x.as_str())
                && !out.iter().any(|known| known == ep)
            {
                out.push(ep.to_string());
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_parsing_accepts_onion_and_clearnet() {
        let onion = format!("{}.onion:80", "a".repeat(56));
        assert!(parse_endpoint(&onion).unwrap().is_onion());
        assert!(parse_endpoint("127.0.0.1:9401").unwrap().is_clearnet());
        assert!(parse_endpoint("bad host:80").is_err());
    }

    #[test]
    fn query_parameters_are_parsed() {
        assert_eq!(query_param("from=10&count=2", "count"), Some("2"));
        assert_eq!(query_param("from=10", "count"), None);
    }

    #[test]
    fn next_nonce_accounts_for_pending_transactions() {
        let from = format!("svc1{}", "a".repeat(128));
        let to = format!("svc1{}", "b".repeat(128));
        let tx = |nonce| -> Transaction {
            serde_json::from_value(json!({
                "from": from,
                "to": to,
                "amount": 1,
                "fee": 1,
                "nonce": nonce,
                "timestamp": 1,
                "public_key": "",
                "signature": "",
            }))
            .unwrap()
        };
        let mempool = vec![tx(4), tx(5)];
        assert_eq!(next_nonce(&from, 3, &mempool), 6);
        assert_eq!(next_nonce(&from, 7, &mempool), 7);
        assert_eq!(next_nonce(&to, 0, &mempool), 0);
    }

    #[test]
    fn activity_reports_confirmed_wallet_history() {
        let context = RpcContext::new(
            Arc::new(Mutex::new(Chain::new())),
            Arc::new(Mutex::new(PeerStore::new(None))),
            Arc::new(Mutex::new(Vec::new())),
            format!("{}.onion", "a".repeat(56)),
            80,
            "key".into(),
        );
        let address = crate::core::tx::genesis_address();
        let value = activity_json(&context, &format!("address={address}")).unwrap();
        let activity = value.as_array().unwrap();
        assert_eq!(activity.len(), 1, "genesis coinbase is wallet activity");
        assert_eq!(activity[0]["block"], 0);
        assert_eq!(activity[0]["coinbase"], true);
        assert_eq!(activity[0]["pending"], false);
    }

    #[test]
    fn dashboard_reads_are_public_but_state_changes_are_not() {
        assert!(!requires_token(false, "GET", "/api/health"));
        assert!(!requires_token(false, "GET", "/api/status"));
        assert!(!requires_token(false, "GET", "/api/mempool"));
        assert!(!requires_token(false, "GET", "/api/chain"));
        assert!(requires_token(false, "GET", "/api/balance"));
        assert!(requires_token(false, "POST", "/api/tx"));
        assert!(requires_token(false, "POST", "/api/peers"));
        assert!(!requires_token(false, "GET", "/app.js"));
    }

    #[test]
    fn chain_export_is_jsonl_matching_the_stored_chain() {
        let context = RpcContext::new(
            Arc::new(Mutex::new(Chain::new())),
            Arc::new(Mutex::new(PeerStore::new(None))),
            Arc::new(Mutex::new(Vec::new())),
            format!("{}.onion", "a".repeat(56)),
            80,
            "key".into(),
        );
        let (status, content_type, body) = route(&context, "GET", "/api/chain", "", &[]);
        assert_eq!(status, 200);
        assert!(content_type.starts_with("application/x-ndjson"));
        let lines: Vec<&str> = body.lines().collect();
        assert_eq!(lines.len(), 1);
        let block: Block = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(block, Chain::genesis());
        // `from` skips already-known blocks.
        let (status, _, body) = route(&context, "GET", "/api/chain", "from=1", &[]);
        assert_eq!(status, 200);
        assert!(body.is_empty());
    }

    #[test]
    fn public_api_unlocks_payment_wallet_routes_only() {
        assert!(!requires_token(true, "GET", "/api/balance"));
        assert!(!requires_token(true, "GET", "/api/activity"));
        assert!(!requires_token(true, "GET", "/api/blocks"));
        // Mining submissions are permissionless like P2P block relay; the node
        // still validates proof of work and chain linkage before accepting.
        assert!(!requires_token(true, "POST", "/api/block"));
        assert!(!requires_token(true, "POST", "/api/tx"));
        // Templates are read-only and allow the GUI to auto-mine to a local
        // wallet through the public node; node control stays authenticated.
        assert!(!requires_token(true, "GET", "/api/template"));
        // Node control remains authenticated even in public mode.
        assert!(requires_token(true, "POST", "/api/peers"));
        assert!(requires_token(true, "POST", "/api/peers/clear"));
        assert!(requires_token(true, "POST", "/api/peers/resume"));
        assert!(requires_token(true, "GET", "/api/peers/status"));
    }

    #[test]
    fn clearing_peers_empties_roster_seeds_and_pauses_p2p() {
        let dir = tempfile::tempdir().unwrap();
        let seeds_path = dir.path().join("seeds.txt");
        let default_seeds_path = dir.path().join("seeds.default.txt");
        fs::write(&seeds_path, "127.0.0.1:9411\n").unwrap();
        fs::write(&default_seeds_path, "127.0.0.1:9412\n").unwrap();
        let peers = Arc::new(Mutex::new(PeerStore::new(Some(
            dir.path().join("peers.json"),
        ))));
        let paused = Arc::new(AtomicBool::new(false));
        let context = RpcContext::new(
            Arc::new(Mutex::new(Chain::new())),
            peers.clone(),
            Arc::new(Mutex::new(Vec::new())),
            format!("{}.onion", "a".repeat(56)),
            80,
            "key".into(),
        )
        .with_seeds(&seeds_path)
        .with_default_seeds(&default_seeds_path)
        .with_peers_paused(paused.clone(), dir.path().join("p2p-paused"));
        let peer = PeerRecord::new(
            PeerEndpoint::clearnet("127.0.0.1", 9411).unwrap(),
            0,
            Chain::genesis().hash_hex(),
        );
        peers.lock().unwrap().upsert(peer);
        assert_eq!(peers.lock().unwrap().len(), 1);

        let result = pause_peers(&context).unwrap();
        assert_eq!(result["paused"], true);
        assert!(paused.load(Ordering::Relaxed));
        assert_eq!(peers.lock().unwrap().len(), 1);
        assert_eq!(seeds::load(&seeds_path).unwrap().len(), 1);
        assert_eq!(seeds::load(&default_seeds_path).unwrap().len(), 1);
        assert!(dir.path().join("p2p-paused").exists());

        let (status, _, body) = route(&context, "GET", "/api/peers/status", "", &[]);
        assert_eq!(status, 200);
        let status: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(status["paused"], true);
        assert_eq!(status["peers"], 1);

        resume_peers(&context).unwrap();
        assert!(!paused.load(Ordering::Relaxed));
        assert!(!dir.path().join("p2p-paused").exists());
        assert_eq!(peers.lock().unwrap().len(), 1);

        // The destructive wipe route was removed in 0.7.1.
        let (status, _, body) = route(&context, "POST", "/api/peers/wipe", "", &[]);
        assert_eq!(status, 400);
        assert!(body.contains("not found"));
        // Pausing again still preserves the roster and seed files.
        let result = pause_peers(&context).unwrap();
        assert_eq!(result["paused"], true);
        assert_eq!(peers.lock().unwrap().len(), 1);
        assert_eq!(seeds::load(&seeds_path).unwrap().len(), 1);
        assert_eq!(seeds::load(&default_seeds_path).unwrap().len(), 1);
        resume_peers(&context).unwrap();
    }

    #[test]
    fn fee_quote_is_size_based_and_validates_addresses() {
        let address = crate::core::tx::genesis_address();
        let template = json!({
            "from": address,
            "to": address,
            "amount": 1,
            "fee": 0,
            "nonce": 0,
            "timestamp": 1_700_000_000,
            "public_key": "a".repeat(134),
            "signature": "",
        });
        let mut tx: Transaction = serde_json::from_value(template.clone()).unwrap();
        tx.fee = 0;
        tx.signature.clear();
        let expected = tx::min_fee_for_tx(&tx);
        let context = RpcContext::new(
            Arc::new(Mutex::new(Chain::new())),
            Arc::new(Mutex::new(PeerStore::new(None))),
            Arc::new(Mutex::new(Vec::new())),
            format!("{}.onion", "a".repeat(56)),
            80,
            "key".into(),
        );
        let value = fee_json(&context, template.to_string().as_bytes()).unwrap();
        let fee = value["fee"].as_u64().unwrap();
        assert_eq!(fee, expected);
        assert!(fee >= 1 && fee < 2_000);
        assert_eq!(value["min_feerate_per_kvb"], tx::MIN_RELAY_FEE_RATE_PER_KVB);
        assert!(fee_json(&context, br#"{"from":"bad","to":"bad","amount":1}"#).is_err());
    }

    #[test]
    fn forwarded_addresses_are_parsed_for_rate_limiting() {
        let forwarded =
            HashMap::from([("x-forwarded-for".into(), "203.0.113.9, 127.0.0.1".into())]);
        assert_eq!(
            forwarded_ip(&forwarded),
            Some("203.0.113.9".parse().unwrap())
        );
        let real = HashMap::from([("x-real-ip".into(), "198.51.100.4".into())]);
        assert_eq!(forwarded_ip(&real), Some("198.51.100.4".parse().unwrap()));
        assert_eq!(forwarded_ip(&HashMap::new()), None);
    }

    #[test]
    fn public_rate_window_enforces_limit_per_peer() {
        let windows = Mutex::new(HashMap::new());
        let ip = Some("203.0.113.9".parse().unwrap());
        for _ in 0..3 {
            assert!(RpcContext::allow_public_request(&windows, ip, 3));
        }
        assert!(!RpcContext::allow_public_request(&windows, ip, 3));
        assert!(RpcContext::allow_public_request(
            &windows,
            Some("203.0.113.10".parse().unwrap()),
            3
        ));
        assert!(!RpcContext::allow_public_request(&windows, None, 3));
    }

    #[test]
    fn token_is_read_from_bearer_or_header() {
        let context = RpcContext::new(
            Arc::new(Mutex::new(Chain::new())),
            Arc::new(Mutex::new(PeerStore::new(None))),
            Arc::new(Mutex::new(Vec::new())),
            format!("{}.onion", "a".repeat(56)),
            80,
            "key".into(),
        )
        .with_token("secret");
        let bearer = HashMap::from([("authorization".into(), "Bearer secret".into())]);
        let header = HashMap::from([("x-svc-token".into(), "secret".into())]);
        let wrong = HashMap::from([("authorization".into(), "Bearer nope".into())]);
        assert!(token_matches(&context, &bearer));
        assert!(token_matches(&context, &header));
        assert!(!token_matches(&context, &wrong));
        assert!(!token_matches(&context, &HashMap::new()));
    }

    #[test]
    fn rpc_token_file_is_reused() {
        let dir = tempfile::tempdir().unwrap();
        let first = resolve_rpc_token(dir.path(), None).unwrap();
        let second = resolve_rpc_token(dir.path(), None).unwrap();
        assert_eq!(first, second);
        assert_eq!(first.len(), 64);
        assert_eq!(
            resolve_rpc_token(dir.path(), Some("chosen")).unwrap(),
            "chosen"
        );
    }
}
