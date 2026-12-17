//! Terminal rendering: banner, tool lines, markdown-lite, prompts.
use crate::config::json_str;
use serde_json::Value as Json;
use std::io::{IsTerminal, Write};

const RESET: &str = "\x1b[0m";
const BOLD: &str = "\x1b[1m";
const DIM: &str = "\x1b[2m";
const ACCENT: &str = "\x1b[38;5;81m"; // cyan-ish
const GREEN: &str = "\x1b[38;5;114m";
const RED: &str = "\x1b[38;5;203m";
const YELLOW: &str = "\x1b[38;5;221m";

pub struct Ui {
    pub color: bool,
    streamed_open: bool,
}

impl Ui {
    pub fn new(plain: bool) -> Self {
        let color = !plain
            && std::io::stdout().is_terminal()
            && std::env::var("NO_COLOR").is_err();
        Ui {
            color,
            streamed_open: false,
        }
    }

    fn c(&self, code: &str, text: &str) -> String {
        if self.color {
            format!("{}{}{}", code, text, RESET)
        } else {
            text.to_string()
        }
    }

    pub fn banner(&mut self, provider: &str, model: &str, mode: &str, cwd: &str) {
        let title = format!("Muse CLI — {} · {} · {}", provider, model, mode);
        let sub = format!("cwd: {}   /help for commands, Ctrl+D to exit", cwd);
        let w = title.chars().count().max(sub.chars().count()) + 2;
        let line = "─".repeat(w);
        println!("{}", self.c(ACCENT, &format!("╭{}╮", line)));
        println!(
            "{}",
            self.c(ACCENT, &format!("│ {} │", pad(&title, w - 1)))
        );
        println!(
            "{}",
            self.c(ACCENT, &format!("│ {} │", pad(&sub, w - 1)))
        );
        println!("{}", self.c(ACCENT, &format!("╰{}╯", line)));
    }

    pub fn status_line(&mut self, provider: &str, model: &str, mode: &str, usage: &Json) {
        let pt = usage.get("prompt_tokens").and_then(|x| x.as_u64()).unwrap_or(0);
        let ct = usage
            .get("completion_tokens")
            .and_then(|x| x.as_u64())
            .unwrap_or(0);
        let mut line = format!("[{}] {}/{}", mode, provider, model);
        if pt > 0 || ct > 0 {
            line.push_str(&format!(" · tokens {}↑ {}↓", pt, ct));
        }
        println!("{}", self.c(DIM, &line));
    }

    pub fn note(&mut self, text: &str) {
        println!("· {}", text);
    }

    pub fn error(&mut self, text: &str) {
        eprintln!("{}", self.c(RED, &format!("error: {}", text)));
    }

    pub fn stream_token(&mut self, token: &str) {
        print!("{}", token);
        let _ = std::io::stdout().flush();
        self.streamed_open = true;
    }

    pub fn assistant_text(&mut self, text: &str, streamed: bool) {
        if streamed {
            if self.streamed_open {
                println!();
                self.streamed_open = false;
            }
            return;
        }
        println!("{}", render_markdown(text, self.color));
    }

    pub fn tool_call(&mut self, name: &str, args: &Json) {
        let summary = summarize_args(name, args);
        if self.color {
            println!(
                "{} {} {}",
                self.c(ACCENT, "⚙"),
                self.c(&format!("{}{}", BOLD, ACCENT), name),
                summary
            );
        } else {
            println!("⚙ {} {}", name, summary);
        }
    }

    pub fn tool_result(&mut self, _name: &str, result: &str, denied: bool) {
        let preview = preview(result, 300);
        let text = format!("  ↳ {}", preview);
        if denied {
            println!("{}", self.c(YELLOW, &text));
        } else if result.starts_with("error:") {
            println!("{}", self.c(RED, &text));
        } else {
            println!("{}", self.c(DIM, &text));
        }
    }

    pub fn todos(&mut self, items: &[Json]) {
        if items.is_empty() {
            return;
        }
        for it in items {
            let status = json_str(it, "status");
            let (mark, style) = match status.as_str() {
                "done" => ("[x]", GREEN),
                "in_progress" => ("[~]", YELLOW),
                _ => ("[ ]", DIM),
            };
            println!("{} {}", self.c(style, mark), json_str(it, "text"));
        }
    }

