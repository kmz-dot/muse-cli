//! The agent loop: model <-> tools, with permissions, modes, sessions,
//! the RopeaH bridge path, and orchestrated (brain + local hands) mode.
use crate::bridge::{new_task_id, BridgeClient, BridgeEvent, BridgeTask};
use crate::config::{
    data_dir, home_dir, json_str, random_hex, session_stamp, today_string, Config,
};
use crate::providers::{
    is_tool_rejection, parse_text_tool_calls, ChatClient, ToolCall,
};
use crate::tools::{self, ToolContext};
use crate::ui::Ui;
use serde_json::{json, Value as Json};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Command;

const TEXT_PROTOCOL: &str = r#"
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
"#;

fn git_summary(cwd: &str) -> String {
    match Command::new("git")
        .args(["-C", cwd, "status", "--porcelain", "-b"])
        .output()
    {
        Ok(out) if out.status.success() => {
            let text = String::from_utf8_lossy(&out.stdout);
            let mut lines = text.lines();
            let branch = lines.next().unwrap_or("").trim().to_string();
            let dirty = lines.count();
            format!("Git: {}, {} changed file(s).", branch, dirty)
        }
        _ => String::new(),
    }
}

fn load_agents_md(cwd: &str) -> String {
    let candidates = [
        Path::new(cwd).join("AGENTS.md"),
        Path::new(cwd).join(".muse/AGENTS.md"),
        home_dir().join(".config/muse-cli/AGENTS.md"),
    ];
    for c in candidates {
        if let Ok(text) = std::fs::read_to_string(&c) {
            return text.chars().take(8000).collect();
        }
    }
    String::new()
}

