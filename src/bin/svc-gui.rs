//! Native desktop GUI for SaveCoins (egui/eframe on X11 or Wayland).
//!
//! The GUI talks to a local `svc-node` over its JSON RPC. Wallet keys never
//! leave this process: transactions are signed here and submitted as signed
//! JSON. Password-encrypted wallets are decrypted only in memory for the current
//! session. Mining can be started and stopped without leaving the window.

// Launch as a GUI application on Windows: no conhost console window behind it.
#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use clap::Parser;
use eframe::egui;
use savecoins::core::chain::Chain;
use savecoins::core::spv::{Header, LightClient, TxProof};
use savecoins::core::tx::{
    Transaction, address_from_public_key, auto_fee, check_transfer, is_valid_address, minimum_fee,
};
use savecoins::miner;
use savecoins::net::protocol::now;
use savecoins::node::rpc::{
    call, call_agent, fetch_chain, http_agent, parse_rpc_endpoints, resolve_rpc_token,
};
use savecoins::node::service::DEFAULT_CLEARNET_PORT;
use savecoins::wallet::{Wallet, format_amount, import_file, parse_amount};
use serde_json::{Value, json};

const TABS: [&str; 5] = ["Overview", "Network", "Wallets", "Miner", "Chain"];
const BLOCK_WINDOW: u64 = 50;
/// Local RPC of the auto-started node; the node bootstraps its chain from
/// `node.savecoin.eu:9411` and publishes its own onion P2P endpoint there.
const DEFAULT_LOCAL_NODE: &str = "http://127.0.0.1:9400";
/// Initial first contact for a fresh local node.
const DEFAULT_BOOTSTRAP: &str = "node.savecoin.eu:9411";
/// Wallet that receives automatic mining rewards. It is created on first run
/// when the wallet directory is empty.
const DEFAULT_WALLET_NAME: &str = "savings";

#[derive(Parser, Debug)]
#[command(
    name = "svc-gui",
    about = "SaveCoins native GUI (starts a local svc-node bootstrapped from node.savecoin.eu by default)"
)]
struct GuiArgs {
    /// RPC address(es) of node(s) to connect to (comma-separated for failover),
    /// e.g. "http://127.0.0.1:9400,https://node.savecoin.eu"
    #[arg(long = "rpc", alias = "node", default_value = DEFAULT_LOCAL_NODE)]
    node: String,
    /// First-contact P2P endpoint(s) passed to an auto-started local node
    #[arg(long, default_value = DEFAULT_BOOTSTRAP)]
    bootstrap: String,
    /// RPC bearer token (default: read/create <data-dir>/rpc-token)
    #[arg(long)]
    rpc_token: Option<String>,
    /// Data directory used when the GUI has to start its own node
    #[arg(long, default_value = "data/node-gui")]
    data_dir: PathBuf,
    /// Explicit clearnet endpoint advertised by an auto-started node. Passing
    /// this (or --clearnet-bind) opts into a public clearnet record; without
    /// it the GUI node is onion-only and registers just its onion address.
    #[arg(long)]
    clearnet: Option<String>,
    /// Clearnet bind address when different from --clearnet
    #[arg(long)]
    clearnet_bind: Option<String>,
    /// Port for the explicit public clearnet listener
    #[arg(long, default_value_t = DEFAULT_CLEARNET_PORT)]
    clearnet_port: u16,
    /// Disable the clearnet listener/advertisement for auto-started nodes.
    /// This is the default for GUI nodes; outbound clearnet bootstrap still works.
    #[arg(long)]
    no_clearnet: bool,
    /// Wallet directory (defaults to ~/home when it exists)
    #[arg(long)]
    wallet_dir: Option<PathBuf>,
    /// Path to svc-node (defaults to the binary next to svc-gui)
    #[arg(long)]
    node_bin: Option<PathBuf>,
    /// Do not start a node automatically when RPC is unreachable
    #[arg(long)]
    no_auto_node: bool,
    /// Disable automatic mining to the default local wallet
    #[arg(long)]
    no_auto_mine: bool,
}

#[derive(Clone, Default)]
struct Snapshot {
    status: Option<Value>,
    identity: Option<Value>,
    peers: Option<Value>,
    peer_status: Option<Value>,
    seeds: Option<Value>,
    blocks: Option<Value>,
    mempool: Option<Value>,
    accounts: Option<Value>,
    activity: Option<Value>,
    /// Locally verified header chain and payment inclusion proofs.
    spv: Option<Value>,
    /// Bounded plain-text tail of the node log written by an auto-started node.
    log: Option<String>,
    error: Option<String>,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
struct Contact {
    name: String,
    address: String,
}

struct App {
    rpc: String,
    rpc_token: String,
    bootstrap: String,
    wallet_dir: PathBuf,
    data_dir: PathBuf,
    node_bin: PathBuf,
    clearnet: Option<String>,
    clearnet_bind: Option<String>,
    clearnet_port: u16,
    no_clearnet: bool,
    node_child: Option<EmbeddedNode>,
    auto_node: bool,
    next_start: Instant,
    snapshot: Arc<Mutex<Snapshot>>,
    /// Independently validated header chain (genesis, PoW, retarget, MTP, checkpoints).
    light: Arc<Mutex<LightClient>>,
    /// Shared keep-alive agent so frequent wallet polls do not re-handshake TLS.
    agent: ureq::Agent,
    fetching: Arc<AtomicBool>,
    /// A bounded manual batch is running.
    manual_mining: Arc<AtomicBool>,
    /// Automatic mining is desired and not explicitly disabled.
    auto_mine: bool,
    /// The background auto-miner thread is running.
    auto_mine_started: Arc<AtomicBool>,
    /// Stop flag for the background auto-miner.
    auto_mine_stop: Arc<AtomicBool>,
    next_auto_mine: Instant,
    notice: Arc<Mutex<String>>,
    next_poll: Instant,
    tab: usize,
    new_name: String,
    new_password: String,
    new_password_confirm: String,
    wallets: Vec<String>,
    selected: Option<String>,
    /// Password typed for the selected wallet's unlock prompt.
    password: String,
    /// Decrypted wallet held only for this GUI session.
    unlocked: Option<(String, Wallet)>,
    manage_password: String,
    manage_password_confirm: String,
    recipient: Option<String>,
    to: String,
    amount: String,
    peer_input: String,
    contacts: Vec<Contact>,
    contact_name: String,
    backup_path: String,
    import_path: String,
    chain_path: String,
    unsigned_path: String,
    signed_path: String,
}

const UNSIGNED_TX_TYPE: &str = "svc-unsigned-tx-v1";

/// Air-gapped transfer request shared with the Android wallet (`SvcOfflineTx`).
/// An online watch-only device creates this file; the offline key signs it into
/// an ordinary `Transaction` JSON with no `type` field.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct UnsignedTx {
    #[serde(rename = "type")]
    kind: String,
    from: String,
    to: String,
    amount: u64,
    fee: u64,
    nonce: u64,
    timestamp: u64,
    public_key: String,
}

fn check_unsigned(tx: &UnsignedTx) -> Result<()> {
    if tx.kind != UNSIGNED_TX_TYPE {
        bail!("expected {UNSIGNED_TX_TYPE}");
    }
    if !is_valid_address(&tx.from) || !is_valid_address(&tx.to) {
        bail!("invalid sender or recipient address");
    }
    if address_from_public_key(&tx.public_key)? != tx.from {
        bail!("public key does not match sender address");
    }
    if tx.amount == 0 || tx.timestamp == 0 {
        bail!("amount and timestamp must be positive");
    }
    let probe = Transaction {
        from: tx.from.clone(),
        to: tx.to.clone(),
        amount: tx.amount,
        fee: tx.fee,
        nonce: tx.nonce,
        timestamp: tx.timestamp,
        public_key: tx.public_key.clone(),
        signature: String::new(),
    };
    if tx.fee < minimum_fee(&probe) {
        bail!("fee is below the consensus minimum");
    }
    Ok(())
}

fn default_wallet_dir() -> PathBuf {
    let home_wallet = dirs::home_dir()
        .map(|home| home.join("home"))
        .unwrap_or_else(|| PathBuf::from("data/wallet"));
    if home_wallet.exists() {
        home_wallet
    } else {
        PathBuf::from("data/wallet")
    }
}

/// Only loopback nodes are started automatically. The default public node is
/// remote and must already be running.
fn is_local_node(address: &str) -> bool {
    let authority = address.split("://").nth(1).unwrap_or(address);
    let authority = authority.split('/').next().unwrap_or(authority);
    let host = if let Some(rest) = authority.strip_prefix('[') {
        rest.split(']').next().unwrap_or(rest)
    } else {
        authority
            .rsplit_once(':')
            .map(|(host, _)| host)
            .unwrap_or(authority)
    };
    matches!(host, "127.0.0.1" | "localhost" | "::1")
}

fn local_node_binary(explicit: Option<PathBuf>) -> Result<PathBuf> {
    if let Some(path) = explicit {
        return Ok(path);
    }
    let current = std::env::current_exe().context("cannot locate svc-gui executable")?;
    let sibling = current
        .parent()
        .unwrap_or_else(|| Path::new(""))
        .join(format!("svc-node{}", std::env::consts::EXE_SUFFIX));
    if sibling.exists() {
        return Ok(sibling);
    }
    Ok(PathBuf::from("svc-node"))
}

/// Return the last `max_lines` lines of a log without reading it all into
/// memory. If the byte window starts mid-line, that partial line is dropped.
fn tail_lines(path: &Path, max_lines: usize, max_bytes: u64) -> Result<String> {
    let mut file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let length = file.metadata()?.len();
    let start = length.saturating_sub(max_bytes);
    let skip_partial = if start == 0 {
        false
    } else {
        file.seek(SeekFrom::Start(start - 1))?;
        let mut previous = [0u8; 1];
        file.read_exact(&mut previous)?;
        previous[0] != b'\n'
    };
    file.seek(SeekFrom::Start(start))?;
    let mut lines = Vec::new();
    for (index, line) in BufReader::new(file).lines().enumerate() {
        if index == 0 && skip_partial {
            continue;
        }
        lines.push(strip_ansi(&line?));
    }
    let first = lines.len().saturating_sub(max_lines);
    Ok(lines[first..].join("\n"))
}

/// Node logs contain ANSI color codes even when redirected to a file.
fn strip_ansi(line: &str) -> String {
    let mut clean = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '\u{1b}' {
            clean.push(ch);
            continue;
        }
        if chars.peek() == Some(&'[') {
            chars.next();
            for code in chars.by_ref() {
                if code.is_ascii_alphabetic() {
                    break;
                }
            }
        }
    }
    clean
}

/// Download a chain export and validate it by replaying every block. The
/// destination is only replaced after validation succeeds.
fn download_chain_to(rpc: &str, out: &Path) -> Result<(usize, u64)> {
    let payload = fetch_chain(rpc)?;
    if let Some(parent) = out.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let temporary = out.with_extension("jsonl.tmp");
    fs::write(&temporary, payload.as_bytes())?;
    let (blocks, height) = match Chain::load(&temporary) {
        Ok(chain) => (chain.blocks.len(), chain.height()),
        Err(error) => {
            let _ = fs::remove_file(&temporary);
            return Err(error).context("downloaded chain failed validation");
        }
    };
    fs::rename(&temporary, out)?;
    Ok((blocks, height))
}

/// Named or unnamed recipients saved after a successful send.
fn contacts_path(wallet_dir: &Path) -> PathBuf {
    wallet_dir.join("contacts.json")
}

fn load_contacts(wallet_dir: &Path) -> Vec<Contact> {
    let path = contacts_path(wallet_dir);
    let Ok(contents) = fs::read_to_string(path) else {
        return Vec::new();
    };
    serde_json::from_str::<Vec<Contact>>(&contents).unwrap_or_default()
}

fn save_contacts(wallet_dir: &Path, contacts: &[Contact]) -> Result<()> {
    let path = contacts_path(wallet_dir);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, serde_json::to_string_pretty(contacts)?)?;
    Ok(())
}

/// Read wallet addresses straight from their files: addresses are public, so
/// encrypted wallets can be synced without prompting for a password. The bool
/// reports whether the key is usable for signing without unlocking.
fn wallet_addresses(wallet_dir: &Path) -> Vec<(String, String, bool)> {
    let Ok(names) = Wallet::list(wallet_dir) else {
        return Vec::new();
    };
    let mut entries = Vec::new();
    for name in names {
        let Ok(contents) = fs::read_to_string(wallet_dir.join(format!("{name}.json"))) else {
            continue;
        };
        let Ok(file) = serde_json::from_str::<Value>(&contents) else {
            continue;
        };
        if let Some(address) = file.get("address").and_then(Value::as_str) {
            entries.push((name, address.to_string(), file.get("secret").is_some()));
        }
    }
    entries
}

/// Plain wallets ordered for automatic mining and initial distribution.
/// `savings` is the main wallet; `bitcoin`/`newcoin` are allocation wallets
/// and older `miner`/`bob` wallets are fallbacks. Encrypted wallets are
/// skipped because they cannot be unlocked silently at startup.
fn initial_wallets(wallet_dir: &Path) -> Vec<(String, String)> {
    fn rank(name: &str) -> u8 {
        match name {
            DEFAULT_WALLET_NAME => 0,
            "bitcoin" => 1,
            "newcoin" => 2,
            "miner" => 3,
            "bob" => 4,
            _ => 5,
        }
    }
    let mut entries = wallet_addresses(wallet_dir);
    entries.sort_by_key(|(name, _, usable)| (!usable, rank(name), name.clone()));
    entries
        .into_iter()
        .filter(|(_, _, usable)| *usable)
        .map(|(name, address, _)| (name, address))
        .collect()
}

