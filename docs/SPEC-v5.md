# SaveCoins Protocol v5 — Frozen Specification

**Specification version:** 5.0.0
**Freeze date:** 2026-12-22
**Network identifier:** `svc-v2` (SHA-512 / P-521, no premine)
**Reference implementation:** Rust `savecoins` 0.7.1 (`cargo test --all-targets`, `cargo run --example gen_vectors`)
**Canonical vectors:** [`docs/v5-vectors.json`](v5-vectors.json)
**Status:** Frozen for review and early-beta operation. Consensus-affecting changes require a new major protocol version and a new genesis; this document is immutable for v5.

> **Value notice:** Protocol v5 has not received an independent cryptographic or consensus audit. Do not treat early-beta coins as having monetary value until the review and pilot gates in [`docs/PUBLISH.md`](PUBLISH.md) are complete.

## 1. Changelog from the retired testnet

| Version | Change |
| --- | --- |
| v1–v4 (retired) | Experimental Tor-native chain, 1-minute retarget and old genesis. Chain history is incompatible and archived; no migration. |
| v5.0.0 | Fresh deterministic genesis with a `tx_root` Merkle commitment in every block; 300-second target blocks, 10-block retarget window, 2700-second epoch, 4× bidirectional clamp, 24-bit proof-of-work floor; median-past-time activation at height 12; frozen checkpoints; signed peer gossip with Sybil/Eclipse quotas, version floor `MIN_PROTOCOL_VERSION = 5`, bounded queues and per-connection rate limits; SPV headers and Merkle inclusion proofs over the public API. |

Do not replay blocks from a retired chain onto v5: the block canonical string, target and genesis hash all differ.

## 2. Cryptographic primitives

- **Hash:** SHA-512, 64-byte digests, compared as big-endian unsigned integers (`hash <= target`).
- **Signatures:** P-521 ECDSA over the **full 64-byte** SHA-512 prehash, domain-separated with `SVC-SIGN-v2|` for transactions and `SVC-PEER-v2|` for peer records. Signature bytes are compact fixed-width (132 bytes, 66 + 66). Signatures are randomized; conformance means verification succeeds, not byte-for-byte equality with a sample signature.
- **Address:** `svc1` + lowercase hex(SHA-512(compressed SEC1 P-521 public key)), 132 characters total.

## 3. Canonical encodings

All strings are UTF-8; integer fields are decimal without leading zeros.

| Object | Canonical bytes |
| --- | --- |
| Transaction id | `SHA512("svc-v2\|<from>\|<to>\|<amount>\|<fee>\|<nonce>\|<timestamp>\|<public_key>")` (signature excluded) |
| Transaction prehash | `SHA512("SVC-SIGN-v2\|" \|\| tx.canonical)` |
| Peer-record prehash | `SHA512("SVC-PEER-v2\|" \|\| record.canonical)` |
| Peer record | `SVC-NODE-v2\|<transport>\|<endpoint>\|<port>\|<height>\|<tip>\|<last_seen>\|<version>\|<public_key>\|<miner_address>` where `transport` is `onion` or `clearnet` |
| Block / header hash | `SHA512("SVC-BLOCK-v2\|<index>\|<previous_hash>\|<timestamp>\|<target>\|<miner>\|<tx_root>\|<txids joined by ','>\|<nonce>")` |
| Merkle parent | `SHA512(left \|\| right)`; odd levels duplicate the last leaf; empty tree root is 64 zero bytes |
| Manifest infohash | Merkle root of the ordered block hashes (one piece per block) |

`tx_root` is the Merkle root of the ordered transaction ids and is committed in the block hash. Adding it changed the block canonical format relative to pre-v5 chains, which is why v5 has a fresh genesis.

## 4. Consensus constants

