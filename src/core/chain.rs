//! The SaveCoins blockchain: blocks, proof of work, account state and storage.
//!
//! This is a fresh chain. It never reads the old C# `chain.dat`.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::core::hash::{Hash, ZERO, hash_hex, hash_vec_hex, meets_difficulty, sha512, to_hex};
use crate::core::merkle::merkle_root;
use crate::core::tx::{
    Transaction, block_subsidy, check_transfer, genesis_address, is_valid_address,
};

pub const GENESIS_TIMESTAMP: u64 = 1_764_000_000;
pub const GENESIS_BITS: u8 = 8;
pub const MIN_BITS: u8 = 8;
pub const MAX_BITS: u8 = 24;
pub const EPOCH: u64 = 10;
pub const TARGET_EPOCH_SECONDS: u64 = 600;
pub const MAX_BLOCKS_PER_TEMPLATE: usize = 1_000;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Block {
    pub index: u64,
    #[serde(with = "hash_hex")]
    pub previous_hash: Hash,
    pub timestamp: u64,
    pub bits: u8,
    pub nonce: u64,
    pub miner: String,
    pub transactions: Vec<Transaction>,
}

impl Block {
    pub fn canonical(&self) -> Vec<u8> {
        let txids: Vec<String> = self.transactions.iter().map(Transaction::id_hex).collect();
        format!(
            "SVC-BLOCK-v2|{}|{}|{}|{}|{}|{}|{}",
            self.index,
            to_hex(&self.previous_hash),
            self.timestamp,
            self.bits,
            self.miner,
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
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Account {
    pub balance: u64,
    pub nonce: u64,
}

#[derive(Debug, Error)]
pub enum ChainError {
    #[error("block {0} does not extend the tip")]
    WrongHeight(u64),
    #[error("previous hash mismatch at block {0}")]
    WrongParent(u64),
    #[error("unexpected difficulty at block {0}: {1} (want {2})")]
    WrongBits(u64, u8, u8),
    #[error("proof of work failed at block {0}")]
    WeakPoW(u64),
    #[error("timestamp out of range at block {0}")]
    BadTimestamp(u64),
    #[error("invalid block {0}: {1}")]
    Invalid(u64, String),
    #[error("duplicate transaction id at block {0}")]
    DuplicateTx(u64),
    #[error("invalid genesis block")]
    Genesis,
}

/// Torrent-style description of the chain: one piece per block.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Manifest {
    #[serde(with = "hash_hex")]
    pub genesis: Hash,
    #[serde(with = "hash_hex")]
    pub tip: Hash,
    pub height: u64,
    #[serde(with = "hash_vec_hex")]
    pub pieces: Vec<Hash>,
    #[serde(with = "hash_hex")]
    pub infohash: Hash,
}

impl Manifest {
    pub fn from_chain(chain: &Chain) -> Self {
        let pieces: Vec<Hash> = chain.blocks.iter().map(Block::hash).collect();
        Self {
            genesis: chain.blocks[0].hash(),
            tip: *pieces.last().expect("chain always has genesis"),
            height: chain.height(),
            infohash: merkle_root(&pieces),
            pieces,
        }
    }

    /// Verify that a piece hash is part of this swarm and return its index.
    pub fn piece_index(&self, hash: &Hash) -> Option<u64> {
        self.pieces
            .iter()
            .position(|piece| piece == hash)
            .map(|i| i as u64)
    }
}

#[derive(Clone, Debug)]
pub struct Chain {
    pub blocks: Vec<Block>,
    pub accounts: HashMap<String, Account>,
    store: Option<PathBuf>,
}

impl Chain {
    /// Deterministic genesis: every node computes the same block locally.
    pub fn genesis() -> Block {
        let miner = genesis_address();
        let coinbase = Transaction::coinbase(&miner, 0, GENESIS_TIMESTAMP);
        let mut block = Block {
            index: 0,
            previous_hash: ZERO,
            timestamp: GENESIS_TIMESTAMP,
            bits: GENESIS_BITS,
            nonce: 0,
            miner,
            transactions: vec![coinbase],
        };
        while !meets_difficulty(&block.hash(), GENESIS_BITS) {
            block.nonce += 1;
        }
        block
    }

    pub fn new() -> Self {
        let genesis = Self::genesis();
        let mut accounts = HashMap::new();
        accounts.insert(
            genesis.miner.clone(),
            Account {
                balance: block_subsidy(0),
                nonce: 0,
            },
        );
        Self {
            blocks: vec![genesis],
            accounts,
            store: None,
        }
    }

    pub fn with_store(path: impl Into<PathBuf>) -> Self {
        let mut chain = Self::new();
        chain.store = Some(path.into());
        chain
    }

    pub fn height(&self) -> u64 {
        self.blocks.len() as u64 - 1
    }

    pub fn tip(&self) -> &Block {
        self.blocks.last().expect("chain always has genesis")
    }

    pub fn block(&self, index: u64) -> Option<&Block> {
        self.blocks.get(index as usize)
    }

    pub fn manifest(&self) -> Manifest {
        Manifest::from_chain(self)
    }

    /// Difficulty for the *next* block, adjusted every EPOCH blocks.
    pub fn expected_bits(&self) -> u8 {
        let next = self.height() + 1;
        if !next.is_multiple_of(EPOCH) || self.blocks.len() < EPOCH as usize {
            return self.tip().bits;
        }
        let previous = &self.blocks[self.blocks.len() - EPOCH as usize];
        let elapsed = self.tip().timestamp.saturating_sub(previous.timestamp);
        let bits = if elapsed < TARGET_EPOCH_SECONDS / 2 {
            self.tip().bits.saturating_add(1)
        } else if elapsed > TARGET_EPOCH_SECONDS * 2 {
            self.tip().bits.saturating_sub(1)
        } else {
            self.tip().bits
        };
        bits.clamp(MIN_BITS, MAX_BITS)
    }

    /// Load the chain from JSONL. Missing files start at the fresh genesis.
    pub fn load(path: &Path) -> Result<Self> {
        if !path.exists() {
            let chain = Self::with_store(path);
            chain.save_all()?;
            return Ok(chain);
        }
        let contents =
            fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        let mut chain = Self::with_store(path);
        // Replay from genesis rather than trusting stored account state.
        chain.blocks.clear();
        chain.accounts.clear();
        for (line_number, line) in contents.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let block: Block = serde_json::from_str(line).with_context(|| {
                format!("block at line {} of {}", line_number + 1, path.display())
            })?;
            chain.push(block, u64::MAX, false).with_context(|| {
                format!(
                    "replaying block at line {} of {}",
                    line_number + 1,
                    path.display()
                )
            })?;
        }
        if chain.blocks.is_empty() {
            chain.blocks.push(Self::genesis());
            chain.save_all()?;
        }
        Ok(chain)
    }

    /// Append a block after full validation.
    pub fn push(&mut self, block: Block, now: u64, persist: bool) -> Result<()> {
        if self.blocks.is_empty() {
            if block != Self::genesis() {
                return Err(ChainError::Genesis.into());
            }
            self.accounts.clear();
            self.accounts.insert(
                block.miner.clone(),
                Account {
                    balance: block_subsidy(block.index),
                    nonce: 0,
                },
            );
            self.blocks.push(block);
            return Ok(());
        }
        let previous = self.tip().clone();
        let expected_bits = self.expected_bits();
        let next_accounts = validate_block(&block, &previous, expected_bits, &self.accounts, now)?;
        self.accounts = next_accounts;
        self.blocks.push(block);
        if persist {
            self.append_last()?;
        }
        Ok(())
    }

    /// Replace our chain with a longer valid chain (fork choice: most blocks).
    pub fn replace(&mut self, blocks: Vec<Block>, now: u64) -> Result<bool> {
        if blocks.len() <= self.blocks.len() {
            return Ok(false);
        }
        let mut candidate = Self::new();
        for block in blocks {
            candidate.push(block, now, false)?;
        }
        candidate.store = self.store.clone();
        *self = candidate;
        self.save_all()?;
        Ok(true)
    }

    /// Serialized block = one torrent piece.
    pub fn piece(&self, index: u64) -> Option<Vec<u8>> {
        let block = self.block(index)?;
        serde_json::to_vec(block).ok()
    }

    /// Add a downloaded piece; only contiguous heights are accepted.
    pub fn add_piece(&mut self, index: u64, data: &[u8], now: u64) -> Result<()> {
        if index != self.height() + 1 {
            bail!("piece {index} is not the next block");
        }
        let block: Block = serde_json::from_slice(data).context("invalid piece payload")?;
        let expected = self.manifest().pieces.get(index as usize).copied();
        if let Some(hash) = expected
            && block.hash() != hash
        {
            bail!("piece hash mismatch");
        }
        self.push(block, now, true)
    }

    /// Build an unsigned mining template from valid mempool transactions.
    pub fn template(&self, miner: &str, mempool: &[Transaction], now: u64) -> Result<Block> {
        if !is_valid_address(miner) {
            bail!("miner address must be an svc1 address");
        }
        // Two blocks in the same second must still have increasing timestamps.
        let timestamp = now.max(self.tip().timestamp.saturating_add(1));
        let mut txs = vec![Transaction::coinbase(miner, self.height() + 1, timestamp)];
        let mut accounts = self.accounts.clone();
        let mut seen = HashSet::new();
        // Nonces are sequential per sender, so a higher-fee later nonce must
        // never jump ahead of an earlier one from the same account.
        let mut sorted: Vec<&Transaction> = mempool.iter().collect();
        sorted.sort_by(|a, b| {
            a.from
                .cmp(&b.from)
                .then(a.nonce.cmp(&b.nonce))
                .then(b.fee.cmp(&a.fee))
                .then(a.id_hex().cmp(&b.id_hex()))
        });
        for tx in sorted {
            if txs.len() >= MAX_BLOCKS_PER_TEMPLATE {
                break;
            }
            if !seen.insert(tx.id()) {
                continue;
            }
            if let Err(error) = check_transfer(tx) {
                tracing::debug!("skipping invalid mempool tx: {error:#}");
                continue;
            }
            let Some(account) = accounts.get(&tx.from) else {
                continue;
            };
            if tx.nonce != account.nonce || account.balance < tx.amount.saturating_add(tx.fee) {
                continue;
            }
            apply_transfer(&mut accounts, tx, miner);
            txs.push(tx.clone());
        }
        Ok(Block {
            index: self.height() + 1,
            previous_hash: self.tip().hash(),
            timestamp,
            bits: self.expected_bits(),
            nonce: 0,
            miner: miner.into(),
            transactions: txs,
        })
    }

    fn append_last(&self) -> Result<()> {
        use std::io::Write;
        let Some(path) = &self.store else {
            return Ok(());
        };
        let block = self.tip();
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)?;
        serde_json::to_writer(&mut file, block)?;
        file.write_all(b"\n")?;
        Ok(())
    }

