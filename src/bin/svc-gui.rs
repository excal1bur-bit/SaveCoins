//! Native desktop GUI for SaveCoins (egui/eframe on X11 or Wayland).
//!
//! The GUI talks to a local `svc-node` over its JSON RPC. Wallet keys never
//! leave this process: transactions are signed here and submitted as signed
//! JSON. Mining can be started and stopped without leaving the window.

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use clap::Parser;
use eframe::egui;
use savecoins::core::tx::{genesis_address, is_valid_address, minimum_fee};
use savecoins::miner;
use savecoins::node::rpc::{DEFAULT_RPC, call};
use savecoins::wallet::{Wallet, format_amount, parse_amount};
use serde_json::{Value, json};

const TABS: [&str; 5] = ["Overview", "Network", "Wallets", "Miner", "Chain"];
const AUTO_PREMINE: u64 = 36;

#[derive(Parser, Debug)]
#[command(
    name = "svc-gui",
    about = "SaveCoins native GUI (auto-starts a local node)"
)]
struct GuiArgs {
    /// RPC address of the node to connect to
    #[arg(long = "rpc", alias = "node", default_value = DEFAULT_RPC)]
    node: String,
    /// Data directory used when the GUI has to start its own node
    #[arg(long, default_value = "data/node-gui")]
    data_dir: PathBuf,
    /// Clearnet endpoint advertised by an auto-started node
    #[arg(long)]
    clearnet: Option<String>,
    /// Clearnet bind address when different from --clearnet
    #[arg(long)]
    clearnet_bind: Option<String>,
    /// Wallet directory (defaults to ~/home when it exists)
    #[arg(long)]
    wallet_dir: Option<PathBuf>,
    /// Path to svc-node (defaults to the binary next to svc-gui)
    #[arg(long)]
    node_bin: Option<PathBuf>,
    /// Do not start a node automatically when RPC is unreachable
    #[arg(long)]
    no_auto_node: bool,
    /// Do not mine blocks in the background
    #[arg(long)]
    no_auto_mine: bool,
    /// Minimum seconds between automatic blocks while the mempool is empty
    #[arg(long, default_value_t = 30)]
    mine_interval: u64,
}

#[derive(Clone, Default)]
struct Snapshot {
    status: Option<Value>,
    identity: Option<Value>,
    peers: Option<Value>,
    dht: Option<Value>,
    seeds: Option<Value>,
    blocks: Option<Value>,
    mempool: Option<Value>,
    accounts: Option<Value>,
    activity: Option<Value>,
    error: Option<String>,
}

