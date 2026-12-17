//! OpenAI-compatible chat client: streaming SSE, native tool calls,
//! text-protocol fallback parsing, proxy-aware HTTP agent.
use serde_json::{json, Value as Json};
use std::io::{BufRead, BufReader};
use std::net::IpAddr;
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: String, // raw JSON string
}

impl ToolCall {
    pub fn args(&self) -> Json {
        serde_json::from_str(&self.arguments).unwrap_or_else(|_| json!({}))
    }
}

#[derive(Debug, Clone, Default)]
pub struct AssistantTurn {
    pub content: String,
    pub tool_calls: Vec<ToolCall>,
    pub raw_message: Json,
    pub usage: Json,
    pub finish_reason: String,
}

#[derive(Debug, Clone)]
pub struct ApiError {
    pub status: u16,
    pub message: String,
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "API error {}: {}", self.status, self.message)
    }
}
impl std::error::Error for ApiError {}

fn is_local_host(host: &str) -> bool {
    let host = host.trim_matches(|c| c == '[' || c == ']').to_lowercase();
    if host.is_empty() || host == "localhost" || host.ends_with(".local") || !host.contains('.') {
        return true;
    }
    if let Ok(ip) = host.parse::<IpAddr>() {
        return match ip {
            IpAddr::V4(v4) => {
                v4.is_loopback() || v4.is_private() || v4.is_link_local() || v4.is_unspecified()
            }
            IpAddr::V6(v6) => {
                v6.is_loopback()
                    || v6.is_unspecified()
                    || v6.is_unique_local()
                    || v6.is_unicast_link_local()
            }
        };
    }
    false
}

fn no_proxy_match(host: &str) -> bool {
    let host = host.trim_matches(|c| c == '[' || c == ']').to_lowercase();
    let raw = std::env::var("NO_PROXY")
        .or_else(|_| std::env::var("no_proxy"))
        .unwrap_or_default();
    for entry in raw.split(',') {
        let entry = entry.trim().trim_matches(|c| c == '[' || c == ']').to_lowercase();
        if !entry.is_empty() && (host == entry || host.ends_with(&format!(".{}", entry)) || host.ends_with(&entry)) {
            return true;
        }
    }
    false
}

fn host_of(url: &str) -> String {
    let rest = url.split("://").nth(1).unwrap_or(url);
    let authority = rest.split('/').next().unwrap_or("");
    let authority = authority.rsplit('@').next().unwrap_or(authority);
    if authority.starts_with('[') {
        authority
            .split(']')
            .next()
            .unwrap_or("")
            .trim_start_matches('[')
            .to_string()
    } else {
        authority.split(':').next().unwrap_or("").to_string()
    }
}

/// HTTP agent that never proxies local endpoints and honors proxy env for
/// public ones (mirrors the Python make_http_client behavior).
pub fn make_agent(url: &str, timeout_secs: u64) -> ureq::Agent {
    let host = host_of(url);
    let mut builder = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(timeout_secs))
        .redirects(5);
    if !is_local_host(&host) && !no_proxy_match(&host) {
        let proxy = std::env::var("HTTPS_PROXY")
            .or_else(|_| std::env::var("https_proxy"))
            .or_else(|_| std::env::var("HTTP_PROXY"))
            .or_else(|_| std::env::var("http_proxy"))
            .unwrap_or_default();
        if !proxy.is_empty() {
            if let Ok(p) = ureq::Proxy::new(&proxy) {
                builder = builder.proxy(p);
            }
        }
    }
    builder.build()
}

pub struct ChatClient {
    pub base_url: String,
    pub api_key: String,
    pub timeout: u64,
}

impl ChatClient {
    pub fn new(base_url: &str, api_key: &str) -> Self {
        ChatClient {
            base_url: base_url.trim_end_matches('/').to_string(),
            api_key: api_key.to_string(),
            timeout: 300,
        }
    }

    fn auth(&self, req: ureq::Request) -> ureq::Request {
        if self.api_key.is_empty() {
            req
        } else {
            req.set("Authorization", &format!("Bearer {}", self.api_key))
        }
    }

    pub fn list_models(&self) -> Result<Vec<String>, ApiError> {
        let agent = make_agent(&self.base_url, 30);
        let resp = self
            .auth(agent.get(&format!("{}/models", self.base_url)))
            .call();
        let body = read_body(resp, &self.base_url)?;
        let data: Json = parse_first_json(&body);
        let mut out = Vec::new();
        if let Some(arr) = data.get("data").and_then(|d| d.as_array()) {
            for m in arr {
                if let Some(id) = m.get("id").and_then(|x| x.as_str()) {
                    out.push(id.to_string());
                }
            }
        }
        Ok(out)
    }

