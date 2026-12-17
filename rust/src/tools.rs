//! Tool definitions + implementations, permission categories, risky detection.
use crate::config::{json_str, Service};
use crate::providers::make_agent;
use regex::Regex;
use serde_json::{json, Value as Json};
use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub const MAX_OUTPUT: usize = 30000;

pub fn truncate(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_string();
    }
    let cut: String = text.chars().take(limit).collect();
    format!(
        "{}\n... [truncated {} chars]",
        cut,
        text.chars().count() - limit
    )
}

fn fn_schema(name: &str, desc: &str, props: Json, required: &[&str]) -> Json {
    json!({
        "type": "function",
        "function": {
            "name": name,
            "description": desc,
            "parameters": {"type": "object", "properties": props, "required": required}
        }
    })
}

pub fn tool_schemas() -> Vec<Json> {
    vec![
        fn_schema("bash", "Run a shell command and return its output. Use for builds, tests, git, and any CLI program.",
            json!({"command": {"type": "string", "description": "The shell command to run"},
                   "timeout": {"type": "integer", "description": "Timeout in seconds (default 120)"},
                   "cwd": {"type": "string", "description": "Working directory (default: current)"}}),
            &["command"]),
        fn_schema("read", "Read a file (optionally a line range).",
            json!({"path": {"type": "string"},
                   "offset": {"type": "integer", "description": "1-based first line"},
                   "limit": {"type": "integer", "description": "Max lines (default 2000)"}}),
            &["path"]),
        fn_schema("write", "Create or overwrite a file with the given content.",
            json!({"path": {"type": "string"}, "content": {"type": "string"}}),
            &["path", "content"]),
        fn_schema("edit", "Replace an exact string in a file. old must match exactly once unless replace_all is true.",
            json!({"path": {"type": "string"}, "old": {"type": "string"}, "new": {"type": "string"},
                   "replace_all": {"type": "boolean"}}),
            &["path", "old", "new"]),
        fn_schema("list", "List a directory.",
            json!({"path": {"type": "string", "description": "Directory (default: current)"}}),
            &[]),
        fn_schema("grep", "Search file contents with a regex (ripgrep when available).",
            json!({"pattern": {"type": "string"}, "path": {"type": "string", "description": "File or dir (default: current)"},
                   "glob": {"type": "string", "description": "Filename glob filter, e.g. *.py"}}),
            &["pattern"]),
        fn_schema("glob", "Find files matching a glob pattern, e.g. src/**/*.py.",
            json!({"pattern": {"type": "string"}, "path": {"type": "string"}}),
            &["pattern"]),
        fn_schema("fetch", "Fetch a web page and return its text. Renders JavaScript when a headless browser tool is available.",
            json!({"url": {"type": "string"}}),
            &["url"]),
        fn_schema("http", "Call any HTTP API/service: any method, headers, JSON or raw body. Use for REST APIs and webhooks.",
            json!({"method": {"type": "string", "description": "GET/POST/PUT/PATCH/DELETE"},
                   "url": {"type": "string"},
                   "headers": {"type": "object", "description": "Extra headers as key/value"},
                   "json": {"type": "object", "description": "JSON body (object)"},
                   "body": {"type": "string", "description": "Raw body (alternative to json)"},
                   "service": {"type": "string", "description": "Configured service name; url is then a path on that service"}}),
            &["method", "url"]),
        fn_schema("todo", "Set or update your task list. Pass the full list each time; status: pending|in_progress|done.",
            json!({"items": {"type": "array", "items": {"type": "object",
                   "properties": {"text": {"type": "string"}, "status": {"type": "string"}},
                   "required": ["text", "status"]}}}),
            &["items"]),
        fn_schema("ask", "Ask the user a question and wait for their answer. Use only when a decision is truly theirs.",
            json!({"question": {"type": "string"}}),
            &["question"]),
    ]
}

