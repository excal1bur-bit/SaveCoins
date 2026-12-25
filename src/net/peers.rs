//! Persistent peer store, signed gossip filtering, and anti-Sybil selection.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::net::IpAddr;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::net::protocol::{PROTOCOL_VERSION, PeerRecord, now};

/// Maximum signed records accepted in one `addr` message.
pub const MAX_ADDR_BATCH: usize = 200;
/// Maximum records retained for one node identity. Two onion/clearnet records
/// for the same identity are allowed (one per transport), not hundreds.
const RECORDS_PER_IDENTITY: usize = 2;
/// Maximum records retained from one IPv4 /24 (or an equivalent IPv6 /48).
const RECORDS_PER_NETWORK: usize = 4;
const PEER_TTL_SECONDS: u64 = 48 * 60 * 60;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PeerStore {
    pub peers: HashMap<String, PeerRecord>,
    #[serde(default)]
    scores: HashMap<String, i32>,
    #[serde(skip)]
    path: Option<PathBuf>,
}

impl PeerStore {
    pub fn new(path: Option<PathBuf>) -> Self {
        Self {
            path,
            ..Self::default()
        }
    }

    pub fn load(path: &Path) -> Result<Self> {
        let mut store = Self::new(Some(path.to_path_buf()));
        if path.exists() {
            let contents =
                fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
            store.peers = serde_json::from_str(&contents)
                .with_context(|| format!("parsing {}", path.display()))?;
            store.scores.clear();
        }
        Ok(store)
    }

    pub fn save(&self) -> Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let temporary = path.with_extension("json.tmp");
        fs::write(&temporary, serde_json::to_string_pretty(&self.peers)?)?;
        fs::rename(&temporary, path)?;
        Ok(())
    }

    /// Insert or refresh a first-contact hint. Gossiped records go through
    /// [`Self::accept_gossip`] instead, which requires a valid node signature.
    pub fn upsert(&mut self, mut record: PeerRecord) -> bool {
        if !record.is_valid_endpoint() || record.version > PROTOCOL_VERSION {
            return false;
        }
        let key = record.endpoint();
        let is_new = !self.peers.contains_key(&key);
        if record.tip.len() != 128 || !record.tip.bytes().all(|b| b.is_ascii_hexdigit()) {
            record.tip.clear();
        }
        // Signed records keep their signed timestamp so verification survives
        // further gossip. Unsigned first-contact hints get a local timestamp.
        if record.public_key.is_empty() {
            record.last_seen = now();
        }
        if record.height > 100_000_000 {
            record.height = 0;
        }
        if is_new && !self.fits_diversity_limits(&record) {
            return false;
        }
        let should_replace = is_new || record.height >= self.peers[&key].height;
        if should_replace {
            self.peers.insert(key.clone(), record);
        } else if let Some(existing) = self.peers.get_mut(&key) {
            existing.last_seen = now();
        }
        if is_new {
            let _ = self.save();
        }
        is_new
    }

    /// Accept a signed record received from a peer. Unsigned, stale, or wrong-
    /// version records are dropped before they can poison the roster.
    pub fn accept_gossip(&mut self, record: &PeerRecord) -> bool {
        if record.version != PROTOCOL_VERSION {
            return false;
        }
        if record.last_seen + PEER_TTL_SECONDS < now() || record.last_seen > now() + 300 {
            return false;
        }
        if record.verify_identity().is_err() {
            return false;
        }
        self.upsert(record.clone())
    }

    fn fits_diversity_limits(&self, record: &PeerRecord) -> bool {
        let identity = &record.public_key;
        if !identity.is_empty()
            && self
                .peers
                .values()
                .filter(|existing| existing.public_key == *identity)
                .count()
                >= RECORDS_PER_IDENTITY
        {
            return false;
        }
        let Some(group) = network_group(record) else {
            return true;
        };
        self.peers
            .values()
            .filter_map(network_group)
            .filter(|existing| *existing == group)
            .count()
            < RECORDS_PER_NETWORK
    }

    /// Reward a peer for valid, useful data. Scores are local policy only; they
    /// are never gossiped or used in consensus.
    pub fn reward(&mut self, endpoint: &str, points: i32) {
        let entry = self.scores.entry(endpoint.to_string()).or_default();
        *entry = entry.saturating_add(points).clamp(-100, 100);
    }

    pub fn penalize(&mut self, endpoint: &str, points: i32) {
        self.reward(endpoint, -points.abs());
    }

    pub fn score(&self, endpoint: &str) -> i32 {
        self.scores.get(endpoint).copied().unwrap_or_default()
    }

    pub fn remove(&mut self, endpoint: &str) {
        if self.peers.remove(endpoint).is_some() {
            self.scores.remove(endpoint);
            let _ = self.save();
        }
    }

    /// Remove every known peer and score, persisting the empty roster.
    pub fn clear(&mut self) -> usize {
        let removed = self.peers.len();
        self.peers.clear();
        self.scores.clear();
        let _ = self.save();
        removed
    }

    pub fn get(&self, endpoint: &str) -> Option<&PeerRecord> {
        self.peers.get(endpoint)
    }

    pub fn records(&self) -> Vec<PeerRecord> {
        let fresh = now().saturating_sub(PEER_TTL_SECONDS);
        let mut records: Vec<PeerRecord> = self
            .peers
            .values()
            .filter(|record| record.last_seen >= fresh || record.public_key.is_empty())
            .cloned()
            .collect();
        records.sort_by(|a, b| {
            self.score(&b.endpoint())
                .cmp(&self.score(&a.endpoint()))
                .then(b.height.cmp(&a.height))
                .then(a.endpoint().cmp(&b.endpoint()))
        });
        records
    }

    /// Peers to connect to: scored, tallest chain first, with network/identity
    /// diversity so one Sybil operator cannot fill the entire connection set.
    pub fn best(&self, limit: usize) -> Vec<PeerRecord> {
        let mut seen_identity = HashSet::new();
        let mut seen_network = HashMap::<String, usize>::new();
        let mut out = Vec::new();
        for record in self.records() {
            if !record.public_key.is_empty() && !seen_identity.insert(record.public_key.clone()) {
                continue;
            }
            if let Some(group) = network_group(&record)
                && *seen_network.get(&group).unwrap_or(&0) >= RECORDS_PER_NETWORK
            {
                continue;
            }
            if let Some(group) = network_group(&record) {
                *seen_network.entry(group).or_default() += 1;
            }
            out.push(record);
            if out.len() >= limit {
                break;
            }
        }
        out
    }

    /// Records to gossip: exclude the receiver, keep signed fresh records, and
    /// bound both batch size and duplicate identities/networks.
    pub fn gossip(&self, exclude: &str, limit: usize) -> Vec<PeerRecord> {
        let mut seen_identity = HashSet::new();
        let mut seen_network = HashMap::<String, usize>::new();
        let cap = limit.min(MAX_ADDR_BATCH);
        let mut out = Vec::new();
        for record in self.records() {
            if record.endpoint() == exclude || record.verify_identity().is_err() {
                continue;
            }
            if !seen_identity.insert(record.public_key.clone()) {
                continue;
            }
            if let Some(group) = network_group(&record)
                && *seen_network.get(&group).unwrap_or(&0) >= RECORDS_PER_NETWORK
            {
                continue;
            }
            if let Some(group) = network_group(&record) {
                *seen_network.entry(group).or_default() += 1;
            }
            out.push(record);
            if out.len() >= cap {
                break;
            }
        }
        out
    }

    pub fn len(&self) -> usize {
        self.peers.len()
    }

    pub fn is_empty(&self) -> bool {
        self.peers.is_empty()
    }
}

