//! Configuration: TOML at ~/.config/muse-cli/config.toml (format-compatible
//! with the Python v1 so both binaries can share one config).
use serde_json::Value as Json;
use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Clone, Debug)]
pub struct Provider {
    pub name: String,
    pub base_url: String,
    pub api_key: String,
    pub api_key_env: String,
    pub default_model: String,
    pub models: Vec<String>,
    pub native_tools: bool,
    pub kind: String, // "chat" | "bridge"
    pub ssh_cmd: String,
    pub remote_dir: String,
}

impl Provider {
    pub fn key(&self) -> String {
        if !self.api_key.is_empty() {
            return self.api_key.clone();
        }
        if !self.api_key_env.is_empty() {
            if let Ok(v) = std::env::var(&self.api_key_env) {
                return v;
            }
        }
        String::new()
    }
}

#[derive(Clone, Debug)]
pub struct Service {
    pub name: String,
    pub base_url: String,
    pub description: String,
    pub auth_env: String,
    pub auth_header: String,
    pub auth_prefix: String,
}

#[derive(Clone, Debug)]
pub struct Config {
    pub provider: String,
    pub model: String,
    pub mode: String, // build | plan | orchestrated
    pub max_turns: u32,
    pub stream: bool,
    pub auto_approve: Vec<String>,
    pub providers: BTreeMap<String, Provider>,
    pub services: BTreeMap<String, Service>,
    pub bridge_local_provider: String,
    pub bridge_local_model: String,
}

impl Config {
    pub fn active_provider(&self) -> Provider {
        self.providers
            .get(&self.provider)
            .cloned()
            .unwrap_or_else(|| Provider {
                name: self.provider.clone(),
                base_url: String::new(),
                api_key: String::new(),
                api_key_env: String::new(),
                default_model: String::new(),
                models: vec![],
                native_tools: true,
                kind: "chat".into(),
                ssh_cmd: String::new(),
                remote_dir: "~/muse-bridge".into(),
            })
    }

    pub fn active_model(&self) -> String {
        if !self.model.is_empty() {
            return self.model.clone();
        }
        self.active_provider().default_model
    }
}

pub fn home_dir() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/".into()))
}

pub fn config_dir() -> PathBuf {
    if let Ok(env) = std::env::var("MUSE_CLI_HOME") {
        if !env.is_empty() {
            return PathBuf::from(env);
        }
    }
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        if !xdg.is_empty() {
            return PathBuf::from(xdg).join("muse-cli");
        }
    }
    home_dir().join(".config").join("muse-cli")
}

pub fn data_dir() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_DATA_HOME") {
        if !xdg.is_empty() {
            return PathBuf::from(xdg).join("muse-cli");
        }
    }
    home_dir().join(".local").join("share").join("muse-cli")
}

pub fn config_path() -> PathBuf {
    if let Ok(env) = std::env::var("MUSE_CLI_CONFIG") {
        if !env.is_empty() {
            return PathBuf::from(env);
        }
    }
    config_dir().join("config.toml")
}

fn builtin_providers() -> BTreeMap<String, Provider> {
    let mut m = BTreeMap::new();
    m.insert(
        "muse".into(),
        Provider {
            name: "muse".into(),
            base_url: "https://api.meta.ai/v1".into(),
            api_key: String::new(),
            api_key_env: "MODEL_API_KEY".into(),
            default_model: "muse-spark-1.3".into(),
            models: vec![
                "muse-spark-1.3".into(),
                "muse-wonder-1.0".into(),
                "muse-spark".into(),
            ],
            native_tools: true,
            kind: "chat".into(),
            ssh_cmd: String::new(),
            remote_dir: "~/muse-bridge".into(),
        },
    );
    m.insert(
        "9router".into(),
        Provider {
            name: "9router".into(),
            base_url: "https://9router.kmztech.my/v1".into(),
            api_key: String::new(),
            api_key_env: "NINEROUTER_API_KEY".into(),
            default_model: String::new(),
            models: vec![],
            native_tools: true,
            kind: "chat".into(),
            ssh_cmd: String::new(),
            remote_dir: "~/muse-bridge".into(),
        },
    );
    m.insert(
        "ropeah".into(),
        Provider {
            name: "ropeah".into(),
            base_url: String::new(),
            api_key: String::new(),
            api_key_env: String::new(),
            default_model: "RopeaH (Muse agent)".into(),
            models: vec!["RopeaH (Muse agent)".into()],
            native_tools: true,
            kind: "bridge".into(),
            ssh_cmd: String::new(),
            remote_dir: "~/muse-bridge".into(),
        },
    );
    m
}

fn s(v: &toml::Value, key: &str) -> Option<String> {
    v.get(key).and_then(|x| x.as_str()).map(|x| x.to_string())
}

