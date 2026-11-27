# Wire protocol and RPC

## Transport

All peer traffic runs over Arti onion-service streams. A node's identity is
`<56-char-base32>.onion:80`. Frames are newline-delimited UTF-8 JSON, maximum
4 MiB. Both ends may send at any time. Protocol version is **3**; v3 adds
pending-nonce/replace-by-fee rules, rounded-up minimum fees, an editable default
seed roster and full peer-list gossip. Do not mix v2 and v3 peers.

## Peer messages

```jsonc
{"type":"hello","version":2,"peer":{ /* PeerRecord */ },"genesis":"<hex>"}
{"type":"peers","peers":[ /* PeerRecord… */ ],"hops":0}
{"type":"dht_put","records":[ /* PeerRecord… */ ],"hops":0}
{"type":"dht_get","target":"<32-byte hex key>"}
{"type":"dht_data","records":[ /* PeerRecord… */ ]}
{"type":"ping","nonce":123}
{"type":"pong","nonce":123}
{"type":"manifest","genesis":"…","tip":"…","height":42,"pieces":["…"],"infohash":"…"}
{"type":"have","height":42,"hashes":["<tip hash>"]}
{"type":"request","index":43}
{"type":"piece","index":43,"data":"<base64 block JSON>"}
{"type":"tx","from":"svc1…","to":"svc1…","amount":1,"fee":0,"nonce":0,"timestamp":0,"public_key":"…","signature":"…"}
{"type":"mempool","txs":[ /* Transaction… */ ]}
{"type":"error","message":"…"}
```

`PeerRecord` (all fields besides onion/port are signed):

```jsonc
{
  "onion":"abc…onion","port":80,"height":42,"tip":"<hex>",
  "last_seen":1760000000,"version":2,
  "public_key":"<compressed SEC1 P-256 key>",
  "signature":"<64-byte compact ECDSA signature>",
  "miner_address":"svc1…"
}
```

The signature covers `SVC-NODE-v1|onion|port|height|tip|last_seen|version|
public_key|miner_address` hashed with SHA3-256. Unsigned records are rejected by
`hello`, gossip and the DHT.

### Handshake

1. Both sides send `hello` with their signed record and genesis hash.
2. Version, genesis and record signature must match; otherwise `error`.
3. Each side sends peers, its own signed record via `dht_put`, DHT lookups for
   its own key and a random key, its chain manifest, and its mempool snapshot.
4. If the remote tip is taller, the lagging side requests the next piece.

### Gossip and directory

- `peers` batches are merged and re-broadcast with `hops + 1` (limit 6).
- `dht_put` stores records for which fewer than `k - 1` closer nodes are known
  and forwards them toward closer nodes (limit 4 hops).
- `dht_get` asks for the `k = 20` closest records to a SHA3/XOR key; `dht_data`
  returns them. Random lookups every 35 seconds discover nodes outside the
  current neighborhood.
- `seeds.default.txt` is an I2P-style bundled, editable first-contact roster
  (currently the creator onion). `--bootstrap`, `seeds.txt` and
  `--no-default-seeds` add to, replace, or disable it. Seeds have no consensus
  authority and are not stored in the DHT unless their owner publishes a record.
- Every node shares its bounded known-peer roster in `Peers` messages on each
  handshake and every 5-second maintenance tick, not only its own record.

### Piece and transaction sync

- `request(index)` is answered with `piece(index, data)` if the block exists.
- The receiver verifies the contiguous height, the hash from the sender's
  manifest and full block validation before appending.
- New signed transactions are broadcast as `tx`; `mempool` snapshots in the
  handshake repair knowledge for peers that missed earlier broadcasts.
- Mempool is capped at 4,096 entries. Duplicate ids and invalid nonces are
  rejected without rebroadcast.
- Senders use `/api/balance` `pending_nonce` so several transfers can be queued
  before a block. A transaction at an already-pending nonce must raise the fee
  to replace it; otherwise nonces must be consecutive with no gaps.
- Templates apply transactions in `(from, nonce, -fee, id)` order.

### Fees

The minimum/automatic fee is `ceil(amount / 1000)`, floor 1 base unit for a
non-zero transfer. `check_transfer` rejects any lower fee, but higher fees are
allowed. The confirming block credits all included fees to its `miner` address
in addition to the 50 SVC coinbase; there is no privileged fee collector.

## Local HTTP JSON RPC

Default bind: `127.0.0.1:9400`. Browser dashboard at `/`.

| Method | Path | Description |
| --- | --- | --- |
| GET | `/api/status` | identity, height, bits, peers, DHT count, mempool, miner, fee policy |
| GET | `/api/tip` | tip height/hash/bits and next difficulty |
| GET | `/api/identity` | onion endpoint, identity key, DHT key |
| GET | `/api/manifest` | current torrent-style manifest |
| GET | `/api/blocks?from=0&count=50` | block summaries (max 500) |
| GET | `/api/block?index=N` | full block JSON |
| GET | `/api/template?miner=svc1…` | unsigned mining template |
| GET | `/api/peers` | known peer records |
| GET | `/api/dht` | signed directory records |
| GET | `/api/seeds` | active first-contact rosters (default + user) |
| GET | `/api/mempool` | pending transactions (with computed ids) |
| GET | `/api/balance?address=svc1…` | balance, confirmed nonce, `pending_nonce`, fee policy |
| GET | `/api/activity?address=svc1…,svc1…` | confirmed + pending transactions for one or more addresses, newest first |
| POST | `/api/tx` | submit signed transaction JSON |
| POST | `/api/block` | submit mined block JSON |
| POST | `/api/peers` | `{"endpoint":"<onion>:80"}` (also saved to `seeds.txt`) |
| GET | `/api/help` | endpoint list |

Errors are HTTP 400 with `{"error":"…"}`. Body limit: 16 MiB.

## CLI examples

```bash
svc-node --data-dir data/a --rpc 127.0.0.1:9400 --miner <svc1…> --premine 29
svc-node --data-dir data/b --rpc 127.0.0.1:9401 --bootstrap <a-onion>:80
svc-node --data-dir data/c --rpc 127.0.0.1:9402 --no-default-seeds
svc-wallet --wallet-dir /home/user/home new --name alice
svc-miner mine --address <svc1…> --node 127.0.0.1:9400 --blocks 1
svc-gui
```
