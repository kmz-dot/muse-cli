//! muse-cli entry point: interactive agent, one-shot runs, auth, config.
mod agent;
mod bridge;
mod config;
mod providers;
mod tools;
mod ui;

use agent::Agent;
use bridge::{BridgeClient, BridgeEvent};
use clap::{Parser, Subcommand};
use config::{config_path, load_config, save_config, Config};
use providers::ChatClient;
use std::io::IsTerminal;
use ui::Ui;

const HELP: &str = "commands:
  /help              this help
  /plan /build /orchestrated
                     switch mode (plan = read-only, build = can change things,
                     orchestrated = RopeaH plans, local model executes; bridge only)
  /model [id]        show or set the model
  /provider [name]   show or set the provider (muse, 9router, custom...)
  /models            list models from the current provider
  /clear             start a fresh conversation (new session)
  /sessions          list saved sessions
  /resume <id>       resume a saved session
  /usage             token usage this session
  /exit              quit
Anything else is sent to the agent as a task.";

#[derive(Parser)]
#[command(name = "muse", version, about = "Muse CLI — terminal agent")]
struct Cli {
    /// provider name (muse, 9router, ropeah, ...)
    #[arg(long)]
    provider: Option<String>,
    /// model id
    #[arg(long)]
    model: Option<String>,
    /// agent mode: build, plan, orchestrated
    #[arg(long, value_parser = ["build", "plan", "orchestrated"])]
    mode: Option<String>,
    /// auto-approve permission prompts
    #[arg(long)]
    yes: bool,
    /// resume the most recent session
    #[arg(long = "continue")]
    cont: bool,
    /// resume a session by id
    #[arg(long)]
    session: Option<String>,
    /// plain output (no colors)
    #[arg(long)]
    plain: bool,
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// run one task and exit
    Run {
        /// the task
        task: Vec<String>,
    },
    /// set up a provider API key
    Auth,
    /// list models for the current provider
    Models,
    /// list saved sessions
    Sessions,
    /// reattach to a bridge (RopeaH) task
    Attach { task_id: String },
    /// show or set config values
    Config {
        action: Option<String>,
        key: Option<String>,
        value: Option<String>,
    },
}

fn main() {
    let cli = Cli::parse();
    let mut cfg = load_config();
    if let Some(p) = &cli.provider {
        cfg.provider = p.clone();
    }
    if let Some(m) = &cli.model {
        cfg.model = m.clone();
    }
    if let Some(m) = &cli.mode {
        cfg.mode = m.clone();
    }
    let mut ui = Ui::new(cli.plain);
    let code = match &cli.cmd {
        Some(Cmd::Auth) => cmd_auth(&mut cfg, &mut ui),
        Some(Cmd::Models) => cmd_models(&cfg, &mut ui),
        Some(Cmd::Sessions) => cmd_sessions(),
        Some(Cmd::Attach { task_id }) => cmd_attach(&cfg, &mut ui, task_id),
        Some(Cmd::Config { action, key, value }) => {
            cmd_config(&mut cfg, &mut ui, action.as_deref(), key.as_deref(), value.as_deref())
        }
        _ => run_agent(&cli, cfg, &mut ui),
    };
    std::process::exit(code);
}

fn run_agent(cli: &Cli, cfg: Config, ui: &mut Ui) -> i32 {
    if !cfg.providers.contains_key(&cfg.provider) {
        ui.error(&format!(
            "unknown provider '{}'. Known: {}",
            cfg.provider,
            cfg.providers.keys().cloned().collect::<Vec<_>>().join(", ")
        ));
        return 2;
    }
    if cfg.mode == "orchestrated" && cfg.active_provider().kind != "bridge" {
        ui.error("orchestrated mode needs the ropeah bridge: muse --provider ropeah --mode orchestrated");
        return 2;
    }
    let is_run = matches!(cli.cmd, Some(Cmd::Run { .. }));
    let interactive = !is_run && std::io::stdin().is_terminal();
    let cwd = std::env::current_dir()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|_| ".".into());
    let mut agent = Agent::new(cfg, cwd, cli.yes, interactive);
    if cli.cont || cli.session.is_some() {
        let sid = if let Some(s) = &cli.session {
            s.clone()
        } else {
            Agent::list_sessions()
                .first()
                .map(|s| config::json_str(s, "id"))
                .unwrap_or_default()
        };
        if !sid.is_empty() && agent.load_session(&sid) {
            ui.note(&format!("resumed session {}", agent.session_id));
        } else if cli.session.is_some() {
            ui.error(&format!("session not found: {}", sid));
            return 1;
        }
    }
    match &cli.cmd {
        Some(Cmd::Run { task }) => {
            let text = task.join(" ");
            match agent.run_turn(ui, &text) {
                Ok(_) => 0,
                Err(e) => {
                    ui.error(&e);
                    if e.contains("401") {
                        ui.note("401 usually means a missing/invalid key — run `muse auth`");
                    }
                    1
                }
            }
        }
        _ => repl(&mut agent, ui),
    }
}

