//! SPV headers and transaction-inclusion proofs for protocol v5.
//!
//! A light client downloads block headers (the canonical block fields plus the
//! ordered transaction ids) instead of full blocks. Because the block hash
//! commits `tx_root`, an authentication path proves that a transaction id was
//! included in a proof-of-work block. Headers are still validated locally:
//! genesis, chain linkage, target/retarget, PoW, median-past-time and frozen
//! checkpoints. Transaction validity itself remains a full-node concern.

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

use crate::core::chain::{
    CHECKPOINTS, Chain, MTP_ACTIVATION_HEIGHT, MTP_WINDOW, expected_target_from,
};
use crate::core::hash::{
    Hash, ZERO, hash_hex, hash_vec_hex, leading_zero_bits, meets_target, sha512, to_hex,
};
use crate::core::merkle::{merkle_root, root_from_path};

/// Canonical block header with the ordered txids needed for inclusion proofs.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Header {
    pub index: u64,
    #[serde(with = "hash_hex")]
    pub previous_hash: Hash,
    pub timestamp: u64,
    #[serde(with = "hash_hex")]
    pub target: Hash,
    pub nonce: u64,
    pub miner: String,
    #[serde(with = "hash_hex")]
    pub tx_root: Hash,
    #[serde(with = "hash_vec_hex")]
    pub txids: Vec<Hash>,
}

impl Header {
    pub fn from_block(block: &crate::core::chain::Block) -> Self {
        Self {
            index: block.index,
            previous_hash: block.previous_hash,
            timestamp: block.timestamp,
            target: block.target,
            nonce: block.nonce,
            miner: block.miner.clone(),
            tx_root: block.tx_root,
            txids: block.txids(),
        }
    }

    /// Byte-identical to `Block::canonical`, so the ids agree.
    pub fn canonical(&self) -> Vec<u8> {
        let txids: Vec<String> = self.txids.iter().map(to_hex).collect();
        format!(
            "SVC-BLOCK-v2|{}|{}|{}|{}|{}|{}|{}|{}",
            self.index,
            to_hex(&self.previous_hash),
            self.timestamp,
            to_hex(&self.target),
            self.miner,
            to_hex(&self.tx_root),
            txids.join(","),
            self.nonce
        )
        .into_bytes()
    }

    pub fn hash(&self) -> Hash {
        sha512(&self.canonical())
    }

    pub fn hash_hex(&self) -> String {
        to_hex(&self.hash())
    }

    pub fn bits(&self) -> u16 {
        leading_zero_bits(&self.target)
    }
}

/// Merkle inclusion proof for one transaction in a block header.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct TxProof {
    pub header: Header,
    #[serde(with = "hash_hex")]
    pub txid: Hash,
    pub index: usize,
    #[serde(with = "hash_vec_hex")]
    pub path: Vec<Hash>,
}

impl TxProof {
    pub fn from_block(block: &crate::core::chain::Block, index: usize) -> Option<Self> {
        if index >= block.transactions.len() {
            return None;
        }
        Some(Self {
            header: Header::from_block(block),
            txid: block.transactions[index].id(),
            index,
            path: block.tx_path(index),
        })
    }

    /// Check the proof against the header commitment and proof of work.
    pub fn verify(&self) -> Result<()> {
        if self.txid == ZERO || self.index >= self.header.txids.len() {
            bail!("transaction proof points outside the block");
        }
        if self.header.txids[self.index] != self.txid {
            bail!("transaction id does not match the header");
        }
        if self.header.tx_root != merkle_root(&self.header.txids) {
            bail!("header transaction Merkle root is inconsistent");
        }
        if root_from_path(self.txid, &self.path, self.index) != self.header.tx_root {
            bail!("transaction Merkle path does not match the header root");
        }
        if !meets_target(&self.header.hash(), &self.header.target) {
            bail!("transaction proof header has no valid proof of work");
        }
        Ok(())
    }
}

/// Local header chain used by wallets to pin the exact proof-of-work chain
/// that contains their payments. It never trusts a node's balance response for
/// confirmation: the transaction must appear in a verified header.
#[derive(Clone, Debug)]
pub struct LightClient {
    headers: Vec<Header>,
    checkpoints: Vec<(u64, Hash)>,
}

impl Default for LightClient {
    fn default() -> Self {
        Self::new()
    }
}

impl LightClient {
    pub fn new() -> Self {
        let checkpoints = CHECKPOINTS
            .iter()
            .filter_map(|(height, hex)| crate::core::hash::from_hex(hex).ok().map(|h| (*height, h)))
            .collect();
        Self {
            headers: vec![Header::from_block(&Chain::genesis())],
            checkpoints,
        }
    }

    pub fn height(&self) -> u64 {
        self.headers
            .last()
            .map(|header| header.index)
            .unwrap_or_default()
    }

