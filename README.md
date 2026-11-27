# SaveCoins (SVC) — Rust / Arti testnet

> **Prototype, not a production system.** Test coins without market value or
> backing, no audited cryptography, no Sybil/Eclipse protection.

This is a complete Rust rewrite. The legacy C# sources, binaries and chain data
were removed from this directory. The Rust node starts from a deterministic
fresh genesis block (`svc-tor-v1`); it never reads or migrates legacy data.

See [`PROJECT.md`](PROJECT.md) for a short project description and
[`docs/PUBLISH.md`](docs/PUBLISH.md) for the protocol publication plan and the
remaining work before a real launch.

## What is here

| Component | Implementation |
| --- | --- |
| Transport | embedded **Arti** v3 onion services, no external Tor process or proxy |
| Peer discovery | signed peer records in an I2P-style **distributed directory (DHT)**, plus gossip |
| First contact | user-supplied onion invitation or `seeds.txt`; **no built-in central seed** |
| Chain sync | torrent-style manifest / have / request / piece over authenticated Tor streams |
| Consensus | SHA3-256, account + nonce state, P-256 ECDSA, PoW difficulty 8–24 bits |
| Storage | `chain.jsonl` (replayed on every start), `peers.json`, `dht.json`, `node-id.json` |
| Wallets | encrypted or plain P-256 key files, local signing only |
| GUI | native **egui/eframe** desktop app plus a browser dashboard served by the node |

## Requirements

- Rust toolchain with edition 2024 support.
- Outbound internet access for Arti's first bootstrap; later starts reuse `arti-cache`.
- `svc-gui` needs X11/Wayland/OpenGL development libraries at build time
  (`libxkbcommon-dev libwayland-dev libx11-dev libxcb1-dev libgl1-mesa-dev libfontconfig1-dev`
  on Debian/Ubuntu). The node, wallet and miner CLIs do not need a display.

## Build

```bash
cargo build --release
```

Binaries: `svc-node`, `svc-wallet`, `svc-miner`, `svc-gui`.

## Run a node

```bash
./target/release/svc-node --data-dir data/node1 --rpc 127.0.0.1:9400
```

The node prints its v3 `.onion` address. Share `<onion>:80` with another person
out of band (QR code, chat, forum). Once connected, the node publishes its
**signed peer record** into nearby nodes' DHTs and gossips everything it learns.

```bash
./target/release/svc-node --data-dir data/node2 --rpc 127.0.0.1:9401 \
  --bootstrap <other-node>.onion:80
```

`--bootstrap` is repeatable and is saved to `<data-dir>/seeds.txt`. The file is
just a first-contact roster; after the first connection, discovery is fully
decentralized. You can edit `seeds.txt` at any time. `--no-tor` disables Tor for
local RPC/mining tests.

### Premined genesis chain

To create the first blocks of a fresh chain into a chosen wallet:

```bash
./target/release/svc-node --data-dir data/node1 --rpc 127.0.0.1:9400 \
  --miner <svc1...> --premine 29
```

Premining only adds blocks below the requested height, so restarting never
rewrites the chain. The miner address is included in the signed peer record and
is published with the node to all peers. A running published node in this
workspace uses:

- onion: `mup6lub7lvym4vjjcd64wuwgcq3kzrsp2eae6xao6v5sutynyhjckeqd.onion:80`
- wallet: `/home/user/home/miner.json`
- miner address: `svc16cfb9fedefe30004f2647299aaded0f3aaf7ed47c98ddc9c0bb8e5fb96bc04f9`

Its chain contains the premined blocks plus a real transfer and its confirming
block. Peers that connect download the whole chain piece by piece.

## GUI

### Native desktop app

```bash
./target/release/svc-gui
```

The GUI connects to `127.0.0.1:9400` if a node is already running. If not, it
starts `svc-node` from the directory next to the GUI binary, uses
`data/node-gui` for its data, premines 29 blocks into the first plain wallet in
`~/home`, and waits for RPC to come up before showing the window. Useful flags:

