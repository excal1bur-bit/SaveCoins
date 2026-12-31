# Deploying a public SaveCoins payment node

This is the operational walkthrough for a **`svc-v2`** node that serves the
Android wallet over HTTPS while keeping node-control RPC private. It assumes a
fresh Debian 12 or Ubuntu 24.04 server with a public IPv4 address. Commands use
`/opt/savecoins` for binaries and `/var/lib/savecoins` for chain data.

> **Beta warning.** `svc-v2` consensus and cryptography are unaudited. Do not
> treat this deployment as a bank. Start with a small wallet and keep an offline
> backup of every key.

## Live deployment

The current public node is served at `node.savecoin.eu` (`45.133.9.43`):

- API: `https://node.savecoin.eu`
- P2P: `node.savecoin.eu:9411`
- TLS: Let's Encrypt certificate for `node.savecoin.eu`. The server IP keeps a
  short-lived **IP certificate** so direct `https://45.133.9.43` access still
  works.
- Proxy: nginx; only the payment routes below are exposed, admin RPC stays
  token-only. Both the DNS name and the IP serve the same API.
- RPC: `127.0.0.1:9500`; P2P: `0.0.0.0:9411`
- Data: `/var/lib/savecoins`; binaries: `/opt/savecoins`
- systemd: `savecoins-node.service`, `savecoins-miner.service`, and
  `certbot-renew.timer`

The live host uses `node.savecoin.eu` in the `savecoin.eu` zone, backed by a
wildcard `*` A record pointing at the server IP. The examples below use
`savecoin.eu` as a stand-in for your own domain.

## 0. What you are building

```
Android wallet  ──HTTPS 443──►  Caddy / nginx  ──HTTP 127.0.0.1:9500──►  svc-node
                                                                         │
other svc-v2 peers ◄──────────── clearnet TCP 9411 ──────────────────────┘
```

- **P2P** listens on `0.0.0.0:9411` and advertises the public IP or DNS name,
  for example `node.savecoin.eu:9411`.
- **RPC** stays on loopback. `--public-api` unlocks only the payment and mining
  endpoints: chain reads, balances, activity, templates, signed transaction
  submission and proof-of-work block submission.
- **Admin** endpoints (`POST /api/peers`, `/api/identity`, `/api/seeds`) still
  require the 256-bit bearer token in `/var/lib/savecoins/rpc-token`.
- **TLS** is terminated by Caddy or nginx. Never expose port 9500 directly.

## 1. Prerequisites

- A VPS with at least 2 GB RAM, 20 GB disk, and a static public IPv4 address.
- Control of the `savecoin.eu` DNS zone.
- Ports **22**, **80**, **443**, and **9411/tcp** open. Do **not** open 9500.
- A dedicated non-root Unix user for the node.
- Optionally an IPv6 address; publish an `AAAA` record if you have one.

## 2. DNS

Create these records at your registrar or DNS host. The live server uses a
wildcard `*` A record, which also covers `node.savecoin.eu`:

| Name | Type | Value | Proxy |
| --- | --- | --- | --- |
| `*.savecoin.eu` | `A` | your VPS IPv4 | **DNS only** |
| `savecoin.eu` | `AAAA` | your VPS IPv6 (optional) | **DNS only** |

If you use Cloudflare, set the records to **DNS only** (grey cloud). Cloudflare's
normal proxy does not forward the P2P port 9411, and the node advertises the
DNS name to other peers. You can still put a separate hostname such as
`api.savecoin.eu` behind a proxy later, but keep the P2P hostname direct.

Wait for `dig +short node.savecoin.eu` to return the VPS address before
requesting a TLS certificate.

Request a normal DNS certificate for the payment API:

```bash
/opt/certbot/bin/certbot certonly --standalone --http-01-port 8080 \
  --cert-name node.savecoin.eu -d node.savecoin.eu \
  --agree-tos --register-unsafely-without-email
```

If you also want direct-IP HTTPS (as the live deployment does), keep an IP
certificate with the short-lived profile:

