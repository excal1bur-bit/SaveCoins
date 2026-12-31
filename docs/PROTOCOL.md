# Wire protocol and RPC (`svc-v2`)

> **Frozen at protocol v5.0.0 (2026-12-22).** Normative consensus constants,
> canonical encodings and conformance vectors live in [`SPEC-v5.md`](SPEC-v5.md)
> and [`v5-vectors.json`](v5-vectors.json). This document explains the wire and
> RPC design; any consensus-affecting change requires a new major version and a
> new genesis.

## Transport

Peer traffic runs over either Arti onion-service streams or ordinary clearnet
TCP. An onion identity is `<56-char-base32>.onion:80`; a clearnet identity is a
validated IPv4, bracketed IPv6, or DNS hostname with a non-zero port. Frames are
newline-delimited UTF-8 JSON, maximum 4 MiB. Both ends may send at any time.
A node listens for clearnet peers on `0.0.0.0:9411` by default and signs a record
for the detected default-route IPv4 address; `--no-clearnet` disables it. The
JSON RPC remains bound to `127.0.0.1` and is not part of the peer transport.

When Arti/Tor is enabled (the default for the desktop GUI child and Android
node), **every outbound dial is tunneled through Tor** — both `.onion` peers and
clearnet seeds/peers such as `node.savecoin.eu:9411` (the latter via a Tor exit).
The bootstrap operator therefore sees a Tor-exit source address, not the
joining node's real IP. Direct clearnet TCP is used only by an explicit
`--no-tor` fallback. Wallet nodes default to `--no-clearnet` and publish only
their signed onion record.

Wire protocol version is **5** (Bitcoin-style gossip/consensus). It uses
SHA-512 consensus hashes, P-521 ECDSA over full SHA-512 digests, a fresh
`svc-v2` genesis, signed onion/clearnet endpoints, cumulative-proof-of-work
fork choice, Bitcoin-style target retargeting, pending-nonce/replace-by-fee
rules, and Bitcoin-style size-based minimum fees quoted by the node RPC.
Protocol 5 peers use a Bitcoin-like handshake (`version`/`verack`), address
gossip (`getaddr`/`addr`), inventory announcements (`inv`), and block fetches
(`getdata`/`block`). Do not mix these peers with retired v1/v2/v3/v4 networks.

## Cryptography and versioning

`svc-v2` uses P-521 ECDSA with full SHA-512 prehashes. No digest is truncated.

| Item | Encoding |
| --- | --- |
| Curve | NIST P-521 (secp521r1) |
| Public key | compressed SEC1, 67 bytes (134 hex chars) |
| Signature | compact fixed-width ECDSA, 132 bytes (264 hex chars) |
| Address | `svc1` + SHA-512(compressed public key), 128 hex chars |
| Transaction id / prehash | SHA-512 over the canonical fields; signatures sign `SHA-512("SVC-SIGN-v2" \| canonical(tx))` |
| Message prehash | `SHA-512("SVC-MESSAGE-v2" \| message)` |
| Peer-record prehash | `SHA-512("SVC-PEER-v2" \| canonical(record))` |
| Block id | `SHA-512("SVC-BLOCK-v2" \| block fields)` |

Network id `svc-v2`, wire protocol **5**, wallet file version **3** and node
identity file version **2** are versioned independently. Old chains, wallets,
node identities and peer records are rejected rather than migrated.

## The big picture (Bitcoin-style)

No node has authority. A new node does:

| Step | Plain-language job | Messages |
| --- | --- | --- |
| Meet | Paste one peer address, or use the bundled editable hint list. | endpoint string |
| Handshake | Exchange version/genesis/height/work and ack. | `version`, `verack`, `error` |
| Learn peers | Ask for and gossip known peer addresses. | `getaddr`, `addr` |
| Sync | Compare cumulative work/manifests, then download missing or divergent blocks. | `manifest`, `getmanifest`, `inv`, `getdata`, `block` |
| Trade | Broadcast signed transfers; mempool snapshot repairs missed txs. | `tx`, `mempool` |

`ping`/`pong` keep idle connections honest. Everything received is validated
locally: signatures, genesis, block hashes, targets/PoW, balances, nonces and
fees. Seeds/bootstrap peers are hints, never rulers.

## Message reference

```jsonc
// Handshake
{"type":"version","version":5,"peer":{ /* PeerRecord */ },"genesis":"<128-hex-char SHA-512>","height":42,"work":1.23}
{"type":"verack"}
{"type":"error","message":"…"}

// Peer discovery (Bitcoin getaddr/addr)
{"type":"getaddr"}
{"type":"addr","peers":[ /* PeerRecord… */ ],"hops":0}

// Liveness
{"type":"ping","nonce":123}
{"type":"pong","nonce":123}

// Sync (cumulative work, manifests, blocks)
{"type":"manifest","genesis":"…","tip":"…","height":42,"pieces":["…"],"infohash":"…","work":1.23e151}
{"type":"getmanifest"}
{"type":"inv","height":42,"hashes":["<tip hash>"],"work":1.23e151}
{"type":"getdata","index":43}
{"type":"block","index":43,"data":"<base64 block JSON>"}

// Transactions
{"type":"tx","from":"svc1…","to":"svc1…","amount":1,"fee":0,"nonce":0,"timestamp":0,"public_key":"…","signature":"…"}
{"type":"mempool","txs":[ /* Transaction… */ ]}
```

