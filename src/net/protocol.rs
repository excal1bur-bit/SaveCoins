//! Newline-delimited JSON wire protocol carried over Arti onion-service streams.
//!
//! Every peer is an onion service. Peer records are gossiped from node to node
//! (flooding with a hop limit), so discovery needs no tracker or DHT. The chain
//! itself is seeded torrent-style: one block per piece, requested by index.

use std::fmt;

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::core::chain::Manifest;
use crate::core::tx::Transaction;

/// v3 adds pending-nonce/replace-by-fee rules, rounded-up minimum fees, an
/// editable default seed roster and full peer-list gossip.
pub const PROTOCOL_VERSION: u32 = 3;
pub const MAX_FRAME_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_GOSSIP_HOPS: u8 = 6;
pub const MAX_DHT_HOPS: u8 = 4;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct PeerRecord {
    /// Full v3 onion address, e.g. `abcdef...xyz.onion`.
    pub onion: String,
    /// Virtual onion-service port (usually 80).
    pub port: u16,
    pub height: u64,
    pub tip: String,
    pub last_seen: u64,
    pub version: u32,
    /// Compressed SEC1 public key of the node's persistent directory identity.
    #[serde(default)]
    pub public_key: String,
    /// Signature over the canonical record fields (empty for first-contact hints).
    #[serde(default)]
    pub signature: String,
    /// Address that receives this node's coinbase rewards (published with the record).
    #[serde(default)]
    pub miner_address: String,
}

impl PeerRecord {
    pub fn new(onion: String, port: u16, height: u64, tip: String) -> Self {
        Self {
            onion: onion.to_ascii_lowercase(),
            port,
            height,
            tip,
            last_seen: now(),
            version: PROTOCOL_VERSION,
            public_key: String::new(),
            signature: String::new(),
            miner_address: String::new(),
        }
    }

    /// Advertise the mining address in the signed peer record.
    pub fn set_miner_address(&mut self, address: impl Into<String>) {
        self.miner_address = address.into();
    }

    /// Fields covered by the node signature.
    pub fn canonical(&self) -> Vec<u8> {
        format!(
            "SVC-NODE-v1|{}|{}|{}|{}|{}|{}|{}|{}",
            self.onion,
            self.port,
            self.height,
            self.tip,
            self.last_seen,
            self.version,
            self.public_key,
            self.miner_address
        )
        .into_bytes()
    }

    /// Refresh the timestamp and sign this record with the node identity.
    pub fn sign(&mut self, identity: &crate::net::identity::NodeIdentity) -> Result<()> {
        self.onion = self.onion.to_ascii_lowercase();
        self.version = PROTOCOL_VERSION;
        self.last_seen = now();
        self.public_key = identity.public_key_hex().to_string();
        self.signature = identity.sign(&self.canonical());
        Ok(())
    }

    /// Verify that the record was authored by the key it advertises.
    pub fn verify_identity(&self) -> Result<()> {
        if !self.is_valid_onion() {
            anyhow::bail!("invalid onion endpoint");
        }
        if self.public_key.is_empty() || self.signature.is_empty() {
            anyhow::bail!("peer record is unsigned");
        }
        crate::net::identity::NodeIdentity::verify(
            &self.public_key,
            &self.canonical(),
            &self.signature,
        )
    }

    pub fn endpoint(&self) -> String {
        format!("{}:{}", self.onion, self.port)
    }

    /// Accept v3 onion addresses only (56 base32 characters + `.onion`).
    pub fn is_valid_onion(&self) -> bool {
        let Some(name) = self.onion.strip_suffix(".onion") else {
            return false;
        };
        name.len() == 56
            && name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || (b'2'..=b'7').contains(&b))
            && self.port != 0
    }
}

pub fn is_valid_onion(address: &str) -> bool {
    let Some(name) = address.strip_suffix(".onion") else {
        return false;
    };
    name.len() == 56
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || (b'2'..=b'7').contains(&b))
}

pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Message {
    Hello {
        version: u32,
        peer: PeerRecord,
        genesis: String,
    },
    /// Newly discovered nodes. `hops` prevents unbounded flooding.
    Peers {
        peers: Vec<PeerRecord>,
        hops: u8,
    },
    /// Publish signed records into neighbors' distributed directories.
    DhtPut {
        records: Vec<PeerRecord>,
        hops: u8,
    },
    /// Ask a neighbor for the nodes closest to a directory key (hex).
    DhtGet {
        target: String,
    },
    /// Reply to `DhtGet` with the closest records we know.
    DhtData {
        records: Vec<PeerRecord>,
    },
    Ping {
        nonce: u64,
    },
    Pong {
        nonce: u64,
    },
    Manifest(Manifest),
    Have {
        height: u64,
        hashes: Vec<String>,
    },
    Request {
        index: u64,
    },
    Piece {
        index: u64,
        /// Base64 of the JSON-serialized block.
        data: String,
    },
    Tx(Transaction),
    /// Full mempool snapshot sent to a new peer so pending payments survive
    /// disconnects and reach nodes that were offline when a transaction was sent.
    Mempool {
        txs: Vec<Transaction>,
    },
    Error {
        message: String,
    },
}

