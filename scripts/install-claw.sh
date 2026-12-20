#!/usr/bin/env bash
# install-claw.sh — Build claw, install the binary behind the launcher, and
# install the launchers: the usual way to update claw on this machine.
#
#   1. scripts/install-local.sh with PREFIX_BIN=~/.local/lib/claw, so the
#      binary lands where the claw launcher runs it from, never over the
#      launcher in ~/.local/bin;
#   2. scripts/install-wrappers.sh for ~/.local/bin/claw, llama-gpu, the
#      llama-gpu systemd unit and its model list
#      (~/.config/llama-gpu/models.ini, from scripts/wrappers/llama-models.ini);
#   3. the app: an app-launcher entry ("Claw") with an icon that runs
#      `claw --web` (the chat app in your browser); with --desktop also the
#      old iced window, claw-desktop, next to the claw binary and on PATH.
#
# Usage:
#   scripts/install-claw.sh              # release build + wrappers
#   scripts/install-claw.sh --debug      # debug build
#   scripts/install-claw.sh --no-llama   # skip llama-gpu, its unit and model list
#   scripts/install-claw.sh --desktop    # also build the old desktop window (iced, GTK 3)
#   scripts/install-claw.sh --no-app     # no app-launcher entry
#
# Other arguments go to install-local.sh (e.g. --all).
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
local_args=()
wrapper_args=()
with_desktop=0
with_app=1
for arg in "$@"; do
    case "$arg" in
        --no-llama) wrapper_args+=("$arg") ;;
        --desktop) with_desktop=1 ;;
        --no-desktop) with_desktop=0 ;;
        --no-app) with_app=0 ;;
        --help|-h) sed -n '2,20p' "$0" | sed 's/^# //; s/^#//'; exit 0 ;;
        *) local_args+=("$arg") ;;
    esac
done

[[ "$with_desktop" == 1 ]] && local_args+=(--desktop)
PREFIX_BIN="$HOME/.local/lib/claw" "$REPO_ROOT/scripts/install-local.sh" "${local_args[@]}"
# PREFIX_BIN above was only for the binary; the launchers use their default.
env -u PREFIX_BIN "$REPO_ROOT/scripts/install-wrappers.sh" "${wrapper_args[@]}"

if [[ "$with_app" == 1 || "$with_desktop" == 1 ]]; then
    # rofi and app menus read the .desktop entry; dmenu_run lists PATH.
    mkdir -p "$HOME/.local/bin" "$HOME/.local/share/applications" \
        "$HOME/.local/share/icons/hicolor/scalable/apps"
    install -m 0644 "$REPO_ROOT/scripts/wrappers/claw.svg" \
        "$HOME/.local/share/icons/hicolor/scalable/apps/claw.svg"
fi
if [[ "$with_app" == 1 ]]; then
    # Through the launcher, so chats get its keys and local-model setup.
    sed "s|@BIN@|$HOME/.local/bin/claw|" \
        "$REPO_ROOT/scripts/wrappers/claw-web.desktop" \
        >"$HOME/.local/share/applications/claw-web.desktop"
    echo "✓ Installed the Claw app entry (runs claw --web; also: claw --web in a terminal)" >&2
fi
if [[ "$with_desktop" == 1 ]]; then
    ln -sf "$HOME/.local/lib/claw/claw-desktop" "$HOME/.local/bin/claw-desktop"
    sed "s|@BIN@|$HOME/.local/lib/claw/claw-desktop|" \
        "$REPO_ROOT/scripts/wrappers/claw-desktop.desktop" \
        >"$HOME/.local/share/applications/claw-desktop.desktop"
    echo "✓ Installed the claw desktop window (claw desktop, claw-desktop, or the app launcher)" >&2
fi
if [[ "$with_app" == 1 || "$with_desktop" == 1 ]]; then
    command -v update-desktop-database >/dev/null 2>&1 \
        && update-desktop-database "$HOME/.local/share/applications" 2>/dev/null || true
fi
