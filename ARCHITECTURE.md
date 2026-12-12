# Architecture (Rust rewrite)

## Crate layout

Single Cargo package `savecoins`: one library and four binaries, plus a separate
native Android project in `android/`.

| Path | Responsibility |
| --- | --- |
| `src/core/hash.rs` | SHA-512 consensus hashes, hex/serde adapters, leading-zero-bit PoW check |
| `src/core/merkle.rs` | Merkle roots/paths for the piece infohash |
| `src/core/tx.rs` | Account transactions, canonical bytes, P-521 signing/verification over SHA-512, addresses |
| `src/core/chain.rs` | Blocks, genesis, difficulty, account replay, storage, manifest/pieces, mining template |
| `src/net/protocol.rs` | NDJSON frames, signed onion/clearnet peer records, gossip/DHT/mempool messages, base64 pieces |
| `src/net/endpoint.rs` | Shared onion/clearnet endpoint parsing and validation |
| `src/net/identity.rs` | Persistent P-521 node key used to sign directory records |
| `src/net/dht.rs` | Distributed peer directory keyed by XOR distance to SHA-512 endpoint keys |
| `src/net/seeds.rs` | I2P-style default seed roster plus user-maintained `seeds.txt` |
| `src/net/peers.rs` | Peer store, persistence, gossip merge |
| `src/net/arti.rs` | Embedded Arti client, onion service lifecycle, inbound/outbound streams |
| `src/node/rpc.rs` | Loopback HTTP JSON RPC with bearer-token auth, optional payment allowlist (`--public-api`) + read-only browser dashboard |
| `src/node/service.rs` | Node orchestration, connections, gossip, DHT, piece/mempool sync |
| `src/wallet/` | Key files, PBKDF2-HMAC-SHA512 encryption, transfer/message signing |
| `src/miner/` | Explicit template mining loop |
| `src/bin/` | `svc-node`, `svc-wallet`, `svc-miner`, `svc-gui` |
| `web/` | Browser dashboard assets (embedded at compile time) |
| `android/app/src/main/java/eu/savecoin/wallet/` | Android GUI, P-521 wallet/signer, HTTPS node client, Keystore storage |

## Startup flow

1. `svc-node` resolves the RPC bearer token: `--rpc-token`, or a random
   256-bit token read/created in `<data-dir>/rpc-token` (0600 on Unix).
2. `svc-node` loads `chain.jsonl` and **replays every block** to rebuild account
   state. A missing file creates the deterministic fresh `svc-v2` genesis.
   Old `svc-tor-v1` and `svc-v1` chains and wallets are not compatible.
3. A persistent P-521 node identity is loaded from `node-id.json`.
4. Arti publishes a v3 onion service; its address is the node's primary network
   identity unless clearnet-only mode is used. By default a second peer listener
   binds `0.0.0.0:9411` and advertises the detected default-route IPv4 address.
   `--clearnet` overrides the advertised endpoint, `--clearnet-bind` overrides
   the listener address/port, `--clearnet-port` changes the automatic port, and
   `--no-clearnet` restores onion-only operation. The JSON RPC remains loopback
   and authenticated.
5. A signed `PeerRecord` is inserted into the local DHT keyed by SHA-512 of the
   transport and endpoint. A dual-transport node publishes one signed record per
   endpoint under the same identity. `seeds.default.txt`, `--bootstrap` and
   `seeds.txt` accept onion or clearnet first-contact hints;
   `--no-default-seeds` skips the bundled roster.
6. Local RPC starts for the CLIs, the browser dashboard, the native GUI and
   mobile clients. State-changing and wallet-facing endpoints require the
   bearer token; the dashboard uses a small public read-only subset. With
   `--public-api`, a TLS-fronted node additionally allows payment reads and
   rate-limited `POST /api/tx`, while block/peer/template/identity/DHT/seed
   control stays token-only.
7. Async loops accept onion streams and public clearnet TCP streams, then
   run 5-second maintenance: re-advertise signed records, share the full known
   peer roster, issue DHT lookups, reconnect to known/nearby peers, ping.

## Connection state machine

```
Arti DataStream ── compat() ─┐
                              ├─ tokio split ─┬─ writer task (outbound queue)
Tokio TcpStream ─────────────┘                └─ reader loop (protocol decoder)
```

Both transports carry the same NDJSON messages. Outbound onion endpoints are
dialed through the embedded Arti client; clearnet endpoints are dialed with
`TcpStream::connect`.

Both sides send `Hello` with a signed record, the genesis hash and (if any) a
full mempool snapshot. Receivers validate the signature, protocol version and
genesis, then exchange peer lists, DHT records, manifests and mempools before
requesting missing pieces. Broadcasts use per-connection unbounded queues so
the reader never blocks on gossip.

## Decentralized discovery

Unlike plain flooding, discovery has two layers:

1. **Gossip** — `Peers` batches spread newly learned nodes through the connected
   mesh with a hop limit of 6. Records are only accepted when their self-signature
   verifies.
2. **Distributed directory** — each node stores signed records for endpoints
   closest to a given 64-byte SHA-512 key under the XOR metric (`k = 20`).
   `DhtPut` propagates a published record toward the closest nodes;
   `DhtGet`/`DhtData` let a node ask neighbors for nodes near any key. Every 7
   maintenance cycles a node queries a random key, which prevents the network
   from freezing into isolated islands.

