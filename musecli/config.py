"""Configuration for muse-cli.

Config lives in ~/.config/muse-cli/config.toml (override with MUSE_CLI_HOME
for the data dir and MUSE_CLI_CONFIG for the file). API keys may live in the
config file (chmod 600) or in environment variables; env wins.

Providers are OpenAI-compatible chat-completions endpoints:
  - muse:    https://api.meta.ai/v1   (key: MODEL_API_KEY, from dev.meta.ai)
  - 9router: https://9router.kmztech.my/v1 (key: NINEROUTER_API_KEY)
  - custom:  any base_url + key you configure
"""
from __future__ import annotations

import os
import sys
from dataclasses import dataclass, field
from pathlib import Path

if sys.version_info >= (3, 11):
    import tomllib
else:  # pragma: no cover
    tomllib = None


def config_dir() -> Path:
    env = os.environ.get("MUSE_CLI_HOME")
    if env:
        return Path(env)
    xdg = os.environ.get("XDG_CONFIG_HOME")
    base = Path(xdg) if xdg else Path.home() / ".config"
    return base / "muse-cli"


def data_dir() -> Path:
    xdg = os.environ.get("XDG_DATA_HOME")
    base = Path(xdg) if xdg else Path.home() / ".local" / "share"
    return base / "muse-cli"


def config_path() -> Path:
    env = os.environ.get("MUSE_CLI_CONFIG")
    return Path(env) if env else config_dir() / "config.toml"


@dataclass
class Provider:
    name: str
    base_url: str
    api_key: str = ""
    api_key_env: str = ""
    default_model: str = ""
    models: list = field(default_factory=list)
    native_tools: bool = True
    kind: str = "chat"            # chat (model API) | bridge (RopeaH agent via SG2 queue)
    ssh_cmd: str = ""             # bridge: ssh command prefix, or "local:<dir>" for tests
    remote_dir: str = "~/muse-bridge"

    def key(self) -> str:
        if self.api_key_env and os.environ.get(self.api_key_env):
            return os.environ[self.api_key_env]
        return self.api_key


@dataclass
class Service:
    name: str
    base_url: str
    description: str = ""
    auth_env: str = ""       # env var holding a bearer token, if any
    auth_header: str = "Authorization"
    auth_prefix: str = "Bearer "


@dataclass
class Config:
    provider: str = "muse"
    model: str = ""
    mode: str = "build"          # build | plan | orchestrated (bridge only)
    max_turns: int = 60
    providers: dict = field(default_factory=dict)
    services: dict = field(default_factory=dict)
    bridge_local_provider: str = "9router"   # orchestrated mode: local tool-loop provider
    bridge_local_model: str = ""
    auto_approve: list = field(default_factory=list)  # tool names always allowed
    stream: bool = True

    def active_provider(self) -> Provider:
        p = self.providers.get(self.provider)
        if p is None:
            raise SystemExit(f"unknown provider '{self.provider}' (see: muse config)")
        return p

    def active_model(self) -> str:
        return self.model or self.active_provider().default_model


def builtin_providers() -> dict:
    return {
        "muse": Provider(
            name="muse",
            base_url="https://api.meta.ai/v1",
            api_key_env="MODEL_API_KEY",
            default_model="muse-spark-1.3",
            models=["muse-spark-1.3", "muse-wonder-1.0", "muse-spark"],
        ),
        "9router": Provider(
            name="9router",
            base_url="https://9router.kmztech.my/v1",
            api_key_env="NINEROUTER_API_KEY",
            default_model="",
            models=[],
        ),
        "ropeah": Provider(
            name="ropeah",
            base_url="",
            default_model="RopeaH (Muse agent)",
            models=["RopeaH (Muse agent)"],
            kind="bridge",
            ssh_cmd="",
            remote_dir="~/muse-bridge",
        ),
    }


