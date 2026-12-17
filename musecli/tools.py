"""Tool definitions and implementations for the agent loop.

Permission categories:
  read   — safe, always allowed (read/list/grep/glob/fetch GET)
  write  — file writes inside the working directory (allowed in build mode;
           outside cwd needs approval)
  exec   — shell commands; risky patterns need approval
  net    — non-GET HTTP calls need approval in build mode
Plan mode allows only `read` tools plus read-only shell commands.
"""
from __future__ import annotations

import fnmatch
import json
import os
import re
import shutil
import subprocess
import time
from pathlib import Path

import httpx

from .providers import make_http_client

MAX_OUTPUT = 30000  # chars per tool result


def _truncate(text: str, limit: int = MAX_OUTPUT) -> str:
    if len(text) <= limit:
        return text
    return text[:limit] + f"\n... [truncated {len(text) - limit} chars]"


# ---------------- schemas (OpenAI function-calling format) ----------------
def _fn(name, description, props, required):
    return {"type": "function",
            "function": {"name": name, "description": description,
                         "parameters": {"type": "object", "properties": props,
                                        "required": required}}}


TOOL_SCHEMAS = [
    _fn("bash", "Run a shell command and return its output. Use for builds, tests, git, and any CLI program.",
        {"command": {"type": "string", "description": "The shell command to run"},
         "timeout": {"type": "integer", "description": "Timeout in seconds (default 120)"},
         "cwd": {"type": "string", "description": "Working directory (default: current)"}},
        ["command"]),
    _fn("read", "Read a file (optionally a line range).",
        {"path": {"type": "string"},
         "offset": {"type": "integer", "description": "1-based first line"},
         "limit": {"type": "integer", "description": "Max lines (default 2000)"}},
        ["path"]),
    _fn("write", "Create or overwrite a file with the given content.",
        {"path": {"type": "string"}, "content": {"type": "string"}},
        ["path", "content"]),
    _fn("edit", "Replace an exact string in a file. old must match exactly once unless replace_all is true.",
        {"path": {"type": "string"}, "old": {"type": "string"}, "new": {"type": "string"},
         "replace_all": {"type": "boolean"}},
        ["path", "old", "new"]),
    _fn("list", "List a directory.",
        {"path": {"type": "string", "description": "Directory (default: current)"}},
        []),
    _fn("grep", "Search file contents with a regex (ripgrep when available).",
        {"pattern": {"type": "string"}, "path": {"type": "string", "description": "File or dir (default: current)"},
         "glob": {"type": "string", "description": "Filename glob filter, e.g. *.py"}},
        ["pattern"]),
    _fn("glob", "Find files matching a glob pattern, e.g. src/**/*.py.",
        {"pattern": {"type": "string"}, "path": {"type": "string"}},
        ["pattern"]),
    _fn("fetch", "Fetch a web page and return its text. Renders JavaScript when a headless browser tool is available.",
        {"url": {"type": "string"}},
        ["url"]),
    _fn("http", "Call any HTTP API/service: any method, headers, JSON or raw body. Use for REST APIs and webhooks.",
        {"method": {"type": "string", "description": "GET/POST/PUT/PATCH/DELETE"},
         "url": {"type": "string"},
         "headers": {"type": "object", "description": "Extra headers as key/value"},
         "json": {"type": "object", "description": "JSON body (object)"},
         "body": {"type": "string", "description": "Raw body (alternative to json)"},
         "service": {"type": "string", "description": "Configured service name; url is then a path on that service"}},
        ["method", "url"]),
    _fn("todo", "Set or update your task list. Pass the full list each time; status: pending|in_progress|done.",
        {"items": {"type": "array", "items": {"type": "object",
                   "properties": {"text": {"type": "string"}, "status": {"type": "string"}},
                   "required": ["text", "status"]}}},
        ["items"]),
    _fn("ask", "Ask the user a question and wait for their answer. Use only when a decision is truly theirs.",
        {"question": {"type": "string"}},
        ["question"]),
]