```bash
/opt/certbot/bin/certbot certonly --standalone --http-01-port 8080 \
  --preferred-profile shortlived --ip-address 45.133.9.43 \
  --cert-name ip-45.133.9.43 --agree-tos --register-unsafely-without-email
```

Then point nginx at
`/etc/letsencrypt/live/node.savecoin.eu/{fullchain,privkey}.pem` (or the IP
certificate for the IP server block) and reload it from the certbot deploy hook.

## 3. Server preparation

```bash
sudo adduser --system --group --home /var/lib/savecoins --shell /usr/sbin/nologin savecoins
sudo install -d -o savecoins -g savecoins -m 0750 /var/lib/savecoins
sudo install -d -o root -g root -m 0755 /opt/savecoins

# Firewall (ufw example)
sudo ufw allow 22/tcp
sudo ufw allow 80/tcp
sudo ufw allow 443/tcp
sudo ufw allow 9411/tcp
sudo ufw enable
```

If you use nftables or a cloud security group, open the same four TCP ports.
Never open 9500/9400 to the internet.

## 4. Build and install

On a build machine (or on the server if it has a Rust toolchain):

```bash
git clone <your-repository> savecoins
cd savecoins
cargo build --release
sudo install -o root -g root -m 0755 target/release/svc-node /opt/savecoins/
sudo install -o root -g root -m 0755 target/release/svc-miner /opt/savecoins/
sudo install -o root -g root -m 0755 target/release/svc-wallet /opt/savecoins/
```

`svc-gui` is a desktop application and is not needed on the server.

## 5. Create the node data directory

The first start creates the chain, the node identity, the RPC token, and the
Arti onion-service state:

```bash
sudo -u savecoins /opt/savecoins/svc-node \
  --data-dir /var/lib/savecoins \
  --rpc 127.0.0.1:9500 \
  --public-api \
  --clearnet savecoin.eu:9411 \
  --clearnet-bind 0.0.0.0:9411 \
  --no-default-seeds
```

This node is the P2P first contact: local desktop/Android nodes bootstrap their
chain from `node.savecoin.eu:9411`, publish their signed onion peer records to
it, and continuously sync peer lists and blocks with the swarm. Keep P2P
enabled (`p2p-paused` absent) so they can register and catch up.

Leave it running long enough to print the `.onion` address and to create
`/var/lib/savecoins/rpc-token`, then stop it with `Ctrl-C`. Confirm:

```bash
sudo ls -l /var/lib/savecoins
sudo cat /var/lib/savecoins/rpc-token   # keep this secret
```

Do not delete `rpc-token`, `identity.json`, or the chain files. The token is
required by `svc-miner`, `svc-wallet`, and the admin RPC endpoints.

## 6. Run the node with systemd

Create `/etc/systemd/system/savecoins-node.service`:

```ini
[Unit]
Description=SaveCoins svc-v2 public payment node
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
User=savecoins
Group=savecoins
WorkingDirectory=/opt/savecoins
ExecStart=/opt/savecoins/svc-node \
  --data-dir /var/lib/savecoins \
  --rpc 127.0.0.1:9500 \
  --public-api \
  --clearnet savecoin.eu:9411 \
  --clearnet-bind 0.0.0.0:9411 \
  --no-default-seeds
Restart=on-failure
RestartSec=5
LimitNOFILE=65536
NoNewPrivileges=true
PrivateTmp=true
ProtectSystem=strict
ProtectHome=true
ReadWritePaths=/var/lib/savecoins

[Install]
WantedBy=multi-user.target
```

Then:

```bash
sudo systemctl daemon-reload
sudo systemctl enable --now savecoins-node
sudo journalctl -u savecoins-node -f
```

If you do not want an onion service, add `--no-tor`. Keeping Tor enabled gives
the node a second, privacy-preserving transport. Both transports can announce
the same signed peer record set.

## 7. Put TLS in front of the payment API

### Option A — Caddy (recommended, automatic certificates)

Install Caddy from your distribution or <https://caddyserver.com/docs/install>.
Create `/etc/caddy/Caddyfile`:

