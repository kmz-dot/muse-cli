"""Bridge provider tests with a local-dir transport + fake worker. Run: python tests/test_bridge.py"""
import json
import os
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

ROOT = Path(__file__).parent.parent
MUSE = ROOT / ".venv" / "bin" / "muse"
passed, failed = [], []


def check(name, cond, detail=""):
    (passed if cond else failed).append(name)
    print(f"{'PASS' if cond else 'FAIL'}  {name}" + (f" — {detail}" if detail and not cond else ""))


def fake_worker(bridge_dir: Path, stop: threading.Event):
    """Mimics RopeaH's worker: picks inbox tasks, writes progress + result."""
    while not stop.is_set():
        inbox = bridge_dir / "inbox"
        for task_file in sorted(inbox.glob("*.json")):
            task = json.loads(task_file.read_text())
            log = bridge_dir / "outbox" / f"{task['id']}.log"
            with open(log, "w") as f:
                f.write("[[PROGRESS]] picked up task\n")
                f.flush()
                time.sleep(0.3)
                f.write("[[PROGRESS]] doing the work\n")
                f.flush()
                time.sleep(0.3)
                if "ask me" in task["prompt"]:
                    f.write("[[NEEDS_INPUT]] which color?\n")
                else:
                    f.write("[[RESULT]]\n")
                    f.write(f"bridge answer to: {task['prompt']}\n")
                    f.write(f"history turns seen: {len(task.get('history') or [])}\n")
                    f.write("[[DONE]] ok\n")
            task_file.rename(bridge_dir / "done" / task_file.name)
        time.sleep(0.2)


def main():
    with tempfile.TemporaryDirectory() as td:
        home = Path(td) / "home"
        work = Path(td) / "work"
        bridge = Path(td) / "bridge"
        for d in (home, work, bridge / "inbox", bridge / "outbox", bridge / "done"):
            d.mkdir(parents=True, exist_ok=True)
        (home / "config.toml").write_text(
            'provider = "ropeah"\n\n[providers.ropeah]\nkind = "bridge"\n'
            f'ssh_cmd = "local:{bridge}"\n', encoding="utf-8")
        env = dict(os.environ, MUSE_CLI_HOME=str(home), XDG_DATA_HOME=str(home / "data"),
                   HOME=str(home))

        stop = threading.Event()
        t = threading.Thread(target=fake_worker, args=(bridge, stop), daemon=True)
        t.start()

        def run(*args):
            return subprocess.run([str(MUSE), *args], cwd=work, env=env,
                                  capture_output=True, text=True, timeout=60)

        r = run("run", "hello bridge")
        check("bridge run exits 0", r.returncode == 0, r.stderr)
        check("bridge result streamed back", "bridge answer to: hello bridge" in r.stdout, r.stdout)
        check("progress shown", "picked up task" in r.stdout, r.stdout)
        check("task moved to done", len(list((bridge / "done").glob("*.json"))) == 1)

        # second turn in same session via --continue: history should carry
        r = run("--continue", "run", "second question")
        check("session history sent", "history turns seen: 2" in r.stdout, r.stdout)

        # needs-input path
        r = run("run", "ask me something")
        check("needs_input surfaced", "needs your input" in r.stdout.lower()
              and "which color" in r.stdout, r.stdout)

        # attach to a finished task (pick one whose log has a result;
        # glob order is arbitrary and the needs-input task has none)
        done_ids = [p.stem for p in (bridge / "done").glob("*.json")
                    if "bridge answer" in (bridge / "outbox" / f"{p.stem}.log").read_text()]
        r = run("attach", done_ids[0])
        check("attach replays result", "bridge answer" in r.stdout, r.stdout)

        # models + config for bridge
        r = run("models")
        check("bridge models lists RopeaH", "RopeaH" in r.stdout, r.stdout)
        r = run("config", "show")
        check("bridge config shows ssh/dir", "bridge" in r.stdout, r.stdout)

        stop.set()
    print(f"\n{len(passed)} passed, {len(failed)} failed")
    if failed:
        print("failed:", ", ".join(failed))
        sys.exit(1)


if __name__ == "__main__":
    main()
