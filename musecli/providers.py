"""OpenAI-compatible chat client (works for Muse API, 9Router, any custom)."""
from __future__ import annotations

import ipaddress
import json
import os
import re
from dataclasses import dataclass, field
from urllib.parse import urlparse

import httpx


def _is_local_host(host: str) -> bool:
    host = (host or "").strip("[]").lower()
    if not host or host == "localhost" or host.endswith(".local") or "." not in host:
        return True
    try:
        ip = ipaddress.ip_address(host)
        return ip.is_private or ip.is_loopback or ip.is_link_local
    except ValueError:
        return False


def _no_proxy_match(host: str) -> bool:
    host = (host or "").strip("[]").lower()
    for entry in (os.environ.get("NO_PROXY") or os.environ.get("no_proxy") or "").split(","):
        entry = entry.strip().strip("[]").lower()
        if entry and (host == entry or host.endswith("." + entry) or host.endswith(entry)):
            return True
    return False


def make_http_client(url: str, timeout: float = 60.0) -> httpx.Client:
    """httpx client that survives odd proxy envs (e.g. bare IPv6 in NO_PROXY,
    which crashes httpx's pattern parser) and never proxies local endpoints."""
    host = urlparse(url).hostname or ""
    if _is_local_host(host) or _no_proxy_match(host):
        return httpx.Client(timeout=timeout, trust_env=False, follow_redirects=True)
    try:
        return httpx.Client(timeout=timeout, follow_redirects=True)
    except Exception:
        proxy = (os.environ.get("HTTPS_PROXY") or os.environ.get("https_proxy")
                 or os.environ.get("HTTP_PROXY") or os.environ.get("http_proxy"))
        if proxy:
            return httpx.Client(timeout=timeout, trust_env=False, proxy=proxy,
                                follow_redirects=True)
        return httpx.Client(timeout=timeout, trust_env=False, follow_redirects=True)


class APIError(Exception):
    def __init__(self, status: int, message: str):
        super().__init__(message)
        self.status = status
        self.message = message


@dataclass
class ToolCall:
    id: str
    name: str
    arguments: str  # JSON string

    def args(self) -> dict:
        try:
            v = json.loads(self.arguments or "{}")
            return v if isinstance(v, dict) else {"value": v}
        except json.JSONDecodeError:
            return {}


@dataclass
class AssistantTurn:
    content: str = ""
    tool_calls: list = field(default_factory=list)
    finish_reason: str = ""
    usage: dict = field(default_factory=dict)
    raw_message: dict = field(default_factory=dict)