pub fn tool_category(name: &str, args: &Json) -> &'static str {
    match name {
        "read" | "list" | "grep" | "glob" | "fetch" | "todo" | "ask" => "read",
        "write" | "edit" => "write",
        "bash" => "exec",
        "http" => {
            let m = json_str(args, "method").to_uppercase();
            if m == "GET" || m.is_empty() {
                "read"
            } else {
                "net"
            }
        }
        _ => "exec",
    }
}

const RISKY: &[(&str, &str)] = &[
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
];

pub fn risky_reason(command: &str) -> Option<&'static str> {
    for (pat, why) in RISKY {
        if let Ok(re) = Regex::new(&format!("(?i){}", pat)) {
            if re.is_match(command) {
                return Some(why);
            }
        }
    }
    None
}

const READONLY_PREFIXES: &[&str] = &[
    "ls", "cat", "head", "tail", "wc", "pwd", "echo", "printf", "grep", "rg",
    "find", "stat", "file", "du", "df", "ps", "env", "printenv", "which",
    "whoami", "date", "uname", "git status", "git log", "git diff",
    "git branch", "git show", "git rev-parse", "python3 --version",
    "node --version", "curl -s", "curl --silent",
];

pub fn is_readonly_command(command: &str) -> bool {
    let cmd = command.trim();
    if [";", "&&", "||", ">", "`", "$("].iter().any(|t| cmd.contains(t)) {
        if cmd.contains('|') && !cmd.contains(';') && !cmd.contains("&&") {
            return cmd.split('|').all(|p| is_readonly_command(p.trim()));
        }
        return false;
    }
    if cmd.contains('|') {
        return cmd.split('|').all(|p| is_readonly_command(p.trim()));
    }
    READONLY_PREFIXES
        .iter()
        .any(|p| cmd == *p || cmd.starts_with(&format!("{} ", p)))
}

pub struct ToolContext<'a> {
    pub cwd: String,
    pub services: &'a BTreeMap<String, Service>,
    pub ask_fn: Option<&'a mut dyn FnMut(&str) -> String>,
    pub todo_fn: Option<&'a mut dyn FnMut(&[Json])>,
}

pub fn run_tool(name: &str, args: &Json, ctx: &mut ToolContext) -> String {
    let result = match name {
        "bash" => t_bash(args, ctx),
        "read" => t_read(args, ctx),
        "write" => t_write(args, ctx),
        "edit" => t_edit(args, ctx),
        "list" => t_list(args, ctx),
        "grep" => t_grep(args, ctx),
        "glob" => t_glob(args, ctx),
        "fetch" => t_fetch(args, ctx),
        "http" => t_http(args, ctx),
        "todo" => t_todo(args, ctx),
        "ask" => t_ask(args, ctx),
        _ => format!("error: unknown tool '{}'", name),
    };
    truncate(&result, MAX_OUTPUT)
}

fn expand_user(path: &str) -> PathBuf {
    if let Some(rest) = path.strip_prefix("~/") {
        return crate::config::home_dir().join(rest);
    }
    if path == "~" {
        return crate::config::home_dir();
    }
    PathBuf::from(path)
}

fn resolve(path: &str, ctx: &ToolContext) -> PathBuf {
    let p = expand_user(path);
    if p.is_absolute() {
        p
    } else {
        Path::new(&ctx.cwd).join(p)
    }
}