`PeerRecord` (all fields besides the signature are signed):

```jsonc
{
  "onion":"abc…onion","port":80,"host":"","height":42,"tip":"<128 hex chars>",
  "last_seen":1760000000,"version":5,
  "public_key":"<compressed SEC1 P-521 key>",
  "signature":"<132-byte compact ECDSA signature>",
  "miner_address":"svc1…"
}
```

For a clearnet peer, `onion` is empty and `host` contains the IPv4 address, IPv6
address (without brackets) or DNS name; `port` is the TCP listener port. The
signature covers
`SVC-NODE-v2|transport|endpoint_host|port|height|tip|last_seen|version|public_key|miner_address`
hashed with full SHA-512. Unsigned or invalid-endpoint records are rejected.

### Handshake

1. Both sides send `version` with their signed record, genesis hash, height and cumulative work.
2. Version, genesis and record signature must match; otherwise `error`.
3. Each side replies `verack`, sends `getaddr`, advertises known peers via `addr`, sends its manifest, and sends its mempool snapshot.
4. If the remote chain has more cumulative work, the lagging side downloads missing/divergent blocks.

### Gossip and peer discovery

- `addr` batches hold at most 200 signed records; they are merged into the local peer store and re-broadcast with `hops + 1` (limit 6). Every node advertises its own signed onion (and optional clearnet) records so peers register and retain it.
- `getaddr` returns a bounded set of known peers.
- `seeds.default.txt` is a bundled, editable first-contact roster pointing at `node.savecoin.eu:9411` for bootstrapping the live `svc-v2` chain. `--bootstrap` and `seeds.txt` add first contacts; `--no-default-seeds` disables the bundled roster for private networks. Seeds have no consensus authority.
- Every 5 seconds each node re-announces its tip (`inv`), sends a bounded signed `addr` roster only to handshaked peers, and refreshes node lists via `getaddr`, so nodes automatically check each other for blockchain and peer-list updates.

### Block and transaction sync