TOOL_NAMES = [t["function"]["name"] for t in TOOL_SCHEMAS]

READ_TOOLS = {"read", "list", "grep", "glob", "fetch", "todo", "ask"}
WRITE_TOOLS = {"write", "edit"}


def tool_category(name: str, args: dict) -> str:
    if name in READ_TOOLS:
        return "read"
    if name in WRITE_TOOLS:
        return "write"
    if name == "bash":
        return "exec"
    if name == "http":
        method = str(args.get("method", "GET")).upper()
        return "read" if method == "GET" else "net"
    return "exec"


# ---------------- risky-command detection ----------------
_RISKY = [
    (r"\brm\s+(-[a-z]*[rf][a-z]*\s+)+(/|~|\$HOME|\*)", "recursive/forced delete of a broad path"),
    (r"\brm\s+-[a-z]*r[a-z]*f|\brm\s+-[a-z]*f[a-z]*r", "recursive forced delete"),
    (r"\bsudo\b", "sudo"),
    (r"\b(mkfs|fdisk|parted)\b", "disk formatting/partitioning"),
    (r"\bdd\s+.*\bof=/dev/", "raw disk write"),
    (r">\s*/dev/(sd|nvme|hd)", "write to a disk device"),
    (r"\b(shutdown|reboot|poweroff|halt)\b", "power state change"),
    (r"\b(kill|killall|pkill)\s+(-9\s+)?1\b", "killing init"),
    (r"\bcurl\b.*\|\s*(sudo\s+)?(ba)?sh\b", "piping a download into a shell"),
    (r"\bwget\b.*\|\s*(sudo\s+)?(ba)?sh\b", "piping a download into a shell"),
    (r"\bgit\s+push\b.*(--force|-f\b)", "force push"),
    (r"\bgit\s+reset\s+--hard\b", "hard git reset"),
    (r"\bchmod\s+-R\s+777\b", "recursive world-writable chmod"),
    (r"\bchown\s+-R\b", "recursive chown"),
    (r"\b(systemctl|service)\s+(stop|disable|mask)\b", "stopping/disabling a service"),
    (r"\bapt(-get)?\s+(remove|purge)\b", "package removal"),
    (r"\bpip\s+uninstall\b", "package uninstall"),
    (r"\bDROP\s+(TABLE|DATABASE)\b", "SQL drop"),
    (r"\bTRUNCATE\s+TABLE\b", "SQL truncate"),
    (r":\(\)\s*\{", "fork bomb"),
    (r"\bcrontab\s+-r\b", "crontab removal"),
]

_READONLY_PREFIXES = (
    "ls", "cat", "head", "tail", "wc", "pwd", "echo", "printf", "grep", "rg",
    "find", "stat", "file", "du", "df", "ps", "env", "printenv", "which",
    "whoami", "date", "uname", "git status", "git log", "git diff",
    "git branch", "git show", "git rev-parse", "python3 --version",
    "node --version", "curl -s", "curl --silent",
)


def risky_reason(command: str) -> str | None:
    for pattern, why in _RISKY:
        if re.search(pattern, command, re.IGNORECASE):
            return why
    return None


def is_readonly_command(command: str) -> bool:
    cmd = command.strip()
    if any(tok in cmd for tok in (";", "&&", "||", ">", "`", "$(")):
        # allow simple pipes between readonly commands
        parts = [p.strip() for p in cmd.split("|")]
        return all(is_readonly_command(p) for p in parts) if "|" in cmd and ";" not in cmd and "&&" not in cmd else False
    if "|" in cmd:
        return all(is_readonly_command(p) for p in cmd.split("|"))
    return any(cmd == p or cmd.startswith(p + " ") for p in _READONLY_PREFIXES)


# ---------------- implementations ----------------
class ToolContext:
    def __init__(self, cwd: str, services: dict, ask_fn=None, todo_fn=None):
        self.cwd = cwd
        self.services = services
        self.ask_fn = ask_fn
        self.todo_fn = todo_fn


