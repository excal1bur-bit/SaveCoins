//! Wallet keys, transaction building and message signatures.
//!
//! The wallet file contains a P-521 private scalar. With a password it is
//! sealed with PBKDF2-HMAC-SHA512 (200k rounds) + AES-256-GCM.

use std::fs;
use std::path::{Path, PathBuf};

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use p521::ecdsa::signature::hazmat::{PrehashSigner, PrehashVerifier};
use p521::ecdsa::{Signature, SigningKey, VerifyingKey};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::Sha512;

use crate::core::hash::sha512;
use crate::core::tx::{Transaction, address_from_public_key, auto_fee};

const WALLET_VERSION: u32 = 3;
const PBKDF2_ROUNDS: u32 = 200_000;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EncryptedSecret {
    pub salt: String,
    pub nonce: String,
    pub ciphertext: String,
    pub rounds: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WalletFile {
    pub version: u32,
    pub name: String,
    pub address: String,
    pub public_key: String,
    pub created: u64,
    /// Present only for unencrypted wallets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encrypted: Option<EncryptedSecret>,
}

#[derive(Clone, Debug)]
pub struct Wallet {
    pub file: WalletFile,
    secret_hex: String,
    path: PathBuf,
}

impl Wallet {
    pub fn address(&self) -> &str {
        &self.file.address
    }

    pub fn name(&self) -> &str {
        &self.file.name
    }

    /// Path of the on-disk JSON file for this wallet.
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn is_encrypted(&self) -> bool {
        self.file.secret.is_none()
    }

    pub fn secret(&self) -> &str {
        &self.secret_hex
    }

    fn wallet_path(directory: &Path, name: &str) -> Result<PathBuf> {
        if name.is_empty() || name.contains('/') || name.contains('\\') || name.contains("..") {
            bail!("invalid wallet name");
        }
        Ok(directory.join(format!("{name}.json")))
    }

    pub fn create(directory: &Path, name: &str, password: Option<&str>) -> Result<Self> {
        let path = Self::wallet_path(directory, name)?;
        if path.exists() {
            bail!("wallet '{name}' already exists");
        }
        let key = SigningKey::random(&mut rand::rngs::OsRng);
        let secret_hex = hex::encode(key.to_bytes());
        let public_key = hex::encode(VerifyingKey::from(&key).to_encoded_point(true).as_bytes());
        let address = address_from_public_key(&public_key)?;
        let (secret, encrypted) = match password {
            Some(password) if !password.is_empty() => {
                (None, Some(encrypt_secret(&secret_hex, password)?))
            }
            _ => (Some(secret_hex.clone()), None),
        };
        let file = WalletFile {
            version: WALLET_VERSION,
            name: name.into(),
            address,
            public_key,
            created: crate::net::protocol::now(),
            secret,
            encrypted,
        };
        fs::create_dir_all(directory)?;
        fs::write(&path, serde_json::to_string_pretty(&file)?)?;
        Ok(Self {
            file,
            secret_hex,
            path,
        })
    }

    pub fn load(directory: &Path, name: &str, password: Option<&str>) -> Result<Self> {
        let path = Self::wallet_path(directory, name)?;
        let contents = fs::read_to_string(&path)
            .with_context(|| format!("wallet '{name}' not found in {}", directory.display()))?;
        let file: WalletFile = serde_json::from_str(&contents).context("invalid wallet file")?;
        if file.version != WALLET_VERSION {
            bail!("unsupported wallet version");
        }
        let secret_hex = if let Some(secret) = &file.secret {
            secret.clone()
        } else if let Some(blob) = &file.encrypted {
            let password =
                password.ok_or_else(|| anyhow!("wallet is encrypted; provide a password"))?;
            decrypt_secret(blob, password)?
        } else {
            bail!("wallet has no key material");
        };
        // Make sure the public key and address agree with the secret.
        let key =
            SigningKey::from_slice(&hex::decode(&secret_hex)?).context("invalid private key")?;
        let public_key = hex::encode(VerifyingKey::from(&key).to_encoded_point(true).as_bytes());
        if public_key != file.public_key || address_from_public_key(&public_key)? != file.address {
            bail!("wallet file is inconsistent");
        }
        Ok(Self {
            file,
            secret_hex,
            path,
        })
    }

    pub fn list(directory: &Path) -> Result<Vec<String>> {
        let mut names = Vec::new();
        if !directory.exists() {
            return Ok(names);
        }
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) == Some("json")
                && let Some(name) = path.file_stem().and_then(|s| s.to_str())
            {
                names.push(name.to_string());
            }
        }
        names.sort();
        Ok(names)
    }

    pub fn set_password(&mut self, password: Option<&str>) -> Result<()> {
        match password {
            Some(password) if !password.is_empty() => {
                self.file.encrypted = Some(encrypt_secret(&self.secret_hex, password)?);
                self.file.secret = None;
            }
            _ => {
                self.file.encrypted = None;
                self.file.secret = Some(self.secret_hex.clone());
            }
        }
        self.save()?;
        Ok(())
    }

    pub fn save(&self) -> Result<()> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&self.path, serde_json::to_string_pretty(&self.file)?)?;
        Ok(())
    }

    /// Build and sign a transfer at the current time, with the fee calculated
    /// automatically from the transaction size.
    pub fn transfer(&self, to: &str, amount: u64, nonce: u64) -> Result<Transaction> {
        self.transfer_at(to, amount, nonce, crate::net::protocol::now(), None)
    }

    /// Build and sign a transfer at an explicit timestamp. Wallets first ask
    /// the node for a fee quote for this timestamp, then sign with that fee so
    /// the signed transaction matches the quote exactly.
    pub fn transfer_at(
        &self,
        to: &str,
        amount: u64,
        nonce: u64,
        timestamp: u64,
        fee: Option<u64>,
    ) -> Result<Transaction> {
        let mut tx = Transaction {
            from: self.address().into(),
            to: to.into(),
            amount,
            fee: 0,
            nonce,
            timestamp,
            public_key: String::new(),
            signature: String::new(),
        };
        // Signing fills in the public key and gives the transaction its final
        // size. The signature itself does not depend on the fee, so re-signing
        // after setting the fee is deterministic.
        tx.sign(&self.secret_hex)?;
        let required = auto_fee(&tx);
        tx.fee = fee.unwrap_or(required).max(required);
        tx.sign(&self.secret_hex)?;
        Ok(tx)
    }

    pub fn sign_message(&self, message: &str) -> Result<String> {
        let key = SigningKey::from_slice(&hex::decode(&self.secret_hex)?)?;
        let signature: Signature = key.sign_prehash(&message_prehash(message))?;
        Ok(hex::encode(signature.to_bytes()))
    }

    pub fn verify_message_with_key(
        public_key: &str,
        message: &str,
        signature_hex: &str,
    ) -> Result<String> {
        let key = VerifyingKey::from_sec1_bytes(&hex::decode(public_key)?)?;
        let signature = Signature::from_slice(&hex::decode(signature_hex)?)?;
        key.verify_prehash(&message_prehash(message), &signature)?;
        address_from_public_key(public_key)
    }
}

