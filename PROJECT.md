# SaveCoins (SVC) — project description

**Status:** experimental testnet prototype. Coins have no market value or
backing; cryptography and consensus are unaudited. Do not store real value.

SaveCoins is a Rust rewrite of an old C# cryptocurrency prototype. It is a
small, self-contained blockchain whose peers communicate only over embedded
Arti v3 onion services, with optional signed clearnet TCP endpoints. There is
no external Tor process, no SOCKS proxy, no central tracker. A new node starts
from an editable I2P-style seed roster
(`seeds.default.txt`), but those hints have no authority and can be disabled.
Nodes find each other through a signed distributed peer directory and gossip,
then download blocks torrent-style, one block per piece. A full research paper
with code samples is available at [`docs/WHITEPAPER.md`](docs/WHITEPAPER.md).

## Goals

1. **Network-level privacy by default** — every peer connection is an onion
   service stream, so node operators do not reveal their IP to peers.
2. **No central infrastructure** — the bundled seed roster is only a first
   contact; afterwards the signed DHT and full peer-list gossip spread records.
3. **Simple, auditable core** — account + nonce state, SHA3-256, P-256 ECDSA,
   full replay validation on every start, one JSON block per line on disk.
4. **Usable locally** — a native desktop GUI, CLI wallet, CPU miner and a
   browser dashboard all talk to the same local JSON RPC.

## Components

| Binary | Purpose |
| --- | --- |
| `svc-node` | Arti onion service, signed peer directory, gossip, chain sync, local JSON RPC |
| `svc-wallet` | Create/unlock P-256 wallets, query balances, sign transfers and messages |
| `svc-miner` | Pull templates from the node and submit proof-of-work blocks |
| `svc-gui` | egui/eframe desktop app; auto-starts a node, syncs wallets and history |

The library is split into `core` (hash, merkle, transaction, chain),
`net` (protocol, identity, DHT, seeds, peer store, Arti), `node` (RPC and
service), `miner`, and `wallet`. See [`ARCHITECTURE.md`](ARCHITECTURE.md).

## Chain parameters

| Parameter | Value |
| --- | --- |
| Network id | `svc-tor-v1` |
| Genesis hash | `00d873b5376822ffc2573d6e31abaa41874b86c3b67c1aae3df8adc2089542eb` |
| Address | `svc1` + hex(SHA3-256(compressed P-256 public key)) |
| Amounts | 1 SVC = 10^8 base units |
| Signature | P-256 ECDSA over a domain-separated canonical byte string |
| Proof of work | leading zero bits, difficulty 8–24, retarget every 10 blocks |
| Block reward | 50 SVC plus transaction fees paid to the confirming miner |
| Automatic fee | 0.1 % of amount, rounded up (min 1 base unit) |
| State | account balances + sequential nonces, full replay on startup |
| Fork choice | first valid chain with strictly more blocks wins |

## Current published testnet instance

A published node is running in this workspace:

- Onion: `mup6lub7lvym4vjjcd64wuwgcq3kzrsp2eae6xao6v5sutynyhjckeqd.onion:80`
- RPC: `127.0.0.1:9400`
- Data: `data/node1` (chain, signed node identity, DHT, Arti state)
- Primary wallet: `/home/user/home/bitcoin.json`, address
  `svc14f37a0cd9a951f302ebee735c10c2ec821c01d9b66ff649025b1e9a4b2b9a689`
  (1200 SVC)
- Secondary wallet: `/home/user/home/newcoin.json`, address
  `svc11e1e7c404a8daabfdde5365e9f0d2d6768eda8c2c0de56934e073db0c995a8d3`
  (600 SVC)
- Chain height at time of writing: 36 blocks after genesis.

**Premine disclosure:** the chain was rebuilt with a deterministic 2:1 split:
24 coinbase blocks to the primary wallet and 12 to the secondary wallet.
Genesis keeps its fixed protocol address. This is testnet-only distribution
with no value; any real launch must decide and disclose a different policy
(see [`docs/PUBLISH.md`](docs/PUBLISH.md)).

## Quick start

```bash
cargo build --release
./target/release/svc-node --data-dir data/node1 --rpc 127.0.0.1:9400
./target/release/svc-gui            # connects, auto-starts a node, auto-mines
./target/release/svc-wallet --wallet-dir /home/user/home list
./target/release/svc-miner mine --address <svc1…> --blocks 1
```

Full usage is in [`README.md`](README.md); wire format and RPC are in
[`docs/PROTOCOL.md`](docs/PROTOCOL.md).

## Not yet solved

Prototype consensus has no cumulative-work fork choice and no Sybil/Eclipse
defense. Wallet encryption is unaudited. A joining node needs one onion
invitation out of band. These and other launch tasks are tracked in
[`docs/PUBLISH.md`](docs/PUBLISH.md).

## License

MIT — see [`LICENSE`](LICENSE).
