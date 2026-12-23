//! Newline-delimited JSON wire protocol carried over onion or clearnet streams.
//!
//! Peer records are gossiped from node to node (flooding with a hop limit), so
//! discovery needs no tracker. The chain itself is seeded torrent-style: one
//! block per piece, requested by index.

use std::fmt;

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::core::chain::Manifest;
use crate::core::tx::Transaction;
pub use crate::net::endpoint::{PeerEndpoint, is_valid_onion};

/// v2 pairs full SHA-512 `H` with P-521 ECDSA, signed onion/clearnet endpoints
/// and a fresh `svc-v2` genesis. Protocol 5 uses Bitcoin-style gossip and
/// consensus: getaddr/addr peer exchange, inventory-driven sync, and
/// cumulative-proof-of-work fork choice.
pub const PROTOCOL_VERSION: u32 = 5;
/// Old protocol versions are rejected at the handshake. Keeping an explicit
/// floor makes future downgrade negotiation auditable.
pub const MIN_PROTOCOL_VERSION: u32 = 5;
pub const MAX_FRAME_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_GOSSIP_HOPS: u8 = 6;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct PeerRecord {
    /// Full v3 onion address, e.g. `abcdef...xyz.onion`. Empty for clearnet peers.
    #[serde(default)]
    pub onion: String,
    /// Port of the onion service or clearnet listener.
    pub port: u16,
    /// Clearnet host, IP or bracket-free IPv6 address. Empty for onion peers.
    #[serde(default)]
    pub host: String,
    pub height: u64,
    pub tip: String,
    pub last_seen: u64,
    pub version: u32,
    /// Compressed SEC1 P-521 public key of the node's persistent directory identity.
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
    pub fn new(endpoint: PeerEndpoint, height: u64, tip: String) -> Self {
        let (onion, host, port) = match endpoint {
            PeerEndpoint::Onion { onion, port } => (onion, String::new(), port),
            PeerEndpoint::Clearnet { host, port } => (String::new(), host, port),
        };
        Self {
            onion,
            port,
            host,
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

    /// Fields covered by the node signature. The transport marker prevents an
    /// onion and a clearnet host with the same text from being confused.
    pub fn canonical(&self) -> Vec<u8> {
        let (transport, endpoint) = if self.host.is_empty() {
            ("onion", self.onion.as_str())
        } else {
            ("clearnet", self.host.as_str())
        };
        format!(
            "SVC-NODE-v2|{}|{}|{}|{}|{}|{}|{}|{}|{}",
            transport,
            endpoint,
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
        self.host = self.host.to_ascii_lowercase();
        self.version = PROTOCOL_VERSION;
        self.last_seen = now();
        self.public_key = identity.public_key_hex().to_string();
        self.signature = identity.sign(&self.canonical());
        Ok(())
    }

    /// Verify that the record was authored by the key it advertises.
    pub fn verify_identity(&self) -> Result<()> {
        if !self.is_valid_endpoint() {
            anyhow::bail!("invalid peer endpoint");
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
        crate::net::endpoint::format_endpoint(self.endpoint_host(), self.port)
    }

    pub fn endpoint_host(&self) -> &str {
        if self.host.is_empty() {
            &self.onion
        } else {
            &self.host
        }
    }

    pub fn endpoint_parsed(&self) -> Result<PeerEndpoint> {
        if self.host.is_empty() {
            PeerEndpoint::onion(&self.onion, self.port)
        } else {
            PeerEndpoint::clearnet(&self.host, self.port)
        }
    }

    pub fn transport(&self) -> &'static str {
        if self.host.is_empty() {
            "onion"
        } else {
            "clearnet"
        }
    }

    pub fn is_valid_endpoint(&self) -> bool {
        self.endpoint_parsed().is_ok()
    }

    /// Backwards-compatible check used by older call sites.
    pub fn is_valid_onion(&self) -> bool {
        self.host.is_empty() && is_valid_onion(&self.onion) && self.port != 0
    }
}

pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Message {
    /// Bitcoin-style version handshake.
    Version {
        version: u32,
        peer: PeerRecord,
        genesis: String,
        height: u64,
        #[serde(default)]
        work: f64,
    },
    /// Acknowledges version (Bitcoin verack).
    Verack,
    /// Request known peer addresses (Bitcoin getaddr).
    GetAddr,
    /// Advertise known peer addresses (Bitcoin addr). `hops` limits flooding.
    Addr {
        peers: Vec<PeerRecord>,
        #[serde(default)]
        hops: u8,
    },
    Ping {
        nonce: u64,
    },
    Pong {
        nonce: u64,
    },
    /// Chain manifest / headers summary (height, tip, cumulative work, piece hashes).
    Manifest(Manifest),
    /// Request a peer's manifest (like getheaders/getblocks).
    GetManifest,
    /// Inventory announcement for a new tip (Bitcoin inv/block announcement).
    Inv {
        height: u64,
        hashes: Vec<String>,
        /// Cumulative work advertised by the sender.
        #[serde(default)]
        work: f64,
    },
    /// Request a block by index (Bitcoin getdata).
    GetData {
        index: u64,
    },
    /// Block payload (Bitcoin block).
    Block {
        index: u64,
        /// Base64 of the JSON-serialized block.
        data: String,
    },
    /// Broadcast a signed transaction (Bitcoin tx).
    Tx(Transaction),
    /// Full mempool snapshot (non-standard but useful for partition repair).
    Mempool {
        txs: Vec<Transaction>,
    },
    Error {
        message: String,
    },
}

impl Message {
    pub fn version(peer: PeerRecord, genesis: String, height: u64, work: f64) -> Self {
        Self::Version {
            version: PROTOCOL_VERSION,
            peer,
            genesis,
            height,
            work,
        }
    }
}

impl fmt::Display for Message {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Message::Version { .. } => "version",
            Message::Verack => "verack",
            Message::GetAddr => "getaddr",
            Message::Addr { .. } => "addr",
            Message::Ping { .. } => "ping",
            Message::Pong { .. } => "pong",
            Message::Manifest(_) => "manifest",
            Message::GetManifest => "getmanifest",
            Message::Inv { .. } => "inv",
            Message::GetData { .. } => "getdata",
            Message::Block { .. } => "block",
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
        let onion = PeerEndpoint::onion(format!("{}.onion", "a".repeat(56)), 80).unwrap();
        let mut peer = PeerRecord::new(onion, 7, "00".repeat(64));
        let identity = crate::net::identity::NodeIdentity::generate().unwrap();
        peer.sign(&identity).unwrap();
        write_message(
            &mut a,
            &Message::version(peer.clone(), "11".repeat(64), 7, 0.0),
        )
        .await
        .unwrap();
        match read_message(&mut b).await.unwrap().unwrap() {
            Message::Version { peer: got, .. } => assert_eq!(got, peer),
            other => panic!("unexpected {other}"),
        }
        assert!(peer.is_valid_onion());
        assert!(peer.verify_identity().is_ok());
        assert!(!is_valid_onion("not-an-onion"));
    }

    #[test]
    fn clearnet_records_are_signed_and_validated() {
        let identity = crate::net::identity::NodeIdentity::generate().unwrap();
        let endpoint = PeerEndpoint::parse("127.0.0.1:9401").unwrap();
        let mut peer = PeerRecord::new(endpoint, 3, "ab".repeat(64));
        assert!(peer.sign(&identity).is_ok());
        assert_eq!(peer.transport(), "clearnet");
        assert_eq!(peer.endpoint(), "127.0.0.1:9401");
        assert!(peer.verify_identity().is_ok());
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
