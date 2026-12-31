#!/usr/bin/env bash
# Install SaveCoins 0.7.2 for the current user (Linux desktop / Cinnamon).
# Provides a taskbar-pinnable launcher with the SaveCoins icon and no terminal.
set -euo pipefail

DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
BIN="$HOME/.local/bin"
APP="$HOME/.local/share/applications"
ICONS="$HOME/.local/share/icons/hicolor/512x512/apps"

mkdir -p "$BIN" "$APP" "$ICONS"
install -m 0755 "$DIR/svc-node" "$DIR/svc-wallet" "$DIR/svc-miner" "$DIR/svc-gui" "$BIN/"
install -m 0644 "$DIR/savecoins.desktop" "$APP/savecoins.desktop"
install -m 0644 "$DIR/icon.png" "$ICONS/savecoins.png"

command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database "$APP" || true
command -v gtk-update-icon-cache >/dev/null 2>&1 && gtk-update-icon-cache -f -t "$HOME/.local/share/icons/hicolor" || true

echo "SaveCoins installed to $BIN and registered in the application menu."
echo "Launch SaveCoins from the menu and pin it to the taskbar (no console window)."
