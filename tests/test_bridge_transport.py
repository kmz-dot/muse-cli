"""Transport-selection tests for the bridge provider. Run: python tests/test_bridge_transport.py

Covers the SG2-installed case: CLI on the queue machine itself must use
the local transport, not SSH to a "sg2" alias that does not exist there.
"""
import importlib
import os
import sys
import tempfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent.parent))

passed, failed = [], []


def check(name, cond, detail=""):
    (passed if cond else failed).append(name)
    print(f"{'PASS' if cond else 'FAIL'}  {name}" + (f" — {detail}" if detail and not cond else ""))


def fresh_bridge(home: Path):
    os.environ["HOME"] = str(home)
    import musecli.bridge as bridge
    return importlib.reload(bridge)


def main():
    with tempfile.TemporaryDirectory() as td:
        home = Path(td) / "home"
        home.mkdir()

        # 1. Bare machine: no wrapper, no local queue -> ssh sg2 fallback
        b = fresh_bridge(home)
        c = b.BridgeClient()
        check("bare machine falls back to ssh sg2", c.local_dir is None and "sg2" in c.ssh_cmd, c.ssh_cmd)

        # 2. SG2-installed: local queue exists, no wrapper -> local transport
        (home / "muse-bridge" / "inbox").mkdir(parents=True)
        b = fresh_bridge(home)
        c = b.BridgeClient()
        check("queue machine auto-detects local transport",
              c.local_dir == home / "muse-bridge", f"{c.ssh_cmd} / {c.local_dir}")

        # 3. Local transport actually round-trips a task file
        c.ensure_dirs()
        tid = c.submit({"prompt": "transport test"})
        check("local submit lands in inbox", (home / "muse-bridge" / "inbox" / f"{tid}.json").exists())

        # 4. VM case: ssh-sg2 wrapper present -> SSH wins even if a local dir exists
        wrapper = home / "workspace" / "bin" / "ssh-sg2"
        wrapper.parent.mkdir(parents=True)
        wrapper.write_text("#!/bin/sh\n", encoding="utf-8")
        b = fresh_bridge(home)
        c = b.BridgeClient()
        check("wrapper present keeps SSH transport",
              c.local_dir is None and c.ssh_cmd == str(wrapper), c.ssh_cmd)

        # 5. Explicit ssh_cmd always respected
        b = fresh_bridge(home)
        c = b.BridgeClient(ssh_cmd="local:/tmp/somewhere")
        check("explicit local: respected", c.local_dir == Path("/tmp/somewhere"), str(c.local_dir))
        c = b.BridgeClient(ssh_cmd="ssh myhost")
        check("explicit ssh respected", c.local_dir is None and c.ssh_cmd == "ssh myhost", c.ssh_cmd)

    print(f"\n{len(passed)} passed, {len(failed)} failed")
    if failed:
        print("failed:", ", ".join(failed))
        sys.exit(1)


if __name__ == "__main__":
    main()
