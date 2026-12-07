use anyhow::Result;
use clap::{Parser, Subcommand};
use savecoins::node::rpc::{DEFAULT_RPC, call, resolve_rpc_token};
use savecoins::node::service::{self, DEFAULT_CLEARNET_PORT, NodeConfig};
use std::path::PathBuf;

#[derive(Parser, Debug)]
#[command(name = "svc-node", about = "SaveCoins node with an Arti onion service")]
struct Args {
    #[command(subcommand)]
    command: Option<Command>,

    /// Node data directory (chain, peers, wallet keys, Arti state)
    #[arg(long, default_value = "data", global = true)]
    data_dir: PathBuf,
    /// Local JSON RPC address
    #[arg(long, default_value = DEFAULT_RPC)]
    rpc: String,
    /// RPC bearer token (default: read/create <data-dir>/rpc-token)
    #[arg(long, global = true)]
    rpc_token: Option<String>,
    /// Virtual onion-service port exposed to peers
    #[arg(long, default_value_t = 80)]
    onion_port: u16,
    /// Clearnet endpoint advertised to peers; defaults to the detected local IP
    #[arg(long)]
    clearnet: Option<String>,
    /// Bind address when different from --clearnet; its port is advertised by default
    #[arg(long)]
    clearnet_bind: Option<String>,
    /// Port for the automatic public clearnet listener
    #[arg(long, default_value_t = DEFAULT_CLEARNET_PORT)]
    clearnet_port: u16,
    /// Disable the automatic public clearnet listener (onion only)
    #[arg(long)]
    no_clearnet: bool,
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
    /// Disable Tor (RPC/mining only; useful for local tests)
    #[arg(long)]
    no_tor: bool,
    /// Expose payment-wallet reads and signed transaction submission without
    /// the RPC token. Put this behind a TLS reverse proxy. Node-control
    /// endpoints (peers, block submission, templates) still require the token.
    #[arg(long)]
    public_api: bool,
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
    let token = resolve_rpc_token(&args.data_dir, args.rpc_token.as_deref())?;
    if let Some(Command::Status { rpc }) = args.command {
        let status = call(&rpc, &token, "GET", "/api/status", None)?;
        println!("{}", serde_json::to_string_pretty(&status)?);
        return Ok(());
    }

    let config = NodeConfig {
        data_dir: args.data_dir,
        rpc: args.rpc,
        onion_port: args.onion_port,
        rpc_token: Some(token),
        clearnet: args.clearnet,
        clearnet_bind: args.clearnet_bind,
        clearnet_port: args.clearnet_port,
        no_clearnet: args.no_clearnet,
        nickname: args.nickname,
        bootstrap: args.bootstrap,
        no_default_seeds: args.no_default_seeds,
        max_peers: args.max_peers,
        miner_address: args.miner,
        no_tor: args.no_tor,
        public_api: args.public_api,
    };
    service::run(config).await
}