```caddyfile
savecoin.eu {
    encode zstd gzip

    @payment path /api/health /api/status /api/tip /api/manifest /api/blocks /api/block /api/balance /api/activity /api/fee /api/tx /api/help /api/template
    handle @payment {
        reverse_proxy 127.0.0.1:9500
    }

    handle {
        respond "SaveCoins payment API" 404
    }

    header {
        Strict-Transport-Security "max-age=31536000; includeSubDomains"
        X-Content-Type-Options "nosniff"
        Referrer-Policy "no-referrer"
        -Server
    }
}
```

```bash
sudo systemctl reload caddy
curl -fsS https://savecoin.eu/api/health
```

Caddy obtains and renews the certificate automatically. The node itself still
adds CORS headers for the public API, so a browser wallet on another origin can
read it.

### Option B — nginx with rate limiting

```nginx
limit_conn_zone $binary_remote_addr zone=svc_conn:10m;
limit_req_zone $binary_remote_addr zone=svc_admin:10m rate=10r/m;
limit_req_zone $binary_remote_addr zone=svc_tx:10m rate=30r/m;
limit_req_zone $binary_remote_addr zone=svc_read:10m rate=600r/m;
limit_req_zone $binary_remote_addr zone=svc_block:10m rate=60r/m;

server {
    listen 80;
    server_name savecoin.eu;
    return 301 https://$host$request_uri;
}

server {
    listen 443 ssl http2;
    server_name savecoin.eu;

    ssl_certificate     /etc/letsencrypt/live/savecoin.eu/fullchain.pem;
    ssl_certificate_key /etc/letsencrypt/live/savecoin.eu/privkey.pem;

    add_header Strict-Transport-Security "max-age=31536000; includeSubDomains" always;
    add_header X-Content-Type-Options nosniff always;
    add_header Referrer-Policy no-referrer always;
    server_tokens off;
    client_max_body_size 16m;

    limit_req_status 429;
    limit_conn_status 429;
    limit_conn svc_conn 16;

    # Never pass $proxy_add_x_forwarded_for here: a client-supplied header
    # would let it bypass the node's own per-IP rate limit. Set $remote_addr.
    # Token-protected admin endpoints are throttled at the edge too.
    location ~ ^/api/(peers/(clear|resume|status)|identity|seeds)$ {
        limit_req zone=svc_admin burst=10 nodelay;
        limit_except GET POST OPTIONS {
            deny all;
        }
        proxy_pass http://127.0.0.1:9500;
        proxy_set_header Host $host;
        proxy_set_header X-Real-IP $remote_addr;
        proxy_set_header X-Forwarded-For $remote_addr;
        proxy_set_header X-Forwarded-Proto $scheme;
    }

    location = /api/fee {
        limit_req zone=svc_read burst=100 nodelay;
        limit_except POST OPTIONS {
            deny all;
        }
        proxy_pass http://127.0.0.1:9500;
        proxy_set_header Host $host;
        proxy_set_header X-Real-IP $remote_addr;
        proxy_set_header X-Forwarded-For $remote_addr;
        proxy_set_header X-Forwarded-Proto $scheme;
    }

    location = /api/tx {
        limit_req zone=svc_tx burst=5 nodelay;
        limit_except POST OPTIONS {
            deny all;
        }
        proxy_pass http://127.0.0.1:9500;
        proxy_set_header Host $host;
        proxy_set_header X-Real-IP $remote_addr;
        proxy_set_header X-Forwarded-For $remote_addr;
        proxy_set_header X-Forwarded-Proto $scheme;
    }

    # GET fetches one block; POST submits a mined block. Mining is
    # permissionless like P2P relay; the node validates proof of work.
    location = /api/block {
        limit_req zone=svc_block burst=10 nodelay;
        proxy_pass http://127.0.0.1:9500;
        proxy_set_header Host $host;
        proxy_set_header X-Real-IP $remote_addr;
        proxy_set_header X-Forwarded-For $remote_addr;
        proxy_set_header X-Forwarded-Proto $scheme;
    }

    location ~ ^/api/(health|status|tip|manifest|blocks|chain|balance|activity|help|mempool|peers|nodes/active|template|header|headers|proof|checkpoints)$ {
        limit_req zone=svc_read burst=100 nodelay;
        limit_except GET HEAD OPTIONS {
            deny all;
        }
        proxy_pass http://127.0.0.1:9500;
        proxy_set_header Host $host;
        proxy_set_header X-Real-IP $remote_addr;
        proxy_set_header X-Forwarded-For $remote_addr;
        proxy_set_header X-Forwarded-Proto $scheme;
    }

    location / {
        return 404;
    }
}
```