The only centralized-looking input is `seeds.default.txt`: an I2P-style reseed
hint, not an authority. The bundled `svc-v2` template is empty; it is copied into
the data directory and can be edited or disabled, and it has no power over the
DHT or chain. After the first
connection, every neighbor receives the node's full bounded peer roster, so
knowledge spreads between peers.

## Torrent-style sync and mempool sync

- `Manifest` lists one SHA-512 hash per block (one "piece") plus a Merkle `infohash`.
- `Have` advertises a tip; `Request { index }` asks for one block.
- `Piece { index, data }` carries base64 JSON of a block. It is appended only if
  it is the next contiguous height, matches the sender's manifest and passes
  full consensus validation.
- A `Tx` is validated and broadcast immediately. A `Mempool` snapshot in the
  handshake covers peers that were offline when the transaction was submitted;
  duplicates are rejected by id and nonce checks.
- Mempool size is capped at 4,096 pending transactions per node.
- Wallets use the highest pending nonce for a sender, and higher-fee
  replacement at an existing nonce, so sequential transfers can be broadcast
  before the next block. Templates sort by sender and nonce before fee so a
  later nonce cannot jump ahead of an earlier one.

## Fees and mining

The automatic fee follows Bitcoin's size-based model: the serialized
transaction size (canonical payload plus compact P-521 signature) multiplied by
1 base unit per byte, the equivalent of Bitcoin's 1 sat/vB relay floor. It is
independent of the transferred amount. Wallets ask `POST /api/fee` for the
quote and cannot set a custom fee. The fee is credited to the miner of the
block that confirms the transfer, together with the Bitcoin-style 100 SVC block
subsidy, halved every 210,000 blocks. The halving schedule has a hard cap of
42,000,000 SVC; the final emitting epoch absorbs integer-rounding dust so total
issuance hits the cap exactly.

There is no premine. Blocks are produced by proof of work through an explicit
`svc-miner` command, the GUI Miner tab, or the GUI's continuous auto-miner,
which pays the default local wallet. Auto-mining can be disabled with
`--no-auto-mine` or the Miner tab toggle.

## Data files (all under `--data-dir`)

| File | Content |
| --- | --- |
| `rpc-token` | random 256-bit bearer token (0600 on Unix) |
| `chain.jsonl` | one JSON block per line, replayed at startup |
| `peers.json` | known peers with heights/tips |
| `dht.json` | signed directory records for nearby endpoints |
| `node-id.json` | persistent node signing key (0600 on Unix) |
| `seeds.txt` | user-maintained first-contact endpoints |
| `seeds.default.txt` | editable bundled first-contact roster |
| `arti-state/`, `arti-cache/` | Arti keys, state and directory cache (0700) |

Wallets live wherever `--wallet-dir` points. Wallet files are version 3, hold a
P-521 private scalar, and use PBKDF2-HMAC-SHA512 + AES-256-GCM when a password is
set.

## Android client

`android/` is a standalone Gradle project. It does not embed a node or a chain;
it is a key holder and signer plus a thin HTTPS client:

- `SvcWallet` mirrors `core::tx` and `wallet`: P-521 key generation/import,
  compressed SEC1 public keys, `svc1` addresses, the exact canonical transaction
  string, the `SVC-SIGN-v2` domain separator, and fixed-width `r || s`
  signatures. BouncyCastle supplies the curve arithmetic; no platform EC
  provider is assumed.
- `WalletStore` seals the 66-byte private scalar with an AES-256-GCM key in the
  Android Keystore. `allowBackup=false` keeps the sealed blob out of cloud
  backups; the user must export the plaintext wallet JSON for recovery.
- `NodeClient` talks to `/api/health`, `/api/status`, `/api/blocks`,
  `/api/balance`, `/api/activity` and `POST /api/tx`, with an optional bearer
  token for private nodes.
- `MainActivity` is the GUI: create/import/export, balance/nonce, recent
  activity, and a send form that signs locally and only transmits the signed
  transaction.

Trust model: the node is trusted for chain reads (no SPV proofs yet), so it can
lie or censor, but it never receives the private key and cannot forge the
signature. The public API deliberately omits peer/block/template/identity/DHT
control, and the reverse proxy should expose only the payment allowlist. See
[`docs/ANDROID.md`](docs/ANDROID.md) and
[`docs/DEPLOY_PUBLIC_NODE.md`](docs/DEPLOY_PUBLIC_NODE.md).

## Security notes

- Onion services hide node locations. Peer records additionally carry a
  self-signature so gossip/DHT records cannot be attributed to a different key.
- Blocks and transactions are fully validated; the account model prevents
  double spends and nonce reuse.
- The RPC is loopback-only and token-authenticated. The public dashboard has a
  deliberately small read-only endpoint set. A public payment node adds the
  wallet-read, chain-backup, mining-template, signed-transaction and
  mined-block routes, rate-limits submissions, and must sit behind a TLS
  reverse proxy; the RPC port itself is never exposed.
- Proof of work is not a security guarantee yet, but forks follow Bitcoin's
  heaviest-chain rule: cumulative work decides, and the candidate is replayed
  from genesis before switching. Sybil/Eclipse defenses remain open launch
  tasks.
- Wallet encryption and signature canonicalization are unaudited.
