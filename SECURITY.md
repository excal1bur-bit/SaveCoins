# Security Policy — SaveCoins

## Status

SaveCoins `svc-v2` protocol 5.0.0 is an **experimental early-beta research
network**. It has not had an independent cryptographic or consensus audit. Do
not use it to store, send, or receive money you cannot afford to lose, and do
not treat early-beta SVC as having monetary value.

## Supported versions

| Version | Protocol | Support |
| --- | --- | --- |
| `0.7.x` | 5.0.0 (frozen) | Current; embedded Android node and automatic bootstrap/sync |
| `0.6.x` | 5.0.0 (frozen) | Superseded by 0.7.0; security fixes only without consensus changes |
| `0.5.x` | 5.0.0 (frozen) | Superseded; upgrade for GUI/SPV, node-control and P2P bootstrap fixes |
| `< 0.5.0` | retired | Unsupported; do not connect to v5 peers |

Consensus-affecting fixes require a new major protocol version and a new
genesis as defined in [`docs/SPEC-v5.md`](docs/SPEC-v5.md).

## Reporting a vulnerability

Please report security issues privately before public disclosure:

- **Preferred:** GitHub private security advisory on
  `excal1bur-bit/SaveCoins` ("Report a vulnerability").
- **Fallback:** email `security@savecoin.eu` with the subject
  `SaveCoins v5 security report`, or contact the maintainers via the Tor Forum
  Arti category / `tor-dev` if email is unavailable.

Include:
1. Affected version(s), component (consensus, P2P, RPC, wallet, Android, GUI).
2. Reproduction steps or a minimal proof of concept.
3. Impact assessment (funds at risk, chain split, DoS, key disclosure).
4. Suggested mitigation, if any.

We will acknowledge within 72 hours, triage within 7 days, and coordinate a
fix and disclosure timeline with the reporter. Please give at least 30 days
before public disclosure so users can upgrade. Do not test exploits against the
public payment node `node.savecoin.eu` or third-party nodes; use a local
private network instead. Containment, recovery and communication procedures
are documented in [`docs/INCIDENT.md`](docs/INCIDENT.md).

## Scope and threat model

- **In scope:** consensus validation (PoW, retarget, MTP, checkpoints, supply
  cap, fees), P-521 signature handling and domain separation, P-521 wallet
  encryption, peer-record signatures and Sybil/Eclipse limits, RPC token
  authentication and public allowlist, SPV header/proof verification, Android
  Keystore sealing, release artifact integrity.
- **Out of scope at this stage:** majority-hashpower attacks, legal/regulatory
  risk, third-party Tor/Arti vulnerabilities, social engineering and device
  compromise, and economic attacks on an unsupervised early-beta network.

## Known limitations before real-value use

- Peer identities are cheap to create; Sybil/Eclipse defenses reduce but do not
  eliminate partition risk in a small swarm.
- A majority-hashpower miner can reorganize recent blocks. Checkpoints are
  frozen only at genesis; more are added via signed releases.
- SPV clients verify inclusion and header consensus rules, but transaction
  validity is a full-node responsibility; use multiple independent nodes and
  the payment confirmation policy in `docs/SPEC-v5.md`.
- Verify every download with `scripts/verify-release.sh` against the
  `SHA256SUMS` and `SHA256SUMS.asc` attached to the GitHub release. Release
  signing key: `16C397E9CAF17BC8258CD6D21108BC3856F13702` (public key in
  [`docs/release-signing-key.asc`](docs/release-signing-key.asc)).
  The Android release APK is signed with certificate SHA-256
  `2471493c7dc4be0bc421b087b5b20a59982420de665b77dad995070c0a3598aa`
  (`CN=SaveCoins Release`); check it with `apksigner verify --print-certs`.
  Builds are not yet bit-for-bit reproducible, so also check the published
  SHA-256 checksum.

## Responsible disclosure hall of fame

Reporters who follow this process may be credited in the release notes on
request.