Obtain certificates with `certbot --nginx -d savecoin.eu`, then
`sudo nginx -t && sudo systemctl reload nginx`.

The node also rate-limits unauthenticated `POST /api/tx` and `POST /api/block`
to 30 submissions per source IP per minute and public GETs to 1800 per IP per
minute. Keep the reverse-proxy limits as the first layer. For abuse monitoring,
add a fail2ban jail that bans IPs producing repeated HTTP 429 responses:

```ini
# /etc/fail2ban/filter.d/nginx-svc-abuse.conf
[Definition]
failregex = ^<HOST> - - \[[^\]]+\] "[^"]+" 429 .*$
ignoreregex =

# /etc/fail2ban/jail.d/savecoins-api.conf
[nginx-svc-abuse]
enabled = true
backend = polling
logpath = /var/log/nginx/access.log
maxretry = 30
findtime = 60
bantime = 600
port = 80,443
```

To temporarily pause P2P sync without interrupting payment RPC clients, call
the token-protected `POST /api/peers/clear` (or use **Pause P2P** in the GUI
Network tab). The peer roster and seeds are preserved, so `POST /api/peers/resume`
(redial) restores P2P immediately. There is no RPC to wipe the peer list: a
destructive reset requires shell/filesystem access to the data directory
(stop the node, remove `peers.json` / `seeds*.txt`, start it again).

### Active-node directory

Every node continuously maintains a directory of **current active nodes**:
handshaked peers seen within the last 5 minutes whose chain is on the same
genesis/prefix and within one block of the best known height (i.e. fully
synced). It is available as public read-only JSON:

```bash
curl -fsS https://node.savecoin.eu/api/nodes/active | jq .
```

and the node also atomically writes the same document to
`/var/lib/savecoins/active-nodes.json` every ~30 seconds. Each entry lists the
onion or clearnet endpoint, height, tip, cumulative work, protocol version,
miner address, and `last_seen_seconds_ago`; the node itself is included with
`"self": true` when synced. New desktop GUI and Android nodes bootstrap from
`node.savecoin.eu:9411` on first launch, and their signed peer record (onion
endpoint) is inserted into this node's peer directory during the handshake and
then gossiped to the rest of the swarm.

## 8. Verify from outside

From a machine that is not the server:

```bash
curl -fsS https://node.savecoin.eu/api/health
curl -fsS https://node.savecoin.eu/api/status
curl -fsS "https://node.savecoin.eu/api/blocks?from=0&count=3"
curl -fsS "https://node.savecoin.eu/api/nodes/active"
curl -fsS "https://node.savecoin.eu/api/template?miner=svc1…"
curl -fsS --max-time 60 https://node.savecoin.eu/api/chain -o /tmp/chain.jsonl
```

Expected:

- `network` is `svc-v2`, `protocol` is `5`.
- `height` grows after a miner submits blocks.
- The template endpoint returns a candidate block for permissionless mining.
- `POST /api/tx` returns `{"ok":true,"id":"..."}` for a correctly signed
  transaction.
- Administrative endpoints such as `POST /api/peers` return `401` without the
  token. This is intentional.

Check the P2P listener from another host:

```bash
nc -vz node.savecoin.eu 9411
```

Then start a second node and bootstrap from the public one:

```bash
svc-node --data-dir data/peer --rpc 127.0.0.1:9401 \
  --bootstrap node.savecoin.eu:9411 --no-default-seeds
```