def load_config() -> Config:
    cfg = Config(providers=builtin_providers())
    path = config_path()
    data = {}
    if path.exists() and tomllib is not None:
        try:
            with open(path, "rb") as f:
                data = tomllib.load(f)
        except Exception as exc:
            print(f"warning: could not parse {path}: {exc}", file=sys.stderr)
    if data:
        cfg.provider = data.get("provider", cfg.provider)
        cfg.model = data.get("model", cfg.model)
        cfg.mode = data.get("mode", cfg.mode)
        cfg.max_turns = int(data.get("max_turns", cfg.max_turns))
        cfg.stream = bool(data.get("stream", cfg.stream))
        cfg.auto_approve = list(data.get("auto_approve", []))
        bridge = data.get("bridge") or {}
        cfg.bridge_local_provider = bridge.get("local_provider", cfg.bridge_local_provider)
        cfg.bridge_local_model = bridge.get("local_model", cfg.bridge_local_model)
        for name, p in (data.get("providers") or {}).items():
            base = cfg.providers.get(name, Provider(name=name, base_url=""))
            base.base_url = p.get("base_url", base.base_url)
            base.api_key = p.get("api_key", base.api_key)
            base.api_key_env = p.get("api_key_env", base.api_key_env)
            base.default_model = p.get("default_model", base.default_model)
            base.models = list(p.get("models", base.models))
            base.native_tools = bool(p.get("native_tools", base.native_tools))
            base.kind = p.get("kind", base.kind)
            base.ssh_cmd = p.get("ssh_cmd", base.ssh_cmd)
            base.remote_dir = p.get("remote_dir", base.remote_dir)
            cfg.providers[name] = base
        for name, s in (data.get("services") or {}).items():
            cfg.services[name] = Service(
                name=name,
                base_url=s.get("base_url", ""),
                description=s.get("description", ""),
                auth_env=s.get("auth_env", ""),
                auth_header=s.get("auth_header", "Authorization"),
                auth_prefix=s.get("auth_prefix", "Bearer "),
            )
    # env overrides
    if os.environ.get("MUSE_PROVIDER"):
        cfg.provider = os.environ["MUSE_PROVIDER"]
    if os.environ.get("MUSE_MODEL"):
        cfg.model = os.environ["MUSE_MODEL"]
    if os.environ.get("MUSE_BASE_URL"):
        p = cfg.providers.get(cfg.provider)
        if p:
            p.base_url = os.environ["MUSE_BASE_URL"]
    if os.environ.get("MUSE_API_KEY"):
        p = cfg.providers.get(cfg.provider)
        if p:
            p.api_key = os.environ["MUSE_API_KEY"]
    if os.environ.get("MUSE_LOCAL_PROVIDER"):
        cfg.bridge_local_provider = os.environ["MUSE_LOCAL_PROVIDER"]
    if os.environ.get("MUSE_LOCAL_MODEL"):
        cfg.bridge_local_model = os.environ["MUSE_LOCAL_MODEL"]
    return cfg


def save_config(cfg: Config) -> Path:
    path = config_path()
    path.parent.mkdir(parents=True, exist_ok=True)
    lines = [
        "# muse-cli configuration",
        f'provider = "{cfg.provider}"',
        f'model = "{cfg.model}"',
        f'mode = "{cfg.mode}"',
        f"max_turns = {cfg.max_turns}",
        f"stream = {'true' if cfg.stream else 'false'}",
        "",
        "[bridge]",
        f'local_provider = "{cfg.bridge_local_provider}"',
    ]
    if cfg.bridge_local_model:
        lines.append(f'local_model = "{cfg.bridge_local_model}"')
    lines.append("")
    if cfg.auto_approve:
        joined = ", ".join(f'"{a}"' for a in cfg.auto_approve)
        lines.append(f"auto_approve = [{joined}]")
        lines.append("")
    builtins = builtin_providers()
    for name, p in cfg.providers.items():
        b = builtins.get(name)
        lines.append(f"[providers.{name}]")
        lines.append(f'base_url = "{p.base_url}"')
        if p.api_key:
            lines.append(f'api_key = "{p.api_key}"')
        if p.api_key_env:
            lines.append(f'api_key_env = "{p.api_key_env}"')
        if p.default_model:
            lines.append(f'default_model = "{p.default_model}"')
        if p.models:
            joined = ", ".join(f'"{m}"' for m in p.models)
            lines.append(f"models = [{joined}]")
        if b is None or p.native_tools != b.native_tools:
            lines.append(f"native_tools = {'true' if p.native_tools else 'false'}")
        if p.kind != "chat":
            lines.append(f'kind = "{p.kind}"')
        if p.ssh_cmd:
            lines.append(f'ssh_cmd = "{p.ssh_cmd}"')
        if p.remote_dir != "~/muse-bridge":
            lines.append(f'remote_dir = "{p.remote_dir}"')
        lines.append("")
    for name, s in cfg.services.items():
        lines.append(f"[services.{name}]")
        lines.append(f'base_url = "{s.base_url}"')
        if s.description:
            lines.append(f'description = "{s.description}"')
        if s.auth_env:
            lines.append(f'auth_env = "{s.auth_env}"')
        if s.auth_header != "Authorization":
            lines.append(f'auth_header = "{s.auth_header}"')
        if s.auth_prefix != "Bearer ":
            lines.append(f'auth_prefix = "{s.auth_prefix}"')
        lines.append("")
    path.write_text("\n".join(lines), encoding="utf-8")
    try:
        os.chmod(path, 0o600)
    except OSError:
        pass
    return path
