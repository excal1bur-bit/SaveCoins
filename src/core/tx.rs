//! Account-based transactions with P-521 signatures over full SHA-512 digests.

use anyhow::{Context, Result, anyhow, bail};
use p521::ecdsa::signature::hazmat::{PrehashSigner, PrehashVerifier};
use p521::ecdsa::{Signature, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};

use crate::core::hash::{Hash, sha512, to_hex};

/// Network domain separator. Changing it creates a different, incompatible chain.
pub const NETWORK: &str = "svc-v2";
/// Smallest unit: 1 SVC = 100_000_000 units.
pub const COIN: u64 = 100_000_000;
/// Initial subsidy. 50 SVC, same starting reward as Bitcoin.
pub const INITIAL_SUBSIDY: u64 = 50 * COIN;
/// Halving interval. Doubled from Bitcoin's 210,000 to 420,000 blocks so the
/// 50 SVC initial subsidy reaches a 42,000,000 SVC hard cap:
/// 50 * 420,000 * 2 = 42,000,000.
pub const HALVING_INTERVAL: u64 = 420_000;
/// Hard supply cap: 42 million SVC, twice Bitcoin's 21 million.
pub const MAX_SUPPLY: u64 = 42_000_000 * COIN;
pub const COINBASE: &str = "COINBASE";

/// Nominal subsidy for one halving epoch, before the supply-cap correction.
fn epoch_subsidy(epoch: u64) -> u64 {
    if epoch >= u64::BITS as u64 {
        0
    } else {
        INITIAL_SUBSIDY >> epoch
    }
}

/// Nominal subsidy emitted by every block before `epoch`.
fn emitted_before_epoch(epoch: u64) -> u64 {
    (0..epoch)
        .map(|e| epoch_subsidy(e).saturating_mul(HALVING_INTERVAL))
        .fold(0u64, u64::saturating_add)
}

/// Bitcoin-style block subsidy: `INITIAL_SUBSIDY` halved every `HALVING_INTERVAL`.
/// Transaction fees are credited to the block miner in addition to the subsidy
/// and never reduce it.
///
/// The nominal schedule sums to slightly less than [`MAX_SUPPLY`] because each
/// integer halving truncates. The final emitting epoch spreads that remainder
/// over its blocks, so total issuance lands exactly on the 42,000,000 SVC cap.
pub fn block_subsidy(height: u64) -> u64 {
    let epoch = height / HALVING_INTERVAL;
    let nominal = epoch_subsidy(epoch);
    if nominal == 0 {
        return 0;
    }
    // This is the last epoch that emits anything: distribute the rounding
    // remainder instead of leaving a few thousand base units unminted.
    if epoch_subsidy(epoch + 1) == 0 {
        let remaining = MAX_SUPPLY.saturating_sub(emitted_before_epoch(epoch));
        let per_block = remaining / HALVING_INTERVAL;
        let first_block_extra = if height.is_multiple_of(HALVING_INTERVAL) {
            remaining % HALVING_INTERVAL
        } else {
            0
        };
        return per_block.saturating_add(first_block_extra);
    }
    nominal
}
/// Minimum relay fee rate, in base units per 1000 bytes (Bitcoin "sat/kvB"
/// style). 100 = 0.1 base unit/byte, matching Bitcoin Core's low default relay
/// floor. Rates are integer base-units-per-kvB so sub-1-per-byte floors are
/// exact without floating point.
pub const MIN_RELAY_FEE_RATE_PER_KVB: u64 = 100;
/// Backward-compatible name: interpreted as base units per kilobyte (not per
/// byte). Kept for RPC/status field stability.
pub const FEE_RATE_PER_BYTE: u64 = MIN_RELAY_FEE_RATE_PER_KVB;

/// Compact P-521 ECDSA signature size. The signature is excluded from the
/// canonical signing payload, but it still occupies space in the transaction,
/// so it is included when estimating the fee.
pub const SIGNATURE_BYTES: u64 = 132;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Transaction {
    pub from: String,
    pub to: String,
    pub amount: u64,
    pub fee: u64,
    pub nonce: u64,
    pub timestamp: u64,
    /// Compressed SEC1 encoded P-521 public key (empty for coinbase).
    pub public_key: String,
    /// Compact ECDSA signature in hex (empty for coinbase).
    pub signature: String,
}

impl Transaction {
    pub fn coinbase(miner: &str, height: u64, timestamp: u64) -> Self {
        Self {
            from: COINBASE.into(),
            to: miner.into(),
            amount: block_subsidy(height),
            fee: 0,
            nonce: height,
            timestamp,
            public_key: String::new(),
            signature: String::new(),
        }
    }