    fn save_all(&self) -> Result<()> {
        let Some(path) = &self.store else {
            return Ok(());
        };
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut output = String::new();
        for block in &self.blocks {
            output.push_str(&serde_json::to_string(block)?);
            output.push('\n');
        }
        let temporary = path.with_extension("jsonl.tmp");
        fs::write(&temporary, output)?;
        fs::rename(&temporary, path)?;
        Ok(())
    }
}

impl Default for Chain {
    fn default() -> Self {
        Self::new()
    }
}

/// Validate a block against the current tip and account state; return the new state.
pub fn validate_block(
    block: &Block,
    previous: &Block,
    expected_bits: u8,
    accounts: &HashMap<String, Account>,
    now: u64,
) -> Result<HashMap<String, Account>> {
    if block.index != previous.index + 1 {
        return Err(ChainError::WrongHeight(block.index).into());
    }
    if block.previous_hash != previous.hash() {
        return Err(ChainError::WrongParent(block.index).into());
    }
    if block.bits != expected_bits {
        return Err(ChainError::WrongBits(block.index, block.bits, expected_bits).into());
    }
    if block.timestamp <= previous.timestamp || block.timestamp > now.saturating_add(120) {
        return Err(ChainError::BadTimestamp(block.index).into());
    }
    if !meets_difficulty(&block.hash(), block.bits) {
        return Err(ChainError::WeakPoW(block.index).into());
    }
    if !is_valid_address(&block.miner) {
        return Err(ChainError::Invalid(block.index, "invalid miner address".into()).into());
    }
    if block.transactions.is_empty() || !block.transactions[0].is_coinbase() {
        return Err(
            ChainError::Invalid(block.index, "first transaction must be coinbase".into()).into(),
        );
    }
    if block
        .transactions
        .iter()
        .skip(1)
        .any(Transaction::is_coinbase)
    {
        return Err(
            ChainError::Invalid(block.index, "multiple coinbase transactions".into()).into(),
        );
    }
    let coinbase = &block.transactions[0];
    if coinbase.to != block.miner
        || coinbase.amount != block_subsidy(block.index)
        || coinbase.fee != 0
        || coinbase.nonce != block.index
        || coinbase.timestamp != block.timestamp
    {
        return Err(
            ChainError::Invalid(block.index, "coinbase does not match block".into()).into(),
        );
    }

    let mut state = accounts.clone();
    credit(&mut state, &block.miner, block_subsidy(block.index));
    let mut seen = HashSet::new();
    for tx in block.transactions.iter().skip(1) {
        if !seen.insert(tx.id()) {
            return Err(ChainError::DuplicateTx(block.index).into());
        }
        check_transfer(tx).map_err(|error| ChainError::Invalid(block.index, error.to_string()))?;
        let account = state.get(&tx.from).cloned().unwrap_or_default();
        if tx.nonce != account.nonce {
            return Err(ChainError::Invalid(
                block.index,
                format!("nonce {} != {}", tx.nonce, account.nonce),
            )
            .into());
        }
        if account.balance < tx.amount.saturating_add(tx.fee) {
            return Err(ChainError::Invalid(block.index, "insufficient balance".into()).into());
        }
        apply_transfer(&mut state, tx, &block.miner);
    }
    Ok(state)
}

