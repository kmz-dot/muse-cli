# muse-cli

A terminal agent like OpenCode — powered by **Muse models** (Meta Model API),
or any OpenAI-compatible API (your 9Router, OpenRouter, a local server...).
It runs an agent loop in your terminal: reads and edits files, runs shell
commands and other CLIs, searches code, fetches web pages, and calls any
HTTP API/service — with permission prompts for risky actions, a read-only
plan mode, streaming output, and resumable sessions.

**Two implementations, one config:** the **Rust** version in [`rust/`](rust/)
(single static binary, recommended) and the original Python version in the
repo root. Both read `~/.config/muse-cli/config.toml` and share session
files, so you can switch freely.

## Install (Rust — recommended)

```bash
cd rust && bash install.sh   # installs the static binary (builds if needed)
muse auth                    # pick a provider (muse / 9router / ropeah bridge)
muse                         # start the agent in the current directory
```

## Install on Termux (Android)

### Option A — prebuilt zip (fastest)

Download `muse-termux-aarch64.zip` (aarch64 Android binary, ~2MB), then in Termux:

```bash
pkg install -y unzip
cd ~/storage/downloads        # or wherever the zip landed
unzip muse-termux-aarch64.zip
bash install-termux.sh        # installs to $PREFIX/bin/muse + openssh/git
muse --version
```

### Option B — build from source in Termux

```bash
pkg install -y rust git
git clone https://github.com/kmz-dot/muse-cli
cd muse-cli/rust
cargo build --release
install -m 0755 target/release/muse "$PREFIX/bin/muse"
```

### Option C — cross-build with the Android NDK (from a PC)

```bash
ANDROID_NDK_HOME=/path/to/android-ndk-r27c bash rust/scripts/build-termux.sh
# -> rust/target/aarch64-linux-android/release/muse
```

### First run on Termux

```bash
muse auth                     # pick a provider
```

- **9router** (free-model tool loop on the phone): choose `9router`, paste a
  9Router API key, then:
  ```bash
  muse --provider 9router run "create hello.txt with: hi from termux"
  ```
- **ropeah** (RopeaH as the agent, via SG2 bridge): needs SSH. One-time setup:
  ```bash
  ssh-keygen -t ed25519 -f ~/.ssh/sg2 -N ""
  cat >> ~/.ssh/config <<'CFG'
  Host sg2
    HostName 54.254.160.149
    User ubuntu
    IdentityFile ~/.ssh/sg2
  CFG
  cat ~/.ssh/sg2.pub          # send this public key to RopeaH to authorize
  ```
  After he adds it on SG2:
  ```bash
  muse --provider ropeah run "say hi"
  muse --provider ropeah --mode orchestrated run "create hello.txt"
  ```

Termux notes: the `bash` tool runs Termux's `sh`; run `termux-setup-storage`
once if you want the agent to reach `/sdcard` files; `pkg install git` gives
the agent git-aware diffs. Config and sessions live in `~/.config/muse-cli`
and `~/.local/share/muse-cli`, same as desktop.

## Install (Python)

```bash
bash install.sh        # creates .venv, installs, links `muse` into ~/workspace/bin or ~/.local/bin
muse auth              # pick a provider, paste an API key (stored chmod 600, never printed)
muse                   # start the agent in the current directory
```

Requirements: Python 3.10+. Works on Linux, macOS, and Termux (Android).

## Providers

| Provider | Base URL | Key from | Models |
|---|---|---|---|
| `muse` (default) | `https://api.meta.ai/v1` | dev.meta.ai → Model API → API keys | `muse-spark-1.3` (fast), `muse-wonder-1.0` (deep) |
| `ropeah` | SG2 task bridge (SSH) | your SG2 SSH key — no API key | **RopeaH himself**: full memory, tools, skills, connectors |
| `9router` | `https://9router.kmztech.my/v1` | your 9Router dashboard (dedicated key) | whatever your 9Router serves (`muse models`) |
| custom | any OpenAI-compatible URL | that service | — |

### The `ropeah` bridge — "use you as the agent"

`muse --provider ropeah` doesn't call a model API. It writes your task to
`~/muse-bridge/inbox/` on SG2 over SSH; a hook wakes RopeaH, who executes
it with his full memory, tools, browser, and connectors, streaming
progress and the result back to your terminal. Pickup takes seconds;
the work takes as long as the work takes. Ctrl+C detaches (task keeps
running); `muse attach <task-id>` reattaches. If RopeaH needs a decision,
the CLI shows his question — answer with your next message in the session.