```bash
svc-gui --rpc 127.0.0.1:9401 --data-dir data/other \
  --wallet-dir /path/to/wallets --node-bin /path/to/svc-node
svc-gui --no-auto-node   # only connect to an already running node
```

The window has four tabs:

- **Overview** — height, tip, difficulty, peers, DHT size, onion identity,
  published miner address; one-click copy of the onion address.
- **Network** — first-contact seeds, known/gossiped peers, signed DHT records,
  and an Add-peer field.
- **Wallets** — all local wallets with balances/nonces synced from the node,
  recent confirmed and pending transactions for the selected wallet, unlock,
  sign/broadcast transfers, and one-click mining.
- **Chain** — recent blocks and the live mempool.

Wallet keys stay inside the GUI process; only signed transactions go to the
node. Balances, nonces and history are synced from the node's replayed chain
every two seconds via `/api/balance` and `/api/activity`.

### Browser dashboard

Open <http://127.0.0.1:9400/> while the node runs. It shows identity, peers,
DHT records, blocks and mempool, and also has an Add-peer field.

## Wallet CLI

```bash
svc-wallet --wallet-dir /home/user/home new --name alice
svc-wallet --wallet-dir /home/user/home new --name bob --password secret123
svc-wallet --wallet-dir /home/user/home list
svc-wallet --wallet-dir /home/user/home address --name alice
svc-wallet --wallet-dir /home/user/home balance --name alice --node 127.0.0.1:9400
svc-wallet --wallet-dir /home/user/home transfer --from alice --to <svc1...> \
  --amount 1.5 --node 127.0.0.1:9400
```

Amounts are decimal SVC (`1 SVC = 10^8` base units). The fee defaults to 0.1 %
of the amount (minimum one unit). Encrypted wallets use PBKDF2-HMAC-SHA256
(200k rounds) plus AES-256-GCM.

## Miner CLI

```bash
svc-miner mine --address <svc1...> --node 127.0.0.1:9400 --blocks 5
svc-miner mine --address <svc1...> --node 127.0.0.1:9400 --duration 3600
svc-miner mine --address <svc1...> --node 127.0.0.1:9400 --loop
svc-miner tip --node 127.0.0.1:9400
```

The node builds a template from its mempool; the miner supplies proof of work
and submits the block. Reward: 50 SVC per block.

## Transactions across nodes

- A signed transaction is validated, added to the local mempool and broadcast
  to every connected peer immediately.
- New peers receive a full `mempool` snapshot during the handshake, so pending
  payments survive disconnects and reach nodes that joined later.
- Miners pull templates from their local node; once a block arrives, its
  transactions are removed from the mempool and the chain is seeded to peers.

## Chain rules (short)

- Address: `svc1` + hex(SHA3-256(compressed P-256 public key)).
- Transaction id: SHA3-256 over canonical fields; signature covers the same
  canonical bytes with a domain prefix.
- Account state: `balance`, `nonce`; strict sequential nonces, no double spends.
- Coinbase: exactly one per block, reward bound to miner address and height.
- Fork choice: first valid chain with strictly more blocks wins.
- Full replay validation on startup; no trust in stored account state.

See [`ARCHITECTURE.md`](ARCHITECTURE.md) and [`docs/PROTOCOL.md`](docs/PROTOCOL.md)
for details.

## Known limits

- Prototype consensus: no cumulative-work fork choice, no Sybil/Eclipse protection.
- DHT records are signed by their own node key, but identity is still only as
  strong as the onion address; record spam is bounded by store size and hop limit.
- A joining node needs one out-of-band onion invitation (like I2P seed routers);
  a network with literally zero contacts cannot be discovered.
- Single-threaded CPU miner; difficulty is intentionally low for testnet use.
- Arti descriptor downloads may be blocked by restrictive networks/sandboxes;
  all sync logic is covered by in-process stream tests in that case.

## Tests

```bash
cargo test --all-targets
cargo clippy --all-targets -- -D warnings
```
