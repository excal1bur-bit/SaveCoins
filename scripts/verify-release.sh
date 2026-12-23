#!/usr/bin/env bash
# Verify downloaded SaveCoins release artifacts against SHA256SUMS and,
# when present, the detached GPG signature SHA256SUMS.asc.
#
# Usage: cd <directory with release files> && /path/to/verify-release.sh [keyfile.asc]
set -euo pipefail

if [ ! -f SHA256SUMS ]; then
  echo "SHA256SUMS not found in $(pwd)" >&2
  exit 1
fi

if [ -f SHA256SUMS.asc ]; then
  if [ $# -ge 1 ]; then
    gpg --batch --import "$1"
  fi
  gpg --batch --verify SHA256SUMS.asc SHA256SUMS
  echo "GPG signature: OK"
else
  echo "No SHA256SUMS.asc in this release; checking hashes only." >&2
fi

sha256sum --check --ignore-missing SHA256SUMS
echo "Checksums: OK"