def run_tool(name: str, args: dict, ctx: ToolContext) -> str:
    try:
        fn = _IMPL.get(name)
        if fn is None:
            return f"error: unknown tool '{name}'"
        return _truncate(str(fn(args, ctx)))
    except Exception as exc:
        return f"error: {type(exc).__name__}: {exc}"


def _resolve(path: str, ctx: ToolContext) -> Path:
    p = Path(os.path.expanduser(path))
    if not p.is_absolute():
        p = Path(ctx.cwd) / p
    return p


def _bash(args, ctx):
    command = args.get("command", "")
    timeout = int(args.get("timeout") or 120)
    cwd = args.get("cwd") or ctx.cwd
    start = time.time()
    try:
        r = subprocess.run(command, shell=True, cwd=cwd, capture_output=True,
                           text=True, timeout=timeout)
        out = r.stdout or ""
        if r.stderr:
            out += ("\n[stderr]\n" if out else "") + r.stderr
        dur = time.time() - start
        return f"exit {r.returncode} ({dur:.1f}s)\n{out}" if out else f"exit {r.returncode} ({dur:.1f}s), no output"
    except subprocess.TimeoutExpired as exc:
        partial = (exc.stdout or b"").decode("utf-8", "replace") if isinstance(exc.stdout, bytes) else (exc.stdout or "")
        return f"error: command timed out after {timeout}s\n{partial}"


def _read(args, ctx):
    p = _resolve(args["path"], ctx)
    if not p.exists():
        return f"error: no such file: {p}"
    if p.is_dir():
        return f"error: {p} is a directory (use list)"
    lines = p.read_text(encoding="utf-8", errors="replace").splitlines()
    offset = max(int(args.get("offset") or 1), 1)
    limit = int(args.get("limit") or 2000)
    chunk = lines[offset - 1: offset - 1 + limit]
    numbered = "\n".join(f"{offset + i}: {line}" for i, line in enumerate(chunk))
    return f"{p} ({len(lines)} lines)\n{numbered}"


def _write(args, ctx):
    p = _resolve(args["path"], ctx)
    p.parent.mkdir(parents=True, exist_ok=True)
    content = args.get("content", "")
    p.write_text(content, encoding="utf-8")
    return f"wrote {p} ({len(content)} chars)"


def _edit(args, ctx):
    p = _resolve(args["path"], ctx)
    if not p.exists():
        return f"error: no such file: {p}"
    text = p.read_text(encoding="utf-8", errors="replace")
    old, new = args.get("old", ""), args.get("new", "")
    count = text.count(old)
    if count == 0:
        return "error: old string not found (read the file and match exactly, including whitespace)"
    if count > 1 and not args.get("replace_all"):
        return f"error: old string matches {count} times; add context to make it unique or set replace_all"
    p.write_text(text.replace(old, new), encoding="utf-8")
    return f"edited {p} ({count} replacement{'s' if count != 1 else ''})"


def _list(args, ctx):
    p = _resolve(args.get("path") or ".", ctx)
    if not p.exists():
        return f"error: no such path: {p}"
    if p.is_file():
        return f"{p} (file, {p.stat().st_size} bytes)"
    entries = []
    for e in sorted(p.iterdir(), key=lambda x: (not x.is_dir(), x.name.lower())):
        if e.is_dir():
            entries.append(f"{e.name}/")
        else:
            entries.append(f"{e.name} ({e.stat().st_size} B)")
    return f"{p}\n" + "\n".join(entries) if entries else f"{p} (empty)"