/// Read and structurally validate a wallet JSON file without needing its
/// password. Encrypted wallets are checked for a valid public key/address pair;
/// pass `password` to `import_file` when you also want to verify the secret.
pub fn read_wallet_file(path: &Path) -> Result<WalletFile> {
    let contents =
        fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let file: WalletFile = serde_json::from_str(&contents).context("invalid wallet file")?;
    if file.version != WALLET_VERSION {
        bail!("unsupported wallet version");
    }
    let public_key = VerifyingKey::from_sec1_bytes(&hex::decode(&file.public_key)?)
        .context("invalid public key")?;
    let derived =
        address_from_public_key(&hex::encode(public_key.to_encoded_point(true).as_bytes()))?;
    if derived != file.address {
        bail!("wallet file is inconsistent");
    }
    if file.secret.is_none() && file.encrypted.is_none() {
        bail!("wallet has no key material");
    }
    if let Some(secret) = &file.secret {
        let key = SigningKey::from_slice(&hex::decode(secret)?).context("invalid private key")?;
        let secret_public = hex::encode(VerifyingKey::from(&key).to_encoded_point(true).as_bytes());
        if secret_public != file.public_key {
            bail!("wallet file is inconsistent");
        }
    }
    Ok(file)
}

/// Copy a wallet JSON file into `directory`, optionally renaming it.
///
/// This is the "flash drive" import path: the source file is validated first
/// and existing wallets are never overwritten unless `force` is set.
pub fn import_file(
    directory: &Path,
    source: &Path,
    name: Option<&str>,
    password: Option<&str>,
    force: bool,
) -> Result<WalletFile> {
    let mut file = read_wallet_file(source)?;
    let name = name.unwrap_or(&file.name).trim().to_string();
    let target = Wallet::wallet_path(directory, &name)?;
    if target.exists() && !force {
        bail!("wallet '{name}' already exists; pass --force to overwrite");
    }
    if let Some(blob) = &file.encrypted
        && let Some(password) = password
    {
        let secret = decrypt_secret(blob, password)?;
        let key = SigningKey::from_slice(&hex::decode(&secret)?).context("invalid private key")?;
        let derived = hex::encode(VerifyingKey::from(&key).to_encoded_point(true).as_bytes());
        if derived != file.public_key {
            bail!("wallet file is inconsistent");
        }
    }
    file.name = name;
    fs::create_dir_all(directory)?;
    fs::write(&target, serde_json::to_string_pretty(&file)?)?;
    Ok(file)
}

