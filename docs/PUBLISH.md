# Publishing the protocol and bringing the chain live

Last updated: 2026-11-27. This is a planning document, not a promise.

SaveCoins is currently a **testnet prototype**. Publishing the protocol means
making the wire format, consensus rules and reference implementation revieable
and reproducible. Bringing it "live" means much more than inviting peers.

## Part 1 — Protocol publication todo

- [x] Write a versioned wire/RPC spec (`docs/PROTOCOL.md`, protocol v3).
- [x] Document architecture and threat model basics (`ARCHITECTURE.md`).
- [x] Add an MIT license so others may implement and cite the protocol.
- [ ] Freeze protocol v3 into `docs/SPEC-v3.md` with:
  - semantic version, date, and a changelog from v1;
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
  start, and how to join with one onion invitation.
- [ ] Ask for review **before** attaching any value: Tor/I2P protocol people,
  Bitcoin-style consensus people, and an independent cryptography review.

## Part 2 — Where to publish / which forums

| Venue | Why | Notes |
| --- | --- | --- |
| Tor Forum, Arti category (`forum.torproject.org`) | Embedded Arti onion-service design and operations | Ask for protocol feedback, not promotion |
| `tor-dev` mailing list and `#tor-dev` (OFTC) | Onion-service streams, descriptor reachability | Technical list; keep it narrow |
| I2P dev forums (`forum.i2pd.xyz`, `zzz.i2p`) and `#i2p` (Libera) | Signed netDb/DHT design, Sybil/Eclipse lessons | The DHT is I2P-inspired; expect scrutiny |
| Bitcointalk "Altcoin Discussion" / Bitcoin Stack Exchange | Account+nonce model, fork choice, fee policy | Disclose premine and reward schedule openly |
| Hacker News "Show HN", Lobste.rs | Developer interest, early reviewers | Lead with the engineering, not the coin |
| Reddit `r/Tor`, `r/I2P`, `r/rust`, `r/crypto` | Niche technical audiences | Respect each sub's anti-promotion rules |
| Rust community (`users.rust-lang.org`, `r/rust`) | Reference implementation feedback | egui/eframe showcase threads for the GUI |
| Project's own Discussions / issue tracker | Permanent archive of decisions | Link all other announcements here |

Avoid price/price-speculation communities and paid promotion until there has
been an independent audit. There is nothing to speculate on yet.

## Part 3 — Remaining work to go live (excluding inviting peers)

### Consensus and chain safety

- Replace block-count fork choice with **cumulative work**; add timestamp
  validation (median-past-time) and bounded difficulty retargeting.
- Separate network ids/genesis checksums so test and future live chains cannot
  be mixed; add signed checkpoints or weak subjectivity for fast join.
- Decide and freeze the emission schedule, supply cap, fee rules, and what
  happens to the current 36-block 2:1 premine (disclose, burn, or keep as
  explicitly testnet-only). v4 pays fees to the confirming miner and the GUI has
  a Miner tab for auto-mining and bounded batches; if fees should instead be
  split across all connected peers, add
  Sybil-resistant identity or staking first, otherwise one operator can join
  with many identities and capture a larger share.
- Add light-client verification (headers + Merkle proofs) and chain pruning so
  wallets do not need the full JSONL history.
- Test deep reorganizations, duplicate coinbases, nonce replay and timestamp
  manipulation with property-based and adversarial tests.

### Security

- Independent audit of P-256 signature canonicalization/domain separation,
  SHA3 usage, wallet PBKDF2+AES-GCM format, and replay validation.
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

### Governance and legal

- Contributor/license policy, security disclosure process, frozen launch
  parameters, and a legal review of operating a coin-like network.
- Explicit communication that testnet coins have no value and that no launch
  should claim otherwise before audit.
