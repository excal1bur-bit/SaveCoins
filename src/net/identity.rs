//! Persistent node identity used to authenticate peer-directory records.
//!
//! Tor authenticates the onion service itself; this separate P-256 key lets
//! peers verify that a directory record was authored by the same node across
//! restarts. It is deliberately independent from Arti's hidden-service key.

use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use p256::ecdsa::signature::{DigestSigner, DigestVerifier};
use p256::ecdsa::{Signature, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha3::{Digest, Sha3_256};

use crate::net::protocol::now;

const IDENTITY_FILE: &str = "node-id.json";

#[derive(Clone, Debug, Serialize, Deserialize)]
struct IdentityFile {
    version: u32,
    secret: String,
    created: u64,
}

#[derive(Clone)]
pub struct NodeIdentity {
    signing: SigningKey,
    public_hex: String,
}

impl NodeIdentity {
    /// Load the identity from the data directory, creating it on first run.
    pub fn load_or_create(data_dir: &Path) -> Result<Self> {
        let path = data_dir.join(IDENTITY_FILE);
        let file = if path.exists() {
            let contents =
                fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
            let file: IdentityFile = serde_json::from_str(&contents)
                .with_context(|| format!("parsing {}", path.display()))?;
            if file.version != 1 {
                anyhow::bail!("unsupported node identity version");
            }
            file
        } else {
            let file = IdentityFile {
                version: 1,
                secret: hex::encode(Self::generate_signing_key()?.to_bytes()),
                created: now(),
            };
            fs::write(&path, serde_json::to_string_pretty(&file)?)?;
            restrict_file(&path)?;
            file
        };
        Self::from_secret(&file.secret)
    }

    /// Generate a fresh identity (used by tests and identity tooling).
    pub fn generate() -> Result<Self> {
        Self::from_secret(&hex::encode(Self::generate_signing_key()?.to_bytes()))
    }

    fn generate_signing_key() -> Result<SigningKey> {
        use rand::RngCore;
        let mut seed = [0u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut seed);
        SigningKey::from_bytes((&seed).into()).context("invalid generated identity key")
    }

    fn from_secret(secret_hex: &str) -> Result<Self> {
        let bytes = hex::decode(secret_hex.trim()).context("invalid identity key hex")?;
        let signing = SigningKey::from_slice(&bytes).context("invalid P-256 identity key")?;
        let public_hex = hex::encode(signing.verifying_key().to_encoded_point(true).as_bytes());
        Ok(Self {
            signing,
            public_hex,
        })
    }

    pub fn public_key_hex(&self) -> &str {
        &self.public_hex
    }

    /// Sign canonical record bytes with SHA3-256, matching chain signatures.
    pub fn sign(&self, canonical: &[u8]) -> String {
        let mut hasher = Sha3_256::new();
        hasher.update(b"SVC-PEER-v1|");
        hasher.update(canonical);
        let signature: Signature = self.signing.sign_digest(hasher);
        hex::encode(signature.to_bytes())
    }

    pub fn verify(public_hex: &str, canonical: &[u8], signature_hex: &str) -> Result<()> {
        let public = hex::decode(public_hex).context("invalid peer public key hex")?;
        let key = VerifyingKey::from_sec1_bytes(&public).context("invalid peer public key")?;
        let raw = hex::decode(signature_hex).context("invalid peer signature hex")?;
        let signature = Signature::from_slice(&raw).context("invalid peer signature")?;
        let mut hasher = Sha3_256::new();
        hasher.update(b"SVC-PEER-v1|");
        hasher.update(canonical);
        key.verify_digest(hasher, &signature)
            .context("peer record signature does not match")?;
        Ok(())
    }
}

fn restrict_file(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))
            .with_context(|| format!("securing {}", path.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signatures_verify_and_tampering_fails() {
        let identity = NodeIdentity::generate().unwrap();
        let message = b"peer-record";
        let signature = identity.sign(message);
        NodeIdentity::verify(identity.public_key_hex(), message, &signature).unwrap();
        assert!(NodeIdentity::verify(identity.public_key_hex(), b"other", &signature).is_err());
    }

    #[test]
    fn identity_is_stable_across_loads() {
        let dir = tempfile::tempdir().unwrap();
        let first = NodeIdentity::load_or_create(dir.path()).unwrap();
        let second = NodeIdentity::load_or_create(dir.path()).unwrap();
        assert_eq!(first.public_key_hex(), second.public_key_hex());
    }
}
