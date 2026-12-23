#!/usr/bin/env bash
# install-ene.sh — Build ene, install the binary behind the launcher, and
# install the launchers: the usual way to update ene on this machine.
#
#   1. scripts/install-local.sh with PREFIX_BIN=~/.local/lib/ene, so the
#      binary lands where the ene launcher runs it from, never over the
#      launcher in ~/.local/bin;
#   2. scripts/install-wrappers.sh for ~/.local/bin/ene, llama-gpu, the
#      llama-gpu systemd unit and its model list
#      (~/.config/llama-gpu/models.ini, from scripts/wrappers/llama-models.ini);
#   3. the app: an app-launcher entry ("Ene") with an icon that runs
#      `ene --web` (the chat app in your browser); with --desktop also the
#      deprecated iced window, ene-desktop, next to the ene binary and on
#      PATH. Without it, a window installed earlier is removed: it would no
#      longer match the ene it was built with.
#
# Usage:
#   scripts/install-ene.sh              # release build + wrappers
#   scripts/install-ene.sh --debug      # debug build
#   scripts/install-ene.sh --no-llama   # skip llama-gpu, its unit and model list
#   scripts/install-ene.sh --desktop    # also build the deprecated desktop window (iced, GTK 3)
#   scripts/install-ene.sh --no-app     # no app-launcher entry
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
        --help|-h) sed -n '2,24p' "$0" | sed 's/^# //; s/^#//'; exit 0 ;;
        *) local_args+=("$arg") ;;
    esac
done

[[ "$with_desktop" == 1 ]] && local_args+=(--desktop)
PREFIX_BIN="$HOME/.local/lib/ene" "$REPO_ROOT/scripts/install-local.sh" "${local_args[@]}"
# PREFIX_BIN above was only for the binary; the launchers use their default.
env -u PREFIX_BIN "$REPO_ROOT/scripts/install-wrappers.sh" "${wrapper_args[@]}"

if [[ "$with_app" == 1 || "$with_desktop" == 1 ]]; then
    # rofi and app menus read the .desktop entry; dmenu_run lists PATH.
    mkdir -p "$HOME/.local/bin" "$HOME/.local/share/applications" \
        "$HOME/.local/share/icons/hicolor/256x256/apps"
    install -m 0644 "$REPO_ROOT/rust/crates/ene-desktop/assets/icon.png" \
        "$HOME/.local/share/icons/hicolor/256x256/apps/ene.png"
fi
if [[ "$with_app" == 1 ]]; then
    # Through the launcher, so chats get its keys and local-model setup.
    sed "s|@BIN@|$HOME/.local/bin/ene|" \
        "$REPO_ROOT/scripts/wrappers/ene-web.desktop" \
        >"$HOME/.local/share/applications/ene-web.desktop"
    echo "✓ Installed the Ene app entry (runs ene --web; also: ene --web in a terminal)" >&2
fi
if [[ "$with_desktop" == 1 ]]; then
    ln -sf "$HOME/.local/lib/ene/ene-desktop" "$HOME/.local/bin/ene-desktop"
    sed "s|@BIN@|$HOME/.local/lib/ene/ene-desktop|" \
        "$REPO_ROOT/scripts/wrappers/ene-desktop.desktop" \
        >"$HOME/.local/share/applications/ene-desktop.desktop"
    echo "✓ Installed the ene desktop window (ene desktop, ene-desktop, or the app launcher)" >&2
elif [[ -e "$HOME/.local/lib/ene/ene-desktop" ]]; then
    # Only what --desktop put there; chats and settings (~/.ene) stay.
    rm -f "$HOME/.local/lib/ene/ene-desktop" \
        "$HOME/.local/share/applications/ene-desktop.desktop"
    for name in ene-desktop claw-desktop; do
        link="$HOME/.local/bin/$name"
        if [[ -L "$link" && ! -e "$link" ]]; then rm -f "$link"; fi
    done
    echo "✓ Removed the deprecated desktop window (ene desktop opens ene --web; --desktop brings it back)" >&2
fi
if [[ "$with_app" == 1 || "$with_desktop" == 1 ]]; then
    command -v update-desktop-database >/dev/null 2>&1 \
        && update-desktop-database "$HOME/.local/share/applications" 2>/dev/null || true
fi