/// Address that automatic mining pays to: the first usable wallet in the
/// default order, with `savings` preferred.
fn default_wallet_address(wallet_dir: &Path) -> Option<String> {
    initial_wallets(wallet_dir)
        .into_iter()
        .next()
        .map(|(_, address)| address)
}

/// Reward address advertised by an auto-started node: the default local
/// wallet, falling back to any usable wallet.
fn miner_address(wallet_dir: &Path) -> Option<String> {
    default_wallet_address(wallet_dir)
}

/// Create the default `savings` wallet when the wallet directory has no wallets
/// at all. Existing wallets, including encrypted ones, are never replaced.
fn ensure_default_wallet(wallet_dir: &Path) -> Result<Option<Wallet>> {
    fs::create_dir_all(wallet_dir)
        .with_context(|| format!("creating wallet directory {}", wallet_dir.display()))?;
    let existing = Wallet::list(wallet_dir)
        .with_context(|| format!("listing wallets in {}", wallet_dir.display()))?;
    if !existing.is_empty() {
        return Ok(None);
    }
    let wallet = Wallet::create(wallet_dir, DEFAULT_WALLET_NAME, None)
        .with_context(|| format!("creating default wallet in {}", wallet_dir.display()))?;
    Ok(Some(wallet))
}

#[derive(Clone, Copy)]
struct ClearnetLaunch<'a> {
    endpoint: Option<&'a str>,
    bind: Option<&'a str>,
    port: u16,
    disabled: bool,
}

/// GUI-spawned nodes register only their v3 onion endpoint with the bootstrap
/// directory by default: desktop wallets sit behind NAT and should not publish
/// a self-detected LAN/clearnet address. Operators who explicitly pass
/// `--clearnet`/`--clearnet-bind` opt into a public clearnet record;
/// `--no-clearnet` always forces onion-only. Outbound clearnet connections to
/// the bootstrap seed still work either way.
fn gui_clearnet_disabled(
    no_clearnet: bool,
    clearnet: &Option<String>,
    clearnet_bind: &Option<String>,
) -> bool {
    no_clearnet || (clearnet.is_none() && clearnet_bind.is_none())
}

/// Handle to the node running **in-process** inside the GUI (the same native
/// `service::run_with_shutdown` core used by the Android library), replacing
/// the old external `svc-node[.exe]` child on Windows and Linux.
struct EmbeddedNode {
    runtime: Option<tokio::runtime::Runtime>,
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
    exited: Arc<AtomicBool>,
    error: Arc<Mutex<Option<String>>>,
}

impl EmbeddedNode {
    /// If the node task ended, return its error message.
    fn poll_exit(&self) -> Option<String> {
        if self.exited.load(Ordering::Relaxed) {
            Some(
                self.error
                    .lock()
                    .unwrap()
                    .clone()
                    .unwrap_or_else(|| "node stopped".to_string()),
            )
        } else {
            None
        }
    }

    fn shutdown(&mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_timeout(Duration::from_secs(3));
        }
    }
}

impl Drop for EmbeddedNode {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Route in-process node/GUI tracing events into the same `gui-node.log` the
/// in-app log viewer tails. Best effort: a subscriber may already be set.
fn init_node_file_logging(log_path: &Path) {
    if let Ok(file) = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path)
    {
        use tracing_subscriber::prelude::*;
        let filter = tracing_subscriber::EnvFilter::try_from_default_env()
            .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("savecoins=info"));
        let _ = tracing_subscriber::registry()
            .with(filter)
            .with(
                tracing_subscriber::fmt::layer()
                    .with_ansi(false)
                    .with_writer(file),
            )
            .try_init();
    }
}

/// Extract the bare `host:port` bind address for the child `svc-node` from the
/// GUI's RPC setting (which may be a URL, a bare address, or a failover list).
fn local_rpc_bind(rpc: &str) -> Result<String> {
    let base = parse_rpc_endpoints(rpc)
        .into_iter()
        .next()
        .context("empty RPC address")?;
    let authority = base
        .strip_prefix("https://")
        .or_else(|| base.strip_prefix("http://"))
        .unwrap_or(&base);
    let authority = authority.split('/').next().unwrap_or(authority);
    let host = authority
        .rsplit_once(':')
        .map(|(host, port)| {
            if port.parse::<u16>().is_ok() {
                host
            } else {
                authority
            }
        })
        .unwrap_or(authority);
    if !matches!(host, "127.0.0.1" | "localhost" | "::1") {
        bail!("refusing to start a local node on non-loopback RPC {rpc}");
    }
    Ok(authority.to_string())
}

/// An already-running local node is reusable only if it answers with our
/// token and speaks the same network.
fn compatible_local_node(rpc: &str, token: &str) -> bool {
    match call(rpc, token, "GET", "/api/status", None) {
        Ok(status) => {
            status.get("network").and_then(Value::as_str) == Some(savecoins::core::tx::NETWORK)
        }
        Err(_) => false,
    }
}

/// If a compatible RPC is already up, connect to it. Otherwise launch
/// `svc-node` locally, bootstrap from `node.savecoin.eu:9411`, publish our
/// onion endpoint, and wait until its RPC accepts connections.
fn ensure_node(
    rpc: &str,
    token: &str,
    bootstrap: &str,
    data_dir: &PathBuf,
    _node_bin: &PathBuf,
    clearnet: &ClearnetLaunch<'_>,
) -> Result<Option<EmbeddedNode>> {
    if compatible_local_node(rpc, token) {
        return Ok(None);
    }
    let bind = local_rpc_bind(rpc)?;
    fs::create_dir_all(data_dir).with_context(|| format!("creating {}", data_dir.display()))?;
    let log_path = data_dir.join("gui-node.log");
    init_node_file_logging(&log_path);

    let bootstrap_endpoints: Vec<String> = bootstrap
        .split(|c: char| c == ',' || c.is_whitespace())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();

    let config = savecoins::node::service::NodeConfig {
        data_dir: data_dir.clone(),
        rpc: bind,
        onion_port: 80,
        rpc_token: Some(token.to_string()),
        clearnet: clearnet.endpoint.map(str::to_string),
        clearnet_bind: clearnet.bind.map(str::to_string),
        clearnet_port: clearnet.port,
        no_clearnet: clearnet.disabled,
        nickname: "savecoins".to_string(),
        bootstrap: bootstrap_endpoints,
        no_default_seeds: false,
        max_peers: 24,
        miner_address: None,
        no_tor: false,
        public_api: false,
    };

    // Run the node natively in this GUI process (no external binary, no
    // console window on Windows). The runtime owns all node tasks.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("svc-node")
        .build()
        .context("creating in-process node runtime")?;
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
    let exited = Arc::new(AtomicBool::new(false));
    let error: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let task_exited = exited.clone();
    let task_error = error.clone();
    runtime.spawn(async move {
        let result = savecoins::node::service::run_with_shutdown(config, async move {
            let _ = shutdown_rx.await;
        })
        .await;
        if let Err(e) = result {
            *task_error.lock().unwrap() = Some(format!("{e:#}"));
        }
        task_exited.store(true, Ordering::Relaxed);
    });

    let deadline = Instant::now() + Duration::from_secs(60);
    while Instant::now() < deadline {
        if compatible_local_node(rpc, token) {
            return Ok(Some(EmbeddedNode {
                runtime: Some(runtime),
                shutdown: Some(shutdown_tx),
                exited,
                error,
            }));
        }
        if exited.load(Ordering::Relaxed) {
            let message = error.lock().unwrap().clone().unwrap_or_default();
            bail!("in-process node exited: {message}");
        }
        thread::sleep(Duration::from_millis(250));
    }
    bail!(
        "in-process node did not open RPC at {rpc} within 60s; see {}",
        log_path.display()
    );
}

impl App {
    fn new(args: GuiArgs, token: String, node_child: Option<EmbeddedNode>) -> Self {
        let local_node = is_local_node(&args.node);
        let auto_node = !args.no_auto_node && local_node;
        // Auto-mining is only enabled for local nodes by default. Mining a
        // remote/public node is still possible via the Miner tab/manual run,
        // but it should not start silently.
        let auto_mine = !args.no_auto_mine && local_node;
        let rpc = args.node;
        let clearnet = args.clearnet.clone();
        let clearnet_bind = args.clearnet_bind.clone();
        let clearnet_port = args.clearnet_port;
        let no_clearnet =
            gui_clearnet_disabled(args.no_clearnet, &args.clearnet, &args.clearnet_bind);
        let wallet_dir = args.wallet_dir.unwrap_or_else(default_wallet_dir);
        let created_wallet = match ensure_default_wallet(&wallet_dir) {
            Ok(wallet) => wallet,
            Err(error) => {
                eprintln!("GUI could not create the default wallet: {error:#}");
                None
            }
        };
        let wallets = Wallet::list(&wallet_dir).unwrap_or_default();
        let selected = if wallets.iter().any(|name| name == DEFAULT_WALLET_NAME) {
            Some(DEFAULT_WALLET_NAME.to_string())
        } else {
            wallets.first().cloned()
        };
        let mut notice = if node_child.is_some() {
            format!("Started in-process local node; connecting to {rpc}")
        } else if local_node {
            format!("Connecting to running node at {rpc}")
        } else {
            format!("Connecting to remote node at {rpc} (local node not started)")
        };
        if let Some(wallet) = &created_wallet {
            notice = format!(
                "Created default wallet {}: {}",
                DEFAULT_WALLET_NAME,
                wallet.address()
            );
        }
        let contacts = load_contacts(&wallet_dir);
        Self {
            rpc: rpc.clone(),
            rpc_token: token,
            bootstrap: args.bootstrap,
            wallet_dir: wallet_dir.clone(),
            data_dir: args.data_dir,
            node_bin: args.node_bin.unwrap_or_else(|| {
                local_node_binary(None).unwrap_or_else(|_| PathBuf::from("svc-node"))
            }),
            clearnet,
            clearnet_bind,
            clearnet_port,
            no_clearnet,
            node_child,
            auto_node,
            next_start: Instant::now() + Duration::from_secs(10),
            snapshot: Arc::new(Mutex::new(Snapshot::default())),
            light: Arc::new(Mutex::new(LightClient::new())),
            agent: http_agent(),
            fetching: Arc::new(AtomicBool::new(false)),
            manual_mining: Arc::new(AtomicBool::new(false)),
            auto_mine,
            auto_mine_started: Arc::new(AtomicBool::new(false)),
            auto_mine_stop: Arc::new(AtomicBool::new(false)),
            next_auto_mine: Instant::now(),
            notice: Arc::new(Mutex::new(notice)),
            next_poll: Instant::now(),
            tab: 0,
            new_name: String::new(),
            new_password: String::new(),
            new_password_confirm: String::new(),
            wallets,
            selected,
            password: String::new(),
            unlocked: None,
            manage_password: String::new(),
            manage_password_confirm: String::new(),
            recipient: None,
            to: String::new(),
            amount: String::new(),
            peer_input: String::new(),
            contacts,
            contact_name: String::new(),
            backup_path: String::new(),
            import_path: String::new(),
            chain_path: String::new(),
            unsigned_path: String::new(),
            signed_path: String::new(),
        }
    }

    fn notify(&mut self, message: impl Into<String>) {
        *self.notice.lock().unwrap() = message.into();
    }

    /// Reward address reported by the connected node; local wallet fallback.
    fn reward_address(&self) -> Option<String> {
        let from_node = {
            let snapshot = self.snapshot.lock().unwrap();
            snapshot
                .status
                .as_ref()
                .and_then(|status| status.get("miner"))
                .and_then(Value::as_str)
                .filter(|address| is_valid_address(address))
                .map(str::to_string)
        };
        from_node.or_else(|| miner_address(&self.wallet_dir))
    }

    fn start_node(&mut self) {
        if self.node_child.is_some() {
            self.notify("A local node is already running");
            return;
        }
        self.next_start = Instant::now() + Duration::from_secs(15);
        let launch = ClearnetLaunch {
            endpoint: self.clearnet.as_deref(),
            bind: self.clearnet_bind.as_deref(),
            port: self.clearnet_port,
            disabled: self.no_clearnet,
        };
        match ensure_node(
            &self.rpc,
            &self.rpc_token,
            &self.bootstrap,
            &self.data_dir,
            &self.node_bin,
            &launch,
        ) {
            Ok(node) => {
                self.node_child = node;
                self.notify(format!("Local node started and connected to {}", self.rpc));
            }
            Err(error) => self.notify(format!("Could not start node: {error}")),
        }
        self.next_poll = Instant::now();
    }

    fn refresh_wallets(&mut self) {
        self.wallets = Wallet::list(&self.wallet_dir).unwrap_or_default();
        if self
            .selected
            .as_ref()
            .is_none_or(|name| !self.wallets.contains(name))
        {
            self.selected = self.wallets.first().cloned();
        }
        if let Some(name) = &self.selected
            && self
                .unlocked
                .as_ref()
                .is_some_and(|(unlocked, _)| unlocked != name)
        {
            self.unlocked = None;
            self.password.clear();
        }
    }

