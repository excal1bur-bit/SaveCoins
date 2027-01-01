//! The SaveCoins blockchain: blocks, proof of work, account state and storage.
//!
//! This is a fresh chain. It never reads the old C# `chain.dat`.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::core::hash::{
    Hash, ZERO, from_hex, hash_hex, hash_vec_hex, leading_zero_bits, meets_target, sha512, to_hex,
};
use crate::core::merkle::{merkle_path, merkle_root};
use crate::core::tx::{
    Transaction, block_subsidy, check_transfer, genesis_address, is_valid_address,
};

pub const GENESIS_TIMESTAMP: u64 = 1_797_000_000;
/// Live network proof-of-work floor: 24 leading zero bits. The genesis block is
/// pre-mined at this target, and difficulty can never fall below it. At the
/// current CPU hash rate this is a healthy starting point; the retarget rule
/// then settles the chain on the five-minute block target.
pub const NETWORK_MIN_BITS: u16 = 24;
/// Consensus floor actually used by this build. Unit tests run with a low
/// target so the suite does not spend hours mining; release binaries always use
/// [`NETWORK_MIN_BITS`]. The proof-of-work predicate is independent of the bit
/// count, so this does not change the code path being tested.
#[cfg(not(test))]
pub const GENESIS_BITS: u16 = NETWORK_MIN_BITS;
#[cfg(test)]
pub const GENESIS_BITS: u16 = 8;
/// Easiest allowed target. Bitcoin calls this the proof-of-work limit.
#[cfg(not(test))]
pub const MIN_BITS: u16 = NETWORK_MIN_BITS;
#[cfg(test)]
pub const MIN_BITS: u16 = 8;
/// Retarget every 10 blocks so a young chain converges quickly. Bitcoin uses
/// 2016 because its 10-minute target makes that a two-week window; a fresh
/// chain with a handful of miners cannot wait that long.
pub const RETARGET_INTERVAL: u64 = 10;
/// Target time between blocks. Five minutes matches Bitcoin's cadence while a
/// 420,000-block halving interval still spans roughly four years.
pub const TARGET_BLOCK_SECONDS: u64 = 300;
/// Timestamp span covered by one retarget window: 10 blocks contain 9 gaps.
/// At the five-minute block target this is 2700 seconds.
pub const TARGET_EPOCH_SECONDS: u64 = TARGET_BLOCK_SECONDS * (RETARGET_INTERVAL - 1);
/// Nonce that gives the protocol-5 genesis block 24 leading zero bits with
/// the transaction-root commitment in its header. Keeping it fixed makes chain
/// construction instant instead of mining on every startup.
const GENESIS_NONCE: u64 = 13_907_518;
/// Nonce for the easier test-only target. The nonce is part of the hashed
/// header, so a different target needs its own solution.
#[cfg(test)]
const TEST_GENESIS_NONCE: u64 = 24;
pub const MAX_BLOCKS_PER_TEMPLATE: usize = 1_000;

/// Median-past-time becomes consensus-enforced at this height. The value is
/// above the last pre-v5 block, so replaying the retired chain is unaffected;
/// every node that starts from the new v5 genesis applies it to block 12 and
/// later. MTP prevents a miner from dragging timestamps arbitrarily far into
/// the future to manipulate the 10-block retarget window.
pub const MTP_ACTIVATION_HEIGHT: u64 = 12;
pub const MTP_WINDOW: usize = 11;

/// Frozen weak-subjectivity checkpoints. Genesis is hardcoded in every node;
/// later checkpoints are added by signed releases when the chain is long
/// enough that a rewrite of those heights is economically implausible. A
/// checkpoint mismatch is rejected even if the competing chain has more work.
pub const CHECKPOINTS: &[(u64, &str)] = &[(
    0,
    "0000008f08d55db5182576509f9df27ea7d6086bc797fb378320f476b019e4f905d66cc717393fbfed25ff5ecb334dce1ad37bfaa6386354080b964132564191",
)];

/// The easiest target the network accepts (`2^(512-bits) - 1`). This is the
/// equivalent of Bitcoin's `pow_limit`: difficulty may fall back to it but
/// never below it.
pub fn pow_limit() -> Hash {
    target_from_bits(MIN_BITS)
}