- Linear initial-block-download and live-tip requests are steered to the **active peer with the greatest advertised height whose manifest matches our chain** (same genesis and the peer's block at our height equals our tip hash). An in-flight guard de-duplicates the `version`/`verack`/`manifest`/`inv`/maintenance triggers, and the 5-second maintenance tick retries a stalled request after 20 s. Divergent chains use the separate fork-pull path.
- `getdata(index)` is answered with `block(index, data)` if the block exists.
- A retransmitted block for an index already accepted (identical hash) is ignored without penalty; conflicting stale blocks are scored.
- The receiver verifies the block hash against the sender's manifest when available and validates linkage, target, proof of work, subsidy and every transaction before appending.
- When the first divergent index is below the local tip, the peer suffix is buffered in order and replayed through `Chain::replace`. The local chain switches only if the candidate has strictly more cumulative work, or wins the deterministic same-work/same-height tip-hash tie-break.
- On a reorganisation, transactions from the abandoned branch return to the mempool if they are still valid against the new account state.
- New signed transactions are broadcast as `tx`; `mempool` snapshots repair peers that missed earlier broadcasts.
- Mempool is capped at 4,096 entries. Duplicate ids and invalid nonces are rejected.
- Senders use `/api/balance` `pending_nonce` so several transfers can be queued before a block. A transaction at an already-pending nonce must raise the fee to replace it; otherwise nonces must be consecutive with no gaps.

### Consensus and difficulty

Each block carries a 64-byte big-endian `target` (128 hex characters). A block is valid when `SHA-512(block) <= target`, and the target must equal the value computed from the previous interval. The chain targets one block every **300 seconds (five minutes)**. Every 10 blocks the node compares the 9 timestamp gaps in the interval with the 2700-second target, clamps the observed span to 4x in either direction, and scales the target by `actual / 2700`:

```text
new_target = old_target * clamp(actual_span, 675, 10800) / 2700
new_target = min(new_target, pow_limit)
```

`pow_limit` is the easiest allowed target (`2^488 - 1`, 24 leading zero bits). Genesis starts at that floor and difficulty never drops below it. Difficulty moves in both directions and there is no maximum. Fork choice uses cumulative work: each block contributes `2^512 / (target + 1)`, and the chain with the greater sum wins. Equal-work chains of equal length are ordered by the lower tip hash.

### Initial distribution

There is **no premine or preset allocation**. A new data directory starts with only the deterministic `svc-v2` genesis. Coins enter circulation only through proof-of-work mining; the 50 SVC subsidy (halved every 420,000 blocks) and all included fees go to the miner address in that block. Total issuance is capped at 42,000,000 SVC.

### Fees

Minimum/automatic fee is `serialized_size × 1` base unit, where `serialized_size` is the canonical payload byte length plus the 132-byte compact P-521 signature. Wallets call `POST /api/fee` for the authoritative quote. Lower fees are rejected; higher fees are allowed. Fees go to the confirming block miner.

## Local HTTP JSON RPC

Default bind: `127.0.0.1:9400` only. The RPC is never a P2P transport. A public
payment node keeps it on loopback, starts with `--public-api`, and puts a TLS
reverse proxy in front of only the payment routes.

The node creates a random 256-bit token in `<data-dir>/rpc-token` (0600 on
Unix). State-changing or sensitive `/api/*` requests require
`Authorization: Bearer <token>` or `X-SVC-Token: <token>`. Read-only dashboard
endpoints (`/api/health`, `/api/status`, `/api/tip`, `/api/blocks`, `/api/chain`,
`/api/peers`, `/api/nodes/active`, `/api/mempool`, `/api/header`, `/api/headers`,
`/api/proof`, `/api/checkpoints`) and static files are public by default.

`--public-api` also unlocks payment/mining read/write routes: `/api/manifest`,
`/api/block`, `/api/balance`, `/api/activity`, `/api/help`, `/api/template`,
`POST /api/fee`, `POST /api/tx`, `POST /api/block`. It never unlocks
`/api/identity`, `/api/seeds`, `/api/peers/status`, `POST /api/peers`,
`POST /api/peers/clear` or `POST /api/peers/resume`. Public reads and submissions
are rate-limited per source IP (reverse proxy plus a node backstop): 30
unauthenticated `POST /api/tx` or `POST /api/block` per IP/minute, and 1800
public GETs per IP/minute before 429.

| Method | Path | Default | With `--public-api` |
| --- | --- | --- | --- |
| GET | `/api/health` | public | public |
| GET | `/api/status` | public | public |
| GET | `/api/tip` | public | public |
| GET | `/api/identity` | token | token |
| GET | `/api/manifest` | token | public |
| GET | `/api/blocks?from=0&count=50` | public | public |
| GET | `/api/chain?from=0` | public (JSONL) | public |
| GET | `/api/block?index=N` | token | public |
| GET | `/api/header?index=N` | public (SPV header) | public |
| GET | `/api/headers?from=0&count=100` | public (≤1000) | public |
| GET | `/api/proof?txid=<128 hex>` | public (Merkle proof) | public |
| GET | `/api/checkpoints` | public | public |
| GET | `/api/template?miner=svc1…` | token | public |
| GET | `/api/peers` | public | public |
| GET | `/api/nodes/active` | public | public (synced nodes seen < 5 min; also written to `active-nodes.json`) |
| GET | `/api/seeds` | token | token |
| GET | `/api/mempool` | public | public |
| GET | `/api/balance?address=svc1…` | token | public |
| GET | `/api/activity?address=svc1…` | token | public |
| POST | `/api/fee` | token | public |
| POST | `/api/tx` | token | public (rate-limited) |
| POST | `/api/block` | token | public |
| POST | `/api/peers` | token | token |
| GET | `/api/peers/status` | token | token |
| POST | `/api/peers/clear` | token | token (non-destructive P2P pause) |
| POST | `/api/peers/resume` | token | token (re-enables P2P and redials seeds) |

> The destructive `POST /api/peers/wipe` endpoint was removed in 0.7.1; resetting
> the peer roster now requires shell/filesystem access to the data directory.
| GET | `/api/help` | token | public |

Errors are HTTP 400/401/429/500. Body limit: 16 MiB.

## SPV headers, proofs and payment requests

Each block header commits `tx_root`, the Merkle root of the ordered transaction
ids, inside its canonical hash. `/api/headers` returns contiguous header objects
(index, previous_hash, timestamp, target, nonce, miner, tx_root, txids) so a
wallet can verify linkage, retarget, PoW, median-past-time and checkpoints
locally. `/api/proof?txid=…` returns `{header, txid, index, path}`; the wallet
recomputes `root_from_path(txid, path, index) == header.tx_root` and accepts the
proof only if `header` is in its locally verified chain. A node's balance or
activity response is never proof of settlement.

Payment requests use `svc:<address>?amount=<base units>&label=<text>&note=<text>`
(or the equivalent JSON object). Wallets treat a confirmed incoming payment as
settled only when it is SPV-verified and has at least 1, 3 or 6 confirmations for
amounts up to 100 SVC, up to 1,000 SVC, or above 1,000 SVC respectively.

## CLI examples

```bash
# Start a main node
svc-node --data-dir data/main --rpc 127.0.0.1:9400

# Start another node and bootstrap from the main node
svc-node --data-dir data/node2 --rpc 127.0.0.1:9402 \
  --bootstrap <main-node-ip>:9411 --no-tor --no-default-seeds

# Add a peer at runtime (token required)
curl -X POST http://127.0.0.1:9400/api/peers \
  -H 'Authorization: Bearer <rpc-token>' \
  -d '{"endpoint":"node.example.org:9411"}'
```