def _grep(args, ctx):
    pattern = args["pattern"]
    path = str(_resolve(args.get("path") or ".", ctx))
    glob = args.get("glob") or ""
    rg = shutil.which("rg")
    if rg:
        cmd = [rg, "-n", "--max-count", "5", "-e", pattern, path]
        if glob:
            cmd += ["-g", glob]
        r = subprocess.run(cmd, capture_output=True, text=True, timeout=60)
        return r.stdout or f"no matches for {pattern!r} in {path}"
    hits = []
    root = Path(path)
    files = [root] if root.is_file() else [p for p in root.rglob("*") if p.is_file()]
    rx = re.compile(pattern)
    for f in files:
        if glob and not fnmatch.fnmatch(f.name, glob):
            continue
        try:
            for i, line in enumerate(f.read_text(encoding="utf-8", errors="ignore").splitlines(), 1):
                if rx.search(line):
                    hits.append(f"{f}:{i}: {line.strip()[:200]}")
                    if len(hits) >= 200:
                        return "\n".join(hits)
        except OSError:
            continue
    return "\n".join(hits) if hits else f"no matches for {pattern!r} in {path}"


def _glob(args, ctx):
    root = _resolve(args.get("path") or ".", ctx)
    matches = sorted(str(p) for p in root.glob(args["pattern"]) if p.is_file())
    return "\n".join(matches[:500]) if matches else f"no files match {args['pattern']!r} under {root}"


def _fetch(args, ctx):
    url = args["url"]
    obscura = shutil.which("obscura") or str(Path.home() / "workspace" / "bin" / "obscura")
    if Path(obscura).exists():
        try:
            r = subprocess.run(
                [obscura, "fetch", url, "--eval",
                 "document.body ? document.body.innerText : ''"],
                capture_output=True, text=True, timeout=60)
            text = (r.stdout or "").strip()
            if r.returncode == 0 and text:
                return f"{url}\n{text}"
        except Exception:
            pass
    with make_http_client(url, timeout=45.0) as c:
        r = c.get(url, headers={"User-Agent": "muse-cli/1.0"})
    text = r.text
    if "html" in (r.headers.get("content-type") or ""):
        text = re.sub(r"(?is)<(script|style).*?</\1>", " ", text)
        text = re.sub(r"(?s)<[^>]+>", " ", text)
        text = re.sub(r"\s+", " ", text).strip()
    return f"HTTP {r.status_code} {url}\n{text}"


def _http(args, ctx):
    method = str(args.get("method", "GET")).upper()
    url = args.get("url", "")
    headers = dict(args.get("headers") or {})
    service_name = args.get("service") or ""
    if service_name:
        svc = ctx.services.get(service_name)
        if svc is None:
            known = ", ".join(ctx.services) or "(none configured)"
            return f"error: unknown service '{service_name}'. Configured: {known}"
        url = svc.base_url.rstrip("/") + "/" + url.lstrip("/")
        if svc.auth_env and os.environ.get(svc.auth_env):
            headers.setdefault(svc.auth_header, svc.auth_prefix + os.environ[svc.auth_env])
    kwargs = {"headers": headers}
    if args.get("json") is not None:
        kwargs["json"] = args["json"]
    elif args.get("body") is not None:
        kwargs["content"] = args["body"]
    with make_http_client(url, timeout=60.0) as c:
        r = c.request(method, url, **kwargs)
    body = r.text
    try:
        body = json.dumps(r.json(), indent=2)[:MAX_OUTPUT]
    except Exception:
        pass
    return f"HTTP {r.status_code} {method} {url}\n{body}"


def _todo(args, ctx):
    items = args.get("items") or []
    if ctx.todo_fn:
        ctx.todo_fn(items)
    lines = []
    for it in items:
        mark = {"done": "[x]", "in_progress": "[~]"}.get(it.get("status"), "[ ]")
        lines.append(f"{mark} {it.get('text', '')}")
    return "todo updated:\n" + "\n".join(lines)


def _ask(args, ctx):
    if ctx.ask_fn is None:
        return "error: no interactive user available; proceed with your best judgment and state your assumption"
    return ctx.ask_fn(args.get("question", ""))


_IMPL = {
    "bash": _bash, "read": _read, "write": _write, "edit": _edit,
    "list": _list, "grep": _grep, "glob": _glob, "fetch": _fetch,
    "http": _http, "todo": _todo, "ask": _ask,
}