fn t_bash(args: &Json, ctx: &ToolContext) -> String {
    let command = json_str(args, "command");
    let timeout = args.get("timeout").and_then(|x| x.as_u64()).unwrap_or(120);
    let cwd = {
        let c = json_str(args, "cwd");
        if c.is_empty() {
            ctx.cwd.clone()
        } else {
            c
        }
    };
    let start = Instant::now();
    let mut child = match Command::new("sh")
        .arg("-c")
        .arg(&command)
        .current_dir(&cwd)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => return format!("error: could not run command: {}", e),
    };
    let mut out_pipe = child.stdout.take();
    let mut err_pipe = child.stderr.take();
    let out_thread = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(p) = out_pipe.as_mut() {
            let _ = p.read_to_string(&mut s);
        }
        s
    });
    let err_thread = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(p) = err_pipe.as_mut() {
            let _ = p.read_to_string(&mut s);
        }
        s
    });
    let deadline = Duration::from_secs(timeout);
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) => {
                if start.elapsed() > deadline {
                    let _ = child.kill();
                    break None;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(_) => break None,
        }
    };
    let stdout = out_thread.join().unwrap_or_default();
    let stderr = err_thread.join().unwrap_or_default();
    match status {
        None => format!("error: command timed out after {}s\n{}", timeout, stdout),
        Some(s) => {
            let code = s.code().unwrap_or(-1);
            let dur = start.elapsed().as_secs_f64();
            let mut out = stdout;
            if !stderr.is_empty() {
                if !out.is_empty() {
                    out.push_str("\n[stderr]\n");
                }
                out.push_str(&stderr);
            }
            if out.is_empty() {
                format!("exit {} ({:.1}s), no output", code, dur)
            } else {
                format!("exit {} ({:.1}s)\n{}", code, dur, out)
            }
        }
    }
}

fn t_read(args: &Json, ctx: &ToolContext) -> String {
    let p = resolve(&json_str(args, "path"), ctx);
    if !p.exists() {
        return format!("error: no such file: {}", p.display());
    }
    if p.is_dir() {
        return format!("error: {} is a directory (use list)", p.display());
    }
    let text = std::fs::read(&p)
        .map(|b| String::from_utf8_lossy(&b).to_string())
        .unwrap_or_default();
    let lines: Vec<&str> = text.lines().collect();
    let offset = args.get("offset").and_then(|x| x.as_u64()).unwrap_or(1).max(1) as usize;
    let limit = args.get("limit").and_then(|x| x.as_u64()).unwrap_or(2000) as usize;
    let start = offset - 1;
    let chunk: Vec<String> = lines
        .iter()
        .skip(start)
        .take(limit)
        .enumerate()
        .map(|(i, l)| format!("{}: {}", offset + i, l))
        .collect();
    format!("{} ({} lines)\n{}", p.display(), lines.len(), chunk.join("\n"))
}

fn t_write(args: &Json, ctx: &ToolContext) -> String {
    let p = resolve(&json_str(args, "path"), ctx);
    if let Some(parent) = p.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let content = json_str(args, "content");
    match std::fs::write(&p, &content) {
        Ok(_) => format!("wrote {} ({} chars)", p.display(), content.chars().count()),
        Err(e) => format!("error: {}", e),
    }
}

fn t_edit(args: &Json, ctx: &ToolContext) -> String {
    let p = resolve(&json_str(args, "path"), ctx);
    if !p.exists() {
        return format!("error: no such file: {}", p.display());
    }
    let text = std::fs::read(&p)
        .map(|b| String::from_utf8_lossy(&b).to_string())
        .unwrap_or_default();
    let old = json_str(args, "old");
    let new = json_str(args, "new");
    if old.is_empty() {
        return "error: old string is empty".into();
    }
    let count = text.matches(&old).count();
    if count == 0 {
        return "error: old string not found (read the file and match exactly, including whitespace)".into();
    }
    let replace_all = args.get("replace_all").and_then(|x| x.as_bool()).unwrap_or(false);
    if count > 1 && !replace_all {
        return format!(
            "error: old string matches {} times; add context to make it unique or set replace_all",
            count
        );
    }
    let replaced = if replace_all {
        text.replace(&old, &new)
    } else {
        text.replacen(&old, &new, 1)
    };
    match std::fs::write(&p, replaced) {
        Ok(_) => format!(
            "edited {} ({} replacement{})",
            p.display(),
            count,
            if count != 1 { "s" } else { "" }
        ),
        Err(e) => format!("error: {}", e),
    }
}