pub fn load_config() -> Config {
    let mut cfg = Config {
        provider: "muse".into(),
        model: String::new(),
        mode: "build".into(),
        max_turns: 60,
        stream: true,
        auto_approve: vec![],
        providers: builtin_providers(),
        services: BTreeMap::new(),
        bridge_local_provider: "9router".into(),
        bridge_local_model: String::new(),
    };
    let path = config_path();
    if let Ok(text) = std::fs::read_to_string(&path) {
        match text.parse::<toml::Value>() {
            Ok(data) => {
                if let Some(v) = s(&data, "provider") {
                    cfg.provider = v;
                }
                if let Some(v) = s(&data, "model") {
                    cfg.model = v;
                }
                if let Some(v) = s(&data, "mode") {
                    cfg.mode = v;
                }
                if let Some(v) = data.get("max_turns").and_then(|x| x.as_integer()) {
                    cfg.max_turns = v as u32;
                }
                if let Some(v) = data.get("stream").and_then(|x| x.as_bool()) {
                    cfg.stream = v;
                }
                if let Some(arr) = data.get("auto_approve").and_then(|x| x.as_array()) {
                    cfg.auto_approve = arr
                        .iter()
                        .filter_map(|x| x.as_str().map(|y| y.to_string()))
                        .collect();
                }
                if let Some(bridge) = data.get("bridge") {
                    if let Some(v) = s(bridge, "local_provider") {
                        cfg.bridge_local_provider = v;
                    }
                    if let Some(v) = s(bridge, "local_model") {
                        cfg.bridge_local_model = v;
                    }
                }
                if let Some(provs) = data.get("providers").and_then(|x| x.as_table()) {
                    for (name, p) in provs {
                        let mut base = cfg.providers.get(name).cloned().unwrap_or(Provider {
                            name: name.clone(),
                            base_url: String::new(),
                            api_key: String::new(),
                            api_key_env: String::new(),
                            default_model: String::new(),
                            models: vec![],
                            native_tools: true,
                            kind: "chat".into(),
                            ssh_cmd: String::new(),
                            remote_dir: "~/muse-bridge".into(),
                        });
                        if let Some(v) = s(p, "base_url") {
                            base.base_url = v;
                        }
                        if let Some(v) = s(p, "api_key") {
                            base.api_key = v;
                        }
                        if let Some(v) = s(p, "api_key_env") {
                            base.api_key_env = v;
                        }
                        if let Some(v) = s(p, "default_model") {
                            base.default_model = v;
                        }
                        if let Some(arr) = p.get("models").and_then(|x| x.as_array()) {
                            base.models = arr
                                .iter()
                                .filter_map(|x| x.as_str().map(|y| y.to_string()))
                                .collect();
                        }
                        if let Some(v) = p.get("native_tools").and_then(|x| x.as_bool()) {
                            base.native_tools = v;
                        }
                        if let Some(v) = s(p, "kind") {
                            base.kind = v;
                        }
                        if let Some(v) = s(p, "ssh_cmd") {
                            base.ssh_cmd = v;
                        }
                        if let Some(v) = s(p, "remote_dir") {
                            base.remote_dir = v;
                        }
                        cfg.providers.insert(name.clone(), base);
                    }
                }
                if let Some(svcs) = data.get("services").and_then(|x| x.as_table()) {
                    for (name, sv) in svcs {
                        cfg.services.insert(
                            name.clone(),
                            Service {
                                name: name.clone(),
                                base_url: s(sv, "base_url").unwrap_or_default(),
                                description: s(sv, "description").unwrap_or_default(),
                                auth_env: s(sv, "auth_env").unwrap_or_default(),
                                auth_header: s(sv, "auth_header")
                                    .unwrap_or_else(|| "Authorization".into()),
                                auth_prefix: s(sv, "auth_prefix")
                                    .unwrap_or_else(|| "Bearer ".into()),
                            },
                        );
                    }
                }
            }
            Err(e) => {
                eprintln!("warning: could not parse {}: {}", path.display(), e);
            }
        }
    }
    // env overrides
    if let Ok(v) = std::env::var("MUSE_PROVIDER") {
        if !v.is_empty() {
            cfg.provider = v;
        }
    }
    if let Ok(v) = std::env::var("MUSE_MODEL") {
        if !v.is_empty() {
            cfg.model = v;
        }
    }
    if let Ok(v) = std::env::var("MUSE_BASE_URL") {
        if let Some(p) = cfg.providers.get_mut(&cfg.provider) {
            p.base_url = v;
        }
    }
    if let Ok(v) = std::env::var("MUSE_API_KEY") {
        if let Some(p) = cfg.providers.get_mut(&cfg.provider) {
            p.api_key = v;
        }
    }
    if let Ok(v) = std::env::var("MUSE_LOCAL_PROVIDER") {
        if !v.is_empty() {
            cfg.bridge_local_provider = v;
        }
    }
    if let Ok(v) = std::env::var("MUSE_LOCAL_MODEL") {
        if !v.is_empty() {
            cfg.bridge_local_model = v;
        }
    }
    cfg
}

fn toml_str(v: &str) -> String {
    format!("\"{}\"", v.replace('\\', "\\\\").replace('"', "\\\""))
}