fn repl(agent: &mut Agent, ui: &mut Ui) -> i32 {
    let model = {
        let m = agent.cfg.active_model();
        if m.is_empty() {
            "(unset)".to_string()
        } else {
            m
        }
    };
    ui.banner(&agent.cfg.provider, &model, &agent.mode, &agent.cwd);
    let mut editor = match rustyline::DefaultEditor::new() {
        Ok(e) => e,
        Err(_) => return 1,
    };
    loop {
        let prompt = format!("muse[{}]> ", agent.mode);
        match editor.readline(&prompt) {
            Ok(line) => {
                let line = line.trim().to_string();
                if line.is_empty() {
                    continue;
                }
                let _ = editor.add_history_entry(line.as_str());
                if line.starts_with('/') {
                    if handle_slash(agent, ui, &line) {
                        break;
                    }
                    continue;
                }
                match agent.run_turn(ui, &line) {
                    Ok(_) => {
                        let usage = agent.total_usage.clone();
                        ui.status_line(
                            &agent.cfg.provider,
                            &agent.cfg.active_model(),
                            &agent.mode,
                            &usage,
                        );
                    }
                    Err(e) => {
                        ui.error(&e);
                        if e.contains("401") {
                            ui.note("401 usually means a missing/invalid key — run `muse auth`");
                        }
                    }
                }
            }
            Err(rustyline::error::ReadlineError::Interrupted) => {
                ui.note("interrupted — session saved; keep typing or /exit");
                agent.save_session();
            }
            Err(rustyline::error::ReadlineError::Eof) => break,
            Err(_) => break,
        }
    }
    agent.save_session();
    ui.note(&format!("session {} saved", agent.session_id));
    0
}

/// Returns true when the REPL should exit.
fn handle_slash(agent: &mut Agent, ui: &mut Ui, line: &str) -> bool {
    let mut parts = line.splitn(2, ' ');
    let cmd = parts.next().unwrap_or("");
    let arg = parts.next().unwrap_or("").trim();
    match cmd {
        "/help" => println!("{}", HELP),
        "/exit" | "/quit" => return true,
        "/plan" => {
            agent.set_mode("plan");
            ui.note("plan mode: read-only exploration, ends with a plan");
        }
        "/build" => {
            agent.set_mode("build");
            ui.note("build mode: can edit files and run commands (risky ones ask first)");
        }
        "/orchestrated" => {
            if !agent.is_bridge() {
                ui.error("orchestrated mode needs the ropeah bridge (/provider ropeah first)");
            } else {
                agent.set_mode("orchestrated");
                ui.note("orchestrated mode: RopeaH plans/reviews, local model executes on this machine");
            }
        }
        "/model" => {
            if arg.is_empty() {
                ui.note(&format!(
                    "model: {} (provider {})",
                    agent.cfg.active_model(),
                    agent.cfg.provider
                ));
            } else {
                agent.cfg.model = arg.to_string();
                ui.note(&format!("model: {}", arg));
            }
        }
        "/provider" => {
            if arg.is_empty() {
                ui.note(&format!(
                    "provider: {} · known: {}",
                    agent.cfg.provider,
                    agent.cfg.providers.keys().cloned().collect::<Vec<_>>().join(", ")
                ));
            } else if !agent.cfg.providers.contains_key(arg) {
                ui.error(&format!(
                    "unknown provider '{}'. Known: {}",
                    arg,
                    agent.cfg.providers.keys().cloned().collect::<Vec<_>>().join(", ")
                ));
            } else {
                agent.set_provider(arg, None);
                ui.note(&format!(
                    "provider: {} · model: {}",
                    arg,
                    agent.cfg.active_model()
                ));
            }
        }
        "/models" => {
            cmd_models(&agent.cfg, ui);
        }
        "/clear" => {
            let cwd = agent.cwd.clone();
            let cfg = agent.cfg.clone();
            let yes = agent.yes;
            let interactive = agent.interactive;
            *agent = Agent::new(cfg, cwd, yes, interactive);
            ui.note("fresh conversation");
        }
        "/sessions" => {
            cmd_sessions();
        }
        "/resume" => {
            if arg.is_empty() {
                ui.error("usage: /resume <session-id> (see /sessions)");
            } else if agent.load_session(arg) {
                ui.note(&format!("resumed {}", agent.session_id));
            } else {
                ui.error(&format!("session not found: {}", arg));
            }
        }
        "/usage" => {
            let u = &agent.total_usage;
            ui.note(&format!(
                "tokens this session: {} prompt + {} completion",
                u.get("prompt_tokens").and_then(|x| x.as_u64()).unwrap_or(0),
                u.get("completion_tokens").and_then(|x| x.as_u64()).unwrap_or(0)
            ));
        }
        _ => ui.error(&format!("unknown command {} — /help lists commands", cmd)),
    }
    false
}

