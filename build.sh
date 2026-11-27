#!/usr/bin/env bash
# Build the Rust rewrite (the old C# build.bat is kept for reference only).
set -euo pipefail
cd "$(dirname "$0")"
cargo build --release "$@"
echo "binaries are in ./target/release/{svc-node,svc-wallet,svc-miner}"