/// Coarse network group for connection and gossip diversity. Onion addresses
/// are grouped by their first four characters; clearnet IPv4 by /24 and IPv6
/// by /48. DNS hosts fall back to their exact name.
fn network_group(record: &PeerRecord) -> Option<String> {
    if record.host.is_empty() {
        return Some(record.onion.chars().take(4).collect::<String>());
    }
    if let Ok(address) = record.host.parse::<IpAddr>() {
        return Some(match address {
            IpAddr::V4(ip) => {
                let octets = ip.octets();
                format!("v4:{}.{}.{}", octets[0], octets[1], octets[2])
            }
            IpAddr::V6(ip) => {
                let segments = ip.segments();
                format!("v6:{:x}:{:x}:{:x}", segments[0], segments[1], segments[2])
            }
        });
    }
    Some(format!("dns:{}", record.host))
}

/// Merge received signed gossip and report records we had not seen before.
pub fn merge_gossip(store: &mut PeerStore, incoming: &[PeerRecord]) -> Vec<PeerRecord> {
    let mut discovered = Vec::new();
    for record in incoming.iter().take(MAX_ADDR_BATCH) {
        if store.accept_gossip(record) {
            discovered.push(record.clone());
        }
    }
    discovered
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::endpoint::PeerEndpoint;
    use crate::net::identity::NodeIdentity;

    fn signed_peer(host: &str, height: u64) -> PeerRecord {
        let identity = NodeIdentity::generate().unwrap();
        let mut record =
            PeerRecord::new(PeerEndpoint::parse(host).unwrap(), height, "ab".repeat(64));
        record.sign(&identity).unwrap();
        record
    }

    #[test]
    fn merge_reports_only_new_signed_nodes() {
        let mut store = PeerStore::new(None);
        let a = signed_peer("127.0.0.1:9401", 3);
        let b = signed_peer("127.0.0.2:9401", 4);
        assert_eq!(merge_gossip(&mut store, &[a.clone(), b.clone()]).len(), 2);
        assert_eq!(merge_gossip(&mut store, &[a, b]).len(), 0);
        assert_eq!(store.len(), 2);
        assert_eq!(store.best(1)[0].height, 4);
    }

    #[test]
    fn unsigned_gossip_is_rejected() {
        let mut store = PeerStore::new(None);
        let record = PeerRecord::new(
            PeerEndpoint::parse("127.0.0.1:9401").unwrap(),
            2,
            "cd".repeat(64),
        );
        assert!(!store.accept_gossip(&record));
        assert!(store.is_empty());
    }

    #[test]
    fn sybil_records_share_a_network_quota() {
        let mut store = PeerStore::new(None);
        let mut accepted = 0;
        for last in 1..=8 {
            let record = signed_peer(&format!("203.0.113.{last}:9411"), last);
            if store.accept_gossip(&record) {
                accepted += 1;
            }
        }
        assert_eq!(accepted, RECORDS_PER_NETWORK);
        assert_eq!(store.len(), RECORDS_PER_NETWORK);
    }
}
