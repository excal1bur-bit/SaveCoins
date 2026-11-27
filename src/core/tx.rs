//! Account-based transactions with P-256 signatures over SHA3-256 digests.

use anyhow::{Context, Result, anyhow, bail};
use p256::ecdsa::signature::{DigestSigner, DigestVerifier};
use p256::ecdsa::{Signature, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha3::{Digest, Sha3_256};

use crate::core::hash::{Hash, sha3_256, to_hex};

/// Network domain separator. Changing it creates a different, incompatible chain.
pub const NETWORK: &str = "svc-tor-v1";
/// Smallest unit: 1 SVC = 100_000_000 units.
pub const COIN: u64 = 100_000_000;
pub const BLOCK_REWARD: u64 = 50 * COIN;
pub const COINBASE: &str = "COINBASE";
/// Creator's published wallet, used as the default first-contact/miner hint,
/// not as a privileged fee collector. Fees follow proof of work.
pub const CREATOR_ADDRESS: &str =
    "svc16cfb9fedefe30004f2647299aaded0f3aaf7ed47c98ddc9c0bb8e5fb96bc04f9";
/// 0.1 % fee, expressed in basis points.
pub const FEE_BASIS_POINTS: u64 = 10;
pub const BASIS_POINTS: u64 = 10_000;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Transaction {
    pub from: String,
    pub to: String,
    pub amount: u64,
    pub fee: u64,
    pub nonce: u64,
    pub timestamp: u64,
    /// Compressed SEC1 encoded public key (empty for coinbase).
    pub public_key: String,
    /// 64-byte compact ECDSA signature in hex (empty for coinbase).
    pub signature: String,
}

impl Transaction {
    pub fn coinbase(miner: &str, height: u64, timestamp: u64) -> Self {
        Self {
            from: COINBASE.into(),
            to: miner.into(),
            amount: BLOCK_REWARD,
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
        sha3_256(&self.canonical())
    }

    pub fn id_hex(&self) -> String {
        to_hex(&self.id())
    }

    fn signing_hasher(&self) -> Sha3_256 {
        let mut hasher = Sha3_256::new();
        hasher.update(b"SVC-SIGN-v1|");
        hasher.update(self.canonical());
        hasher
    }

    /// Sign this transaction with a hex-encoded P-256 private scalar.
    pub fn sign(&mut self, private_key_hex: &str) -> Result<()> {
        let secret = hex::decode(private_key_hex.trim()).context("invalid private key hex")?;
        let key = SigningKey::from_slice(&secret).context("invalid P-256 private key")?;
        // The public key is part of the signed canonical payload, so set it first.
        self.public_key = hex::encode(key.verifying_key().to_encoded_point(true).as_bytes());
        let signature: Signature = key.sign_digest(self.signing_hasher());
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
        let key = VerifyingKey::from_sec1_bytes(&public).context("invalid P-256 public key")?;
        let raw = hex::decode(&self.signature).context("invalid signature hex")?;
        let signature = Signature::from_slice(&raw).context("invalid ECDSA signature")?;
        key.verify_digest(self.signing_hasher(), &signature)
            .context("transaction signature does not match")?;
        Ok(())
    }
}

/// Address = `svc1` + hex(SHA3-256(compressed public key)).
pub fn address_from_public_key(public_key_hex: &str) -> Result<String> {
    let bytes = hex::decode(public_key_hex).context("invalid public key hex")?;
    let key = VerifyingKey::from_sec1_bytes(&bytes).context("invalid P-256 public key")?;
    let compressed = key.to_encoded_point(true);
    Ok(format!("svc1{}", to_hex(&sha3_256(compressed.as_bytes()))))
}

pub fn is_valid_address(address: &str) -> bool {
    let Some(hex_part) = address.strip_prefix("svc1") else {
        return false;
    };
    hex_part.len() == 64
        && hex_part
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

pub fn genesis_address() -> String {
    format!("svc1{}", to_hex(&sha3_256(b"svc-tor-v1/genesis")))
}

/// Automatically calculated fee: 0.1 % of the amount, rounded up to the next
/// base unit, with a floor of one base unit for any non-zero transfer.
pub fn auto_fee(amount: u64) -> u64 {
    if amount == 0 {
        return 0;
    }
    let divisor = BASIS_POINTS / FEE_BASIS_POINTS;
    let fee = amount / divisor + u64::from(!amount.is_multiple_of(divisor));
    fee.max(1)
}

/// Consensus minimum. Kept as an alias because wallets and validation both
/// use the same calculation.
pub fn minimum_fee(amount: u64) -> u64 {
    auto_fee(amount)
}

pub fn check_transfer(tx: &Transaction) -> Result<()> {
    if !is_valid_address(&tx.from) || !is_valid_address(&tx.to) {
        return Err(anyhow!("invalid sender or recipient address"));
    }
    if tx.amount == 0 {
        bail!("transfer amount must be positive");
    }
    if tx.fee < minimum_fee(tx.amount) {
        bail!("fee below consensus minimum");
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
    use p256::ecdsa::SigningKey;
    use rand::rngs::OsRng;

    #[test]
    fn auto_fee_rounds_up_and_has_a_floor() {
        assert_eq!(auto_fee(0), 0);
        assert_eq!(auto_fee(1), 1);
        assert_eq!(auto_fee(999), 1);
        assert_eq!(auto_fee(1_000), 1);
        assert_eq!(auto_fee(1_001), 2);
        assert_eq!(auto_fee(COIN), COIN / 1_000);
        assert!(is_valid_address(CREATOR_ADDRESS));
    }

    #[test]
    fn sign_verify_and_address_round_trip() {
        let key = SigningKey::random(&mut OsRng);
        let secret = hex::encode(key.to_bytes());
        let address = address_from_public_key(&hex::encode(
            key.verifying_key().to_encoded_point(true).as_bytes(),
        ))
        .unwrap();
        let mut tx = Transaction {
            from: address.clone(),
            to: genesis_address(),
            amount: 12_345,
            fee: minimum_fee(12_345),
            nonce: 0,
            timestamp: 1_700_000_000,
            public_key: String::new(),
            signature: String::new(),
        };
        tx.sign(&secret).unwrap();
        assert_eq!(address_from_public_key(&tx.public_key).unwrap(), address);
        tx.verify_signature().unwrap();
        check_transfer(&tx).unwrap();
        tx.amount += 1;
        assert!(tx.verify_signature().is_err());
    }
}