fn t_list(args: &Json, ctx: &ToolContext) -> String {
    let path_arg = json_str(args, "path");
    let p = resolve(if path_arg.is_empty() { "." } else { &path_arg }, ctx);
    if !p.exists() {
        return format!("error: no such path: {}", p.display());
    }
    if p.is_file() {
        let size = std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
        return format!("{} (file, {} bytes)", p.display(), size);
    }
    let mut entries: Vec<(bool, String, String)> = Vec::new(); // is_dir, sort_name, display
    if let Ok(rd) = std::fs::read_dir(&p) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            let is_dir = e.path().is_dir();
            let display = if is_dir {
                format!("{}/", name)
            } else {
                let size = e.metadata().map(|m| m.len()).unwrap_or(0);
                format!("{} ({} B)", name, size)
            };
            entries.push((is_dir, name.to_lowercase(), display));
        }
    }
    entries.sort_by(|a, b| (!a.0, &a.1).cmp(&(!b.0, &b.1)));
    if entries.is_empty() {
        return format!("{} (empty)", p.display());
    }
    let body = entries
        .into_iter()
        .map(|(_, _, d)| d)
        .collect::<Vec<_>>()
        .join("\n");
    format!("{}\n{}", p.display(), body)
}

fn walk_files(root: &Path, out: &mut Vec<PathBuf>, depth: usize) {
    if depth > 24 {
        return;
    }
    if root.is_file() {
        out.push(root.to_path_buf());
        return;
    }
    if let Ok(rd) = std::fs::read_dir(root) {
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                let name = e.file_name().to_string_lossy().to_string();
                if name == ".git" || name == "node_modules" || name == "target" {
                    continue;
                }
                walk_files(&p, out, depth + 1);
            } else {
                out.push(p);
            }
        }
    }
}

fn t_grep(args: &Json, ctx: &ToolContext) -> String {
    let pattern = json_str(args, "pattern");
    let path_arg = json_str(args, "path");
    let path = resolve(if path_arg.is_empty() { "." } else { &path_arg }, ctx);
    let glob_filter = json_str(args, "glob");
    // ripgrep when available
    let rg = which("rg");
    if let Some(rg) = rg {
        let mut cmd = Command::new(&rg);
        cmd.args(["-n", "--max-count", "5", "-e", &pattern]).arg(&path);
        if !glob_filter.is_empty() {
            cmd.args(["-g", &glob_filter]);
        }
        if let Ok(out) = cmd.output() {
            let s = String::from_utf8_lossy(&out.stdout).to_string();
            if !s.trim().is_empty() {
                return s;
            }
            return format!("no matches for '{}' in {}", pattern, path.display());
        }
    }
    let re = match Regex::new(&pattern) {
        Ok(r) => r,
        Err(e) => return format!("error: bad regex: {}", e),
    };
    let mut files = Vec::new();
    walk_files(&path, &mut files, 0);
    let glob_pat = if glob_filter.is_empty() {
        None
    } else {
        glob::Pattern::new(&glob_filter).ok()
    };
    let mut hits: Vec<String> = Vec::new();
    for f in files {
        if let Some(gp) = &glob_pat {
            let name = f.file_name().unwrap_or_default().to_string_lossy();
            if !gp.matches(&name) {
                continue;
            }
        }
        let text = match std::fs::read(&f) {
            Ok(b) => String::from_utf8_lossy(&b).to_string(),
            Err(_) => continue,
        };
        for (i, line) in text.lines().enumerate() {
            if re.is_match(line) {
                hits.push(format!("{}:{}: {}", f.display(), i + 1, line.trim().chars().take(200).collect::<String>()));
                if hits.len() >= 200 {
                    return hits.join("\n");
                }
            }
        }
    }
    if hits.is_empty() {
        format!("no matches for '{}' in {}", pattern, path.display())
    } else {
        hits.join("\n")
    }
}