    /// Returns "y" | "a" | "n".
    pub fn approve(&mut self, _tool: &str, what: &str) -> String {
        println!("{}", self.c(YELLOW, &format!("⚠ {}", what)));
        print!("Allow? [y]es / [a]lways / [n]o: ");
        let _ = std::io::stdout().flush();
        let mut line = String::new();
        if std::io::stdin().read_line(&mut line).is_err() {
            return "n".into();
        }
        match line.trim().to_lowercase().as_str() {
            "y" | "yes" => "y".into(),
            "a" | "always" => "a".into(),
            _ => "n".into(),
        }
    }

    pub fn ask(&mut self, question: &str) -> String {
        println!("{}", self.c(ACCENT, &format!("? {}", question)));
        print!("> ");
        let _ = std::io::stdout().flush();
        let mut line = String::new();
        let _ = std::io::stdin().read_line(&mut line);
        line.trim().to_string()
    }
}

fn pad(s: &str, width: usize) -> String {
    let n = s.chars().count();
    if n >= width {
        s.to_string()
    } else {
        format!("{}{}", s, " ".repeat(width - n))
    }
}

fn preview(result: &str, limit: usize) -> String {
    let first = result.lines().next().unwrap_or("").trim();
    let rest_nonempty = result.lines().skip(1).any(|l| !l.trim().is_empty());
    let mut p: String = first.chars().take(limit).collect();
    if first.chars().count() > limit {
        p.push('…');
    }
    if rest_nonempty {
        let second = result
            .lines()
            .nth(1)
            .map(|l| l.trim())
            .unwrap_or("");
        if !second.is_empty() {
            let extra: String = second.chars().take(120).collect();
            p = format!("{} {}", p, extra);
        }
    }
    p
}

pub fn summarize_args(name: &str, args: &Json) -> String {
    match name {
        "bash" => {
            let cmd = json_str(args, "command");
            format!("$ {}", cmd.chars().take(120).collect::<String>())
        }
        "read" | "write" | "edit" | "list" => json_str(args, "path"),
        "grep" => {
            let pat = json_str(args, "pattern");
            let path = json_str(args, "path");
            if path.is_empty() {
                format!("'{}'", pat)
            } else {
                format!("'{}' in {}", pat, path)
            }
        }
        "glob" => json_str(args, "pattern"),
        "fetch" => json_str(args, "url"),
        "http" => {
            let m = json_str(args, "method");
            let u = json_str(args, "url");
            let svc = json_str(args, "service");
            if svc.is_empty() {
                format!("{} {}", m, u)
            } else {
                format!("{} {} (service {})", m, u, svc)
            }
        }
        "todo" => {
            let n = args
                .get("items")
                .and_then(|x| x.as_array())
                .map(|a| a.len())
                .unwrap_or(0);
            format!("{} item(s)", n)
        }
        "ask" => json_str(args, "question").chars().take(120).collect(),
        _ => String::new(),
    }
}

/// Light markdown: headers bold, **bold**, `code` dim, fences kept verbatim.
pub fn render_markdown(text: &str, color: bool) -> String {
    if !color {
        return text.to_string();
    }
    let mut out: Vec<String> = Vec::new();
    let mut in_fence = false;
    for line in text.lines() {
        if line.trim_start().starts_with("```") {
            in_fence = !in_fence;
            out.push(format!("{}{}{}", DIM, line, RESET));
            continue;
        }
        if in_fence {
            out.push(line.to_string());
            continue;
        }
        let mut l = line.to_string();
        if l.starts_with("# ") || l.starts_with("## ") || l.starts_with("### ") {
            l = format!("{}{}{}", BOLD, l.trim_start_matches('#').trim(), RESET);
            out.push(l);
            continue;
        }
        // bold **...**
        loop {
            if let Some(start) = l.find("**") {
                if let Some(end_rel) = l[start + 2..].find("**") {
                    let end = start + 2 + end_rel;
                    let inner = l[start + 2..end].to_string();
                    l = format!(
                        "{}{}{}{}{}",
                        &l[..start],
                        BOLD,
                        inner,
                        RESET,
                        &l[end + 2..]
                    );
                    continue;
                }
            }
            break;
        }
        out.push(l);
    }
    out.join("\n")
}
