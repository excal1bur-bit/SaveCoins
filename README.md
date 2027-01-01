# SaveCoins (SVC) — P-521/SHA-512 beta

> **Beta, not a production launch.** Consensus and cryptography are
> unaudited. Coins have no value. Do not store real value.

The current `svc-v2` network starts from a clean deterministic genesis and
**never reads or migrates** an `svc-tor-v1` or `svc-v1` chain or wallet. Old
data directories and wallet files are intentionally incompatible.

Project site: <https://www.savecoin.eu>; current whitepaper:
<https://www.savecoin.eu/whitepaper/>.

See [`PROJECT.md`](PROJECT.md) for a short project description,
[`ARCHITECTURE.md`](ARCHITECTURE.md) for internals,
[`docs/SPEC-v5.md`](docs/SPEC-v5.md) for the frozen protocol 5.0.0 specification
and canonical vectors, [`docs/PROTOCOL.md`](docs/PROTOCOL.md) for the wire/RPC format,
[`SECURITY.md`](SECURITY.md) for the disclosure policy,
[`docs/INCIDENT.md`](docs/INCIDENT.md) for incident response and
[`CODE_OF_CONDUCT.md`](CODE_OF_CONDUCT.md) for community standards,
[`docs/ANDROID.md`](docs/ANDROID.md) for the mobile wallet,
[`docs/DEPLOY_PUBLIC_NODE.md`](docs/DEPLOY_PUBLIC_NODE.md) for node deployment,
and [`docs/WEBSITE.md`](docs/WEBSITE.md) for the project site.
[`docs/PUBLISH.md`](docs/PUBLISH.md) lists launch tasks that are still open.

## What is here

| Component | Implementation |
| --- | --- |
| Transport | embedded **Arti** v3 onion services plus a public clearnet TCP listener |
| Peer discovery | Bitcoin-style signed peer records, `getaddr`/`addr` gossip, editable first-contact seeds |
| First contact | editable `seeds.default.txt` roster plus `--bootstrap` / `seeds.txt`; disable with `--no-default-seeds` |
| Chain sync | Bitcoin-style `version`/`verack`, `inv`/`getmanifest`/`manifest`, `getdata`/`block` |
| Consensus | SHA-512 hashes, committed `tx_root` Merkle root, account + nonce state, P-521 ECDSA over full SHA-512, cumulative PoW fork choice (heaviest valid chain wins), a 24-bit proof-of-work floor, median-past-time and frozen checkpoints, five-minute target blocks and Bitcoin-style retargeting with no difficulty ceiling |
| Wallet safety | local SPV header + Merkle proof verification in desktop and Android wallets, payment requests (`svc:` URI), amount-based confirmation policy, independent-tip comparison |
| Wallets | P-521 key files, encrypted with PBKDF2-HMAC-SHA512 + AES-256-GCM; session-only decrypted keys |
| GUI | native **egui/eframe** desktop app plus a read-only browser dashboard |
| Android | native P-521 wallet app that signs locally and reads a public node over HTTPS |
| RPC | loopback JSON RPC with a required bearer token; `--public-api` exposes payment reads, mining template/block submission, and `POST /api/tx` |

## About signatures / "empty public key"

This is a real signed chain, not a mock. The only transaction with empty
`public_key` and `signature` is a **coinbase** (mining reward) — by consensus
rules. Every normal transfer must carry a P-521 public key that matches the
sender address and a valid signature; invalid txs/blocks are rejected.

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

## Fresh chain and wallets

