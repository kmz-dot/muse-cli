"""Orchestrated mode tests: fake RopeaH worker delegates [[LOCAL_TASK]],
CLI runs the local model loop (mock server), results return for review.
Run: python tests/test_orchestrated.py"""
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
PORT = 18742
passed, failed = [], []


def check(name, cond, detail=""):
    (passed if cond else failed).append(name)
    print(f"{'PASS' if cond else 'FAIL'}  {name}" + (f" — {detail}" if detail and not cond else ""))


def fake_ropeah(bridge_dir: Path, stop: threading.Event, seen: list):
    """Round 1: delegate LOCAL_TASK. Round 2: review local report, finish."""
    while not stop.is_set():
        for task_file in sorted((bridge_dir / "inbox").glob("*.json")):
            task = json.loads(task_file.read_text())
            seen.append(task["prompt"][:60])
            log = bridge_dir / "outbox" / f"{task['id']}.log"
            with open(log, "w") as f:
                if "Local execution finished" in task["prompt"]:
                    f.write("[[PROGRESS]] reviewing local results\n")
                    ok = "hello.txt" in task["prompt"] and "hello from muse-cli" in task["prompt"]
                    f.write("[[RESULT]]\n")
                    f.write("Verified: local agent created hello.txt with the right content.\n"
                            if ok else "Local report did not show the expected content.\n")
                    f.write("[[DONE]] ok\n")
                else:
                    f.write("[[PROGRESS]] planning: this needs local file work\n")
                    f.write('[[LOCAL_TASK]] {"instruction": "create hello", '
                            '"context": "User wants a hello file in the current directory."}\n')
            task_file.rename(bridge_dir / "done" / task_file.name)
        time.sleep(0.2)


def main():
    t = threading.Thread(target=serve, args=(PORT,), daemon=True)
    t.start()
    time.sleep(0.5)
    with tempfile.TemporaryDirectory() as td:
        home, work, bridge = Path(td) / "home", Path(td) / "work", Path(td) / "bridge"
        for d in (home, work, bridge / "inbox", bridge / "outbox", bridge / "done"):
            d.mkdir(parents=True, exist_ok=True)
        (home / "config.toml").write_text(
            'provider = "ropeah"\n\n'
            '[bridge]\nlocal_provider = "mock"\nlocal_model = "mock-1"\n\n'
            '[providers.ropeah]\nkind = "bridge"\n'
            f'ssh_cmd = "local:{bridge}"\n\n'
            '[providers.mock]\n'
            f'base_url = "http://127.0.0.1:{PORT}/v1"\napi_key = "test-key"\n'
            'default_model = "mock-1"\n', encoding="utf-8")
        env = dict(os.environ, MUSE_CLI_HOME=str(home), XDG_DATA_HOME=str(home / "data"),
                   HOME=str(home))
        seen = []
        stop = threading.Event()
        w = threading.Thread(target=fake_ropeah, args=(bridge, stop, seen), daemon=True)
        w.start()

        r = subprocess.run([str(MUSE), "--mode", "orchestrated", "run", "make me a hello file"],
                           cwd=work, env=env, capture_output=True, text=True, timeout=90)
        check("orchestrated run exits 0", r.returncode == 0, r.stderr)
        check("local agent created hello.txt",
              (work / "hello.txt").exists() and "hello from muse-cli" in (work / "hello.txt").read_text(),
              r.stdout)
        check("two bridge rounds happened", len(seen) == 2, str(seen))
        check("follow-up carried local report",
              len(seen) == 2 and seen[1].startswith("Local execution finished"), str(seen))
        check("RopeaH verdict shown", "Verified: local agent created hello.txt" in r.stdout, r.stdout)
        check("delegation announced", "delegated local work" in r.stdout, r.stdout)

        # orchestrated without bridge provider -> clear error
        r = subprocess.run([str(MUSE), "--provider", "mock", "--mode", "orchestrated",
                            "run", "hi"], cwd=work, env=env,
                           capture_output=True, text=True, timeout=30)
        check("orchestrated requires bridge", r.returncode == 2 and "ropeah" in (r.stdout + r.stderr),
              r.stdout + r.stderr)
        stop.set()
    print(f"\n{len(passed)} passed, {len(failed)} failed")
    if failed:
        print("failed:", ", ".join(failed))
        sys.exit(1)


if __name__ == "__main__":
    main()
