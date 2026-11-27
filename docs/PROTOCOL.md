# Wire protocol and RPC

## Transport

All peer traffic runs over Arti onion-service streams. A node's identity is
`<56-char-base32>.onion:80`. Frames are newline-delimited UTF-8 JSON, maximum
4 MiB. Both ends may send at any time. Protocol version is **2**.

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
- `seeds.txt` contains user-supplied onion endpoints for first contact only;
  the software ships no seed nodes.

### Piece and transaction sync

- `request(index)` is answered with `piece(index, data)` if the block exists.
- The receiver verifies the contiguous height, the hash from the sender's
  manifest and full block validation before appending.
- New signed transactions are broadcast as `tx`; `mempool` snapshots in the
  handshake repair knowledge for peers that missed earlier broadcasts.
- Mempool is capped at 4,096 entries. Duplicate ids and invalid nonces are
  rejected without rebroadcast.

## Local HTTP JSON RPC

Default bind: `127.0.0.1:9400`. Browser dashboard at `/`.

| Method | Path | Description |
| --- | --- | --- |
| GET | `/api/status` | identity, height, bits, peers, DHT count, mempool, miner address |
| GET | `/api/tip` | tip height/hash/bits and next difficulty |
| GET | `/api/identity` | onion endpoint, identity key, DHT key |
| GET | `/api/manifest` | current torrent-style manifest |
| GET | `/api/blocks?from=0&count=50` | block summaries (max 500) |
| GET | `/api/block?index=N` | full block JSON |
| GET | `/api/template?miner=svc1…` | unsigned mining template |
| GET | `/api/peers` | known peer records |
| GET | `/api/dht` | signed directory records |
| GET | `/api/seeds` | first-contact roster |
| GET | `/api/mempool` | pending transactions (with computed ids) |
| GET | `/api/balance?address=svc1…` | account balance and nonce |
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
svc-wallet --wallet-dir /home/user/home new --name alice
svc-miner mine --address <svc1…> --node 127.0.0.1:9400 --blocks 1
svc-gui
```
