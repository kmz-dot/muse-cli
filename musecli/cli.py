"""muse-cli entry point: interactive agent, one-shot runs, auth, config."""
from __future__ import annotations

import argparse
import getpass
import os
import sys

from . import __version__
from .agent import Agent
from .config import load_config, save_config, config_path
from .providers import APIError, ChatClient
from .ui import UI

HELP = """commands:
  /help              this help
  /plan /build /orchestrated
                     switch mode (plan = read-only, build = can change things,
                     orchestrated = RopeaH plans, local model executes; bridge only)
  /model [id]        show or set the model
  /provider [name]   show or set the provider (muse, 9router, custom...)
  /models            list models from the current provider
  /clear             start a fresh conversation (new session)
  /sessions          list saved sessions
  /resume <id>       resume a saved session
  /usage             token usage this session
  /exit              quit
Anything else is sent to the agent as a task."""


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(prog="muse", description="Muse CLI — terminal agent")
    parser.add_argument("--version", action="version", version=f"muse-cli {__version__}")
    parser.add_argument("--provider", help="provider name (muse, 9router, ...)")
    parser.add_argument("--model", help="model id")
    parser.add_argument("--mode", choices=["build", "plan", "orchestrated"], help="agent mode")
    parser.add_argument("--yes", action="store_true", help="auto-approve permission prompts")
    parser.add_argument("--continue", dest="cont", action="store_true",
                        help="resume the most recent session")
    parser.add_argument("--session", help="resume a session by id")
    parser.add_argument("--plain", action="store_true", help="plain output (no rich UI)")
    sub = parser.add_subparsers(dest="cmd")
    run_p = sub.add_parser("run", help="run one task and exit")
    run_p.add_argument("task", nargs="+", help="the task")
    sub.add_parser("auth", help="set up a provider API key")
    sub.add_parser("models", help="list models for the current provider")
    sub.add_parser("sessions", help="list saved sessions")
    att_p = sub.add_parser("attach", help="reattach to a bridge (RopeaH) task")
    att_p.add_argument("task_id")
    cfg_p = sub.add_parser("config", help="show or set config values")
    cfg_p.add_argument("action", nargs="?", choices=["show", "set", "path"], default="show")
    cfg_p.add_argument("key", nargs="?")
    cfg_p.add_argument("value", nargs="?")
    args = parser.parse_args(argv)

    cfg = load_config()
    if args.provider:
        cfg.provider = args.provider
    if args.model:
        cfg.model = args.model
    if args.mode:
        cfg.mode = args.mode
    ui = UI(plain=args.plain)

    if args.cmd == "auth":
        return cmd_auth(cfg, ui)
    if args.cmd == "models":
        return cmd_models(cfg, ui)
    if args.cmd == "sessions":
        return cmd_sessions(ui)
    if args.cmd == "attach":
        return cmd_attach(cfg, ui, args.task_id)
    if args.cmd == "config":
        return cmd_config(cfg, ui, args)

    interactive = args.cmd != "run" and sys.stdin.isatty()
    try:
        agent = Agent(cfg, ui, yes=args.yes, interactive=interactive)
    except SystemExit as exc:
        ui.error(str(exc))
        return 1
    if cfg.mode == "orchestrated" and agent.provider.kind != "bridge":
        ui.error("orchestrated mode needs the ropeah bridge: muse --provider ropeah --mode orchestrated")
        return 2

    if args.session or args.cont:
        sid = args.session
        if not sid:
            sessions = Agent.list_sessions()
            sid = sessions[0]["id"] if sessions else ""
        if sid and agent.load_session(sid):
            ui.note(f"resumed session {agent.session_id}")
        elif sid:
            ui.error(f"session not found: {sid}")
            return 1

    if args.cmd == "run":
        task = " ".join(args.task)
        try:
            agent.run_turn(task)
        except APIError as exc:
            ui.error(f"API error ({exc.status}): {exc.message}")
            return 1
        except KeyboardInterrupt:
            ui.note("interrupted")
            return 130
        return 0

    return repl(agent, cfg, ui)


def repl(agent: Agent, cfg, ui: UI) -> int:
    ui.banner(cfg.provider, cfg.active_model() or "(no model set)", agent.mode, agent.cwd)
    try:
        from prompt_toolkit import PromptSession
        from prompt_toolkit.history import InMemoryHistory
        session = PromptSession(history=InMemoryHistory())

        def read_line():
            return session.prompt(f"[{agent.mode}] ❯ ")
    except Exception:
        def read_line():
            return input(f"[{agent.mode}] ❯ ")

    while True:
        try:
            line = read_line().strip()
        except (EOFError, KeyboardInterrupt):
            print()
            return 0
        if not line:
            continue
        if line.startswith("/"):
            if handle_slash(line, agent, cfg, ui):
                return 0
            continue
        try:
            agent.run_turn(line)
            ui.status_line(cfg.provider, cfg.active_model(), agent.mode, agent.total_usage)
        except APIError as exc:
            ui.error(f"API error ({exc.status}): {exc.message}")
            if exc.status == 401:
                ui.note("401 usually means a missing/invalid key — run `muse auth`")
        except KeyboardInterrupt:
            ui.note("interrupted — session saved; keep typing or /exit")
            agent.save_session()
        except SystemExit as exc:
            ui.error(str(exc))


