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

use anyhow::Result;

use crate::net::endpoint::PeerEndpoint;

pub const SEEDS_FILE: &str = "seeds.txt";
/// Bundled, editable first-contact roster copied into each data directory.
pub const DEFAULT_SEEDS_FILE: &str = "seeds.default.txt";

/// Contents of the bundled roster. It is a normal comment-filtered seed file.
pub fn default_file() -> &'static str {
    include_str!("../../seeds.default.txt")
}

pub fn example_file() -> &'static str {
    "# One onion or clearnet endpoint per line. Comments and blanks are ignored.\n\
     # Add any peer you trust as a first contact; no seed has authority.\n\
     # Onion: abcdefghijklmnopqrstuvwxyz234567abcdefghijklmnopqrstuvwxyz234567.onion:80\n\
     # Clearnet: 203.0.113.7:9401 or [2001:db8::1]:9401 or node.example.org:9401\n"
}

/// Parse a seed endpoint without DNS, HTTP or any network dependency.
pub fn parse_endpoint(endpoint: &str) -> Result<PeerEndpoint> {
    PeerEndpoint::parse(endpoint)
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
        // A hand-edited or truncated line must never stop the node from
        // starting; skip bad hints and keep the rest of the roster.
        match parse_endpoint(line) {
            Ok(parsed) => {
                let canonical = parsed.endpoint();
                if !seeds.contains(&canonical) {
                    seeds.push(canonical);
                }
            }
            Err(error) => tracing::warn!(
                "ignoring malformed seed '{}' in {}: {error:#}",
                line,
                path.display()
            ),
        }
    }
    Ok(seeds)
}

/// Add an endpoint to the roster while preserving comments. Returns true if it was new.
pub fn append(path: &Path, endpoint: &str) -> Result<bool> {
    let canonical = parse_endpoint(endpoint)?.endpoint();
    let seeds = load(path)?;
    if seeds.contains(&canonical) {
        return Ok(false);
    }
    let existing = if path.exists() {
        fs::read_to_string(path)?
    } else {
        String::new()
    };
    let mut updated = if existing.ends_with('\n') || existing.is_empty() {
        existing
    } else {
        format!("{existing}\n")
    };
    updated.push_str(&format!("{canonical}\n"));
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let temporary = path.with_extension("txt.tmp");
    fs::write(&temporary, updated)?;
    fs::rename(&temporary, path)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_default_roster_boots_from_the_public_node() {
        let mut endpoints = Vec::new();
        for line in default_file().lines() {
            let endpoint = line.split('#').next().unwrap_or("").trim();
            if endpoint.is_empty() {
                continue;
            }
            assert!(
                parse_endpoint(endpoint).is_ok(),
                "bad default seed: {endpoint}"
            );
            endpoints.push(parse_endpoint(endpoint).unwrap().endpoint());
        }
        assert_eq!(
            endpoints,
            vec![
                "node.savecoin.eu:9411",
                "cnff6jj6c53bdk74tsmnw55435mwp6p75vesi2khcxaufev75227dsid.onion:80"
            ]
        );
    }

    #[test]
    fn load_skips_malformed_lines_and_append_preserves_comments() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(SEEDS_FILE);
        fs::write(&path, "# operator note\nnode.example.org:9411\ngarbage\n").unwrap();
        assert_eq!(load(&path).unwrap(), vec!["node.example.org:9411"]);
        assert!(append(&path, "node.savecoin.eu:9411").unwrap());
        let contents = fs::read_to_string(&path).unwrap();
        assert!(contents.contains("# operator note"));
        assert_eq!(load(&path).unwrap().len(), 2);
    }

    #[test]
    fn accepts_onion_and_clearnet_lines() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(SEEDS_FILE);
        fs::write(
            &path,
            format!(
                "{}.onion:80\n127.0.0.1:9401 # local\n[::1]:9402\n",
                "a".repeat(56)
            ),
        )
        .unwrap();
        assert_eq!(load(&path).unwrap().len(), 3);
        assert!(append(&path, "node.example.org:9403").unwrap());
        assert!(!append(&path, "node.example.org:9403").unwrap());
    }
}