    fn select_wallet(&mut self, name: String) {
        if self.selected.as_deref() == Some(name.as_str()) {
            return;
        }
        self.selected = Some(name);
        self.unlocked = None;
        self.password.clear();
        self.manage_password.clear();
        self.manage_password_confirm.clear();
    }

    /// Return a decrypted wallet for signing, unlocking it on demand.
    fn wallet_for_signing(&mut self) -> Option<Wallet> {
        let Some(name) = self.selected.clone() else {
            self.notify("Create or select a wallet first");
            return None;
        };
        if self
            .unlocked
            .as_ref()
            .is_some_and(|(owner, _)| owner == &name)
        {
            return self.unlocked.as_ref().map(|(_, wallet)| wallet.clone());
        }
        let password = (!self.password.is_empty()).then_some(self.password.as_str());
        let wallet = match Wallet::load(&self.wallet_dir, &name, password) {
            Ok(wallet) => wallet,
            Err(error) => {
                self.notify(format!("Could not unlock {name}: {error}"));
                return None;
            }
        };
        let was_encrypted = wallet.is_encrypted();
        self.unlocked = Some((name.clone(), wallet.clone()));
        self.password.clear();
        if was_encrypted {
            self.notify(format!("Unlocked wallet {name} for this session"));
        }
        Some(wallet)
    }

    fn unlock_wallet(&mut self) {
        if self.wallet_for_signing().is_some() {
            self.next_poll = Instant::now();
        }
    }

    fn lock_wallet(&mut self) {
        self.unlocked = None;
        self.password.clear();
        self.manage_password.clear();
        self.manage_password_confirm.clear();
        if let Some(name) = &self.selected {
            self.notify(format!("Locked wallet {name}"));
        }
    }

    /// Encrypt or re-password the selected wallet without sending keys to the node.
    fn set_wallet_password(&mut self, password: &str) {
        let Some(name) = self.selected.clone() else {
            self.notify("Create or select a wallet first");
            return;
        };
        if password.is_empty() {
            self.notify("Enter a new password");
            return;
        }
        if password != self.manage_password_confirm {
            self.notify("New passwords do not match");
            return;
        }
        let Some(mut wallet) = self.wallet_for_signing() else {
            return;
        };
        match wallet.set_password(Some(password)) {
            Ok(()) => {
                self.unlocked = Some((name.clone(), wallet));
                self.manage_password.clear();
                self.manage_password_confirm.clear();
                self.password.clear();
                self.notify(format!("Wallet {name} is encrypted with the new password"));
            }
            Err(error) => self.notify(format!("Could not encrypt {name}: {error}")),
        }
    }

    fn remove_wallet_password(&mut self) {
        let Some(name) = self.selected.clone() else {
            self.notify("Create or select a wallet first");
            return;
        };
        let Some(mut wallet) = self.wallet_for_signing() else {
            return;
        };
        match wallet.set_password(None) {
            Ok(()) => {
                self.unlocked = Some((name.clone(), wallet));
                self.manage_password.clear();
                self.manage_password_confirm.clear();
                self.notify(format!("Password removed from wallet {name}"));
            }
            Err(error) => self.notify(format!("Could not decrypt {name}: {error}")),
        }
    }

    fn poll(&mut self) {
        if Instant::now() < self.next_poll || self.fetching.swap(true, Ordering::Relaxed) {
            return;
        }
        self.next_poll = Instant::now() + Duration::from_secs(2);
        let rpc = self.rpc.clone();
        let token = self.rpc_token.clone();
        let snapshot = self.snapshot.clone();
        let light = self.light.clone();
        let agent = self.agent.clone();
        let fetching = self.fetching.clone();
        let log_path = self
            .node_child
            .is_some()
            .then(|| self.data_dir.join("gui-node.log"));
        let wallets = wallet_addresses(&self.wallet_dir);
        thread::spawn(move || {
            let previous = snapshot.lock().unwrap().clone();
            // Keep the last known wallet balances on transient RPC errors so a
            // single failed poll never blanks the GUI or leaves it "syncing…".
            let mut next = Snapshot {
                accounts: previous.accounts.clone(),
                activity: previous.activity.clone(),
                ..Snapshot::default()
            };
            let verified_height = light.lock().unwrap().height();
            let choice = choose_endpoint(&agent, &rpc, &token, verified_height);
            let base = choice.base.as_str();

            fetch_agent(&agent, base, &token, "/api/status", &mut next, |s, v| {
                s.status = Some(v)
            });
            fetch_agent(&agent, base, &token, "/api/peers", &mut next, |s, v| {
                s.peers = Some(v)
            });
            // Identity and seed administration stay token-only on a public node.
            if !token.is_empty() {
                fetch_agent(
                    &agent,
                    base,
                    &token,
                    "/api/peers/status",
                    &mut next,
                    |s, v| s.peer_status = Some(v),
                );
                fetch_agent(&agent, base, &token, "/api/identity", &mut next, |s, v| {
                    s.identity = Some(v)
                });
                fetch_agent(&agent, base, &token, "/api/seeds", &mut next, |s, v| {
                    s.seeds = Some(v)
                });
            }
            let height = next
                .status
                .as_ref()
                .and_then(|status| status.get("height"))
                .and_then(Value::as_u64)
                .unwrap_or(choice.target);
            let from = height.saturating_sub(BLOCK_WINDOW - 1);
            fetch_agent(
                &agent,
                base,
                &token,
                &format!("/api/blocks?from={from}&count={BLOCK_WINDOW}"),
                &mut next,
                |s, v| s.blocks = Some(v),
            );
            fetch_agent(&agent, base, &token, "/api/mempool", &mut next, |s, v| {
                s.mempool = Some(v)
            });
            if let Some(path) = log_path {
                next.log = Some(match tail_lines(&path, 30, 64 * 1024) {
                    Ok(tail) => tail,
                    Err(error) => format!("Log unavailable: {error:#}"),
                });
            }

            // Wallet state and SPV proofs come from the same endpoint in this
            // poll, so balances, nonces and headers cannot mix different tips.
            let mut accounts = Vec::new();
            let mut addresses = Vec::new();
            let previous_accounts = previous.accounts.as_ref().and_then(Value::as_array);
            for (name, address, plain) in wallets {
                let path = format!("/api/balance?address={address}");
                let mut account = match get_retry(&agent, base, &token, &path) {
                    Ok(value) => {
                        let mut account =
                            json!({ "name": name, "address": address, "plain": plain });
                        account["balance"] = value.get("balance").cloned().unwrap_or(json!(0));
                        account["nonce"] = value.get("nonce").cloned().unwrap_or(json!(0));
                        account["pending_nonce"] = value
                            .get("pending_nonce")
                            .cloned()
                            .unwrap_or(account["nonce"].clone());
                        account
                    }
                    Err(error) => previous_accounts
                        .and_then(|items| {
                            items.iter().find(|item| {
                                item.get("name").and_then(Value::as_str) == Some(name.as_str())
                                    && item.get("address").and_then(Value::as_str)
                                        == Some(address.as_str())
                                    && item.get("balance").is_some()
                            })
                        })
                        .cloned()
                        .unwrap_or_else(|| {
                            next.error = Some(format!("balance sync failed: {error}"));
                            json!({ "name": name, "address": address, "plain": plain,
                                    "error": error.to_string() })
                        }),
                };
                account["plain"] = json!(plain);
                accounts.push(account);
                addresses.push(address);
            }
            next.accounts = Some(json!(accounts));
            if !addresses.is_empty() {
                let path = format!("/api/activity?address={}", addresses.join(","));
                match get_retry(&agent, base, &token, &path) {
                    Ok(value) => next.activity = Some(value),
                    Err(error) => {
                        next.error = Some(format!("activity sync failed: {error}"));
                    }
                }
            }
            next.spv = Some(sync_spv(&agent, base, &token, &light, &choice, &mut next));

            *snapshot.lock().unwrap() = next;
            fetching.store(false, Ordering::Relaxed);
        });
    }

    /// UI-triggered RPC call with endpoint failover and a shared HTTP agent.
    fn ui_call(&self, method: &str, path: &str, body: Option<&str>) -> Result<Value> {
        for (_, result) in savecoins::node::rpc::call_agent_all(
            &self.agent,
            &self.rpc,
            &self.rpc_token,
            method,
            path,
            body,
        ) {
            if let Ok(value) = result {
                return Ok(value);
            }
        }
        bail!("all RPC endpoints failed")
    }

    fn add_peer(&mut self) {
        let endpoint = self.peer_input.trim();
        if endpoint.is_empty() {
            return;
        }
        if self
            .snapshot
            .lock()
            .unwrap()
            .peer_status
            .as_ref()
            .and_then(|status| status.get("paused"))
            .and_then(Value::as_bool)
            == Some(true)
        {
            self.notify("P2P sync is paused; click Resume P2P first");
            return;
        }
        let body = json!({ "endpoint": endpoint }).to_string();
        match self.ui_call("POST", "/api/peers", Some(&body)) {
            Ok(_) => {
                self.notify(format!("Added {endpoint} as a first-contact seed"));
                self.peer_input.clear();
            }
            Err(error) => self.notify(format!("Could not add peer: {error}")),
        }
        self.next_poll = Instant::now();
    }

    /// Token-protected node admin call: pause P2P sync while preserving peers
    /// and seeds, so Resume immediately reconnects.
    fn clear_peers(&mut self) {
        match self.ui_call("POST", "/api/peers/clear", None) {
            Ok(_) => self.notify(
                "P2P sync paused; peer roster and seeds preserved (click Resume P2P to reconnect)",
            ),
            Err(error) => self.notify(format!(
                "Could not pause P2P (admin token required): {error}"
            )),
        }
        self.next_poll = Instant::now();
    }

    fn resume_peers(&mut self) {
        match self.ui_call("POST", "/api/peers/resume", None) {
            Ok(_) => self.notify("P2P sync resumed"),
            Err(error) => self.notify(format!("Could not resume P2P sync: {error}")),
        }
        self.next_poll = Instant::now();
    }

