#!/bin/bash
set -e

# Build the release binary
cargo build --release

# Link to ~/.local/bin
mkdir -p "$HOME/.local/bin"
ln -sf "$(pwd)/target/release/ene" "$HOME/.local/bin/ene"

echo "✓ Ene installed to ~/.local/bin/ene"
