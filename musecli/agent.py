"""The agent loop: model <-> tools, with permissions, modes, and sessions."""
from __future__ import annotations

import copy
import json
import os
import platform
import subprocess
import time
import uuid
from pathlib import Path

from . import tools as toolmod
from .config import Config, data_dir
from .providers import APIError, ChatClient, parse_text_tool_calls

TEXT_PROTOCOL = """
## Tool calling (text protocol)
This model connection does not support native tool calls, so call tools by
emitting a fenced block exactly like this, then stop and wait for the result:

```tool_call
{"name": "bash", "arguments": {"command": "ls -la"}}
```

Available tools: bash(command, timeout?, cwd?), read(path, offset?, limit?),
write(path, content), edit(path, old, new, replace_all?), list(path?),
grep(pattern, path?, glob?), glob(pattern, path?), fetch(url),
http(method, url, headers?, json?, body?, service?), todo(items), ask(question).
Emit one tool_call block per call. After the tool result returns, continue.
When the task is done, reply with plain text and no tool_call block.
"""


def build_system_prompt(cfg: Config, cwd: str, mode: str, native_tools: bool) -> str:
    model = cfg.active_model() or "unknown"
    lines = [
        "You are Muse CLI, a terminal agent that gets real work done: coding, "
        "research, automation, and calling services/APIs. You act through tools, "
        "verify results, and report plainly.",
        "",
        "Rules that always hold:",
        "- Do the work, then report. Don't describe what you could do — do it.",
        "- Verify before claiming success: run the test, read the output, check the file.",
        "- Read files before editing them. Make surgical edits, not rewrites, unless asked.",
        "- If a command fails, read the error and fix the cause; don't retry blindly.",
        "- Never print secrets (API keys, tokens, passwords). Refer to them by where they live.",
        "- Destructive or irreversible actions need the user's approval — the permission "
        "system will ask; don't try to route around it.",
        "- Keep final answers concise: what was done, evidence it worked, what's next if anything.",
        "- Use the todo tool for multi-step tasks (3+ steps): set the list first, keep one item in_progress.",
        "",
        f"Environment: {platform.system()} {platform.release()}, working directory {cwd}, "
        f"date {time.strftime('%Y-%m-%d')}, model {model} via provider {cfg.provider}.",
    ]
    git = _git_summary(cwd)
    if git:
        lines.append(git)
    if mode == "plan":
        lines += [
            "",
            "## Plan mode",
            "You are in PLAN mode: read-only. Explore with read/list/grep/glob/fetch and "
            "read-only shell commands. Do NOT write files, edit, or run mutating commands. "
            "Produce a concrete plan: files to change, steps in order, risks, and how to verify. "
            "End by asking the user to switch to build mode (/build) to execute.",
        ]
    if cfg.services:
        lines += ["", "## Configured services (call via the http tool with service=<name>, url=<path>)"]
        for s in cfg.services.values():
            lines.append(f"- {s.name}: {s.base_url} {('— ' + s.description) if s.description else ''}")
    agents_md = _load_agents_md(cwd)
    if agents_md:
        lines += ["", "## Project instructions (AGENTS.md)", agents_md]
    if not native_tools:
        lines.append(TEXT_PROTOCOL)
    return "\n".join(lines)


def _git_summary(cwd: str) -> str:
    try:
        r = subprocess.run(["git", "-C", cwd, "status", "--porcelain", "-b"],
                           capture_output=True, text=True, timeout=10)
        if r.returncode != 0:
            return ""
        out = r.stdout.strip().splitlines()
        branch = out[0] if out else ""
        dirty = len(out) - 1
        return f"Git: {branch}, {dirty} changed file(s)."
    except Exception:
        return ""


def _load_agents_md(cwd: str) -> str:
    for candidate in (Path(cwd) / "AGENTS.md", Path(cwd) / ".muse" / "AGENTS.md",
                      Path.home() / ".config" / "muse-cli" / "AGENTS.md"):
        try:
            if candidate.exists():
                return candidate.read_text(encoding="utf-8", errors="replace")[:8000]
        except OSError:
            continue
    return ""