pub fn save_config(cfg: &Config) -> Result<PathBuf, String> {
    let path = config_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let mut lines: Vec<String> = vec![
        "# muse-cli configuration".into(),
        format!("provider = {}", toml_str(&cfg.provider)),
        format!("model = {}", toml_str(&cfg.model)),
        format!("mode = {}", toml_str(&cfg.mode)),
        format!("max_turns = {}", cfg.max_turns),
        format!("stream = {}", if cfg.stream { "true" } else { "false" }),
        String::new(),
        "[bridge]".into(),
        format!("local_provider = {}", toml_str(&cfg.bridge_local_provider)),
    ];
    if !cfg.bridge_local_model.is_empty() {
        lines.push(format!("local_model = {}", toml_str(&cfg.bridge_local_model)));
    }
    lines.push(String::new());
    if !cfg.auto_approve.is_empty() {
        let joined = cfg
            .auto_approve
            .iter()
            .map(|a| toml_str(a))
            .collect::<Vec<_>>()
            .join(", ");
        lines.push(format!("auto_approve = [{}]", joined));
        lines.push(String::new());
    }
    let builtins = builtin_providers();
    for (name, p) in &cfg.providers {
        let b = builtins.get(name);
        lines.push(format!("[providers.{}]", name));
        lines.push(format!("base_url = {}", toml_str(&p.base_url)));
        if !p.api_key.is_empty() {
            lines.push(format!("api_key = {}", toml_str(&p.api_key)));
        }
        if !p.api_key_env.is_empty() {
            lines.push(format!("api_key_env = {}", toml_str(&p.api_key_env)));
        }
        if !p.default_model.is_empty() {
            lines.push(format!("default_model = {}", toml_str(&p.default_model)));
        }
        if !p.models.is_empty() {
            let joined = p
                .models
                .iter()
                .map(|m| toml_str(m))
                .collect::<Vec<_>>()
                .join(", ");
            lines.push(format!("models = [{}]", joined));
        }
        if b.map(|x| x.native_tools) != Some(p.native_tools) {
            lines.push(format!(
                "native_tools = {}",
                if p.native_tools { "true" } else { "false" }
            ));
        }
        if p.kind != "chat" {
            lines.push(format!("kind = {}", toml_str(&p.kind)));
        }
        if !p.ssh_cmd.is_empty() {
            lines.push(format!("ssh_cmd = {}", toml_str(&p.ssh_cmd)));
        }
        if p.remote_dir != "~/muse-bridge" {
            lines.push(format!("remote_dir = {}", toml_str(&p.remote_dir)));
        }
        lines.push(String::new());
    }
    for (name, sv) in &cfg.services {
        lines.push(format!("[services.{}]", name));
        lines.push(format!("base_url = {}", toml_str(&sv.base_url)));
        if !sv.description.is_empty() {
            lines.push(format!("description = {}", toml_str(&sv.description)));
        }
        if !sv.auth_env.is_empty() {
            lines.push(format!("auth_env = {}", toml_str(&sv.auth_env)));
        }
        if sv.auth_header != "Authorization" {
            lines.push(format!("auth_header = {}", toml_str(&sv.auth_header)));
        }
        if sv.auth_prefix != "Bearer " {
            lines.push(format!("auth_prefix = {}", toml_str(&sv.auth_prefix)));
        }
        lines.push(String::new());
    }
    std::fs::write(&path, lines.join("\n")).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(path)
}

/// Small helpers shared across modules.
pub fn json_str(v: &Json, key: &str) -> String {
    v.get(key)
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string()
}

pub fn random_hex(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        use std::io::Read;
        let _ = f.read_exact(&mut buf);
    } else {
        let t = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        for (i, b) in buf.iter_mut().enumerate() {
            *b = ((t >> (i % 16 * 4)) & 0xff) as u8;
        }
    }
    buf.iter().map(|b| format!("{:02x}", b)).collect()
}

/// (year, month, day, hour, min, sec) in UTC from epoch seconds.
pub fn civil_utc(epoch_secs: i64) -> (i64, u32, u32, u32, u32, u32) {
    let days = epoch_secs.div_euclid(86400);
    let secs = epoch_secs.rem_euclid(86400);
    let (h, mi, sec) = ((secs / 3600) as u32, ((secs % 3600) / 60) as u32, (secs % 60) as u32);
    // civil-from-days (Howard Hinnant's algorithm)
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = if m <= 2 { y + 1 } else { y };
    (y, m, d, h, mi, sec)
}

pub fn now_epoch() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn session_stamp() -> String {
    let (y, m, d, h, mi, s) = civil_utc(now_epoch());
    format!("{:04}{:02}{:02}-{:02}{:02}{:02}", y, m, d, h, mi, s)
}

pub fn today_string() -> String {
    // Prefer local date via `date`, fall back to UTC.
    if let Ok(out) = std::process::Command::new("date").arg("+%Y-%m-%d").output() {
        let t = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if t.len() == 10 {
            return t;
        }
    }
    let (y, m, d, _, _, _) = civil_utc(now_epoch());
    format!("{:04}-{:02}-{:02}", y, m, d)
}