    fn export_wallet(&mut self, name: &str) {
        let source = self.wallet_dir.join(format!("{name}.json"));
        let raw = self.backup_path.trim();
        let default_dir = self
            .wallet_dir
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| self.wallet_dir.clone());
        let requested = if raw.is_empty() {
            default_dir.join(format!("{name}.svc-wallet"))
        } else {
            PathBuf::from(raw)
        };
        let out = if requested.is_dir() {
            requested.join(format!("{name}.svc-wallet"))
        } else {
            requested
        };
        let result = (|| -> Result<()> {
            if !source.exists() {
                bail!("wallet file not found: {}", source.display());
            }
            if out == source {
                bail!("choose a destination other than the live wallet file");
            }
            if let Some(parent) = out.parent()
                && !parent.as_os_str().is_empty()
            {
                fs::create_dir_all(parent)?;
            }
            fs::copy(&source, &out)?;
            Ok(())
        })();
        match result {
            Ok(()) => {
                self.notify(format!("Backed up {name} to {}", out.display()));
                self.backup_path.clear();
            }
            Err(error) => self.notify(format!("Backup failed: {error:#}")),
        }
    }

    fn import_wallet(&mut self) {
        let raw = self.import_path.trim().to_string();
        if raw.is_empty() {
            self.notify("Enter the path of a wallet backup to import");
            return;
        }
        match import_file(&self.wallet_dir, Path::new(&raw), None, None, false) {
            Ok(file) => {
                let name = file.name.clone();
                let address = file.address.clone();
                self.import_path.clear();
                self.refresh_wallets();
                self.selected = Some(name.clone());
                self.notify(format!("Imported {name}: {address}"));
            }
            Err(error) => self.notify(format!("Import failed: {error:#}")),
        }
    }

    fn download_chain(&mut self) {
        let raw = self.chain_path.trim();
        let default_dir = self
            .wallet_dir
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| self.wallet_dir.clone());
        let out = if raw.is_empty() {
            default_dir.join(format!("chain-{}.jsonl", now()))
        } else {
            PathBuf::from(raw)
        };
        let rpc = self.rpc.clone();
        let notice = self.notice.clone();
        let path = out.clone();
        self.notify(format!("Downloading chain to {}…", path.display()));
        thread::spawn(move || {
            let outcome = download_chain_to(&rpc, &path);
            *notice.lock().unwrap() = match outcome {
                Ok((blocks, height)) => format!(
                    "Chain backup: {blocks} blocks (height {height}) saved to {}",
                    path.display()
                ),
                Err(error) => format!("Chain backup failed: {error:#}"),
            };
        });
    }

    fn create_wallet(&mut self) {
        let name = self.new_name.trim().to_string();
        let password = self.new_password.clone();
        if password != self.new_password_confirm {
            self.notify("Wallet passwords do not match");
            return;
        }
        let password = (!password.is_empty()).then_some(password.as_str());
        match Wallet::create(&self.wallet_dir, &name, password) {
            Ok(wallet) => {
                let label = if password.is_some() {
                    "Created encrypted wallet"
                } else {
                    "Created wallet"
                };
                self.notify(format!("{label} {name}: {}", wallet.address()));
                self.selected = Some(name.clone());
                if password.is_some() {
                    self.unlocked = Some((name, wallet));
                } else {
                    self.unlocked = None;
                }
                self.password.clear();
                self.new_name.clear();
                self.new_password.clear();
                self.new_password_confirm.clear();
            }
            Err(error) => self.notify(format!("Could not create wallet: {error}")),
        }
        self.refresh_wallets();
    }

    fn balance(&self, address: &str) -> Result<(u64, u64, u64), String> {
        let path = format!("/api/balance?address={address}");
        let value =
            call(&self.rpc, &self.rpc_token, "GET", &path, None).map_err(|e| e.to_string())?;
        let balance = value
            .get("balance")
            .and_then(Value::as_u64)
            .ok_or_else(|| "missing balance".to_string())?;
        let nonce = value
            .get("nonce")
            .and_then(Value::as_u64)
            .ok_or_else(|| "missing nonce".to_string())?;
        let pending_nonce = value
            .get("pending_nonce")
            .and_then(Value::as_u64)
            .unwrap_or(nonce);
        Ok((balance, nonce, pending_nonce))
    }

    fn remember_contact(&mut self, address: &str) {
        if !is_valid_address(address) {
            self.notify("Enter a valid svc1 address before saving a contact");
            return;
        }
        let name = self.contact_name.trim().to_string();
        if let Some(existing) = self.contacts.iter_mut().find(|c| c.address == address) {
            if !name.is_empty() {
                existing.name = name;
            }
        } else {
            self.contacts.push(Contact {
                name,
                address: address.to_string(),
            });
        }
        self.contacts
            .sort_by(|a, b| a.name.cmp(&b.name).then(a.address.cmp(&b.address)));
        match save_contacts(&self.wallet_dir, &self.contacts) {
            Ok(()) => self.notify("Contact saved"),
            Err(error) => self.notify(format!("Could not save contact: {error}")),
        }
        self.contact_name.clear();
    }

    fn remove_contact(&mut self, address: &str) {
        self.contacts.retain(|c| c.address != address);
        match save_contacts(&self.wallet_dir, &self.contacts) {
            Ok(()) => self.notify("Contact removed"),
            Err(error) => self.notify(format!("Could not remove contact: {error}")),
        }
    }

    fn send(&mut self) {
        let Some(wallet) = self.wallet_for_signing() else {
            return;
        };
        let (balance, _, pending_nonce) = match self.balance(wallet.address()) {
            Ok(value) => value,
            Err(error) => {
                self.notify(format!("Could not read account state: {error}"));
                return;
            }
        };
        let amount = match parse_amount(&self.amount) {
            Ok(amount) => amount,
            Err(error) => {
                self.notify(format!("Invalid amount: {error}"));
                return;
            }
        };
        let to = self.to.trim().to_string();
        if !is_valid_address(&to) {
            self.notify("Recipient must be an svc1 address (copy it from the receiver's wallet)");
            return;
        }
        let timestamp = now();
        let template = Transaction {
            from: wallet.address().into(),
            to: to.clone(),
            amount,
            fee: 0,
            nonce: pending_nonce,
            timestamp,
            public_key: wallet.file.public_key.clone(),
            signature: String::new(),
        };
        let quote_body = match serde_json::to_string(&template) {
            Ok(body) => body,
            Err(error) => {
                self.notify(format!("Could not prepare fee quote: {error}"));
                return;
            }
        };
        let fee = match call(
            &self.rpc,
            &self.rpc_token,
            "POST",
            "/api/fee",
            Some(&quote_body),
        ) {
            Ok(value) => match value.get("fee").and_then(Value::as_u64) {
                Some(fee) => fee,
                None => auto_fee(&template),
            },
            Err(_) => {
                // Backward-compatible fallback for older nodes that do not
                // expose /api/fee yet. The calculation is deterministic.
                auto_fee(&template)
            }
        };
        if amount.saturating_add(fee) > balance {
            self.notify(format!(
                "Insufficient balance: need {} SVC including the {} SVC fee",
                format_amount(amount.saturating_add(fee)),
                format_amount(fee)
            ));
            return;
        }
        let tx = match wallet.transfer_at(&to, amount, pending_nonce, timestamp, Some(fee)) {
            Ok(tx) => tx,
            Err(error) => {
                self.notify(format!("Invalid transfer: {error}"));
                return;
            }
        };
        let body = match serde_json::to_string(&tx) {
            Ok(body) => body,
            Err(error) => {
                self.notify(format!("Could not serialize transfer: {error}"));
                return;
            }
        };
        match call(&self.rpc, &self.rpc_token, "POST", "/api/tx", Some(&body)) {
            Ok(value) if value.get("duplicate").and_then(Value::as_bool) == Some(true) => {
                self.notify(format!("Transfer {} was already broadcast", tx.id_hex()));
            }
            Ok(_) => {
                // Save successful recipients automatically so frequent
                // destinations are easy to pick next time.
                if !self.contacts.iter().any(|c| c.address == to) {
                    self.contacts.push(Contact {
                        name: String::new(),
                        address: to.clone(),
                    });
                    let _ = save_contacts(&self.wallet_dir, &self.contacts);
                }
                self.notify(format!(
                    "Broadcast {} SVC to {} (fee {} SVC → block miner). Pending until mined.",
                    format_amount(amount),
                    short(&to, 10),
                    format_amount(fee)
                ));
            }
            Err(error) => self.notify(format!("Node rejected transfer: {error}")),
        }
        self.amount.clear();
        self.next_poll = Instant::now();
    }

    fn offline_paths(&self) -> (PathBuf, PathBuf) {
        let unsigned = if self.unsigned_path.trim().is_empty() {
            self.wallet_dir.join("unsigned-tx.json")
        } else {
            PathBuf::from(self.unsigned_path.trim())
        };
        let signed = if self.signed_path.trim().is_empty() {
            unsigned.with_file_name("signed-tx.json")
        } else {
            PathBuf::from(self.signed_path.trim())
        };
        (unsigned, signed)
    }

    /// Step 1: on an online device, create an unsigned transfer using the
    /// selected wallet's public identity (its private key is not needed).
    fn prepare_unsigned(&mut self) {
        let Some(name) = self.selected.clone() else {
            self.notify("Create or select a wallet first");
            return;
        };
        let file: savecoins::wallet::WalletFile =
            match fs::read_to_string(self.wallet_dir.join(format!("{name}.json")))
                .and_then(|raw| serde_json::from_str(&raw).map_err(std::io::Error::other))
            {
                Ok(file) => file,
                Err(error) => {
                    self.notify(format!("Could not read wallet {name}: {error}"));
                    return;
                }
            };
        let (address, public_key) = (file.address, file.public_key);
        let amount = match parse_amount(&self.amount) {
            Ok(amount) if amount > 0 => amount,
            _ => {
                self.notify("Enter a positive amount first");
                return;
            }
        };
        let to = self.to.trim().to_string();
        if !is_valid_address(&to) {
            self.notify("Enter a valid recipient address first");
            return;
        }
        let (balance, _, pending_nonce) = match self.balance(&address) {
            Ok(value) => value,
            Err(error) => {
                self.notify(format!("Could not read account state: {error}"));
                return;
            }
        };
        let timestamp = now();
        let template = Transaction {
            from: address.clone(),
            to: to.clone(),
            amount,
            fee: 0,
            nonce: pending_nonce,
            timestamp,
            public_key: public_key.clone(),
            signature: String::new(),
        };
        let quote_body = match serde_json::to_string(&template) {
            Ok(body) => body,
            Err(error) => {
                self.notify(format!("Could not prepare fee quote: {error}"));
                return;
            }
        };
        let fee = match self.ui_call("POST", "/api/fee", Some(&quote_body)) {
            Ok(value) => value
                .get("fee")
                .and_then(Value::as_u64)
                .unwrap_or_else(|| auto_fee(&template)),
            Err(_) => auto_fee(&template),
        };
        if amount.saturating_add(fee) > balance {
            self.notify(format!(
                "Insufficient balance for {name}: need {} SVC including the fee",
                format_amount(amount.saturating_add(fee))
            ));
            return;
        }
        let unsigned = UnsignedTx {
            kind: UNSIGNED_TX_TYPE.into(),
            from: address,
            to: to.clone(),
            amount,
            fee,
            nonce: pending_nonce,
            timestamp,
            public_key,
        };
        let (path, _) = self.offline_paths();
        let result = (|| -> Result<()> {
            if let Some(parent) = path.parent()
                && !parent.as_os_str().is_empty()
            {
                fs::create_dir_all(parent)?;
            }
            fs::write(&path, serde_json::to_string_pretty(&unsigned)?)
                .with_context(|| format!("writing {}", path.display()))?;
            Ok(())
        })();
        match result {
            Ok(()) => self.notify(format!(
                "Unsigned {} SVC to {} saved to {} — move it to the offline signer",
                format_amount(amount),
                short(&to, 10),
                path.display()
            )),
            Err(error) => self.notify(format!("Could not save unsigned transfer: {error:#}")),
        }
    }

    /// Step 2: on an air-gapped device, sign the unsigned envelope locally.
    /// No RPC endpoint is contacted.
    fn sign_unsigned(&mut self) {
        let Some(wallet) = self.wallet_for_signing() else {
            return;
        };
        let (path, signed_path) = self.offline_paths();
        let result = (|| -> Result<(u64, String)> {
            let raw =
                fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
            let unsigned: UnsignedTx = serde_json::from_str(&raw)
                .context("expected an svc-unsigned-tx-v1 JSON envelope")?;
            check_unsigned(&unsigned)?;
            if unsigned.from != wallet.address() || unsigned.public_key != wallet.file.public_key {
                bail!("this wallet's key does not match the sender in the unsigned transfer");
            }
            let signed = wallet.transfer_at(
                &unsigned.to,
                unsigned.amount,
                unsigned.nonce,
                unsigned.timestamp,
                Some(unsigned.fee),
            )?;
            check_transfer(&signed)?;
            if let Some(parent) = signed_path.parent()
                && !parent.as_os_str().is_empty()
            {
                fs::create_dir_all(parent)?;
            }
            fs::write(&signed_path, serde_json::to_string_pretty(&signed)?)
                .with_context(|| format!("writing {}", signed_path.display()))?;
            Ok((unsigned.amount, signed.id_hex()))
        })();
        match result {
            Ok((amount, id)) => self.notify(format!(
                "Signed {} SVC locally ({}) → {}; no network was used",
                format_amount(amount),
                short(&id, 10),
                signed_path.display()
            )),
            Err(error) => self.notify(format!("Could not sign offline transfer: {error:#}")),
        }
    }

    /// Step 3: on an online device, locally verify and broadcast a signed tx.
    fn broadcast_signed(&mut self) {
        let (_, signed_path) = self.offline_paths();
        let raw = match fs::read_to_string(&signed_path)
            .with_context(|| format!("reading {}", signed_path.display()))
        {
            Ok(raw) => raw,
            Err(error) => {
                self.notify(format!("Could not read signed transfer: {error:#}"));
                return;
            }
        };
        let tx: Transaction = match serde_json::from_str(&raw) {
            Ok(tx) => tx,
            Err(error) => {
                self.notify(format!("Malformed signed transaction JSON: {error}"));
                return;
            }
        };
        if let Err(error) = check_transfer(&tx) {
            self.notify(format!("Local signature verification failed: {error:#}"));
            return;
        }
        let body = match serde_json::to_string(&tx) {
            Ok(body) => body,
            Err(error) => {
                self.notify(format!("Could not serialize transfer: {error}"));
                return;
            }
        };
        match self.ui_call("POST", "/api/tx", Some(&body)) {
            Ok(_) => self.notify(format!(
                "Broadcast offline-signed {} SVC to {} ({})",
                format_amount(tx.amount),
                short(&tx.to, 10),
                short(&tx.id_hex(), 10)
            )),
            Err(error) => self.notify(format!("Node rejected signed transfer: {error}")),
        }
        self.next_poll = Instant::now();
    }

    /// Mine a bounded batch only when the user asks for it. There is no
    /// background miner: blocks and rewards are an explicit action.
    fn mine_blocks(&mut self, count: u64) {
        if self.manual_mining.load(Ordering::Relaxed) {
            self.notify("A manual mining batch is already running");
            return;
        }
        let Some(address) =
            default_wallet_address(&self.wallet_dir).or_else(|| self.reward_address())
        else {
            self.notify("Open or create a wallet before mining");
            return;
        };
        self.manual_mining.store(true, Ordering::Relaxed);

        let rpc = self.rpc.clone();
        let token = self.rpc_token.clone();
        let notice = self.notice.clone();
        let manual = self.manual_mining.clone();
        *notice.lock().unwrap() = format!("Mining {count} block(s) to {address}…");

        thread::spawn(move || {
            let stop = Arc::new(AtomicBool::new(false));
            let result = miner::run(
                &rpc,
                &token,
                &address,
                Some(count),
                None,
                stop,
                |outcome, mined| {
                    let fees: u64 = outcome
                        .block
                        .transactions
                        .iter()
                        .skip(1)
                        .map(|tx| tx.fee)
                        .sum();
                    let payout = outcome.block.transactions[0].amount.saturating_add(fees);
                    *notice.lock().unwrap() = format!(
                        "Mined {mined}/{count}: block #{} ({:.0} hashes, {} SVC to miner incl. {} fees)",
                        outcome.block.index,
                        outcome.hashes as f64,
                        format_amount(payout),
                        format_amount(fees)
                    );
                },
            );
            match result {
                Ok(mined) => {
                    *notice.lock().unwrap() =
                        format!("Manual batch finished: mined {mined} of {count} block(s)");
                }
                Err(error) => {
                    *notice.lock().unwrap() = format!("Manual mining failed: {error}");
                }
            }
            manual.store(false, Ordering::Relaxed);
        });
        self.next_poll = Instant::now();
    }

    /// Start continuous background mining to the default local wallet. Runs
    /// until [`Self::stop_auto_mine`] is called or the GUI exits, retrying after
    /// transient node errors so a briefly unreachable node does not end mining.
    fn start_auto_mine(&mut self) {
        if !self.auto_mine || self.auto_mine_started.load(Ordering::Relaxed) {
            return;
        }
        let Some(address) = default_wallet_address(&self.wallet_dir) else {
            self.notify("Auto-mine waiting for a default wallet");
            self.next_auto_mine = Instant::now() + Duration::from_secs(5);
            return;
        };
        let stop = Arc::new(AtomicBool::new(false));
        self.auto_mine_stop = stop.clone();
        self.auto_mine_started.store(true, Ordering::Relaxed);
        let rpc = self.rpc.clone();
        let token = self.rpc_token.clone();
        let notice = self.notice.clone();
        let started = self.auto_mine_started.clone();
        *notice.lock().unwrap() = format!("Auto-mining to {address}");
        thread::spawn(move || {
            let mut failure_sleep = Duration::from_secs(5);
            while !stop.load(Ordering::Relaxed) {
                *notice.lock().unwrap() = format!("Auto-mining to {address}");
                let result = miner::run(
                    &rpc,
                    &token,
                    &address,
                    None,
                    None,
                    stop.clone(),
                    |outcome, mined| {
                        let fees: u64 = outcome
                            .block
                            .transactions
                            .iter()
                            .skip(1)
                            .map(|tx| tx.fee)
                            .sum();
                        let payout = outcome.block.transactions[0].amount.saturating_add(fees);
                        *notice.lock().unwrap() = format!(
                            "Auto-mined {mined} block(s): #{} ({:.0} hashes, {} SVC to miner incl. {} fees)",
                            outcome.block.index,
                            outcome.hashes as f64,
                            format_amount(payout),
                            format_amount(fees)
                        );
                    },
                );
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                match result {
                    Ok(_) => failure_sleep = Duration::from_secs(2),
                    Err(error) => {
                        let text = error.to_string();
                        if text.contains("does not extend the tip")
                            || text.contains("stale")
                            || text.contains("orphan")
                        {
                            // Another miner won the race while this one was
                            // grinding. Fetch a fresh template immediately.
                            *notice.lock().unwrap() =
                                "Auto-mine: tip advanced, retrying…".to_string();
                            failure_sleep = Duration::from_secs(1);
                        } else if text.contains("all RPC endpoints failed")
                            || text.contains("cannot reach node")
                            || text.contains("timed out")
                            || text.contains("connection")
                        {
                            // The in-process node is briefly busy or still
                            // starting; keep a steady short retry instead of
                            // surfacing a scary permanent pause.
                            *notice.lock().unwrap() =
                                "Auto-mine waiting for local node…".to_string();
                            failure_sleep = Duration::from_secs(5);
                        } else {
                            *notice.lock().unwrap() = format!("Auto-mine paused: {error}");
                            failure_sleep = (failure_sleep * 2).min(Duration::from_secs(15));
                        }
                    }
                }
                thread::sleep(failure_sleep);
            }
            started.store(false, Ordering::Relaxed);
        });
        self.next_poll = Instant::now();
    }

    /// Stop the background auto-miner. The worker thread exits on its next
    /// stop check and clears the started flag.
    fn stop_auto_mine(&mut self) {
        self.auto_mine_stop.store(true, Ordering::Relaxed);
        self.notify("Auto-mining stopped");
    }
}

