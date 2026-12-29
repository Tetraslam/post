#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")"
echo "Building postd (release)..."
(cd daemon && cargo build --release)
echo "Building post (release)..."
(cd app && cargo build --release)
mkdir -p "$HOME/.local/bin"
ln -sfn "$PWD/daemon/target/release/postd" "$HOME/.local/bin/postd"
ln -sfn "$PWD/post-launch" "$HOME/.local/bin/post"
echo "Installed ~/.local/bin/postd and ~/.local/bin/post"
