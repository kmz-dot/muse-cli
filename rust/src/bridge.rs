//! RopeaH bridge: task queue on SG2 (~/muse-bridge) via SSH, or a local
//! queue directory when this machine is the queue host (SG2 itself).
//!
//! Log protocol (outbox/<task_id>.log, appended by the RopeaH worker):
//!   [[PROGRESS]] <text>       progress line for the user
//!   [[RESULT]]                everything after, until [[DONE]], is the answer
//!   [[LOCAL_TASK]] {json}     orchestrated mode: run this locally, report back
//!   [[NEEDS_INPUT]] <q>       last line; RopeaH needs the user's answer
//!   [[DONE]] ok|error         final line
use crate::config::{home_dir, json_str, random_hex, session_stamp};
use serde_json::{json, Value as Json};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

#[derive(Debug, Clone, PartialEq)]
pub enum Transport {
    Ssh(String), // ssh command line (e.g. /home/hatch/workspace/bin/ssh-sg2)
    Local(PathBuf),
}

#[derive(Debug, Clone)]
pub struct BridgeTask {
    pub id: String,
    pub session: String,
    pub prompt: String,
    pub history: Vec<Json>,
    pub mode: String,
    pub cwd_hint: String,
    pub submitted_at: String,
    pub source: String,
}