    pub fn chat(
        &self,
        model: &str,
        messages: &[Json],
        tools: Option<&[Json]>,
        stream: bool,
        on_token: &mut dyn FnMut(&str),
    ) -> Result<AssistantTurn, ApiError> {
        let mut payload = json!({
            "model": model,
            "messages": messages,
        });
        if let Some(t) = tools {
            payload["tools"] = Json::Array(t.to_vec());
            payload["tool_choice"] = json!("auto");
        }
        if stream {
            payload["stream"] = json!(true);
            payload["stream_options"] = json!({"include_usage": true});
            match self.chat_stream(&payload, on_token) {
                Ok(turn) => return Ok(turn),
                Err(e) => {
                    // Fall back to non-streaming on transport-level stream failures,
                    // but surface real API errors (4xx) to the caller for tool fallback.
                    if e.status >= 400 && e.status < 500 {
                        return Err(e);
                    }
                }
            }
        }
        self.chat_once(&payload)
    }

    fn chat_once(&self, payload: &Json) -> Result<AssistantTurn, ApiError> {
        let agent = make_agent(&self.base_url, self.timeout);
        let resp = self
            .auth(agent.post(&format!("{}/chat/completions", self.base_url)))
            .set("Content-Type", "application/json")
            .send_string(&payload.to_string());
        let body = read_body(resp, &self.base_url)?;
        let data: Json = parse_first_json(&body);
        Ok(parse_completion(&data))
    }

    fn chat_stream(
        &self,
        payload: &Json,
        on_token: &mut dyn FnMut(&str),
    ) -> Result<AssistantTurn, ApiError> {
        let agent = make_agent(&self.base_url, self.timeout);
        let resp = self
            .auth(agent.post(&format!("{}/chat/completions", self.base_url)))
            .set("Content-Type", "application/json")
            .send_string(&payload.to_string());
        let resp = match resp {
            Ok(r) => r,
            Err(ureq::Error::Status(code, r)) => {
                let body = r.into_string().unwrap_or_default();
                return Err(ApiError {
                    status: code,
                    message: extract_error(&body),
                });
            }
            Err(e) => {
                return Err(ApiError {
                    status: 0,
                    message: format!("network error reaching {}: {}", self.base_url, e),
                })
            }
        };
        let reader = BufReader::new(resp.into_reader());
        let mut content = String::new();
        let mut calls: Vec<(String, String, String)> = Vec::new(); // id, name, args
        let mut usage = json!({});
        let mut finish = String::new();
        for line in reader.lines() {
            let line = match line {
                Ok(l) => l,
                Err(_) => break,
            };
            let line = line.trim();
            if !line.starts_with("data:") {
                continue;
            }
            let data = line[5..].trim();
            if data == "[DONE]" {
                break;
            }
            let chunk: Json = match serde_json::from_str(data) {
                Ok(c) => c,
                Err(_) => continue,
            };
            if let Some(u) = chunk.get("usage") {
                if !u.is_null() {
                    usage = u.clone();
                }
            }
            let choice = match chunk
                .get("choices")
                .and_then(|c| c.as_array())
                .and_then(|a| a.first())
            {
                Some(c) => c.clone(),
                None => continue,
            };
            if let Some(fr) = choice.get("finish_reason").and_then(|x| x.as_str()) {
                finish = fr.to_string();
            }
            let delta = choice.get("delta").cloned().unwrap_or_else(|| json!({}));
            if let Some(tok) = delta.get("content").and_then(|x| x.as_str()) {
                if !tok.is_empty() {
                    content.push_str(tok);
                    on_token(tok);
                }
            }
            if let Some(tcs) = delta.get("tool_calls").and_then(|x| x.as_array()) {
                for tc in tcs {
                    let idx = tc.get("index").and_then(|x| x.as_u64()).unwrap_or(0) as usize;
                    while calls.len() <= idx {
                        calls.push((String::new(), String::new(), String::new()));
                    }
                    if let Some(id) = tc.get("id").and_then(|x| x.as_str()) {
                        if !id.is_empty() {
                            calls[idx].0 = id.to_string();
                        }
                    }
                    if let Some(f) = tc.get("function") {
                        if let Some(name) = f.get("name").and_then(|x| x.as_str()) {
                            if !name.is_empty() {
                                calls[idx].1 = name.to_string();
                            }
                        }
                        if let Some(args) = f.get("arguments").and_then(|x| x.as_str()) {
                            calls[idx].2.push_str(args);
                        }
                    }
                }
            }
        }
        let tool_calls: Vec<ToolCall> = calls
            .into_iter()
            .enumerate()
            .filter(|(_, (_, name, _))| !name.is_empty())
            .map(|(i, (id, name, args))| ToolCall {
                id: if id.is_empty() {
                    format!("call_{}", i)
                } else {
                    id
                },
                name,
                arguments: if args.is_empty() { "{}".into() } else { args },
            })
            .collect();
        let raw = build_raw_message(&content, &tool_calls);
        Ok(AssistantTurn {
            content,
            tool_calls,
            raw_message: raw,
            usage,
            finish_reason: finish,
        })
    }
}

fn read_body(resp: Result<ureq::Response, ureq::Error>, base: &str) -> Result<String, ApiError> {
    match resp {
        Ok(r) => Ok(r.into_string().unwrap_or_default()),
        Err(ureq::Error::Status(code, r)) => {
            let body = r.into_string().unwrap_or_default();
            Err(ApiError {
                status: code,
                message: extract_error(&body),
            })
        }
        Err(e) => Err(ApiError {
            status: 0,
            message: format!("network error reaching {}: {}", base, e),
        }),
    }
}

