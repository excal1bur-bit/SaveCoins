//! First-contact roster for the peer directory.
//!
//! I2P-style first-contact defaults are bundled in `seeds.default.txt`, while
//! `seeds.txt` and `--bootstrap` hold user-supplied invitations. Onion
//! addresses are unguessable, so a joining node needs at least one reachable
//! peer. Defaults are editable and disableable with `--no-default-seeds`; they
//! have no authority over the DHT or chain. After first contact, discovery is
//! automatic and decentralized through signed records and peer-list gossip.

use std::fs;
use std::path::Path;

use anyhow::{Result, bail};

use crate::net::protocol::is_valid_onion;

pub const SEEDS_FILE: &str = "seeds.txt";
/// Bundled, editable first-contact roster copied into each data directory.
pub const DEFAULT_SEEDS_FILE: &str = "seeds.default.txt";

/// Contents of the bundled roster. It is a normal comment-filtered seed file.
pub fn default_file() -> &'static str {
    include_str!("../../seeds.default.txt")
}

pub fn example_file() -> &'static str {
    "# One onion endpoint per line. Comments and blank lines are ignored.\n\
     # Add any peer you trust as a first contact; no seed is bundled with the software.\n\
     # Discovery after first contact is decentralized via the signed DHT and gossip.\n\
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_default_roster_is_parseable() {
        let mut count = 0;
        for line in default_file().lines() {
            let endpoint = line.split('#').next().unwrap_or("").trim();
            if endpoint.is_empty() {
                continue;
            }
            assert!(
                parse_endpoint(endpoint).is_ok(),
                "bad default seed: {endpoint}"
            );
            count += 1;
        }
        assert!(count > 0, "bundled roster must contain a first contact");
    }
}