def handle_slash(line: str, agent: Agent, cfg, ui: UI) -> bool:
    """Returns True when the REPL should exit."""
    parts = line.split(maxsplit=1)
    cmd = parts[0].lower()
    arg = parts[1].strip() if len(parts) > 1 else ""
    if cmd in ("/exit", "/quit", "/q"):
        agent.save_session()
        ui.note(f"session {agent.session_id} saved")
        return True
    if cmd == "/help":
        print(HELP)
    elif cmd == "/plan":
        agent.set_mode("plan")
        ui.note("plan mode: read-only exploration, ends with a plan")
    elif cmd == "/build":
        agent.set_mode("build")
        ui.note("build mode: can edit files and run commands (risky ones ask first)")
    elif cmd == "/orchestrated":
        if agent.provider.kind != "bridge":
            ui.error("orchestrated mode needs the ropeah bridge (/provider ropeah first)")
        else:
            agent.set_mode("orchestrated")
            ui.note("orchestrated mode: RopeaH plans/reviews, local model executes on this machine")
    elif cmd == "/model":
        if arg:
            agent.set_model(arg)
            ui.note(f"model: {arg}")
        else:
            ui.note(f"model: {cfg.active_model()} (provider {cfg.provider})")
    elif cmd == "/provider":
        if arg:
            if arg not in cfg.providers:
                ui.error(f"unknown provider '{arg}'. Known: {', '.join(cfg.providers)}")
            else:
                agent.set_provider(arg)
                ui.note(f"provider: {arg} · model: {cfg.active_model()}")
        else:
            ui.note(f"provider: {cfg.provider} · known: {', '.join(cfg.providers)}")
    elif cmd == "/models":
        cmd_models(cfg, ui)
    elif cmd == "/clear":
        agent.messages = []
        agent._reset_system()
        import time, uuid
        agent.session_id = time.strftime("%Y%m%d-%H%M%S") + "-" + uuid.uuid4().hex[:6]
        agent.todos = []
        agent.total_usage = {"prompt_tokens": 0, "completion_tokens": 0}
        ui.note("fresh conversation")
    elif cmd == "/sessions":
        cmd_sessions(ui)
    elif cmd == "/resume":
        if arg and agent.load_session(arg):
            ui.note(f"resumed {agent.session_id}")
        else:
            ui.error("usage: /resume <session-id> (see /sessions)")
    elif cmd == "/usage":
        u = agent.total_usage
        ui.note(f"tokens this session: {u['prompt_tokens']} prompt + {u['completion_tokens']} completion")
    else:
        ui.error(f"unknown command {cmd} — /help lists commands")
    return False


# ---------- subcommands ----------
def cmd_attach(cfg, ui: UI, task_id: str) -> int:
    from .bridge import BridgeClient
    p = cfg.providers.get("ropeah")
    client = BridgeClient(p.ssh_cmd if p else "", p.remote_dir if p else "~/muse-bridge")
    result_lines, in_result = [], [False]

    def on_line(line: str):
        if line.startswith("[[PROGRESS]]"):
            ui.note(line[len("[[PROGRESS]]"):].strip())
        elif line.startswith("[[RESULT]]"):
            in_result[0] = True
        elif line.startswith("[[NEEDS_INPUT]]"):
            ui.note("RopeaH needs input: " + line[len("[[NEEDS_INPUT]]"):].strip())
        elif in_result[0] and not line.startswith("[[DONE]]"):
            result_lines.append(line)

    try:
        status = client.stream(task_id, on_line)
    except KeyboardInterrupt:
        ui.note("detached")
        return 130
    if result_lines:
        ui.assistant_text("\n".join(result_lines).strip(), streamed=False)
    ui.note(f"task {task_id}: {status}")
    return 0 if status == "ok" else 1