/// Convert an integer leading-zero-bit difficulty to a 64-byte target.
///
/// Bits are measured against the 512-bit SHA-512 digest, so `bits = 8` gives
/// `2^504 - 1`. There is deliberately no upper cap: `bits` may grow all the
/// way to 512 as hashpower increases.
pub fn target_from_bits(bits: u16) -> Hash {
    let bits = bits.min(512);
    if bits == 0 {
        return [0xFF; 64];
    }
    let value_bits = 512 - bits as usize;
    let mut target = [0u8; 64];
    let full_bytes = value_bits / 8;
    let remainder = value_bits % 8;
    for i in 0..full_bytes {
        target[63 - i] = 0xFF;
    }
    if remainder > 0 {
        target[63 - full_bytes] = (1u8 << remainder) - 1;
    }
    // A zero target would make every hash invalid, so keep the smallest
    // positive target instead.
    if target == ZERO {
        target[63] = 1;
    }
    target
}

/// Display difficulty as the number of leading zero bits implied by a target.
pub fn difficulty_bits(target: &Hash) -> u16 {
    leading_zero_bits(target)
}

/// Bitcoin-style relative difficulty: the easiest target divided by this one.
/// Unlike the integer `bits` display, this changes continuously within a bit.
pub fn difficulty(target: &Hash) -> f64 {
    target_to_f64(&pow_limit()) / target_to_f64(target)
}

fn target_to_f64(target: &Hash) -> f64 {
    let Some(index) = target.iter().position(|byte| *byte != 0) else {
        return 0.0;
    };
    let take = (64 - index).min(7);
    let mut mantissa = 0.0f64;
    for byte in &target[index..index + take] {
        mantissa = mantissa * 256.0 + *byte as f64;
    }
    mantissa * 256f64.powi((64 - index - take) as i32)
}