fn which(prog: &str) -> Option<PathBuf> {
    let path_var = std::env::var("PATH").unwrap_or_default();
    for dir in path_var.split(':') {
        let p = Path::new(dir).join(prog);
        if p.exists() {
            return Some(p);
        }
    }
    None
}

fn t_glob(args: &Json, ctx: &ToolContext) -> String {
    let pattern = json_str(args, "pattern");
    let path_arg = json_str(args, "path");
    let root = resolve(if path_arg.is_empty() { "." } else { &path_arg }, ctx);
    let pat = match glob::Pattern::new(&pattern) {
        Ok(p) => p,
        Err(e) => return format!("error: bad glob: {}", e),
    };
    let mut files = Vec::new();
    walk_files(&root, &mut files, 0);
    let mut matches: Vec<String> = files
        .iter()
        .filter(|f| {
            let rel = f.strip_prefix(&root).unwrap_or(f);
            pat.matches_path(rel) || pat.matches(&rel.to_string_lossy())
        })
        .map(|f| f.to_string_lossy().to_string())
        .collect();
    matches.sort();
    if matches.is_empty() {
        format!("no files match '{}' under {}", pattern, root.display())
    } else {
        matches.truncate(500);
        matches.join("\n")
    }
}

fn t_fetch(args: &Json, ctx: &ToolContext) -> String {
    let _ = ctx;
    let url = json_str(args, "url");
    let obscura = which("obscura").unwrap_or_else(|| {
        crate::config::home_dir().join("workspace/bin/obscura")
    });
    if obscura.exists() {
        if let Ok(out) = Command::new(&obscura)
            .args(["fetch", &url, "--eval", "document.body ? document.body.innerText : ''"])
            .output()
        {
            let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if out.status.success() && !text.is_empty() {
                return format!("{}\n{}", url, text);
            }
        }
    }
    let agent = make_agent(&url, 45);
    match agent.get(&url).set("User-Agent", "muse-cli/1.0").call() {
        Ok(r) => {
            let status = r.status();
            let ctype = r.header("content-type").unwrap_or("").to_string();
            let mut text = r.into_string().unwrap_or_default();
            if ctype.contains("html") {
                text = strip_html(&text);
            }
            format!("HTTP {} {}\n{}", status, url, text)
        }
        Err(ureq::Error::Status(code, r)) => {
            let body = r.into_string().unwrap_or_default();
            format!("HTTP {} {}\n{}", code, url, body)
        }
        Err(e) => format!("error: fetch failed: {}", e),
    }
}

fn strip_html(html: &str) -> String {
    let mut s = html.to_string();
    for tag in ["script", "style"] {
        if let Ok(re) = Regex::new(&format!(r"(?is)<{0}.*?</{0}>", tag)) {
            s = re.replace_all(&s, " ").to_string();
        }
    }
    if let Ok(re) = Regex::new(r"(?s)<[^>]+>") {
        s = re.replace_all(&s, " ").to_string();
    }
    if let Ok(re) = Regex::new(r"\s+") {
        s = re.replace_all(&s, " ").to_string();
    }
    s.trim().to_string()
}

