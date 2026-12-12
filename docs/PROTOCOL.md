# Wire protocol and RPC (`svc-v2`)

## Transport

Peer traffic runs over either Arti onion-service streams or ordinary clearnet
TCP. An onion identity is `<56-char-base32>.onion:80`; a clearnet identity is a
validated IPv4, bracketed IPv6, or DNS hostname with a non-zero port. Frames are
newline-delimited UTF-8 JSON, maximum 4 MiB. Both ends may send at any time.
A node listens for clearnet peers on `0.0.0.0:9411` by default and signs a record
for the detected default-route IPv4 address; `--no-clearnet` disables it. The
JSON RPC remains bound to `127.0.0.1` and is not part of the peer transport.

Wire protocol version is **4**. It uses SHA-512 consensus hashes, P-521 ECDSA
over full SHA-512 digests, fresh `svc-v2` genesis, signed onion/clearnet
endpoints, cumulative-work fork choice, Bitcoin-style target retargeting,
pending-nonce/replace-by-fee rules, Bitcoin-style size-based minimum fees quoted
by the node RPC, an editable default seed roster and full peer-list gossip.
Protocol 4 peers exchange `get_manifest` and cumulative work in `have` and
`manifest`, and automatically reorg onto a heavier branch. Do not mix these
peers with the retired `svc-tor-v1`, `svc-v1` or protocol-3 networks.

## Cryptography and versioning

`svc-v2` uses P-521 ECDSA with full SHA-512 prehashes. Unlike the old P-256
build, no digest is truncated.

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

The network id `svc-v2`, wire protocol **4**, wallet file version **3** and node
identity file version **2** are versioned independently. Old chains, wallets,
node identities and peer records are rejected rather than migrated.

## The big picture

No node has authority. A new node does only five things:

| Step | Plain-language job | Messages |
| --- | --- | --- |
| Meet | Paste one peer address, or use the bundled editable hint list. | endpoint string |
| Verify | Both sides show a self-signed identity card and the same genesis hash. | `hello`, `error` |
| Learn peers | Swap known-peer lists and store signed records in an XOR address book. | `peers`, `dht_put`, `dht_get`, `dht_data` |
| Sync | Compare work and manifests, then download only the missing or divergent blocks. | `manifest`, `have`, `get_manifest`, `request`, `piece` |
| Trade | Broadcast new transfers; a snapshot repairs peers that were offline. | `tx`, `mempool` |

`ping`/`pong` keep idle connections honest. Everything received is validated
locally: signatures, genesis, block hashes, balances, nonces and fees. Seeds are
hints, never rulers.

## Message reference (grouped by job)

```jsonc
// Verify — identity card + network choice
{"type":"hello","version":4,"peer":{ /* PeerRecord */ },"genesis":"<128-hex-char SHA-512>"}
{"type":"error","message":"…"}
{"type":"ping","nonce":123}
{"type":"pong","nonce":123}

// Learn peers — gossip + XOR address book
{"type":"peers","peers":[ /* PeerRecord… */ ],"hops":0}
{"type":"dht_put","records":[ /* PeerRecord… */ ],"hops":0}
{"type":"dht_get","target":"<64-byte hex key>"}
{"type":"dht_data","records":[ /* PeerRecord… */ ]}

// Sync — cumulative work, manifests, then only missing blocks
{"type":"manifest","genesis":"…","tip":"…","height":42,"pieces":["…"],"infohash":"…","work":1.23e151}
{"type":"have","height":42,"hashes":["<tip hash>"],"work":1.23e151}
{"type":"get_manifest"}
{"type":"request","index":43}
{"type":"piece","index":43,"data":"<base64 block JSON>"}

// Trade — signed transfers and snapshot repair
{"type":"tx","from":"svc1…","to":"svc1…","amount":1,"fee":0,"nonce":0,"timestamp":0,"public_key":"…","signature":"…"}
{"type":"mempool","txs":[ /* Transaction… */ ]}
```

`PeerRecord` (all fields besides the signature are signed):

```jsonc
{
  "onion":"abc…onion","port":80,"host":"","height":42,"tip":"<128 hex chars>",
  "last_seen":1760000000,"version":2,
  "public_key":"<compressed SEC1 P-521 key>",
  "signature":"<132-byte compact ECDSA signature>",
  "miner_address":"svc1…"
}
```

For a clearnet peer, `onion` is empty and `host` contains the IPv4 address, IPv6
address (without brackets) or DNS name; `port` is the TCP listener port. The
signature covers
`SVC-NODE-v2|transport|endpoint_host|port|height|tip|last_seen|version|public_key|miner_address`
hashed with full SHA-512 (P-521 accepts the full 64-byte digest without
truncation). Unsigned or invalid-endpoint records are rejected by `hello`,
gossip and the DHT. A node with both transports publishes two signed records
under the same node identity.