class ChatClient:
    def __init__(self, base_url: str, api_key: str, timeout: float = 300.0):
        self.base_url = base_url.rstrip("/")
        self.api_key = api_key
        self.timeout = timeout

    def _headers(self) -> dict:
        h = {"Content-Type": "application/json"}
        if self.api_key:
            h["Authorization"] = f"Bearer {self.api_key}"
        return h

    def list_models(self) -> list:
        try:
            with make_http_client(self.base_url, timeout=30.0) as c:
                r = c.get(f"{self.base_url}/models", headers=self._headers())
        except httpx.HTTPError as exc:
            raise APIError(0, f"network error reaching {self.base_url}: {exc}") from exc
        if r.status_code != 200:
            raise APIError(r.status_code, _err_text(r))
        data = _first_json(r.text)
        items = data.get("data") or data.get("models") or []
        out = []
        for it in items:
            if isinstance(it, dict):
                out.append(it.get("id") or it.get("name") or "")
            else:
                out.append(str(it))
        return [m for m in out if m]

    def chat(self, model: str, messages: list, tools: list | None = None,
             stream: bool = True, on_token=None, extra: dict | None = None) -> AssistantTurn:
        payload = {"model": model, "messages": messages}
        if tools:
            payload["tools"] = tools
            payload["tool_choice"] = "auto"
        if extra:
            payload.update(extra)
        if stream:
            return self._chat_stream(payload, on_token)
        return self._chat_once(payload)

    # ---------- non-streaming ----------
    def _chat_once(self, payload: dict) -> AssistantTurn:
        try:
            with make_http_client(self.base_url, timeout=self.timeout) as c:
                r = c.post(f"{self.base_url}/chat/completions",
                           headers=self._headers(), json=payload)
        except httpx.HTTPError as exc:
            raise APIError(0, f"network error reaching {self.base_url}: {exc}") from exc
        if r.status_code != 200:
            raise APIError(r.status_code, _err_text(r))
        data = _first_json(r.text)
        choice = (data.get("choices") or [{}])[0]
        msg = choice.get("message") or {}
        calls = []
        for tc in msg.get("tool_calls") or []:
            fn = tc.get("function") or {}
            calls.append(ToolCall(id=tc.get("id") or _gen_id(),
                                  name=fn.get("name") or "",
                                  arguments=fn.get("arguments") or "{}"))
        return AssistantTurn(content=msg.get("content") or "",
                             tool_calls=calls,
                             finish_reason=choice.get("finish_reason") or "",
                             usage=data.get("usage") or {},
                             raw_message=msg)

    # ---------- streaming ----------
    def _chat_stream(self, payload: dict, on_token=None) -> AssistantTurn:
        payload = dict(payload, stream=True)
        content_parts: list = []
        calls_by_idx: dict = {}
        finish = ""
        usage: dict = {}
        try:
            with make_http_client(self.base_url, timeout=self.timeout) as c:
                with c.stream("POST", f"{self.base_url}/chat/completions",
                              headers=self._headers(), json=payload) as r:
                    if r.status_code != 200:
                        body = r.read().decode("utf-8", "replace")
                        raise APIError(r.status_code, body[:800])
                    for line in r.iter_lines():
                        if not line or not line.startswith("data:"):
                            continue
                        chunk = line[5:].strip()
                        if chunk == "[DONE]":
                            break
                        try:
                            data = json.loads(chunk)
                        except json.JSONDecodeError:
                            continue
                        if data.get("usage"):
                            usage = data["usage"]
                        for choice in data.get("choices") or []:
                            if choice.get("finish_reason"):
                                finish = choice["finish_reason"]
                            delta = choice.get("delta") or choice.get("message") or {}
                            text = delta.get("content") or ""
                            if text:
                                content_parts.append(text)
                                if on_token:
                                    on_token(text)
                            for tc in delta.get("tool_calls") or []:
                                idx = tc.get("index", 0)
                                cur = calls_by_idx.setdefault(
                                    idx, {"id": "", "name": "", "arguments": ""})
                                if tc.get("id"):
                                    cur["id"] = tc["id"]
                                fn = tc.get("function") or {}
                                if fn.get("name"):
                                    cur["name"] += fn["name"]
                                if fn.get("arguments"):
                                    cur["arguments"] += fn["arguments"]
        except httpx.HTTPError as exc:
            raise APIError(0, f"network error: {exc}") from exc
        calls = [ToolCall(id=v["id"] or _gen_id(), name=v["name"],
                          arguments=v["arguments"] or "{}")
                 for _, v in sorted(calls_by_idx.items()) if v["name"]]
        content = "".join(content_parts)
        raw = {"role": "assistant", "content": content or None}
        if calls:
            raw["tool_calls"] = [
                {"id": c.id, "type": "function",
                 "function": {"name": c.name, "arguments": c.arguments}}
                for c in calls
            ]
        return AssistantTurn(content=content, tool_calls=calls,
                             finish_reason=finish, usage=usage, raw_message=raw)


def _first_json(text: str) -> dict:
    """Parse the first JSON object in a body (some gateways append SSE
    terminators like 'data: [DONE]' after the JSON)."""
    try:
        obj, _ = json.JSONDecoder().raw_decode(text.lstrip())
        return obj if isinstance(obj, dict) else {}
    except Exception:
        return {}


def _err_text(r: httpx.Response) -> str:
    try:
        data = _first_json(r.text)
        err = data.get("error")
        if isinstance(err, dict):
            return err.get("message") or json.dumps(err)[:800]
        if isinstance(err, str):
            return err
        return json.dumps(data)[:800]
    except Exception:
        return r.text[:800]


_counter = [0]


def _gen_id() -> str:
    _counter[0] += 1
    return f"call_{_counter[0]}"


# ---------- text-protocol fallback (models without native tool calls) ----------
_TOOL_BLOCK = re.compile(r"```tool_call\s*\n(.*?)```", re.DOTALL)


def parse_text_tool_calls(content: str) -> tuple:
    """Extract ```tool_call {"name": ..., "arguments": {...}}``` blocks.

    Returns (cleaned_content, [ToolCall...]).
    """
    calls = []

    def repl(m):
        try:
            obj = json.loads(m.group(1).strip())
            name = obj.get("name") or ""
            args = obj.get("arguments") or {}
            if name:
                calls.append(ToolCall(id=_gen_id(), name=name,
                                      arguments=json.dumps(args)))
        except json.JSONDecodeError:
            pass
        return ""

    cleaned = _TOOL_BLOCK.sub(repl, content).strip()
    return cleaned, calls