def cmd_auth(cfg, ui: UI) -> int:
    print("Set up a provider API key. Keys are stored in")
    print(f"  {config_path()}  (chmod 600, never printed back)")
    names = list(cfg.providers)
    print("providers:", ", ".join(names))
    name = input(f"provider [{cfg.provider}]: ").strip() or cfg.provider
    if name not in cfg.providers:
        base = input("base URL (OpenAI-compatible, e.g. https://api.example.com/v1): ").strip()
        from .config import Provider
        cfg.providers[name] = Provider(name=name, base_url=base)
    p = cfg.providers[name]
    if p.kind == "bridge":
        from .bridge import BridgeClient
        client = BridgeClient(p.ssh_cmd, p.remote_dir)
        if client.local_dir is not None:
            print(f"bridge provider: local queue at {client.local_dir} (this machine is the queue host)")
        else:
            print(f"bridge provider: tasks go to SG2 {p.remote_dir} via SSH")
            print(f"ssh command: {client.ssh_cmd}")
        try:
            client.ensure_dirs()
            print("verified: bridge directories ready")
        except Exception as exc:
            ui.error(f"bridge check failed: {exc}")
            return 1
        cfg.provider = name
        print(f"saved: {save_config(cfg)}")
        print("RopeaH picks tasks up via a hook on his side (seconds). Try: muse run \"say hi\"")
        return 0
    if name == "muse":
        print("Get a Muse key at dev.meta.ai → Model API → API keys (shown once).")
    elif name == "9router":
        print("Create a dedicated key in your 9Router dashboard (API Keys).")
    key = getpass.getpass(f"API key for {name} (hidden): ").strip()
    if not key:
        ui.error("no key entered")
        return 1
    p.api_key = key
    cfg.provider = name
    model = input(f"default model [{p.default_model or 'muse-spark-1.3'}]: ").strip()
    if model:
        p.default_model = model
    path = save_config(cfg)
    print(f"saved to {path}")
    # verify
    client = ChatClient(p.base_url, p.key())
    try:
        models = client.list_models()
        print(f"verified: {p.base_url} reachable, {len(models)} model(s) listed")
        if models:
            print("  " + ", ".join(models[:12]) + ("…" if len(models) > 12 else ""))
    except APIError as exc:
        ui.error(f"could not verify ({exc.status}): {exc.message}")
        print("key saved anyway; check the base URL/key and try `muse models`")
    return 0


def cmd_models(cfg, ui: UI) -> int:
    p = cfg.active_provider()
    if p.kind == "bridge":
        print("  RopeaH (Muse agent) *")
        print("(bridge provider — the agent is RopeaH himself; no model list)")
        return 0
    client = ChatClient(p.base_url, p.key())
    try:
        models = client.list_models()
    except APIError as exc:
        ui.error(f"could not list models ({exc.status}): {exc.message}")
        if p.models:
            print("known models for this provider:")
            for m in p.models:
                print(f"  {m}")
        return 1
    if not models:
        print("provider returned no models")
        return 0
    current = cfg.active_model()
    for m in models:
        mark = " *" if m == current else ""
        print(f"  {m}{mark}")
    print(f"({len(models)} models · * = current)")
    return 0


def cmd_sessions(ui: UI) -> int:
    sessions = Agent.list_sessions()
    if not sessions:
        print("no saved sessions yet")
        return 0
    for s in sessions[:20]:
        print(f"{s['id']}  {s['updated']}  {s['title']}")
    print("resume with: muse --session <id>  (or /resume <id> in chat)")
    return 0


def cmd_config(cfg, ui: UI, args) -> int:
    if args.action == "path":
        print(config_path())
        return 0
    if args.action == "set":
        if not args.key or args.value is None:
            ui.error("usage: muse config set <provider|model|mode|max_turns> <value>")
            return 1
        if args.key == "provider":
            cfg.provider = args.value
        elif args.key == "model":
            cfg.model = args.value
        elif args.key == "mode":
            if args.value not in ("build", "plan"):
                ui.error("mode must be build or plan")
                return 1
            cfg.mode = args.value
        elif args.key == "max_turns":
            cfg.max_turns = int(args.value)
        else:
            ui.error(f"unknown key '{args.key}'")
            return 1
        print(f"saved: {save_config(cfg)}")
        return 0
    p = cfg.active_provider()
    print(f"config file : {config_path()}")
    print(f"provider    : {cfg.provider} ({p.base_url or 'bridge via SG2'})")
    print(f"model       : {cfg.active_model() or '(unset)'}")
    print(f"mode        : {cfg.mode}")
    print(f"max_turns   : {cfg.max_turns}")
    if p.kind == "bridge":
        from .bridge import BridgeClient
        client = BridgeClient(ssh_cmd=p.ssh_cmd, remote_dir=p.remote_dir)
        if client.local_dir is not None:
            print(f"bridge      : local queue at {client.local_dir} (this machine is the queue host)")
        else:
            print(f"bridge ssh  : {client.ssh_cmd}")
            print(f"bridge dir  : {p.remote_dir} (on SG2)")
    else:
        print(f"api key     : {'set' if p.key() else 'MISSING — run `muse auth`'}")
    print(f"providers   : {', '.join(cfg.providers)}")
    if cfg.services:
        print(f"services    : {', '.join(cfg.services)}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