/// One endpoint chosen for the whole poll, plus the tip comparison across all
/// configured endpoints. Mixing endpoints between balance, headers and proofs
/// was the main cause of the GUI reporting a partial SPV state.
struct EndpointChoice {
    base: String,
    endpoints_checked: usize,
    agreement: bool,
    target: u64,
}

fn choose_endpoint(
    agent: &ureq::Agent,
    rpc: &str,
    token: &str,
    verified_height: u64,
) -> EndpointChoice {
    let endpoints = parse_rpc_endpoints(rpc);
    let mut tips = Vec::new();
    let mut unique = std::collections::BTreeSet::new();
    let mut best: Option<(String, u64)> = None;
    for base in &endpoints {
        match get_retry(agent, base, token, "/api/tip") {
            Ok(tip) => {
                let height = tip.get("height").and_then(Value::as_u64).unwrap_or(0);
                unique.insert((height, field(&tip, "hash").to_string()));
                let near_verified = verified_height <= height;
                let better = best.as_ref().is_none_or(|(_, current)| {
                    (height, near_verified) > (*current, verified_height <= *current)
                });
                if better {
                    best = Some((base.clone(), height));
                }
                tips.push(base.clone());
            }
            Err(error) => {
                // Record the failure for diagnostics; endpoint stays in the count.
                tracing::debug!("tip from {base}: {error:#}");
                tips.push(base.clone());
            }
        }
    }
    let (base, target) = best.unwrap_or_else(|| {
        (
            endpoints.first().cloned().unwrap_or_default(),
            verified_height,
        )
    });
    EndpointChoice {
        base,
        endpoints_checked: tips.len().max(1),
        agreement: !unique.is_empty() && unique.len() == 1,
        target,
    }
}

/// Retry a transient GET once. Individual network hiccups should not blank a
/// wallet balance or mark the SPV chain as failed.
fn get_retry(agent: &ureq::Agent, base: &str, token: &str, path: &str) -> Result<Value> {
    let mut last = None;
    for attempt in 0..2 {
        match call_agent(agent, base, token, "GET", path, None) {
            Ok(value) => return Ok(value),
            Err(error) => {
                last = Some(error);
                if attempt == 0 {
                    thread::sleep(Duration::from_millis(150));
                }
            }
        }
    }
    Err(last.unwrap_or_else(|| anyhow!("no response from {base}")))
}

fn fetch_agent<F>(
    agent: &ureq::Agent,
    base: &str,
    token: &str,
    path: &str,
    next: &mut Snapshot,
    field: F,
) where
    F: FnOnce(&mut Snapshot, Value),
{
    match get_retry(agent, base, token, path) {
        Ok(value) => field(next, value),
        Err(error) => next.error = Some(error.to_string()),
    }
}

/// Independently verify the header chain and payment proofs reported by the
/// node. A node's balance/history answer is never treated as proof of payment:
/// every confirmed wallet transaction must have a valid Merkle proof against a
/// locally validated proof-of-work header.
fn sync_spv(
    agent: &ureq::Agent,
    base: &str,
    token: &str,
    light: &Arc<Mutex<LightClient>>,
    choice: &EndpointChoice,
    next: &mut Snapshot,
) -> Value {
    let mut spv = json!({ "status": "syncing" });
    let target = choice.target;
    let agreement = choice.agreement;
    spv["endpoints_checked"] = json!(choice.endpoints_checked);
    spv["tip_agreement"] = json!(agreement);
    spv["target_height"] = json!(target);
    if !agreement {
        spv["warning"] = json!("configured nodes disagree about the chain tip");
    }

    let mut client = light.lock().unwrap();
    let now_ts = now();
    let mut fetch_error = None;
    let mut validation_error = None;
    for _ in 0..64 {
        if client.height() >= target {
            break;
        }
        let from = client.height() + 1;
        let path = format!("/api/headers?from={from}&count=1000");
        let Ok(value) = get_retry(agent, base, token, &path) else {
            fetch_error = Some(format!("could not fetch headers from {from}"));
            break;
        };
        let Ok(batch) = serde_json::from_value::<Vec<Header>>(value) else {
            validation_error = Some("node returned malformed headers".into());
            break;
        };
        if batch.is_empty() {
            break;
        }
        if let Err(first_error) = client.add_headers(&batch, now_ts) {
            // Try a bounded reorganization from a recent common ancestor.
            let reorg_start = client.height().saturating_sub(99).max(1);
            let path = format!("/api/headers?from={reorg_start}&count=1000");
            let Ok(value) = get_retry(agent, base, token, &path) else {
                validation_error = Some(first_error.to_string());
                break;
            };
            let Ok(candidate) = serde_json::from_value::<Vec<Header>>(value) else {
                validation_error = Some(first_error.to_string());
                break;
            };
            let mut recovered = None;
            for cut in (reorg_start..=client.height()).rev() {
                let Ok(offset) = usize::try_from(cut - reorg_start) else {
                    continue;
                };
                let Some(suffix) = candidate.get(offset..).filter(|s| !s.is_empty()) else {
                    continue;
                };
                let mut trial = client.clone();
                trial.reorg_from(cut);
                if trial.add_headers(suffix, now_ts).is_ok() {
                    recovered = Some(trial);
                    break;
                }
            }
            if let Some(trial) = recovered {
                *client = trial;
            } else {
                validation_error = Some(first_error.to_string());
                break;
            }
        }
    }

    let mut verified_payments = 0usize;
    let mut failed_payments = Vec::new();
    let mut proof_unavailable = false;
    if let Some(activity) = next.activity.as_mut().and_then(Value::as_array_mut) {
        for entry in activity.iter_mut().take(60) {
            if entry.get("pending").and_then(Value::as_bool) == Some(true) {
                entry["spv"] = json!("unconfirmed");
                continue;
            }
            let Some(txid) = entry.get("id").and_then(Value::as_str) else {
                continue;
            };
            let Ok(value) = get_retry(agent, base, token, &format!("/api/proof?txid={txid}"))
            else {
                proof_unavailable = true;
                entry["spv"] = json!("proof unavailable");
                continue;
            };
            match serde_json::from_value::<TxProof>(value) {
                Ok(proof) => match client.verify_payment(&proof) {
                    Ok(()) => {
                        verified_payments += 1;
                        entry["spv"] = json!("verified");
                        entry["confirmations"] =
                            json!(client.height().saturating_sub(proof.header.index) + 1);
                    }
                    Err(e) => {
                        failed_payments.push(format!("{txid}: {e}"));
                        entry["spv"] = json!("failed");
                    }
                },
                Err(e) => {
                    failed_payments.push(format!("{txid}: malformed proof ({e})"));
                    entry["spv"] = json!("failed");
                }
            }
        }
    }

    spv["verified_height"] = json!(client.height());
    spv["verified_tip"] = json!(client.tip().hash_hex());
    spv["verified_payments"] = json!(verified_payments);
    if !failed_payments.is_empty() {
        spv["payment_errors"] = json!(failed_payments);
    }
    let invalid = validation_error.is_some();
    if let Some(error) = validation_error.or(fetch_error) {
        spv["error"] = json!(error);
        // Validation failures are real; transient fetch errors retry next poll.
        spv["status"] = json!(if invalid { "partial" } else { "syncing" });
    } else if !agreement || !failed_payments.is_empty() {
        spv["status"] = json!("partial");
    } else if proof_unavailable {
        spv["status"] = json!("syncing");
    } else if client.height() >= target {
        spv["status"] = json!("verified");
    } else {
        spv["status"] = json!("syncing");
    }
    spv
}

fn array(value: &Option<Value>) -> &[Value] {
    value
        .as_ref()
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
}

fn field<'a>(value: &'a Value, name: &str) -> &'a str {
    value.get(name).and_then(Value::as_str).unwrap_or("—")
}

fn number(value: &Value, name: &str) -> String {
    value
        .get(name)
        .and_then(Value::as_u64)
        .map(|n| n.to_string())
        .unwrap_or_else(|| "—".into())
}

fn decimal(value: &Value, name: &str) -> String {
    value
        .get(name)
        .and_then(Value::as_f64)
        .map(|n| format!("{n:.2}"))
        .unwrap_or_else(|| "—".into())
}

fn short(value: &str, length: usize) -> String {
    if value.len() > length * 2 {
        format!("{}…{}", &value[..length], &value[value.len() - length..])
    } else {
        value.to_string()
    }
}

impl Drop for App {
    fn drop(&mut self) {
        // Gracefully signal the in-process node and stop its runtime.
        if let Some(mut node) = self.node_child.take() {
            node.shutdown();
        }
    }
}

