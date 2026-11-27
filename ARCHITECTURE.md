# Architecture (Rust rewrite)

## Crate layout

Single Cargo package `savecoins`: one library and four binaries.

| Path | Responsibility |
| --- | --- |
| `src/core/hash.rs` | SHA3-256, hex/serde adapters, leading-zero-bit PoW check |
| `src/core/merkle.rs` | Merkle roots/paths for the piece infohash |
| `src/core/tx.rs` | Account transactions, canonical bytes, P-256 signing/verification, addresses |
| `src/core/chain.rs` | Blocks, genesis, difficulty, account replay, storage, manifest/pieces, mining template |
| `src/net/protocol.rs` | NDJSON frames, signed onion/clearnet peer records, gossip/DHT/mempool messages, base64 pieces |
| `src/net/endpoint.rs` | Shared onion/clearnet endpoint parsing and validation |
| `src/net/identity.rs` | Persistent P-256 node key used to sign directory records |
| `src/net/dht.rs` | Distributed peer directory keyed by XOR distance to peer endpoints |
| `src/net/seeds.rs` | I2P-style default seed roster plus user-maintained `seeds.txt` |
| `src/net/peers.rs` | Peer store, persistence, gossip merge |
| `src/net/arti.rs` | Embedded Arti client, onion service lifecycle, inbound/outbound streams |
| `src/node/rpc.rs` | Local HTTP JSON RPC + browser dashboard; wallet balance/history queries |
| `src/node/service.rs` | Node orchestration, premining, connections, gossip, DHT, piece/mempool sync |
| `src/wallet/` | Key files, encryption, transfer/message signing |
| `src/miner/` | Template mining loop |
| `src/bin/` | `svc-node`, `svc-wallet`, `svc-miner`, `svc-gui` |
| `web/` | Browser dashboard assets (embedded at compile time) |

## Startup flow

1. `svc-node` loads `chain.jsonl` and **replays every block** to rebuild account
   state. A missing file creates the deterministic fresh genesis.
2. `--premine N --premine-share <address>:<parts>` adds blocks below height N
   (once only) in a deterministic weighted sequence and persists them. The
   primary address is written into the node's signed record.
3. A persistent P-256 node identity is loaded from `node-id.json`.
4. Arti publishes a v3 onion service; its address is the node's primary network
   identity unless clearnet-only mode is used. `--clearnet` optionally advertises
   a validated TCP endpoint and `--clearnet-bind` selects its listener address.
5. A signed `PeerRecord` is inserted into the local DHT keyed by SHA3 of the
   transport and endpoint. A dual-transport node publishes one signed record per
   endpoint under the same identity. `seeds.default.txt`, `--bootstrap` and
   `seeds.txt` accept onion or clearnet first-contact hints;
   `--no-default-seeds` skips the bundled roster.
6. Local RPC starts for the CLIs, the browser dashboard and the native GUI.
7. Async loops accept onion streams and configured clearnet TCP streams, then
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
   closest to a given key under the XOR metric (`k = 20`). `DhtPut` propagates a
   published record toward the closest nodes; `DhtGet`/`DhtData` let a node ask
   neighbors for nodes near any key. Every 7 maintenance cycles a node queries a
   random key, which prevents the network from freezing into isolated islands.

The only centralized-looking input is the bundled `seeds.default.txt`: an I2P-style
reseed hint, not an authority. It is copied into the data directory and can be
edited or disabled, and it has no power over the DHT or chain. After the first
connection, every neighbor receives the node's full bounded peer roster, so
knowledge spreads between peers.

## Torrent-style sync and mempool sync

- `Manifest` lists one hash per block (one "piece") plus a Merkle `infohash`.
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

## Fees and participation

The automatic fee is 0.1 % of the transfer amount, rounded up to one base unit.
It is credited to the miner of the block that confirms the transfer, together
with the 50 SVC block reward. The GUI runs one throttled background miner:
pending transfers trigger a block immediately, otherwise it mines at most once
per `--mine-interval` (30 seconds by default). This distributes fees by work;
sharing them equally among all connected peers would need Sybil-resistant
identity or staking and is left as a launch task.

## Data files (all under `--data-dir`)

| File | Content |
| --- | --- |
| `chain.jsonl` | one JSON block per line, replayed at startup |
| `peers.json` | known onion peers with heights/tips |
| `dht.json` | signed directory records for nearby onions |
| `node-id.json` | persistent node signing key (0600 on Unix) |
| `seeds.txt` | user-maintained first-contact onions |
| `seeds.default.txt` | editable bundled first-contact roster |
| `arti-state/`, `arti-cache/` | Arti keys, state and directory cache (0700) |

Wallets live wherever `--wallet-dir` points; the published node in this
workspace uses `/home/user/home`.

## Security notes

- Onion services hide node locations. Peer records additionally carry a
  self-signature so gossip/DHT records cannot be attributed to a different key.
- Blocks and transactions are fully validated; the account model prevents
  double spends and nonce reuse.
- Proof of work is a testnet deterrent only; forks use block count, not
  accumulated work.
- Wallet encryption is PBKDF2 + AEAD, but the format is unaudited.
