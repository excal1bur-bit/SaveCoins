//! Hashing helpers shared by the chain, transactions and the peer protocol.
//!
//! SaveCoins uses SHA3-256 (FIPS 202) for every hash: block ids, transaction
//! ids, addresses, piece hashes and proof of work.

use serde::{Deserialize, Deserializer, Serializer};
use sha3::{Digest, Sha3_256};

/// A 32-byte SHA3-256 digest.
pub type Hash = [u8; 32];

pub const ZERO: Hash = [0u8; 32];

pub fn sha3_256(data: &[u8]) -> Hash {
    let mut hasher = Sha3_256::new();
    hasher.update(data);
    hasher.finalize().into()
}

/// Hash two digests into one (used by the piece Merkle tree).
pub fn hash_pair(left: &Hash, right: &Hash) -> Hash {
    let mut buf = [0u8; 64];
    buf[..32].copy_from_slice(left);
    buf[32..].copy_from_slice(right);
    sha3_256(&buf)
}

pub fn to_hex(hash: &Hash) -> String {
    hex::encode(hash)
}

pub fn from_hex(s: &str) -> Result<Hash, hex::FromHexError> {
    let bytes = hex::decode(s)?;
    let mut out = ZERO;
    if bytes.len() != 32 {
        return Err(hex::FromHexError::InvalidStringLength);
    }
    out.copy_from_slice(&bytes);
    Ok(out)
}

/// Number of leading zero bits, used for proof of work.
pub fn leading_zero_bits(hash: &Hash) -> u8 {
    let mut count = 0u8;
    for byte in hash {
        if *byte == 0 {
            count += 8;
        } else {
            count += byte.leading_zeros() as u8;
            break;
        }
    }
    count
}

pub fn meets_difficulty(hash: &Hash, difficulty: u8) -> bool {
    leading_zero_bits(hash) >= difficulty
}

/// serde adapter: hashes are hex strings on the wire, not JSON byte arrays.
pub mod hash_hex {
    use super::*;

    pub fn serialize<S: Serializer>(value: &Hash, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&to_hex(value))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Hash, D::Error> {
        let s = String::deserialize(deserializer)?;
        from_hex(&s).map_err(serde::de::Error::custom)
    }
}

/// serde adapter for `Vec<Hash>` as an array of hex strings.
pub mod hash_vec_hex {
    use super::*;
    use serde::ser::SerializeSeq;

    pub fn serialize<S: Serializer>(value: &[Hash], serializer: S) -> Result<S::Ok, S::Error> {
        let mut seq = serializer.serialize_seq(Some(value.len()))?;
        for hash in value {
            seq.serialize_element(&to_hex(hash))?;
        }
        seq.end()
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<Hash>, D::Error> {
        let strings = Vec::<String>::deserialize(deserializer)?;
        strings
            .iter()
            .map(|s| from_hex(s).map_err(serde::de::Error::custom))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leading_zero_bits_counts_correctly() {
        let mut hash = ZERO;
        hash[0] = 0b0111_1111;
        assert_eq!(leading_zero_bits(&hash), 1);
        hash[0] = 0x0f;
        assert_eq!(leading_zero_bits(&hash), 4);
        hash[0] = 0;
        hash[1] = 1;
        assert_eq!(leading_zero_bits(&hash), 15);
    }

    #[test]
    fn known_sha3_vector() {
        // NIST SHA3-256("abc")
        assert_eq!(
            to_hex(&sha3_256(b"abc")),
            "3a985da74fe225b2045c172d6bd390bd855f086e3e9d525b46bfe24511431532"
        );
    }
}
