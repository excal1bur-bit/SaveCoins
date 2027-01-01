//! Native desktop GUI for SaveCoins (egui/eframe on X11 or Wayland).
//!
//! The GUI talks to a local `svc-node` over its JSON RPC. Wallet keys never
//! leave this process: transactions are signed here and submitted as signed
//! JSON. Password-encrypted wallets are decrypted only in memory for the current
//! session. Mining can be started and stopped without leaving the window.

// Launch as a GUI application on Windows: no conhost console window behind it.
#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

use std::collections::HashSet;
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
    COIN, Transaction, address_from_public_key, auto_fee, check_transfer, genesis_address,
    is_valid_address, minimum_fee,
};
use savecoins::miner;
use savecoins::net::protocol::now;
use savecoins::node::rpc::{
    call, call_agent, fetch_chain, http_agent, parse_rpc_endpoints, resolve_rpc_token,
};
use savecoins::node::service::DEFAULT_CLEARNET_PORT;
use savecoins::wallet::{Wallet, format_amount, import_file, parse_amount};
use serde_json::{Value, json};

// 0.8.0 redesign: the giant Wallets tab is replaced by focused Send/Receive
// tabs; wallet picking and encryption live in the startup modal and Settings.
const TABS: [&str; 7] = [
    "Overview", "Send", "Receive", "Explore", "Miner", "Network", "Chain",
];
const BLOCK_WINDOW: u64 = 50;
/// Bounds for the background Explore fetch so a busy chain can never turn the
/// tab into an unbounded sequence of RPC calls on the UI thread.
const EXPLORE_MAX_ADDRESSES: usize = 24;
const EXPLORE_MAX_ROUNDS: usize = 2;
const EXPLORE_MAX_TXS: usize = 400;
const EXPLORE_MAX_BALANCE_LOOKUPS: usize = 12;
/// Public reference node used to estimate how far the local node is behind the
/// public network (best-effort; never blocks wallet operations).
const PUBLIC_STATUS_URL: &str = "https://node.savecoin.eu/api/status";
/// Consider the local node "caught up" when within this many blocks of the
/// public tip (or ahead of it).
const SYNC_LAG_BLOCKS: u64 = 16;
/// How often to ask the public reference node for its current height.
const PUBLIC_HEIGHT_INTERVAL: Duration = Duration::from_secs(5);

// Shared gold/black palette (mirrors `apply_theme`).
const GOLD: egui::Color32 = egui::Color32::from_rgb(245, 197, 66);
const GOLD_BRIGHT: egui::Color32 = egui::Color32::from_rgb(255, 220, 120);
const CREAM: egui::Color32 = egui::Color32::from_rgb(246, 240, 226);
const DIM: egui::Color32 = egui::Color32::from_rgb(183, 167, 138);
const INK: egui::Color32 = egui::Color32::from_rgb(24, 17, 5);
const PANEL_GOLD: egui::Color32 = egui::Color32::from_rgb(28, 22, 12);
const GOLD_STROKE: egui::Color32 = egui::Color32::from_rgb(110, 82, 21);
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
    /// Node identity/endpoints. Fetched for diagnostics; the 0.8 UI shows
    /// peers/endpoints on the Network tab and keeps the raw value available.
    #[allow(dead_code)]
    identity: Option<Value>,
    peers: Option<Value>,
    peer_status: Option<Value>,
    seeds: Option<Value>,
    blocks: Option<Value>,
    mempool: Option<Value>,
    accounts: Option<Value>,
    activity: Option<Value>,
    /// Precomputed Explore tab rows (built off the UI thread).
    explore: Option<Vec<ExploreEntry>>,
    /// Locally verified header chain and payment inclusion proofs.
    spv: Option<Value>,
    /// Bounded plain-text tail of the node log written by an auto-started node.
    /// Retained for diagnostics/tests; the in-app log viewer was removed in 0.8.
    #[allow(dead_code)]
    log: Option<String>,
    error: Option<String>,
    /// Latest height seen from the public reference node (best-effort).
    public_height: Option<u64>,
    /// When `public_height` was last refreshed.
    public_height_at: Option<Instant>,
}

/// One address card rendered by the Explore tab. All strings are prepared in
/// the background poller so the render pass performs zero network I/O.
#[derive(Clone, Debug, Default)]
struct ExploreEntry {
    address: String,
    name: Option<String>,
    balance: String,
    sent: Vec<String>,
    received: Vec<String>,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
struct Contact {
    name: String,
    address: String,
}

/// Persisted desktop GUI preferences (`<data-dir>/gui-settings.json`).
///
/// `auto_mine` defaults to **off** in 0.8.0: mining never starts without an
/// explicit opt-in and an unlocked wallet. `default_wallet` is the wallet
/// preferred on launch and used as the mining reward target.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
struct GuiSettings {
    #[serde(default)]
    default_wallet: Option<String>,
    #[serde(default)]
    auto_mine: bool,
}

fn gui_settings_path(data_dir: &Path) -> PathBuf {
    data_dir.join("gui-settings.json")
}

fn load_gui_settings(data_dir: &Path) -> GuiSettings {
    let path = gui_settings_path(data_dir);
    match fs::read_to_string(&path) {
        Ok(contents) => serde_json::from_str::<GuiSettings>(&contents).unwrap_or_default(),
        Err(_) => GuiSettings::default(),
    }
}

fn save_gui_settings(data_dir: &Path, settings: &GuiSettings) -> Result<()> {
    fs::create_dir_all(data_dir).with_context(|| format!("creating {}", data_dir.display()))?;
    let path = gui_settings_path(data_dir);
    let json = serde_json::to_string_pretty(settings)?;
    fs::write(&path, json).with_context(|| format!("writing {}", path.display()))?;
    Ok(())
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
    /// Persisted preferences (default wallet + auto-mine opt-in).
    settings: GuiSettings,
    /// Settings gear window is open.
    show_settings: bool,
    /// Startup "Choose a wallet" modal has been resolved (wallet unlocked).
    startup_complete: bool,
    /// Startup picker should show the create-wallet form (true when no wallets).
    picker_create: bool,
    /// Plain-wallet encryption migration modal is open.
    migrate_open: bool,
    /// System tray icon handle; kept alive for the whole process (dropping it
    /// removes the icon). `None` when the platform backend could not start.
    #[allow(dead_code)]
    tray: Option<tray_icon::TrayIcon>,
    /// Tray/Quit requested: allow the window close instead of hiding to tray.
    quit_requested: bool,
    /// Insurance deadline: if the Close command does not end the event loop,
    /// shut the node down and exit explicitly.
    quit_deadline: Option<Instant>,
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
        // 0.8.0: auto-mining is opt-in and persisted (default OFF). The CLI
        // --no-auto-mine flag still forces it off for one launch. Mining a
        // remote/public node remains possible via the Miner tab/manual run.
        let settings = load_gui_settings(&args.data_dir);
        let auto_mine = !args.no_auto_mine && settings.auto_mine;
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
        let selected = settings
            .default_wallet
            .as_ref()
            .filter(|name| wallets.contains(name))
            .cloned()
            .or_else(|| {
                wallets
                    .iter()
                    .any(|name| name == DEFAULT_WALLET_NAME)
                    .then(|| DEFAULT_WALLET_NAME.to_string())
            })
            .or_else(|| wallets.first().cloned());
        let picker_create = wallets.is_empty();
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
            settings,
            show_settings: false,
            // The startup picker is shown until a wallet is unlocked/created.
            startup_complete: false,
            picker_create,
            migrate_open: false,
            tray: None,
            quit_requested: false,
            quit_deadline: None,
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
        if let Some(wallet) = self.wallet_for_signing() {
            self.next_poll = Instant::now();
            if !wallet.is_encrypted() {
                let name = wallet.name().to_string();
                self.begin_plain_wallet_migration(name);
            }
        }
    }

    /// Open the mandatory encryption wizard for an unlocked plain wallet.
    /// Background UI (and the Settings window) is blocked while `migrate_open`
    /// is set, and the wizard has no close or Skip affordance: the wallet must
    /// be encrypted via `confirm_migration` before continuing.
    fn begin_plain_wallet_migration(&mut self, name: String) {
        self.manage_password.clear();
        self.manage_password_confirm.clear();
        self.migrate_open = true;
        self.startup_complete = true;
        self.show_settings = false;
        self.notify(format!(
            "Wallet {name} is stored unencrypted; set a password to continue"
        ));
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
    /// Plain (legacy) wallets have no password to begin with: encryption uses
    /// the unlocked in-memory key (or loads the plain file with no password),
    /// never an old password.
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
        let mut wallet = if self.selected_is_plain() {
            match self.plain_wallet_for_encryption(&name) {
                Some(wallet) => wallet,
                None => {
                    self.notify(format!("Could not load unencrypted wallet {name}"));
                    return;
                }
            }
        } else {
            let Some(wallet) = self.wallet_for_signing() else {
                return;
            };
            wallet
        };
        match wallet.set_password(Some(password)) {
            Ok(()) => {
                self.unlocked = Some((name.clone(), wallet));
                self.manage_password.clear();
                self.manage_password_confirm.clear();
                self.password.clear();
                self.migrate_open = false;
                self.startup_complete = true;
                if self.settings.default_wallet.is_none() {
                    self.settings.default_wallet = Some(name.clone());
                    self.persist_settings();
                }
                self.refresh_wallets();
                self.notify(format!("Wallet {name} is encrypted with the new password"));
            }
            Err(error) => self.notify(format!("Could not encrypt {name}: {error}")),
        }
    }

