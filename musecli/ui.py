"""Terminal UI: streaming text, tool-call rendering, approval prompts."""
from __future__ import annotations

import json
import sys

from rich.console import Console
from rich.markdown import Markdown
from rich.panel import Panel
from rich.text import Text

ACCENT = "cyan"


class UI:
    def __init__(self, plain: bool = False):
        self.console = Console(highlight=False, force_terminal=None if not plain else False)
        self.plain = plain or not sys.stdout.isatty()
        self._streaming = False

    # ---------- banner / status ----------
    def banner(self, provider: str, model: str, mode: str, cwd: str):
        if self.plain:
            print(f"muse-cli · {provider}/{model} · {mode} mode · {cwd}")
            return
        title = Text()
        title.append("muse", style=f"bold {ACCENT}")
        title.append("  terminal agent", style="dim")
        body = Text()
        body.append(f"{provider} · {model} · {mode} mode\n", style="bold")
        body.append(f"{cwd}\n", style="dim")
        body.append("type a task, or /help for commands · /plan and /build switch modes · Ctrl+C interrupts",
                    style="dim")
        self.console.print(Panel(body, title=title, border_style=ACCENT, expand=False))

    def status_line(self, provider: str, model: str, mode: str, usage: dict):
        u = usage or {}
        tok = ""
        if u.get("prompt_tokens") or u.get("completion_tokens"):
            tok = f" · tokens {u.get('prompt_tokens', 0)}↑ {u.get('completion_tokens', 0)}↓"
        msg = f"[{mode}] {provider}/{model}{tok}"
        if self.plain:
            print(msg)
        else:
            self.console.print(Text(msg, style="dim"))

    def note(self, text: str):
        if self.plain:
            print(f"· {text}")
        else:
            self.console.print(Text(f"· {text}", style="yellow"))

    def error(self, text: str):
        if self.plain:
            print(f"error: {text}", file=sys.stderr)
        else:
            self.console.print(Panel(Text(text), title="error", border_style="red", expand=False))

    # ---------- assistant text ----------
    def stream_token(self, token: str):
        if self.plain:
            sys.stdout.write(token)
            sys.stdout.flush()
            return
        if not self._streaming:
            self._streaming = True
        sys.stdout.write(token)
        sys.stdout.flush()

    def assistant_text(self, text: str, streamed: bool = False):
        if streamed:
            sys.stdout.write("\n")
            sys.stdout.flush()
            self._streaming = False
            return
        if self.plain:
            print(text)
            return
        try:
            self.console.print(Markdown(text))
        except Exception:
            self.console.print(Text(text))

    # ---------- tools ----------
    def tool_call(self, name: str, args: dict):
        summary = _summarize_args(name, args)
        if self.plain:
            print(f"⚙ {name} {summary}")
            return
        self.console.print(Text.assemble(("⚙ ", ACCENT), (name, f"bold {ACCENT}"),
                                         (f" {summary}", "dim")))

    def tool_result(self, name: str, result: str, denied: bool = False):
        preview = _preview(result)
        if self.plain:
            print(f"  ↳ {preview}")
            return
        style = "red" if denied or result.startswith("error") else "dim"
        self.console.print(Text(f"  ↳ {preview}", style=style))

    def todos(self, items: list):
        if self.plain:
            for it in items:
                mark = {"done": "[x]", "in_progress": "[~]"}.get(it.get("status"), "[ ]")
                print(f"  {mark} {it.get('text', '')}")
            return
        lines = []
        for it in items:
            status = it.get("status")
            mark = {"done": "✓", "in_progress": "▶"}.get(status, "·")
            style = "green" if status == "done" else ("bold" if status == "in_progress" else "dim")
            lines.append(Text.assemble((f"{mark} ", style), (it.get("text", ""), style)))
        if lines:
            self.console.print(Panel(Text("\n").join(lines), title="tasks",
                                     border_style="dim", expand=False))

    # ---------- prompts ----------
    def approve(self, tool: str, what: str) -> str:
        """Returns 'y' (once), 'a' (always for this tool), or 'n'."""
        if self.plain:
            print(f"\nPermission needed [{tool}]: {what}")
            ans = input("Allow? [y]es once / [a]lways this tool / [n]o: ").strip().lower()
        else:
            self.console.print(Panel(Text(what), title=f"permission · {tool}",
                                     border_style="yellow", expand=False))
            ans = self.console.input("[y]es once · [a]lways this tool · [n]o: ").strip().lower()
        if ans.startswith("a"):
            return "a"
        if ans.startswith("y"):
            return "y"
        return "n"

    def ask(self, question: str) -> str:
        if self.plain:
            print(f"\n? {question}")
            return input("> ").strip()
        self.console.print(Panel(Text(question), title="question", border_style=ACCENT, expand=False))
        return self.console.input("> ").strip()


def _summarize_args(name: str, args: dict) -> str:
    if name == "bash":
        return f"$ {str(args.get('command', ''))[:120]}"
    if name in ("read", "write", "edit", "list"):
        return str(args.get("path", ""))
    if name == "grep":
        return f"{args.get('pattern', '')!r} in {args.get('path') or '.'}"
    if name == "glob":
        return str(args.get("pattern", ""))
    if name == "fetch":
        return str(args.get("url", ""))
    if name == "http":
        svc = f" [{args['service']}]" if args.get("service") else ""
        return f"{args.get('method', '')} {args.get('url', '')}{svc}"
    if name == "todo":
        return f"{len(args.get('items') or [])} item(s)"
    if name == "ask":
        return str(args.get("question", ""))[:120]
    return json.dumps(args)[:120]


def _preview(result: str, limit: int = 300) -> str:
    flat = " ".join(result.split())
    return flat[:limit] + ("…" if len(flat) > limit else "")
