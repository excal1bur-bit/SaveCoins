use std::fs;
use std::path::PathBuf;

use anyhow::{Result, anyhow};
use clap::{Parser, Subcommand};
use savecoins::core::tx::Transaction;
use savecoins::net::protocol::now;
use savecoins::node::rpc::{DEFAULT_RPC, call, resolve_rpc_token};
use savecoins::wallet::{Wallet, format_amount, import_file, parse_amount};
use serde_json::Value;

#[derive(Parser, Debug)]
#[command(
    name = "svc-wallet",
    about = "SaveCoins wallet (P-521 keys). --node accepts comma-separated RPC endpoints for failover."
)]
struct Args {
    /// Wallet directory
    #[arg(long, default_value = "data/wallet")]
    wallet_dir: PathBuf,
    /// Node data directory holding rpc-token
    #[arg(long, default_value = "data", global = true)]
    rpc_data_dir: PathBuf,
    /// RPC bearer token (default: read <rpc-data-dir>/rpc-token)
    #[arg(long, global = true)]
    rpc_token: Option<String>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    New {
        #[arg(long)]
        name: String,
        #[arg(long)]
        password: Option<String>,
    },
    List,
    Show {
        #[arg(long)]
        name: String,
        #[arg(long)]
        password: Option<String>,
        #[arg(long)]
        private: bool,
    },
    Address {
        #[arg(long)]
        name: String,
        #[arg(long)]
        password: Option<String>,
    },
    Balance {
        #[arg(long)]
        name: String,
        #[arg(long)]
        password: Option<String>,
        #[arg(long, default_value = DEFAULT_RPC)]
        node: String,
    },
    /// Build (and optionally broadcast) a signed transfer
    Transfer {
        #[arg(long)]
        from: String,
        #[arg(long)]
        password: Option<String>,
        #[arg(long)]
        to: String,
        /// Amount in SVC, e.g. 1.5
        #[arg(long)]
        amount: String,
        #[arg(long, default_value = DEFAULT_RPC)]
        node: String,
        #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
        broadcast: bool,
        #[arg(long)]
        file: Option<PathBuf>,
    },
    Broadcast {
        #[arg(long)]
        file: PathBuf,
        #[arg(long, default_value = DEFAULT_RPC)]
        node: String,
    },
    Sign {
        #[arg(long)]
        name: String,
        #[arg(long)]
        password: Option<String>,
        #[arg(long)]
        message: String,
    },
    Verify {
        #[arg(long)]
        public: String,
        #[arg(long)]
        message: String,
        #[arg(long)]
        signature: String,
    },
    Encrypt {
        #[arg(long)]
        name: String,
        #[arg(long)]
        password: String,
    },
    Decrypt {
        #[arg(long)]
        name: String,
        #[arg(long)]
        password: String,
    },
    /// Copy a wallet to a backup file (for example on a USB drive).
    Export {
        #[arg(long)]
        name: String,
        #[arg(long)]
        password: Option<String>,
        /// Destination file or directory (defaults to ./<name>.svc-wallet)
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Copy a wallet JSON file into the wallet directory.
    Import {
        #[arg(long)]
        file: PathBuf,
        /// Rename the wallet (defaults to the name stored in the file)
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        password: Option<String>,
        /// Overwrite an existing wallet with the same name
        #[arg(long)]
        force: bool,
    },
}

fn main() -> Result<()> {
    let args = Args::parse();
    let token = resolve_rpc_token(&args.rpc_data_dir, args.rpc_token.as_deref())?;
    let directory = args.wallet_dir.as_path();
    match args.command {
        Command::New { name, password } => {
            let wallet = Wallet::create(directory, &name, password.as_deref())?;
            println!("created '{}'", wallet.name());
            println!("address: {}", wallet.address());
            if password.is_none() {
                println!("WARNING: private key is stored unencrypted");
            }
        }
        Command::List => {
            let names = Wallet::list(directory)?;
            if names.is_empty() {
                println!("no wallets yet");
            } else {
                for name in names {
                    println!("{name}");
                }
            }
        }
        Command::Show {
            name,
            password,
            private,
        } => {
            let wallet = Wallet::load(directory, &name, password.as_deref())?;
            println!("name:    {}", wallet.name());
            println!("address: {}", wallet.address());
            println!("public:  {}", wallet.file.public_key);
            println!("encrypted: {}", wallet.is_encrypted());
            if private {
                println!("private: {}", wallet.secret());
            }
        }
        Command::Address { name, password } => {
            let wallet = Wallet::load(directory, &name, password.as_deref())?;
            println!("{}", wallet.address());
        }
        Command::Balance {
            name,
            password,
            node,
        } => {
            let wallet = Wallet::load(directory, &name, password.as_deref())?;
            let address = urlencode(wallet.address());
            let result: Value = call(
                &node,
                &token,
                "GET",
                &format!("/api/balance?address={address}"),
                None,
            )?;
            println!("address: {}", wallet.address());
            println!(
                "balance: {} SVC",
                format_amount(result["balance"].as_u64().unwrap_or(0))
            );
            println!("nonce:   {}", result["nonce"].as_u64().unwrap_or(0));
            println!(
                "next nonce: {}",
                result["pending_nonce"]
                    .as_u64()
                    .unwrap_or_else(|| { result["nonce"].as_u64().unwrap_or(0) })
            );
        }
        Command::Transfer {
            from,
            password,
            to,
            amount,
            node,
            broadcast,
            file,
        } => {
            let wallet = Wallet::load(directory, &from, password.as_deref())?;
            let amount = parse_amount(&amount)?;
            let address = urlencode(wallet.address());
            let account: Value = call(
                &node,
                &token,
                "GET",
                &format!("/api/balance?address={address}"),
                None,
            )?;
            let nonce = account["pending_nonce"]
                .as_u64()
                .or_else(|| account["nonce"].as_u64())
                .unwrap_or(0);
            let timestamp = now();
            let template = Transaction {
                from: wallet.address().into(),
                to: to.clone(),
                amount,
                fee: 0,
                nonce,
                timestamp,
                public_key: wallet.file.public_key.clone(),
                signature: String::new(),
            };
            let quote: Value = call(
                &node,
                &token,
                "POST",
                "/api/fee",
                Some(&serde_json::to_string(&template)?),
            )?;
            let fee = quote["fee"]
                .as_u64()
                .ok_or_else(|| anyhow!("node returned no fee quote"))?;
            let tx: Transaction = wallet.transfer_at(&to, amount, nonce, timestamp, Some(fee))?;
            let json = serde_json::to_string_pretty(&tx)?;
            if let Some(path) = file {
                fs::write(&path, format!("{json}\n"))?;
                println!("wrote {}", path.display());
            } else {
                println!("{json}");
            }
            if broadcast {
                let response: Value = call(
                    &node,
                    &token,
                    "POST",
                    "/api/tx",
                    Some(&serde_json::to_string(&tx)?),
                )?;
                println!("broadcast: {}", response["id"]);
            }
        }
        Command::Broadcast { file, node } => {
            let contents = fs::read_to_string(&file)?;
            let tx: Transaction = serde_json::from_str(&contents)?;
            let response: Value = call(
                &node,
                &token,
                "POST",
                "/api/tx",
                Some(&serde_json::to_string(&tx)?),
            )?;
            println!("broadcast: {}", response["id"]);
        }
        Command::Sign {
            name,
            password,
            message,
        } => {
            let wallet = Wallet::load(directory, &name, password.as_deref())?;
            println!("{}", wallet.sign_message(&message)?);
        }
        Command::Verify {
            public,
            message,
            signature,
        } => {
            let address = Wallet::verify_message_with_key(&public, &message, &signature)?;
            println!("verified: {address}");
        }
        Command::Encrypt { name, password } => {
            let mut wallet = Wallet::load(directory, &name, None)?;
            wallet.set_password(Some(&password))?;
            println!("wallet '{name}' encrypted");
        }
        Command::Decrypt { name, password } => {
            let mut wallet = Wallet::load(directory, &name, Some(&password))?;
            wallet.set_password(None)?;
            println!("wallet '{name}' decrypted");
        }
        Command::Export {
            name,
            password,
            out,
        } => {
            let wallet = Wallet::load(directory, &name, password.as_deref())?;
            let fallback = PathBuf::from(format!("{name}.svc-wallet"));
            let out = out.unwrap_or(fallback);
            let out = if out.is_dir() {
                out.join(format!("{name}.svc-wallet"))
            } else {
                out
            };
            if let Some(parent) = out.parent()
                && !parent.as_os_str().is_empty()
            {
                fs::create_dir_all(parent)?;
            }
            fs::copy(wallet.path(), &out)?;
            println!("exported '{}' to {}", wallet.name(), out.display());
            println!("address: {}", wallet.address());
            if !wallet.is_encrypted() {
                println!("WARNING: this backup contains an unencrypted private key");
            }
        }
        Command::Import {
            file,
            name,
            password,
            force,
        } => {
            let imported = import_file(
                directory,
                &file,
                name.as_deref(),
                password.as_deref(),
                force,
            )?;
            println!("imported '{}' from {}", imported.name, file.display());
            println!("address: {}", imported.address);
            if imported.secret.is_some() {
                println!("WARNING: this wallet is unencrypted; set a password before use");
            }
        }
    }
    Ok(())
}

fn urlencode(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' => out.push(byte as char),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}