class PermissionDenied(Exception):
    pass


class Agent:
    """One conversation. `ui` supplies rendering + approval prompts."""

    def __init__(self, cfg: Config, ui, cwd: str | None = None,
                 yes: bool = False, interactive: bool = True):
        self.cfg = cfg
        self.ui = ui
        self.cwd = cwd or os.getcwd()
        self.yes = yes
        self.interactive = interactive
        self.mode = cfg.mode
        self.provider = cfg.active_provider()
        self.client = ChatClient(self.provider.base_url, self.provider.key())
        self.native_tools = self.provider.native_tools
        self.messages: list = []
        self.session_id = time.strftime("%Y%m%d-%H%M%S") + "-" + uuid.uuid4().hex[:6]
        self.todos: list = []
        self.tool_log: list = []      # (name, result-head) per executed call, for reporting
        self._always_allow: set = set(cfg.auto_approve)
        self._recent_calls: list = []
        self.total_usage = {"prompt_tokens": 0, "completion_tokens": 0}
        self._reset_system()

    def _reset_system(self):
        system = build_system_prompt(self.cfg, self.cwd, self.mode, self.native_tools)
        if self.messages and self.messages[0].get("role") == "system":
            self.messages[0]["content"] = system
        else:
            self.messages.insert(0, {"role": "system", "content": system})

    def set_mode(self, mode: str):
        self.mode = mode
        self._reset_system()

    def set_model(self, model: str):
        self.cfg.model = model
        self._reset_system()

    def set_provider(self, name: str):
        self.cfg.provider = name
        self.provider = self.cfg.active_provider()
        self.client = ChatClient(self.provider.base_url, self.provider.key())
        self.native_tools = self.provider.native_tools
        self._reset_system()

    # ---------- main entry ----------
    def run_turn(self, user_text: str) -> str:
        if self.provider.kind == "bridge":
            return self._run_bridge_turn(user_text)
        self.messages.append({"role": "user", "content": user_text})
        final_text = ""
        for _ in range(self.cfg.max_turns):
            turn = self._call_model()
            self._accumulate_usage(turn.usage)
            calls = turn.tool_calls
            content = turn.content
            if not calls and not self.native_tools:
                content, calls = parse_text_tool_calls(content)
            if content.strip():
                self.ui.assistant_text(content, streamed=self._streamed)
            self._streamed = False
            if not calls:
                self.messages.append({"role": "assistant", "content": content})
                final_text = content
                break
            # record assistant message with tool calls
            assistant_msg = dict(turn.raw_message) if turn.raw_message else {
                "role": "assistant", "content": content or None}
            assistant_msg["role"] = "assistant"
            if "tool_calls" not in assistant_msg:
                assistant_msg["tool_calls"] = [
                    {"id": c.id, "type": "function",
                     "function": {"name": c.name, "arguments": c.arguments}}
                    for c in calls]
            self.messages.append(assistant_msg)
            for call in calls:
                result = self._execute(call)
                self.messages.append({"role": "tool", "tool_call_id": call.id,
                                      "content": result})
            self._trim_context()
        else:
            final_text = "(stopped: max turns reached — ask me to continue)"
            self.ui.assistant_text(final_text, streamed=False)
        self.save_session()
        return final_text

    _streamed = False

    def _run_bridge_turn(self, user_text: str) -> str:
        """Delegate the turn to RopeaH via the SG2 task bridge.

        mode=orchestrated: RopeaH plans/reviews; work that must happen on
        this machine is delegated back as [[LOCAL_TASK]] and executed by a
        local model loop (bridge_local_provider, e.g. free 9Router models),
        then results return to RopeaH for verification. Up to 5 rounds.
        """
        self.messages.append({"role": "user", "content": user_text})
        prompt = user_text
        result = ""
        rounds = 5 if self.mode == "orchestrated" else 1
        for round_no in range(1, rounds + 1):
            status, result, local_task = self._bridge_round(prompt)
            if status == "detached":
                return ""
            if status != "local_task" or local_task is None:
                break
            self.ui.note(f"RopeaH delegated local work (round {round_no}) — "
                         f"running local agent ({self.cfg.bridge_local_provider})")
            local_report = self._run_local_task(local_task)
            prompt = ("Local execution finished. Report:\n\n" + local_report +
                      "\n\nVerify this against the original request. If more local work "
                      "is needed, emit another [[LOCAL_TASK]]. If something only you can "
                      "do remains, do it. Otherwise finish with [[RESULT]] + [[DONE]] ok.")
        if result:
            self.ui.assistant_text(result, streamed=False)
            self.messages.append({"role": "assistant", "content": result})
        self.save_session()
        return result

    def _bridge_round(self, prompt: str):
        """One bridge round-trip. Returns (status, result_text, local_task|None)."""
        from .bridge import BridgeClient
        client = BridgeClient(self.provider.ssh_cmd, self.provider.remote_dir)
        history = [{"role": m["role"], "content": m.get("content") or ""}
                   for m in self.messages if m.get("role") in ("user", "assistant")]
        task = {
            "session": self.session_id,
            "prompt": prompt,
            "history": history[:-1] if prompt == (history[-1]["content"] if history else "") else history,
            "mode": self.mode,
            "cwd_hint": self.cwd,
            "submitted_at": time.strftime("%Y-%m-%dT%H:%M:%S%z"),
            "source": "muse-cli bridge",
        }
        try:
            client.ensure_dirs()
            task_id = client.submit(task)
        except Exception as exc:
            self.ui.error(f"bridge unreachable: {exc}")
            return "error", "", None
        self.ui.note(f"task {task_id} sent to RopeaH — waiting for pickup "
                     f"(Ctrl+C detaches; reattach with: muse attach {task_id})")
        result_lines: list = []
        in_result = [False]
        needs_input = [""]
        local_task = [None]

        def on_line(line: str):
            if line.startswith("[[PROGRESS]]"):
                self.ui.note(line[len("[[PROGRESS]]"):].strip())
            elif line.startswith("[[RESULT]]"):
                in_result[0] = True
            elif line.startswith("[[LOCAL_TASK]]"):
                raw = line[len("[[LOCAL_TASK]]"):].strip()
                try:
                    local_task[0] = json.loads(raw)
                except Exception:
                    local_task[0] = {"instruction": raw}
            elif line.startswith("[[NEEDS_INPUT]]"):
                needs_input[0] = line[len("[[NEEDS_INPUT]]"):].strip()
            elif line.startswith("[[DONE]]"):
                pass
            elif in_result[0]:
                result_lines.append(line)

        try:
            status = client.stream(task_id, on_line)
        except KeyboardInterrupt:
            self.ui.note(f"detached — task {task_id} keeps running. "
                         f"Reattach: muse attach {task_id}")
            self.save_session()
            return "detached", "", None
        result = "\n".join(result_lines).strip()
        if needs_input[0]:
            result = (result + "\n\n" if result else "") + f"**RopeaH needs your input:** {needs_input[0]}"
        elif status == "timeout":
            result = result or (f"(no result yet — task {task_id} may still be running; "
                                f"reattach with: muse attach {task_id})")
        elif status == "error" and not result:
            result = f"(task {task_id} ended with an error — see outbox log on SG2)"
        return status, result, local_task[0]

    def _run_local_task(self, local_task: dict) -> str:
        """Execute a RopeaH-delegated subtask with the local model loop."""
        instruction = local_task.get("instruction", "")
        context = local_task.get("context", "")
        if context:
            instruction = f"Context from RopeaH:\n{context}\n\nTask:\n{instruction}"
        local_cfg = copy.deepcopy(self.cfg)
        local_cfg.provider = self.cfg.bridge_local_provider
        if self.cfg.bridge_local_model:
            local_cfg.model = self.cfg.bridge_local_model
        local_cfg.mode = "build"
        local = Agent(local_cfg, self.ui, cwd=self.cwd, yes=self.yes,
                      interactive=self.interactive)
        final = local.run_turn(instruction)
        lines = [f"Local agent final answer:\n{final or '(no final text)'}"]
        if local.tool_log:
            lines.append("\nTool calls executed locally:")
            for name, summary in local.tool_log:
                lines.append(f"- {name}: {summary}")
        diff = self._git_diff_stat()
        if diff:
            lines.append(f"\ngit diff --stat:\n{diff}")
        return "\n".join(lines)

    def _git_diff_stat(self) -> str:
        try:
            r = subprocess.run(["git", "-C", self.cwd, "diff", "--stat"],
                               capture_output=True, text=True, timeout=10)
            out = (r.stdout or "").strip()
            r2 = subprocess.run(["git", "-C", self.cwd, "status", "--porcelain"],
                                capture_output=True, text=True, timeout=10)
            status = (r2.stdout or "").strip()
            parts = [p for p in (out, ("untracked/modified:\n" + status) if status else "") if p]
            return "\n".join(parts)[:3000]
        except Exception:
            return ""

    def _call_model(self):
        model = self.cfg.active_model()
        if not model:
            raise SystemExit("no model set: run `muse models` then `muse config set model <id>`, "
                             "or pass --model")
        if not self.provider.key():
            env_hint = self.provider.api_key_env or "the config file"
            raise SystemExit(
                f"no API key for provider '{self.provider.name}'. "
                f"Run `muse auth` or set {env_hint}.")
        tools = toolmod.TOOL_SCHEMAS if self.native_tools else None
        on_token = None
        if self.cfg.stream and self.interactive:
            self._streamed = True
            on_token = self.ui.stream_token
        try:
            return self.client.chat(model, self.messages, tools=tools,
                                    stream=bool(on_token), on_token=on_token)
        except APIError as exc:
            # model/endpoint without native tool support -> text protocol retry
            if self.native_tools and exc.status in (400, 404, 422) and \
                    ("tool" in exc.message.lower() or "function" in exc.message.lower()):
                self.ui.note("this model/endpoint rejected native tool calls; "
                             "switching to text tool protocol")
                self.native_tools = False
                self._reset_system()
                return self.client.chat(model, self.messages, tools=None,
                                        stream=bool(on_token), on_token=on_token)
            raise

    def _accumulate_usage(self, usage: dict):
        for k in ("prompt_tokens", "completion_tokens"):
            if usage.get(k):
                self.total_usage[k] += int(usage[k])

    # ---------- tool execution + permissions ----------
    def _execute(self, call) -> str:
        args = call.args()
        self.ui.tool_call(call.name, args)
        try:
            self._check_permission(call.name, args)
        except PermissionDenied as exc:
            self.ui.tool_result(call.name, f"denied: {exc}", denied=True)
            return f"permission denied: {exc}. Do not retry this action; " \
                   "explain what you wanted to do and ask the user how to proceed."
        signature = (call.name, json.dumps(args, sort_keys=True))
        self._recent_calls.append(signature)
        if self._recent_calls.count(signature) >= 3:
            self._recent_calls = []
            return ("error: loop guard — the same tool call was made 3 times with "
                    "identical arguments. Change approach or ask the user.")
        ctx = toolmod.ToolContext(cwd=self.cwd, services=self.cfg.services,
                                  ask_fn=self.ui.ask if self.interactive else None,
                                  todo_fn=self._set_todos)
        result = toolmod.run_tool(call.name, args, ctx)
        head = " ".join(str(result).split())[:200]
        self.tool_log.append((call.name, head))
        self.ui.tool_result(call.name, result)
        return result

    def _set_todos(self, items):
        self.todos = items
        self.ui.todos(items)

    def _check_permission(self, name: str, args: dict):
        category = toolmod.tool_category(name, args)
        if self.mode == "plan":
            if category == "read":
                return
            if name == "bash" and toolmod.is_readonly_command(args.get("command", "")):
                return
            raise PermissionDenied(f"plan mode is read-only; '{name}' is not allowed. "
                                   "Present the plan instead.")
        if category == "read" or name in self._always_allow:
            return
        if category == "write":
            path = Path(os.path.expanduser(args.get("path", "")))
            if not path.is_absolute():
                path = Path(self.cwd) / path
            try:
                path.resolve().relative_to(Path(self.cwd).resolve())
                return  # inside cwd: allowed
            except ValueError:
                return self._approve(name, f"write outside working directory: {path}")
        if category == "exec":
            reason = toolmod.risky_reason(args.get("command", ""))
            if reason:
                return self._approve(name, f"risky command ({reason}): {args.get('command', '')[:200]}")
            return
        if category == "net":
            return self._approve(name, f"{args.get('method', '')} {args.get('url', '')} "
                                       f"{('(service ' + args['service'] + ')') if args.get('service') else ''}")

    def _approve(self, name: str, what: str):
        if self.yes:
            return
        if not self.interactive:
            raise PermissionDenied(f"non-interactive mode: {what} needs approval (use --yes to allow)")
        choice = self.ui.approve(name, what)  # 'y' | 'a' | 'n'
        if choice == "a":
            self._always_allow.add(name)
            return
        if choice == "y":
            return
        raise PermissionDenied(f"user declined: {what}")

    # ---------- context + sessions ----------
    def _trim_context(self):
        total = sum(len(str(m.get("content") or "")) for m in self.messages)
        if total < 240000:
            return
        for m in self.messages[1:-12]:
            if m.get("role") == "tool" and len(m.get("content") or "") > 600:
                m["content"] = m["content"][:600] + "\n... [older tool output trimmed]"

    def save_session(self):
        try:
            d = data_dir() / "sessions"
            d.mkdir(parents=True, exist_ok=True)
            payload = {
                "id": self.session_id,
                "cwd": self.cwd,
                "provider": self.cfg.provider,
                "model": self.cfg.active_model(),
                "mode": self.mode,
                "updated": time.strftime("%Y-%m-%dT%H:%M:%S"),
                "messages": self.messages,
                "todos": self.todos,
                "usage": self.total_usage,
            }
            (d / f"{self.session_id}.json").write_text(
                json.dumps(payload, ensure_ascii=False), encoding="utf-8")
        except OSError:
            pass

    @classmethod
    def list_sessions(cls) -> list:
        d = data_dir() / "sessions"
        if not d.exists():
            return []
        out = []
        for f in sorted(d.glob("*.json"), reverse=True):
            try:
                data = json.loads(f.read_text(encoding="utf-8"))
                first_user = next((m.get("content", "") for m in data.get("messages", [])
                                   if m.get("role") == "user"), "")
                out.append({"id": data.get("id", f.stem), "updated": data.get("updated", ""),
                            "cwd": data.get("cwd", ""), "title": str(first_user)[:80]})
            except Exception:
                continue
        return out

    def load_session(self, session_id: str) -> bool:
        f = data_dir() / "sessions" / f"{session_id}.json"
        if not f.exists():
            # allow prefix match
            matches = list((data_dir() / "sessions").glob(f"{session_id}*.json"))
            if not matches:
                return False
            f = matches[0]
        data = json.loads(f.read_text(encoding="utf-8"))
        self.session_id = data.get("id", f.stem)
        self.messages = data.get("messages", [])
        self.todos = data.get("todos", [])
        self.total_usage = data.get("usage", self.total_usage)
        self._reset_system()
        return True