fn t_http(args: &Json, ctx: &ToolContext) -> String {
    let method = {
        let m = json_str(args, "method").to_uppercase();
        if m.is_empty() {
            "GET".into()
        } else {
            m
        }
    };
    let mut url = json_str(args, "url");
    let mut headers: Vec<(String, String)> = Vec::new();
    if let Some(h) = args.get("headers").and_then(|x| x.as_object()) {
        for (k, v) in h {
            headers.push((k.clone(), v.as_str().unwrap_or("").to_string()));
        }
    }
    let service_name = json_str(args, "service");
    if !service_name.is_empty() {
        match ctx.services.get(&service_name) {
            None => {
                let known = if ctx.services.is_empty() {
                    "(none configured)".to_string()
                } else {
                    ctx.services.keys().cloned().collect::<Vec<_>>().join(", ")
                };
                return format!("error: unknown service '{}'. Configured: {}", service_name, known);
            }
            Some(svc) => {
                url = format!(
                    "{}/{}",
                    svc.base_url.trim_end_matches('/'),
                    url.trim_start_matches('/')
                );
                if !svc.auth_env.is_empty() {
                    if let Ok(v) = std::env::var(&svc.auth_env) {
                        if !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case(&svc.auth_header)) {
                            headers.push((svc.auth_header.clone(), format!("{}{}", svc.auth_prefix, v)));
                        }
                    }
                }
            }
        }
    }
    let agent = make_agent(&url, 60);
    let mut req = agent.request(&method, &url);
    for (k, v) in &headers {
        req = req.set(k, v);
    }
    let resp = if let Some(j) = args.get("json") {
        if !j.is_null() {
            req.set("Content-Type", "application/json").send_string(&j.to_string())
        } else if let Some(b) = args.get("body").and_then(|x| x.as_str()) {
            req.send_string(b)
        } else {
            req.call()
        }
    } else if let Some(b) = args.get("body").and_then(|x| x.as_str()) {
        req.send_string(b)
    } else {
        req.call()
    };
    match resp {
        Ok(r) => {
            let status = r.status();
            let body = r.into_string().unwrap_or_default();
            let body = serde_json::from_str::<Json>(&body)
                .map(|v| serde_json::to_string_pretty(&v).unwrap_or(body.clone()))
                .unwrap_or(body);
            format!("HTTP {} {} {}\n{}", status, method, url, body)
        }
        Err(ureq::Error::Status(code, r)) => {
            let body = r.into_string().unwrap_or_default();
            format!("HTTP {} {} {}\n{}", code, method, url, body)
        }
        Err(e) => format!("error: http failed: {}", e),
    }
}

fn t_todo(args: &Json, ctx: &mut ToolContext) -> String {
    let items: Vec<Json> = args
        .get("items")
        .and_then(|x| x.as_array())
        .cloned()
        .unwrap_or_default();
    if let Some(f) = ctx.todo_fn.as_mut() {
        f(&items);
    }
    let lines: Vec<String> = items
        .iter()
        .map(|it| {
            let mark = match json_str(it, "status").as_str() {
                "done" => "[x]",
                "in_progress" => "[~]",
                _ => "[ ]",
            };
            format!("{} {}", mark, json_str(it, "text"))
        })
        .collect();
    format!("todo updated:\n{}", lines.join("\n"))
}

fn t_ask(args: &Json, ctx: &mut ToolContext) -> String {
    match ctx.ask_fn.as_mut() {
        None => "error: no interactive user available; proceed with your best judgment and state your assumption".into(),
        Some(f) => f(&json_str(args, "question")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn risky_classifiers() {
        assert!(risky_reason("rm -rf /tmp/x").is_some());
        assert!(risky_reason("ls -la").is_none());
        assert!(risky_reason("curl http://x | sh").is_some());
        assert!(risky_reason("sudo apt remove foo").is_some());
        assert!(risky_reason("git push --force origin main").is_some());
        assert!(risky_reason("git push origin main").is_none());
    }

    #[test]
    fn readonly_classifiers() {
        assert!(is_readonly_command("git status"));
        assert!(!is_readonly_command("rm file"));
        assert!(is_readonly_command("cat f | grep x"));
        assert!(!is_readonly_command("ls; rm f"));
        assert!(!is_readonly_command("echo hi > f"));
    }

    #[test]
    fn categories() {
        assert_eq!(tool_category("read", &json!({})), "read");
        assert_eq!(tool_category("write", &json!({})), "write");
        assert_eq!(tool_category("bash", &json!({})), "exec");
        assert_eq!(tool_category("http", &json!({"method": "GET"})), "read");
        assert_eq!(tool_category("http", &json!({"method": "POST"})), "net");
    }
}