There is no premine and no initial allocation. A new data directory contains
only the deterministic genesis block. The desktop GUI auto-mines to its default
local wallet by default, while the CLI miner only mines when you ask it to; in
both cases coins enter circulation only after proof-of-work mining earns the
50 SVC coinbase, halved every 420,000 blocks. Blocks target five minutes,
so one halving epoch spans roughly four years. The schedule has a
hard cap of **42,000,000 SVC** (twice Bitcoin's 21 million).

Archive or delete old `svc-tor-v1` and `svc-v1` data before starting. `svc-v2`
uses 64-byte SHA-512 hashes, P-521 ECDSA over full SHA-512 digests and
128-hex-character addresses, so old chains, wallets and node identities cannot
be mixed in. Wallet files use version 3 with PBKDF2-HMAC-SHA512; older versions
are rejected.

## Run a node

```bash
./target/release/svc-node --data-dir data/node1 --rpc 127.0.0.1:9400
```

On first start the node writes a random 256-bit token to
`data/node1/rpc-token` (mode `0600` on Unix) and logs its path. Every CLI and the
GUI read that file automatically.

The node prints its v3 `.onion` address. By default it also opens a clearnet P2P
listener on `0.0.0.0:9411` and advertises the detected default-route IPv4 address.
JSON RPC stays bound to `127.0.0.1`; only peer traffic uses the public interface.

### Join the existing network (bootstrap from main node)

Main public node:
- HTTPS API (wallet/GUI): `https://node.savecoin.eu`
- P2P (consensus/bootstrap): `node.savecoin.eu:9411`

```bash
./target/release/svc-node --data-dir data/node2 --rpc 127.0.0.1:9402   --no-tor --clearnet YOUR_PUBLIC_IP_OR_DNS:9411 --clearnet-bind 0.0.0.0:9411   --bootstrap node.savecoin.eu:9411 --no-default-seeds
```

After the first connection, peer discovery is automatic (Bitcoin-style `getaddr`/`addr` gossip) and the node syncs/follows the heaviest valid chain by cumulative proof-of-work.

Simple Linux server setup script: [`scripts/setup-node.sh`](scripts/setup-node.sh) (see [`docs/NODE_SETUP.md`](docs/NODE_SETUP.md)).

`--bootstrap` is repeatable and saved to `<data-dir>/seeds.txt`. `--no-default-seeds` skips the bundled roster. `--clearnet` sets the public address other peers dial; open TCP **9411** and keep RPC local. You can also add a peer at runtime (admin token required): `POST /api/peers {"endpoint":"host:9411"}`.

To remove old/stale peer hints: stop node, delete `peers.json` and `seeds.txt` in the data dir (keep `chain.jsonl` and keys), restart with only trusted bootstrap peers.

## RPC authentication

The local HTTP JSON RPC requires `Authorization: Bearer <token>` (or
`X-SVC-Token`) for every `/api/*` endpoint that changes state or exposes wallet
data. Only the read-only endpoints used by the bundled dashboard
(`/api/status`, `/api/tip`, `/api/blocks`, `/api/peers`, `/api/mempool`) and the
static dashboard files are public.

The RPC bind is loopback by default. A public payment node keeps it on loopback
and starts with `--public-api`; a TLS reverse proxy then exposes only the
payment routes. That flag makes these unauthenticated:

- reads: `/api/health`, `/api/status`, `/api/tip`, `/api/manifest`,
  `/api/blocks`, `/api/block`, `/api/balance`, `/api/activity`, `/api/help`,
  `/api/template`;
- `POST /api/tx` for signed transactions and `POST /api/block` for mined
  blocks, limited to 30 submissions per source IP per minute. Block submission
  is permissionless like P2P relay; the node still validates proof of work and
  chain linkage.

Everything else still requires the bearer token, including `POST /api/peers`,
`/api/identity`, `/api/dht` and `/api/seeds`. Never expose the RPC port
directly. See
[`docs/DEPLOY_PUBLIC_NODE.md`](docs/DEPLOY_PUBLIC_NODE.md) for the DNS, TLS,
firewall, systemd and reverse-proxy example, and
[`docs/PUBLIC_NODE_API_REMOVAL.md`](docs/PUBLIC_NODE_API_REMOVAL.md) for the
threat model behind the allowlist.

The node creates the token file; the CLI tools and GUI find it via their data
directory options:

```bash
svc-node status --data-dir data/node1
svc-miner tip --data-dir data/node1 --node 127.0.0.1:9400
svc-wallet --wallet-dir data/wallet1 --rpc-data-dir data/node1 balance --name alice
```

Use `--rpc-token` on any of them to override the file.

## Android wallet

The `android/` directory contains a native Java wallet with a single-screen GUI:
node and chain status, a P-521 wallet created on the phone, balance and nonce,
recent activity, and locally signed transfers. The private key is sealed with
an Android Keystore AES-256-GCM key and never leaves the device; only signed
transactions reach the node.

```bash
cd android
export JAVA_HOME=/path/to/jdk-21
export ANDROID_HOME=/path/to/android-sdk
./gradlew assembleDebug
adb install -r app/build/outputs/apk/debug/app-debug.apk
```

The app defaults to `https://node.savecoin.eu`. Create a wallet, **export the
JSON backup**, and test with a small amount. **QR** shows the receive address,
and **Scan recipient QR** in the Send card fills in a scanned address. **Start
mining** mines blocks to the wallet through the public node and reports hashes
and hash rate. Exported backups use the same wallet version 3 JSON as
`svc-wallet`, so the two clients can share a key.

The app needs a node started with `--public-api` behind HTTPS. See
[`docs/ANDROID.md`](docs/ANDROID.md) for build, signing, backup and security
details, and [`docs/DEPLOY_PUBLIC_NODE.md`](docs/DEPLOY_PUBLIC_NODE.md) for the
server walkthrough.

## GUI

```bash
./target/release/svc-gui
```

By default the GUI connects to the public payment node at
`https://node.savecoin.eu`, loads wallets from `~/home`, creates a `savings` wallet
when the wallet directory is empty, and continuously auto-mines to that default
local wallet. Auto-mining retries across temporary node errors and can be turned
off from the Miner tab or with `--no-auto-mine`. It only auto-starts a local
`svc-node` when `--rpc` points at a loopback address; a local node uses
`data/node-gui` for its data and token, and waits for RPC before showing the
window. The auto-started node's console output is mirrored to the GUI's terminal
and to `data/node-gui/gui-node.log`; the Overview tab also shows the last 30
lines. Useful flags:

```bash
svc-gui --rpc 127.0.0.1:9401 --data-dir data/other \
  --wallet-dir /path/to/wallets --node-bin /path/to/svc-node
svc-gui --rpc-token <token>     # connect to a node with a different token
svc-gui --clearnet 203.0.113.7:9402 --clearnet-bind 0.0.0.0:9402
svc-gui --clearnet-port 9405    # change the auto-detected listener port
svc-gui --no-clearnet           # keep the auto-started node onion-only
svc-gui --no-auto-node          # only connect to an already running node
svc-gui --no-auto-mine          # disable automatic mining to the default wallet
```

The window has five tabs:

- **Overview** — height, tip, difficulty, peers, DHT size, copyable LAN/clearnet
  and Tor/onion endpoints, RPC address, published miner address, and a bounded
  tail of the auto-started node's log.
- **Network** — first-contact seeds, known/gossiped peers, signed DHT records,
  and an Add-peer field for onion or clearnet endpoints.
- **Wallets** — local wallets with balances/nonces synced from the node,
  encrypted-wallet creation with password confirmation, an unlock prompt and
  session lock, controls to add/change/remove a password, a Receive panel with
  a scannable address QR, wallet export/import, transaction history, a
  recipient picker and sign/broadcast transfers.
- **Miner** — reward address, continuous auto-mining status with an on/off
  toggle, and optional manual batch buttons.
- **Chain** — recent blocks, the live mempool, and a **Download chain** control
  that saves and validates a full JSONL backup (for example to a USB drive).

Wallet keys stay inside the GUI process; only signed transactions go to the
node. Encrypted wallets are unlocked with a masked password prompt; the decrypted
key is held only for the current GUI session and can be locked again at any time.
Balances, nonces and history are synced from the node's replayed chain every two
seconds via authenticated `/api/balance` and `/api/activity`.

### Browser dashboard

Open <http://127.0.0.1:9400/> while the node runs. It shows peers, blocks and
mempool using only the public endpoints listed above. The Add-peer field needs
the node's `rpc-token` pasted into the token box; all other dashboard data is
read-only.

## Wallet CLI

```bash
svc-wallet --wallet-dir data/wallet1 new --name alice
svc-wallet --wallet-dir data/wallet1 new --name bob --password secret123
svc-wallet --wallet-dir data/wallet1 list
svc-wallet --wallet-dir data/wallet1 address --name alice
svc-wallet --wallet-dir data/wallet1 --rpc-data-dir data/node1 balance --name alice
svc-wallet --wallet-dir data/wallet1 --rpc-data-dir data/node1 transfer \
  --from alice --to <svc1...> --amount 1.5
```

Amounts are decimal SVC (`1 SVC = 10^8` base units). The node calculates a
Bitcoin-style fee automatically: a congestion-based estimate from mempool
state (like Bitcoin fee estimation) with a minimum relay/consensus floor of
0.1 base unit per byte (0.1 sat/vB equivalent). Wallets do not expose a fee
override. The fee is paid to the miner that confirms the transfer. Encrypted
wallets use
PBKDF2-HMAC-SHA512 (200k rounds) plus AES-256-GCM; the format is unaudited.

## Miner CLI

```bash
svc-miner --data-dir data/node1 mine --address <svc1...> --node 127.0.0.1:9400 --blocks 5
svc-miner --data-dir data/node1 mine --address <svc1...> --node 127.0.0.1:9400 --duration 3600
svc-miner --data-dir data/node1 mine --address <svc1...> --node 127.0.0.1:9400 --loop
svc-miner --data-dir data/node1 tip --node 127.0.0.1:9400
```

The node builds a template from its mempool; the miner supplies proof of work
and submits the block. Reward: the current block subsidy (50 SVC initially,
halved every 420,000 blocks) plus included fees, paid to the address you pass
with `--address`.

## Transactions across nodes

- A signed transaction is validated, added to the local mempool and broadcast
  to every connected peer immediately.
- New peers receive a full `mempool` snapshot during the handshake, so pending
  payments survive disconnects and reach nodes that joined later.
- Miners pull templates from their local node; once a block arrives, its
  transactions are removed from the mempool and the chain is seeded to peers.
- Nothing confirms a transfer until a miner produces a block (CLI, GUI button,
  or the GUI auto-miner).

## Chain rules (short)

- Address: `svc1` + hex(SHA-512(compressed P-521 public key)) — 128 hex chars.
- Transaction id: SHA-512 over canonical fields. Signatures are P-521 ECDSA
  over the full 64-byte SHA-512 digest, with no truncation.
- Account state: `balance`, `nonce`; strict sequential nonces, no double spends.
- Coinbase: exactly one per block; subsidy starts at 50 SVC, halves every 420,000 blocks, and is bound to the miner address and height.
- Fees: Bitcoin-style dynamic fee estimation. The node quotes a congestion-based fee (mempool-aware, 1-block target) with a minimum relay/consensus floor of 0.1 base unit per byte (0.1 sat/vB equivalent); every included fee is credited to the block miner in addition to the subsidy.
- Supply: hard cap of 42,000,000 SVC total, reached by the halving schedule; transaction fees only redistribute existing coins.
- Fork choice: the heaviest fully validated chain wins, measured by cumulative work with a deterministic tip-hash tie-break.
- Full replay validation on startup; no trust in stored account state.

## Known limits

- Beta consensus: no Sybil/Eclipse protection, and an attacker with majority hash power can reorganize the chain.
- DHT records are signed by their own node key, but identity is still only as
  strong as the onion address; record spam is bounded by store size and hop limit.
- The bundled seed roster is only a first-contact hint. Add independent peers
  for resilience; zero hints cannot be discovered.
- Single-threaded CPU miner. Difficulty is not a security guarantee.
- Wallet encryption and signature canonicalization are unaudited.
- Arti descriptor downloads may be blocked by restrictive networks/sandboxes;
  sync logic is covered by in-process stream tests in that case.

## Tests

```bash
cargo test --all-targets
cargo clippy --all-targets -- -D warnings
```