/// Gold-on-black theme matching the SaveCoins coin icon, applied to every
/// egui window so the desktop GUI looks like the Android app and website.
fn apply_theme(ctx: &egui::Context) {
    const GOLD_HI: egui::Color32 = egui::Color32::from_rgb(255, 220, 120);
    const CREAM: egui::Color32 = egui::Color32::from_rgb(246, 240, 226);
    const DIM: egui::Color32 = egui::Color32::from_rgb(183, 167, 138);

    let theme = ctx.theme();
    let mut style = (*ctx.style_of(theme)).clone();
    let mut visuals = egui::Visuals::dark();
    visuals.panel_fill = egui::Color32::from_rgb(20, 17, 11);
    visuals.window_fill = egui::Color32::from_rgb(10, 8, 6);
    visuals.extreme_bg_color = egui::Color32::from_rgb(8, 6, 4);
    visuals.faint_bg_color = egui::Color32::from_rgb(28, 23, 14);
    visuals.code_bg_color = egui::Color32::from_rgb(16, 13, 7);
    visuals.override_text_color = Some(CREAM);
    visuals.hyperlink_color = GOLD_HI;
    visuals.selection.bg_fill = egui::Color32::from_rgb(110, 82, 21);
    visuals.selection.stroke.color = GOLD_HI;
    visuals.widgets.noninteractive.bg_fill = visuals.panel_fill;
    visuals.widgets.noninteractive.weak_bg_fill = visuals.panel_fill;
    visuals.widgets.noninteractive.fg_stroke.color = DIM;
    visuals.widgets.inactive.bg_fill = egui::Color32::from_rgb(38, 30, 16);
    visuals.widgets.inactive.weak_bg_fill = visuals.widgets.inactive.bg_fill;
    visuals.widgets.inactive.fg_stroke.color = CREAM;
    visuals.widgets.hovered.bg_fill = egui::Color32::from_rgb(61, 47, 20);
    visuals.widgets.hovered.weak_bg_fill = visuals.widgets.hovered.bg_fill;
    visuals.widgets.hovered.fg_stroke.color = GOLD_HI;
    // Keep active surfaces dark-gold so the bright active/strong text has
    // contrast. egui derives ALL `strong()` label colors from
    // `widgets.active.fg_stroke`, so this must stay light (the old ink color
    // made every bold chain value invisible on the dark panels).
    visuals.widgets.active.bg_fill = egui::Color32::from_rgb(94, 70, 18);
    visuals.widgets.active.weak_bg_fill = visuals.widgets.active.bg_fill;
    visuals.widgets.active.fg_stroke.color = GOLD_HI;
    visuals.widgets.noninteractive.corner_radius = 8.0.into();
    visuals.widgets.inactive.corner_radius = 8.0.into();
    visuals.widgets.hovered.corner_radius = 8.0.into();
    visuals.widgets.active.corner_radius = 8.0.into();
    style.visuals = visuals;
    style.spacing.button_padding = egui::vec2(12.0, 6.0);
    ctx.set_style_of(theme, style);
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        apply_theme(ctx);
        self.poll();
        // Detect an in-process node task that ended so auto-restart can replace it.
        if let Some(node) = self.node_child.as_mut()
            && let Some(error) = node.poll_exit()
        {
            tracing::warn!("in-process node exited: {error}");
            self.node_child = None;
            self.next_start = Instant::now() + Duration::from_secs(5);
        }
        if self.auto_node
            && self.snapshot.lock().unwrap().error.is_some()
            && self.node_child.is_none()
            && Instant::now() >= self.next_start
        {
            self.start_node();
        }
        if self.auto_mine
            && self.snapshot.lock().unwrap().error.is_none()
            && !self.auto_mine_started.load(Ordering::Relaxed)
            && Instant::now() >= self.next_auto_mine
        {
            self.next_auto_mine = Instant::now() + Duration::from_secs(5);
            self.start_auto_mine();
        }
        ctx.request_repaint_after(Duration::from_millis(500));
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        egui::Frame::central_panel(ui.style()).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.heading("SaveCoins");
                ui.label("svc-v2 · P-521/SHA-512 early beta");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    for (index, tab) in TABS.iter().enumerate() {
                        let selected = self.tab == index;
                        let label = egui::RichText::new(*tab).color(if selected {
                            egui::Color32::from_rgb(24, 17, 5)
                        } else {
                            egui::Color32::from_rgb(246, 240, 226)
                        });
                        let tab_button = egui::Button::new(label)
                            .fill(if selected {
                                egui::Color32::from_rgb(245, 197, 66)
                            } else {
                                egui::Color32::TRANSPARENT
                            })
                            .stroke(egui::Stroke::new(0.0, egui::Color32::TRANSPARENT));
                        if ui.add(tab_button).clicked() {
                            self.tab = index;
                        }
                    }
                });
            });
            ui.separator();
            ui.horizontal(|ui| {
                ui.label("Node RPC");
                ui.text_edit_singleline(&mut self.rpc);
                if ui.button("Refresh now").clicked() {
                    self.next_poll = Instant::now();
                }
            });
            let notice = self.notice.lock().unwrap().clone();
            if !notice.is_empty() {
                ui.colored_label(egui::Color32::from_rgb(245, 197, 66), notice);
            }

            let snapshot = self.snapshot.lock().unwrap().clone();
            if let Some(spv) = &snapshot.spv {
                let status = field(spv, "status");
                let height = number(spv, "verified_height");
                let label = if status == "verified" {
                    format!("SPV verified · header {height}")
                } else {
                    format!("SPV {status} · header {height}")
                };
                let color = if status == "verified" {
                    egui::Color32::from_rgb(245, 197, 66)
                } else {
                    egui::Color32::YELLOW
                };
                ui.colored_label(color, label);
                if spv.get("warning").is_some() || spv.get("error").is_some() {
                    ui.small(
                        spv.get("error")
                            .or_else(|| spv.get("warning"))
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                    );
                }
            }
            if let Some(error) = &snapshot.error {
                ui.colored_label(egui::Color32::RED, format!("RPC: {error}"));
            }
            ui.separator();
            egui::ScrollArea::vertical().show(ui, |ui| match self.tab {
                0 => self.overview(ui, &snapshot),
                1 => self.network(ui, &snapshot),
                2 => self.wallets(ui, &snapshot),
                3 => self.miner_tab(ui, &snapshot),
                _ => self.chain(ui, &snapshot),
            });
        });
    }
}

impl App {
    fn overview(&mut self, ui: &mut egui::Ui, snapshot: &Snapshot) {
        let Some(status) = &snapshot.status else {
            ui.heading("Node unreachable");
            ui.label(format!("Trying to reach {}", self.rpc));
            if let Some(error) = &snapshot.error {
                ui.colored_label(egui::Color32::YELLOW, format!("Last error: {error}"));
            }
            ui.small("The GUI keeps retrying every 2 seconds. If this is the public node, it may be temporarily offline.");
            ui.horizontal(|ui| {
                if ui.button("Retry now").clicked() {
                    self.next_poll = Instant::now();
                }
                if ui.button("Start local node").clicked() {
                    self.start_node();
                }
            });
            return;
        };
        ui.heading("Chain");
        ui.horizontal_wrapped(|ui| {
            for (label, value) in [
                ("height", number(status, "height")),
                ("tip", short(field(status, "tip"), 8)),
                ("difficulty bits", number(status, "bits")),
                ("difficulty", decimal(status, "difficulty")),
                ("pieces", number(status, "pieces")),
                ("peers", number(status, "peers")),
                ("mempool", number(status, "mempool")),
                ("protocol", number(status, "protocol")),
            ] {
                ui.group(|ui| {
                    ui.vertical(|ui| {
                        ui.strong(value);
                        ui.small(label);
                    });
                });
            }
        });
        ui.separator();
        ui.heading("Node endpoints / log");
        if self.node_child.is_some() {
            ui.label("Local node running in-process (native Rust)");
        }
        if let Some(identity) = &snapshot.identity {
            let onion = field(identity, "endpoint");
            let clearnet = field(identity, "clearnet");
            ui.horizontal(|ui| {
                ui.label("LAN / clearnet");
                ui.monospace(clearnet);
                if ui
                    .add_enabled(clearnet != "—", egui::Button::new("Copy"))
                    .clicked()
                {
                    ui.ctx().copy_text(clearnet.to_string());
                }
            });
            ui.horizontal(|ui| {
                ui.label("Tor / onion");
                ui.monospace(onion);
                if ui
                    .add_enabled(onion != "—", egui::Button::new("Copy"))
                    .clicked()
                {
                    ui.ctx().copy_text(onion.to_string());
                }
            });
            ui.horizontal(|ui| {
                ui.label("RPC (local only)");
                ui.monospace(&self.rpc);
                if ui.button("Copy").clicked() {
                    ui.ctx().copy_text(self.rpc.clone());
                }
            });
            ui.small(
                "On another device, paste one of the endpoint lines into Network → Add peer. Do not use the RPC address as a peer endpoint.",
            );
            ui.separator();
            ui.horizontal(|ui| {
                ui.label("directory key");
                ui.monospace(short(field(identity, "dht_key"), 12));
            });
            ui.horizontal(|ui| {
                ui.label("identity key");
                ui.monospace(short(field(identity, "public_key"), 12));
            });
            ui.horizontal(|ui| {
                ui.label("published miner");
                ui.monospace(short(field(status, "miner"), 12));
            });
        } else {
            ui.label("Identity unavailable");
        }
        ui.separator();
        if self.node_child.is_some() {
            ui.horizontal(|ui| {
                ui.strong("In-process node log");
                if ui.button("Copy tail").clicked() {
                    ui.ctx().copy_text(snapshot.log.clone().unwrap_or_default());
                }
            });
            ui.small(format!(
                "File: {}",
                self.data_dir.join("gui-node.log").display()
            ));
            ui.collapsing("Show last 30 lines", |ui| {
                egui::ScrollArea::vertical()
                    .max_height(180.0)
                    .show(ui, |ui| {
                        ui.monospace(snapshot.log.as_deref().unwrap_or("Waiting for log…"));
                    });
            });
        } else {
            ui.small(
                "Node log is shown only for nodes started by this GUI. For an existing node, use that node's console or log file.",
            );
        }
    }

    fn network(&mut self, ui: &mut egui::Ui, snapshot: &Snapshot) {
        ui.heading("First contacts");
        ui.horizontal(|ui| {
            ui.text_edit_singleline(&mut self.peer_input);
            if ui.button("Add peer").clicked() {
                self.add_peer();
            }
        });
        ui.label(
            "Enter an onion:80 or clearnet host:port endpoint. One invitation is enough; Bitcoin-style addr gossip discovers peers afterwards.",
        );
        let paused = snapshot
            .peer_status
            .as_ref()
            .and_then(|status| status.get("paused"))
            .and_then(Value::as_bool)
            == Some(true);
        ui.horizontal(|ui| {
            if ui.button("Pause P2P").clicked() {
                self.clear_peers();
            }
            if ui.button("Resume P2P").clicked() {
                self.resume_peers();
            }
            if paused {
                ui.colored_label(
                    egui::Color32::from_rgb(255, 200, 100),
                    "P2P paused · RPC only",
                );
            } else if let Some(connected) = snapshot
                .peer_status
                .as_ref()
                .and_then(|status| status.get("connected"))
                .and_then(Value::as_u64)
            {
                ui.label(format!("Connected peers: {connected}"));
            }
        });
        ui.small(
            "Pause keeps the peer roster and seeds so Resume reconnects immediately. Peer lists can no longer be wiped over RPC; a destructive reset needs filesystem access to the data directory. Pause/Resume require the node's admin token.",
        );
        let seeds = array(&snapshot.seeds);
        if !seeds.is_empty() {
            ui.collapsing(format!("Saved seeds ({})", seeds.len()), |ui| {
                for seed in seeds {
                    ui.monospace(seed.as_str().unwrap_or_default());
                }
            });
        }
        ui.separator();

        ui.heading(format!(
            "Connected / known peers ({})",
            array(&snapshot.peers).len()
        ));
        egui::Grid::new("peers-grid").striped(true).show(ui, |ui| {
            ui.strong("endpoint");
            ui.strong("height");
            ui.strong("tip");
            ui.strong("seen");
            ui.end_row();
            for peer in array(&snapshot.peers) {
                ui.monospace(field(peer, "endpoint"));
                ui.label(number(peer, "height"));
                ui.monospace(short(field(peer, "tip"), 8));
                ui.label(number(peer, "last_seen"));
                ui.end_row();
            }
        });
    }