fn cmd_attach(cfg: &Config, ui: &mut Ui, task_id: &str) -> i32 {
    let p = cfg.active_provider();
    let client = BridgeClient::new(&p.ssh_cmd, &p.remote_dir);
    let mut result_text = String::new();
    let terminal = {
        let mut on_event = |ev: &BridgeEvent| match ev {
            BridgeEvent::Progress(p) => ui.note(p),
            BridgeEvent::Result(r) => result_text = r.clone(),
            _ => {}
        };
        client.stream(task_id, 1800, &mut on_event)
    };
    match terminal {
        BridgeEvent::Done(ok) => {
            if !result_text.is_empty() {
                ui.assistant_text(&result_text, false);
            }
            ui.note(&format!("task {}: {}", task_id, if ok { "done" } else { "failed/timeout" }));
            if ok {
                0
            } else {
                1
            }
        }
        BridgeEvent::NeedsInput(q) => {
            ui.note(&format!("RopeaH needs input: {}", q));
            0
        }
        BridgeEvent::LocalTask { instruction, .. } => {
            ui.note(&format!(
                "task {} is waiting on local execution (orchestrated): {}",
                task_id, instruction
            ));
            0
        }
        _ => 0,
    }
}

fn read_line_prompt(prompt: &str) -> String {
    print!("{}", prompt);
    use std::io::Write;
    let _ = std::io::stdout().flush();
    let mut line = String::new();
    let _ = std::io::stdin().read_line(&mut line);
    line.trim().to_string()
}