### Handshake

1. Both sides send `hello` with their signed record and genesis hash.
2. Version, genesis and record signature must match; otherwise `error`.
3. Each side sends peers, its own signed record via `dht_put`, DHT lookups for
   its own key and a random key, its chain manifest (height, per-block hashes,
   Merkle infohash and cumulative work), and its mempool snapshot.
4. If the remote manifest is heavier, the lagging side downloads the next piece
   or the divergent suffix; a taller but lighter chain is never adopted.

### Gossip and directory

- `peers` batches are merged and re-broadcast with `hops + 1` (limit 6).
- `dht_put` stores records for which fewer than `k - 1` closer nodes are known
  and forwards them toward closer nodes (limit 4 hops).
- `dht_get` asks for the `k = 20` closest records to a SHA-512/XOR key;
  `dht_data` returns them. Random lookups every 35 seconds discover nodes
  outside the current neighborhood.
- `seeds.default.txt` is a bundled, editable first-contact roster. The `svc-v2`
  template is empty so it cannot point at retired testnet peers; add one onion
  or clearnet endpoint you trust, or use `--bootstrap`. `seeds.txt` and
  `--no-default-seeds` add to or disable the roster. Seeds have no consensus
  authority and are not stored in the DHT unless their owner publishes a record.
- Every node shares its bounded known-peer roster in `peers` messages on each
  handshake and every 5-second maintenance tick, not only its own record.

### Piece and transaction sync

- `request(index)` is answered with `piece(index, data)` if the block exists.
- The receiver verifies the piece against the SHA-512 hash in the sender's
  manifest and validates linkage, target, proof of work, subsidy and every
  transaction before appending.
- When the first divergent index is below the local tip, the peer suffix is
  buffered in order and replayed from genesis through `Chain::replace`. The
  local chain switches only if the candidate has strictly more cumulative work,
  or wins the deterministic same-work/same-height tip-hash tie-break.
- On a reorganisation, transactions from the abandoned branch return to the
  mempool if they are still valid against the new account state.
- Every node re-announces `have` once a minute even without a new block. A
  lagging receiver replies with `get_manifest`, which heals missed broadcasts
  and temporary partitions.
- New signed transactions are broadcast as `tx`; `mempool` snapshots in the
  handshake repair knowledge for peers that missed earlier broadcasts.
- Mempool is capped at 4,096 entries. Duplicate ids and invalid nonces are
  rejected without rebroadcast.
- Senders use `/api/balance` `pending_nonce` so several transfers can be queued
  before a block. A transaction at an already-pending nonce must raise the fee
  to replace it; otherwise nonces must be consecutive with no gaps.
- Templates apply transactions in `(from, nonce, -fee, id)` order.

### Consensus and difficulty

Each block carries a 64-byte big-endian `target` (128 hex characters) instead
of an integer bit count. A block is valid when `SHA-512(block) <= target`, and
the target must equal the value computed from the previous interval. Every 10
blocks the node compares the 9 timestamp gaps in the interval with the
540-second target, clamps the observed span to 4x in either direction, and
scales the target by `actual / 540`:

```text
new_target = old_target * clamp(actual_span, 135, 2160) / 540
new_target = min(new_target, pow_limit)
```

`pow_limit` is the easiest target (8 leading zero bits). Difficulty moves in
both directions and there is no maximum, exactly as in Bitcoin; a decrease after
fast blocks is normal. The `/api/status` response reports both the readable
leading-zero `bits` and a continuous `difficulty` ratio relative to `pow_limit`,
so progress past the previous 24-bit ceiling remains visible.

Fork choice uses the same work measure: each block contributes
`2^512 / (target + 1)`, and the chain with the greater sum wins. Equal-work
chains of equal length are ordered by the lower tip hash so two honest nodes
cannot stay split forever.

### Initial distribution

There is **no premine or preset allocation**. A new data directory starts with
only the deterministic `svc-v2` genesis. Coins enter
circulation only through proof-of-work mining; the 50 SVC
subsidy (halved every 420,000 blocks) and all included fees go to the miner
address in that block. Total issuance is capped at 42,000,000 SVC; fees only
redistribute existing coins.

### Fees

The minimum/automatic fee is Bitcoin-style in its halving shape: `serialized_size × 1` base unit,
where `serialized_size` is the canonical payload byte length plus the 132-byte
compact P-521 signature. A typical transfer pays about 550 base units
(`~0.0000055 SVC`), far below the old `0.1 %` policy, and the fee does not grow
with the transferred amount. Wallets call `POST /api/fee` with the transaction
fields to get the authoritative quote; there is no user-editable fee in the
GUI, CLI or Android wallet. `check_transfer` rejects any lower fee, but higher
fees are allowed. The confirming block credits all included fees to its `miner`
address in addition to the current block subsidy; there is no privileged fee
collector.