    pub fn is_coinbase(&self) -> bool {
        self.from == COINBASE
    }

    /// Canonical byte representation used for the transaction id and signature.
    /// The signature is deliberately excluded.
    pub fn canonical(&self) -> Vec<u8> {
        format!(
            "{}|{}|{}|{}|{}|{}|{}|{}",
            NETWORK,
            self.from,
            self.to,
            self.amount,
            self.fee,
            self.nonce,
            self.timestamp,
            self.public_key
        )
        .into_bytes()
    }

    pub fn id(&self) -> Hash {
        sha512(&self.canonical())
    }

    pub fn id_hex(&self) -> String {
        to_hex(&self.id())
    }

    /// P-521 permits the full 64-byte SHA-512 digest without truncation.
    fn signing_prehash(&self) -> [u8; 64] {
        let mut payload = b"SVC-SIGN-v2|".to_vec();
        payload.extend_from_slice(&self.canonical());
        sha512(&payload)
    }

    /// Sign this transaction with a hex-encoded P-521 private scalar.
    pub fn sign(&mut self, private_key_hex: &str) -> Result<()> {
        let secret = hex::decode(private_key_hex.trim()).context("invalid private key hex")?;
        let key = SigningKey::from_slice(&secret).context("invalid P-521 private key")?;
        // The public key is part of the signed canonical payload, so set it first.
        self.public_key = hex::encode(VerifyingKey::from(&key).to_encoded_point(true).as_bytes());
        let signature: Signature = key
            .sign_prehash(&self.signing_prehash())
            .context("could not sign transaction")?;
        self.signature = hex::encode(signature.to_bytes());
        Ok(())
    }

    pub fn verify_signature(&self) -> Result<()> {
        if self.is_coinbase() {
            if !self.signature.is_empty() || !self.public_key.is_empty() {
                bail!("coinbase must not carry a signature");
            }
            return Ok(());
        }
        let public = hex::decode(&self.public_key).context("invalid public key hex")?;
        let key = VerifyingKey::from_sec1_bytes(&public).context("invalid P-521 public key")?;
        let raw = hex::decode(&self.signature).context("invalid signature hex")?;
        let signature = Signature::from_slice(&raw).context("invalid ECDSA signature")?;
        key.verify_prehash(&self.signing_prehash(), &signature)
            .context("transaction signature does not match")?;
        Ok(())
    }
}

/// Address = `svc1` + hex(SHA-512(compressed public key)).
pub fn address_from_public_key(public_key_hex: &str) -> Result<String> {
    let bytes = hex::decode(public_key_hex).context("invalid public key hex")?;
    let key = VerifyingKey::from_sec1_bytes(&bytes).context("invalid P-521 public key")?;
    let compressed = key.to_encoded_point(true);
    Ok(format!("svc1{}", to_hex(&sha512(compressed.as_bytes()))))
}

