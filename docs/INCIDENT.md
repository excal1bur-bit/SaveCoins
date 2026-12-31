# Incident response (early beta)

This procedure applies to the public `svc-v2` protocol 5.0.0 node
(`node.savecoin.eu`), the project site (`www.savecoin.eu`), and released
wallet binaries. It is an early-beta runbook, not a production SLA.

## Roles and contacts

- **Maintainer on call:** repository maintainers via a GitHub private security
  advisory (`excal1bur-bit/SaveCoins`), or `security@savecoin.eu`.
- **Host operator:** controls DNS, TLS, nginx, `savecoins-node.service`,
  `savecoins-miner.service` and `/var/lib/savecoins` on `45.133.9.43`.
- **Reporter:** anyone who discovers a consensus, crypto, P2P or wallet issue.

Use `SECURITY.md` for private disclosure. Do not publish exploit details before
a fix and upgrade path exist; target at least 30 days for coordinated disclosure.

## Severity triage

| Severity | Examples | Target response |
| --- | --- | --- |
| Critical | Invalid blocks accepted, P-521 key leakage, wallet signing forgery, chain halt | Stop public services immediately; acknowledge within 24 h |
| High | Reorg/timestamp exploit, P2P Eclipse/DoS taking nodes offline, RPC token bypass | Disable affected endpoints within 24 h; acknowledge within 72 h |
| Medium | Wallet UI/QR crash, SPV status false positive, peer-store exhaustion | Patch in next release; acknowledge within 7 days |
| Low | Documentation, cosmetic issues | Normal issue tracker |

## Containment

1. **Preserve evidence before touching state:** copy
   `/var/lib/savecoins/chain.jsonl`, `peers.json`, node logs
   (`journalctl -u savecoins-node --no-pager`) and the RPC access log to a
   timestamped off-site directory. Never delete the chain before backing it up.
2. **Stop mining and block submission first** if a consensus violation is
   suspected: `sudo systemctl stop savecoins-miner`.
3. **Isolate the node** if a P2P/RPC attack is in progress. To pause P2P sync
   while keeping the payment API online, call the token-protected
   `POST /api/peers/clear` (persists `p2p-paused` and preserves the peer roster
   and seeds; `POST /api/peers/resume` immediately redials them). There is no
   RPC wipe; to destroy peer/seed state, stop the node and remove
   `peers.json` / `seeds*.txt` in the data directory. For a full halt, stop
   `savecoins-node`, or temporarily disable `--public-api` / firewall port 9411
   while investigating.
4. **Revoke and rotate** the RPC bearer token (`/var/lib/savecoins/rpc-token`)
   and any leaked signing/keystore material. Private wallet keys are held only
   by users and the miner owner, never on the server.

## Recovery and consensus changes

- A bug that only affects local state can be fixed by restoring a validated
  `chain.jsonl` backup and replaying it through consensus validation
  (`svc-node fetch-chain` or a local restart); never hand-edit chain history.
- A consensus-affecting fix **cannot** be deployed as a soft fork on v5.
  Freeze a new `SPEC-v6.md`, bump `PROTOCOL_VERSION` / `MIN_PROTOCOL_VERSION`,
  generate a new genesis and checkpoints, and reset the public chain after
  archiving the retired ledger. See `docs/SPEC-v5.md` and `docs/PUBLISH.md`.
- After any restart, verify `/api/status`, `/api/header`, `/api/headers`,
  `/api/proof`, `/api/checkpoints`, second-node P2P sync, and the site live
  stats card.

## Communication

Publish a short incident note on the repository and the project site within
72 hours once containment is confirmed: what happened, which versions/endpoints
were affected, what users should do (upgrade, verify checksums, rotate keys),
and the timeline for the permanent fix. Do not claim funds are safe before
independent verification of the chain and signed releases.