| Constant | Value |
| --- | --- |
| `GENESIS_TIMESTAMP` | `1797000000` |
| `GENESIS_NONCE` | `13907518` |
| `GENESIS_HASH` | `0000008f08d55db5182576509f9df27ea7d6086bc797fb378320f476b019e4f905d66cc717393fbfed25ff5ecb334dce1ad37bfaa6386354080b964132564191` |
| `GENESIS_BITS` / `NETWORK_MIN_BITS` | `24` (release builds; unit tests use `8`) |
| `RETARGET_INTERVAL` | `10` blocks |
| `TARGET_BLOCK_SECONDS` | `300` |
| `TARGET_EPOCH_SECONDS` | `2700` (9 gaps in a 10-block window) |
| Retarget clamp | observed span clamped to `[675, 10800]` seconds (4× either direction) |
| `MTP_ACTIVATION_HEIGHT` | `12` |
| `MTP_WINDOW` | `11` previous blocks; new timestamp must exceed their median |
| `INITIAL_SUBSIDY` | `5,000,000,000` base units (50 SVC) |
| `HALVING_INTERVAL` | `420,000` blocks |
| `MAX_SUPPLY` | `4,200,000,000,000` base units (42,000,000 SVC), including the final-epoch rounding correction |
| `FEE_RATE_PER_BYTE` | `1` base unit per serialized byte; fee is paid to the confirming miner |
| `PROTOCOL_VERSION` / `MIN_PROTOCOL_VERSION` | `5` / `5` |
| `MAX_FRAME_BYTES` / `MAX_GOSSIP_HOPS` | `4,194,304` bytes / `6` |

`target_from_bits(b)` is `2^(512-b) - 1` (minimum positive target `1`). Genesis coinbase pays `5,000,000,000` base units to `genesis_address()` = `svc14bd4e5482d076a60428dd91080cce4de06f6e0eed861a3fdfa475883ec1c841e97b12d92b358e33afe76c2b62c6709f6cd038bc0e24255c567f3c25de672f8b1`.

## 5. Validation rules

1. Genesis hash and `tx_root` must match section 4 and the canonical vectors.
2. Block height is `previous.height + 1`; `previous_hash` equals the parent's hash; `timestamp > previous.timestamp` and `timestamp <= now + 120`.
3. From height 12, `timestamp > median(timestamps of previous 11 blocks)`.
4. `target == expected_target(parent history)` computed with the 10-block retarget and 4× clamp, never easier than `target_from_bits(24)`.
5. `hash(block) <= target`.
6. `tx_root == merkle_root(txids)`; first transaction is a coinbase matching `block_subsidy(index)`, `nonce == index`, `timestamp == block.timestamp`, `from == COINBASE`, empty signature/public key.
7. Remaining transactions have valid P-521 signatures, unique ids, sequential account nonces, sufficient balance for `amount + fee`, and `fee >= serialized_size(tx) * 1`.
8. Frozen checkpoints (height/hash pairs in `CHECKPOINTS`) are hard rejects even against a heavier fork. Genesis is checkpoint 0; later checkpoints are added only via signed releases.
9. Fork choice is highest cumulative proof of work among valid chains that satisfy all checkpoints. Cumulative work = sum over blocks of `2^512 / (target + 1)`.

The `1` base unit/byte floor is retained in 0.7.0 (~566 base units, or 0.00000566 SVC,
for a typical 566-byte P-521 transaction; the same nominal byte rate as Bitcoin's
1 sat/vB). Lowering the minimum fee is a consensus relaxation that old nodes would
reject, so it cannot be applied to the live SPEC-v5 chain without a coordinated
upgrade (`SPEC-v6.md` and a new genesis).

## 6. Network and light-client rules

- Handshake exchanges `Version` and `Verack` before any data messages; version `< 5` or `> 5` and non-matching genesis are rejected. Peer records must carry a valid P-521 identity signature to be gossiped.
- Peer store enforces at most 2 records per identity, 4 records per IPv4 /24 (or IPv6 /48 / onion prefix), 200 records per `addr` message, 48-hour gossip TTL, bounded outbound queues (256 messages), and 250 messages per 10 seconds per connection. Local peer scores are never gossiped or used in consensus.
- SPV header response (`Header`) carries the canonical header fields plus ordered `txids`; `TxProof` carries `header`, `txid`, `index` and `path`. Clients must validate genesis, linkage, target, PoW, `tx_root`, MTP and checkpoints locally before accepting a `TxProof`. A node's balance/activity response is not proof of payment.
- Public payment endpoints serve `/api/header`, `/api/headers`, `/api/proof`, `/api/checkpoints`, `/api/tip` and `/api/status` without a token. Node administration remains token-protected.

