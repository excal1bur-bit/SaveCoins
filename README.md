# SaveCoins (SVC) — Rust / Arti testnet

> **Prototype, not a production system.** Test coins without market value or
> backing, no audited cryptography, no Sybil/Eclipse protection.

This is a complete Rust rewrite. The legacy C# sources, binaries and chain data
were removed from this directory. The Rust node starts from a deterministic
fresh genesis block (`svc-tor-v1`); it never reads or migrates legacy data.

See [`PROJECT.md`](PROJECT.md) for a short project description,
[`docs/WHITEPAPER.md`](docs/WHITEPAPER.md) for the research paper with code
samples, and [`docs/PUBLISH.md`](docs/PUBLISH.md) for the publication plan and
remaining work before a real launch.

## What is here

| Component | Implementation |
| --- | --- |
| Transport | embedded **Arti** v3 onion services plus optional clearnet TCP, no external Tor process or proxy |
| Peer discovery | signed peer records in an I2P-style **distributed directory (DHT)**, plus gossip |
| First contact | I2P-style editable `seeds.default.txt` roster, plus `--bootstrap`/`seeds.txt`; disable with `--no-default-seeds` |
| Chain sync | torrent-style manifest / have / request / piece over onion or clearnet streams |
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
out of band (QR code, chat, forum). A node can also advertise a clearnet TCP
endpoint in addition to its onion service. New nodes also start from the bundled
`seeds.default.txt` roster — an I2P-style reseed hint, not an authority. Once
connected, the node publishes its **signed peer record** into nearby nodes'
DHTs and gossips its whole known peer list to every neighbor every 5 seconds.

```bash
./target/release/svc-node --data-dir data/node2 --rpc 127.0.0.1:9401 \
  --bootstrap <other-node>.onion:80
```

`--bootstrap` is repeatable and is saved to `<data-dir>/seeds.txt`. The bundled
roster is copied to `<data-dir>/seeds.default.txt` on first run; edit it to add
independent peers or use `--no-default-seeds` to skip it. Onion addresses are
unguessable, so at least one reachable hint is needed before DHT/gossip
autodiscovery takes over. `--no-tor` disables Tor for local RPC/mining tests.
Clearnet bootstrap works the same way:

```bash
svc-node --data-dir data/node3 --rpc 127.0.0.1:9402 \
  --no-tor --clearnet 127.0.0.1:9403 --clearnet-bind 0.0.0.0:9403 \
  --bootstrap <other-clearnet-host>:<port> --no-default-seeds
```

`--clearnet` is the signed endpoint advertised to peers; `--clearnet-bind` is
optional when the listener can bind to the advertised address. Both onion and
clearnet endpoints are accepted by `--bootstrap`, `seeds.txt`, the GUI Add-peer
field and `POST /api/peers`.

### Distributed initial chain

Genesis is followed by 36 premined reward blocks. Their rewards are split 2:1
between two initial wallets: 24 blocks (1200 SVC) and 12 blocks (600 SVC). Each
block still carries the 50 SVC coinbase; the genesis block keeps its
deterministic protocol address. To rebuild a fresh chain with that allocation:

```bash
./target/release/svc-node --data-dir data/node1 --rpc 127.0.0.1:9400 \
  --miner <primary-svc1...> --premine 36 \
  --premine-share <primary-svc1...>:2 \
  --premine-share <secondary-svc1...>:1
```

`--premine-share ADDRESS:PARTS` is repeatable and deterministic: shares are
expanded into a fixed miner sequence (`A,A,B,A,A,B,...` for 2:1). Premining only
adds blocks below the requested height, so restarting never rewrites the chain.
The primary address is included in the signed peer record and published to
peers. The current published node uses:

- onion: `mup6lub7lvym4vjjcd64wuwgcq3kzrsp2eae6xao6v5sutynyhjckeqd.onion:80`
- primary: `/home/user/home/bitcoin.json` → `svc14f37a0cd9a951f302ebee735c10c2ec821c01d9b66ff649025b1e9a4b2b9a689` (1200 SVC)
- secondary: `/home/user/home/newcoin.json` → `svc11e1e7c404a8daabfdde5365e9f0d2d6768eda8c2c0de56934e073db0c995a8d3` (600 SVC)

Peers that connect download the whole chain piece by piece.

## GUI

### Native desktop app

```bash
./target/release/svc-gui
```

The GUI connects to `127.0.0.1:9400` if a node is already running. If not, it
starts `svc-node` from the directory next to the GUI binary, uses
`data/node-gui` for its data, premines 36 blocks 2:1 into the `bitcoin` and
`newcoin` wallets in `~/home` when present, and waits for RPC before showing the
window. Useful flags:

```bash
svc-gui --rpc 127.0.0.1:9401 --data-dir data/other \
  --wallet-dir /path/to/wallets --node-bin /path/to/svc-node
svc-gui --clearnet 203.0.113.7:9402 --clearnet-bind 0.0.0.0:9402
svc-gui --no-auto-node   # only connect to an already running node
svc-gui --no-auto-mine   # do not mine in the background
svc-gui --mine-interval 60 # one idle block per minute at most
```

The window has five tabs:

- **Overview** — height, tip, difficulty, peers, DHT size, primary endpoint,
  published miner address; one-click copy of the endpoint.
- **Network** — first-contact seeds, known/gossiped peers, signed DHT records,
  and an Add-peer field for onion or clearnet endpoints.
- **Wallets** — all local wallets with balances/nonces synced from the node,
  a Receive panel (full address, copy address, `svc:` payment URI), recent
  confirmed and pending transactions, a local-wallet recipient picker, and
  sign/broadcast transfers.
- **Miner** — reward address, automatic mining pause/resume, a bounded
  "Mine 1 block" / "Mine 36 blocks" batch, mining notice, chain progress and
  recent blocks.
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

Amounts are decimal SVC (`1 SVC = 10^8` base units). The fee is automatically
calculated as 0.1 % of the amount, rounded up (minimum one unit), and is paid to
the miner that confirms the transfer. Because every GUI auto-mines, fee income
is distributed by work rather than to a fixed privileged address. Encrypted
wallets use PBKDF2-HMAC-SHA256 (200k rounds) plus AES-256-GCM.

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
- The bundled seed roster is only a first-contact hint; today it contains one
  live peer, so add more independent onions for resilience. Onion addresses are
  unguessable, so zero hints cannot be discovered. Per-peer fee splitting would
  require Sybil-resistant identity or staking, which is not implemented.
- Single-threaded CPU miner; difficulty is intentionally low for testnet use.
- Arti descriptor downloads may be blocked by restrictive networks/sandboxes;
  all sync logic is covered by in-process stream tests in that case.

## Tests

```bash
cargo test --all-targets
cargo clippy --all-targets -- -D warnings
```
