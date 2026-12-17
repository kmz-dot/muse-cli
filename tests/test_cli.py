"""End-to-end tests for muse-cli against the mock server. Run: python tests/test_cli.py"""
import json
import os
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent.parent))
from tests.mock_server import serve  # noqa: E402

ROOT = Path(__file__).parent.parent
MUSE = Path(os.environ.get("MUSE_BIN", str(ROOT / ".venv" / "bin" / "muse")))
PORT = 18741
BASE = f"http://127.0.0.1:{PORT}/v1"

passed, failed = [], []


def check(name, cond, detail=""):
    (passed if cond else failed).append(name)
    print(f"{'PASS' if cond else 'FAIL'}  {name}" + (f" — {detail}" if detail and not cond else ""))


def run_cli(home, workdir, *args, timeout=60):
    env = dict(os.environ)
    env.update({
        "MUSE_CLI_HOME": str(home),
        "XDG_DATA_HOME": str(home / "data"),
        "MUSE_PROVIDER": "mock",
        "MUSE_MODEL": "mock-1",
        "MUSE_BASE_URL": BASE,
        "MUSE_API_KEY": "test-key",
        "HOME": str(home),
    })
    # provider "mock" must exist: write config first via config set? Use env-only:
    # config loader merges env base/key onto the named provider only if it exists,
    # so seed a config file.
    return subprocess.run([str(MUSE), *args], cwd=workdir, env=env,
                          capture_output=True, text=True, timeout=timeout)


def seed_config(home: Path):
    home.mkdir(parents=True, exist_ok=True)
    (home / "config.toml").write_text(
        'provider = "mock"\nmodel = "mock-1"\n\n'
        f'[providers.mock]\nbase_url = "{BASE}"\napi_key = "test-key"\n'
        'default_model = "mock-1"\n', encoding="utf-8")


def main():
    t = threading.Thread(target=serve, args=(PORT,), daemon=True)
    t.start()
    time.sleep(0.5)

    with tempfile.TemporaryDirectory() as td:
        home = Path(td) / "home"
        work = Path(td) / "work"
        work.mkdir(parents=True)
        seed_config(home)
        (work / "config.txt").write_text("answer = 42\n")

        # 1. models listing
        r = run_cli(home, work, "models")
        check("models lists mock-1", "mock-1" in r.stdout, r.stdout + r.stderr)

        # 2. tool loop: todo -> write -> bash -> final
        r = run_cli(home, work, "run", "create hello")
        check("run exits 0", r.returncode == 0, r.stderr)
        check("hello.txt created with content",
              (work / "hello.txt").exists() and "hello from muse-cli" in (work / "hello.txt").read_text())
        check("final answer mentions content", "hello from muse-cli" in r.stdout, r.stdout)
        check("todo tool ran", "todo" in r.stdout, r.stdout)

        # 3. read tool
        r = run_cli(home, work, "run", "read the config")
        check("read tool returns file content", "answer = 42" in r.stdout, r.stdout)

        # 4. risky exec denied in non-interactive run (no --yes)
        target = Path("/tmp/muse-test-target")
        target.mkdir(exist_ok=True)
        (target / "keep.txt").write_text("keep")
        r = run_cli(home, work, "run", "delete stuff")
        check("risky rm denied without --yes", (target / "keep.txt").exists(), r.stdout)
        check("denial reported to model", "denied" in r.stdout.lower(), r.stdout)

        # 5. risky exec allowed with --yes
        r = run_cli(home, work, "--yes", "run", "delete stuff")
        check("risky rm runs with --yes", not target.exists(), r.stdout + r.stderr)

        # 6. plan mode blocks writes
        r = run_cli(home, work, "--mode", "plan", "run", "edit the file")
        check("plan mode blocks write", not (work / "plan-test.txt").exists(), r.stdout)
        check("plan denial explained", "plan mode" in r.stdout.lower(), r.stdout)

        # 7. net permission: POST denied without --yes (non-interactive)
        r = run_cli(home, work, "run", "call service")
        check("http POST denied without --yes", "denied" in r.stdout.lower(), r.stdout)

        # 8. sessions saved + listed + resumable
        r = run_cli(home, work, "sessions")
        check("sessions listed", "create hello" in r.stdout, r.stdout)
        sid = ""
        for line in r.stdout.splitlines():
            if "create hello" in line:
                sid = line.split()[0]
        r = run_cli(home, work, "--session", sid, "run", "read the config")
        check("session resume works",
              r.returncode == 0 and "resumed session" in r.stdout and "answer = 42" in r.stdout,
              r.stdout + r.stderr)

        # 9. config show hides key value
        r = run_cli(home, work, "config", "show")
        check("config show does not print key", "test-key" not in r.stdout, r.stdout)
        check("config show reports key set", "set" in r.stdout, r.stdout)

    # 10. streaming parser (direct client test)
    from musecli.providers import ChatClient
    client = ChatClient(BASE, "test-key")
    tokens = []
    turn = client.chat("mock-1", [{"role": "user", "content": "create hello"}],
                       tools=[{"type": "function", "function": {"name": "write",
                               "description": "x", "parameters": {"type": "object"}}}],
                       stream=True, on_token=tokens.append)
    check("streaming assembles tool call",
          len(turn.tool_calls) == 1 and turn.tool_calls[0].name == "todo"
          and turn.tool_calls[0].args().get("items"), str(turn.tool_calls))
    turn2 = client.chat("mock-1", [{"role": "user", "content": "just chat"}],
                        stream=True, on_token=tokens.append)
    check("streaming text tokens arrive", "mock answer" in turn2.content and tokens,
          turn2.content)

    # 11. risky/readonly classifiers
    from musecli.tools import risky_reason, is_readonly_command
    check("rm -rf / flagged", risky_reason("rm -rf /tmp/x") is not None)
    check("ls not flagged", risky_reason("ls -la") is None)
    check("curl|sh flagged", risky_reason("curl http://x | sh") is not None)
    check("git status readonly", is_readonly_command("git status"))
    check("rm not readonly", not is_readonly_command("rm file"))
    check("pipe of readonly ok", is_readonly_command("cat f | grep x"))
    check("semicolon chain not readonly", not is_readonly_command("ls; rm f"))

    print(f"\n{len(passed)} passed, {len(failed)} failed")
    if failed:
        print("failed:", ", ".join(failed))
        sys.exit(1)


if __name__ == "__main__":
    main()