The two nodes stay in sync automatically. Each one advertises its tip every
minute, compares cumulative work, downloads any divergent suffix, and validates
the candidate from genesis before switching to a heavier chain. Give a second
node its own data directory, RPC port and P2P port; never share a data
directory between processes.

## 9. Mining and receiving funds

A public payment node does **not** need to mine, but the chain only advances
when someone does. Run the miner as a separate service so a crash cannot take
the node down. The miner only needs a reward **address**, never its private key.

Create a wallet on a trusted machine (or on the server if you accept the risk):

```bash
svc-wallet --wallet-dir /var/lib/savecoins/wallet new --name treasury --password 'a long passphrase'
svc-wallet --wallet-dir /var/lib/savecoins/wallet address --name treasury
```

Fund that address by mining to it. Create
`/etc/systemd/system/savecoins-miner.service`:

```ini
[Unit]
Description=SaveCoins svc-v2 miner
After=savecoins-node.service
Requires=savecoins-node.service

[Service]
Type=simple
User=savecoins
Group=savecoins
WorkingDirectory=/opt/savecoins
ExecStart=/opt/savecoins/svc-miner \
  --data-dir /var/lib/savecoins \
  mine --address svc1REPLACE_WITH_YOUR_ADDRESS --node 127.0.0.1:9500 --loop
Restart=on-failure
RestartSec=5
NoNewPrivileges=true
PrivateTmp=true
ProtectSystem=strict
ProtectHome=true
ReadWritePaths=/var/lib/savecoins

[Install]
WantedBy=multi-user.target
```

```bash
sudo systemctl daemon-reload
sudo systemctl enable --now savecoins-miner
```

For a production treasury, mine to an address whose key is **offline** and only
use the online wallet for day-to-day payments. The Android wallet is a good
place for small spending balances; export its JSON backup before relying on it.

## 10. Connect the Android wallet

Build and install the app from `android/` (see
[`ANDROID.md`](ANDROID.md)). Then:

1. The app defaults to `https://node.savecoin.eu`; press **Save** to keep it.
2. Press **New wallet**, then **Export** and store the JSON offline.
3. Press **QR** to show your receive address; the sender can scan it from the
   Send card with **Scan recipient QR**.
4. Copy the address and mine or transfer a small test amount to it.
5. Press **Refresh** and confirm the balance and nonce.
6. Press **Start mining** to mine directly to the wallet address; **Stop** ends
   the loop after the current hash. The miner shows hashes and hash rate and
   submits each block it finds.
7. Send a small test payment and wait for a miner to confirm it.

The app signs transactions locally with a P-521 key sealed by the Android
Keystore. The node only ever receives the signed transaction.

## 11. Backups, monitoring, and updates

Back up at least:

- `/var/lib/savecoins/rpc-token` — required for admin access and mining.
- `/var/lib/savecoins/identity.json` — the node's signed identity.
- Any wallet JSON and its passphrase, stored offline.
- `chain.jsonl` if you want a fast restore; otherwise a new node can re-sync.

The public node also exposes the chain as a backup stream:

```bash
# Download, validate and save a chain copy (can target a USB drive)
svc-node fetch-chain --node https://node.savecoin.eu --out /media/usb/chain.jsonl

# Restore by stopping the node and copying the validated file into place
sudo systemctl stop savecoins-miner savecoins-node
sudo -u savecoins cp /media/usb/chain.jsonl /var/lib/savecoins/chain.jsonl
sudo systemctl start savecoins-node savecoins-miner
```

`GET /api/chain` writes one full block per line, matching `chain.jsonl`
exactly. `svc-node fetch-chain` replays every block through consensus checks
before replacing the destination, so a partial or corrupted download is
rejected. Use `?from=N` to resume an interrupted copy.

Wallet backups use the same flash-drive model:

```bash
svc-wallet --wallet-dir /var/lib/savecoins/wallet export \
  --name treasury --out /media/usb/treasury.svc-wallet
svc-wallet --wallet-dir /var/lib/savecoins/wallet import \
  --file /media/usb/treasury.svc-wallet
```

