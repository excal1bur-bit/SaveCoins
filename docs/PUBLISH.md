# Publishing the protocol and bringing the chain live

Last updated: 2026-12-08. This is a planning document, not a promise.

SaveCoins is currently a **P-521/SHA-512 early beta** (`svc-v2`), with a fresh genesis,
no premine, GUI auto-mining to a default local wallet, and token-authenticated
local RPC. Publishing the
protocol means making the wire format, consensus rules and reference
implementation reviewable and reproducible. Bringing it "live" means much more
than inviting peers.

## Part 1 — Protocol publication todo

- [x] Write a versioned wire/RPC spec (`docs/PROTOCOL.md`, protocol v4).
- [x] Document architecture and threat model basics (`ARCHITECTURE.md`).
- [x] Add an MIT license so others may implement and cite the protocol.
- [ ] Freeze protocol v4 into `docs/SPEC-v4.md` with:
  - semantic version, date, and a changelog from the retired testnet;
  - canonical test vectors: peer-record signature, transaction id/signature,
    block hash, Merkle infohash, manifest encoding;
  - a conformance checklist another implementation can self-certify against.
- [ ] Publish a signed `v0.1.0` git tag and GitHub/GitLab/Codeberg release with
  SHA-256 checksums, a reproducible-build recipe, and optionally a software
  bill of materials. Sign release artifacts with a published PGP/minisign key.
- [ ] Add `SECURITY.md` (disclosure contact, supported versions) and
  `CODE_OF_CONDUCT.md`; enable issue templates and GitHub/GitLab Discussions
  as the permanent technical home.
- [ ] Publish the Rust reference implementation as a crate, with the DHT and
  sync tests kept as executable conformance tests.
- [ ] Archive the spec with a DOI (e.g. Zenodo) or at minimum a permanent tag,
  so citations do not rot.
- [ ] Write the announcement post: what SVC is, what it explicitly is **not**
  (no value, no audit, no Sybil protection), the premine disclosure, quick
  start, the no-premine and GUI-auto-mining policy, and how to join with one
  peer invitation.
- [ ] Ask for review **before** attaching any value: Tor/I2P protocol people,
  Bitcoin-style consensus people, and an independent cryptography review.

## Part 2 — Where to publish / which forums

| Venue | Why | Notes |
| --- | --- | --- |
| Tor Forum, Arti category (`forum.torproject.org`) | Embedded Arti onion-service design and operations | Ask for protocol feedback, not promotion |
| `tor-dev` mailing list and `#tor-dev` (OFTC) | Onion-service streams, descriptor reachability | Technical list; keep it narrow |
| I2P dev forums (`forum.i2pd.xyz`, `zzz.i2p`) and `#i2p` (Libera) | Signed netDb/DHT design, Sybil/Eclipse lessons | The DHT is I2P-inspired; expect scrutiny |
| Bitcointalk "Altcoin Discussion" / Bitcoin Stack Exchange | Account+nonce model, fork choice, fee policy | Disclose the fresh-genesis, no-premine policy and reward schedule openly |
| Hacker News "Show HN", Lobste.rs | Developer interest, early reviewers | Lead with the engineering, not the coin |
| Reddit `r/Tor`, `r/I2P`, `r/rust`, `r/crypto` | Niche technical audiences | Respect each sub's anti-promotion rules |
| Rust community (`users.rust-lang.org`, `r/rust`) | Reference implementation feedback | egui/eframe showcase threads for the GUI |
| Project's own Discussions / issue tracker | Permanent archive of decisions | Link all other announcements here |

Avoid price/price-speculation communities and paid promotion until there has
been an independent audit. There is nothing to speculate on yet.

## Part 3 — Remaining work to go live (excluding inviting peers)

### Consensus and chain safety

- Add median-past-time timestamp validation and signed checkpoints for fast
  joins. Cumulative-work fork choice and Bitcoin-style 4x bidirectional
  retargeting are already implemented.
- Separate network ids/genesis checksums so test and future live chains cannot
  be mixed; add signed checkpoints or weak subjectivity for fast join.
- Freeze and review the emission schedule, supply cap and fee rules. `svc-v2`
  has no premine: the 100 SVC initial subsidy (halved every 210,000 blocks,
  hard cap 42,000,000 SVC) plus included fees are paid to the miner that
  produces each proof-of-work block, including GUI auto-mining. If fees
  should instead be split across all connected peers, add
  Sybil-resistant identity or staking first, otherwise one operator can join
  with many identities and capture a larger share.
- Add light-client verification (headers + Merkle proofs) and chain pruning so
  wallets do not need the full JSONL history.
- Test deep reorganizations, duplicate coinbases, nonce replay and timestamp
  manipulation with property-based and adversarial tests.

### Security

- Independent audit of P-521 signature canonicalization/domain separation,
  full SHA-512 usage, wallet PBKDF2-HMAC-SHA512 + AES-GCM format, RPC
  token auth, and replay validation.
- Sybil/Eclipse defenses: identity-based record quotas, k-bucket diversity,
  multiple paths for DHT lookups, gossip attenuation, and peer scoring.
- DoS hardening: per-peer rate limits, bounded queues and connection counts,
  descriptor and DHT record spam limits, strict message-size enforcement.
- Key lifecycle: onion key rotation, node identity recovery, and a documented
  incident-response process.

### Networking and operations

- Arti bootstrap resilience: fallback directory mirrors, cached directory
  freshness checks, and CI that verifies two real onion nodes can sync.
- Churn simulation with many nodes and random disconnect/restart cycles;
  measure DHT convergence and time-to-sync.
- Protocol version negotiation and graceful handling of mixed versions.
- CI/CD, signed reproducible releases, metrics/alerting (height, peers, DHT
  health, mempool), and log hygiene.

### Wallet and user experience

- Encrypted-by-default key storage, tested backup/recovery flow, fee
  estimation, offline signing, and clear address-reuse guidance.
- Packaged installers for Linux/Windows/macOS with signed updates.
- Human-readable transaction history and payment requests in the GUI.

### Android wallet and public payment node

- [x] Native Android wallet with local P-521 signing, Android Keystore
  sealing, wallet v3 export/import, balance/nonce/activity and send/receive UI.
- [x] `--public-api` payment allowlist: chain reads, mining templates and
  block submission plus rate-limited `POST /api/tx`; peer/identity/DHT/seed
  control stays token-only.
- [x] Deployment walkthrough for DNS, TLS, reverse proxy, systemd, firewall,
  mining and backups (`docs/DEPLOY_PUBLIC_NODE.md`).
- [ ] Produce a release-signed APK with a documented, reproducible build and a
  published SHA-256 checksum. Do not ship the debug key.
- [x] QR receive/scan and on-device mining.
- [ ] Add an address book, multi-account support and optional offline signing.
- [ ] Replace node-trusted reads with header/Merkle-proof verification (SPV), or
  query several independent nodes and compare.
- [ ] Add an edge rate limit and abuse monitoring for the public payment API;
  the node's 30 tx/min/IP is only a backstop.
- [ ] Decide whether a public payment node should accept only fee-above-floor
  transactions during spam, and document the policy.
- [ ] Test the app on a physical device against a real HTTPS deployment,
  including certificate renewal and network switching.
- [ ] Independent review of the Java signer against the Rust reference,
  especially scalar padding, DER/fixed-width conversion and address derivation.

### Governance and legal

- Contributor/license policy, security disclosure process, frozen launch
  parameters, and a legal review of operating a coin-like network.
- Explicit communication that early-beta coins have no value and that no launch
  should claim otherwise before audit.
