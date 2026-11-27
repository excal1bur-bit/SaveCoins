//! Persistent peer store and automatic, decentralized peer exchange.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::net::protocol::{PeerRecord, now};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PeerStore {
    pub peers: HashMap<String, PeerRecord>,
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

    /// Insert or refresh a peer. Returns true if this is a newly discovered node.
    pub fn upsert(&mut self, record: PeerRecord) -> bool {
        if !record.is_valid_endpoint() || record.version > u32::from(u16::MAX) {
            return false;
        }
        let key = record.endpoint();
        let is_new = !self.peers.contains_key(&key);
        let should_replace = is_new || record.height >= self.peers[&key].height;
        if should_replace {
            self.peers.insert(key, record);
        } else if let Some(existing) = self.peers.get_mut(&key) {
            existing.last_seen = now();
        }
        if is_new {
            let _ = self.save();
        }
        is_new
    }

    pub fn remove(&mut self, endpoint: &str) {
        if self.peers.remove(endpoint).is_some() {
            let _ = self.save();
        }
    }

    pub fn get(&self, endpoint: &str) -> Option<&PeerRecord> {
        self.peers.get(endpoint)
    }

    pub fn records(&self) -> Vec<PeerRecord> {
        let mut records: Vec<PeerRecord> = self.peers.values().cloned().collect();
        records.sort_by(|a, b| {
            b.height
                .cmp(&a.height)
                .then(a.endpoint().cmp(&b.endpoint()))
        });
        records
    }

    /// Peers to connect to, best (tallest chain) first.
    pub fn best(&self, limit: usize) -> Vec<PeerRecord> {
        self.records().into_iter().take(limit).collect()
    }

    /// Records to gossip: exclude the receiver and keep the list bounded.
    pub fn gossip(&self, exclude: &str, limit: usize) -> Vec<PeerRecord> {
        self.records()
            .into_iter()
            .filter(|record| record.endpoint() != exclude)
            .take(limit)
            .collect()
    }

    pub fn len(&self) -> usize {
        self.peers.len()
    }

    pub fn is_empty(&self) -> bool {
        self.peers.is_empty()
    }
}

/// Merge received gossip and report records we had not seen before.
pub fn merge_gossip(store: &mut PeerStore, incoming: &[PeerRecord]) -> Vec<PeerRecord> {
    incoming
        .iter()
        .filter(|record| store.upsert((*record).clone()))
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::endpoint::PeerEndpoint;
    use crate::net::protocol::PROTOCOL_VERSION;

    fn peer(name: &str, height: u64) -> PeerRecord {
        let endpoint = PeerEndpoint::onion(format!("{name}.onion"), 80).unwrap();
        let mut record = PeerRecord::new(endpoint, height, "ab".repeat(32));
        record.last_seen = now();
        record.version = PROTOCOL_VERSION;
        record
    }

    #[test]
    fn merge_reports_only_new_nodes() {
        let mut store = PeerStore::new(None);
        let a = peer(&"a".repeat(56), 3);
        let b = peer(&"b".repeat(56), 4);
        assert_eq!(merge_gossip(&mut store, &[a.clone(), b.clone()]).len(), 2);
        assert_eq!(merge_gossip(&mut store, &[a, b]).len(), 0);
        assert_eq!(store.len(), 2);
        assert_eq!(store.best(1)[0].height, 4);
    }

    #[test]
    fn accepts_clearnet_records() {
        let mut store = PeerStore::new(None);
        let endpoint = PeerEndpoint::parse("127.0.0.1:9401").unwrap();
        let record = PeerRecord::new(endpoint, 2, "cd".repeat(32));
        assert!(store.upsert(record.clone()));
        assert_eq!(store.len(), 1);
        assert!(store.get(&record.endpoint()).is_some());
    }
}
