#!/usr/bin/env bash
set -euo pipefail

# Simple SaveCoins node setup for a Linux server.
# - installs a prebuilt svc-node binary (or uses a local one)
# - bootstraps from node.savecoin.eu
# - registers this node on the network by advertising your public endpoint
#
# Usage:
#   sudo bash scripts/setup-node.sh [--version v0.2.0] [--data-dir /var/lib/savecoins]
#        [--endpoint YOUR_PUBLIC_IP_OR_DNS:9411] [--bootstrap node.savecoin.eu:9411]
#        [--rpc 127.0.0.1:9500] [--no-public-api]
#
# Re-run is safe: it keeps existing chain/keys.

VERSION="latest"
DATA_DIR="/var/lib/savecoins"
BOOTSTRAP="node.savecoin.eu:9411"
ENDPOINT=""
RPC="127.0.0.1:9500"
PUBLIC_API="1"
REPO="excal1bur-bit/SaveCoins"

while [ $# -gt 0 ]; do
  case "$1" in
    --version) VERSION="$2"; shift 2;;
    --data-dir) DATA_DIR="$2"; shift 2;;
    --bootstrap) BOOTSTRAP="$2"; shift 2;;
    --endpoint) ENDPOINT="$2"; shift 2;;
    --rpc) RPC="$2"; shift 2;;
    --no-public-api) PUBLIC_API="0"; shift 1;;
    *) echo "Unknown arg: $1" >&2; exit 2;;
  esac
done

if [ "$(id -u)" -ne 0 ]; then echo "Run as root (sudo)." >&2; exit 1; fi

arch=$(uname -m)
case "$arch" in
  x86_64|amd64) asset="svc-node-linux-x86_64";;
  aarch64|arm64) asset="svc-node-linux-aarch64";;
  *) echo "Unsupported arch: $arch (build from source)"; exit 1;;
esac

id -u savecoins >/dev/null 2>&1 || useradd --system --home "$DATA_DIR" --shell /usr/sbin/nologin savecoins || true
install -d -o savecoins -g savecoins -m 0750 "$DATA_DIR"
install -d -m 0755 /opt/savecoins

if [ -n "${LOCAL_BIN:-}" ] && [ -f "$LOCAL_BIN" ]; then
  install -m 0755 "$LOCAL_BIN" /opt/savecoins/svc-node
else
  if [ "$VERSION" = "latest" ]; then
    url="https://github.com/${REPO}/releases/latest/download/${asset}"
  else
    url="https://github.com/${REPO}/releases/download/${VERSION}/${asset}"
  fi
  echo "Downloading $url"
  curl -fL "$url" -o /opt/savecoins/svc-node
  chmod 0755 /opt/savecoins/svc-node
fi

# Detect public endpoint if not provided
if [ -z "$ENDPOINT" ]; then
  ip=$(curl -fsS https://api.ipify.org || true)
  if [ -n "$ip" ]; then ENDPOINT="${ip}:9411"; else echo "Set --endpoint PUBLIC_IP_OR_DNS:9411" >&2; exit 1; fi
fi

PUBLIC_FLAG=""
[ "$PUBLIC_API" = "1" ] && PUBLIC_FLAG="--public-api"

cat > /etc/systemd/system/savecoins-node.service <<UNIT
[Unit]
Description=SaveCoins node
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
User=savecoins
Group=savecoins
ExecStart=/opt/savecoins/svc-node --data-dir ${DATA_DIR} --rpc ${RPC} ${PUBLIC_FLAG} --clearnet ${ENDPOINT} --clearnet-bind 0.0.0.0:9411 --no-tor --no-default-seeds --bootstrap ${BOOTSTRAP}
Restart=always
RestartSec=5
LimitNOFILE=65535

[Install]
WantedBy=multi-user.target
UNIT

systemctl daemon-reload
systemctl enable --now savecoins-node

echo "---"
echo "Node started. P2P endpoint: ${ENDPOINT} (open TCP 9411). RPC: ${RPC} (keep local)."
echo "Check:  journalctl -u savecoins-node -f"
echo "Status: curl -fsS http://127.0.0.1:$(echo "$RPC" | awk -F: '{print $NF}')/api/status"
echo "To register/add this peer manually elsewhere: use its endpoint ${ENDPOINT} as --bootstrap or POST /api/peers."