impl Message {
    pub fn hello(peer: PeerRecord, genesis: String) -> Self {
        Self::Hello {
            version: PROTOCOL_VERSION,
            peer,
            genesis,
        }
    }
}

impl fmt::Display for Message {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Message::Hello { .. } => "hello",
            Message::Peers { .. } => "peers",
            Message::DhtPut { .. } => "dht_put",
            Message::DhtGet { .. } => "dht_get",
            Message::DhtData { .. } => "dht_data",
            Message::Ping { .. } => "ping",
            Message::Pong { .. } => "pong",
            Message::Manifest(_) => "manifest",
            Message::Have { .. } => "have",
            Message::Request { .. } => "request",
            Message::Piece { .. } => "piece",
            Message::Tx(_) => "tx",
            Message::Mempool { .. } => "mempool",
            Message::Error { .. } => "error",
        };
        f.write_str(name)
    }
}

pub async fn write_message<W: AsyncWrite + Unpin>(writer: &mut W, message: &Message) -> Result<()> {
    let mut bytes = serde_json::to_vec(message)?;
    if bytes.len() > MAX_FRAME_BYTES {
        bail!("protocol frame too large");
    }
    bytes.push(b'\n');
    writer.write_all(&bytes).await?;
    writer.flush().await?;
    Ok(())
}

/// Read one frame. `Ok(None)` means the peer closed the stream cleanly.
///
/// Deliberately reads byte by byte: a per-call `BufReader` would buffer bytes
/// belonging to the *next* frame and discard them when dropped.
pub async fn read_message<R: AsyncRead + Unpin>(reader: &mut R) -> Result<Option<Message>> {
    let mut buffer = Vec::with_capacity(4096);
    let mut byte = [0u8; 1];
    loop {
        match reader.read(&mut byte).await? {
            0 if buffer.is_empty() => return Ok(None),
            0 => bail!("peer closed the connection in the middle of a frame"),
            _ => {}
        }
        if byte[0] == b'\n' {
            break;
        }
        buffer.push(byte[0]);
        if buffer.len() > MAX_FRAME_BYTES {
            bail!("peer sent an oversized frame");
        }
    }
    while buffer.last() == Some(&b'\r') {
        buffer.pop();
    }
    if buffer.is_empty() {
        return Ok(None);
    }
    let message = serde_json::from_slice(&buffer)?;
    Ok(Some(message))
}

pub fn encode_piece(data: &[u8]) -> Result<String> {
    use base64::Engine;
    Ok(base64::engine::general_purpose::STANDARD.encode(data))
}

pub fn decode_piece(data: &str) -> Result<Vec<u8>> {
    use base64::Engine;
    Ok(base64::engine::general_purpose::STANDARD.decode(data)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::duplex;

    #[tokio::test]
    async fn frame_round_trip() {
        let (mut a, mut b) = duplex(64 * 1024);
        let onion = format!("{}.onion", "a".repeat(56));
        let mut peer = PeerRecord::new(onion, 80, 7, "00".repeat(32));
        let identity = crate::net::identity::NodeIdentity::generate().unwrap();
        peer.sign(&identity).unwrap();
        write_message(&mut a, &Message::hello(peer.clone(), "11".repeat(32)))
            .await
            .unwrap();
        match read_message(&mut b).await.unwrap().unwrap() {
            Message::Hello { peer: got, .. } => assert_eq!(got, peer),
            other => panic!("unexpected {other}"),
        }
        assert!(peer.is_valid_onion());
        assert!(peer.verify_identity().is_ok());
        assert!(!is_valid_onion("not-an-onion"));
    }

    #[tokio::test]
    async fn two_frames_arriving_together_are_not_lost() {
        let (mut a, mut b) = duplex(64 * 1024);
        a.write_all(b"{\"type\":\"ping\",\"nonce\":1}\n{\"type\":\"ping\",\"nonce\":2}\n")
            .await
            .unwrap();
        for expected in [1, 2] {
            match read_message(&mut b).await.unwrap().unwrap() {
                Message::Ping { nonce } => assert_eq!(nonce, expected),
                other => panic!("unexpected {other}"),
            }
        }
    }
}