    fn wallets(&mut self, ui: &mut egui::Ui, snapshot: &Snapshot) {
        ui.heading("Create wallet");
        ui.horizontal(|ui| {
            ui.label("name");
            ui.text_edit_singleline(&mut self.new_name);
            if ui.button("Create").clicked() {
                self.create_wallet();
            }
        });
        ui.horizontal(|ui| {
            ui.label("password (optional)");
            ui.add_sized(
                [240.0, 20.0],
                egui::TextEdit::singleline(&mut self.new_password).password(true),
            );
        });
        ui.horizontal(|ui| {
            ui.label("confirm password");
            ui.add_sized(
                [240.0, 20.0],
                egui::TextEdit::singleline(&mut self.new_password_confirm).password(true),
            );
        });
        ui.small("Leave both blank for an unencrypted wallet. Encrypted keys are sealed with PBKDF2 + AES-GCM.");
        ui.separator();

        ui.heading(format!("Wallets ({})", self.wallets.len()));
        if self.wallets.is_empty() {
            ui.label("No wallets yet. Create one above.");
            return;
        }
        egui::Grid::new("wallets-grid")
            .striped(true)
            .show(ui, |ui| {
                ui.strong("name");
                ui.strong("address");
                ui.strong("balance");
                ui.strong("nonce");
                ui.strong("key");
                ui.end_row();
                for account in array(&snapshot.accounts) {
                    let name = field(account, "name");
                    if ui
                        .selectable_label(self.selected.as_deref() == Some(name), name)
                        .clicked()
                    {
                        self.select_wallet(name.to_string());
                    }
                    ui.monospace(short(field(account, "address"), 8));
                    if let Some(balance) = account.get("balance").and_then(Value::as_u64) {
                        ui.monospace(format_amount(balance));
                    } else if let Some(error) = account.get("error").and_then(Value::as_str) {
                        ui.colored_label(egui::Color32::YELLOW, "offline");
                        ui.label(error)
                            .on_hover_text("Balance could not be read from the node");
                    } else {
                        ui.small("syncing…");
                    }
                    ui.monospace(number(account, "nonce"));
                    let encrypted = account
                        .get("plain")
                        .and_then(Value::as_bool)
                        .map(|plain| !plain)
                        .unwrap_or(false);
                    ui.label(if encrypted { "encrypted" } else { "plain" });
                    ui.end_row();
                }
            });
        let Some(selected) = self.selected.clone() else {
            return;
        };
        ui.separator();
        ui.heading("Backup and restore");
        ui.label(
            "Export the selected wallet file for a USB drive. The file is the key; the server never holds it.",
        );
        ui.horizontal(|ui| {
            ui.label("wallet file");
            ui.add_sized(
                [380.0, 20.0],
                egui::TextEdit::singleline(&mut self.backup_path)
                    .hint_text("destination path (blank = next to the wallet folder)"),
            );
            if ui.button("Export wallet").clicked() {
                self.export_wallet(&selected);
            }
        });
        ui.horizontal(|ui| {
            ui.label("import");
            ui.add_sized(
                [380.0, 20.0],
                egui::TextEdit::singleline(&mut self.import_path)
                    .hint_text("path to a wallet backup (.json or .svc-wallet)"),
            );
            if ui.button("Import wallet").clicked() {
                self.import_wallet();
            }
        });
        ui.horizontal(|ui| {
            ui.label("chain file");
            ui.add_sized(
                [380.0, 20.0],
                egui::TextEdit::singleline(&mut self.chain_path)
                    .hint_text("destination chain.jsonl (blank = next to the wallet folder)"),
            );
            if ui.button("Download chain").clicked() {
                self.download_chain();
            }
        });
        ui.small(
            "A chain backup is replayed and verified block by block before it is saved. Wallet files stay local.",
        );
        let account = array(&snapshot.accounts)
            .iter()
            .find(|account| field(account, "name") == selected.as_str());
        let encrypted = account
            .and_then(|account| account.get("plain").and_then(Value::as_bool))
            .map(|plain| !plain)
            .unwrap_or_else(|| {
                wallet_addresses(&self.wallet_dir)
                    .iter()
                    .find(|(name, _, _)| name == &selected)
                    .is_some_and(|(_, _, plain)| !plain)
            });
        let unlocked = self
            .unlocked
            .as_ref()
            .filter(|(owner, _)| owner == &selected)
            .map(|(_, wallet)| wallet.clone());

        ui.separator();
        ui.heading(format!("Selected: {selected}"));
        ui.horizontal(|ui| {
            ui.label(if encrypted {
                "encrypted"
            } else {
                "unencrypted"
            });
            if unlocked.is_some() {
                ui.colored_label(
                    egui::Color32::from_rgb(245, 197, 66),
                    "unlocked for this session",
                );
                if ui.button("Lock").clicked() {
                    self.lock_wallet();
                }
            } else if encrypted {
                ui.colored_label(egui::Color32::YELLOW, "locked");
            } else {
                ui.colored_label(egui::Color32::from_rgb(245, 197, 66), "ready to sign");
            }
        });
        if encrypted && unlocked.is_none() {
            ui.label("Enter the wallet password to sign or change encryption.");
            ui.horizontal(|ui| {
                ui.label("password");
                let response = ui.add_sized(
                    [240.0, 20.0],
                    egui::TextEdit::singleline(&mut self.password).password(true),
                );
                if ui.button("Unlock").clicked()
                    || (response.lost_focus()
                        && ui.input(|input| input.key_pressed(egui::Key::Enter)))
                {
                    self.unlock_wallet();
                }
            });
            ui.small("The decrypted key stays in this GUI session and is never sent to the node.");
            return;
        }
        let wallet = match unlocked {
            Some(wallet) => wallet,
            None => {
                let Some(wallet) = self.wallet_for_signing() else {
                    return;
                };
                wallet
            }
        };
        ui.horizontal(|ui| {
            ui.label("address");
            ui.monospace(wallet.address());
        });
        if let Some(account) = account {
            let balance = account.get("balance").and_then(Value::as_u64).unwrap_or(0);
            ui.label(format!(
                "Synced balance: {} SVC · next nonce: {}",
                format_amount(balance),
                number(account, "nonce")
            ));
            ui.small("Refreshed from the node every 2 seconds.");
        }

        ui.separator();
        ui.heading("Wallet encryption");
        ui.horizontal(|ui| {
            ui.label("new password");
            ui.add_sized(
                [240.0, 20.0],
                egui::TextEdit::singleline(&mut self.manage_password).password(true),
            );
        });
        ui.horizontal(|ui| {
            ui.label("confirm password");
            ui.add_sized(
                [240.0, 20.0],
                egui::TextEdit::singleline(&mut self.manage_password_confirm).password(true),
            );
        });
        ui.horizontal(|ui| {
            let label = if encrypted {
                "Change password"
            } else {
                "Encrypt wallet"
            };
            if ui.button(label).clicked() {
                let password = self.manage_password.clone();
                self.set_wallet_password(&password);
            }
            if encrypted && ui.button("Remove password").clicked() {
                self.remove_wallet_password();
            }
        });
        ui.small("The saved wallet file is rewritten locally; keys are never uploaded.");
        ui.separator();
        ui.heading("Receive");
        let mut display_address = wallet.address().to_string();
        ui.add_sized(
            [520.0, 20.0],
            egui::TextEdit::singleline(&mut display_address).clip_text(true),
        );
        ui.horizontal(|ui| {
            if ui.button("Copy address").clicked() {
                ui.ctx().copy_text(wallet.address().to_string());
            }
            let uri = match parse_amount(&self.amount) {
                Ok(amount) => format!("svc:{}?amount={}", wallet.address(), format_amount(amount)),
                Err(_) => format!("svc:{}", wallet.address()),
            };
            if ui.button("Copy payment URI").clicked() {
                ui.ctx().copy_text(uri);
            }
            ui.small("Share this address so another wallet can send to you.");
        });
        ui.collapsing("Show QR code", |ui| {
            let code = match qrcode::QrCode::new(wallet.address().as_bytes()) {
                Ok(code) => code,
                Err(error) => {
                    ui.colored_label(egui::Color32::RED, format!("QR error: {error}"));
                    return;
                }
            };
            let modules = code.width();
            let colors = code.to_colors();
            let scale = 4.0;
            // One quiet-zone module on each side keeps phone cameras happy.
            let side = (modules as f32 + 2.0) * scale;
            let (response, painter) =
                ui.allocate_painter(egui::vec2(side, side), egui::Sense::hover());
            painter.rect_filled(response.rect, 0.0, egui::Color32::WHITE);
            for y in 0..modules {
                for x in 0..modules {
                    if colors[y * modules + x] == qrcode::Color::Dark {
                        let origin = response.rect.min
                            + egui::vec2((x as f32 + 1.0) * scale, (y as f32 + 1.0) * scale);
                        painter.rect_filled(
                            egui::Rect::from_min_size(origin, egui::vec2(scale, scale)),
                            0.0,
                            egui::Color32::BLACK,
                        );
                    }
                }
            }
            ui.small(format!(
                "{} modules · scan with the Android wallet's recipient scanner.",
                modules
            ));
        });
        if account.is_none() {
            if let Some(error) = &snapshot.error {
                ui.colored_label(
                    egui::Color32::YELLOW,
                    format!("Wallet data unavailable: {error}"),
                );
            } else {
                ui.label("Syncing wallet with node…");
            }
        }
        if let Some(address) = account.map(|account| field(account, "address")) {
            ui.separator();
            ui.heading("Recent activity");
            let activity: Vec<&Value> = array(&snapshot.activity)
                .iter()
                .filter(|tx| field(tx, "from") == address || field(tx, "to") == address)
                .take(10)
                .collect();
            if activity.is_empty() {
                ui.small("No confirmed or pending transactions yet.");
            }
            for tx in activity {
                let pending = tx.get("pending").and_then(Value::as_bool).unwrap_or(false);
                let amount = tx.get("amount").and_then(Value::as_u64).unwrap_or(0);
                ui.horizontal(|ui| {
                    ui.monospace(if pending {
                        "pending".to_string()
                    } else {
                        format!("#{}", number(tx, "block"))
                    });
                    ui.monospace(short(field(tx, "id"), 8));
                    ui.label(format!(
                        "{} → {}",
                        short(field(tx, "from"), 7),
                        short(field(tx, "to"), 7)
                    ));
                    let fee = tx.get("fee").and_then(Value::as_u64).unwrap_or(0);
                    ui.monospace(format!(
                        "{} SVC · fee {}",
                        format_amount(amount),
                        format_amount(fee)
                    ));
                });
            }
        }
        ui.separator();

        ui.heading("Send");
        let mut recipients: Vec<(String, String)> = wallet_addresses(&self.wallet_dir)
            .into_iter()
            .filter(|(name, _, _)| name != &selected)
            .map(|(name, address, _)| (format!("wallet: {name}"), address))
            .collect();
        for contact in &self.contacts {
            let label = if contact.name.trim().is_empty() {
                format!("contact: {}", short(&contact.address, 10))
            } else {
                format!("contact: {}", contact.name)
            };
            recipients.push((label, contact.address.clone()));
        }
        ui.horizontal(|ui| {
            ui.label("recipient");
            egui::ComboBox::from_id_salt("recipient-wallet")
                .selected_text(self.recipient.as_deref().unwrap_or("custom address"))
                .show_ui(ui, |ui| {
                    if ui
                        .selectable_value(&mut self.recipient, None, "custom address")
                        .clicked()
                    {
                        self.to.clear();
                    }
                    for (name, address) in &recipients {
                        if ui
                            .selectable_value(&mut self.recipient, Some(name.clone()), name)
                            .clicked()
                        {
                            self.to = address.clone();
                        }
                    }
                });
        });
        ui.horizontal(|ui| {
            ui.label("to");
            ui.add_sized([360.0, 20.0], egui::TextEdit::singleline(&mut self.to));
        });
        ui.horizontal(|ui| {
            ui.label("contact name");
            ui.add_sized(
                [180.0, 20.0],
                egui::TextEdit::singleline(&mut self.contact_name),
            );
            if ui.button("Save contact").clicked() {
                let address = self.to.trim().to_string();
                self.remember_contact(&address);
            }
        });
        if !self.contacts.is_empty() {
            ui.small("Saved contacts:");
            let contacts = self.contacts.clone();
            for contact in contacts {
                ui.horizontal(|ui| {
                    let label = if contact.name.trim().is_empty() {
                        short(&contact.address, 12)
                    } else {
                        format!("{} ({})", contact.name, short(&contact.address, 8))
                    };
                    if ui.button(label).clicked() {
                        self.to = contact.address.clone();
                        self.recipient = Some(if contact.name.trim().is_empty() {
                            format!("contact: {}", short(&contact.address, 10))
                        } else {
                            format!("contact: {}", contact.name)
                        });
                    }
                    if ui.small_button("Remove").clicked() {
                        self.remove_contact(&contact.address);
                    }
                });
            }
        }
        ui.horizontal(|ui| {
            ui.label("amount");
            ui.text_edit_singleline(&mut self.amount);
        });
        let estimated_fee = match parse_amount(&self.amount) {
            Ok(amount) if amount > 0 => {
                let from = self
                    .selected
                    .as_ref()
                    .and_then(|name| {
                        wallet_addresses(&self.wallet_dir)
                            .into_iter()
                            .find(|(wallet, _, _)| wallet == name)
                            .map(|(_, address, _)| address)
                    })
                    .unwrap_or_default();
                auto_fee(&Transaction {
                    from,
                    to: self.to.trim().to_string(),
                    amount,
                    fee: 0,
                    nonce: 0,
                    timestamp: now(),
                    public_key: "0".repeat(134),
                    signature: String::new(),
                })
            }
            _ => 0,
        };
        ui.small(format!(
            "Automatic Bitcoin-style fee: ≈ {} SVC (size × {} base units/byte) → miner that confirms the transfer",
            format_amount(estimated_fee),
            savecoins::core::tx::FEE_RATE_PER_BYTE
        ));
        ui.horizontal(|ui| {
            if ui.button("Sign and broadcast").clicked() {
                self.send();
            }
            if ui.button("Mine 1 block").clicked() {
                self.mine_blocks(1);
            }
        });
        ui.separator();
        ui.heading("Offline signing (air-gapped)");
        ui.small(concat!(
            "1) Online watch-only device: prepare an unsigned transfer from the recipient/amount above. ",
            "2) Offline device holding the key: sign the file locally. ",
            "3) Online device: verify the signature locally and broadcast. The private key never leaves its device."
        ));
        ui.horizontal(|ui| {
            ui.label("unsigned file");
            ui.add_sized(
                [380.0, 20.0],
                egui::TextEdit::singleline(&mut self.unsigned_path)
                    .hint_text("blank = <wallet dir>/unsigned-tx.json"),
            );
            if ui.button("1. Prepare unsigned tx").clicked() {
                self.prepare_unsigned();
            }
        });
        ui.horizontal(|ui| {
            ui.label("signed file");
            ui.add_sized(
                [380.0, 20.0],
                egui::TextEdit::singleline(&mut self.signed_path)
                    .hint_text("blank = unsigned file's folder/signed-tx.json"),
            );
        });
        ui.horizontal(|ui| {
            if ui.button("2. Sign unsigned tx offline").clicked() {
                self.sign_unsigned();
            }
            if ui.button("3. Broadcast signed tx").clicked() {
                self.broadcast_signed();
            }
        });
        ui.separator();
        ui.small("Mining controls, reward address and batch mining are in the Miner tab.");
    }

