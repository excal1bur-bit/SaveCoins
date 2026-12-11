use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::Result;
use clap::{Args as ClapArgs, Parser, Subcommand};
use savecoins::core::chain::difficulty_bits;
use savecoins::miner;
use savecoins::node::rpc::{DEFAULT_RPC, call, resolve_rpc_token};
use savecoins::wallet::format_amount;
use serde_json::Value;

#[derive(Parser, Debug)]
#[command(
    name = "svc-miner",
    about = "SaveCoins CPU miner (node supplies the template)"
)]
struct Cli {
    /// Node data directory holding rpc-token
    #[arg(long, default_value = "data", global = true)]
    data_dir: PathBuf,
    /// RPC bearer token (default: read <data-dir>/rpc-token)
    #[arg(long, global = true)]
    rpc_token: Option<String>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Mine blocks into a wallet address
    Mine(MineArgs),
    /// Show node tip
    Tip {
        #[arg(long, default_value = DEFAULT_RPC)]
        node: String,
    },
}

#[derive(ClapArgs, Debug)]
struct MineArgs {
    /// Payout address (svc1…)
    #[arg(long)]
    address: String,
    #[arg(long, default_value = DEFAULT_RPC)]
    node: String,
    /// Stop after N blocks
    #[arg(long)]
    blocks: Option<u64>,
    /// Stop after N seconds
    #[arg(long)]
    duration: Option<u64>,
    /// Run until Ctrl-C
    #[arg(long = "loop")]
    loop_forever: bool,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "savecoins=info".into()),
        )
        .init();
    let cli = Cli::parse();
    let token = resolve_rpc_token(&cli.data_dir, cli.rpc_token.as_deref())?;
    match cli.command {
        Command::Tip { node } => {
            let tip: Value = call(&node, &token, "GET", "/api/tip", None)?;
            println!("{}", serde_json::to_string_pretty(&tip)?);
        }
        Command::Mine(args) => {
            if args.blocks.is_none() && args.duration.is_none() && !args.loop_forever {
                anyhow::bail!("choose --blocks, --duration or --loop");
            }
            let stop = Arc::new(AtomicBool::new(false));
            let signal = stop.clone();
            tokio::spawn(async move {
                let _ = tokio::signal::ctrl_c().await;
                signal.store(true, Ordering::Relaxed);
            });
            let mut mined_total = 0u64;
            loop {
                let base = mined_total;
                let result = miner::run(
                    &args.node,
                    &token,
                    &args.address,
                    args.blocks,
                    args.duration,
                    stop.clone(),
                    |outcome, mined| {
                        println!(
                            "block {} hash={} bits={} hashes={} in {:.2}s (reward {} SVC, total mined {})",
                            outcome.block.index,
                            outcome.block.hash_hex(),
                            difficulty_bits(&outcome.block.target),
                            outcome.hashes,
                            outcome.elapsed.as_secs_f64(),
                            format_amount(outcome.block.transactions[0].amount),
                            base + mined
                        );
                    },
                );
                match result {
                    Ok(mined) => {
                        mined_total += mined;
                        if !args.loop_forever || stop.load(Ordering::Relaxed) {
                            println!("mined {mined_total} block(s)");
                            break;
                        }
                    }
                    Err(error) if !args.loop_forever || stop.load(Ordering::Relaxed) => {
                        return Err(error);
                    }
                    Err(error) => {
                        let text = error.to_string();
                        if text.contains("does not extend the tip")
                            || text.contains("stale")
                            || text.contains("orphan")
                        {
                            println!("tip advanced while mining, retrying: {error}");
                            tokio::time::sleep(Duration::from_secs(1)).await;
                        } else {
                            println!("mining error, retrying: {error}");
                            tokio::time::sleep(Duration::from_secs(5)).await;
                        }
                    }
                }
            }
        }
    }
    Ok(())
}
