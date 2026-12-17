#!/usr/bin/env bash
# Install muse (Rust) into ~/.local/bin (or ~/workspace/bin if it exists).
set -euo pipefail
cd "$(dirname "$0")"

if [ -f ./muse ]; then
  BIN=./muse
elif [ -f target/x86_64-unknown-linux-musl/release/muse ]; then
  BIN=target/x86_64-unknown-linux-musl/release/muse
elif [ -f target/release/muse ]; then
  BIN=target/release/muse
else
  echo "building (cargo build --release)..."
  cargo build --release
  BIN=target/release/muse
fi

if [ -d "$HOME/workspace/bin" ]; then
  DEST="$HOME/workspace/bin"
else
  DEST="$HOME/.local/bin"
  mkdir -p "$DEST"
fi
cp "$BIN" "$DEST/muse"
chmod +x "$DEST/muse"
echo "installed: $DEST/muse"
case ":$PATH:" in
  *":$DEST:"*) ;;
  *) echo "note: $DEST is not on your PATH — add it, or run: $DEST/muse" ;;
esac
echo "next: muse auth   # set up a provider (muse / 9router / ropeah bridge)"
echo "then: muse        # start the agent"
