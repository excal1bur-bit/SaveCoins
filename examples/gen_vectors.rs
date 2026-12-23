//! Print canonical protocol-v5 conformance vectors as JSON.
//!
//! Run with `cargo run --example gen_vectors` and compare against
//! `docs/SPEC-v5.md`. The fixed private scalars below are test-only values.

use savecoins::core::chain::{Chain, MTP_ACTIVATION_HEIGHT, target_from_bits};
use savecoins::core::hash::{sha512, to_hex};
use savecoins::core::merkle::{merkle_path, merkle_root, root_from_path};
use savecoins::core::spv::{Header, TxProof};
use savecoins::core::tx::{NETWORK, Transaction};
use savecoins::net::identity::NodeIdentity;
use savecoins::net::protocol::PeerRecord;
use serde_json::json;

fn main() -> anyhow::Result<()> {
    let chain = Chain::genesis();
    let genesis_tx = chain.transactions[0].clone();
    let identity = NodeIdentity::from_secret_hex(&"01".repeat(66))?;
    let mut peer = PeerRecord::new(
        savecoins::net::endpoint::PeerEndpoint::parse("node.savecoin.eu:9411")?,
        42,
        chain.hash_hex(),
    );
    peer.last_seen = 1_797_000_000;
    peer.set_miner_address(genesis_tx.to.clone());
    peer.sign(&identity)?;
    peer.last_seen = 1_797_000_000;
    peer.signature = identity.sign(&peer.canonical());

    let secret = format!("01{}02", "00".repeat(64));
    let mut tx = Transaction {
        from: "COINBASE".into(),
        to: genesis_tx.to.clone(),
        amount: 1_000_000_000,
        fee: 100,
        nonce: 1,
        timestamp: 1_797_000_300,
        public_key: String::new(),
        signature: String::new(),
    };
    tx.sign(&secret)?;
    tx.from = savecoins::core::tx::address_from_public_key(&tx.public_key)?;
    tx.sign(&secret)?;

    let leaves = (1u8..=3)
        .map(|n| {
            let mut leaf = [0u8; 64];
            leaf[63] = n;
            leaf
        })
        .collect::<Vec<_>>();
    let root = merkle_root(&leaves);
    let path = merkle_path(&leaves, 0);
    let proof = TxProof::from_block(&chain, 0).unwrap();
    proof.verify()?;
    peer.verify_identity()?;
    tx.verify_signature()?;
    assert_eq!(root_from_path(leaves[0], &path, 0), root);

    let vectors = json!({
        "spec": "SaveCoins protocol v5",
        "network": NETWORK,
        "hash": "SHA-512 (64 bytes, big-endian numeric comparison)",
        "signature": "P-521 ECDSA over SHA-512(\"SVC-SIGN-v2|\" || tx.canonical)",
        "genesis": {
            "index": chain.index,
            "timestamp": chain.timestamp,
            "target": to_hex(&chain.target),
            "miner": chain.miner,
            "tx_root": to_hex(&chain.tx_root),
            "nonce": chain.nonce,
            "hash": chain.hash_hex(),
            "coinbase": genesis_tx,
            "coinbase_id": genesis_tx.id_hex(),
            "header": Header::from_block(&chain),
        },
        "target_from_bits": {
            "bits_24": to_hex(&target_from_bits(24)),
            "bits_8": to_hex(&target_from_bits(8)),
        },
        "transaction": {
            "private_key_hex_test_only": secret,
            "public_key": tx.public_key,
            "address": tx.from,
            "canonical": String::from_utf8_lossy(&tx.canonical()),
            "signing_prehash": to_hex(&sha512(
                [b"SVC-SIGN-v2|".as_slice(), &tx.canonical()].concat().as_slice()
            )),
            "transaction": tx,
            "id": tx.id_hex(),
        },
        "peer_record": {
            "identity_private_key_hex_test_only": "01".repeat(66),
            "public_key": identity.public_key_hex(),
            "canonical": String::from_utf8_lossy(&peer.canonical()),
            "prehash": to_hex(&sha512(
                [b"SVC-PEER-v2|".as_slice(), &peer.canonical()].concat().as_slice()
            )),
            "record": peer,
        },
        "merkle": {
            "leaves": leaves.iter().map(to_hex).collect::<Vec<_>>(),
            "root": to_hex(&root),
            "path_leaf_0": path.iter().map(to_hex).collect::<Vec<_>>(),
        },
        "spv": {
            "mtpa_activation_height": MTP_ACTIVATION_HEIGHT,
            "proof": proof,
        },
        "signature_note": "ECDSA signatures are randomized; verify each sample signature against the stated prehash, do not byte-compare it.",
        "manifest": savecoins::core::chain::Chain::new().manifest(),
    });
    println!("{}", serde_json::to_string_pretty(&vectors)?);
    Ok(())
}