    fn miner_tab(&mut self, ui: &mut egui::Ui, snapshot: &Snapshot) {
        ui.heading("Miner");
        let manual = self.manual_mining.load(Ordering::Relaxed);
        match self.reward_address() {
            Some(address) => {
                ui.horizontal(|ui| {
                    ui.label("reward address");
                    ui.monospace(short(&address, 18));
                    if ui.button("Copy").clicked() {
                        ui.ctx().copy_text(address.clone());
                    }
                });
            }
            None => {
                ui.label("No wallet available; create or unlock a wallet to mine.");
            }
        }
        ui.small("Block rewards and all included transaction fees are paid to this wallet.");

        ui.separator();
        let auto_running = self.auto_mine_started.load(Ordering::Relaxed);
        let mut auto = self.auto_mine;
        if ui
            .checkbox(&mut auto, "Auto-mine to the default local wallet")
            .changed()
        {
            self.auto_mine = auto;
            if auto {
                self.next_auto_mine = Instant::now();
            } else {
                self.stop_auto_mine();
            }
        }
        if let Some(address) = default_wallet_address(&self.wallet_dir) {
            ui.horizontal(|ui| {
                ui.label("auto-mine target");
                ui.monospace(short(&address, 18));
            });
        }
        ui.horizontal(|ui| {
            if auto_running {
                ui.colored_label(egui::Color32::from_rgb(245, 197, 66), "auto-mining");
                if ui.button("Stop auto-mine").clicked() {
                    self.auto_mine = false;
                    self.stop_auto_mine();
                }
            } else if self.auto_mine {
                ui.colored_label(egui::Color32::YELLOW, "auto-mine starting…");
            } else {
                ui.colored_label(egui::Color32::GRAY, "auto-mine off");
            }
        });

        ui.separator();
        ui.label("Optional manual batches:");
        ui.horizontal(|ui| {
            if !manual && !auto_running && ui.button("Mine 1 block").clicked() {
                self.mine_blocks(1);
            }
            if !manual && !auto_running && ui.button("Mine 10 blocks").clicked() {
                self.mine_blocks(10);
            }
            if manual {
                ui.label("Please wait for the current batch…");
            }
        });

        ui.separator();
        if let Some(status) = &snapshot.status {
            ui.horizontal_wrapped(|ui| {
                for (label, value) in [
                    ("height", number(status, "height")),
                    ("tip", short(field(status, "tip"), 10)),
                    ("bits", number(status, "bits")),
                    ("difficulty", decimal(status, "difficulty")),
                    ("mempool", number(status, "mempool")),
                    ("peers", number(status, "peers")),
                ] {
                    ui.group(|ui| {
                        ui.vertical(|ui| {
                            ui.strong(value);
                            ui.small(label);
                        });
                    });
                }
            });
        } else {
            ui.label("Waiting for node status…");
        }
        ui.separator();
        ui.heading("Recent mined blocks");
        for block in array(&snapshot.blocks).iter().rev().take(12) {
            ui.horizontal(|ui| {
                ui.monospace(format!("#{}", number(block, "index")));
                ui.label(short(field(block, "miner"), 12));
                ui.small(format!("{} tx", number(block, "txs")));
            });
        }
    }

    fn chain(&mut self, ui: &mut egui::Ui, snapshot: &Snapshot) {
        if let Some(tip) = &snapshot.status {
            ui.heading(format!(
                "Tip: {} @ height {}",
                short(field(tip, "tip"), 12),
                number(tip, "height")
            ));
        }
        ui.heading("Recent blocks");
        for block in array(&snapshot.blocks).iter().rev().take(30) {
            ui.horizontal(|ui| {
                ui.monospace(format!("#{}", number(block, "index")));
                ui.monospace(short(field(block, "hash"), 10));
                ui.label(format!("{} tx", number(block, "txs")));
                ui.small(field(block, "miner"));
            });
        }
        ui.separator();
        ui.heading(format!("Mempool ({})", array(&snapshot.mempool).len()));
        for tx in array(&snapshot.mempool) {
            ui.horizontal(|ui| {
                ui.monospace(short(field(tx, "id"), 10));
                ui.label(format!(
                    "{} → {}",
                    short(field(tx, "from"), 8),
                    short(field(tx, "to"), 8)
                ));
                ui.label(format!("{} units", number(tx, "amount")));
                ui.small(format!("nonce {}", number(tx, "nonce")));
            });
        }
    }
}

fn main() -> eframe::Result<()> {
    let mut args = GuiArgs::parse();
    let node_bin =
        local_node_binary(args.node_bin.clone()).unwrap_or_else(|_| PathBuf::from("svc-node"));
    let local_node = is_local_node(&args.node);
    let token = match (args.rpc_token.clone(), local_node) {
        (Some(token), _) => token,
        (None, true) => match resolve_rpc_token(&args.data_dir, None) {
            Ok(token) => token,
            Err(error) => {
                eprintln!("GUI could not resolve RPC token: {error:#}");
                let error = std::io::Error::other(error.to_string());
                return Err(eframe::Error::AppCreation(Box::new(error)));
            }
        },
        // The public payment API needs no token; do not create one locally and
        // do not send a secret to a remote node.
        (None, false) => String::new(),
    };
    let child = if args.no_auto_node || !local_node {
        None
    } else {
        let launch = ClearnetLaunch {
            endpoint: args.clearnet.as_deref(),
            bind: args.clearnet_bind.as_deref(),
            port: args.clearnet_port,
            disabled: gui_clearnet_disabled(args.no_clearnet, &args.clearnet, &args.clearnet_bind),
        };
        match ensure_node(
            &args.node,
            &token,
            &args.bootstrap,
            &args.data_dir,
            &node_bin,
            &launch,
        ) {
            Ok(child) => child,
            Err(error) => {
                eprintln!("GUI could not auto-start svc-node: {error:#}");
                None
            }
        }
    };
    args.node_bin = Some(node_bin);
    let app = App::new(args, token, child);
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../../icon.png"))
        .expect("bundled SaveCoins icon.png");
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("SaveCoins")
            // Stable WM_CLASS so Cinnamon taskbar pinning groups with
            // StartupWMClass=SaveCoins in savecoins.desktop.
            .with_app_id("SaveCoins")
            .with_icon(icon)
            .with_inner_size([1100.0, 780.0]),
        ..Default::default()
    };
    eframe::run_native("SaveCoins", options, Box::new(move |_| Ok(Box::new(app))))
}

#[cfg(test)]
mod tests {
    use std::net::{TcpListener, TcpStream};

    use super::*;

    #[test]
    fn strip_ansi_removes_color_codes() {
        assert_eq!(strip_ansi("\u{1b}[2mhello\u{1b}[0m"), "hello");
    }

    #[test]
    fn tail_lines_drops_a_partial_first_line() {
        let path = std::env::temp_dir().join(format!("svc-gui-tail-{}.log", std::process::id()));
        fs::write(&path, "first\nsecond\nthird\nfourth\n").unwrap();
        let tail = tail_lines(&path, 2, 18).unwrap();
        assert_eq!(tail, "third\nfourth");
        fs::remove_file(&path).unwrap();
    }

    #[test]
    fn tail_lines_keeps_a_line_at_the_byte_boundary() {
        let path =
            std::env::temp_dir().join(format!("svc-gui-boundary-{}.log", std::process::id()));
        fs::write(&path, "first\nsecond\nthird\nfourth\n").unwrap();
        let tail = tail_lines(&path, 2, 13).unwrap();
        assert_eq!(tail, "third\nfourth");
        fs::remove_file(&path).unwrap();
    }

    #[test]
    fn ensure_default_wallet_creates_once_and_keeps_existing_keys() {
        let dir = tempfile::tempdir().unwrap();
        let wallet_dir = dir.path().join("wallets");

        let created = ensure_default_wallet(&wallet_dir).unwrap().unwrap();
        assert_eq!(created.name(), DEFAULT_WALLET_NAME);
        let address = created.address().to_string();
        assert_eq!(
            default_wallet_address(&wallet_dir).as_deref(),
            Some(&*address)
        );

        // A second launch must not replace the existing wallet.
        assert!(ensure_default_wallet(&wallet_dir).unwrap().is_none());
        assert_eq!(
            default_wallet_address(&wallet_dir).as_deref(),
            Some(&*address)
        );
    }

    #[test]
    fn contacts_round_trip_and_survive_a_missing_file() {
        let dir = tempfile::tempdir().unwrap();
        let wallet_dir = dir.path();
        assert!(load_contacts(wallet_dir).is_empty());

        let contacts = vec![
            Contact {
                name: "Alice".into(),
                address: "svc1alice".into(),
            },
            Contact {
                name: String::new(),
                address: "svc1bob".into(),
            },
        ];
        save_contacts(wallet_dir, &contacts).unwrap();
        assert_eq!(load_contacts(wallet_dir), contacts);
    }

    #[test]
    fn spv_sync_verifies_genesis_and_marks_transient_fetch_as_syncing() {
        let genesis = Chain::genesis();
        let tip_json = json!({ "height": 0, "hash": genesis.hash_hex() });
        let broken_tip = json!({ "height": 1, "hash": genesis.hash_hex() });

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://{addr}");
        let stop = Arc::new(AtomicBool::new(false));
        let broken = Arc::new(AtomicBool::new(false));
        let server = {
            let (stop, broken) = (stop.clone(), broken.clone());
            thread::spawn(move || {
                for stream in listener.incoming() {
                    if stop.load(Ordering::Relaxed) {
                        break;
                    }
                    let mut stream = stream.unwrap();
                    stream
                        .set_read_timeout(Some(Duration::from_secs(2)))
                        .unwrap();
                    let mut line = String::new();
                    let mut reader = BufReader::new(&stream);
                    let _ = reader.read_line(&mut line);
                    loop {
                        let mut header_line = String::new();
                        if reader.read_line(&mut header_line).unwrap_or(0) == 0
                            || header_line == "\r\n"
                        {
                            break;
                        }
                    }
                    let path = line.split_whitespace().nth(1).unwrap_or("");
                    let body = if broken.load(Ordering::Relaxed) {
                        serde_json::to_string(&broken_tip).unwrap()
                    } else {
                        serde_json::to_string(&tip_json).unwrap()
                    };
                    let (status, reason) =
                        if broken.load(Ordering::Relaxed) && path.starts_with("/api/headers") {
                            (503, "Service Unavailable")
                        } else {
                            (200, "OK")
                        };
                    write!(
                        stream,
                        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .unwrap();
                }
            })
        };

        let agent = http_agent();
        let choice = choose_endpoint(&agent, &base, "", 0);
        assert!(choice.agreement);
        assert_eq!(choice.target, 0);
        let light = Arc::new(Mutex::new(LightClient::new()));
        let mut snapshot = Snapshot::default();
        let spv = sync_spv(&agent, &choice.base, "", &light, &choice, &mut snapshot);
        assert_eq!(spv["status"], "verified");
        assert_eq!(spv["verified_height"], 0);

        // A transient header failure while catching up is "syncing", not "partial",
        // and the last verified height stays intact.
        broken.store(true, Ordering::Relaxed);
        let choice = choose_endpoint(&agent, &base, "", 0);
        assert_eq!(choice.target, 1);
        let spv = sync_spv(&agent, &choice.base, "", &light, &choice, &mut snapshot);
        assert_eq!(spv["status"], "syncing");
        assert_eq!(spv["verified_height"], 0);

        stop.store(true, Ordering::Relaxed);
        let _ = TcpStream::connect(addr);
        server.join().unwrap();
    }

    #[test]
    fn offline_unsigned_envelope_signs_and_verifies() {
        let dir = tempfile::tempdir().unwrap();
        let wallet = Wallet::create(dir.path(), "offline", None).unwrap();
        let timestamp = now();
        let probe = Transaction {
            from: wallet.address().into(),
            to: wallet.address().into(),
            amount: 100,
            fee: 0,
            nonce: 0,
            timestamp,
            public_key: wallet.file.public_key.clone(),
            signature: String::new(),
        };
        let unsigned = UnsignedTx {
            kind: UNSIGNED_TX_TYPE.into(),
            from: wallet.address().into(),
            to: wallet.address().into(),
            amount: 100,
            fee: auto_fee(&probe),
            nonce: 0,
            timestamp,
            public_key: wallet.file.public_key.clone(),
        };
        check_unsigned(&unsigned).unwrap();
        let signed = wallet
            .transfer_at(
                &unsigned.to,
                unsigned.amount,
                unsigned.nonce,
                unsigned.timestamp,
                Some(unsigned.fee),
            )
            .unwrap();
        check_transfer(&signed).unwrap();
        assert_eq!(signed.fee, unsigned.fee);

        let envelope: Value =
            serde_json::from_str(&serde_json::to_string(&unsigned).unwrap()).unwrap();
        assert_eq!(envelope["type"], UNSIGNED_TX_TYPE);
        assert!(envelope.get("signature").is_none());
        let transaction: Value =
            serde_json::from_str(&serde_json::to_string(&signed).unwrap()).unwrap();
        assert!(transaction.get("type").is_none());
        assert!(transaction.get("signature").is_some());
    }
}
