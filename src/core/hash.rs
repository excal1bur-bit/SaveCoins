//! Hashing helpers shared by the chain, transactions and the peer protocol.
//!
//! SaveCoins v2 uses SHA-512 for every consensus hash: block ids, transaction
//! ids, addresses, piece hashes and proof of work.

use serde::{Deserialize, Deserializer, Serializer};
use sha2::{Digest, Sha512};

/// A 64-byte SHA-512 digest.
pub type Hash = [u8; 64];

pub const ZERO: Hash = [0u8; 64];

pub fn sha512(data: &[u8]) -> Hash {
    let mut hasher = Sha512::new();
    hasher.update(data);
    hasher.finalize().into()
}

/// Hash two digests into one (used by the piece Merkle tree).
pub fn hash_pair(left: &Hash, right: &Hash) -> Hash {
    let mut buf = [0u8; 128];
    buf[..64].copy_from_slice(left);
    buf[64..].copy_from_slice(right);
    sha512(&buf)
}

pub fn to_hex(hash: &Hash) -> String {
    hex::encode(hash)
}

pub fn from_hex(s: &str) -> Result<Hash, hex::FromHexError> {
    let bytes = hex::decode(s)?;
    let mut out = ZERO;
    if bytes.len() != 64 {
        return Err(hex::FromHexError::InvalidStringLength);
    }
    out.copy_from_slice(&bytes);
    Ok(out)
}

/// Number of leading zero bits, used to display the equivalent difficulty.
/// The count can reach 512, so it is wider than a byte.
pub fn leading_zero_bits(hash: &Hash) -> u16 {
    let mut count = 0u16;
    for byte in hash {
        if *byte == 0 {
            count += 8;
        } else {
            count += byte.leading_zeros() as u16;
            break;
        }
    }
    count
}

/// Bitcoin-style proof of work: the hash must be numerically at or below the
/// target. Both values are 64-byte big-endian integers, so lexicographic byte
/// order is the same as numeric order.
pub fn meets_target(hash: &Hash, target: &Hash) -> bool {
    hash <= target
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
        assert_eq!(leading_zero_bits(&ZERO), 512);
    }

    #[test]
    fn target_comparison_is_numeric() {
        let mut low = ZERO;
        low[63] = 1;
        let mut high = ZERO;
        high[0] = 1;
        assert!(meets_target(&low, &high));
        assert!(!meets_target(&high, &low));
        assert!(meets_target(&low, &low));
    }

    #[test]
    fn known_sha512_vector() {
        // NIST SHA-512("abc")
        assert_eq!(
            to_hex(&sha512(b"abc")),
            "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f"
        );
    }
}
