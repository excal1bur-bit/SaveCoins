# Node setup (join the SaveCoins consensus network)

SaveCoins is a **consensus-based** network: every node validates blocks/transactions locally and follows the heaviest valid chain (cumulative proof-of-work). No seed/peer is authoritative.

## How networking works

- **P2P (consensus) layer:** nodes connect to peers over TCP (port `9411` by default), exchange signed peer addresses (`getaddr`/`addr` gossip), and sync blocks (`inv`/`getdata`/`block`). This is where consensus happens.
- **RPC (wallet/client) layer:** wallets/GUI/miners talk to a node's HTTP JSON RPC (`127.0.0.1:9400` by default). A public node may expose only the safe payment API over HTTPS via a reverse proxy.
- **GUI/Wallet sync:** the GUI/wallet does not do P2P itself; it reads chain/balance and submits signed txs through a node RPC. For convenience you can point them at a public node (e.g. `https://node.savecoin.eu`). For trust-minimized multi-peer consensus, run your own node (it gossips/syncs from peers) and point wallet/GUI at it (`--rpc http://127.0.0.1:9400`). 
- **RPC failover:** `--rpc` / `--node` accepts comma-separated endpoints (tried in order with failover), e.g. `--rpc "http://127.0.0.1:9400,https://node.savecoin.eu"`. The wallet/GUI will fall back to the next reachable node.

## Quick Linux server setup (bootstrap from main node)

Requirements: Linux x86_64/aarch64, public IP/DNS, port **9411/tcp** open (P2P). Keep RPC private.

```bash
# on your server (as root)
curl -fsSL https://raw.githubusercontent.com/excal1bur-bit/SaveCoins/master/scripts/setup-node.sh -o setup-node.sh
sudo bash setup-node.sh --bootstrap node.savecoin.eu:9411 --endpoint YOUR_PUBLIC_IP_OR_DNS:9411
```

What it does:
- installs `svc-node` to `/opt/savecoins/svc-node`
- creates `/var/lib/savecoins` data dir
- installs/enables a systemd service that bootstraps from `node.savecoin.eu:9411`
- advertises your endpoint so other peers can connect to you

Check:
```bash
journalctl -u savecoins-node -f
curl -fsS http://127.0.0.1:9500/api/status
```

## Manual run

```bash
./svc-node --data-dir /var/lib/savecoins --rpc 127.0.0.1:9500 \
  --public-api --clearnet YOUR_PUBLIC_IP_OR_DNS:9411 --clearnet-bind 0.0.0.0:9411 \
  --no-tor --no-default-seeds --bootstrap node.savecoin.eu:9411
```

## Add/register a peer

- Give other operators your reachable P2P endpoint: `YOUR_PUBLIC_IP_OR_DNS:9411`.
- They add it as `--bootstrap YOUR_PUBLIC_IP_OR_DNS:9411` (first contact) or at runtime:

```bash
curl -X POST http://127.0.0.1:9500/api/peers \
  -H "Authorization: Bearer $(cat /var/lib/savecoins/rpc-token)" \
  -H 'Content-Type: application/json' \
  -d '{"endpoint":"YOUR_PUBLIC_IP_OR_DNS:9411"}'
```

After first contact, peers are discovered via gossip automatically.

## Remove old/stale peer hints

Stop the node, then remove only peer/seed hints (keep chain and keys):

```bash
systemctl stop savecoins-node
rm -f /var/lib/savecoins/peers.json /var/lib/savecoins/seeds.txt
# keep: chain.jsonl, node-id.json, rpc-token, wallet/
systemctl start savecoins-node
```

Then start with only the bootstrap peers you trust (e.g. `--bootstrap node.savecoin.eu:9411`).

## Main public node

- API (HTTPS): `https://node.savecoin.eu` (payment API, `--public-api`)
- P2P: `node.savecoin.eu:9411`

Use the P2P endpoint for bootstrapping nodes; use the HTTPS URL for wallets/GUI.
