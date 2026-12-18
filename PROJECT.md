# SaveCoins (SVC) — project description

**Status:** P-521/SHA-512 early beta (`svc-v2`). Coins have no market value or
backing; consensus and cryptography are unaudited. This is not a production
launch or a Bitcoin-grade money system. Do not store real value.

SaveCoins is a Rust rewrite of an old C# cryptocurrency prototype. It is a
small, self-contained blockchain. Peers communicate over embedded Arti v3 onion
services and a public clearnet TCP listener on `0.0.0.0:9411` (use
`--no-clearnet` for onion-only operation). There is no external Tor process, no
SOCKS proxy, no central tracker. A new node starts with an empty, editable
I2P-style seed roster (`seeds.default.txt`) and needs one peer invitation via
that file or `--bootstrap`; those hints have no authority and can be disabled.
Nodes find each other through a signed distributed peer directory and
gossip, then download blocks torrent-style, one block per piece.

The whitepaper in [`docs/WHITEPAPER.md`](docs/WHITEPAPER.md) describes the
current `svc-v2` protocol 5 network. It is published as HTML at
<https://www.savecoin.eu/whitepaper/>; the code, [`README.md`](README.md) and
[`docs/PROTOCOL.md`](docs/PROTOCOL.md) remain authoritative for implementation
details.

## Goals

1. **Network-level privacy where available** — onion peers use Arti v3 streams
   and do not reveal an IP to those peers; an optional public clearnet record is
   signed and can be disabled.
2. **No central infrastructure** — the bundled seed roster is only a first
   contact; afterwards the signed DHT and full peer-list gossip spread records.
3. **Simple, auditable core** — account + nonce state, SHA-512 consensus hashes,
   P-521 ECDSA over full SHA-512, full replay validation on every start, one JSON
   block per line.
4. **Usable locally and on mobile** — a native desktop GUI, CLI wallet, CPU
   miner and browser dashboard talk to the same token-authenticated local JSON
   RPC. A native Android wallet signs P-521 transfers on the phone and reads a
   public node over HTTPS; the key never reaches the server.
5. **No silent distribution** — no premine and no automatic allocation. The
   desktop GUI auto-mines to the user's default local wallet on launch (and can
   be turned off); coins exist only after proof-of-work mining.

## Components

| Binary | Purpose |
| --- | --- |
| `svc-node` | Arti/onion + clearnet peer listeners, signed DHT, gossip, chain sync, authenticated local JSON RPC |
| `svc-wallet` | Create/unlock P-521 wallets, query balances, sign transfers and messages |
| `svc-miner` | Pull templates from the node and submit proof-of-work blocks on request |
| `svc-gui` | egui/eframe desktop app; auto-starts a local node for loopback RPC, creates a default wallet when needed, auto-mines to it, and syncs wallets/history |
| `android/` | native Android wallet: local P-521 keys, Keystore sealing, HTTPS node client, send/receive GUI |

The library is split into `core` (hash, merkle, transaction, chain),
`net` (protocol, identity, DHT, seeds, peer store, Arti), `node` (RPC and
service), `miner`, and `wallet`. The Android app in `android/` reimplements only
the wallet/signing and node-client layers in Java. See
[`ARCHITECTURE.md`](ARCHITECTURE.md) and [`docs/ANDROID.md`](docs/ANDROID.md).

## Chain parameters

| Parameter | Value |
| --- | --- |
| Network id | `svc-v2` |
| Genesis | deterministic fresh genesis, no allocation or premine |
| Hash | SHA-512 (64 bytes) for blocks, transactions, addresses and PoW |
| Address | `svc1` + hex(SHA-512(compressed P-521 public key)) = 128 hex chars |
| Amounts | 1 SVC = 10^8 base units |
| Signature | P-521 ECDSA over the full 64-byte SHA-512 digest of a domain-separated canonical byte string |
| Proof of work | 512-bit target, 24-bit network floor, five-minute target block time, Bitcoin-style 4x retarget every 10 blocks, no maximum difficulty |
| Block target | 300 seconds (five minutes); 420,000 blocks is about four years |
| Block subsidy | 50 SVC initially, halved every 420,000 blocks (Bitcoin-style) |
| Total supply | 42,000,000 SVC hard cap (twice Bitcoin's 21 million) |
| Block reward | Subsidy plus transaction fees paid to the confirming miner |
| Automatic fee | Bitcoin-style size-based minimum, 1 base unit per serialized byte; calculated by the node RPC |
| State | account balances + sequential nonces, full replay on startup |
| Fork choice | heaviest fully validated chain by cumulative work; equal-work tips by lower hash |
| Wire protocol | version 5 (Bitcoin-style gossip/consensus) |

## Fresh start

Old `svc-tor-v1` and `svc-v1` chains, wallets and peer records are not
compatible. Archive or delete their data directories, build the current release,
then create new wallets and mine explicitly:

```bash
cargo build --release
./target/release/svc-node --data-dir data/v2 --rpc 127.0.0.1:9400
./target/release/svc-wallet --wallet-dir data/wallet-v2 new --name alice
./target/release/svc-miner --data-dir data/v2 mine \
  --address <alice-address> --node 127.0.0.1:9400 --blocks 1
./target/release/svc-gui
```

The GUI connects to `127.0.0.1:9400` if a node is already running, and otherwise
starts its own with `data/node-gui`. No coins are created by startup; pressing a
Miner-tab button or running `svc-miner` is the only way to produce blocks.

## Public payment node

A node that serves the Android wallet keeps RPC on loopback and starts with
`--public-api`. Only health/status/tip/manifest/blocks/block/balance/activity/help
reads and `POST /api/tx` become unauthenticated; block submission, peer
management, templates, identity, DHT and seed endpoints still require the
bearer token. `POST /api/tx` is limited to 30 submissions per source IP per
minute. Put the node behind a TLS reverse proxy and expose only those routes.
The live public deployment is `https://node.savecoin.eu` (P2P
`node.savecoin.eu:9411`). The full walkthrough is in
[`docs/DEPLOY_PUBLIC_NODE.md`](docs/DEPLOY_PUBLIC_NODE.md); the Android build
and backup flow is in [`docs/ANDROID.md`](docs/ANDROID.md).

## Not yet solved

Early-beta consensus has no Sybil/Eclipse defense and no audited
cryptography. Wallet encryption, signature
canonicalization and token auth are local hardening, not a security audit. A
joining node needs one peer invitation out of band.

The Android app is a hot wallet, not an SPV client: it trusts the configured
node for balances, history and tips. A malicious node can lie or censor, but it
cannot forge a P-521 signature or spend without the phone's key. Use a node you
operate or trust, keep only spending funds on the phone, and export the wallet
backup before uninstalling. Launch tasks are tracked in
[`docs/PUBLISH.md`](docs/PUBLISH.md).

## License

MIT — see [`LICENSE`](LICENSE).