fn message_prehash(message: &str) -> [u8; 64] {
    let mut payload = b"SVC-MESSAGE-v2|".to_vec();
    payload.extend_from_slice(message.as_bytes());
    sha512(&payload)
}

fn derive_key(password: &str, salt: &[u8], rounds: u32) -> [u8; 32] {
    let mut material = [0u8; 64];
    pbkdf2::pbkdf2_hmac::<Sha512>(password.as_bytes(), salt, rounds, &mut material);
    let mut key = [0u8; 32];
    key.copy_from_slice(&material[..32]);
    key
}

fn encrypt_secret(secret: &str, password: &str) -> Result<EncryptedSecret> {
    let mut salt = [0u8; 16];
    let mut nonce_bytes = [0u8; 12];
    let mut rng = rand::rngs::OsRng;
    rng.fill_bytes(&mut salt);
    rng.fill_bytes(&mut nonce_bytes);
    let cipher = Aes256Gcm::new_from_slice(&derive_key(password, &salt, PBKDF2_ROUNDS))?;
    let ciphertext = cipher
        .encrypt(Nonce::from_slice(&nonce_bytes), secret.as_bytes())
        .map_err(|_| anyhow!("encryption failed"))?;
    Ok(EncryptedSecret {
        salt: base64::engine::general_purpose::STANDARD.encode(salt),
        nonce: base64::engine::general_purpose::STANDARD.encode(nonce_bytes),
        ciphertext: base64::engine::general_purpose::STANDARD.encode(ciphertext),
        rounds: PBKDF2_ROUNDS,
    })
}

fn decrypt_secret(blob: &EncryptedSecret, password: &str) -> Result<String> {
    use base64::Engine;
    let salt = base64::engine::general_purpose::STANDARD.decode(&blob.salt)?;
    let nonce_bytes = base64::engine::general_purpose::STANDARD.decode(&blob.nonce)?;
    let ciphertext = base64::engine::general_purpose::STANDARD.decode(&blob.ciphertext)?;
    let cipher = Aes256Gcm::new_from_slice(&derive_key(password, &salt, blob.rounds))?;
    let plaintext = cipher
        .decrypt(Nonce::from_slice(&nonce_bytes), ciphertext.as_slice())
        .map_err(|_| anyhow!("wrong password or corrupted wallet"))?;
    String::from_utf8(plaintext).context("invalid secret in wallet")
}

/// Parse an amount like `1.5` into base units (1 SVC = 10^8 units).
pub fn parse_amount(value: &str) -> Result<u64> {
    let value = value.trim();
    let (whole, fraction) = value.split_once('.').unwrap_or((value, ""));
    if fraction.len() > 8 {
        bail!("too many decimal places");
    }
    let whole: u64 = whole.parse().context("invalid amount")?;
    let mut fraction = fraction.to_string();
    while fraction.len() < 8 {
        fraction.push('0');
    }
    let fraction: u64 = if fraction.is_empty() {
        0
    } else {
        fraction.parse()?
    };
    whole
        .checked_mul(100_000_000)
        .and_then(|total| total.checked_add(fraction))
        .ok_or_else(|| anyhow!("amount overflow"))
}

pub fn format_amount(units: u64) -> String {
    let whole = units / 100_000_000;
    let fraction = units % 100_000_000;
    if fraction == 0 {
        whole.to_string()
    } else {
        format!("{whole}.{:08}", fraction)
            .trim_end_matches('0')
            .to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encryption_round_trip() {
        let temp = tempfile::tempdir().unwrap();
        let wallet = Wallet::create(temp.path(), "alice", Some("secret123")).unwrap();
        assert!(wallet.is_encrypted());
        assert!(Wallet::load(temp.path(), "alice", Some("wrong")).is_err());
        let loaded = Wallet::load(temp.path(), "alice", Some("secret123")).unwrap();
        assert_eq!(loaded.address(), wallet.address());
    }

    #[test]
    fn amounts_round_trip() {
        assert_eq!(parse_amount("1.5").unwrap(), 150_000_000);
        assert_eq!(format_amount(150_000_000), "1.5");
        assert_eq!(parse_amount("0.00000001").unwrap(), 1);
    }

    #[test]
    fn message_signatures_verify() {
        let temp = tempfile::tempdir().unwrap();
        let wallet = Wallet::create(temp.path(), "bob", None).unwrap();
        let signature = wallet.sign_message("hello").unwrap();
        let address =
            Wallet::verify_message_with_key(&wallet.file.public_key, "hello", &signature).unwrap();
        assert_eq!(address, wallet.address());
        assert!(
            Wallet::verify_message_with_key(&wallet.file.public_key, "other", &signature).is_err()
        );
    }
}
