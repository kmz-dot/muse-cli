# Muse CLI (Rust)

A terminal agent like OpenCode, powered by Muse models — rewritten in Rust.
Single static binary, no Python, no venv. Feature-parity with the Python v1
in the repo root, and config-compatible with it (`~/.config/muse-cli/config.toml`
and session files are shared between both).

## Install

```bash
# from a release zip (static musl binary — runs on any x86_64 Linux):
mkdir -p ~/.local/bin && cp muse ~/.local/bin/ && chmod +x ~/.local/bin/muse

# or build from source:
cargo build --release
cp target/release/muse ~/.local/bin/
```

## Use

```bash
muse auth        # pick a provider, paste a key (or set up the RopeaH bridge)
muse             # interactive agent
muse run "fix the failing test"   # one-shot
```

Providers:

- `muse` — Muse models API (api.meta.ai), key from dev.meta.ai (`MODEL_API_KEY`)
- `9router` — your 9Router proxy (9router.kmztech.my), dedicated key (`NINEROUTER_API_KEY`)
- `ropeah` — the RopeaH bridge: tasks go to RopeaH (Muse agent) via the SG2
  queue; `--mode orchestrated` makes RopeaH plan/review while a local model
  (default: 9Router free models) executes tool calls on this machine
- any custom OpenAI-compatible endpoint via config

Modes: `build` (default), `plan` (read-only), `orchestrated` (bridge only).

Tools: bash, read, write, edit, list, grep, glob, fetch, http (named
services), todo, ask. Risky commands, out-of-tree writes, and non-GET HTTP
ask first; `--yes` auto-approves.

## Tests

```bash
cargo test                       # unit tests (classifiers, text protocol)
MUSE_BIN=target/debug/muse python3 ../tests/test_cli.py   # parity suite vs mock server
```

## Termux (Android)

Prebuilt `muse-termux-aarch64.zip`: unzip in Termux, run `bash install-termux.sh`.
It installs the binary to `$PREFIX/bin/muse`, installs `openssh` + `git`, and
prints the setup steps: `muse auth` for a provider, and for the `ropeah`
bridge an SSH key + `sg2` alias (send the public key to RopeaH to authorize).

Build from source (needs the Android NDK):

```bash
ANDROID_NDK_HOME=/path/to/android-ndk-r27c bash scripts/build-termux.sh
# -> target/aarch64-linux-android/release/muse  (bionic, /system/bin/linker64)
```

Notes: TLS uses bundled Mozilla roots (rustls/webpki), DNS uses Android's
resolver, config/sessions live under `~/.config/muse-cli` and
`~/.local/share/muse-cli` as on desktop. The `bash` tool uses Termux's `sh`.
Verified: full parity suite passes on an ARM build under qemu; the shipped
binary links only bionic `libc`/`libdl`.