/// Multiply a big-endian target by `multiplier` and divide by `divisor`,
/// without needing a big-integer dependency. Retarget multipliers are small
/// (at most 4x the span), so a 72-byte scratch buffer is enough.
pub(crate) fn adjust_target(target: &Hash, multiplier: u64, divisor: u64) -> Hash {
    let mut wide = [0u8; 72];
    let mut carry = 0u128;
    for i in (0..64).rev() {
        let value = target[i] as u128 * multiplier as u128 + carry;
        wide[i + 8] = (value & 0xFF) as u8;
        carry = value >> 8;
    }
    let mut position = 7usize;
    while carry > 0 {
        wide[position] = (carry & 0xFF) as u8;
        carry >>= 8;
        if position == 0 {
            break;
        }
        position -= 1;
    }

    let mut quotient = [0u8; 72];
    let mut remainder = 0u128;
    for (i, byte) in wide.iter().enumerate() {
        let value = (remainder << 8) | *byte as u128;
        quotient[i] = (value / divisor as u128) as u8;
        remainder = value % divisor as u128;
    }
    let mut adjusted = [0u8; 64];
    adjusted.copy_from_slice(&quotient[8..72]);
    if adjusted == ZERO {
        adjusted[63] = 1;
    }
    adjusted
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Block {
    pub index: u64,
    #[serde(with = "hash_hex")]
    pub previous_hash: Hash,
    pub timestamp: u64,
    /// Big-endian proof-of-work target. Serialized as hex on the wire.
    #[serde(with = "hash_hex")]
    pub target: Hash,
    pub nonce: u64,
    pub miner: String,
    /// Merkle root of the ordered transaction ids. It is committed in the
    /// block hash so light clients can prove transaction inclusion without
    /// downloading every transaction in the block.
    #[serde(with = "hash_hex")]
    pub tx_root: Hash,
    pub transactions: Vec<Transaction>,
}

impl Block {
    /// Ordered transaction ids committed by this block.
    pub fn txids(&self) -> Vec<Hash> {
        self.transactions.iter().map(Transaction::id).collect()
    }

    /// Canonical transaction-id Merkle root. Odd counts duplicate the last leaf.
    pub fn computed_tx_root(&self) -> Hash {
        merkle_root(&self.txids())
    }

    /// Fill in the transaction root after building a template.
    pub fn with_tx_root(mut self) -> Self {
        self.tx_root = self.computed_tx_root();
        self
    }

    /// Merkle authentication path for transaction `index`.
    pub fn tx_path(&self, index: usize) -> Vec<Hash> {
        merkle_path(&self.txids(), index)
    }

    pub fn canonical(&self) -> Vec<u8> {
        let txids: Vec<String> = self.transactions.iter().map(Transaction::id_hex).collect();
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
    #[error("unexpected difficulty target at block {0}")]
    WrongTarget(u64),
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
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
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
    /// Cumulative proof of work advertised by this chain. It lets peers see
    /// that a shorter chain can still be heavier. Receivers recompute it while
    /// validating blocks before switching chains.
    #[serde(default)]
    pub work: f64,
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
            work: chain.total_work(),
        }
    }

    /// Verify that a piece hash is part of this swarm and return its index.
    pub fn piece_index(&self, hash: &Hash) -> Option<u64> {
        self.pieces
            .iter()
            .position(|piece| piece == hash)
            .map(|i| i as u64)
    }

    /// Reject malformed manifests before they can steer a download. The work
    /// figure is advisory; a peer may only compare it, never trust a block on
    /// its word.
    pub fn is_consistent(&self) -> bool {
        self.pieces.len() as u64 == self.height.saturating_add(1)
            && self.pieces.first() == Some(&self.genesis)
            && self.pieces.last() == Some(&self.tip)
            && merkle_root(&self.pieces) == self.infohash
            && self.work.is_finite()
            && self.work >= 0.0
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
        Self::genesis_with_bits(GENESIS_BITS)
    }

    /// Build the genesis block for a given floor. Each nonce is bound to the
    /// canonical header, including `tx_root`, so test and live targets need
    /// separate solutions.
    fn genesis_with_bits(bits: u16) -> Block {
        let miner = genesis_address();
        let coinbase = Transaction::coinbase(&miner, 0, GENESIS_TIMESTAMP);
        let mut block = Block {
            index: 0,
            previous_hash: ZERO,
            timestamp: GENESIS_TIMESTAMP,
            target: target_from_bits(bits),
            nonce: GENESIS_NONCE,
            miner,
            tx_root: ZERO,
            transactions: vec![coinbase],
        };
        block.tx_root = block.computed_tx_root();
        #[cfg(test)]
        if bits < NETWORK_MIN_BITS {
            block.nonce = TEST_GENESIS_NONCE;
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

    /// Expected number of hashes needed to find one block at `target`.
    ///
    /// Bitcoin compares accumulated work rather than block count. Using `f64`
    /// is enough here: one additional block contributes roughly `2^504` work to
    /// sums around `10^157`, far above the ~15 significant digits available.
    pub fn work(target: &Hash) -> f64 {
        let target = target_to_f64(target);
        if target <= 0.0 {
            0.0
        } else {
            2f64.powi(512) / (target + 1.0)
        }
    }

    /// Cumulative proof of work of every block in this chain.
    pub fn total_work(&self) -> f64 {
        self.blocks
            .iter()
            .map(|block| Self::work(&block.target))
            .sum()
    }

    /// Proof-of-work target for the *next* block.
    ///
    /// This follows Bitcoin's retarget rule: compare the time actually taken
    /// for the last interval with the target span, clamp the ratio to 4x in
    /// either direction, and scale the target by that ratio. The result is
    /// capped only at the easy end (`pow_limit`); there is no maximum
    /// difficulty, so hashpower growth keeps raising it indefinitely.
    pub fn expected_target(&self) -> Hash {
        let history = self
            .blocks
            .iter()
            .map(|block| (block.timestamp, block.target))
            .collect::<Vec<_>>();
        expected_target_from(&history)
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
        let expected_target = self.expected_target();
        let next_accounts = validate_block(
            &block,
            &previous,
            &expected_target,
            &self.accounts,
            now,
            &self.blocks,
        )?;
        if let Some(expected) = checkpoint_hash(block.index)
            && block.hash() != expected
        {
            return Err(ChainError::Invalid(block.index, "checkpoint mismatch".into()).into());
        }
        self.accounts = next_accounts;
        self.blocks.push(block);
        if persist {
            self.append_last()?;
        }
        Ok(())
    }

    /// Replace our chain with a heavier valid chain (Bitcoin-style fork
    /// choice). Equal-work forks are broken deterministically by the lower tip
    /// hash so two nodes cannot remain split at the same height.
    pub fn replace(&mut self, blocks: Vec<Block>, now: u64) -> Result<bool> {
        let candidate_work: f64 = blocks.iter().map(|block| Self::work(&block.target)).sum();
        let local_work = self.total_work();
        let tie_break = blocks.len() == self.blocks.len()
            && blocks.last().map(Block::hash) < self.blocks.last().map(Block::hash);
        if !(candidate_work > local_work || (candidate_work == local_work && tie_break)) {
            return Ok(false);
        }
        let mut candidate = Self::new();
        if blocks.first().map(Block::hash) != Some(candidate.blocks[0].hash()) {
            bail!("candidate chain does not share our genesis block");
        }
        for block in blocks.into_iter().skip(1) {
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
        // Nonces are sequential per sender, so a higher-fee-rate later nonce
        // must never jump ahead of an earlier one from the same account.
        // Within the same sender/nonce, prefer higher fee rate (Bitcoin-style).
        let mut sorted: Vec<&Transaction> = mempool.iter().collect();
        sorted.sort_by(|a, b| {
            a.from
                .cmp(&b.from)
                .then(a.nonce.cmp(&b.nonce))
                .then(crate::core::tx::feerate_per_kvb(b).cmp(&crate::core::tx::feerate_per_kvb(a)))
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
            target: self.expected_target(),
            nonce: 0,
            miner: miner.into(),
            tx_root: ZERO,
            transactions: txs,
        }
        .with_tx_root())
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

/// Retarget rule shared by full nodes and light clients. `history` contains
/// `(timestamp, target)` pairs for blocks up to and including the parent.
pub fn expected_target_from(history: &[(u64, Hash)]) -> Hash {
    let Some((_, last_target)) = history.last() else {
        return pow_limit();
    };
    let next = history.len() as u64;
    if !next.is_multiple_of(RETARGET_INTERVAL) || history.len() < RETARGET_INTERVAL as usize {
        return *last_target;
    }
    let (previous_time, _) = history[history.len() - RETARGET_INTERVAL as usize];
    let (last_time, _) = history[history.len() - 1];
    let actual = last_time.saturating_sub(previous_time).max(1);
    let clamped = actual.clamp(TARGET_EPOCH_SECONDS / 4, TARGET_EPOCH_SECONDS * 4);
    adjust_target(last_target, clamped, TARGET_EPOCH_SECONDS).min(pow_limit())
}

/// Median of the previous eleven timestamps, or `None` before the window fills.
pub fn median_past_time(history: &[Block]) -> Option<u64> {
    if history.len() < MTP_WINDOW {
        return None;
    }
    let mut times: Vec<u64> = history[history.len() - MTP_WINDOW..]
        .iter()
        .map(|block| block.timestamp)
        .collect();
    times.sort_unstable();
    Some(times[MTP_WINDOW / 2])
}

/// Frozen checkpoint hash for a height, if one is defined in this build.
pub fn checkpoint_hash(height: u64) -> Option<Hash> {
    CHECKPOINTS
        .iter()
        .find(|(checkpoint_height, _)| *checkpoint_height == height)
        .and_then(|(_, hash)| from_hex(hash).ok())
}

/// Validate a block against the current tip and account state; return the new state.
pub fn validate_block(
    block: &Block,
    previous: &Block,
    expected_target: &Hash,
    accounts: &HashMap<String, Account>,
    now: u64,
    history: &[Block],
) -> Result<HashMap<String, Account>> {
    if block.index != previous.index + 1 {
        return Err(ChainError::WrongHeight(block.index).into());
    }
    if block.previous_hash != previous.hash() {
        return Err(ChainError::WrongParent(block.index).into());
    }
    if &block.target != expected_target {
        return Err(ChainError::WrongTarget(block.index).into());
    }
    if block.timestamp <= previous.timestamp || block.timestamp > now.saturating_add(120) {
        return Err(ChainError::BadTimestamp(block.index).into());
    }
    // Median-past-time stops a miner from using an extreme timestamp to steer
    // the next retarget. It activates above the retired chain and is checked
    // against the previous eleven blocks rather than local wall time.
    if block.index >= MTP_ACTIVATION_HEIGHT
        && median_past_time(history).is_none_or(|median| block.timestamp <= median)
    {
        return Err(ChainError::BadTimestamp(block.index).into());
    }
    if !meets_target(&block.hash(), &block.target) {
        return Err(ChainError::WeakPoW(block.index).into());
    }
    if block.tx_root != block.computed_tx_root() {
        return Err(
            ChainError::Invalid(block.index, "transaction Merkle root mismatch".into()).into(),
        );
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
        while !meets_target(&block.hash(), &block.target) {
            block.nonce += 1;
        }
        block
    }

    #[test]
    fn genesis_is_deterministic() {
        assert_eq!(Chain::genesis(), Chain::genesis());
        assert!(meets_target(&Chain::genesis().hash(), &pow_limit()));
    }

    #[test]
    fn live_genesis_meets_the_24_bit_network_floor() {
        let genesis = Chain::genesis_with_bits(NETWORK_MIN_BITS);
        assert_eq!(difficulty_bits(&genesis.target), NETWORK_MIN_BITS);
        assert!(meets_target(&genesis.hash(), &genesis.target));
        assert_eq!(
            crate::core::hash::to_hex(&genesis.hash()),
            crate::core::hash::to_hex(&checkpoint_hash(0).unwrap())
        );
    }

    #[test]
    fn target_bits_round_trip_without_a_cap() {
        assert_eq!(difficulty_bits(&target_from_bits(8)), 8);
        assert_eq!(difficulty_bits(&target_from_bits(24)), 24);
        assert_eq!(difficulty_bits(&target_from_bits(80)), 80);
        // Well beyond the old 24-bit ceiling.
        assert!(target_from_bits(80) < target_from_bits(24));
        // Relative difficulty doubles for every extra leading zero bit.
        assert!((difficulty(&pow_limit()) - 1.0).abs() < 0.001);
        assert!((difficulty(&target_from_bits(24)) - 65_536.0).abs() < 1.0);
        assert!(difficulty(&target_from_bits(80)) > difficulty(&target_from_bits(24)));
    }

    #[test]
    fn fast_blocks_raise_difficulty_at_each_retarget() {
        let mut chain = Chain::new();
        for index in 1..=20 {
            let now = GENESIS_TIMESTAMP + index;
            let block = chain.template(&genesis_address(), &[], now).unwrap();
            chain.push(mine(block), now, false).unwrap();
        }
        // Two fast 10-block intervals, each limited to a 4x increase.
        assert_eq!(difficulty_bits(&chain.tip().target), 12);
        assert_eq!(difficulty_bits(&chain.expected_target()), 12);
    }

    #[test]
    fn replace_switches_to_a_heavier_divergent_chain() {
        let mut local = Chain::new();
        let first = local
            .template(&genesis_address(), &[], GENESIS_TIMESTAMP + 1)
            .unwrap();
        local
            .push(mine(first), GENESIS_TIMESTAMP + 1, false)
            .unwrap();

        let mut heavier = Chain::new();
        for offset in 1..=2 {
            let timestamp = GENESIS_TIMESTAMP + 10 + offset;
            let block = heavier
                .template(&genesis_address(), &[], timestamp)
                .unwrap();
            heavier.push(mine(block), timestamp, false).unwrap();
        }

        assert!(
            local
                .replace(heavier.blocks.clone(), GENESIS_TIMESTAMP + 20)
                .unwrap()
        );
        assert_eq!(local.tip().hash(), heavier.tip().hash());

        // The abandoned one-block branch cannot replace the heavier chain.
        let old = Chain::new();
        assert!(
            !local
                .replace(old.blocks.clone(), GENESIS_TIMESTAMP + 20)
                .unwrap()
        );
    }

    #[test]
    fn retarget_follows_the_bitcoin_ratio_and_clamps_to_four_times() {
        let target = target_from_bits(20);
        let span = TARGET_EPOCH_SECONDS;
        // On target: unchanged.
        assert_eq!(adjust_target(&target, span, span), target);
        // Four times too fast: 4x harder (two more leading zero bits).
        assert_eq!(difficulty_bits(&adjust_target(&target, span / 4, span)), 22);
        // Four times too slow: 4x easier, but never easier than the pow limit.
        assert_eq!(difficulty_bits(&adjust_target(&target, span * 4, span)), 18);
        let easiest = pow_limit();
        assert_eq!(
            adjust_target(&easiest, span * 4, span).min(easiest),
            easiest
        );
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
        block.target = target_from_bits(9);
        assert!(chain.push(block, GENESIS_TIMESTAMP + 10, false).is_err());
    }

    #[test]
    fn median_past_time_rejects_stale_timestamps_after_activation() {
        let mut chain = Chain::new();
        let mut timestamp = GENESIS_TIMESTAMP;
        for _ in 1..=MTP_ACTIVATION_HEIGHT + 1 {
            timestamp += 300;
            let template = chain.template(&genesis_address(), &[], timestamp).unwrap();
            chain.push(mine(template), timestamp, false).unwrap();
        }
        assert_eq!(chain.height(), MTP_ACTIVATION_HEIGHT + 1);
        assert!(
            median_past_time(&chain.blocks)
                .is_some_and(|median| median == GENESIS_TIMESTAMP + 300 * 8)
        );
        let stale = chain
            .template(&genesis_address(), &[], GENESIS_TIMESTAMP + 1)
            .unwrap();
        assert!(
            chain
                .push(mine(stale), GENESIS_TIMESTAMP + 1, false)
                .is_err()
        );
    }

    #[test]
    fn block_with_mismatched_tx_root_is_rejected() {
        let mut chain = Chain::new();
        let timestamp = GENESIS_TIMESTAMP + 10;
        let mut block = mine(chain.template(&genesis_address(), &[], timestamp).unwrap());
        block.tx_root = ZERO;
        assert!(chain.push(block, timestamp, false).is_err());
    }
}
