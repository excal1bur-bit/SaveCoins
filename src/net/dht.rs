//! Distributed peer directory, inspired by I2P's network database.
//!
//! Every node publishes its signed peer record to the `k` nodes whose onion
//! identities are closest to its own key (XOR distance). Any node can look up
//! records near a key, so peer discovery needs no tracker after the first
//! contact with the network.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::core::hash::{Hash, ZERO, sha3_256};
use crate::net::protocol::PeerRecord;

pub const DEFAULT_K: usize = 20;
/// Directory entries are refreshed by their owner every few seconds; anything
/// older than a day is considered stale and dropped.
pub const RECORD_TTL: u64 = 24 * 60 * 60;
const DHT_FILE: &str = "dht.json";

#[derive(Clone, Debug, Serialize, Deserialize)]
struct DhtFile {
    version: u32,
    records: Vec<PeerRecord>,
}

/// Key of a peer record in the directory (SHA3 of its transport and endpoint).
pub fn key(record: &PeerRecord) -> Hash {
    sha3_256(format!("SVC-NODE-v2|{}|{}", record.transport(), record.endpoint()).as_bytes())
}

/// XOR metric used by Kademlia-style directories.
pub fn distance(a: &Hash, b: &Hash) -> Hash {
    let mut out = ZERO;
    for i in 0..32 {
        out[i] = a[i] ^ b[i];
    }
    out
}

pub fn closer(candidate: &Hash, incumbent: &Hash, target: &Hash) -> bool {
    distance(candidate, target) < distance(incumbent, target)
}

/// Keep the `limit` records nearest to `target`.
pub fn closest(
    records: impl IntoIterator<Item = PeerRecord>,
    target: &Hash,
    limit: usize,
) -> Vec<PeerRecord> {
    let mut records: Vec<PeerRecord> = records.into_iter().collect();
    records.sort_by(|a, b| {
        distance(&key(a), target)
            .cmp(&distance(&key(b), target))
            .then_with(|| a.endpoint().cmp(&b.endpoint()))
    });
    records.truncate(limit);
    records
}

#[derive(Clone, Debug)]
pub struct Dht {
    pub records: HashMap<Hash, PeerRecord>,
    k: usize,
    path: Option<PathBuf>,
}

impl Dht {
    pub fn new(k: usize) -> Self {
        Self {
            records: HashMap::new(),
            k,
            path: None,
        }
    }

    pub fn with_store(k: usize, path: impl Into<PathBuf>) -> Self {
        Self {
            path: Some(path.into()),
            ..Self::new(k)
        }
    }

    pub fn load(k: usize, data_dir: &Path) -> Result<Self> {
        let path = data_dir.join(DHT_FILE);
        let mut dht = Self::with_store(k, &path);
        if !path.exists() {
            return Ok(dht);
        }
        let contents =
            fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
        let file: DhtFile = serde_json::from_str(&contents)
            .with_context(|| format!("parsing {}", path.display()))?;
        if file.version != 1 {
            anyhow::bail!("unsupported peer directory version");
        }
        for record in file.records {
            dht.insert(record);
        }
        Ok(dht)
    }

