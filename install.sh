#!/usr/bin/env bash
# Install muse-cli: venv + package + `muse` launcher on PATH.
set -euo pipefail
cd "$(dirname "$0")"

PY="$(command -v python3 || command -v python)"
if [ -z "$PY" ]; then echo "python3 not found"; exit 1; fi

echo "== creating venv =="
[ -d .venv ] || "$PY" -m venv .venv
export TMPDIR="${TMPDIR:-$PWD/tmp}"; mkdir -p "$TMPDIR"
.venv/bin/pip install -q --upgrade pip
.venv/bin/pip install -q -e .

BIN_DIR="$HOME/.local/bin"
[ -d "$HOME/workspace/bin" ] && BIN_DIR="$HOME/workspace/bin"
mkdir -p "$BIN_DIR"
cat > "$BIN_DIR/muse" <<EOF
#!/usr/bin/env bash
exec "$PWD/.venv/bin/muse" "\$@"
EOF
chmod +x "$BIN_DIR/muse"

echo "installed: $BIN_DIR/muse"
case ":$PATH:" in
  *":$BIN_DIR:"*) ;;
  *) echo "note: $BIN_DIR is not on your PATH — add it, or run: $BIN_DIR/muse" ;;
esac
echo "next: muse auth   # set up your Muse (or 9Router) API key"
echo "then: muse        # start the agent"
