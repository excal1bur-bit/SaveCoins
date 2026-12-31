# Publishing the protocol and bringing the chain live

Last updated: 2026-12-23. This is a planning document, not a promise.

SaveCoins is currently a **P-521/SHA-512 early beta** (`svc-v2`), with a fresh genesis,
no premine, GUI auto-mining to a default local wallet, and token-authenticated
local RPC. Publishing the
protocol means making the wire format, consensus rules and reference
implementation reviewable and reproducible. Bringing it "live" means much more
than inviting peers.

## Part 1 — Protocol publication todo

- [x] Write a versioned wire/RPC spec (`docs/PROTOCOL.md`, protocol v5).
- [x] Document architecture and threat model basics (`ARCHITECTURE.md`).
- [x] Add an MIT license so others may implement and cite the protocol.
- [x] Freeze protocol v5 into `docs/SPEC-v5.md` with:
  - semantic version (5.0.0), date, and a changelog from the retired testnet;
  - canonical test vectors (`docs/v5-vectors.json`, `examples/gen_vectors.rs`):
    peer-record signature, transaction id/signature, block hash, `tx_root` and
    Merkle infohash, manifest encoding;
  - a conformance checklist another implementation can self-certify against.
- [x] Publish a signed permanent `v5.0.0-spec` tag and archive the spec/vectors
  with a DOI; any future consensus change requires `SPEC-v6.md` and a new genesis.
- [x] Configure signed `v0.7.0` release automation (following the `v0.6.0` prerelease): GitHub release attaches
  SHA-256 checksums (`SHA256SUMS`), a software bill of materials (`sbom.json`),
  a detached GPG signature (`SHA256SUMS.asc`) from key
  `16C397E9CAF17BC8258CD6D21108BC3856F13702` (public key
  `docs/release-signing-key.asc`), and a release-signed Android APK. Verify
  downloads with `scripts/verify-release.sh`. Bit-for-bit reproducible-build
  attestation remains open.
- [x] Add `SECURITY.md` (disclosure contact, supported versions, known limits).
- [x] Add `CODE_OF_CONDUCT.md` and GitHub issue templates (including a link to
  private security advisories); Discussions remain an optional follow-up.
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

- [x] Add median-past-time timestamp validation (activation height 12) and
  frozen checkpoints for fast joins. Cumulative-work fork choice and
  Bitcoin-style 4x bidirectional retargeting are already implemented.
- [x] Protocol floor (`MIN_PROTOCOL_VERSION = 5`), a distinct v5 genesis and
  frozen genesis checkpoint so retired chains cannot be replayed onto v5; more
  checkpoints are added via signed releases.
- Freeze and review the emission schedule, supply cap and fee rules. `svc-v2`
  has no premine: the 50 SVC initial subsidy (halved every 420,000 blocks,
  hard cap 42,000,000 SVC) plus included fees are paid to the miner that
  produces each proof-of-work block, including GUI auto-mining. If fees
  should instead be split across all connected peers, add
  Sybil-resistant identity or staking first, otherwise one operator can join
  with many identities and capture a larger share.
- [x] Add light-client verification (headers + Merkle proofs) in the desktop
  GUI and Android wallet so wallets do not trust a node's balance/history
  response. Chain pruning remains a future optimization.
- [x] Test header forgeries, Merkle tampering, MTP violations, checkpoint
  mismatches, Sybil quotas, pre-handshake data, version downgrade and
  message flooding. Deep reorganizations and duplicate coinbases need further
  property-based testing before real-value use.

### Security

- Independent audit of P-521 signature canonicalization/domain separation,
  full SHA-512 usage, wallet PBKDF2-HMAC-SHA512 + AES-GCM format, RPC
  token auth, and replay validation.
- [x] Sybil/Eclipse defenses: signed gossip, identity-based record quotas,
  network-group diversity, gossip attenuation, and local peer scoring.
- [x] DoS hardening: per-connection message rate limits, bounded queues,
  handshake gating, version floor, and strict message-size enforcement.
- [x] Documented incident-response process (`docs/INCIDENT.md`). Key lifecycle
  (onion key rotation, node identity recovery) remains open.

### Networking and operations

- Arti bootstrap resilience: fallback directory mirrors, cached directory
  freshness checks, and CI that verifies two real onion nodes can sync.