    pub fn save(&self) -> Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut records: Vec<PeerRecord> = self.records.values().cloned().collect();
        records.sort_by_key(|record| record.endpoint());
        let file = DhtFile {
            version: 1,
            records,
        };
        let temporary = path.with_extension("json.tmp");
        fs::write(&temporary, serde_json::to_string_pretty(&file)?)?;
        fs::rename(&temporary, path)?;
        Ok(())
    }

    /// Insert a signed record. Returns true when the directory changed.
    pub fn insert(&mut self, record: PeerRecord) -> bool {
        if record.verify_identity().is_err() {
            return false;
        }
        let key = key(&record);
        let replace = match self.records.get(&key) {
            Some(existing) => record.last_seen > existing.last_seen,
            None => true,
        };
        if replace {
            self.records.insert(key, record);
            let _ = self.save();
        }
        replace
    }

    pub fn get(&self, key: &Hash) -> Option<&PeerRecord> {
        self.records.get(key)
    }

    /// Drop entries that have not been refreshed recently. Owners republish
    /// every few seconds, so stale records indicate an offline node.
    pub fn prune(&mut self, now_secs: u64) -> usize {
        let before = self.records.len();
        self.records
            .retain(|_, record| record.last_seen + RECORD_TTL >= now_secs);
        let removed = before - self.records.len();
        if removed > 0 {
            let _ = self.save();
        }
        removed
    }

    pub fn len(&self) -> usize {
        self.records.len()
    }

    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    pub fn k(&self) -> usize {
        self.k
    }

    /// Records nearest to `target`, excluding our own identity.
    pub fn closest(&self, target: &Hash, exclude: &Hash, limit: usize) -> Vec<PeerRecord> {
        closest(
            self.records
                .iter()
                .filter(|(key, _)| *key != exclude)
                .map(|(_, record)| record.clone()),
            target,
            limit,
        )
    }

    /// Store a record while we have room among the nodes closer to its key.
    ///
    /// New nodes must be accepted when the local directory is still small,
    /// otherwise a network seeded from one peer could never grow its DHT.
    pub fn should_store(&self, target: &Hash, self_key: &Hash, known: &[Hash]) -> bool {
        if target == self_key {
            return true;
        }
        let self_distance = distance(self_key, target);
        let closer = known
            .iter()
            .filter(|key| **key != *self_key && distance(key, target) < self_distance)
            .count();
        closer < self.k.saturating_sub(1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::hash::to_hex;
    use crate::net::endpoint::PeerEndpoint;
    use crate::net::identity::NodeIdentity;
    use crate::net::protocol::now;

    fn signed(label: &str, identity: &NodeIdentity, height: u64) -> PeerRecord {
        let endpoint = PeerEndpoint::onion(format!("{}.onion", label.repeat(56)), 80).unwrap();
        let mut record = PeerRecord::new(endpoint, height, to_hex(&ZERO));
        record.sign(identity).unwrap();
        record
    }

    #[test]
    fn closest_records_use_xor_order() {
        let identity = NodeIdentity::generate().unwrap();
        let target = sha3_256(b"target");
        let records = vec![
            signed("a", &identity, 1),
            signed("b", &identity, 2),
            signed("c", &identity, 3),
        ];
        let ordered = closest(records, &target, 2);
        assert_eq!(ordered.len(), 2);
        assert!(closer(&key(&ordered[0]), &key(&ordered[1]), &target));
    }

    #[test]
    fn onion_and_clearnet_keys_do_not_collide() {
        let onion = PeerRecord::new(
            PeerEndpoint::onion(format!("{}.onion", "a".repeat(56)), 80).unwrap(),
            1,
            to_hex(&ZERO),
        );
        let clearnet = PeerRecord::new(
            PeerEndpoint::parse("127.0.0.1:80").unwrap(),
            1,
            to_hex(&ZERO),
        );
        assert_ne!(key(&onion), key(&clearnet));
    }

    #[test]
    fn rejects_unsigned_records() {
        let identity = NodeIdentity::generate().unwrap();
        let mut dht = Dht::new(4);
        let mut record = signed("a", &identity, 1);
        assert!(dht.insert(record.clone()));
        record.signature.clear();
        assert!(!dht.insert(record));
        assert_eq!(dht.len(), 1);
    }

    #[test]
    fn stores_only_for_nearby_keys() {
        let dht = Dht::new(2);
        let self_key = sha3_256(b"self");
        let near = sha3_256(b"near");
        let far = [0xffu8; 32];
        // A sparse directory accepts newcomers; once `k-1` closer nodes are
        // known, records outside our neighborhood are no longer stored.
        assert!(dht.should_store(&near, &self_key, &[]));
        assert!(dht.should_store(&far, &self_key, &[]));
        assert!(!dht.should_store(&far, &self_key, &[[0xfeu8; 32]]));
    }

    /// Sign a record with an explicit timestamp (sign() always uses now()).
    fn signed_at(label: &str, identity: &NodeIdentity, last_seen: u64) -> PeerRecord {
        let endpoint = PeerEndpoint::onion(format!("{}.onion", label.repeat(56)), 80).unwrap();
        let mut record = PeerRecord::new(endpoint, 1, to_hex(&ZERO));
        record.last_seen = last_seen;
        record.public_key = identity.public_key_hex().to_string();
        record.signature = identity.sign(&record.canonical());
        record
    }

    #[test]
    fn prunes_stale_records() {
        let dir = tempfile::tempdir().unwrap();
        let identity = NodeIdentity::generate().unwrap();
        let mut dht = Dht::with_store(8, dir.path().join(DHT_FILE));
        assert!(dht.insert(signed_at("f", &identity, now())));
        assert!(dht.insert(signed_at("s", &identity, now() - RECORD_TTL - 1)));
        assert_eq!(dht.prune(now()), 1);
        assert_eq!(dht.len(), 1);
        assert_eq!(Dht::load(8, dir.path()).unwrap().len(), 1);
    }

    #[test]
    fn directory_survives_reload() {
        let dir = tempfile::tempdir().unwrap();
        let identity = NodeIdentity::generate().unwrap();
        let mut dht = Dht::with_store(8, dir.path().join(DHT_FILE));
        let mut record = signed("a", &identity, 5);
        record.last_seen = now();
        assert!(dht.insert(record));
        let loaded = Dht::load(8, dir.path()).unwrap();
        assert_eq!(loaded.len(), 1);
    }
}