    pub fn tip(&self) -> &Header {
        self.headers
            .last()
            .expect("light client always has genesis")
    }

    pub fn header(&self, index: u64) -> Option<&Header> {
        self.headers.get(index as usize)
    }

    pub fn headers(&self) -> &[Header] {
        &self.headers
    }

    /// Drop a suffix so a new branch can be applied after a reorganization.
    /// The caller must subsequently re-verify any payment proofs on that suffix.
    pub fn reorg_from(&mut self, index: u64) {
        if index > 0 && index <= self.height() {
            self.headers.truncate(index as usize);
        }
    }

    /// Validate and append a contiguous sequence of headers. Conflicting
    /// headers at a height already known are rejected; call [`Self::reorg_from`]
    /// first when switching to a heavier branch.
    pub fn add_headers(&mut self, incoming: &[Header], now: u64) -> Result<usize> {
        let mut added = 0;
        for header in incoming {
            if header.index != self.height() + 1 {
                bail!(
                    "header {} does not extend verified height {}",
                    header.index,
                    self.height()
                );
            }
            self.validate_next(header, now)?;
            self.headers.push(header.clone());
            added += 1;
        }
        Ok(added)
    }

    fn validate_next(&self, header: &Header, now: u64) -> Result<()> {
        if self.headers.is_empty() {
            bail!("light client has no genesis");
        }
        let parent = self.tip();
        if header.previous_hash != parent.hash() {
            bail!("header {} does not link to its parent", header.index);
        }
        let mut history: Vec<(u64, Hash)> = self
            .headers
            .iter()
            .map(|h| (h.timestamp, h.target))
            .collect();
        history.push((header.timestamp, header.target));
        // The parent's history determines the child's target; do not include
        // the new target when retargeting.
        history.pop();
        let expected = expected_target_from(&history);
        if header.target != expected {
            bail!("header {} has an unexpected target", header.index);
        }
        if !meets_target(&header.hash(), &header.target) {
            bail!("header {} has invalid proof of work", header.index);
        }
        if header.tx_root != merkle_root(&header.txids) {
            bail!("header {} has an invalid transaction root", header.index);
        }
        if header.timestamp <= parent.timestamp || header.timestamp > now.saturating_add(120) {
            bail!("header {} has an out-of-range timestamp", header.index);
        }
        if header.index >= MTP_ACTIVATION_HEIGHT {
            let mtp = self.median();
            if mtp.is_none_or(|median| header.timestamp <= median) {
                bail!("header {} is not newer than median past time", header.index);
            }
        }
        if let Some((_, expected)) = self
            .checkpoints
            .iter()
            .find(|(height, _)| *height == header.index)
            && header.hash() != *expected
        {
            bail!("header {} conflicts with a frozen checkpoint", header.index);
        }
        Ok(())
    }

    fn median(&self) -> Option<u64> {
        if self.headers.len() < MTP_WINDOW {
            return None;
        }
        let mut times: Vec<u64> = self.headers[self.headers.len() - MTP_WINDOW..]
            .iter()
            .map(|header| header.timestamp)
            .collect();
        times.sort_unstable();
        Some(times[MTP_WINDOW / 2])
    }