pub fn is_valid_address(address: &str) -> bool {
    let Some(hex_part) = address.strip_prefix("svc1") else {
        return false;
    };
    hex_part.len() == 128
        && hex_part
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

pub fn genesis_address() -> String {
    format!("svc1{}", to_hex(&sha512(b"svc-v2/genesis")))
}

/// Serialized transaction size used for Bitcoin-style fee estimation: the
/// canonical payload plus the compact signature. `fee` is part of the canonical
/// payload, so callers that do not know the final fee should use [`fee_for_tx`].
pub fn serialized_size(tx: &Transaction) -> u64 {
    (tx.canonical().len() as u64).saturating_add(SIGNATURE_BYTES)
}

/// Fee for a serialized size at a given rate (base units per 1000 bytes),
/// rounding up so the paid rate is never below the requested rate.
pub fn fee_for_size(size_bytes: u64, rate_per_kvb: u64) -> u64 {
    size_bytes.saturating_mul(rate_per_kvb).saturating_add(999) / 1000
}

/// Minimum relay/consensus fee for a transaction at the base relay floor
/// (0.1 base unit/byte = 100 base units/kvB, Bitcoin-style). Because the fee
/// field is part of the serialized transaction, iterate until the fee covers
/// its own encoding.
pub fn min_fee_for_tx(tx: &Transaction) -> u64 {
    fee_for_rate(tx, MIN_RELAY_FEE_RATE_PER_KVB)
}

/// Fee for a transaction at `rate_per_kvb` (base units per 1000 bytes).
pub fn fee_for_rate(tx: &Transaction, rate_per_kvb: u64) -> u64 {
    if tx.amount == 0 {
        return 0;
    }
    let rate = rate_per_kvb.max(MIN_RELAY_FEE_RATE_PER_KVB);
    let mut fee = fee_for_size(serialized_size(tx), rate).max(1);
    for _ in 0..8 {
        let mut probe = tx.clone();
        probe.fee = fee;
        let required = fee_for_size(serialized_size(&probe), rate).max(1);
        if required == fee {
            break;
        }
        fee = required;
    }
    fee
}

/// Recommended fee at the minimum relay rate. Kept for backward-compatible
/// callers; prefer `fee_for_rate` / node fee estimation for congestion-aware
/// quotes.
pub fn auto_fee(tx: &Transaction) -> u64 {
    min_fee_for_tx(tx)
}

/// Consensus minimum. Lowered to the 0.1-sat/vbyte-equivalent relay floor so
/// low-fee transactions remain valid while keeping spam resistance.
pub fn minimum_fee(tx: &Transaction) -> u64 {
    min_fee_for_tx(tx)
}

/// Effective fee rate in base units per 1000 bytes (sat/kvB style).
pub fn feerate_per_kvb(tx: &Transaction) -> u64 {
    let size = serialized_size(tx).max(1);
    tx.fee.saturating_mul(1000) / size
}

/// Policy target block size used for congestion fee estimation (bytes).
/// This is a node policy constant, not consensus.
pub const TARGET_BLOCK_BYTES: u64 = 1_000_000;

/// Estimate a congestion-based fee rate (base units per 1000 bytes), Bitcoin-style:
/// pick the lowest fee rate that would still make it into one of the next
/// `target_blocks` blocks given current mempool congestion, but never below the
/// 0.1-sat/vbyte relay floor.
pub fn estimate_feerate_per_kvb(mempool: &[Transaction], target_blocks: u64) -> u64 {
    let target_blocks = target_blocks.max(1);
    let mut rates: Vec<(u64, u64)> = mempool
        .iter()
        .map(|tx| (feerate_per_kvb(tx), serialized_size(tx)))
        .collect();
    // Highest fee rate first, like block template selection.
    rates.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    let capacity = TARGET_BLOCK_BYTES.saturating_mul(target_blocks);
    let mut used: u64 = 0;
    let mut needed = MIN_RELAY_FEE_RATE_PER_KVB;
    for (rate, size) in rates {
        if used.saturating_add(size) > capacity {
            // This tx would not fit in the target window at current congestion;
            // a tx must beat this rate tier to be preferred.
            needed = rate.saturating_add(1).max(needed);
            break;
        }
        used = used.saturating_add(size);
        needed = MIN_RELAY_FEE_RATE_PER_KVB;
    }
    // If mempool already fills/exceeds the target window, bump above the
    // lowest included rate.
    if used >= capacity
        && let Some((rate, _)) = mempool
            .iter()
            .map(|tx| (feerate_per_kvb(tx), serialized_size(tx)))
            .min_by_key(|(rate, _)| *rate)
    {
        needed = needed.max(rate.saturating_add(1));
    }
    needed.max(MIN_RELAY_FEE_RATE_PER_KVB)
}

/// Recommended fee for `tx` given mempool congestion and confirmation target.
pub fn estimate_fee_for_tx(tx: &Transaction, mempool: &[Transaction], target_blocks: u64) -> u64 {
    let rate = estimate_feerate_per_kvb(mempool, target_blocks);
    fee_for_rate(tx, rate)
}

pub fn check_transfer(tx: &Transaction) -> Result<()> {
    if !is_valid_address(&tx.from) || !is_valid_address(&tx.to) {
        return Err(anyhow!("invalid sender or recipient address"));
    }
    if tx.amount == 0 {
        bail!("transfer amount must be positive");
    }
    if tx.fee < minimum_fee(tx) {
        bail!("fee below minimum relay fee");
    }
    if address_from_public_key(&tx.public_key)? != tx.from {
        bail!("public key does not match sender address");
    }
    tx.verify_signature()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use p521::ecdsa::SigningKey;
    use rand::rngs::OsRng;

    fn fee_test_tx(amount: u64) -> Transaction {
        Transaction {
            from: genesis_address(),
            to: genesis_address(),
            amount,
            fee: 0,
            nonce: 0,
            timestamp: 1_700_000_000,
            public_key: "a".repeat(134),
            signature: String::new(),
        }
    }

    #[test]
    fn auto_fee_is_size_based_and_charged_only_for_nonzero_transfers() {
        assert_eq!(auto_fee(&fee_test_tx(0)), 0);

        let tx = fee_test_tx(1);
        let fee = auto_fee(&tx);
        let mut probe = tx.clone();
        probe.fee = fee;
        // 0.1 sat/vbyte floor => 100 base units per 1000 bytes (rounded up).
        assert_eq!(
            fee,
            fee_for_size(serialized_size(&probe), MIN_RELAY_FEE_RATE_PER_KVB)
        );
        assert!(fee >= 1);
        assert!(fee < 2_000);

        // Larger amounts only add a few decimal digits, so the fee stays tiny
        // instead of scaling with the transferred value.
        let big = fee_test_tx(u64::MAX);
        assert!(auto_fee(&big) >= fee);
        assert!(auto_fee(&big) < fee + 20);

        assert_eq!(MIN_RELAY_FEE_RATE_PER_KVB, 100);
        assert!(is_valid_address(&genesis_address()));
    }

    #[test]
    fn congestion_estimator_raises_fee_when_mempool_is_full() {
        let tx = fee_test_tx(1);
        let base = estimate_fee_for_tx(&tx, &[], 1);
        let min = min_fee_for_tx(&tx);
        assert_eq!(base, min);

        // Fill target block capacity with high-fee txs to force a bump.
        let mut congested = Vec::new();
        let mut high = fee_test_tx(1);
        high.fee = 5_000; // high feerate
        // enough txs to exceed TARGET_BLOCK_BYTES
        let count = (TARGET_BLOCK_BYTES / serialized_size(&high)) + 2;
        for _ in 0..count {
            congested.push(high.clone());
        }
        let bumped = estimate_fee_for_tx(&tx, &congested, 1);
        assert!(bumped > min);
    }

    #[test]
    fn subsidy_follows_halving_schedule_for_42m_cap() {
        assert_eq!(INITIAL_SUBSIDY, 50 * COIN);
        assert_eq!(HALVING_INTERVAL, 420_000);
        assert_eq!(block_subsidy(0), 50 * COIN);
        assert_eq!(block_subsidy(HALVING_INTERVAL - 1), 50 * COIN);
        assert_eq!(block_subsidy(HALVING_INTERVAL), 25 * COIN);
        assert_eq!(block_subsidy(2 * HALVING_INTERVAL), 12 * COIN + 50_000_000);
        assert_eq!(block_subsidy(64 * HALVING_INTERVAL), 0);
    }

    #[test]
    fn total_emission_is_exactly_42_million_coins() {
        assert_eq!(MAX_SUPPLY, 42_000_000 * COIN);
        let last_epoch = (0u64..u64::BITS as u64)
            .find(|epoch| epoch_subsidy(epoch + 1) == 0)
            .expect("the subsidy eventually reaches zero");
        let total: u64 = (0..=last_epoch)
            .map(|epoch| block_subsidy(epoch * HALVING_INTERVAL).saturating_mul(HALVING_INTERVAL))
            .sum();
        assert_eq!(total, MAX_SUPPLY);
        // Nothing is minted after the cap has been reached.
        assert_eq!(block_subsidy((last_epoch + 1) * HALVING_INTERVAL), 0);
        // The correction is spread evenly over the final emitting epoch.
        let start = last_epoch * HALVING_INTERVAL;
        assert_eq!(
            block_subsidy(start),
            block_subsidy(start + HALVING_INTERVAL - 1)
        );
    }

    #[test]
    fn sign_verify_and_address_round_trip() {
        let key = SigningKey::random(&mut OsRng);
        let secret = hex::encode(key.to_bytes());
        let address = address_from_public_key(&hex::encode(
            VerifyingKey::from(&key).to_encoded_point(true).as_bytes(),
        ))
        .unwrap();
        let mut tx = Transaction {
            from: address.clone(),
            to: genesis_address(),
            amount: 12_345,
            fee: 0,
            nonce: 0,
            timestamp: 1_700_000_000,
            public_key: String::new(),
            signature: String::new(),
        };
        tx.sign(&secret).unwrap();
        tx.fee = auto_fee(&tx);
        tx.sign(&secret).unwrap();
        // 67-byte compressed P-521 key and 132-byte compact signature.
        assert_eq!(tx.public_key.len(), 134);
        assert_eq!(tx.signature.len(), 264);
        assert_eq!(address.len(), 132);
        assert_eq!(address_from_public_key(&tx.public_key).unwrap(), address);
        tx.verify_signature().unwrap();
        check_transfer(&tx).unwrap();
        tx.amount += 1;
        assert!(tx.verify_signature().is_err());
    }
}
