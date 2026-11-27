use anyhow::{Result, bail};
use clap::{Parser, Subcommand};
use savecoins::core::tx::is_valid_address;
use savecoins::node::rpc::{DEFAULT_RPC, call};
use savecoins::node::service::{self, NodeConfig};
use std::path::PathBuf;

#[derive(Parser, Debug)]
#[command(name = "svc-node", about = "SaveCoins node with an Arti onion service")]
struct Args {
    #[command(subcommand)]
    command: Option<Command>,

    /// Node data directory (chain, peers, wallet keys, Arti state)
    #[arg(long, default_value = "data")]
    data_dir: PathBuf,
    /// Local JSON RPC address
    #[arg(long, default_value = DEFAULT_RPC)]
    rpc: String,
    /// Virtual onion-service port exposed to peers
    #[arg(long, default_value_t = 80)]
    onion_port: u16,
    /// Clearnet endpoint advertised to peers, e.g. 203.0.113.7:9401
    #[arg(long)]
    clearnet: Option<String>,
    /// Bind address when different from --clearnet, e.g. 0.0.0.0:9401
    #[arg(long)]
    clearnet_bind: Option<String>,
    /// Onion service nickname (identity is derived from the data directory)
    #[arg(long, default_value = "savecoins")]
    nickname: String,
    /// Bootstrap peer as onion:port or host:port (repeatable)
    #[arg(long)]
    bootstrap: Vec<String>,
    /// Skip the bundled editable first-contact roster
    #[arg(long, alias = "no-default-seed")]
    no_default_seeds: bool,
    #[arg(long, default_value_t = 24)]
    max_peers: usize,
    /// Address that receives coinbase rewards; published in the signed peer record
    #[arg(long)]
    miner: Option<String>,
    /// Mine the first N blocks on first start (0 disables; never rewrites existing blocks)
    #[arg(long, default_value_t = 0)]
    premine: u64,
    /// Premine recipient as ADDRESS:PARTS (repeatable; parts are block weights)
    #[arg(long, value_name = "ADDRESS:PARTS")]
    premine_share: Vec<String>,
    /// Disable Tor (RPC/mining only; useful for local tests)
    #[arg(long)]
    no_tor: bool,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Show node status from a running node
    Status {
        #[arg(long, default_value = DEFAULT_RPC)]
        rpc: String,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "savecoins=info".into()),
        )
        .init();

    let args = Args::parse();
    if let Some(Command::Status { rpc }) = args.command {
        let status = call(&rpc, "GET", "/api/status", None)?;
        println!("{}", serde_json::to_string_pretty(&status)?);
        return Ok(());
    }

    let mut premine_shares = Vec::new();
    for share in &args.premine_share {
        let Some((address, parts)) = share.rsplit_once(':') else {
            bail!("premine share must be ADDRESS:PARTS, got '{share}'");
        };
        let parts = parts.parse::<u64>()?;
        if parts == 0 {
            bail!("premine share parts must be positive, got '{share}'");
        }
        if !is_valid_address(address) {
            bail!("invalid premine address '{address}'");
        }
        premine_shares.push((address.to_string(), parts));
    }

    let config = NodeConfig {
        data_dir: args.data_dir,
        rpc: args.rpc,
        onion_port: args.onion_port,
        clearnet: args.clearnet,
        clearnet_bind: args.clearnet_bind,
        nickname: args.nickname,
        bootstrap: args.bootstrap,
        no_default_seeds: args.no_default_seeds,
        max_peers: args.max_peers,
        miner_address: args.miner,
        premine_blocks: args.premine,
        premine_shares,
        no_tor: args.no_tor,
    };
    service::run(config).await
}