## Local HTTP JSON RPC

Default bind: `127.0.0.1:9400` only. The RPC is never a P2P transport. A public
payment node keeps it on loopback, starts with `--public-api`, and puts a TLS
reverse proxy in front of only the payment routes; the RPC port itself is never
exposed. Browser dashboard at `/`.

The node creates a random 256-bit token in `<data-dir>/rpc-token` (0600 on
Unix). All state-changing or wallet-facing `/api/*` requests require
`Authorization: Bearer <token>` or `X-SVC-Token: <token>`. Only the read-only
dashboard endpoints (`/api/status`, `/api/tip`, `/api/blocks`, `/api/peers`,
`/api/mempool`) and static files are public by default. `svc-node`,
`svc-wallet`, `svc-miner` and `svc-gui` read the token from `--data-dir` /
`--rpc-data-dir` or accept `--rpc-token`.

`--public-api` adds the payment and mining surface without a token:
`/api/health`, `/api/status`, `/api/tip`, `/api/blocks`, `/api/chain`,
`/api/manifest`, `/api/block`, `/api/balance`, `/api/activity`, `/api/help`,
`/api/mempool`, `/api/peers`, `/api/template`, `POST /api/fee`,
`POST /api/tx` and `POST /api/block`. It never unlocks `/api/identity`,
`/api/dht`, `/api/seeds` or `POST /api/peers`. Public `POST /api/tx` is limited
to 30 submissions per source IP per minute and returns 429 when the budget is
exhausted. Public responses include permissive CORS headers and
`OPTIONS` returns 204. This mode is intended only behind a TLS reverse proxy;
see [`DEPLOY_PUBLIC_NODE.md`](DEPLOY_PUBLIC_NODE.md).

| Method | Path | Default | With `--public-api` |
| --- | --- | --- | --- |
| GET | `/api/health` | public | public |
| GET | `/api/status` | public | public |
| GET | `/api/tip` | public | public |
| GET | `/api/identity` | token | token |
| GET | `/api/manifest` | token | public |
| GET | `/api/blocks?from=0&count=50` | public (max 500) | public |
| GET | `/api/chain?from=0` | public (JSONL) | public |
| GET | `/api/block?index=N` | token | public |
| GET | `/api/template?miner=svc1…` | token | public |
| GET | `/api/peers` | public | public |
| GET | `/api/dht` | token | token |
| GET | `/api/seeds` | token | token |
| GET | `/api/mempool` | public | public |
| GET | `/api/balance?address=svc1…` | token | public |
| GET | `/api/activity?address=svc1…,svc1…` | token | public |
| POST | `/api/fee` | token | public |
| POST | `/api/tx` | token | public, 30/min/IP |
| POST | `/api/block` | token | public |
| POST | `/api/peers` | token | token |
| GET | `/api/help` | token | public |

Errors are HTTP 400 for invalid requests, 401 for missing/invalid token, 429
for an exhausted public transaction budget, and 500 for internal failures.
Body limit: 16 MiB.

## CLI examples

```bash
svc-node --data-dir data/v2 --rpc 127.0.0.1:9400
svc-node --data-dir data/v2b --rpc 127.0.0.1:9401 --bootstrap <a-onion>:80
svc-node --data-dir data/v2c --rpc 127.0.0.1:9402 --clearnet 203.0.113.7:9411 \
  --clearnet-bind 0.0.0.0:9411 --bootstrap <a-clearnet>:9411
svc-node --data-dir data/v2d --rpc 127.0.0.1:9403 --no-default-seeds
svc-wallet --wallet-dir data/wallet-v2 --rpc-data-dir data/v2 new --name alice
svc-miner --data-dir data/v2 mine --address <svc1…> --node 127.0.0.1:9400 --blocks 1
svc-node fetch-chain --node https://node.savecoin.eu --out /media/usb/chain.jsonl
svc-wallet --wallet-dir data/wallet-v2 export --name alice --out /media/usb/alice.svc-wallet
svc-wallet --wallet-dir data/wallet-v2 import --file /media/usb/alice.svc-wallet
svc-gui
```

`GET /api/chain` is the public chain backup. The response is exactly the
on-disk `chain.jsonl` format (one full block per line), so `?from=N` can resume
a partial copy and `svc-node fetch-chain` validates the whole file before
replacing the destination. Wallet export/import copies the encrypted wallet JSON
and validates its public-key/address pair; encrypted files keep their password.