/// Parse the first JSON value in a body (some gateways append SSE
/// terminators like "data: [DONE]" after the JSON object).
fn parse_first_json(body: &str) -> Json {
    let mut stream = serde_json::Deserializer::from_str(body).into_iter::<Json>();
    match stream.next() {
        Some(Ok(v)) => v,
        _ => json!({}),
    }
}

fn extract_error(body: &str) -> String {
    let v = parse_first_json(body);
    if !v.is_null() && v != json!({}) {
        if let Some(msg) = v
            .get("error")
            .and_then(|e| e.get("message"))
            .and_then(|m| m.as_str())
        {
            return msg.to_string();
        }
        if let Some(msg) = v.get("error").and_then(|e| e.as_str()) {
            return msg.to_string();
        }
        if let Some(msg) = v.get("message").and_then(|m| m.as_str()) {
            return msg.to_string();
        }
    }
    body.chars().take(300).collect()
}

fn build_raw_message(content: &str, tool_calls: &[ToolCall]) -> Json {
    let mut msg = json!({"role": "assistant"});
    if tool_calls.is_empty() {
        msg["content"] = json!(content);
    } else {
        msg["content"] = if content.is_empty() {
            Json::Null
        } else {
            json!(content)
        };
        msg["tool_calls"] = Json::Array(
            tool_calls
                .iter()
                .map(|tc| {
                    json!({
                        "id": tc.id,
                        "type": "function",
                        "function": {"name": tc.name, "arguments": tc.arguments}
                    })
                })
                .collect(),
        );
    }
    msg
}

fn parse_completion(data: &Json) -> AssistantTurn {
    let choice = data
        .get("choices")
        .and_then(|c| c.as_array())
        .and_then(|a| a.first())
        .cloned()
        .unwrap_or_else(|| json!({}));
    let msg = choice.get("message").cloned().unwrap_or_else(|| json!({}));
    let content = msg
        .get("content")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let mut tool_calls = Vec::new();
    if let Some(tcs) = msg.get("tool_calls").and_then(|x| x.as_array()) {
        for (i, tc) in tcs.iter().enumerate() {
            let f = tc.get("function").cloned().unwrap_or_else(|| json!({}));
            let name = f
                .get("name")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            if name.is_empty() {
                continue;
            }
            let arguments = match f.get("arguments") {
                Some(Json::String(s)) => s.clone(),
                Some(other) => other.to_string(),
                None => "{}".into(),
            };
            tool_calls.push(ToolCall {
                id: tc
                    .get("id")
                    .and_then(|x| x.as_str())
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| format!("call_{}", i)),
                name,
                arguments,
            });
        }
    }
    let raw = if msg.get("role").is_some() {
        msg.clone()
    } else {
        build_raw_message(&content, &tool_calls)
    };
    AssistantTurn {
        content,
        tool_calls,
        raw_message: raw,
        usage: data.get("usage").cloned().unwrap_or_else(|| json!({})),
        finish_reason: choice
            .get("finish_reason")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string(),
    }
}

/// Parse ```tool_call {"name": ..., "arguments": {...}}``` blocks (text protocol).
pub fn parse_text_tool_calls(content: &str) -> Vec<ToolCall> {
    let mut out = Vec::new();
    let mut rest = content;
    let mut i = 0;
    while let Some(start) = rest.find("```tool_call") {
        let after = &rest[start + "```tool_call".len()..];
        let end = after.find("```").unwrap_or(after.len());
        let block = after[..end].trim();
        if let Ok(v) = serde_json::from_str::<Json>(block) {
            if let Some(name) = v.get("name").and_then(|x| x.as_str()) {
                let args = v.get("arguments").cloned().unwrap_or_else(|| json!({}));
                out.push(ToolCall {
                    id: format!("call_{}", i),
                    name: name.to_string(),
                    arguments: args.to_string(),
                });
                i += 1;
            }
        }
        rest = &after[end..];
    }
    out
}

pub fn is_tool_rejection(e: &ApiError) -> bool {
    if ![400u16, 404, 422].contains(&e.status) {
        return false;
    }
    let m = e.message.to_lowercase();
    m.contains("tool") || m.contains("function")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_protocol_parsing() {
        let content = "Let me check.\n```tool_call\n{\"name\": \"bash\", \"arguments\": {\"command\": \"ls -la\"}}\n```\n";
        let calls = parse_text_tool_calls(content);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].name, "bash");
        assert_eq!(calls[0].args()["command"], "ls -la");
    }

    #[test]
    fn text_protocol_none() {
        assert!(parse_text_tool_calls("just a plain answer").is_empty());
    }

    #[test]
    fn rejection_detection() {
        assert!(is_tool_rejection(&ApiError {
            status: 400,
            message: "tools not supported".into()
        }));
        assert!(!is_tool_rejection(&ApiError {
            status: 401,
            message: "bad key".into()
        }));
        assert!(!is_tool_rejection(&ApiError {
            status: 400,
            message: "bad model".into()
        }));
    }
}