## 7. Canonical test vectors

Generated by `cargo run --example gen_vectors` from the frozen Rust implementation; full JSON in [`docs/v5-vectors.json`](v5-vectors.json). Test-only private scalars are included solely to reproduce signatures.

| Vector | Value |
| --- | --- |
| Genesis hash | `0000008f08d55db5182576509f9df27ea7d6086bc797fb378320f476b019e4f905d66cc717393fbfed25ff5ecb334dce1ad37bfaa6386354080b964132564191` |
| Genesis coinbase id / tx_root | `b66bc66090330ab51b708229497c1af0c7c6e6ca145223fb7089db105251b31145803b5ee8ad37ca0db066e5cc48d3646fb7853e600cf63c1b5b6cf091755a7a` |
| `target_from_bits(24)` | `000000ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff` |
| `target_from_bits(8)` (test profile) | `00ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff` |
| Sample tx id | `151eec3bd11fc4e8fb57ccfc9fc3c33c370e337c38d939aab36806fb4b1051e425f568f2256cf4c346dba25360225d1da0ec7915303cb1c7b9fd025528834f93` |
| Sample tx signing prehash | `c853bb94887c6231a92b4ec703cb17c4bad9f6e1f844afb7069908d3764a8597724181c4e6811bd62c3c17dc5c5ab0dc08d8a8dd4f7da2af4b42a27f909d3079` |
| Sample peer-record prehash | `b5d769f3616b733f53e4534cae6bc83dc3947e7c4403beaaa9fd4148a2bd85bb6e193ef8f5c07df3c0ba644ffec84879a1a7cd48c54472fc68e00c57242440f2` |
| Merkle root of leaves `01,02,03` (byte 63) | `7b8d0a5dacf30cb28cd53f6a592cfbc2e9e86d600b63dbd8da917c92192f71e4ba513162ee6322495f42dfa6e9f31826f0e677620a5048f03f63a1e7febb5016` |
| Genesis manifest infohash / work | genesis hash / `16777216.0` |

## 8. Conformance checklist

An independent implementation is v5-conformant when it passes all of the following:

- [ ] Reproduces `GENESIS_HASH`, coinbase id, `tx_root`, target-from-bits and the genesis manifest infohash from section 7.
- [ ] Verifies P-521 transaction signatures against `SVC-SIGN-v2|` prehashes and derives addresses from compressed public keys.
- [ ] Verifies signed peer records against `SVC-PEER-v2|` prehashes and rejects unsigned, stale or wrong-version gossip.
- [ ] Computes block hashes byte-identically, validates `tx_root`, PoW, retarget with 4× clamp, MTP from height 12, coinbase subsidy and frozen checkpoints.
- [ ] Chooses the highest cumulative-work valid chain and rejects any chain violating a checkpoint.
- [ ] Applies peer-store diversity quotas (2/identity, 4/network), 200-record gossip cap, bounded queues, per-connection message rate limits and version floor 5.
- [ ] Validates SPV headers locally and verifies a `TxProof` by recomputing the Merkle root from `(txid, path, index)` against `header.tx_root`, rejecting proofs for unverified headers.
- [ ] Uses the payment confirmation policy: locally SPV-verified and at least 1 / 3 / 6 confirmations for amounts up to 100 / 1,000 / above 1,000 SVC.
- [ ] Passes `cargo test --all-targets` against the reference vectors and fork/reorg/MTP/adversarial tests.

## 9. Publication and permanence

Freeze process: commit this spec, `docs/v5-vectors.json` and `examples/gen_vectors.rs`; publish a signed permanent git tag `v5.0.0-spec` (and the `v0.5.0` release tag) on GitHub; archive the tag, spec and vectors with a DOI (Zenodo) so citations remain stable. Any future consensus change must be published as `SPEC-v6.md` with a new genesis, not as an in-place edit to this file.