- Churn simulation with many nodes and random disconnect/restart cycles;
  measure DHT convergence and time-to-sync.
- [x] Protocol version floor and rejection of mixed versions at the handshake.
- [x] CI/CD release workflow producing SHA-256 checksums, an SBOM and optional
  GPG signatures (`RELEASE_GPG_KEY`) plus optional release-signed APKs
  (`SVC_KEYSTORE_BASE64`). Reproducible-build attestation, metrics/alerting and
  log hygiene remain open.

### Wallet and user experience

- Encrypted-by-default key storage, tested backup/recovery flow, fee
  estimation, offline signing, and clear address-reuse guidance.
- Packaged installers for Linux/Windows/macOS with signed updates.
- [x] Payment request format (`svc:` URI and JSON), confirmation policy and
  SPV-verified transaction history in the Android wallet; payment-request
  display/parsing in the GUI is partially covered via contacts and history.

### Android wallet and public payment node

- [x] Native Android wallet with local P-521 signing, Android Keystore
  sealing, wallet v3 export/import, balance/nonce/activity and send/receive UI.
- [x] `--public-api` payment allowlist: chain reads, mining templates and
  block submission plus rate-limited `POST /api/tx`; peer/identity/DHT/seed
  control stays token-only.
- [x] Deployment walkthrough for DNS, TLS, reverse proxy, systemd, firewall,
  mining and backups (`docs/DEPLOY_PUBLIC_NODE.md`).
- [x] Release-signed APK from a production keystore. `android/app/build.gradle`
  and `.github/workflows/release.yml` use `SVC_KEYSTORE_BASE64`,
  `SVC_KEYSTORE_PASSWORD`, `SVC_KEY_ALIAS` and `SVC_KEY_PASSWORD`; the debug APK
  is included as a fallback for testing. Release certificate SHA-256:
  `2471493c7dc4be0bc421b087b5b20a59982420de665b77dad995070c0a3598aa`.
  The checksum is published in `SHA256SUMS`; reproducible builds remain open.
- [x] QR receive/scan and on-device mining.
- [x] Address book, watch-only contacts and file-based offline signing in both
  the Android wallet and the desktop GUI; multi-account support is partial
  (multiple wallets in the GUI, one active key per Android profile).
- [x] Replace node-trusted reads with header/Merkle-proof verification (SPV).
  The GUI uses one consistent RPC endpoint per poll with a shared HTTP agent,
  compares configured node tips, and keeps last known balances on transient
  errors; a token-protected `POST /api/peers/clear` pauses P2P sync while
  preserving the peer list and seeds so `POST /api/peers/resume` reconnects
  immediately. The destructive `/api/peers/wipe` control was removed in 0.7.1;
  a full reset now requires filesystem access.
- [x] Desktop GUI and Android start a local embedded `svc-node` by default,
  bootstrap from `node.savecoin.eu:9411`, publish their signed onion endpoint,
  and continuously sync peer lists and the chain over Tor.
- [x] Edge rate limits and abuse monitoring for the public payment API: nginx
  per-IP request/connection limits, a fail2ban jail for repeated 429s, and a
  node backstop (30 submissions and 1800 reads per IP/minute).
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

## Release artifact verification

Every GitHub release attaches `SHA256SUMS` (hashes of all archives and APKs)
and `sbom.json` (Cargo dependency metadata). When a release signing key is
configured (`RELEASE_GPG_KEY`, optional `RELEASE_GPG_FINGERPRINT`), the release
also attaches `SHA256SUMS.asc`. Verify before running any binary:

```bash
# After downloading the release files into one directory:
./scripts/verify-release.sh [path/to/maintainer-pubkey.asc]
```

To enable signing in the repository, add the GPG private key as the
`RELEASE_GPG_KEY` secret and its fingerprint as `RELEASE_GPG_FINGERPRINT`, and
publish the public key fingerprint in the release notes and `SECURITY.md`.
To enable release-signed APKs, add the base64-encoded JKS keystore and its
passwords/alias as `SVC_KEYSTORE_BASE64`, `SVC_KEYSTORE_PASSWORD`,
`SVC_KEY_ALIAS` and `SVC_KEY_PASSWORD`.