fn credit(accounts: &mut HashMap<String, Account>, address: &str, amount: u64) {
    // Receiving funds must not reset an account's send nonce.
    let account = accounts.get(address).cloned().unwrap_or_default();
    accounts.insert(
        address.into(),
        Account {
            balance: account.balance + amount,
            nonce: account.nonce,
        },
    );
}

fn apply_transfer(accounts: &mut HashMap<String, Account>, tx: &Transaction, miner: &str) {
    let from = accounts.get(&tx.from).cloned().unwrap_or_default();
    accounts.insert(
        tx.from.clone(),
        Account {
            balance: from.balance - tx.amount - tx.fee,
            nonce: from.nonce + 1,
        },
    );
    credit(accounts, &tx.to, tx.amount);
    // Fees reward the miner that verifies and includes the transfer. Every GUI
    // mines by default, so fee income follows work rather than a fixed address.
    credit(accounts, miner, tx.fee);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::tx::{COIN, auto_fee};
    use p521::ecdsa::{SigningKey, VerifyingKey};
    use rand::rngs::OsRng;

    fn signed_tx(
        key: &SigningKey,
        from: &str,
        to: &str,
        amount: u64,
        nonce: u64,
        timestamp: u64,
    ) -> Transaction {
        let mut tx = Transaction {
            from: from.into(),
            to: to.into(),
            amount,
            fee: 0,
            nonce,
            timestamp,
            public_key: String::new(),
            signature: String::new(),
        };
        let secret = hex::encode(key.to_bytes());
        tx.sign(&secret).unwrap();
        tx.fee = auto_fee(&tx);
        tx.sign(&secret).unwrap();
        tx
    }

    fn mine(mut block: Block) -> Block {
        while !meets_difficulty(&block.hash(), block.bits) {
            block.nonce += 1;
        }
        block
    }

    #[test]
    fn genesis_is_deterministic() {
        assert_eq!(Chain::genesis(), Chain::genesis());
        assert!(meets_difficulty(&Chain::genesis().hash(), GENESIS_BITS));
    }

    #[test]
    fn genesis_has_only_the_coinbase_subsidy() {
        let chain = Chain::new();
        assert_eq!(chain.blocks.len(), 1);
        assert_eq!(chain.accounts.len(), 1);
        assert_eq!(chain.accounts[&genesis_address()].balance, block_subsidy(0));
    }

    #[test]
    fn rejects_coinbase_with_wrong_subsidy() {
        let mut chain = Chain::new();
        let miner = genesis_address();
        let mut block = chain.template(&miner, &[], GENESIS_TIMESTAMP + 10).unwrap();
        // A miner cannot write an arbitrary amount into its own coinbase.
        block.transactions[0].amount += 1;
        let block = mine(block);
        assert!(chain.push(block, GENESIS_TIMESTAMP + 10, false).is_err());
    }

    #[test]
    fn valid_transfer_block_updates_balances() {
        let mut chain = Chain::new();
        let key = SigningKey::random(&mut OsRng);
        let address = crate::core::tx::address_from_public_key(&hex::encode(
            VerifyingKey::from(&key).to_encoded_point(true).as_bytes(),
        ))
        .unwrap();
        // Fund the test account directly (normally it would receive a coinbase).
        chain.accounts.insert(
            address.clone(),
            Account {
                balance: 10 * COIN,
                nonce: 0,
            },
        );
        let tx = signed_tx(
            &key,
            &address,
            &genesis_address(),
            COIN,
            0,
            GENESIS_TIMESTAMP + 10,
        );
        let fee = tx.fee;
        let template = chain
            .template(&genesis_address(), &[tx], GENESIS_TIMESTAMP + 10)
            .unwrap();
        let block = mine(template);
        chain.push(block, GENESIS_TIMESTAMP + 10, false).unwrap();
        assert_eq!(chain.height(), 1);
        assert_eq!(chain.accounts[&address].nonce, 1);
        assert_eq!(chain.accounts[&address].balance, 10 * COIN - COIN - fee);
    }

    #[test]
    fn transaction_fees_go_to_block_miner_not_creator() {
        let mut chain = Chain::new();
        let key = SigningKey::random(&mut OsRng);
        let address = crate::core::tx::address_from_public_key(&hex::encode(
            VerifyingKey::from(&key).to_encoded_point(true).as_bytes(),
        ))
        .unwrap();
        chain.accounts.insert(
            address.clone(),
            Account {
                balance: 10 * COIN,
                nonce: 0,
            },
        );
        let miner = genesis_address();
        let tx = signed_tx(&key, &address, &miner, COIN, 0, GENESIS_TIMESTAMP + 10);
        let fee = tx.fee;
        let template = chain
            .template(&miner, &[tx], GENESIS_TIMESTAMP + 10)
            .unwrap();
        let block = mine(template);
        assert_eq!(block.miner, miner);
        chain.push(block, GENESIS_TIMESTAMP + 10, false).unwrap();
        // The miner receives both coinbases plus this transfer's fee.
        assert_eq!(
            chain.accounts.get(&miner).unwrap().balance,
            2 * block_subsidy(0) + COIN + fee
        );
    }

    #[test]
    fn coinbase_to_sender_preserves_nonce() {
        let mut chain = Chain::new();
        let key = SigningKey::random(&mut OsRng);
        let address = crate::core::tx::address_from_public_key(&hex::encode(
            VerifyingKey::from(&key).to_encoded_point(true).as_bytes(),
        ))
        .unwrap();
        chain.accounts.insert(
            address.clone(),
            Account {
                balance: 10 * COIN,
                nonce: 3,
            },
        );
        let tx = signed_tx(
            &key,
            &address,
            &genesis_address(),
            COIN,
            3,
            GENESIS_TIMESTAMP + 10,
        );
        let template = chain
            .template(&address, &[tx], GENESIS_TIMESTAMP + 10)
            .unwrap();
        let block = mine(template);
        chain.push(block, GENESIS_TIMESTAMP + 10, false).unwrap();
        assert_eq!(chain.accounts[&address].nonce, 4);
    }

    #[test]
    fn rejects_weak_pow_and_wrong_bits() {
        let mut chain = Chain::new();
        let mut block = chain
            .template(&genesis_address(), &[], GENESIS_TIMESTAMP + 10)
            .unwrap();
        assert!(
            chain
                .push(block.clone(), GENESIS_TIMESTAMP + 10, false)
                .is_err()
        );
        block = mine(block);
        block.bits += 1;
        assert!(chain.push(block, GENESIS_TIMESTAMP + 10, false).is_err());
    }
}