struct App {
    rpc: String,
    wallet_dir: PathBuf,
    data_dir: PathBuf,
    node_bin: PathBuf,
    clearnet: Option<String>,
    clearnet_bind: Option<String>,
    node_child: Option<Child>,
    node_pid: Option<u32>,
    auto_node: bool,
    next_start: Instant,
    snapshot: Arc<Mutex<Snapshot>>,
    fetching: Arc<AtomicBool>,
    /// Automatic background mining is enabled.
    mining: Arc<AtomicBool>,
    /// Inverted stop flag passed to `miner::run` (true means stop now).
    stop_mining: Arc<AtomicBool>,
    /// One-shot request to mine immediately (e.g. after a transfer).
    mine_now: Arc<AtomicBool>,
    /// A bounded manual batch is running (auto-mining is paused meanwhile).
    manual_mining: Arc<AtomicBool>,
    mine_interval: Duration,
    notice: Arc<Mutex<String>>,
    next_poll: Instant,
    tab: usize,
    new_name: String,
    new_password: String,
    wallets: Vec<String>,
    selected: Option<String>,
    password: String,
    recipient: Option<String>,
    to: String,
    amount: String,
    fee: String,
    peer_input: String,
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

/// Plain wallets ordered for initial distribution. `bitcoin` is the primary
/// allocation, `newcoin` the secondary; older `miner`/`bob` wallets are
/// fallbacks. Encrypted wallets are skipped because they cannot be unlocked
/// silently at startup.
fn initial_wallets(wallet_dir: &Path) -> Vec<(String, String)> {
    fn rank(name: &str) -> u8 {
        match name {
            "bitcoin" => 0,
            "newcoin" => 1,
            "miner" => 2,
            "bob" => 3,
            _ => 4,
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

/// Reward address advertised by an auto-started node: the primary initial
/// wallet, falling back to any usable wallet.
fn miner_address(wallet_dir: &Path) -> Option<String> {
    initial_wallets(wallet_dir)
        .into_iter()
        .next()
        .map(|(_, address)| address)
}

/// Default initial distribution: primary wallet gets two parts, secondary one
/// part. A single wallet receives the whole premine.
fn premine_shares(wallet_dir: &Path) -> Vec<(String, u64)> {
    match initial_wallets(wallet_dir).as_slice() {
        [] => Vec::new(),
        [only] => vec![(only.1.clone(), 1)],
        [primary, secondary, ..] => {
            vec![(primary.1.clone(), 2), (secondary.1.clone(), 1)]
        }
    }
}

/// If RPC is already up, connect to it. Otherwise launch `svc-node` locally and
/// wait until its RPC accepts connections. This makes the GUI self-contained.
fn ensure_node(
    rpc: &str,
    data_dir: &PathBuf,
    node_bin: &PathBuf,
    wallet_dir: &Path,
    clearnet: Option<&str>,
    clearnet_bind: Option<&str>,
) -> Result<Option<Child>> {
    if call(rpc, "GET", "/api/status", None).is_ok() {
        return Ok(None);
    }
    fs::create_dir_all(data_dir).with_context(|| format!("creating {}", data_dir.display()))?;
    let log_path = data_dir.join("gui-node.log");
    let log =
        File::create(&log_path).with_context(|| format!("creating {}", log_path.display()))?;
    let mut command = Command::new(node_bin);
    command
        .arg("--data-dir")
        .arg(data_dir)
        .arg("--rpc")
        .arg(rpc);
    if let Some(endpoint) = clearnet {
        command.arg("--clearnet").arg(endpoint);
    }
    if let Some(bind) = clearnet_bind {
        command.arg("--clearnet-bind").arg(bind);
    }
    let shares = premine_shares(wallet_dir);
    if let Some((primary, _)) = shares.first() {
        command
            .arg("--miner")
            .arg(primary)
            .arg("--premine")
            .arg(AUTO_PREMINE.to_string());
        for (address, parts) in &shares {
            command
                .arg("--premine-share")
                .arg(format!("{address}:{parts}"));
        }
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::from(log.try_clone()?))
        .stderr(Stdio::from(log));
    let mut child = command.spawn().with_context(|| {
        format!(
            "starting {} (see {})",
            node_bin.display(),
            log_path.display()
        )
    })?;

    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        if call(rpc, "GET", "/api/status", None).is_ok() {
            return Ok(Some(child));
        }
        if let Some(status) = child.try_wait()? {
            bail!("node exited with {status}; see {}", log_path.display());
        }
        thread::sleep(Duration::from_millis(250));
    }
    bail!(
        "node did not open RPC at {rpc} within 30s; see {}",
        log_path.display()
    );
}

impl App {
    fn new(args: GuiArgs, node_child: Option<Child>) -> Self {
        let auto_node = !args.no_auto_node;
        let rpc = args.node;
        let clearnet = args.clearnet.clone();
        let clearnet_bind = args.clearnet_bind.clone();
        let wallet_dir = args.wallet_dir.unwrap_or_else(default_wallet_dir);
        let wallets = Wallet::list(&wallet_dir).unwrap_or_default();
        let pid = node_child.as_ref().map(|child| child.id());
        Self {
            rpc: rpc.clone(),
            wallet_dir: wallet_dir.clone(),
            data_dir: args.data_dir,
            node_bin: args.node_bin.unwrap_or_else(|| {
                local_node_binary(None).unwrap_or_else(|_| PathBuf::from("svc-node"))
            }),
            clearnet,
            clearnet_bind,
            node_child,
            node_pid: pid,
            auto_node,
            next_start: Instant::now() + Duration::from_secs(10),
            snapshot: Arc::new(Mutex::new(Snapshot::default())),
            fetching: Arc::new(AtomicBool::new(false)),
            mining: Arc::new(AtomicBool::new(!args.no_auto_mine)),
            stop_mining: Arc::new(AtomicBool::new(args.no_auto_mine)),
            mine_now: Arc::new(AtomicBool::new(false)),
            manual_mining: Arc::new(AtomicBool::new(false)),
            mine_interval: Duration::from_secs(args.mine_interval.max(1)),
            notice: Arc::new(Mutex::new(match pid {
                Some(pid) => format!("Started local node (pid {pid}); connected to {rpc}"),
                None => format!("Connected to running node at {rpc}"),
            })),
            next_poll: Instant::now(),
            tab: 0,
            new_name: String::new(),
            new_password: String::new(),
            wallets,
            selected: None,
            password: String::new(),
            recipient: None,
            to: String::new(),
            amount: String::new(),
            fee: String::new(),
            peer_input: String::new(),
        }
    }

    fn notify(&mut self, message: impl Into<String>) {
        *self.notice.lock().unwrap() = message.into();
    }

    /// Reward address reported by the connected node; local wallet fallback.
    fn reward_address(&self) -> String {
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
        from_node
            .or_else(|| miner_address(&self.wallet_dir))
            .unwrap_or_else(genesis_address)
    }

    fn start_node(&mut self) {
        if self.node_child.is_some() {
            self.notify("A local node is already running");
            return;
        }
        self.next_start = Instant::now() + Duration::from_secs(15);
        match ensure_node(
            &self.rpc,
            &self.data_dir,
            &self.node_bin,
            &self.wallet_dir,
            self.clearnet.as_deref(),
            self.clearnet_bind.as_deref(),
        ) {
            Ok(child) => {
                self.node_pid = child.as_ref().map(|child| child.id());
                self.node_child = child;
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
    }

    fn poll(&mut self) {
        if Instant::now() < self.next_poll || self.fetching.swap(true, Ordering::Relaxed) {
            return;
        }
        self.next_poll = Instant::now() + Duration::from_secs(2);
        let rpc = self.rpc.clone();
        let snapshot = self.snapshot.clone();
        let fetching = self.fetching.clone();
        let wallets = wallet_addresses(&self.wallet_dir);
        thread::spawn(move || {
            let mut next = Snapshot::default();
            fetch_field(&rpc, "/api/status", &mut next, |s, v| s.status = Some(v));
            fetch_field(&rpc, "/api/identity", &mut next, |s, v| {
                s.identity = Some(v)
            });
            fetch_field(&rpc, "/api/peers", &mut next, |s, v| s.peers = Some(v));
            fetch_field(&rpc, "/api/dht", &mut next, |s, v| s.dht = Some(v));
            fetch_field(&rpc, "/api/seeds", &mut next, |s, v| s.seeds = Some(v));
            fetch_field(&rpc, "/api/blocks", &mut next, |s, v| s.blocks = Some(v));
            fetch_field(&rpc, "/api/mempool", &mut next, |s, v| s.mempool = Some(v));

            // Wallet state comes from the node's replayed chain, so balances,
            // nonces and history stay in sync with what every peer sees.
            let mut accounts = Vec::new();
            let mut addresses = Vec::new();
            for (name, address, plain) in wallets {
                let mut account = json!({ "name": name, "address": address, "plain": plain });
                if let Some(value) = fetch_value(&rpc, &format!("/api/balance?address={address}")) {
                    account["balance"] = value.get("balance").cloned().unwrap_or(json!(0));
                    account["nonce"] = value.get("nonce").cloned().unwrap_or(json!(0));
                }
                accounts.push(account);
                addresses.push(address);
            }
            next.accounts = Some(json!(accounts));
            if !addresses.is_empty() {
                let path = format!("/api/activity?address={}", addresses.join(","));
                if let Some(value) = fetch_value(&rpc, &path) {
                    next.activity = Some(value);
                }
            }

            *snapshot.lock().unwrap() = next;
            fetching.store(false, Ordering::Relaxed);
        });
    }

    fn add_peer(&mut self) {
        let endpoint = self.peer_input.trim();
        if endpoint.is_empty() {
            return;
        }
        let body = json!({ "endpoint": endpoint }).to_string();
        match call(&self.rpc, "POST", "/api/peers", Some(&body)) {
            Ok(_) => {
                self.notify(format!("Added {endpoint} as a first-contact seed"));
                self.peer_input.clear();
            }
            Err(error) => self.notify(format!("Could not add peer: {error}")),
        }
        self.next_poll = Instant::now();
    }

    fn create_wallet(&mut self) {
        let name = self.new_name.trim().to_string();
        let password = self.new_password.clone();
        let password = (!password.is_empty()).then_some(password.as_str());
        match Wallet::create(&self.wallet_dir, &name, password) {
            Ok(wallet) => {
                self.notify(format!("Created wallet {name}: {}", wallet.address()));
                self.selected = Some(name);
                self.new_name.clear();
                self.new_password.clear();
            }
            Err(error) => self.notify(format!("Could not create wallet: {error}")),
        }
        self.refresh_wallets();
    }

    fn balance(&self, address: &str) -> Result<(u64, u64, u64), String> {
        let path = format!("/api/balance?address={address}");
        let value = call(&self.rpc, "GET", &path, None).map_err(|e| e.to_string())?;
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

    fn send(&mut self) {
        let Some(name) = self.selected.clone() else {
            self.notify("Create or select a wallet first");
            return;
        };
        let password = (!self.password.is_empty()).then_some(self.password.as_str());
        let wallet = match Wallet::load(&self.wallet_dir, &name, password) {
            Ok(wallet) => wallet,
            Err(error) => {
                self.notify(format!("Could not unlock {name}: {error}"));
                return;
            }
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
        let fee = if self.fee.trim().is_empty() {
            minimum_fee(amount)
        } else {
            match parse_amount(&self.fee) {
                Ok(fee) => fee,
                Err(error) => {
                    self.notify(format!("Invalid fee: {error}"));
                    return;
                }
            }
        };
        let to = self.to.trim().to_string();
        if !is_valid_address(&to) {
            self.notify("Recipient must be an svc1 address (copy it from the receiver's wallet)");
            return;
        }
        if amount.saturating_add(fee) > balance {
            self.notify(format!(
                "Insufficient balance: need {} SVC including the {} SVC fee",
                format_amount(amount.saturating_add(fee)),
                format_amount(fee)
            ));
            return;
        }
        let tx = match wallet.transfer(&to, amount, pending_nonce, Some(fee)) {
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
        match call(&self.rpc, "POST", "/api/tx", Some(&body)) {
            Ok(value) if value.get("duplicate").and_then(Value::as_bool) == Some(true) => {
                self.notify(format!("Transfer {} was already broadcast", tx.id_hex()));
            }
            Ok(_) => self.notify(format!(
                "Broadcast {} SVC to {} (fee {} SVC → block miner). Pending until mined.",
                format_amount(amount),
                short(&to, 10),
                format_amount(fee)
            )),
            Err(error) => self.notify(format!("Node rejected transfer: {error}")),
        }
        self.amount.clear();
        self.fee.clear();
        self.next_poll = Instant::now();
    }

    fn toggle_mining(&mut self) {
        let enabled = !self.mining.load(Ordering::Relaxed);
        self.mining.store(enabled, Ordering::Relaxed);
        self.stop_mining.store(!enabled, Ordering::Relaxed);
        if enabled {
            self.mine_now.store(true, Ordering::Relaxed);
        }
        self.notify(format!(
            "Automatic mining {}",
            if enabled { "enabled" } else { "paused" }
        ));
    }

    fn request_mining(&mut self) {
        self.mining.store(true, Ordering::Relaxed);
        self.stop_mining.store(false, Ordering::Relaxed);
        self.mine_now.store(true, Ordering::Relaxed);
        self.notify("Mining a block now; pending transfers will be confirmed");
    }

    /// Mine a bounded batch from the Miner tab. Auto-mining is paused while the
    /// batch runs and restored afterwards, so only one miner submits at a time.
    fn mine_blocks(&mut self, count: u64) {
        if self.manual_mining.load(Ordering::Relaxed) {
            self.notify("A manual mining batch is already running");
            return;
        }
        let was_enabled = self.mining.swap(false, Ordering::Relaxed);
        self.stop_mining.store(true, Ordering::Relaxed);
        self.manual_mining.store(true, Ordering::Relaxed);

        let rpc = self.rpc.clone();
        let address = self.reward_address();
        let notice = self.notice.clone();
        let manual = self.manual_mining.clone();
        let mining = self.mining.clone();
        let stop_mining = self.stop_mining.clone();
        let mine_now = self.mine_now.clone();
        *notice.lock().unwrap() = format!("Mining {count} block(s) to {address}…");

        thread::spawn(move || {
            let stop = Arc::new(AtomicBool::new(false));
            let result = miner::run(&rpc, &address, Some(count), None, stop, |outcome, mined| {
                let fees: u64 = outcome
                    .block
                    .transactions
                    .iter()
                    .skip(1)
                    .map(|tx| tx.fee)
                    .sum();
                *notice.lock().unwrap() = format!(
                    "Mined {mined}/{count}: block #{} ({:.0} hashes, {} tx fees)",
                    outcome.block.index,
                    outcome.hashes as f64,
                    format_amount(fees)
                );
            });
            match result {
                Ok(mined) => {
                    *notice.lock().unwrap() =
                        format!("Manual batch finished: mined {mined} of {count} block(s)");
                }
                Err(error) => {
                    *notice.lock().unwrap() = format!("Manual mining failed: {error}");
                }
            }
            if was_enabled {
                mining.store(true, Ordering::Relaxed);
                stop_mining.store(false, Ordering::Relaxed);
            }
            mine_now.store(false, Ordering::Relaxed);
            manual.store(false, Ordering::Relaxed);
        });
        self.next_poll = Instant::now();
    }

    /// One background miner per GUI. It confirms pending transfers immediately
    /// and otherwise mines a block at most once per `mine_interval`, so every
    /// GUI participates without turning the testnet into a CPU burner.
    fn start_auto_miner(&self) {
        let rpc = self.rpc.clone();
        let enabled = self.mining.clone();
        let stop = self.stop_mining.clone();
        let mine_now = self.mine_now.clone();
        let notice = self.notice.clone();
        let address = miner_address(&self.wallet_dir).unwrap_or_else(genesis_address);
        let interval = self.mine_interval;
        thread::spawn(move || {
            eprintln!(
                "auto-miner started for {address} (interval {}s, enabled {})",
                interval.as_secs(),
                enabled.load(Ordering::Relaxed)
            );
            let mut last_attempt = Instant::now();
            loop {
                if !enabled.load(Ordering::Relaxed) {
                    thread::sleep(Duration::from_secs(1));
                    continue;
                }
                let pending = fetch_value(&rpc, "/api/status")
                    .and_then(|status| status.get("mempool").and_then(Value::as_u64))
                    .unwrap_or(0)
                    > 0;
                let immediate = mine_now.swap(false, Ordering::Relaxed);
                if !pending && !immediate && last_attempt.elapsed() < interval {
                    thread::sleep(Duration::from_secs(1));
                    continue;
                }
                let result =
                    miner::run(&rpc, &address, Some(1), None, stop.clone(), |outcome, _| {
                        let fees: u64 = outcome
                            .block
                            .transactions
                            .iter()
                            .skip(1)
                            .map(|tx| tx.fee)
                            .sum();
                        *notice.lock().unwrap() = format!(
                            "Auto-mined block {} with {} tx fees {} SVC paid to this miner",
                            outcome.block.index,
                            outcome.block.transactions.len() - 1,
                            format_amount(fees)
                        );
                    });
                last_attempt = Instant::now();
                if let Err(error) = result {
                    eprintln!("auto-mining attempt failed: {error:#}");
                    *notice.lock().unwrap() = format!("Auto-mining will retry: {error}");
                    thread::sleep(Duration::from_secs(2));
                }
            }
        });
    }
}

fn fetch_value(rpc: &str, path: &str) -> Option<Value> {
    call(rpc, "GET", path, None).ok()
}

fn fetch_field<F>(rpc: &str, path: &str, next: &mut Snapshot, field: F)
where
    F: FnOnce(&mut Snapshot, Value),
{
    match call(rpc, "GET", path, None) {
        Ok(value) => field(next, value),
        Err(error) => next.error = Some(error.to_string()),
    }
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

fn short(value: &str, length: usize) -> String {
    if value.len() > length * 2 {
        format!("{}…{}", &value[..length], &value[value.len() - length..])
    } else {
        value.to_string()
    }
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll();
        if self.auto_node
            && self.snapshot.lock().unwrap().error.is_some()
            && self.node_child.is_none()
            && Instant::now() >= self.next_start
        {
            self.start_node();
        }
        ctx.request_repaint_after(Duration::from_millis(500));
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        egui::Frame::central_panel(ui.style()).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.heading("SaveCoins");
                ui.label("svc-tor-v1 · onion + clearnet testnet");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    for (index, tab) in TABS.iter().enumerate() {
                        if ui.selectable_label(self.tab == index, *tab).clicked() {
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
                ui.colored_label(egui::Color32::from_rgb(120, 220, 150), notice);
            }

            let snapshot = self.snapshot.lock().unwrap().clone();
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
            ui.label("Connecting to node…");
            if ui.button("Start local node").clicked() {
                self.start_node();
            }
            return;
        };
        ui.heading("Chain");
        ui.horizontal_wrapped(|ui| {
            for (label, value) in [
                ("height", number(status, "height")),
                ("tip", short(field(status, "tip"), 8)),
                ("difficulty bits", number(status, "bits")),
                ("pieces", number(status, "pieces")),
                ("peers", number(status, "peers")),
                ("DHT records", number(status, "dht")),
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
        ui.heading("Your identity");
        if let Some(pid) = self.node_pid {
            ui.label(format!("Local node running as pid {pid}"));
        }
        if let Some(identity) = &snapshot.identity {
            let endpoint = field(identity, "endpoint");
            ui.horizontal(|ui| {
                ui.monospace(endpoint);
                if ui.button("Copy").clicked() {
                    ui.ctx().copy_text(endpoint.to_string());
                }
            });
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
            ui.label("Share this endpoint out of band; peers exchange the rest automatically.");
        } else {
            ui.label("Identity unavailable");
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
            "Enter an onion:80 or clearnet host:port endpoint. One invitation is enough; gossip and the DHT replace it afterwards.",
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
        ui.separator();

        ui.heading(format!(
            "Distributed peer directory ({})",
            array(&snapshot.dht).len()
        ));
        ui.label(
            "Signed records are stored by the nodes closest to each endpoint key (XOR distance).",
        );
        egui::Grid::new("dht-grid").striped(true).show(ui, |ui| {
            ui.strong("endpoint");
            ui.strong("identity key");
            ui.strong("signed");
            ui.end_row();
            for record in array(&snapshot.dht) {
                ui.monospace(field(record, "endpoint"));
                ui.monospace(short(field(record, "public_key"), 10));
                ui.label(if field(record, "signature").is_empty() {
                    "no"
                } else {
                    "yes"
                });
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
                egui::TextEdit::singleline(&mut self.new_password),
            );
        });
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
                ui.end_row();
                for account in array(&snapshot.accounts) {
                    let name = field(account, "name");
                    if ui
                        .selectable_label(self.selected.as_deref() == Some(name), name)
                        .clicked()
                    {
                        self.selected = Some(name.to_string());
                    }
                    ui.monospace(short(field(account, "address"), 8));
                    if let Some(balance) = account.get("balance").and_then(Value::as_u64) {
                        ui.monospace(format_amount(balance));
                    } else {
                        ui.small("syncing…");
                    }
                    ui.monospace(number(account, "nonce"));
                    ui.end_row();
                }
            });
        let Some(selected) = self.selected.clone() else {
            return;
        };
        let account = array(&snapshot.accounts)
            .iter()
            .find(|account| field(account, "name") == selected);
        let password = (!self.password.is_empty()).then_some(self.password.as_str());
        let wallet = match Wallet::load(&self.wallet_dir, &selected, password) {
            Ok(wallet) => wallet,
            Err(error) => {
                ui.colored_label(egui::Color32::YELLOW, format!("Unlock needed: {error}"));
                ui.horizontal(|ui| {
                    ui.label("password");
                    ui.text_edit_singleline(&mut self.password);
                });
                return;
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
        if account.is_none() {
            ui.label("Syncing wallet with node…");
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
        let recipients: Vec<(String, String)> = wallet_addresses(&self.wallet_dir)
            .into_iter()
            .filter(|(name, _, _)| name != &selected)
            .map(|(name, address, _)| (name, address))
            .collect();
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
            ui.label("amount");
            ui.text_edit_singleline(&mut self.amount);
            ui.label("fee override (blank = auto)");
            ui.text_edit_singleline(&mut self.fee);
        });
        let estimated_fee = parse_amount(&self.amount).map(minimum_fee).unwrap_or(0);
        ui.small(format!(
            "Automatic fee: {} SVC (0.1 %, rounded up) → miner that confirms the transfer",
            format_amount(estimated_fee)
        ));
        ui.horizontal(|ui| {
            if ui.button("Sign and broadcast").clicked() {
                self.send();
            }
            if ui.button("Mine pending now").clicked() {
                self.request_mining();
            }
        });
        ui.separator();
        ui.small("Mining controls, reward address and batch mining are in the Miner tab.");
    }

    fn miner_tab(&mut self, ui: &mut egui::Ui, snapshot: &Snapshot) {
        ui.heading("Miner");
        let address = self.reward_address();
        ui.horizontal(|ui| {
            ui.label("reward address");
            ui.monospace(short(&address, 18));
            if ui.button("Copy").clicked() {
                ui.ctx().copy_text(address.clone());
            }
        });
        ui.small("Block rewards and all included transaction fees are paid to this wallet.");

        ui.separator();
        let enabled = self.mining.load(Ordering::Relaxed);
        let manual = self.manual_mining.load(Ordering::Relaxed);
        ui.horizontal(|ui| {
            ui.label(if manual {
                "Manual batch running (auto-mining paused)"
            } else if enabled {
                "Auto-mining enabled"
            } else {
                "Auto-mining paused"
            });
            if !manual
                && ui
                    .button(if enabled {
                        "Pause auto-mining"
                    } else {
                        "Resume auto-mining"
                    })
                    .clicked()
            {
                self.toggle_mining();
            }
        });
        ui.horizontal(|ui| {
            if !manual && ui.button("Mine 1 block").clicked() {
                self.mine_blocks(1);
            }
            if !manual && ui.button("Mine 36 blocks").clicked() {
                self.mine_blocks(36);
            }
            if manual {
                ui.label("Please wait for the current batch…");
            }
        });
        ui.label(format!(
            "Idle auto-mining waits at least {}s between blocks; pending transfers mine immediately.",
            self.mine_interval.as_secs()
        ));

        ui.separator();
        if let Some(status) = &snapshot.status {
            ui.horizontal_wrapped(|ui| {
                for (label, value) in [
                    ("height", number(status, "height")),
                    ("tip", short(field(status, "tip"), 10)),
                    ("bits", number(status, "bits")),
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
    let wallet_dir = args.wallet_dir.clone().unwrap_or_else(default_wallet_dir);
    let child = if args.no_auto_node {
        None
    } else {
        match ensure_node(
            &args.node,
            &args.data_dir,
            &node_bin,
            &wallet_dir,
            args.clearnet.as_deref(),
            args.clearnet_bind.as_deref(),
        ) {
            Ok(child) => child,
            Err(error) => {
                eprintln!("GUI could not auto-start svc-node: {error:#}");
                None
            }
        }
    };
    args.node_bin = Some(node_bin);
    let app = App::new(args, child);
    app.start_auto_miner();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("SaveCoins")
            .with_inner_size([1100.0, 780.0]),
        ..Default::default()
    };
    eframe::run_native("SaveCoins", options, Box::new(move |_| Ok(Box::new(app))))
}
