//! Optional first-contact roster for the peer directory.
//!
//! No seed nodes are hard-coded: that would recreate a central authority.
//! A node needs one out-of-band onion address (QR code, friend, forum, chat)
//! to enter the swarm. After that, the DHT and gossip replace the seed. Users
//! can maintain any number of independent seeds in `seeds.txt`.

use std::fs;
use std::path::Path;

use anyhow::{Result, bail};

use crate::net::protocol::is_valid_onion;

pub const SEEDS_FILE: &str = "seeds.txt";

pub fn example_file() -> &'static str {
    "# One onion endpoint per line. Comments and blank lines are ignored.\n\
     # These are only first-contact hints; discovery after that is decentralized.\n\
     # abcdefghijklmnopqrstuvwxyz234567abcdefghijklmnopqrstuvwxyz234567.onion:80\n"
}

/// Parse `onion:port` without any DNS or HTTP dependency.
pub fn parse_endpoint(endpoint: &str) -> Result<(String, u16)> {
    let (onion, port) = endpoint
        .rsplit_once(':')
        .ok_or_else(|| anyhow::anyhow!("seed must be onion:port"))?;
    let onion = onion.trim().to_ascii_lowercase();
    if !is_valid_onion(&onion) {
        bail!("not a valid v3 .onion address");
    }
    let port: u16 = port.trim().parse()?;
    if port == 0 {
        bail!("invalid port");
    }
    Ok((onion, port))
}

pub fn load(path: &Path) -> Result<Vec<String>> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let contents = fs::read_to_string(path)?;
    let mut seeds = Vec::new();
    for line in contents.lines() {
        let line = line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        parse_endpoint(line)?;
        if !seeds.iter().any(|seed| seed == line) {
            seeds.push(line.to_string());
        }
    }
    Ok(seeds)
}

/// Add an endpoint to the roster. Returns true if it was new.
pub fn append(path: &Path, endpoint: &str) -> Result<bool> {
    let (onion, port) = parse_endpoint(endpoint)?;
    let canonical = format!("{onion}:{port}");
    let mut seeds = load(path)?;
    if seeds.contains(&canonical) {
        return Ok(false);
    }
    seeds.push(canonical);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, format!("{}\n", seeds.join("\n")))?;
    Ok(true)
}