fn cmd_auth(cfg: &mut Config, ui: &mut Ui) -> i32 {
    println!("Set up a provider API key. Keys are stored in");
    println!("  {}  (chmod 600, never printed back)", config_path().display());
    let names: Vec<String> = cfg.providers.keys().cloned().collect();
    println!("providers: {}", names.join(", "));
    let name = {
        let n = read_line_prompt(&format!("provider [{}]: ", cfg.provider));
        if n.is_empty() {
            cfg.provider.clone()
        } else {
            n
        }
    };
    if !cfg.providers.contains_key(&name) {
        ui.error(&format!("unknown provider '{}'", name));
        return 1;
    }
    cfg.provider = name.clone();
    let p = cfg.active_provider();
    if p.kind == "bridge" {
        let client = BridgeClient::new(&p.ssh_cmd, &p.remote_dir);
        match &client.transport {
            bridge::Transport::Local(dir) => {
                println!(
                    "bridge provider: local queue at {} (this machine is the queue host)",
                    dir.display()
                );
            }
            bridge::Transport::Ssh(cmd) => {
                println!("bridge provider: tasks go to SG2 {} via SSH", p.remote_dir);
                println!("ssh command: {}", cmd);
            }
        }
        match client.ensure_dirs() {
            Ok(_) => println!("verified: bridge directories ready"),
            Err(e) => {
                ui.error(&format!("bridge check failed: {}", e));
                return 1;
            }
        }
        match save_config(cfg) {
            Ok(path) => println!("saved: {}", path.display()),
            Err(e) => {
                ui.error(&e);
                return 1;
            }
        }
        println!("RopeaH picks tasks up via a hook on his side (seconds). Try: muse run \"say hi\"");
        return 0;
    }
    if name == "muse" {
        println!("Get a Muse key at dev.meta.ai → Model API → API keys (shown once).");
    } else if name == "9router" {
        println!("Create a dedicated key in your 9Router dashboard (API Keys).");
    }
    let key = read_line_prompt("api key (input hidden when terminal supports it): ");
    if key.is_empty() {
        ui.error("no key entered");
        return 1;
    }
    if let Some(prov) = cfg.providers.get_mut(&name) {
        prov.api_key = key;
    }
    let path = match save_config(cfg) {
        Ok(p) => p,
        Err(e) => {
            ui.error(&e);
            return 1;
        }
    };
    println!("saved to {}", path.display());
    let p = cfg.active_provider();
    let client = ChatClient::new(&p.base_url, &p.key());
    match client.list_models() {
        Ok(models) => {
            println!(
                "verified: {} reachable, {} model(s) listed",
                p.base_url,
                models.len()
            );
            if !models.is_empty() {
                let shown: Vec<&String> = models.iter().take(12).collect();
                let joined = shown
                    .iter()
                    .map(|s| s.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                println!("  {}{}", joined, if models.len() > 12 { "…" } else { "" });
            }
        }
        Err(e) => {
            ui.error(&format!("could not verify ({}): {}", e.status, e.message));
            println!("key saved anyway; check the base URL/key and try `muse models`");
        }
    }
    0
}

fn cmd_models(cfg: &Config, ui: &mut Ui) -> i32 {
    let p = cfg.active_provider();
    if p.kind == "bridge" {
        println!("  RopeaH (Muse agent) *");
        println!("(bridge provider — the agent is RopeaH himself; no model list)");
        return 0;
    }
    let client = ChatClient::new(&p.base_url, &p.key());
    let models = match client.list_models() {
        Ok(m) => m,
        Err(e) => {
            ui.error(&format!("could not list models ({}): {}", e.status, e.message));
            if !p.models.is_empty() {
                println!("known models for this provider:");
                for m in &p.models {
                    println!("  {}", m);
                }
            }
            return 1;
        }
    };
    if models.is_empty() {
        println!("provider returned no models");
        return 0;
    }
    let current = cfg.active_model();
    for m in &models {
        let mark = if *m == current { " *" } else { "" };
        println!("  {}{}", m, mark);
    }
    println!("({} models · * = current)", models.len());
    println!("set with: muse config set model <id>");
    0
}

fn cmd_sessions() -> i32 {
    let sessions = Agent::list_sessions();
    if sessions.is_empty() {
        println!("no saved sessions yet");
        return 0;
    }
    for s in sessions.iter().take(20) {
        println!(
            "{}  {}  {}",
            config::json_str(s, "id"),
            config::json_str(s, "updated"),
            config::json_str(s, "title")
        );
    }
    println!("resume with: muse --session <id>  (or /resume <id> in chat)");
    0
}

fn cmd_config(
    cfg: &mut Config,
    ui: &mut Ui,
    action: Option<&str>,
    key: Option<&str>,
    value: Option<&str>,
) -> i32 {
    match action {
        Some("path") => {
            println!("{}", config_path().display());
            0
        }
        Some("set") => {
            let (key, value) = match (key, value) {
                (Some(k), Some(v)) => (k, v),
                _ => {
                    ui.error("usage: muse config set <provider|model|mode|max_turns> <value>");
                    return 1;
                }
            };
            match key {
                "provider" => cfg.provider = value.to_string(),
                "model" => cfg.model = value.to_string(),
                "mode" => {
                    if !["build", "plan", "orchestrated"].contains(&value) {
                        ui.error("mode must be build, plan or orchestrated");
                        return 1;
                    }
                    cfg.mode = value.to_string();
                }
                "max_turns" => match value.parse::<u32>() {
                    Ok(v) => cfg.max_turns = v,
                    Err(_) => {
                        ui.error("max_turns must be a number");
                        return 1;
                    }
                },
                "bridge.local_provider" => cfg.bridge_local_provider = value.to_string(),
                "bridge.local_model" => cfg.bridge_local_model = value.to_string(),
                _ => {
                    ui.error(&format!("unknown key '{}'", key));
                    return 1;
                }
            }
            match save_config(cfg) {
                Ok(path) => {
                    println!("saved: {}", path.display());
                    0
                }
                Err(e) => {
                    ui.error(&e);
                    1
                }
            }
        }
        _ => {
            let p = cfg.active_provider();
            println!("config file : {}", config_path().display());
            let loc = if p.base_url.is_empty() {
                "bridge via SG2".to_string()
            } else {
                p.base_url.clone()
            };
            println!("provider    : {} ({})", cfg.provider, loc);
            let model = cfg.active_model();
            println!(
                "model       : {}",
                if model.is_empty() { "(unset)".to_string() } else { model }
            );
            println!("mode        : {}", cfg.mode);
            println!("max_turns   : {}", cfg.max_turns);
            if p.kind == "bridge" {
                let client = BridgeClient::new(&p.ssh_cmd, &p.remote_dir);
                match &client.transport {
                    bridge::Transport::Local(dir) => {
                        println!(
                            "bridge      : local queue at {} (this machine is the queue host)",
                            dir.display()
                        );
                    }
                    bridge::Transport::Ssh(cmd) => {
                        println!("bridge ssh  : {}", cmd);
                        println!("bridge dir  : {} (on SG2)", p.remote_dir);
                    }
                }
                println!("local model : {}/{}", cfg.bridge_local_provider, cfg.bridge_local_model);
            } else {
                println!(
                    "api key     : {}",
                    if p.key().is_empty() {
                        "MISSING — run `muse auth`"
                    } else {
                        "set"
                    }
                );
            }
            println!(
                "providers   : {}",
                cfg.providers.keys().cloned().collect::<Vec<_>>().join(", ")
            );
            if !cfg.services.is_empty() {
                println!(
                    "services    : {}",
                    cfg.services.keys().cloned().collect::<Vec<_>>().join(", ")
                );
            }
            0
        }
    }
}
