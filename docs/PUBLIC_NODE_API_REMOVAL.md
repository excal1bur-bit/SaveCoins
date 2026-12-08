# Public-node API removal map

## Status (2026-12-08)

The mobile wallet introduced a deliberate, narrow exception to the pure
P2P-only target below. A public node can now start with `--public-api` and put a
TLS reverse proxy in front of **only** the payment routes:

- public: `/api/health`, `/api/status`, `/api/tip`, `/api/manifest`,
  `/api/blocks`, `/api/block`, `/api/balance`, `/api/activity`, `/api/help`,
  `/api/template`;
- public with a per-IP limit: `POST /api/tx` and `POST /api/block` (30/minute);
- token-only: `/api/identity`, `/api/dht`, `/api/seeds`, `POST /api/peers`.

The RPC listener remains on `127.0.0.1`, the token remains required for node
control, and the reverse proxy must return 404 for everything outside the
allowlist. The full deployment walkthrough is in
[`DEPLOY_PUBLIC_NODE.md`](DEPLOY_PUBLIC_NODE.md). The rest of this document is
the threat model and the remaining plan for operators who want a pure P2P-only
profile or a future split RPC design. In particular, the `--no-rpc` flag
described below is **not implemented**; use `--public-api` with a proxy
allowlist, or keep RPC loopback-only and do not expose it.

## Scope

This map applies to the rewritten `svc-v2` P-521/SHA-512 code in this working tree. It does **not** apply to the retired `svc-tor-v1` / protocol-4 or `svc-v1` chains.

Goal for a pure P2P-only profile: a public server exposes **only the P2P
protocol**. The JSON/dashboard layer becomes a local operator concern, never a
WWW-facing service. The implemented payment profile is the narrow exception
described above.

---

## 1. Current state

The node currently starts two independent listeners:

| Layer | Address | Purpose | Code |
| --- | --- | --- | --- |
| P2P clearnet | `0.0.0.0:9411` | Peer gossip, DHT, block/mempool sync | `src/node/service.rs` |
| P2P onion | virtual `:80` | Same protocol over Arti | `src/net/arti.rs`, `src/node/service.rs` |
| JSON RPC + dashboard | `127.0.0.1:9400` by default | GUI, wallet, miner, browser dashboard | `src/node/rpc.rs`, `web/` |

Important current facts:

- `rpc::serve()` is always spawned by `service::run()` in `src/node/service.rs`.
- `DEFAULT_RPC = "127.0.0.1:9400"` in `src/node/rpc.rs`.
- A random token is created in `<data-dir>/rpc-token`, mode `0600` on Unix.
- `PUBLIC_GET` in `src/node/rpc.rs` currently allows unauthenticated `GET` for:
  `/api/status`, `/api/tip`, `/api/blocks`, `/api/peers`, `/api/mempool`.
- The dashboard assets are embedded into the node binary via `include_str!` in `route()`:
  `/`, `/index.html`, `/style.css`, `/app.js`.
- State-changing and wallet-facing endpoints require the token, but the endpoints still exist on the same listener as the P2P node.

---

## 2. Target architecture

```text
Public server (WWW)                  Operator machine
-------------------                  ----------------
svc-node --no-rpc                    svc-node --rpc 127.0.0.1:9400
  P2P :9411  <---------- gossip ---->  P2P :9411
  onion :80                            wallet/GUI/miner -> local RPC :9400
  no :9400
  no dashboard
  no rpc-token
```

Rules:

1. A public node never binds `9400`.
2. A public node never serves `web/` assets.
3. No `/api/*` endpoint is reachable from the WAN.
4. Local full nodes may keep loopback RPC for the GUI/CLI.
5. Remote administration happens over SSH or a VPN, not by exposing RPC.

---

## 3. Phase 0 — policy and defaults

Files:

- `README.md`
- `docs/PROTOCOL.md`
- `src/bin/svc-node.rs`
- `src/node/service.rs`

Actions:

1. Keep no documented `--rpc 0.0.0.0:9400` example; the earlier local-test note was removed.
2. Keep `DEFAULT_RPC = "127.0.0.1:9400"` unchanged.
3. Add `--no-rpc` to `svc-node` CLI and `NodeConfig`.
4. When `--no-rpc` is set:
   - do not call `resolve_rpc_token()`;
   - do not create/read `rpc-token`;
   - do not spawn `rpc::serve()`;
   - do not print the RPC address in the startup banner.
5. Reject non-loopback RPC binds unless an explicit unsafe override is added later. For the public profile, simply fail:

```text
error: RPC bind must be loopback; use --no-rpc for a public node
```

Acceptance:

```bash
svc-node --data-dir /var/lib/svc/node --no-rpc --clearnet node.example.org:9411
ss -lntp | grep ':9411'   # present
ss -lntp | grep ':9400'   # empty
test ! -e /var/lib/svc/node/rpc-token
```

---

## 4. Phase 1 — split node profiles

Files:

- `src/bin/svc-node.rs`
- `src/node/service.rs`

Introduce two profiles:

```bash
# Public full node
svc-node --profile public --data-dir /var/lib/svc/node \
  --clearnet node.example.org:9411

# Local full node / GUI node
svc-node --profile local --data-dir data/v2 \
  --rpc 127.0.0.1:9400
```

Implementation notes:

- `public` implies `--no-rpc`.
- `local` implies loopback RPC only.
- Keep explicit flags as aliases so existing scripts do not break:
  - `--no-rpc` == `--profile public`
  - `--rpc ...` == `--profile local`
- The P2P start path (`clearnet`, onion, gossip, DHT, sync) must be identical in both profiles.

---

## 5. Phase 2 — remove the dashboard from the node

Files:

- `src/node/rpc.rs`
- `web/index.html`
- `web/app.js`
- `web/style.css`

Recommended: remove the embedded dashboard entirely from `svc-node`.

Actions:

1. Delete routes `/`, `/index.html`, `/style.css`, `/app.js` from `route()`.
2. Remove the `include_str!("../../web/...")` calls.
3. Move `web/` into a separate local-only tool, or delete it if the native GUI is sufficient.
4. If a dashboard is still wanted, serve it from a separate loopback-only process with its own token, never from the public node.

Acceptance:

```bash
curl -sS http://127.0.0.1:9400/       # 404 or connection refused
curl -sS http://127.0.0.1:9400/app.js # 404 or connection refused
```

---

## 6. Phase 3 — remove unauthenticated API reads

Files:

- `src/node/rpc.rs`

Actions:

1. Delete `PUBLIC_GET`.
2. Change `requires_token()` so every `/api/*` route requires a token:

```rust
fn requires_token(method: &str, path: &str) -> bool {
    let _ = method;
    path.starts_with("/api/")
}
```

3. Update any local tooling that relied on public reads:
   - `src/bin/svc-gui.rs`
   - `src/bin/svc-wallet.rs`
   - `src/bin/svc-miner.rs`

They already resolve `rpc-token` from the data directory, so this should be a small change.

Acceptance:

```bash
curl -sS -o /dev/null -w '%{http_code}\n' http://127.0.0.1:9400/api/status
# 401 without token

curl -sS -o /dev/null -w '%{http_code}\n' \
  -H "Authorization: Bearer $(cat data/v2/rpc-token)" \
  http://127.0.0.1:9400/api/status
# 200
```

---

## 7. Phase 4 — harden the public server

Files / operational config:

- firewall / security groups
- `seeds.default.txt`
- `data/seeds.txt`
- deployment docs

Actions:

1. Allow inbound TCP `9411` only.
2. Block inbound TCP `9400` at the host firewall and cloud security group.
3. Do not put the node behind an HTTP reverse proxy.
4. Keep `seeds.default.txt` empty so a public server cannot inherit retired testnet peers.
5. Use `seeds.txt` only for first contacts you explicitly trust.
6. Advertise a real public endpoint:

```bash
svc-node --data-dir /var/lib/svc/node --no-rpc \
  --clearnet node.example.org:9411
```

7. Keep Tor optional:

```bash
svc-node --data-dir /var/lib/svc/node --no-rpc \
  --clearnet node.example.org:9411
# onion service starts unless --no-tor is passed
```

Acceptance:

```bash
curl -sS --max-time 3 http://node.example.org:9400/api/status
# connection refused / timeout

timeout 3 bash -c '</dev/tcp/node.example.org/9411'
# succeeds
```

---

## 8. Phase 5 — tests

Add tests in:

- `src/node/service.rs`
- `src/node/rpc.rs`

Required tests:

1. `no_rpc_profile_does_not_bind_rpc`
2. `no_rpc_profile_does_not_create_token_file`
3. `no_rpc_profile_still_starts_clearnet_listener`
4. `all_api_routes_require_token`
5. `dashboard_routes_removed`
6. `non_loopback_rpc_bind_rejected`

Verification commands:

```bash
cargo fmt --all
cargo clippy --all-targets -- -D warnings
cargo test --all-targets
cargo build --release
git diff --check
```

---

## 9. Phase 6 — documentation cleanup

Files:

- `README.md`
- `PROJECT.md`
- `ARCHITECTURE.md`
- `docs/PROTOCOL.md`
- `docs/PUBLISH.md`

Actions:

1. Describe public nodes as P2P-only.
2. Describe RPC as a local control plane only.
3. Remove all instructions that expose `9400` to the LAN/WAN.
4. Add a deployment example:

```bash
svc-node --data-dir /var/lib/svc/node --no-rpc \
  --clearnet node.example.org:9411
```

5. Leave `docs/WHITEPAPER.md` untouched; it contains user-owned edits.

---

## 10. Definition of done

A public node is complete when:

- `0.0.0.0:9411` is listening.
- No listener exists on `9400`.
- No `rpc-token` file exists in its data directory.
- `/`, `/app.js`, and every `/api/*` path are unreachable over HTTP from another machine.
- The node still syncs blocks and peers with another full node.
- The GUI, wallet, and miner work against a separate loopback-only local node.

No commit or push is included in this map.
