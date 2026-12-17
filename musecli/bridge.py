"""Bridge provider: use RopeaH (the Muse agent) itself as the agent.

The CLI writes a task JSON into ~/muse-bridge/inbox/ on SG2 over SSH.
A hook on RopeaH's side wakes a worker agent, which executes the task
with full memory/tools/connectors and streams progress + result into
~/muse-bridge/outbox/<task-id>.log. The CLI tails that log live.

Log protocol (one marker per line):
  [[PROGRESS]] <text>     progress note (rendered dim)
  [[RESULT]]              everything after this line is the final answer
  [[NEEDS_INPUT]] <q>     agent needs a user decision (task ends)
  [[DONE]] ok|error       terminal marker

Transport: ssh (auto-detects ~/workspace/bin/ssh-sg2, else plain ssh to
SG2), local (auto-detected when the CLI runs on the queue machine itself,
e.g. installed on SG2: no ssh-sg2 wrapper and ~/muse-bridge exists), or
an explicit "local:<dir>" (tests / same-machine queues).
"""
from __future__ import annotations

import json
import os
import shlex
import subprocess
import time
import uuid
from pathlib import Path


def default_ssh_cmd() -> str:
    wrapper = Path.home() / "workspace" / "bin" / "ssh-sg2"
    if wrapper.exists():
        return str(wrapper)
    # Fallback: an SSH host alias named "sg2" in ~/.ssh/config.
    # Override anytime with ssh_cmd in [providers.ropeah] config.
    return "ssh -o ConnectTimeout=20 sg2"


def same_machine_queue(remote_dir: str) -> Path | None:
    """Return the local queue dir when this machine IS the queue host.

    True when there is no ssh-sg2 wrapper (that wrapper means "queue is
    on another box") and the bridge dir with an inbox/ exists locally —
    the SG2-installed case, where SSHing to "sg2" would loop or fail.
    """
    if (Path.home() / "workspace" / "bin" / "ssh-sg2").exists():
        return None
    local = Path(remote_dir).expanduser()
    if (local / "inbox").is_dir():
        return local
    return None


class BridgeClient:
    def __init__(self, ssh_cmd: str = "", remote_dir: str = "~/muse-bridge"):
        self.remote_dir = remote_dir
        self.local_dir = None
        if ssh_cmd:
            self.ssh_cmd = ssh_cmd
        else:
            local = same_machine_queue(remote_dir)
            if local is not None:
                self.local_dir = local
                self.ssh_cmd = f"local:{local}"
            else:
                self.ssh_cmd = default_ssh_cmd()
        if self.ssh_cmd.startswith("local:") and self.local_dir is None:
            self.local_dir = Path(self.ssh_cmd[len("local:"):]).expanduser()

    # ---------- transport primitives ----------
    def _run(self, remote_cmd: str, stdin: str | None = None, timeout: float = 60.0):
        if self.local_dir is not None:
            cmd = ["bash", "-c", remote_cmd.replace(self.remote_dir, str(self.local_dir))]
        else:
            cmd = shlex.split(self.ssh_cmd) + [remote_cmd]
        return subprocess.run(cmd, input=stdin, capture_output=True, text=True,
                              timeout=timeout)

    def ensure_dirs(self):
        r = self._run(f"mkdir -p {self.remote_dir}/inbox {self.remote_dir}/outbox "
                      f"{self.remote_dir}/done && echo ok")
        if r.returncode != 0:
            raise RuntimeError(f"bridge setup failed: {r.stderr.strip()[:300]}")

    def submit(self, task: dict) -> str:
        task_id = task.get("id") or (time.strftime("%Y%m%d-%H%M%S") + "-" + uuid.uuid4().hex[:8])
        task["id"] = task_id
        payload = json.dumps(task, ensure_ascii=False)
        tmp = f"{self.remote_dir}/inbox/.{task_id}.tmp"
        final = f"{self.remote_dir}/inbox/{task_id}.json"
        r = self._run(f"cat > {tmp} && mv {tmp} {final} && echo queued", stdin=payload)
        if r.returncode != 0:
            raise RuntimeError(f"could not queue task: {r.stderr.strip()[:300]}")
        return task_id

    def stream(self, task_id: str, on_line, timeout: float = 3600.0) -> str:
        """Tail the task log until [[DONE]]. Returns 'ok' | 'error' | 'needs_input' | 'timeout'."""
        log = f"{self.remote_dir}/outbox/{task_id}.log"
        # wait for the log file to appear (worker may take a few seconds)
        deadline = time.time() + min(timeout, 120)
        while time.time() < deadline:
            r = self._run(f"test -f {log} && echo yes || echo no")
            if "yes" in r.stdout:
                break
            time.sleep(2)
        else:
            return "timeout"
        if self.local_dir is not None:
            cmd = ["bash", "-c", f"tail -n +1 -f {log.replace(self.remote_dir, str(self.local_dir))}"]
        else:
            cmd = shlex.split(self.ssh_cmd) + [f"tail -n +1 -f {log}"]
        proc = subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                                text=True, bufsize=1)
        status = "timeout"
        start = time.time()
        try:
            while True:
                if time.time() - start > timeout:
                    break
                line = proc.stdout.readline()
                if not line:
                    if proc.poll() is not None:
                        break
                    time.sleep(0.2)
                    continue
                line = line.rstrip("\n")
                on_line(line)
                if line.startswith("[[DONE]]"):
                    status = "ok" if "ok" in line else "error"
                    break
                if line.startswith("[[LOCAL_TASK]]"):
                    status = "local_task"
                    break
                if line.startswith("[[NEEDS_INPUT]]"):
                    status = "needs_input"
                    break
        finally:
            try:
                proc.terminate()
            except Exception:
                pass
        return status

    def list_tasks(self) -> list:
        r = self._run(f"ls {self.remote_dir}/inbox/*.json 2>/dev/null; "
                      f"ls {self.remote_dir}/done/*.json 2>/dev/null")
        ids = []
        for line in r.stdout.splitlines():
            name = os.path.basename(line.strip())
            if name.endswith(".json"):
                ids.append(name[:-5])
        return ids