pub fn build_system_prompt(cfg: &Config, cwd: &str, mode: &str, native_tools: bool) -> String {
    let model = {
        let m = cfg.active_model();
        if m.is_empty() {
            "unknown".to_string()
        } else {
            m
        }
    };
    let os = Command::new("uname")
        .args(["-s", "-r"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_else(|_| "Linux".into());
    let mut lines: Vec<String> = vec![
        "You are Muse CLI, a terminal agent that gets real work done: coding, research, automation, and calling services/APIs. You act through tools, verify results, and report plainly.".into(),
        String::new(),
        "Rules that always hold:".into(),
        "- Do the work, then report. Don't describe what you could do — do it.".into(),
        "- Verify before claiming success: run the test, read the output, check the file.".into(),
        "- Read files before editing them. Make surgical edits, not rewrites, unless asked.".into(),
        "- If a command fails, read the error and fix the cause; don't retry blindly.".into(),
        "- Never print secrets (API keys, tokens, passwords). Refer to them by where they live.".into(),
        "- Destructive or irreversible actions need the user's approval — the permission system will ask; don't try to route around it.".into(),
        "- Keep final answers concise: what was done, evidence it worked, what's next if anything.".into(),
        "- Use the todo tool for multi-step tasks (3+ steps): set the list first, keep one item in_progress.".into(),
        String::new(),
        format!(
            "Environment: {}, working directory {}, date {}, model {} via provider {}.",
            os,
            cwd,
            today_string(),
            model,
            cfg.provider
        ),
    ];
    let git = git_summary(cwd);
    if !git.is_empty() {
        lines.push(git);
    }
    if mode == "plan" {
        lines.push(String::new());
        lines.push("## Plan mode".into());
        lines.push("You are in PLAN mode: read-only. Explore with read/list/grep/glob/fetch and read-only shell commands. Do NOT write files, edit, or run mutating commands. Produce a concrete plan: files to change, steps in order, risks, and how to verify. End by asking the user to switch to build mode (/build) to execute.".into());
    }
    if !cfg.services.is_empty() {
        lines.push(String::new());
        lines.push("## Configured services (call via the http tool with service=<name>, url=<path>)".into());
        for s in cfg.services.values() {
            if s.description.is_empty() {
                lines.push(format!("- {}: {}", s.name, s.base_url));
            } else {
                lines.push(format!("- {}: {} — {}", s.name, s.base_url, s.description));
            }
        }
    }
    let agents_md = load_agents_md(cwd);
    if !agents_md.is_empty() {
        lines.push(String::new());
        lines.push("## Project instructions (AGENTS.md)".into());
        lines.push(agents_md);
    }
    if !native_tools {
        lines.push(TEXT_PROTOCOL.to_string());
    }
    lines.join("\n")
}

pub struct Agent {
    pub cfg: Config,
    pub cwd: String,
    pub mode: String,
    pub yes: bool,
    pub interactive: bool,
    pub session_id: String,
    pub messages: Vec<Json>,
    pub todos: Vec<Json>,
    pub total_usage: Json,
    always_allow: HashSet<String>,
    native_tools: bool,
}

impl Agent {
    pub fn new(cfg: Config, cwd: String, yes: bool, interactive: bool) -> Self {
        let mode = cfg.mode.clone();
        let native_tools = cfg.active_provider().native_tools;
        let mut always_allow: HashSet<String> = cfg.auto_approve.iter().cloned().collect();
        if yes {
            always_allow.insert("*".into());
        }
        let mut agent = Agent {
            session_id: format!("{}-{}", session_stamp(), &random_hex(3)[..6]),
            messages: vec![],
            todos: vec![],
            total_usage: json!({"prompt_tokens": 0, "completion_tokens": 0}),
            cfg,
            cwd,
            mode,
            yes,
            interactive,
            always_allow,
            native_tools,
        };
        agent.reset_system();
        agent
    }

    fn reset_system(&mut self) {
        let sys = build_system_prompt(&self.cfg, &self.cwd, &self.mode, self.native_tools);
        let sys_msg = json!({"role": "system", "content": sys});
        if self.messages.first().map(|m| json_str(m, "role")) == Some("system".into()) {
            self.messages[0] = sys_msg;
        } else {
            self.messages.insert(0, sys_msg);
        }
    }

    pub fn set_mode(&mut self, mode: &str) {
        self.mode = mode.to_string();
        self.reset_system();
    }

    pub fn set_provider(&mut self, provider: &str, model: Option<&str>) {
        self.cfg.provider = provider.to_string();
        if let Some(m) = model {
            self.cfg.model = m.to_string();
        }
        self.native_tools = self.cfg.active_provider().native_tools;
        self.reset_system();
    }

    pub fn is_bridge(&self) -> bool {
        self.cfg.active_provider().kind == "bridge"
    }

    fn add_usage(&mut self, usage: &Json) {
        for k in ["prompt_tokens", "completion_tokens"] {
            let cur = self.total_usage.get(k).and_then(|x| x.as_u64()).unwrap_or(0);
            let add = usage.get(k).and_then(|x| x.as_u64()).unwrap_or(0);
            self.total_usage[k] = json!(cur + add);
        }
    }

    // ---------- permissions ----------
    fn check_permission(&mut self, ui: &mut Ui, name: &str, args: &Json) -> Result<(), String> {
        let category = tools::tool_category(name, args);
        if self.mode == "plan" {
            if category == "read" {
                return Ok(());
            }
            if name == "bash" && tools::is_readonly_command(&json_str(args, "command")) {
                return Ok(());
            }
            return Err(format!(
                "plan mode is read-only; '{}' is not allowed. Present the plan instead.",
                name
            ));
        }
        if category == "read" || self.always_allow.contains(name) || self.always_allow.contains("*") {
            return Ok(());
        }
        match category {
            "write" => {
                let raw = json_str(args, "path");
                let path = if Path::new(&raw).is_absolute() {
                    PathBuf::from(&raw)
                } else {
                    Path::new(&self.cwd).join(&raw)
                };
                let cwd_abs = std::fs::canonicalize(&self.cwd)
                    .unwrap_or_else(|_| PathBuf::from(&self.cwd));
                let path_abs = normalize_path(&path);
                if path_abs.starts_with(&cwd_abs) {
                    return Ok(());
                }
                self.approve(ui, name, &format!("write outside working directory: {}", path.display()))
            }
            "exec" => {
                if let Some(reason) = tools::risky_reason(&json_str(args, "command")) {
                    let cmd = json_str(args, "command");
                    let shown: String = cmd.chars().take(200).collect();
                    return self.approve(ui, name, &format!("risky command ({}): {}", reason, shown));
                }
                Ok(())
            }
            "net" => {
                let svc = json_str(args, "service");
                let what = if svc.is_empty() {
                    format!("{} {}", json_str(args, "method"), json_str(args, "url"))
                } else {
                    format!(
                        "{} {} (service {})",
                        json_str(args, "method"),
                        json_str(args, "url"),
                        svc
                    )
                };
                self.approve(ui, name, &what)
            }
            _ => Ok(()),
        }
    }

    fn approve(&mut self, ui: &mut Ui, name: &str, what: &str) -> Result<(), String> {
        if self.yes {
            return Ok(());
        }
        if !self.interactive {
            return Err(format!(
                "non-interactive mode: {} needs approval (use --yes to allow)",
                what
            ));
        }
        match ui.approve(name, what).as_str() {
            "a" => {
                self.always_allow.insert(name.to_string());
                Ok(())
            }
            "y" => Ok(()),
            _ => Err(format!("user declined: {}", what)),
        }
    }

    fn execute_tool(&mut self, ui: &mut Ui, call: &ToolCall) -> String {
        let args = call.args();
        ui.tool_call(&call.name, &args);
        if let Err(denied) = self.check_permission(ui, &call.name, &args) {
            let msg = format!(
                "permission denied: {}. Do not retry this action; explain what you wanted to do and ask the user how to proceed.",
                denied
            );
            ui.tool_result(&call.name, &msg, true);
            return msg;
        }
        let cwd = self.cwd.clone();
        let services = self.cfg.services.clone();
        let mut todos_snapshot: Vec<Json> = Vec::new();
        let interactive = self.interactive;
        let result = {
            let mut ask_fn = |q: &str| -> String { ui.ask(q) };
            let mut todo_fn = |items: &[Json]| {
                todos_snapshot = items.to_vec();
            };
            let mut ctx = ToolContext {
                cwd,
                services: &services,
                ask_fn: if interactive {
                    Some(&mut ask_fn)
                } else {
                    None
                },
                todo_fn: Some(&mut todo_fn),
            };
            tools::run_tool(&call.name, &args, &mut ctx)
        };
        if call.name == "todo" {
            self.todos = todos_snapshot;
            let items = self.todos.clone();
            ui.todos(&items);
        }
        ui.tool_result(&call.name, &result, false);
        result
    }

    // ---------- main turn ----------
    pub fn run_turn(&mut self, ui: &mut Ui, user_text: &str) -> Result<String, String> {
        if self.is_bridge() {
            return self.run_bridge_turn(ui, user_text);
        }
        self.messages.push(json!({"role": "user", "content": user_text}));
        let provider = self.cfg.active_provider();
        let model = self.cfg.active_model();
        if model.is_empty() {
            return Err(format!(
                "no model set for provider '{}'. Run `muse models` and set one with `muse config set model <name>`.",
                self.cfg.provider
            ));
        }
        let client = ChatClient::new(&provider.base_url, &provider.key());
        let schemas = tools::tool_schemas();
        let mut recent_calls: Vec<String> = Vec::new();
        let mut final_text = String::new();
        for _turn in 0..self.cfg.max_turns {
            self.trim_context();
            let stream = self.cfg.stream && self.interactive;
            let mut streamed = false;
            let turn = {
                let tools_arg = if self.native_tools { Some(schemas.as_slice()) } else { None };
                let mut on_token = |tok: &str| {
                    streamed = true;
                    ui.stream_token(tok);
                };
                match client.chat(&model, &self.messages, tools_arg, stream, &mut on_token) {
                    Ok(t) => t,
                    Err(e) => {
                        if self.native_tools && is_tool_rejection(&e) {
                            ui.note("model rejected native tool calls — switching to text tool protocol");
                            self.native_tools = false;
                            self.reset_system();
                            let mut noop = |_tok: &str| {};
                            client
                                .chat(&model, &self.messages, None, false, &mut noop)
                                .map_err(|e2| e2.to_string())?
                        } else {
                            return Err(e.to_string());
                        }
                    }
                }
            };
            self.add_usage(&turn.usage);
            let mut calls = turn.tool_calls.clone();
            if calls.is_empty() && !self.native_tools {
                calls = parse_text_tool_calls(&turn.content);
            }
            self.messages.push(turn.raw_message.clone());
            if calls.is_empty() {
                final_text = turn.content.clone();
                ui.assistant_text(&final_text, streamed);
                break;
            }
            if streamed {
                ui.assistant_text("", true);
            }
            for call in &calls {
                let sig = format!("{}:{}", call.name, call.arguments);
                recent_calls.push(sig.clone());
                let count = recent_calls.iter().filter(|s| *s == &sig).count();
                let result = if count > 3 {
                    format!(
                        "error: loop guard — tool '{}' called with identical arguments {} times; change approach",
                        call.name, count
                    )
                } else {
                    self.execute_tool(ui, call)
                };
                if self.native_tools {
                    self.messages.push(json!({
                        "role": "tool",
                        "tool_call_id": call.id,
                        "content": result,
                    }));
                } else {
                    self.messages.push(json!({
                        "role": "user",
                        "content": format!("[tool result: {}]\n{}", call.name, result),
                    }));
                }
            }
        }
        self.save_session();
        Ok(final_text)
    }

    // ---------- bridge ----------
    fn bridge_client(&self) -> BridgeClient {
        let p = self.cfg.active_provider();
        BridgeClient::new(&p.ssh_cmd, &p.remote_dir)
    }

    fn history_for_bridge(&self) -> Vec<Json> {
        self.messages
            .iter()
            .filter(|m| {
                let role = json_str(m, "role");
                role == "user" || role == "assistant"
            })
            .filter_map(|m| {
                let content = json_str(m, "content");
                if content.is_empty() {
                    None
                } else {
                    Some(json!({"role": json_str(m, "role"), "content": content}))
                }
            })
            .collect()
    }

    pub fn run_bridge_turn(&mut self, ui: &mut Ui, user_text: &str) -> Result<String, String> {
        self.messages.push(json!({"role": "user", "content": user_text}));
        let result = self.bridge_round(ui, user_text, 0)?;
        self.messages
            .push(json!({"role": "assistant", "content": result}));
        self.save_session();
        Ok(result)
    }

    fn bridge_round(&mut self, ui: &mut Ui, prompt: &str, round: u32) -> Result<String, String> {
        let client = self.bridge_client();
        let task = BridgeTask {
            id: new_task_id(),
            session: self.session_id.clone(),
            prompt: prompt.to_string(),
            history: self.history_for_bridge(),
            mode: self.mode.clone(),
            cwd_hint: self.cwd.clone(),
            submitted_at: {
                let (y, m, d, h, mi, s) =
                    crate::config::civil_utc(crate::config::now_epoch());
                format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z", y, m, d, h, mi, s)
            },
            source: "muse-cli".into(),
        };
        client.submit(&task).map_err(|e| format!("bridge submit failed: {}", e))?;
        ui.note(&format!(
            "task {} sent to RopeaH — waiting for pickup (Ctrl+C detaches; reattach with: muse attach {})",
            task.id, task.id
        ));
        let mut result_text = String::new();
        let terminal = {
            let mut on_event = |ev: &BridgeEvent| match ev {
                BridgeEvent::Progress(p) => {
                    ui.note(p);
                }
                BridgeEvent::Result(r) => {
                    result_text = r.clone();
                }
                _ => {}
            };
            client.stream(&task.id, 1800, &mut on_event)
        };
        match terminal {
            BridgeEvent::Done(ok) => {
                if !result_text.is_empty() {
                    ui.assistant_text(&result_text, false);
                    Ok(result_text)
                } else if ok {
                    Ok(String::new())
                } else {
                    Err(format!(
                        "bridge task {} did not complete (timeout or worker error); reattach with: muse attach {}",
                        task.id, task.id
                    ))
                }
            }
            BridgeEvent::NeedsInput(question) => {
                if !self.interactive {
                    return Err(format!("RopeaH needs input: {}", question));
                }
                let answer = ui.ask(&question);
                let follow = format!("User answer to your question: {}", answer);
                self.bridge_round(ui, &follow, round + 1)
            }
            BridgeEvent::LocalTask { instruction, context } => {
                if self.mode != "orchestrated" {
                    return Err(
                        "RopeaH delegated local work but this session is not in orchestrated mode"
                            .into(),
                    );
                }
                if round >= 5 {
                    return Err("orchestrated round limit (5) reached".into());
                }
                ui.note(&format!(
                    "RopeaH delegated local work (round {}) — running local agent ({})",
                    round + 1,
                    self.cfg.bridge_local_provider
                ));
                let report = self.run_local_agent(ui, &instruction, &context)?;
                let follow = format!("Local execution finished. Report:\n{}", report);
                self.bridge_round(ui, &follow, round + 1)
            }
            BridgeEvent::Progress(_) | BridgeEvent::Result(_) => Ok(result_text),
        }
    }

    fn run_local_agent(&mut self, ui: &mut Ui, instruction: &str, context: &str) -> Result<String, String> {
        let local_name = self.cfg.bridge_local_provider.clone();
        let local_provider = self
            .cfg
            .providers
            .get(&local_name)
            .cloned()
            .ok_or_else(|| format!("local provider '{}' not configured", local_name))?;
        let local_model = if !self.cfg.bridge_local_model.is_empty() {
            self.cfg.bridge_local_model.clone()
        } else {
            local_provider.default_model.clone()
        };
        if local_model.is_empty() {
            return Err(format!(
                "no local model set for provider '{}'; set bridge.local_model in config",
                local_name
            ));
        }
        let mut local_cfg = self.cfg.clone();
        local_cfg.provider = local_name.clone();
        local_cfg.model = local_model.clone();
        let mut local = Agent::new(local_cfg, self.cwd.clone(), self.yes, self.interactive);
        local.mode = "build".into();
        local.reset_system();
        let prompt = if context.is_empty() {
            instruction.to_string()
        } else {
            format!("{}\n\nContext from RopeaH:\n{}", instruction, context)
        };
        let final_text = local.run_turn(ui, &prompt)?;
        // Build the report: final answer + tool log + git state.
        let mut tool_log: Vec<String> = Vec::new();
        for m in &local.messages {
            if json_str(m, "role") == "tool" {
                let content = json_str(m, "content");
                let head: String = content.chars().take(200).collect();
                tool_log.push(head.replace('\n', " "));
            }
        }
        let git_state = Command::new("git")
            .args(["-C", &self.cwd, "status", "--short"])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
            .unwrap_or_default();
        let git_diff = Command::new("git")
            .args(["-C", &self.cwd, "diff", "--stat"])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
            .unwrap_or_default();
        let mut report = format!("Local agent final answer:\n{}\n\nTool results (heads):\n", final_text);
        for t in &tool_log {
            report.push_str(&format!("- {}\n", t));
        }
        if !git_state.trim().is_empty() || !git_diff.trim().is_empty() {
            report.push_str(&format!(
                "\nGit status:\n{}\nGit diff --stat:\n{}",
                git_state.chars().take(3000).collect::<String>(),
                git_diff.chars().take(3000).collect::<String>()
            ));
        }
        Ok(report)
    }

    // ---------- context + sessions ----------
    fn trim_context(&mut self) {
        let total: usize = self
            .messages
            .iter()
            .map(|m| json_str(m, "content").chars().count())
            .sum();
        if total < 240000 {
            return;
        }
        let n = self.messages.len();
        if n <= 13 {
            return;
        }
        for m in self.messages.iter_mut().take(n - 12).skip(1) {
            if json_str(m, "role") == "tool" {
                let content = json_str(m, "content");
                if content.chars().count() > 600 {
                    let cut: String = content.chars().take(600).collect();
                    m["content"] = json!(format!("{}\n... [older tool output trimmed]", cut));
                }
            }
        }
    }

    pub fn save_session(&self) {
        let dir = data_dir().join("sessions");
        if std::fs::create_dir_all(&dir).is_err() {
            return;
        }
        let (y, mo, d, h, mi, s) = crate::config::civil_utc(crate::config::now_epoch());
        let payload = json!({
            "id": self.session_id,
            "cwd": self.cwd,
            "provider": self.cfg.provider,
            "model": self.cfg.active_model(),
            "mode": self.mode,
            "updated": format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}", y, mo, d, h, mi, s),
            "messages": self.messages,
            "todos": self.todos,
            "usage": self.total_usage,
        });
        let _ = std::fs::write(
            dir.join(format!("{}.json", self.session_id)),
            payload.to_string(),
        );
    }

    pub fn list_sessions() -> Vec<Json> {
        let dir = data_dir().join("sessions");
        let mut files: Vec<PathBuf> = Vec::new();
        if let Ok(rd) = std::fs::read_dir(&dir) {
            for e in rd.flatten() {
                let p = e.path();
                if p.extension().map(|x| x == "json").unwrap_or(false) {
                    files.push(p);
                }
            }
        }
        files.sort();
        files.reverse();
        let mut out = Vec::new();
        for f in files {
            if let Ok(text) = std::fs::read_to_string(&f) {
                if let Ok(data) = serde_json::from_str::<Json>(&text) {
                    let first_user = data
                        .get("messages")
                        .and_then(|m| m.as_array())
                        .and_then(|arr| {
                            arr.iter()
                                .find(|m| json_str(m, "role") == "user")
                                .map(|m| json_str(m, "content"))
                        })
                        .unwrap_or_default();
                    out.push(json!({
                        "id": data.get("id").cloned().unwrap_or_else(|| json!(f.file_stem().unwrap_or_default().to_string_lossy())),
                        "updated": json_str(&data, "updated"),
                        "cwd": json_str(&data, "cwd"),
                        "title": first_user.chars().take(80).collect::<String>(),
                    }));
                }
            }
        }
        out
    }

    pub fn load_session(&mut self, session_id: &str) -> bool {
        let dir = data_dir().join("sessions");
        let mut f = dir.join(format!("{}.json", session_id));
        if !f.exists() {
            let mut found = None;
            if let Ok(rd) = std::fs::read_dir(&dir) {
                for e in rd.flatten() {
                    let name = e.file_name().to_string_lossy().to_string();
                    if name.starts_with(session_id) && name.ends_with(".json") {
                        found = Some(e.path());
                        break;
                    }
                }
            }
            match found {
                Some(p) => f = p,
                None => return false,
            }
        }
        let text = match std::fs::read_to_string(&f) {
            Ok(t) => t,
            Err(_) => return false,
        };
        let data: Json = match serde_json::from_str(&text) {
            Ok(d) => d,
            Err(_) => return false,
        };
        self.session_id = data
            .get("id")
            .and_then(|x| x.as_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| {
                f.file_stem()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_string()
            });
        self.messages = data
            .get("messages")
            .and_then(|m| m.as_array())
            .cloned()
            .unwrap_or_default();
        self.todos = data
            .get("todos")
            .and_then(|m| m.as_array())
            .cloned()
            .unwrap_or_default();
        if let Some(u) = data.get("usage") {
            self.total_usage = u.clone();
        }
        self.reset_system();
        true
    }
}

fn normalize_path(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in p.components() {
        match comp {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            c => out.push(c.as_os_str()),
        }
    }
    out
}