The GUI exposes equivalent **Download chain**, **Export wallet** and
**Import wallet** controls. An encrypted wallet keeps its password; store the
passphrase separately from the backup file.

Useful checks:

```bash
curl -fsS https://node.savecoin.eu/api/health
sudo journalctl -u savecoins-node --since '1 hour ago'
sudo systemctl status savecoins-node savecoins-miner caddy
```

Monitor height, peer count, mempool size, disk space and certificate expiry.
Alert if `/api/health` fails or the height stops advancing for longer than the
expected block interval.

To update a protocol-compatible release:

```bash
sudo systemctl stop savecoins-miner savecoins-node
sudo install -o root -g root -m 0755 target/release/svc-node /opt/savecoins/
sudo install -o root -g root -m 0755 target/release/svc-miner /opt/savecoins/
sudo systemctl start savecoins-node savecoins-miner
```

Never replace wallet files during a software update.

### Consensus reset to protocol 5.0.0 (`tx_root`, five-minute target)

Protocol 5 commits `tx_root` in every block hash, so a pre-v5 `chain.jsonl`
cannot be replayed. Back up the retired chain and clear stale peer records,
while keeping wallets and the mining address:

```bash
sudo systemctl stop savecoins-miner savecoins-node
ts=$(date -u +%Y%m%dT%H%M%SZ)
sudo -u savecoins cp /var/lib/savecoins/chain.jsonl \
  /var/lib/savecoins/chain.jsonl.retired-v4-$ts
sudo -u savecoins rm /var/lib/savecoins/chain.jsonl /var/lib/savecoins/peers.json
sudo install -o root -g root -m 0755 target/release/svc-node /opt/savecoins/
sudo install -o root -g root -m 0755 target/release/svc-miner /opt/savecoins/
sudo systemctl start savecoins-node
curl -fsS http://127.0.0.1:9500/api/status
curl -fsS 'http://127.0.0.1:9500/api/headers?from=0&count=1'
curl -fsS http://127.0.0.1:9500/api/checkpoints
sudo systemctl start savecoins-miner
```

The fresh chain starts at height 0 with `bits: 24`, a five-minute block target
and frozen protocol 5.0.0 genesis. The first retarget happens after 10 blocks
and is clamped to a 4x change, so the chain reaches its target interval within
a few windows. Wallet JSON and the configured miner address are unchanged, but
balances restart at zero. Every peer and client must run the matching release;
protocol < 5 peers are rejected at the handshake, and an old chain does not
share the new genesis.

## 12. Security checklist

- [ ] DNS records are **DNS only** for the P2P hostname; port 9411 is reachable.
- [ ] Only 22, 80, 443 and 9411/tcp are open. 9500 is loopback-only.
- [ ] `rpc-token` is mode `0600`, never committed, never sent to the Android app.
- [ ] The reverse proxy exposes only the payment allowlist and returns 404 for
      everything else.
- [ ] TLS is valid and auto-renewing; HSTS is enabled.
- [ ] The node runs as an unprivileged user with a read-only system.
- [ ] Wallet keys are backed up offline; the server holds only a spending float.
- [ ] `--public-api` transaction/read rate limits, proxy rate limits, connection
      limit and fail2ban 429 jail are active.
- [ ] `X-Forwarded-For` is set to `$remote_addr` (never `$proxy_add_x_forwarded_for`).
- [ ] Logs are rotated and do not contain private keys or the RPC token.
- [ ] You have read the beta warning and the open audit items in
      [`PUBLISH.md`](PUBLISH.md).

## 13. Launch-day order

1. DNS and firewall.
2. Start `svc-node`, confirm `/api/health`.
3. Start Caddy/nginx, confirm HTTPS from outside.
4. Open 9411 and confirm a second node can bootstrap.
5. Start the miner and watch the height advance.
6. Install the Android app, create a wallet, export the backup.
7. Mine or send a small test payment; wait for confirmation.
8. Announce the clearnet seed `node.savecoin.eu:9411` and the API base
   `https://node.savecoin.eu`.