    /// Verify that a proof belongs to a header this client has already validated.
    pub fn verify_payment(&self, proof: &TxProof) -> Result<()> {
        proof.verify()?;
        match self.header(proof.header.index) {
            Some(verified) if *verified == proof.header => Ok(()),
            _ => bail!("proof block was not verified by this light client"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::chain::{Block, GENESIS_TIMESTAMP};
    use crate::core::tx::Transaction;

    fn expected_target(client: &LightClient) -> Hash {
        let history = client
            .headers()
            .iter()
            .map(|h| (h.timestamp, h.target))
            .collect::<Vec<_>>();
        expected_target_from(&history)
    }

    fn mined_header(
        index: u64,
        previous_hash: Hash,
        timestamp: u64,
        txid: Hash,
        target: Hash,
    ) -> Header {
        let mut header = Header {
            index,
            previous_hash,
            timestamp,
            target,
            nonce: 0,
            miner: crate::core::tx::genesis_address(),
            tx_root: txid,
            txids: vec![txid],
        };
        while !meets_target(&header.hash(), &header.target) {
            header.nonce += 1;
        }
        header
    }

    #[test]
    fn proof_verifies_against_a_header() {
        let chain = Chain::new();
        let proof = TxProof::from_block(&chain.blocks[0], 0).unwrap();
        proof.verify().unwrap();
        let client = LightClient::new();
        client.verify_payment(&proof).unwrap();
        let mut bad = proof.clone();
        bad.txid[31] ^= 1;
        assert!(bad.verify().is_err());
    }

    #[test]
    fn header_chain_requires_linkage_and_pow() {
        let mut client = LightClient::new();
        let genesis = client.tip().clone();
        let coinbase: Transaction = genesis_tx();
        let txid = coinbase.id();
        let header = mined_header(
            1,
            genesis.hash(),
            genesis.timestamp + 1,
            txid,
            expected_target(&client),
        );
        client
            .add_headers(std::slice::from_ref(&header), u64::MAX)
            .unwrap();
        assert_eq!(client.height(), 1);
        let mut wrong = header.clone();
        wrong.previous_hash = ZERO;
        assert!(client.add_headers(&[wrong], u64::MAX).is_err());
    }

    fn genesis_tx() -> Transaction {
        let chain = Chain::new();
        chain.blocks[0].transactions[0].clone()
    }

    #[test]
    fn headers_from_block_match_block_hash() {
        let block: Block = Chain::genesis();
        let header = Header::from_block(&block);
        assert_eq!(header.hash(), block.hash());
    }

    #[test]
    fn multi_transaction_proof_rejects_a_tampered_path() {
        let txids = (1u8..=3)
            .map(|n| {
                let mut id = [0u8; 64];
                id[63] = n;
                id
            })
            .collect::<Vec<_>>();
        let root = merkle_root(&txids);
        let mut header = Header {
            index: 1,
            previous_hash: ZERO,
            timestamp: GENESIS_TIMESTAMP + 1,
            target: crate::core::chain::target_from_bits(8),
            nonce: 0,
            miner: crate::core::tx::genesis_address(),
            tx_root: root,
            txids: txids.clone(),
        };
        while !meets_target(&header.hash(), &header.target) {
            header.nonce += 1;
        }
        for (index, txid) in txids.iter().enumerate() {
            let path = crate::core::merkle::merkle_path(&txids, index);
            let proof = TxProof {
                header: header.clone(),
                txid: *txid,
                index,
                path,
            };
            proof.verify().unwrap();
            let mut tampered = proof.clone();
            tampered.path[0][0] ^= 1;
            assert!(tampered.verify().is_err());
            let mut wrong_index = proof;
            wrong_index.index = (index + 1) % txids.len();
            assert!(wrong_index.verify().is_err());
        }
    }

    #[test]
    fn light_client_rejects_bad_target_root_timestamp_and_checkpoint() {
        let mut client = LightClient::new();
        let genesis = client.tip().clone();
        let txid = genesis_tx().id();
        let good = mined_header(
            1,
            genesis.hash(),
            genesis.timestamp + 1,
            txid,
            expected_target(&client),
        );
        let mut client_with_checkpoint = client.clone();
        client_with_checkpoint.checkpoints.push((1, good.hash()));

        let mut wrong_target = good.clone();
        wrong_target.target = crate::core::chain::target_from_bits(7);
        assert!(client.add_headers(&[wrong_target], u64::MAX).is_err());

        let mut wrong_root = good.clone();
        wrong_root.tx_root = ZERO;
        assert!(client.add_headers(&[wrong_root], u64::MAX).is_err());

        let mut future = good.clone();
        future.timestamp = future.timestamp.saturating_add(1000);
        assert!(client.add_headers(&[future], 1).is_err());

        let mut different_pow = good.clone();
        while different_pow.hash() == good.hash() {
            different_pow.nonce += 1;
        }
        assert!(
            client_with_checkpoint
                .add_headers(&[different_pow], u64::MAX)
                .is_err()
        );
        client_with_checkpoint
            .add_headers(std::slice::from_ref(&good), u64::MAX)
            .unwrap();
        assert_eq!(client_with_checkpoint.height(), 1);
    }

    #[test]
    fn light_client_enforces_median_past_time_and_reorg() {
        let mut client = LightClient::new();
        let mut previous = client.tip().clone();
        let txid = genesis_tx().id();
        for index in 1..=13 {
            let header = mined_header(
                index,
                previous.hash(),
                previous.timestamp + 1 + (index % 3),
                txid,
                expected_target(&client),
            );
            client
                .add_headers(std::slice::from_ref(&header), u64::MAX)
                .unwrap();
            previous = header;
        }
        assert_eq!(client.height(), 13);
        // 14th header at or below the median of the previous 11 is rejected.
        let stale = mined_header(
            14,
            previous.hash(),
            GENESIS_TIMESTAMP + 1,
            txid,
            expected_target(&client),
        );
        assert!(client.add_headers(&[stale], u64::MAX).is_err());

        // A reorganized branch can be applied after truncating the suffix.
        client.reorg_from(11);
        let mut parent = client.tip().clone();
        for index in 11..=13 {
            let header = mined_header(
                index,
                parent.hash(),
                parent.timestamp + 5 + index,
                txid,
                expected_target(&client),
            );
            client
                .add_headers(std::slice::from_ref(&header), u64::MAX)
                .unwrap();
            parent = header;
        }
        assert_eq!(client.height(), 13);
    }
}