Trade-off vs the model providers: bridge = the real agent (memory,
judgment, side effects on his side), model = instant standalone coding
loop on your machine. Use both: `/provider ropeah` for "handle this for
me", `/provider muse` for fast local code edits.

Installed on SG2 itself, the bridge needs no SSH: the CLI detects it is
running on the queue machine (`~/muse-bridge` present, no `ssh-sg2`
wrapper) and writes tasks locally. No config needed.

### Orchestrated mode — RopeaH plans, a local model executes

```bash
muse --provider ropeah --mode orchestrated
```

Your task goes to RopeaH first. He plans with full memory/context, does
what only he can do (research, SG2, judgment), and delegates work that
must happen on *your* machine — file edits, local commands, tests — to a
local agent loop driven by a tool-calling model (default: 9Router, so
free models cost nothing). Local results (tool log + git diff) return to
RopeaH, who verifies and either iterates or finishes. Configure the
local loop in `~/.config/muse-cli/config.toml`:

```toml
[bridge]
local_provider = "9router"   # or "muse", or any custom provider
local_model = "<model-id>"   # optional; provider default otherwise
```

This is the OpenCode-style tool loop, but with RopeaH as the brain
instead of a blank model: he knows your projects, levels, servers, and
boundaries, and he checks the local agent's work before calling it done.

Switch anytime: `/provider 9router`, `/model muse-wonder-1.0`, or
`muse --provider 9router --model <id>`. Env overrides: `MUSE_PROVIDER`,
`MUSE_MODEL`, `MUSE_BASE_URL`, `MUSE_API_KEY`, `MODEL_API_KEY`,
`NINEROUTER_API_KEY`.

Models without native tool calling still work: if the endpoint rejects
tool definitions, the CLI automatically falls back to a text tool protocol.

## Use

```bash
muse                          # interactive agent in this directory
muse run "fix the failing tests"     # one-shot task
muse run --mode plan "how should I refactor auth?"   # read-only plan
muse --continue               # resume last session
muse models                   # list provider models
muse config show              # current settings (key value never shown)
```

In chat: `/help`, `/plan`, `/build`, `/model`, `/provider`, `/models`,
`/clear`, `/sessions`, `/resume <id>`, `/usage`, `/exit`.

## Tools the agent can call

`bash` (any shell command/CLI) · `read` / `write` / `edit` files ·
`list` / `grep` / `glob` · `fetch` (web pages, JS-rendered when a
headless tool is available) · `http` (any method/headers/JSON — call any
API or webhook) · `todo` · `ask` (pause and ask you).

Named services: add to `~/.config/muse-cli/config.toml`:

```toml
[services.myapi]
base_url = "https://api.example.com"
description = "My API"
auth_env = "MYAPI_TOKEN"     # bearer token read from this env var
```

The agent then calls `http` with `service="myapi"`, `url="/path"`.

## Safety model

- **build mode**: reads run freely; writes inside the working directory
  run freely; risky shell commands (recursive deletes, sudo, disk ops,
  force-push, `curl | sh`, service stops, SQL drops...), writes outside
  the working directory, and non-GET HTTP calls ask first
  (`y` once / `a` always for that tool / `n` no).
- **plan mode**: read-only. Writes and mutating commands are denied;
  the agent explores and returns a plan.
- `--yes` auto-approves (for scripted `run` jobs). Without it,
  non-interactive runs deny anything needing approval.
- A loop guard stops identical repeated tool calls; `max_turns` caps runaway loops.
- Project instructions: an `AGENTS.md` in the working directory is loaded
  into the agent's system prompt automatically.

## Sessions

Every conversation auto-saves to `~/.local/share/muse-cli/sessions/`.
`muse sessions` lists them; `muse --session <id>` or `/resume <id>` continues one.

## Tests

```bash
.venv/bin/python tests/test_cli.py    # 25 checks against a mock API server
```

## Layout

```
musecli/
  cli.py        commands + REPL
  agent.py      agent loop, permissions, sessions, system prompt
  providers.py  OpenAI-compatible client (streaming, tool calls, text fallback)
  tools.py      tool schemas + implementations + risk detection
  config.py     TOML config, providers, services
  ui.py         terminal rendering + prompts
```