    /// Get a plain wallet's unlocked key for encryption without asking for an
    /// old password: reuse the session's unlocked copy when present, otherwise
    /// read the plain JSON file from disk with `None` password.
    fn plain_wallet_for_encryption(&self, name: &str) -> Option<Wallet> {
        if let Some((owner, wallet)) = &self.unlocked
            && owner == name
            && !wallet.is_encrypted()
        {
            return Some(wallet.clone());
        }
        match Wallet::load(&self.wallet_dir, name, None) {
            Ok(wallet) if !wallet.is_encrypted() => Some(wallet),
            _ => None,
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
        let explore_active = self.tab == 3;
        thread::spawn(move || {
            let previous = snapshot.lock().unwrap().clone();
            // Keep the last known wallet balances on transient RPC errors so a
            // single failed poll never blanks the GUI or leaves it "syncing…".
            let mut next = Snapshot {
                accounts: previous.accounts.clone(),
                activity: previous.activity.clone(),
                explore: previous.explore.clone(),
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
            let mut wallet_info: Vec<(String, String)> = Vec::new();
            let previous_accounts = previous.accounts.as_ref().and_then(Value::as_array);
            for (name, address, plain) in wallets {
                wallet_info.push((name.clone(), address.clone()));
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
            if previous
                .public_height_at
                .is_none_or(|at| at.elapsed() >= PUBLIC_HEIGHT_INTERVAL)
            {
                next.public_height = fetch_public_height().or(previous.public_height);
                next.public_height_at = Some(Instant::now());
            } else {
                next.public_height = previous.public_height;
                next.public_height_at = previous.public_height_at;
            }
            if explore_active {
                match fetch_explore(&agent, base, &token, &wallet_info, &accounts) {
                    Ok(entries) => next.explore = Some(entries),
                    Err(error) => {
                        next.error = Some(format!("explore sync failed: {error}"));
                    }
                }
            }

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
                // Plain legacy files carry `secret`; `Wallet::is_encrypted` is
                // `file.secret.is_none()`.
                let is_plain = file.secret.is_some();
                self.import_path.clear();
                self.refresh_wallets();
                self.selected = Some(name.clone());
                if is_plain {
                    // Load the freshly imported plaintext wallet and open the
                    // mandatory encryption wizard right away.
                    match Wallet::load(&self.wallet_dir, &name, None) {
                        Ok(wallet) => {
                            self.unlocked = Some((name.clone(), wallet));
                            self.begin_plain_wallet_migration(name.clone());
                            self.notify(format!(
                                "Imported {name} ({address}) — set a new password to encrypt it"
                            ));
                        }
                        Err(error) => {
                            self.notify(format!(
                                "Imported {name}, but could not open it for encryption: {error}"
                            ));
                        }
                    }
                } else {
                    self.notify(format!("Imported {name}: {address}"));
                }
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
        if name.is_empty() {
            self.notify("Enter a wallet name");
            return;
        }
        let password = self.new_password.clone();
        // 0.8.0: every newly created wallet is encrypted. Blank passwords are
        // rejected here at the action layer (the old optional/plain path is gone
        // from the create dialog).
        if password.is_empty() {
            self.notify("A password is required: new wallets are always encrypted");
            return;
        }
        if password != self.new_password_confirm {
            self.notify("Wallet passwords do not match");
            return;
        }
        match Wallet::create(&self.wallet_dir, &name, Some(&password)) {
            Ok(wallet) => {
                let address = wallet.address().to_string();
                self.notify(format!("Created encrypted wallet {name}: {address}"));
                self.selected = Some(name.clone());
                self.unlocked = Some((name.clone(), wallet));
                self.startup_complete = true;
                self.migrate_open = false;
                self.password.clear();
                self.new_name.clear();
                self.new_password.clear();
                self.new_password_confirm.clear();
                // A freshly created wallet becomes the persisted default.
                self.settings.default_wallet = Some(name);
                self.persist_settings();
            }
            Err(error) => self.notify(format!("Could not create wallet: {error}")),
        }
        self.refresh_wallets();
        self.next_poll = Instant::now();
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

    /// Whether the recipient text (`self.to`) is a valid svc1 address:
    /// `svc1` followed by exactly 128 lowercase hex characters.
    fn recipient_is_valid(&self) -> bool {
        is_valid_address(self.to.trim())
    }

    /// Send attempt from the Send forms. A non-empty recipient that is not a
    /// valid svc1 address is refused here (the inline hint already shows the
    /// problem); otherwise the existing `send()` validation still runs.
    fn try_send(&mut self) {
        let to = self.to.trim();
        if !to.is_empty() && !is_valid_address(to) {
            self.notify("Recipient must be an svc1 address (copy it from the receiver's wallet)");
            return;
        }
        self.send();
    }

    fn send(&mut self) {
        let Some(wallet) = self.wallet_for_signing() else {
            return;
        };
        if !wallet.is_encrypted() {
            self.unlock_wallet();
            return;
        }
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
        if !wallet.is_encrypted() {
            self.unlock_wallet();
            return;
        }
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
        let Some(address) = self.mining_address() else {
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
        let Some(address) = self.mining_address() else {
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

/// Best-effort height of the public network from the reference node. Uses a
/// short-lived agent with tight timeouts so an unreachable public node never
/// stalls the local wallet poll.
fn fetch_public_height() -> Option<u64> {
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(3))
        .timeout(Duration::from_secs(5))
        .build();
    let value = agent
        .get(PUBLIC_STATUS_URL)
        .call()
        .ok()?
        .into_string()
        .ok()?;
    let status: Value = serde_json::from_str(&value).ok()?;
    status.get("height").and_then(Value::as_u64)
}

fn local_node_height(snapshot: &Snapshot) -> Option<u64> {
    snapshot
        .status
        .as_ref()
        .and_then(|status| status.get("height"))
        .and_then(Value::as_u64)
}

/// How many blocks the local node is behind the public network, or `None` when
/// the public reference height is not known yet.
fn node_sync_lag(snapshot: &Snapshot) -> Option<u64> {
    let public = snapshot.public_height?;
    Some(public.saturating_sub(local_node_height(snapshot).unwrap_or(0)))
}

/// True while the local node is still catching up with the public network,
/// i.e. further than `SYNC_LAG_BLOCKS` behind the public tip.
fn is_node_syncing(snapshot: &Snapshot) -> bool {
    node_sync_lag(snapshot).is_some_and(|lag| lag > SYNC_LAG_BLOCKS)
}

/// Indeterminate circular loading animation shown while the local node is
/// syncing with the public network.
fn sync_progress_circle(ui: &mut egui::Ui, size: f32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(size, size), egui::Sense::hover());
    let center = rect.center();
    let radius = size * 0.38;
    let width = (size * 0.12).max(2.0);
    let painter = ui.painter();
    painter.add(egui::Shape::circle_stroke(
        center,
        radius,
        egui::Stroke::new(width, DIM),
    ));
    let angle = ui.ctx().input(|input| input.time) as f32 * 2.4;
    let span = std::f32::consts::TAU * 0.3;
    let points: Vec<egui::Pos2> = (0..=16)
        .map(|step| {
            let a = angle + span * (step as f32 / 16.0);
            center + egui::vec2(a.cos(), a.sin()) * radius
        })
        .collect();
    painter.add(egui::Shape::line(
        points,
        egui::Stroke::new(width, GOLD_BRIGHT),
    ));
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

/// Format a raw base-unit value with an explicit decimal scale, using integer
/// arithmetic only (no float rounding on amounts).
fn format_scaled(units: u64, divisor: u64) -> String {
    let decimals = divisor.to_string().len() - 1;
    let whole = units / divisor;
    let fraction = units % divisor;
    if fraction == 0 {
        whole.to_string()
    } else {
        format!("{whole}.{fraction:0width$}", width = decimals)
            .trim_end_matches('0')
            .to_string()
    }
}

/// Human-readable base-unit amount for the Explore tab. `COIN` is 1e8 base
/// units, so smaller amounts use mSVC (1e-3), µSVC (1e-6) and nSVC (10 base
/// units = 1e-8 SVC) instead of printing raw units as SVC.
fn format_units(units: u64) -> String {
    if units >= COIN {
        format!("{} SVC", format_amount(units))
    } else if units >= COIN / 1_000 {
        format!("{} mSVC", format_scaled(units, COIN / 1_000))
    } else if units >= COIN / 1_000_000 {
        format!("{} µSVC", format_scaled(units, COIN / 1_000_000))
    } else {
        format!("{} nSVC", units.saturating_mul(10))
    }
}

/// One-line summary of an activity transaction for the Explore tab:
/// block/index, short tx id, amount, fee and timestamp.
fn activity_tx_line(tx: &Value) -> String {
    let block = tx.get("block").and_then(Value::as_u64);
    let block_text = match block {
        Some(index) => format!("#{}", index),
        None => "pending".to_string(),
    };
    let id = tx.get("id").and_then(Value::as_str).unwrap_or("—");
    let amount = tx.get("amount").and_then(Value::as_u64).unwrap_or(0);
    let fee = tx.get("fee").and_then(Value::as_u64).unwrap_or(0);
    let timestamp = tx.get("timestamp").and_then(Value::as_u64).unwrap_or(0);
    format!(
        "{block_text} · {} · {} (fee {}) · ts {timestamp}",
        short(id, 8),
        format_units(amount),
        format_units(fee)
    )
}

/// Build the Explore tab rows entirely in the background poller. Bounded
/// address set, transaction count and balance lookups keep the tab fast even
/// when a wallet has history across hundreds of counterparties.
fn fetch_explore(
    agent: &ureq::Agent,
    base: &str,
    token: &str,
    wallets: &[(String, String)],
    accounts: &[Value],
) -> Result<Vec<ExploreEntry>> {
    let mut current: Vec<String> = Vec::new();
    for (_, address) in wallets {
        if !address.is_empty()
            && current.len() < EXPLORE_MAX_ADDRESSES
            && !current.contains(address)
        {
            current.push(address.clone());
        }
    }
    let genesis = genesis_address();
    if current.len() < EXPLORE_MAX_ADDRESSES && !current.contains(&genesis) {
        current.push(genesis);
    }
    if current.is_empty() {
        return Ok(Vec::new());
    }

    let mut txs: Vec<Value> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for _ in 0..EXPLORE_MAX_ROUNDS {
        let path = format!("/api/activity?address={}", current.join(","));
        let value = get_retry(agent, base, token, &path)?;
        let items = value
            .as_array()
            .ok_or_else(|| anyhow!("unexpected activity response"))?;
        let mut extra: Vec<String> = Vec::new();
        for tx in items {
            if let Some(id) = tx.get("id").and_then(Value::as_str)
                && seen.insert(id.to_string())
                && txs.len() < EXPLORE_MAX_TXS
            {
                txs.push(tx.clone());
            }
            for key in ["from", "to"] {
                if let Some(address) = tx.get(key).and_then(Value::as_str)
                    && !address.is_empty()
                    && address != "COINBASE"
                    && !current.iter().any(|known| known == address)
                    && !extra.iter().any(|known| known == address)
                    && current.len() + extra.len() < EXPLORE_MAX_ADDRESSES
                {
                    extra.push(address.to_string());
                }
            }
        }
        if extra.is_empty() {
            break;
        }
        current.extend(extra);
    }

    let mut balances: Vec<(String, Option<u64>)> = accounts
        .iter()
        .filter_map(|account| {
            let address = field(account, "address").to_string();
            let balance = account.get("balance").and_then(Value::as_u64);
            (!address.is_empty()).then_some((address, balance))
        })
        .collect();
    let known: Vec<String> = balances
        .iter()
        .map(|(address, _)| address.clone())
        .collect();
    let mut lookups = 0;
    for address in &current {
        if known.contains(address) || lookups >= EXPLORE_MAX_BALANCE_LOOKUPS {
            continue;
        }
        lookups += 1;
        let path = format!("/api/balance?address={address}");
        let balance = call_agent(agent, base, token, "GET", &path, None)
            .ok()
            .and_then(|value| value.get("balance").and_then(Value::as_u64));
        balances.push((address.clone(), balance));
    }

    let mut entries = Vec::with_capacity(current.len());
    for address in &current {
        let name = wallets
            .iter()
            .find(|(_, candidate)| candidate == address)
            .map(|(name, _)| name.clone());
        let balance = balances
            .iter()
            .find(|(candidate, _)| candidate == address)
            .and_then(|(_, balance)| *balance)
            .map(format_units)
            .unwrap_or_else(|| "unavailable".to_string());
        let mut sent = Vec::new();
        let mut received = Vec::new();
        for tx in &txs {
            let from = tx.get("from").and_then(Value::as_str);
            let to = tx.get("to").and_then(Value::as_str);
            let coinbase = tx.get("coinbase").and_then(Value::as_bool).unwrap_or(false);
            if from == Some(address.as_str()) && !coinbase {
                sent.push(activity_tx_line(tx));
            }
            if to == Some(address.as_str()) {
                received.push(activity_tx_line(tx));
            }
        }
        entries.push(ExploreEntry {
            address: address.clone(),
            name,
            balance,
            sent,
            received,
        });
    }
    Ok(entries)
}

/// Find the polled account JSON for a wallet name in a snapshot.
fn account_for<'a>(snapshot: &'a Snapshot, name: &str) -> Option<&'a Value> {
    array(&snapshot.accounts)
        .iter()
        .find(|account| field(account, "name") == name)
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

/// Small font-independent gear button (the bundled egui fonts lack the gear
/// glyph). Returns true when clicked.
fn gear_button(ui: &mut egui::Ui) -> bool {
    let size = ui.spacing().interact_size.y.max(24.0);
    let (rect, response) = ui.allocate_exact_size(egui::vec2(size, size), egui::Sense::click());
    let painter = ui.painter();
    if response.hovered() || response.is_pointer_button_down_on() {
        painter.rect_filled(rect, 6.0, egui::Color32::from_rgb(61, 47, 20));
    }
    let center = rect.center();
    let hub = size * 0.26;
    let orbit = size * 0.27;
    let tooth = size * 0.085;
    for index in 0..8u32 {
        let angle = (index as f32 / 8.0) * std::f32::consts::TAU;
        let point = center + egui::vec2(angle.cos(), angle.sin()) * (orbit + tooth * 0.9);
        painter.circle_filled(point, tooth, GOLD_BRIGHT);
    }
    painter.circle_stroke(
        center,
        orbit,
        egui::Stroke::new((size * 0.10).max(1.6), GOLD_BRIGHT),
    );
    painter.circle_filled(center, hub, GOLD_BRIGHT);
    response.on_hover_text("Settings").clicked()
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        apply_theme(ctx);
        // Tray menu/icon events and close-to-tray interception run even while
        // the window is hidden (eframe keeps calling logic on repaint).
        self.handle_window_events(ctx);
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
        // 0.8.0: never auto-mine before the user has unlocked/created a wallet,
        // even if the persisted opt-in is on. Gate on node reachability
        // (status present) rather than error.is_none(): transient balance/
        // activity/explore sync errors are reported but must not block mining.
        let node_reachable = self.snapshot.lock().unwrap().status.is_some();
        if self.auto_mine
            && self.startup_complete
            && self.unlocked.is_some()
            && node_reachable
            && !self.auto_mine_started.load(Ordering::Relaxed)
            && Instant::now() >= self.next_auto_mine
        {
            self.next_auto_mine = Instant::now() + Duration::from_secs(5);
            self.start_auto_mine();
        }
        // Keep the sync progress circle animating while the local node is
        // catching up with the public network.
        if is_node_syncing(&self.snapshot.lock().unwrap()) {
            ctx.request_repaint_after(Duration::from_millis(50));
        }
        ctx.request_repaint_after(Duration::from_millis(500));
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        // The startup picker and plain-wallet migration are true modals:
        // every widget behind them is disabled until the dialog is resolved.
        let modal_blocked = !self.startup_complete || self.migrate_open;
        egui::Frame::central_panel(ui.style()).show(ui, |ui| {
            ui.add_enabled_ui(!modal_blocked, |ui| {
                self.header(ui);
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
                    1 => self.send_tab(ui, &snapshot),
                    2 => self.receive_tab(ui, &snapshot),
                    3 => self.explore(ui, &snapshot),
                    4 => self.miner_tab(ui, &snapshot),
                    5 => self.network(ui, &snapshot),
                    _ => self.chain(ui, &snapshot),
                });
            });
        });
        // Floating windows are built outside the disabled modal scope so their
        // own inputs stay interactive while the background is blocked.
        self.settings_window(&ctx);
        self.picker_window(&ctx);
        self.migration_window(&ctx);
        // Intercept the X button on visible frames (see handle_close_request).
        self.handle_close_request(&ctx);
    }
}

impl App {
    fn overview(&mut self, ui: &mut egui::Ui, snapshot: &Snapshot) {
        // The balance card stays visible even while the node is briefly
        // unreachable: balances are retained from the last successful poll.
        self.balance_card(ui, snapshot);
        if is_node_syncing(snapshot) {
            let local = local_node_height(snapshot).unwrap_or(0);
            let public = snapshot.public_height.unwrap_or(local);
            let lag = node_sync_lag(snapshot).unwrap_or(0);
            egui::Frame::group(ui.style())
                .fill(PANEL_GOLD)
                .stroke(egui::Stroke::new(1.0, GOLD_STROKE))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        sync_progress_circle(ui, 28.0);
                        ui.vertical(|ui| {
                            ui.colored_label(GOLD_BRIGHT, "Syncing local node with public network");
                            ui.small(format!(
                                "Height {local} of {public} · {lag} blocks behind. Wallet balances and sending stay available."
                            ));
                        });
                    });
                });
        }
        self.node_status_line(ui, snapshot);

        let Some(status) = &snapshot.status else {
            ui.separator();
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
        ui.separator();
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
        ui.small("Peers, seeds and the node identity are on the Network tab. The detailed node log is written to data/node-gui/gui-node.log.");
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

    // ------------------------------------------------------------------
    // 0.8.0 redesign: header, balance card and focused Send/Receive tabs
    // ------------------------------------------------------------------

    /// Title row with the settings gear, followed by the tab bar.
    fn header(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.heading("SaveCoins");
            ui.label("svc-v2 · P-521/SHA-512 beta");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if gear_button(ui) {
                    self.show_settings = true;
                }
            });
        });
        ui.horizontal_wrapped(|ui| {
            for (index, tab) in TABS.iter().enumerate() {
                let selected = self.tab == index;
                let label = egui::RichText::new(*tab).color(if selected { INK } else { CREAM });
                let tab_button = egui::Button::new(label)
                    .fill(if selected {
                        GOLD
                    } else {
                        egui::Color32::TRANSPARENT
                    })
                    .stroke(egui::Stroke::new(0.0, egui::Color32::TRANSPARENT));
                if ui.add(tab_button).clicked() {
                    self.tab = index;
                    if index == 3 {
                        self.next_poll = Instant::now();
                    }
                }
            }
        });
    }

    /// Public address of the selected wallet, read from the unlocked session
    /// wallet when available and otherwise straight from the wallet file.
    fn selected_address(&self) -> Option<String> {
        if let Some((name, wallet)) = &self.unlocked
            && self.selected.as_deref() == Some(name.as_str())
        {
            return Some(wallet.address().to_string());
        }
        let selected = self.selected.as_deref()?;
        wallet_addresses(&self.wallet_dir)
            .into_iter()
            .find(|(name, _, _)| name == selected)
            .map(|(_, address, _)| address)
    }

    /// Whether the selected wallet is stored unencrypted on disk.
    fn selected_is_plain(&self) -> bool {
        let Some(name) = self.selected.as_deref() else {
            return false;
        };
        if let Some((unlocked_name, wallet)) = &self.unlocked
            && unlocked_name == name
        {
            return !wallet.is_encrypted();
        }
        wallet_addresses(&self.wallet_dir)
            .iter()
            .find(|(candidate, _, _)| candidate == name)
            .map(|(_, _, plain)| *plain)
            .unwrap_or(false)
    }

    /// Synced balance (base units) of the selected wallet.
    fn selected_balance(&self, snapshot: &Snapshot) -> Option<u64> {
        let name = self.selected.as_ref()?;
        account_for(snapshot, name)?
            .get("balance")
            .and_then(Value::as_u64)
    }

    /// Deterministic automatic fee estimate for the current Send form.
    fn estimated_send_fee(&self) -> u64 {
        let Ok(amount) = parse_amount(&self.amount) else {
            return 0;
        };
        if amount == 0 {
            return 0;
        }
        let from = self.selected_address().unwrap_or_default();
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

    /// Prominent gold balance card shared by Overview and Send.
    fn balance_card(&mut self, ui: &mut egui::Ui, snapshot: &Snapshot) {
        egui::Frame::group(ui.style())
            .fill(PANEL_GOLD)
            .stroke(egui::Stroke::new(1.0, GOLD_STROKE))
            .show(ui, |ui| {
                ui.vertical(|ui| {
                    ui.horizontal(|ui| {
                        ui.small(egui::RichText::new("TOTAL BALANCE").color(DIM));
                        ui.with_layout(
                            egui::Layout::right_to_left(egui::Align::Center),
                            |ui| {
                                if ui.small_button("Switch wallet").clicked() {
                                    self.startup_complete = false;
                                    self.picker_create = self.wallets.is_empty();
                                }
                                if self.selected.is_some() {
                                    let plain = self.selected_is_plain();
                                    ui.colored_label(
                                        if plain {
                                            egui::Color32::YELLOW
                                        } else {
                                            GOLD_BRIGHT
                                        },
                                        if plain {
                                            "unencrypted"
                                        } else {
                                            "encrypted"
                                        },
                                    );
                                    // Open the encryption wizard on demand for
                                    // an unlocked (or lockable plain) wallet;
                                    // no old password is needed.
                                    if plain && ui.small_button("Encrypt now").clicked() {
                                        self.unlock_wallet();
                                    }
                                }
                            },
                        );
                    });
                    match self.selected.clone() {
                        Some(name) => {
                            if let Some(balance) = self.selected_balance(snapshot) {
                                ui.horizontal(|ui| {
                                    ui.label(
                                        egui::RichText::new(format_amount(balance))
                                            .size(38.0)
                                            .color(GOLD_BRIGHT),
                                    );
                                    ui.colored_label(DIM, "SVC");
                                });
                            } else if account_for(snapshot, &name)
                                .and_then(|account| account.get("error"))
                                .is_some()
                            {
                                ui.heading("Balance unavailable");
                                ui.small("The node is offline; the last known balance will return when it reconnects.");
                            } else {
                                ui.horizontal(|ui| {
                                    ui.label(
                                        egui::RichText::new("syncing…")
                                            .size(30.0)
                                            .color(GOLD_BRIGHT),
                                    );
                                });
                            }
                            let address = self.selected_address().unwrap_or_default();
                            ui.horizontal(|ui| {
                                ui.strong(name);
                                ui.monospace(short(&address, 18));
                                if !address.is_empty() && ui.small_button("Copy address").clicked()
                                {
                                    ui.ctx().copy_text(address);
                                }
                            });
                        }
                        None => {
                            ui.heading("No wallet selected");
                            ui.small("Choose or create a wallet to see its balance.");
                            if ui.button("Choose a wallet").clicked() {
                                self.startup_complete = false;
                                self.picker_create = self.wallets.is_empty();
                            }
                        }
                    }
                });
            });
        ui.add_space(6.0);
    }

    /// Compact one-line node status for the top of Overview.
    fn node_status_line(&self, ui: &mut egui::Ui, snapshot: &Snapshot) {
        let spv_syncing = snapshot
            .spv
            .as_ref()
            .map(|spv| field(spv, "status") == "syncing")
            .unwrap_or(false);
        let syncing = is_node_syncing(snapshot);
        let (text, color) = match &snapshot.status {
            Some(status) => {
                let height = number(status, "height");
                let peers = status
                    .get("connected_peers")
                    .and_then(Value::as_u64)
                    .or_else(|| status.get("peers").and_then(Value::as_u64))
                    .unwrap_or(0);
                let mempool = number(status, "mempool");
                let local = if self.node_child.is_some() {
                    " · in-process node"
                } else {
                    ""
                };
                let state = if syncing || spv_syncing {
                    "syncing"
                } else {
                    "online"
                };
                let height_part = if syncing {
                    let public = snapshot
                        .public_height
                        .unwrap_or_else(|| local_node_height(snapshot).unwrap_or(0));
                    let lag = node_sync_lag(snapshot).unwrap_or(0);
                    format!("height {height}/{public} ({lag} blocks behind)")
                } else {
                    format!("height {height}")
                };
                (
                    format!(
                        "Node: {state}{local} · {height_part} · peers {peers} · mempool {mempool}"
                    ),
                    GOLD_BRIGHT,
                )
            }
            None => (
                format!("Node: connecting to {}…", self.rpc),
                egui::Color32::YELLOW,
            ),
        };
        ui.horizontal(|ui| {
            if syncing {
                sync_progress_circle(ui, 16.0);
                ui.add_space(4.0);
            }
            ui.colored_label(color, text);
        });
    }

    fn send_tab(&mut self, ui: &mut egui::Ui, snapshot: &Snapshot) {
        ui.heading("Send");
        self.balance_card(ui, snapshot);

        let Some(selected) = self.selected.clone() else {
            ui.label("Create or choose a wallet before sending.");
            if ui.button("Choose a wallet").clicked() {
                self.startup_complete = false;
                self.picker_create = self.wallets.is_empty();
            }
            return;
        };

        let unlocked_here = self
            .unlocked
            .as_ref()
            .is_some_and(|(owner, _)| owner == &selected);
        if !unlocked_here {
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label("Unlock wallet to sign:");
                    let response = ui.add_sized(
                        [240.0, 20.0],
                        egui::TextEdit::singleline(&mut self.password)
                            .password(true)
                            .hint_text("wallet password"),
                    );
                    let enter = response.lost_focus()
                        && ui.input(|input| input.key_pressed(egui::Key::Enter));
                    if ui.button("Unlock").clicked() || enter {
                        self.unlock_wallet();
                    }
                });
            });
            ui.add_space(4.0);
        }

        // Known recipients: other local wallets + saved contacts.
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
            ui.label("Recipient");
            egui::ComboBox::from_id_salt("send-recipient")
                .selected_text(self.recipient.as_deref().unwrap_or("custom address"))
                .show_ui(ui, |ui| {
                    if ui
                        .selectable_value(&mut self.recipient, None, "custom address")
                        .clicked()
                    {
                        self.to.clear();
                    }
                    for (label, address) in &recipients {
                        if ui
                            .selectable_value(&mut self.recipient, Some(label.clone()), label)
                            .clicked()
                        {
                            self.to = address.clone();
                        }
                    }
                });
        });
        ui.horizontal(|ui| {
            ui.label("To");
            let response = ui.add_sized(
                [440.0, 20.0],
                egui::TextEdit::singleline(&mut self.to).hint_text("svc1… recipient address"),
            );
            let enter =
                response.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
            if enter {
                self.try_send();
            }
        });
        if !self.to.trim().is_empty() && !self.recipient_is_valid() {
            ui.colored_label(
                egui::Color32::RED,
                "Recipient must be a valid svc1 address (svc1 + 128 lowercase hex chars)",
            );
        }
        ui.horizontal(|ui| {
            ui.label("Contact name");
            ui.add_sized(
                [180.0, 20.0],
                egui::TextEdit::singleline(&mut self.contact_name).hint_text("optional label"),
            );
            if ui.button("Save contact").clicked() {
                let address = self.to.trim().to_string();
                self.remember_contact(&address);
            }
        });
        if !self.contacts.is_empty() {
            ui.collapsing(format!("Saved contacts ({})", self.contacts.len()), |ui| {
                let contacts = self.contacts.clone();
                for contact in contacts {
                    ui.horizontal(|ui| {
                        let label = if contact.name.trim().is_empty() {
                            short(&contact.address, 12)
                        } else {
                            contact.name.clone()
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
            });
        }

        ui.horizontal(|ui| {
            ui.label("Amount");
            ui.add_sized(
                [200.0, 20.0],
                egui::TextEdit::singleline(&mut self.amount).hint_text("0.00 SVC"),
            );
            if let Some(balance) = self.selected_balance(snapshot) {
                ui.small(format!("available {} SVC", format_amount(balance)));
            }
        });
        let fee = self.estimated_send_fee();
        ui.small(format!(
            "Automatic network fee ≈ {} SVC ({} base units/byte). The fee is quoted by the node when available.",
            format_amount(fee),
            savecoins::core::tx::FEE_RATE_PER_BYTE
        ));

        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let send_button =
                egui::Button::new(egui::RichText::new("Send transaction").color(INK).strong())
                    .fill(GOLD)
                    .min_size(egui::vec2(170.0, 34.0));
            if ui.add(send_button).clicked() {
                self.try_send();
            }
            if ui.button("Mine 1 block").clicked() {
                self.mine_blocks(1);
            }
        });
        ui.small("The transaction is signed in this process and submitted to your node. Pending transfers appear in the wallet activity on the Chain tab.");
    }

    fn receive_tab(&mut self, ui: &mut egui::Ui, _snapshot: &Snapshot) {
        ui.heading("Receive");
        let Some(address) = self.selected_address() else {
            ui.label("Create or choose a wallet to receive SVC.");
            if ui.button("Choose a wallet").clicked() {
                self.startup_complete = false;
                self.picker_create = self.wallets.is_empty();
            }
            return;
        };
        let wallet_name = self.selected.clone().unwrap_or_default();

        egui::Frame::group(ui.style())
            .fill(PANEL_GOLD)
            .stroke(egui::Stroke::new(1.0, GOLD_STROKE))
            .show(ui, |ui| {
                ui.vertical(|ui| {
                    ui.small(egui::RichText::new("YOUR ADDRESS").color(DIM));
                    ui.strong(wallet_name);
                    let mut display = address.clone();
                    ui.add_sized(
                        [520.0, 22.0],
                        egui::TextEdit::singleline(&mut display)
                            .clip_text(true)
                            .interactive(false),
                    );
                    ui.horizontal(|ui| {
                        if ui.button("Copy address").clicked() {
                            ui.ctx().copy_text(address.clone());
                        }
                        let uri = format!("svc:{address}");
                        if ui.button("Copy payment URI").clicked() {
                            ui.ctx().copy_text(uri);
                        }
                    });
                });
            });

        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.strong("Scan to pay");
                ui.add_space(4.0);
                self.qr_code(ui, &address);
            });
        });
        ui.small("Share this address or QR with the sender. Payments appear after the next block confirms them.");
    }

    /// Render the address QR matrix with the same painter used by the old
    /// Wallets tab (the `qrcode` crate emits the matrix; egui paints modules).
    fn qr_code(&self, ui: &mut egui::Ui, content: &str) {
        let code = match qrcode::QrCode::new(content.as_bytes()) {
            Ok(code) => code,
            Err(error) => {
                ui.colored_label(egui::Color32::RED, format!("QR error: {error}"));
                return;
            }
        };
        let modules = code.width();
        let colors = code.to_colors();
        let scale = 5.0;
        // One quiet-zone module on each side keeps phone cameras happy.
        let side = (modules as f32 + 2.0) * scale;
        let (response, painter) = ui.allocate_painter(egui::vec2(side, side), egui::Sense::hover());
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
            "{modules} modules · scan with the SaveCoins wallet scanner."
        ));
    }

    #[allow(dead_code)]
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
            let response = ui.add_sized([360.0, 20.0], egui::TextEdit::singleline(&mut self.to));
            let enter =
                response.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
            if enter {
                self.try_send();
            }
        });
        if !self.to.trim().is_empty() && !self.recipient_is_valid() {
            ui.colored_label(
                egui::Color32::RED,
                "Recipient must be a valid svc1 address (svc1 + 128 lowercase hex chars)",
            );
        }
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
                self.try_send();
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

    // ------------------------------------------------------------------
    // Settings, startup wallet picker and plain-wallet migration modals
    // ------------------------------------------------------------------

    fn persist_settings(&self) {
        if let Err(error) = save_gui_settings(&self.data_dir, &self.settings) {
            tracing::warn!("could not save GUI settings: {error}");
        }
    }

    /// Update the persisted auto-mine preference and start/stop the loop.
    fn set_auto_mine(&mut self, enabled: bool) {
        self.auto_mine = enabled;
        self.settings.auto_mine = enabled;
        self.persist_settings();
        if enabled {
            self.next_auto_mine = Instant::now();
        } else {
            self.stop_auto_mine();
        }
    }

    /// Persist the default wallet and make it the active selection.
    fn set_default_wallet(&mut self, name: String) {
        self.settings.default_wallet = Some(name.clone());
        self.persist_settings();
        self.select_wallet(name);
    }

    /// Public address that mining rewards are paid to. Mining only needs an
    /// address (never the key), so encrypted wallets are valid targets.
    fn mining_address(&self) -> Option<String> {
        let entries = wallet_addresses(&self.wallet_dir);
        if let Some(default_name) = self.settings.default_wallet.as_deref()
            && let Some((_, address, _)) = entries.iter().find(|(name, _, _)| name == default_name)
        {
            return Some(address.clone());
        }
        if let Some(selected_name) = self.selected.as_deref()
            && let Some((_, address, _)) = entries.iter().find(|(name, _, _)| name == selected_name)
        {
            return Some(address.clone());
        }
        if let Some((_, address, _)) = entries.first() {
            return Some(address.clone());
        }
        self.reward_address()
    }

    /// Unlock the picker's selected wallet via the shared `unlock_wallet`
    /// path (which opens the encryption wizard for plain wallets), then mark
    /// startup complete and persist the default wallet for encrypted ones.
    fn picker_unlock(&mut self) {
        self.unlock_wallet();
        if self.migrate_open {
            return;
        }
        if let Some((name, wallet)) = self.unlocked.clone()
            && self.selected.as_deref() == Some(name.as_str())
            && wallet.is_encrypted()
        {
            self.startup_complete = true;
            self.migrate_open = false;
            if self.settings.default_wallet.is_none() {
                self.settings.default_wallet = Some(name);
                self.persist_settings();
            }
        }
    }

    /// Re-encrypt a plain wallet in place through `Wallet::set_password`
    /// (the same encrypted save path used by the old encryption UI).
    fn confirm_migration(&mut self) {
        let password = self.manage_password.clone();
        if password.is_empty() {
            self.notify("Enter a new password to encrypt this wallet");
            return;
        }
        if password != self.manage_password_confirm {
            self.notify("New passwords do not match");
            return;
        }
        // Encrypt the wallet named by the wizard (`self.selected` is what the
        // `Encrypt <name>` title shows). Even if `self.unlocked` was cleared
        // while the wizard was open, a plain legacy wallet reloads from disk
        // with `None` password — no old password is ever required.
        let target_name = self
            .selected
            .clone()
            .or_else(|| self.unlocked.as_ref().map(|(name, _)| name.clone()));
        let Some(name) = target_name else {
            self.notify("Select a wallet to encrypt first");
            return;
        };
        let have_matching_plain = self
            .unlocked
            .as_ref()
            .is_some_and(|(owner, wallet)| owner == &name && !wallet.is_encrypted());
        if !have_matching_plain {
            match self.plain_wallet_for_encryption(&name) {
                Some(loaded) => self.unlocked = Some((name.clone(), loaded)),
                None => {
                    self.notify(format!(
                        "Could not load unencrypted wallet {name} to encrypt it"
                    ));
                    return;
                }
            }
        }
        let save_result = match self.unlocked.as_mut() {
            Some((_, wallet)) => wallet.set_password(Some(&password)),
            None => {
                self.notify("Unlock the wallet before encrypting it");
                return;
            }
        };
        if let Err(error) = save_result {
            self.notify(format!("Could not encrypt wallet: {error}"));
            return;
        }
        self.manage_password.clear();
        self.manage_password_confirm.clear();
        self.password.clear();
        self.migrate_open = false;
        self.startup_complete = true;
        if !name.is_empty() && self.settings.default_wallet.as_deref() != Some(name.as_str()) {
            self.settings.default_wallet = Some(name.clone());
        }
        self.persist_settings();
        self.refresh_wallets();
        self.notify(format!("Wallet {name} is now encrypted (PBKDF2 + AES-GCM)"));
        self.next_poll = Instant::now();
    }

    fn settings_window(&mut self, ctx: &egui::Context) {
        // Never overlap Settings with the startup picker or the mandatory
        // encryption wizard (both are true modals; Settings renders outside
        // the disabled background scope).
        if !self.show_settings || self.migrate_open || !self.startup_complete {
            return;
        }
        let mut open = self.show_settings;
        egui::Window::new("Settings")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_width(460.0)
            .show(ctx, |ui| {
                ui.heading("Default wallet");
                ui.label("Used on launch and as the mining reward address.");
                let wallet_names = self.wallets.clone();
                if wallet_names.is_empty() {
                    ui.colored_label(
                        egui::Color32::YELLOW,
                        "No wallets yet. Use the startup dialog to create one.",
                    );
                } else {
                    let selected_text = self
                        .settings
                        .default_wallet
                        .clone()
                        .or_else(|| self.selected.clone())
                        .unwrap_or_else(|| "Select a wallet".to_string());
                    egui::ComboBox::from_id_salt("settings-default-wallet")
                        .selected_text(selected_text)
                        .show_ui(ui, |ui| {
                            for name in wallet_names {
                                let is_default =
                                    self.settings.default_wallet.as_deref() == Some(name.as_str())
                                        || (self.settings.default_wallet.is_none()
                                            && self.selected.as_deref() == Some(name.as_str()));
                                if ui.selectable_label(is_default, &name).clicked() {
                                    self.set_default_wallet(name);
                                }
                            }
                        });
                }

                ui.separator();
                ui.heading("Auto-mining");
                let mut auto = self.auto_mine;
                if ui
                    .checkbox(&mut auto, "Auto-mine to the default wallet")
                    .changed()
                {
                    // Persisted to gui-settings.json; the loop only starts
                    // after a wallet is unlocked (see App::logic).
                    self.set_auto_mine(auto);
                }
                ui.small(
                    "Off by default. Even when enabled, mining starts only after a wallet is unlocked.",
                );

                ui.separator();
                ui.heading("Wallet encryption");
                if let Some(selected) = self.selected.clone() {
                    if self.selected_is_plain() {
                        ui.colored_label(
                            egui::Color32::YELLOW,
                            format!("{selected} is stored unencrypted (legacy plain JSON)."),
                        );
                        ui.small(
                            "No current password is required: SaveCoins uses your unlocked wallet key directly. Choose a new password to encrypt it now — your keys and address stay the same.",
                        );
                        ui.horizontal(|ui| {
                            ui.label("New password");
                            ui.add_sized(
                                [250.0, 20.0],
                                egui::TextEdit::singleline(&mut self.manage_password)
                                    .password(true),
                            );
                        });
                        ui.horizontal(|ui| {
                            ui.label("Confirm password");
                            let response = ui.add_sized(
                                [250.0, 20.0],
                                egui::TextEdit::singleline(&mut self.manage_password_confirm)
                                    .password(true),
                            );
                            let enter = response.lost_focus()
                                && ui.input(|input| input.key_pressed(egui::Key::Enter));
                            if ui.button("Encrypt wallet").clicked() || enter {
                                let password = self.manage_password.clone();
                                self.set_wallet_password(&password);
                            }
                        });
                    } else {
                        ui.colored_label(
                            egui::Color32::from_rgb(130, 220, 150),
                            format!("{selected} is encrypted (PBKDF2 + AES-GCM)."),
                        );
                    }
                } else {
                    ui.label("Select a wallet to manage its encryption.");
                }

                ui.separator();
                ui.heading("Backup & import");
                ui.small(
                    "Wallet files are the keys; keep an offline backup. Export copies the selected wallet JSON.",
                );
                ui.add_sized(
                    [420.0, 20.0],
                    egui::TextEdit::singleline(&mut self.backup_path).hint_text(
                        "export destination path (blank = next to the wallet folder)",
                    ),
                );
                if ui.button("Export selected wallet").clicked() {
                    if let Some(name) = self.selected.clone() {
                        self.export_wallet(&name);
                    } else {
                        self.notify("Select a wallet first");
                    }
                }
                ui.add_sized(
                    [420.0, 20.0],
                    egui::TextEdit::singleline(&mut self.import_path)
                        .hint_text("path to a wallet backup (.json or .svc-wallet)"),
                );
                if ui.button("Import wallet file").clicked() {
                    self.import_wallet();
                }

                ui.separator();
                ui.small(format!(
                    "Settings file: {}",
                    gui_settings_path(&self.data_dir).display()
                ));
                ui.small(format!("Wallet directory: {}", self.wallet_dir.display()));
            });
        self.show_settings = open;
    }

    fn picker_window(&mut self, ctx: &egui::Context) {
        if self.startup_complete {
            return;
        }
        if self.wallets.is_empty() {
            self.picker_create = true;
        }
        egui::Window::new("Choose a wallet")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .default_width(470.0)
            .show(ctx, |ui| {
                ui.set_min_width(430.0);
                ui.label(
                    "Unlock an existing wallet or create a new encrypted wallet. The node keeps syncing in the background.",
                );
                ui.add_space(6.0);

                if !self.wallets.is_empty() {
                    ui.heading("Your wallets");
                    egui::ScrollArea::vertical()
                        .max_height(170.0)
                        .show(ui, |ui| {
                            for name in self.wallets.clone() {
                                let active = self.selected.as_deref() == Some(name.as_str());
                                if ui.selectable_label(active, &name).clicked() {
                                    self.select_wallet(name);
                                }
                            }
                        });
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.label("Password");
                        let response = ui.add_sized(
                            [230.0, 20.0],
                            egui::TextEdit::singleline(&mut self.password)
                                .password(true)
                                .hint_text("required for encrypted wallets"),
                        );
                        let enter = response.lost_focus()
                            && ui.input(|input| input.key_pressed(egui::Key::Enter));
                        if ui.button("Unlock").clicked() || enter {
                            self.picker_unlock();
                        }
                    });
                    if self.selected_is_plain() {
                        ui.small(
                            "The selected wallet is unencrypted; unlocking asks for a new password to encrypt it.",
                        );
                    }
                    ui.separator();
                }

                ui.horizontal(|ui| {
                    ui.heading("Create new wallet");
                    if !self.picker_create && ui.button("Show form").clicked() {
                        self.picker_create = true;
                    }
                });
                if self.picker_create {
                    ui.horizontal(|ui| {
                        ui.label("Name");
                        ui.add_sized(
                            [280.0, 20.0],
                            egui::TextEdit::singleline(&mut self.new_name)
                                .hint_text("e.g. savings"),
                        );
                    });
                    ui.horizontal(|ui| {
                        ui.label("Password");
                        ui.add_sized(
                            [280.0, 20.0],
                            egui::TextEdit::singleline(&mut self.new_password).password(true),
                        );
                    });
                    ui.horizontal(|ui| {
                        ui.label("Confirm");
                        let response = ui.add_sized(
                            [280.0, 20.0],
                            egui::TextEdit::singleline(&mut self.new_password_confirm)
                                .password(true),
                        );
                        let enter = response.lost_focus()
                            && ui.input(|input| input.key_pressed(egui::Key::Enter));
                        if ui.button("Create encrypted wallet").clicked() || enter {
                            self.create_wallet();
                        }
                    });
                    ui.small(
                        "A password is required. Keys are sealed with PBKDF2 + AES-GCM and never leave this computer.",
                    );
                }
            });
    }

    fn migration_window(&mut self, ctx: &egui::Context) {
        if !self.migrate_open {
            return;
        }
        let wallet_name = self
            .selected
            .clone()
            .unwrap_or_else(|| "wallet".to_string());
        // Mandatory modal: no `.open()` handle means egui renders no close
        // button, `.collapsible(false)` disables collapse, and there is no
        // Skip button. Background UI and Settings are disabled while open.
        egui::Window::new(format!("Encrypt {wallet_name}"))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .default_width(450.0)
            .show(ctx, |ui| {
                ui.set_min_width(410.0);
                ui.label(
                    "This wallet is stored as plain JSON. Set a new password to encrypt it now with PBKDF2 + AES-GCM. The key and address stay unchanged and never leave this computer.",
                );
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label("New password");
                    ui.add_sized(
                        [250.0, 20.0],
                        egui::TextEdit::singleline(&mut self.manage_password).password(true),
                    );
                });
                ui.horizontal(|ui| {
                    ui.label("Confirm password");
                    let response = ui.add_sized(
                        [250.0, 20.0],
                        egui::TextEdit::singleline(&mut self.manage_password_confirm)
                            .password(true),
                    );
                    let enter = response.lost_focus()
                        && ui.input(|input| input.key_pressed(egui::Key::Enter));
                    if ui.button("Encrypt and continue").clicked() || enter {
                        self.confirm_migration();
                    }
                });
                ui.small(
                    "A password is required to continue — unencrypted wallets are not allowed.",
                );
            });
    }

    /// Non-blocking tray event polling plus close-to-tray interception.
    fn handle_window_events(&mut self, ctx: &egui::Context) {
        // Pump AppIndicator D-Bus menu traffic and GTK signals on Linux, and
        // keep logic() ticking at eframe's invisible-window cadence (10 Hz)
        // while the tray is active so menus respond even with the window
        // hidden. (egui picks the earliest requested repaint, overriding the
        // 500 ms timer at the end of logic().) RPC `poll()` is self-throttled.
        pump_gtk_main_context();
        #[cfg(target_os = "linux")]
        if self.tray.is_some() {
            ctx.request_repaint_after(Duration::from_millis(100));
        }

        while let Ok(event) = tray_icon::menu::MenuEvent::receiver().try_recv() {
            match event.id.0.as_str() {
                "show" => self.show_main_window(ctx),
                // Raise the window and open the Settings dialog (never on
                // top of a mandatory startup/migration modal).
                "settings" => {
                    if !self.migrate_open && self.startup_complete {
                        self.show_settings = true;
                    }
                    self.show_main_window(ctx);
                }
                // "Close Window": hide to the tray, keep the node/wallet running.
                "close" => self.hide_main_window(ctx),
                "quit" => self.request_quit(ctx),
                _ => {}
            }
        }
        while let Ok(event) = tray_icon::TrayIconEvent::receiver().try_recv() {
            match event {
                // Only left-click raises the window. Right-click must pass
                // through to the tray library's context menu (Windows shows it
                // on right-click when menu_on_left_click is false); handling it
                // here would steal focus and dismiss the menu immediately.
                tray_icon::TrayIconEvent::Click {
                    button: tray_icon::MouseButton::Left,
                    button_state: tray_icon::MouseButtonState::Up,
                    ..
                }
                | tray_icon::TrayIconEvent::DoubleClick {
                    button: tray_icon::MouseButton::Left,
                    ..
                } => self.show_main_window(ctx),
                _ => {}
            }
        }

        // Note: the window X is intercepted in `ui()` (`handle_close_request`)
        // because egui reuses the last visible frame's input while hidden, and
        // acting on a stale `close_requested` here could immediately re-hide a
        // window raised from the tray.

        // Insurance in case ViewportCommand::Close does not end the loop.
        if self.quit_requested
            && let Some(deadline) = self.quit_deadline
            && Instant::now() >= deadline
        {
            self.auto_mine_stop.store(true, Ordering::Relaxed);
            if let Some(mut node) = self.node_child.take() {
                node.shutdown();
            }
            std::process::exit(0);
        }
    }

    /// Intercept the window close button: hide to the tray instead of exiting.
    /// Only called from `ui`, which does not run while the window is hidden, so
    /// a stale `close_requested` from the last visible frame cannot re-hide a
    /// window that was just raised from the tray.
    fn handle_close_request(&mut self, ctx: &egui::Context) {
        let close_requested = ctx.input(|input| input.viewport().close_requested());
        if close_requested && !self.quit_requested {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
        }
    }

    fn show_main_window(&self, ctx: &egui::Context) {
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
    }

    /// Hide the window while the app keeps running in the tray.
    fn hide_main_window(&self, ctx: &egui::Context) {
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
    }

    fn request_quit(&mut self, ctx: &egui::Context) {
        if self.quit_requested {
            return;
        }
        self.quit_requested = true;
        self.quit_deadline = Some(Instant::now() + Duration::from_millis(1500));
        // Stop the auto-miner so its worker cannot restart while closing.
        self.auto_mine = false;
        self.auto_mine_stop.store(true, Ordering::Relaxed);
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    fn miner_tab(&mut self, ui: &mut egui::Ui, snapshot: &Snapshot) {
        ui.heading("Miner");
        let manual = self.manual_mining.load(Ordering::Relaxed);
        match self.mining_address() {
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
            .checkbox(&mut auto, "Auto-mine to the default wallet")
            .changed()
        {
            // Persisted in gui-settings.json; the loop only starts once a
            // wallet is unlocked (see App::logic).
            self.set_auto_mine(auto);
        }
        if let Some(address) = self.mining_address() {
            ui.horizontal(|ui| {
                ui.label("auto-mine target");
                ui.monospace(short(&address, 18));
            });
        }
        if self.auto_mine && self.unlocked.is_none() {
            ui.colored_label(
                egui::Color32::YELLOW,
                "Unlock a wallet to start auto-mining.",
            );
        }
        ui.horizontal(|ui| {
            if auto_running {
                ui.colored_label(egui::Color32::from_rgb(245, 197, 66), "auto-mining");
                if ui.button("Stop auto-mine").clicked() {
                    self.set_auto_mine(false);
                }
            } else if self.auto_mine {
                ui.colored_label(
                    egui::Color32::YELLOW,
                    "auto-mine waiting for an unlocked wallet…",
                );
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

    /// Explore tab: render rows prepared by the background poller. No RPC
    /// calls happen here, so opening or scrolling the tab never blocks the UI.
    fn explore(&mut self, ui: &mut egui::Ui, snapshot: &Snapshot) {
        ui.heading("Explore");
        if snapshot.status.is_none() {
            ui.label("Node unreachable");
            ui.label(format!("Trying to reach {}", self.rpc));
            if let Some(error) = &snapshot.error {
                ui.colored_label(egui::Color32::YELLOW, format!("Last error: {error}"));
            }
            return;
        }
        if ui.button("Refresh").clicked() {
            self.next_poll = Instant::now();
        }
        let entries = match &snapshot.explore {
            Some(entries) => entries,
            None => {
                ui.label("Loading on-chain activity…");
                return;
            }
        };
        if entries.is_empty() {
            ui.label("No wallets found on the chain");
            return;
        }
        for entry in entries {
            let total = entry.sent.len() + entry.received.len();
            egui::Frame::group(ui.style())
                .fill(PANEL_GOLD)
                .stroke(egui::Stroke::new(1.0, GOLD_STROKE))
                .show(ui, |ui| {
                    ui.heading(format!(
                        "{} — {}",
                        short(&entry.address, 12),
                        entry.name.as_deref().unwrap_or("other")
                    ));
                    ui.horizontal(|ui| {
                        ui.label("address:");
                        ui.monospace(short(&entry.address, 18));
                    });
                    ui.label(format!("balance: {}", entry.balance));
                    if total == 0 {
                        ui.small("No payments for this address.");
                        return;
                    }
                    let mut lines: Vec<String> = Vec::with_capacity(total + 2);
                    lines.push("Sent:".to_string());
                    lines.extend(entry.sent.iter().cloned());
                    lines.push("Received:".to_string());
                    lines.extend(entry.received.iter().cloned());
                    if total > 8 {
                        egui::ScrollArea::vertical()
                            .max_height(220.0)
                            .show(ui, |ui| {
                                for line in lines {
                                    ui.monospace(line);
                                }
                            });
                    } else {
                        for line in lines {
                            ui.monospace(line);
                        }
                    }
                });
        }
    }
}

/// Decode the icon compiled into this binary exactly once and return its RGBA
/// pixels. Both the eframe window icon and the tray icon are built from this
/// same buffer, so the window, taskbar and tray always show one SaveCoins mark.
fn load_app_icon_rgba() -> Option<(u32, u32, Vec<u8>)> {
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../../icon.png")).ok()?;
    Some((icon.width, icon.height, icon.rgba))
}

/// Edge length (px) of the tray copy of the icon. The full-resolution
/// 1254×1254 icon is used for the window; tray hosts get a small 128×128 PNG
/// derived from the exact same decoded RGBA bytes so AppIndicator payloads stay
/// tiny and render reliably.
const TRAY_ICON_SIZE: u32 = 128;

/// Area-averaging (box filter) downsample of an RGBA buffer using straight
/// channel averages. Pure std math — no image crate needed.
fn downscale_rgba(rgba: &[u8], src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> Vec<u8> {
    let expected = (src_w as usize)
        .checked_mul(src_h as usize)
        .and_then(|px| px.checked_mul(4));
    if dst_w == 0 || dst_h == 0 || src_w == 0 || src_h == 0 {
        return Vec::new();
    }
    if expected.is_none_or(|len| rgba.len() < len) {
        return Vec::new();
    }
    let scale_x = src_w as f64 / dst_w as f64;
    let scale_y = src_h as f64 / dst_h as f64;
    let mut out = vec![0u8; (dst_w as usize) * (dst_h as usize) * 4];
    for dy in 0..dst_h {
        let y0 = dy as f64 * scale_y;
        let y1 = (dy + 1) as f64 * scale_y;
        let iy_start = y0.floor() as u32;
        let iy_end = (y1.ceil() as u32).min(src_h);
        for dx in 0..dst_w {
            let x0 = dx as f64 * scale_x;
            let x1 = (dx + 1) as f64 * scale_x;
            let ix_start = x0.floor() as u32;
            let ix_end = (x1.ceil() as u32).min(src_w);
            let (mut r, mut g, mut b, mut a, mut weight_sum) =
                (0.0f64, 0.0f64, 0.0f64, 0.0f64, 0.0f64);
            for iy in iy_start..iy_end {
                let wy = (y1.min((iy + 1) as f64) - y0.max(iy as f64)).max(0.0);
                if wy <= 0.0 {
                    continue;
                }
                for ix in ix_start..ix_end {
                    let wx = (x1.min((ix + 1) as f64) - x0.max(ix as f64)).max(0.0);
                    let weight = wx * wy;
                    if weight <= 0.0 {
                        continue;
                    }
                    let idx = ((iy * src_w + ix) as usize) * 4;
                    r += rgba[idx] as f64 * weight;
                    g += rgba[idx + 1] as f64 * weight;
                    b += rgba[idx + 2] as f64 * weight;
                    a += rgba[idx + 3] as f64 * weight;
                    weight_sum += weight;
                }
            }
            let out_idx = ((dy * dst_w + dx) as usize) * 4;
            if weight_sum > 0.0 {
                out[out_idx] = (r / weight_sum).round().clamp(0.0, 255.0) as u8;
                out[out_idx + 1] = (g / weight_sum).round().clamp(0.0, 255.0) as u8;
                out[out_idx + 2] = (b / weight_sum).round().clamp(0.0, 255.0) as u8;
                out[out_idx + 3] = (a / weight_sum).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    out
}

/// Initialise GTK on Linux before creating AppIndicator widgets. Neither
/// `tray-icon` 0.29 nor `libappindicator` 0.10 calls `gtk::init()` itself, and
/// GTK3 menus/asserts misbehave without it. `gtk::init()` uses `gtk_init_check`
/// so a missing display returns `Err` rather than aborting the process.
fn init_gtk_for_tray() -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
        gtk::init().map_err(|error| format!("GTK initialization failed: {error}"))?;
    }
    Ok(())
}

/// Non-blocking GLib main-context pump.
///
/// `gtk::init()` acquires GLib's default main context on the main thread.
/// AppIndicator's D-Bus menu protocol (`com.canonical.dbusmenu`) and GTK menu
/// `activate` signals (which emit muda `MenuEvent`s) are dispatched on that
/// main context, which eframe's winit event loop does not pump by itself.
fn pump_gtk_main_context() {
    #[cfg(target_os = "linux")]
    {
        let context = gtk::glib::MainContext::default();
        // Bounded non-blocking drain; stops as soon as no source is ready.
        for _ in 0..64 {
            if !context.iteration(false) {
                break;
            }
        }
    }
}

/// Build the system tray icon with a Show / Settings / Close / Quit menu.
///
/// `icon_rgba` is the exact full-resolution buffer used for the window icon;
/// only the tray copy is downscaled to [`TRAY_ICON_SIZE`]. The returned
/// `TrayIcon` owns its `Menu` (in both the GTK and Windows backends), so
/// keeping it on `App` keeps the menu alive for the process lifetime.
/// Returns `None` if GTK or the platform tray backend cannot initialise; the
/// GUI then behaves as a normal window.
fn build_tray_icon(icon_rgba: Option<(u32, u32, Vec<u8>)>) -> Option<tray_icon::TrayIcon> {
    let build = move || -> Result<tray_icon::TrayIcon, Box<dyn std::error::Error>> {
        init_gtk_for_tray().map_err(std::io::Error::other)?;
        let (width, height, rgba) =
            icon_rgba.ok_or_else(|| std::io::Error::other("bundled icon.png failed to decode"))?;
        let tray_rgba = downscale_rgba(&rgba, width, height, TRAY_ICON_SIZE, TRAY_ICON_SIZE);
        let icon = tray_icon::Icon::from_rgba(tray_rgba, TRAY_ICON_SIZE, TRAY_ICON_SIZE)?;
        let menu = tray_icon::menu::Menu::new();
        let show_item = tray_icon::menu::MenuItem::with_id("show", "Show SaveCoins", true, None);
        let settings_item = tray_icon::menu::MenuItem::with_id("settings", "Settings…", true, None);
        // "Close" hides the window to the tray (same as the window X).
        let close_item = tray_icon::menu::MenuItem::with_id("close", "Close Window", true, None);
        let quit_item = tray_icon::menu::MenuItem::with_id("quit", "Quit SaveCoins", true, None);
        menu.append_items(&[&show_item, &settings_item, &close_item])?;
        menu.append(&tray_icon::menu::PredefinedMenuItem::separator())?;
        menu.append(&quit_item)?;
        let tray = tray_icon::TrayIconBuilder::new()
            .with_icon(icon)
            .with_tooltip("SaveCoins")
            .with_menu(Box::new(menu))
            // Windows: left click raises the window, right click opens the
            // menu. Linux AppIndicator ignores this flag and presents the
            // menu directly from the indicator.
            .with_menu_on_left_click(false)
            .build()?;
        Ok(tray)
    };
    match build() {
        Ok(tray) => Some(tray),
        Err(error) => {
            eprintln!("SaveCoins tray icon unavailable: {error}");
            None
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
    // Decode the bundled icon once; the window and tray share these RGBA bytes.
    let icon_rgba = load_app_icon_rgba();
    let window_icon = icon_rgba
        .as_ref()
        .map(|(width, height, rgba)| egui::IconData {
            width: *width,
            height: *height,
            rgba: rgba.clone(),
        });
    let mut app = App::new(args, token, child);
    // The tray is best-effort: a missing D-Bus/SNI host or platform limitation
    // must never stop the GUI from launching.
    app.tray = build_tray_icon(icon_rgba);
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("SaveCoins")
        // Stable WM_CLASS so Cinnamon taskbar pinning groups with
        // StartupWMClass=SaveCoins in savecoins.desktop.
        .with_app_id("SaveCoins")
        .with_inner_size([1100.0, 780.0]);
    if let Some(icon) = window_icon {
        viewport = viewport.with_icon(icon);
    }
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    eframe::run_native("SaveCoins", options, Box::new(move |_| Ok(Box::new(app))))
}

#[cfg(test)]
mod tests {
    use std::io::Write;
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
    fn explore_amounts_use_readable_subunits() {
        assert_eq!(format_units(0), "0 nSVC");
        assert_eq!(format_units(1), "10 nSVC");
        assert_eq!(format_units(567), "5.67 µSVC");
        assert_eq!(format_units(COIN / 1_000_000), "1 µSVC");
        assert_eq!(format_units(567_000), "5.67 mSVC");
        assert_eq!(format_units(4_500_000_000), "45 SVC");
        assert_eq!(format_units(COIN + 12_340_000), "1.1234 SVC");
        let line = activity_tx_line(&json!({
            "block": 42,
            "id": "abcdef1234567890",
            "amount": 4_500_000_000_u64,
            "fee": 567_u64,
            "timestamp": 1000_u64
        }));
        assert!(line.contains("45 SVC (fee 5.67 µSVC)"), "{line}");
        assert!(!line.contains("4500000000 SVC"), "{line}");
    }

    #[test]
    fn explore_fetch_bounds_addresses_and_uses_background_agent() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://{addr}");
        let requests = Arc::new(Mutex::new(Vec::<String>::new()));
        let requests_server = requests.clone();
        let server = thread::spawn(move || {
            for stream in listener.incoming().take(1) {
                let mut stream = stream.unwrap();
                let mut buf = [0_u8; 8192];
                let n = stream.read(&mut buf).unwrap_or(0);
                let request = String::from_utf8_lossy(&buf[..n]).to_string();
                let path = request.split_whitespace().nth(1).unwrap_or("").to_string();
                requests_server.lock().unwrap().push(path.clone());
                // Return a coinbase payment plus one counterparty.
                let body = json!([{
                    "block": 1,
                    "id": "tx1",
                    "from": "COINBASE",
                    "to": "svc1wallet",
                    "amount": 4_500_000_000_u64,
                    "fee": 0_u64,
                    "timestamp": 1000_u64,
                    "coinbase": true
                }])
                .to_string();
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes());
            }
        });
        let agent = http_agent();
        let entries = fetch_explore(
            &agent,
            &base,
            "",
            &[("savings".to_string(), "svc1wallet".to_string())],
            &[json!({ "name": "savings", "address": "svc1wallet", "balance": 4_500_000_000_u64 })],
        )
        .unwrap();
        server.join().unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].name.as_deref(), Some("savings"));
        assert_eq!(entries[0].balance, "45 SVC");
        assert_eq!(entries[0].received.len(), 1);
        assert!(entries[0].received[0].contains("45 SVC"));
        assert!(entries[0].sent.is_empty());
        assert_eq!(requests.lock().unwrap().len(), 1);
    }

    #[test]
    fn explore_renders_cached_entries_without_network() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = test_gui_app(dir.path());
        let snapshot = Snapshot {
            status: Some(json!({ "height": 1 })),
            explore: Some(vec![ExploreEntry {
                address: "svc1wallet".into(),
                name: Some("savings".into()),
                balance: "45 SVC".into(),
                sent: vec!["#1 · abcdef12 · 1.5 SVC (fee 5.67 µSVC) · ts 1".into()],
                received: vec!["#2 · 12345678 · 45 SVC (fee 0 nSVC) · ts 2".into()],
            }]),
            ..Snapshot::default()
        };
        let ctx = egui::Context::default();
        let mut full = ctx.run_pass(egui::RawInput::default(), |ctx| {
            egui::Window::new("explore-test").show(ctx, |ui| {
                app.explore(ui, &snapshot);
            });
        });
        full.textures_delta.clear();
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

    #[test]
    fn downscale_rgba_averages_box_pixels() {
        // 2×2 image -> 1×1: average of the four pixels.
        let src = vec![
            0, 0, 0, 255, //
            100, 100, 100, 255, //
            200, 200, 200, 255, //
            255, 255, 255, 255,
        ];
        let out = downscale_rgba(&src, 2, 2, 1, 1);
        assert_eq!(out.len(), 4);
        assert_eq!(out, vec![139, 139, 139, 255]);

        // Solid colour stays solid under box filtering.
        let solid = [10u8, 20, 30, 255].repeat(16);
        assert_eq!(
            downscale_rgba(&solid, 4, 4, 2, 2),
            [10u8, 20, 30, 255].repeat(4)
        );

        // Degenerate inputs return an empty buffer instead of panicking.
        assert!(downscale_rgba(&[], 0, 0, 128, 128).is_empty());
        assert!(downscale_rgba(&src, 2, 2, 0, 1).is_empty());
    }

    #[test]
    fn bundled_icon_decodes_and_downscales_for_tray() {
        let (width, height, rgba) = load_app_icon_rgba().expect("bundled icon.png decodes");
        assert_eq!((width, height), (1254, 1254));
        assert_eq!(rgba.len(), (width * height * 4) as usize);
        let tray = downscale_rgba(&rgba, width, height, TRAY_ICON_SIZE, TRAY_ICON_SIZE);
        assert_eq!(tray.len(), (TRAY_ICON_SIZE * TRAY_ICON_SIZE * 4) as usize);
        assert!(tray_icon::Icon::from_rgba(tray, TRAY_ICON_SIZE, TRAY_ICON_SIZE).is_ok());
    }

    fn test_gui_app(root: &Path) -> App {
        let wallet_dir = root.join("wallets");
        let data_dir = root.join("data");
        let args = GuiArgs::parse_from([
            "svc-gui",
            "--no-auto-node",
            "--no-auto-mine",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--wallet-dir",
            wallet_dir.to_str().unwrap(),
        ]);
        App::new(args, "test-token".to_string(), None)
    }

    fn on_disk_is_plain(wallet_dir: &Path, name: &str) -> bool {
        let raw = fs::read_to_string(wallet_dir.join(format!("{name}.json"))).unwrap();
        let value: Value = serde_json::from_str(&raw).unwrap();
        value.get("secret").is_some() && value.get("encrypted").is_none()
    }

    #[test]
    fn plain_wallet_unlock_always_requires_encryption_wizard() {
        let dir = tempfile::tempdir().unwrap();
        let wallet_dir = dir.path().join("wallets");
        let legacy = Wallet::create(&wallet_dir, "legacy", None).unwrap();
        let address = legacy.address().to_string();
        let secret = legacy.secret().to_string();

        let mut app = test_gui_app(dir.path());
        assert_eq!(app.selected.as_deref(), Some("legacy"));
        assert!(!app.startup_complete && !app.migrate_open);

        // Startup picker path opens the wizard and marks startup complete.
        app.picker_unlock();
        assert!(app.migrate_open && app.startup_complete);
        assert!(on_disk_is_plain(&app.wallet_dir, "legacy"));

        // Empty password and mismatched confirmation cannot dismiss it.
        app.manage_password.clear();
        app.manage_password_confirm.clear();
        app.confirm_migration();
        assert!(app.migrate_open && on_disk_is_plain(&app.wallet_dir, "legacy"));
        app.manage_password = "correct-horse-battery".to_string();
        app.manage_password_confirm = "staple".to_string();
        app.confirm_migration();
        assert!(app.migrate_open && on_disk_is_plain(&app.wallet_dir, "legacy"));
        assert!(app.notice.lock().unwrap().contains("do not match"));

        // Valid confirmation encrypts the file on disk and keeps the key.
        app.manage_password = "correct-horse-battery".to_string();
        app.manage_password_confirm = "correct-horse-battery".to_string();
        app.confirm_migration();
        assert!(!app.migrate_open && app.startup_complete);
        assert!(app.manage_password.is_empty() && app.manage_password_confirm.is_empty());
        assert!(!on_disk_is_plain(&app.wallet_dir, "legacy"));
        assert!(Wallet::load(&app.wallet_dir, "legacy", None).is_err());
        let reloaded =
            Wallet::load(&app.wallet_dir, "legacy", Some("correct-horse-battery")).unwrap();
        assert!(reloaded.is_encrypted());
        assert_eq!(reloaded.address(), address);
        assert_eq!(reloaded.secret(), secret);
        assert_eq!(app.settings.default_wallet.as_deref(), Some("legacy"));

        // Once encrypted, re-locking and unlocking no longer opens the wizard.
        app.lock_wallet();
        app.password = "correct-horse-battery".to_string();
        app.unlock_wallet();
        assert!(!app.migrate_open && app.unlocked.is_some());

        // Non-picker unlock path (Send tab / direct unlock_wallet after startup):
        // another plain wallet must open the wizard even with startup_complete set.
        Wallet::create(&app.wallet_dir, "legacy2", None).unwrap();
        app.select_wallet("legacy2".to_string());
        app.startup_complete = true;
        app.migrate_open = false;
        app.manage_password = "stale".to_string();
        app.manage_password_confirm = "stale".to_string();
        app.unlock_wallet();
        assert!(app.migrate_open && app.startup_complete);
        assert!(app.manage_password.is_empty() && app.manage_password_confirm.is_empty());

        // Signing entry points cannot bypass the wizard either.
        app.migrate_open = false;
        app.send();
        assert!(
            app.migrate_open,
            "send() on a plain wallet must reopen migration"
        );
    }

    #[test]
    fn import_plain_wallet_opens_wizard_but_encrypted_import_does_not() {
        let dir = tempfile::tempdir().unwrap();
        let usb_dir = dir.path().join("usb");
        let legacy = Wallet::create(&usb_dir, "usb-plain", None).unwrap();
        Wallet::create(&usb_dir, "usb-enc", Some("already-pass")).unwrap();

        let mut app = test_gui_app(dir.path());
        app.startup_complete = true;
        app.show_settings = true;
        app.import_path = usb_dir
            .join("usb-plain.json")
            .to_string_lossy()
            .into_owned();
        app.import_wallet();

        assert!(app.migrate_open && app.startup_complete);
        assert!(!app.show_settings, "Settings must close behind the wizard");
        assert_eq!(app.selected.as_deref(), Some("usb-plain"));
        assert!(app.import_path.is_empty());
        assert!(on_disk_is_plain(&app.wallet_dir, "usb-plain"));

        app.manage_password = "brand-new-pw".to_string();
        app.manage_password_confirm = "brand-new-pw".to_string();
        app.confirm_migration();
        assert!(!app.migrate_open);

        let imported = Wallet::load(&app.wallet_dir, "usb-plain", Some("brand-new-pw")).unwrap();
        assert!(imported.is_encrypted());
        assert_eq!(imported.address(), legacy.address());
        assert_eq!(imported.secret(), legacy.secret());
        // Import copies the backup; the external USB backup stays untouched.
        assert!(
            !Wallet::load(&usb_dir, "usb-plain", None)
                .unwrap()
                .is_encrypted()
        );

        // Importing an already-encrypted wallet keeps prior behavior (no wizard).
        app.show_settings = true;
        app.import_path = usb_dir.join("usb-enc.json").to_string_lossy().into_owned();
        app.import_wallet();
        assert!(!app.migrate_open);
        assert!(app.show_settings);
        assert_eq!(app.selected.as_deref(), Some("usb-enc"));
        assert!(
            Wallet::load(&app.wallet_dir, "usb-enc", Some("already-pass"))
                .unwrap()
                .is_encrypted()
        );
    }

    #[test]
    fn plain_wallet_reencrypt_after_passwordless_unlock_never_needs_old_password() {
        let dir = tempfile::tempdir().unwrap();
        let wallet_dir = dir.path().join("wallets");
        let legacy = Wallet::create(&wallet_dir, "legacy", None).unwrap();
        let address = legacy.address().to_string();
        let secret = legacy.secret().to_string();

        let mut app = test_gui_app(dir.path());
        // Unlock legacy wallet with NO password at all.
        app.password.clear();
        app.picker_unlock();
        assert!(
            app.unlocked.is_some(),
            "plain wallet unlocks without password"
        );
        assert!(app.migrate_open, "migration wizard opens after unlock");

        // Render the actual egui migration window headlessly to verify UI layout.
        let ctx = egui::Context::default();
        let mut full = ctx.run_pass(egui::RawInput::default(), |ctx| {
            app.migration_window(ctx);
        });
        full.textures_delta.clear();

        // Even if the in-memory unlocked entry is gone and stale password text
        // is present, confirm_migration reloads the plain wallet with no password.
        app.unlocked = None;
        app.password = "stale-wrong-password".to_string();
        app.manage_password = "fresh-pass-123".to_string();
        app.manage_password_confirm = "fresh-pass-123".to_string();
        app.confirm_migration();
        assert!(
            !app.migrate_open,
            "migration completed without old password"
        );
        let encrypted = Wallet::load(&app.wallet_dir, "legacy", Some("fresh-pass-123")).unwrap();
        assert!(encrypted.is_encrypted());
        assert_eq!(encrypted.address(), address);
        assert_eq!(encrypted.secret(), secret);
        assert_eq!(
            app.unlocked.as_ref().map(|(_, w)| w.address()),
            Some(address.as_str())
        );

        // Now exercise the post-unlock Settings "Encrypt wallet" path on a
        // separate legacy plain wallet, also with stale password text present.
        let legacy_b = Wallet::create(&app.wallet_dir, "legacy-b", None).unwrap();
        let addr_b = legacy_b.address().to_string();
        let secret_b = legacy_b.secret().to_string();
        app.select_wallet("legacy-b".to_string());
        app.lock_wallet();
        app.password.clear();
        app.unlock_wallet(); // passwordless unlock -> wizard opens
        assert!(app.migrate_open && app.unlocked.is_some());

        // Simulate using Settings post-unlock instead of the modal: close modal
        // in test state, set stale password field, encrypt via set_wallet_password.
        app.migrate_open = false;
        app.show_settings = true;
        app.password = "some-old-text-that-should-be-ignored".to_string();
        app.manage_password = "settings-pass-456".to_string();
        app.manage_password_confirm = "settings-pass-456".to_string();

        // Render Settings window headlessly with plain wallet selected.
        let mut full = ctx.run_pass(egui::RawInput::default(), |ctx| {
            app.settings_window(ctx);
        });
        full.textures_delta.clear();

        app.set_wallet_password("settings-pass-456");
        assert!(!app.migrate_open);
        assert!(app.password.is_empty());
        assert!(!on_disk_is_plain(&app.wallet_dir, "legacy-b"));
        let disk_b = Wallet::load(&app.wallet_dir, "legacy-b", Some("settings-pass-456")).unwrap();
        assert!(disk_b.is_encrypted());
        assert_eq!(disk_b.address(), addr_b);
        assert_eq!(disk_b.secret(), secret_b);

        // Render Settings window again (now shows encrypted label branch).
        let mut full = ctx.run_pass(egui::RawInput::default(), |ctx| {
            app.settings_window(ctx);
        });
        full.textures_delta.clear();

        // Re-lock: now the NEW password unlocks it, with no migration wizard.
        app.lock_wallet();
        assert!(app.unlocked.is_none());
        app.password = "settings-pass-456".to_string();
        app.unlock_wallet();
        assert!(app.unlocked.is_some() && !app.migrate_open);
    }

    #[test]
    fn sync_indicator_waits_until_within_lag_of_public_height() {
        let mut snapshot = Snapshot {
            status: Some(json!({ "height": 100 })),
            public_height: Some(100 + SYNC_LAG_BLOCKS + 1),
            ..Snapshot::default()
        };
        assert!(is_node_syncing(&snapshot));
        assert_eq!(node_sync_lag(&snapshot), Some(SYNC_LAG_BLOCKS + 1));

        // Within the allowed lag (including caught up or ahead): stop showing it.
        snapshot.public_height = Some(100 + SYNC_LAG_BLOCKS);
        assert!(!is_node_syncing(&snapshot));
        snapshot.public_height = Some(50);
        assert!(!is_node_syncing(&snapshot));

        // Without a public reference height, do not show a permanent spinner.
        snapshot.public_height = None;
        assert!(!is_node_syncing(&snapshot));
    }
}