impl BridgeTask {
    pub fn to_json(&self) -> Json {
        json!({
            "id": self.id,
            "session": self.session,
            "prompt": self.prompt,
            "history": self.history,
            "mode": self.mode,
            "cwd_hint": self.cwd_hint,
            "submitted_at": self.submitted_at,
            "source": self.source,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum BridgeEvent {
    Progress(String),
    Result(String),
    LocalTask { instruction: String, context: String },
    NeedsInput(String),
    Done(bool),
}

pub struct BridgeClient {
    pub transport: Transport,
    pub remote_dir: String, // e.g. ~/muse-bridge (remote) — local uses the path itself
}

pub fn new_task_id() -> String {
    format!("{}-{}", session_stamp(), &random_hex(4)[..8])
}

/// Decide transport: explicit ssh_cmd wins; `local:<dir>` forces local.
/// Auto: if ~/muse-bridge exists locally and no ssh-sg2 wrapper is present,
/// this machine is the queue host (SG2) → local. Else SSH.
pub fn default_transport(ssh_cmd: &str) -> Transport {
    let ssh_cmd = ssh_cmd.trim();
    if let Some(dir) = ssh_cmd.strip_prefix("local:") {
        return Transport::Local(PathBuf::from(dir));
    }
    if !ssh_cmd.is_empty() {
        return Transport::Ssh(ssh_cmd.to_string());
    }
    let wrapper = home_dir().join("workspace/bin/ssh-sg2");
    if wrapper.exists() {
        return Transport::Ssh(wrapper.to_string_lossy().to_string());
    }
    let queue = home_dir().join("muse-bridge");
    if queue.is_dir() {
        return Transport::Local(queue);
    }
    Transport::Ssh("ssh sg2".into())
}

pub fn describe_transport(t: &Transport) -> String {
    match t {
        Transport::Local(dir) => {
            format!("local queue at {} (this machine is the queue host)", dir.display())
        }
        Transport::Ssh(cmd) => format!("ssh via {}", cmd),
    }
}

impl BridgeClient {
    pub fn new(ssh_cmd: &str, remote_dir: &str) -> Self {
        BridgeClient {
            transport: default_transport(ssh_cmd),
            remote_dir: if remote_dir.is_empty() {
                "~/muse-bridge".into()
            } else {
                remote_dir.to_string()
            },
        }
    }

    fn ssh_run(&self, remote_cmd: &str, stdin_data: Option<&str>) -> Result<String, String> {
        let cmdline = match &self.transport {
            Transport::Ssh(c) => c.clone(),
            _ => return Err("not an ssh transport".into()),
        };
        let parts: Vec<&str> = cmdline.split_whitespace().collect();
        if parts.is_empty() {
            return Err("empty ssh command".into());
        }
        let mut child = Command::new(parts[0])
            .args(&parts[1..])
            .arg(remote_cmd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("ssh spawn failed: {}", e))?;
        if let Some(data) = stdin_data {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(data.as_bytes());
            }
        }
        let out = child
            .wait_with_output()
            .map_err(|e| format!("ssh failed: {}", e))?;
        if !out.status.success() {
            return Err(format!(
                "ssh command failed ({}): {}",
                out.status.code().unwrap_or(-1),
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        Ok(String::from_utf8_lossy(&out.stdout).to_string())
    }

    pub fn ensure_dirs(&self) -> Result<(), String> {
        match &self.transport {
            Transport::Local(dir) => {
                for sub in ["inbox", "outbox", "done"] {
                    std::fs::create_dir_all(dir.join(sub)).map_err(|e| e.to_string())?;
                }
                Ok(())
            }
            Transport::Ssh(_) => {
                let d = &self.remote_dir;
                self.ssh_run(
                    &format!("mkdir -p {0}/inbox {0}/outbox {0}/done", d),
                    None,
                )?;
                Ok(())
            }
        }
    }

    pub fn submit(&self, task: &BridgeTask) -> Result<String, String> {
        self.ensure_dirs()?;
        let payload = serde_json::to_string(&task.to_json()).unwrap_or_default();
        match &self.transport {
            Transport::Local(dir) => {
                let tmp = dir.join(format!("inbox/.{}.tmp", task.id));
                let dst = dir.join(format!("inbox/{}.json", task.id));
                std::fs::write(&tmp, &payload).map_err(|e| e.to_string())?;
                std::fs::rename(&tmp, &dst).map_err(|e| e.to_string())?;
                Ok(task.id.clone())
            }
            Transport::Ssh(_) => {
                let d = &self.remote_dir;
                let cmd = format!(
                    "cat > {0}/inbox/.{1}.tmp && mv {0}/inbox/.{1}.tmp {0}/inbox/{1}.json",
                    d, task.id
                );
                self.ssh_run(&cmd, Some(&payload))?;
                Ok(task.id.clone())
            }
        }
    }

    pub fn read_log(&self, task_id: &str) -> Result<String, String> {
        match &self.transport {
            Transport::Local(dir) => {
                let p = dir.join(format!("outbox/{}.log", task_id));
                match std::fs::read_to_string(&p) {
                    Ok(s) => Ok(s),
                    Err(_) => Ok(String::new()),
                }
            }
            Transport::Ssh(_) => {
                let d = &self.remote_dir;
                match self.ssh_run(&format!("cat {}/outbox/{}.log 2>/dev/null || true", d, task_id), None) {
                    Ok(s) => Ok(s),
                    Err(e) => Err(e),
                }
            }
        }
    }

    /// Stream events until a terminal event (Result+Done / LocalTask /
    /// NeedsInput / Done). Calls `on_event` for each new event.
    /// Returns the terminal event (or Done(false) on timeout).
    pub fn stream(
        &self,
        task_id: &str,
        timeout_secs: u64,
        on_event: &mut dyn FnMut(&BridgeEvent),
    ) -> BridgeEvent {
        let start = std::time::Instant::now();
        let mut seen_lines = 0usize;
        let mut result_buf: Vec<String> = Vec::new();
        let mut in_result = false;
        loop {
            if start.elapsed() > Duration::from_secs(timeout_secs) {
                return BridgeEvent::Done(false);
            }
            let log = self.read_log(task_id).unwrap_or_default();
            let lines: Vec<&str> = log.lines().collect();
            if lines.len() > seen_lines {
                for line in &lines[seen_lines..] {
                    let line = *line;
                    if let Some(rest) = line.strip_prefix("[[PROGRESS]]") {
                        on_event(&BridgeEvent::Progress(rest.trim().to_string()));
                    } else if line.starts_with("[[RESULT]]") {
                        in_result = true;
                    } else if let Some(rest) = line.strip_prefix("[[LOCAL_TASK]]") {
                        if let Ok(v) = serde_json::from_str::<Json>(rest.trim()) {
                            return BridgeEvent::LocalTask {
                                instruction: json_str(&v, "instruction"),
                                context: json_str(&v, "context"),
                            };
                        }
                    } else if let Some(rest) = line.strip_prefix("[[NEEDS_INPUT]]") {
                        return BridgeEvent::NeedsInput(rest.trim().to_string());
                    } else if let Some(rest) = line.strip_prefix("[[DONE]]") {
                        let ok = rest.trim() == "ok";
                        if in_result || !result_buf.is_empty() {
                            on_event(&BridgeEvent::Result(result_buf.join("\n")));
                        }
                        return BridgeEvent::Done(ok);
                    } else if in_result {
                        result_buf.push(line.to_string());
                    }
                }
                seen_lines = lines.len();
            }
            std::thread::sleep(Duration::from_millis(800));
        }
    }

    pub fn list_tasks(&self) -> Vec<String> {
        match &self.transport {
            Transport::Local(dir) => {
                let mut ids = Vec::new();
                for sub in ["inbox", "outbox"] {
                    if let Ok(rd) = std::fs::read_dir(dir.join(sub)) {
                        for e in rd.flatten() {
                            let name = e.file_name().to_string_lossy().to_string();
                            let id = name
                                .trim_end_matches(".json")
                                .trim_end_matches(".log")
                                .to_string();
                            if !ids.contains(&id) {
                                ids.push(id);
                            }
                        }
                    }
                }
                ids.sort();
                ids
            }
            Transport::Ssh(_) => {
                let d = &self.remote_dir;
                let cmd = format!(
                    "ls {0}/inbox {0}/outbox 2>/dev/null | sed 's/\\.json$//;s/\\.log$//' | sort -u",
                    d
                );
                self.ssh_run(&cmd, None)
                    .map(|s| s.lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect())
                    .unwrap_or_default()
            }
        }
    }

    /// Read whole log and parse terminal state without streaming (for attach).
    pub fn poll(&self, task_id: &str) -> (Vec<String>, Option<BridgeEvent>) {
        let log = self.read_log(task_id).unwrap_or_default();
        let mut progress = Vec::new();
        let mut result_buf: Vec<String> = Vec::new();
        let mut in_result = false;
        let mut terminal = None;
        for line in log.lines() {
            if let Some(rest) = line.strip_prefix("[[PROGRESS]]") {
                progress.push(rest.trim().to_string());
            } else if line.starts_with("[[RESULT]]") {
                in_result = true;
            } else if let Some(rest) = line.strip_prefix("[[LOCAL_TASK]]") {
                if let Ok(v) = serde_json::from_str::<Json>(rest.trim()) {
                    terminal = Some(BridgeEvent::LocalTask {
                        instruction: json_str(&v, "instruction"),
                        context: json_str(&v, "context"),
                    });
                }
            } else if let Some(rest) = line.strip_prefix("[[NEEDS_INPUT]]") {
                terminal = Some(BridgeEvent::NeedsInput(rest.trim().to_string()));
            } else if let Some(rest) = line.strip_prefix("[[DONE]]") {
                terminal = Some(BridgeEvent::Done(rest.trim() == "ok"));
            } else if in_result {
                result_buf.push(line.to_string());
            }
        }
        if matches!(terminal, Some(BridgeEvent::Done(_))) && !result_buf.is_empty() {
            progress.push(format!("\u{1}RESULT:{}", result_buf.join("\n")));
        }
        (progress, terminal)
    }
}

/// Helper used by tests: read a file fully (kept for parity with Python impls).
pub fn read_file_string(p: &std::path::Path) -> String {
    let mut s = String::new();
    if let Ok(mut f) = std::fs::File::open(p) {
        let _ = f.read_to_string(&mut s);
    }
    s
}

pub fn line_reader<R: Read>(r: R) -> BufReader<R> {
    BufReader::new(r)
}

pub fn drain_lines<R: Read>(r: R) -> Vec<String> {
    BufReader::new(r).lines().map_while(|l| l.ok()).collect()
}
