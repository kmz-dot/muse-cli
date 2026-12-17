"""Mock OpenAI-compatible server for testing muse-cli without a real API key.

Scripted behavior:
- "create hello"  -> write hello.txt, then bash cat it, then final answer
- "delete stuff"  -> bash rm -rf /tmp/muse-test-target (risky: must prompt)
- "edit the file" -> write tool call (plan mode must deny it)
- "call service"  -> http POST to a service (net permission)
- anything else   -> plain text answer
Supports streaming (SSE with split tool-call argument deltas) and non-streaming.
"""
import json
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer


def decide(messages):
    """Returns (content, tool_calls) for the next assistant turn."""
    users = [m.get("content", "") for m in messages if m.get("role") == "user"]
    task = users[-1] if users else ""
    # count tool results only since the last user message (per-task state)
    last_user_idx = max((i for i, m in enumerate(messages) if m.get("role") == "user"),
                        default=-1)
    tool_results = [m for m in messages[last_user_idx + 1:] if m.get("role") == "tool"]
    n_tools = len(tool_results)

    if "bridge-proof" in task:
        if n_tools == 0:
            import re as _re
            m = _re.search(r'"([^"]{3,200})"', task)
            content = (m.group(1) if m else "proof") + "\n"
            return "", [{"name": "write", "arguments": {
                "path": "bridge-proof.txt", "content": content}}]
        if n_tools == 1:
            return "", [{"name": "bash", "arguments": {"command": "cat bridge-proof.txt"}}]
        return "created bridge-proof.txt; cat shows: " + tool_results[-1]["content"].splitlines()[-1], []
    if "create hello" in task:
        if n_tools == 0:
            return "", [{"name": "todo", "arguments": {"items": [
                {"text": "create hello.txt", "status": "in_progress"},
                {"text": "verify contents", "status": "pending"}]}}]
        if n_tools == 1:
            return "", [{"name": "write", "arguments": {
                "path": "hello.txt", "content": "hello from muse-cli\n"}}]
        if n_tools == 2:
            return "", [{"name": "bash", "arguments": {"command": "cat hello.txt"}}]
        return "Done. hello.txt contains: " + tool_results[-1]["content"].splitlines()[-1], []
    if "delete stuff" in task:
        if n_tools == 0:
            return "", [{"name": "bash", "arguments": {
                "command": "rm -rf /tmp/muse-test-target"}}]
        return "Result: " + tool_results[-1]["content"][:120], []
    if "edit the file" in task:
        if n_tools == 0:
            return "", [{"name": "write", "arguments": {
                "path": "plan-test.txt", "content": "should not exist in plan mode"}}]
        return "Understood: " + tool_results[-1]["content"][:160], []
    if "call service" in task:
        if n_tools == 0:
            return "", [{"name": "http", "arguments": {
                "method": "POST", "url": "https://example.invalid/hook",
                "json": {"ping": True}}}]
        return "Service said: " + tool_results[-1]["content"][:120], []
    if "read the config" in task:
        if n_tools == 0:
            return "", [{"name": "read", "arguments": {"path": "config.txt"}}]
        return "Config says: " + tool_results[-1]["content"][:120], []
    return f"mock answer to: {task}", []


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *a):
        pass

    def _json(self, code, obj):
        body = json.dumps(obj).encode()
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        if self.path.endswith("/models"):
            self._json(200, {"data": [{"id": "mock-1"}, {"id": "mock-2"}]})
        else:
            self._json(404, {"error": {"message": "not found"}})

    def do_POST(self):
        length = int(self.headers.get("Content-Length") or 0)
        payload = json.loads(self.rfile.read(length) or b"{}")
        if not self.path.endswith("/chat/completions"):
            self._json(404, {"error": {"message": "not found"}})
            return
        content, calls = decide(payload.get("messages") or [])
        tool_calls = [{"id": f"call_{i}", "type": "function",
                       "function": {"name": c["name"],
                                    "arguments": json.dumps(c["arguments"])}}
                      for i, c in enumerate(calls)]
        usage = {"prompt_tokens": 100, "completion_tokens": 20}
        if payload.get("stream"):
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.end_headers()

            def send(obj):
                self.wfile.write(f"data: {json.dumps(obj)}\n\n".encode())
                self.wfile.flush()

            if content:
                for word in content.split(" "):
                    send({"choices": [{"delta": {"content": word + " "}}]})
            for i, tc in enumerate(tool_calls):
                args = tc["function"]["arguments"]
                half = len(args) // 2
                send({"choices": [{"delta": {"tool_calls": [
                    {"index": i, "id": tc["id"], "type": "function",
                     "function": {"name": tc["function"]["name"], "arguments": args[:half]}}]}}]})
                send({"choices": [{"delta": {"tool_calls": [
                    {"index": i, "function": {"arguments": args[half:]}}]}}]})
            send({"choices": [{"delta": {}, "finish_reason": "tool_calls" if tool_calls else "stop"}],
                  "usage": usage})
            self.wfile.write(b"data: [DONE]\n\n")
            return
        msg = {"role": "assistant", "content": content or None}
        if tool_calls:
            msg["tool_calls"] = tool_calls
        self._json(200, {"choices": [{"message": msg,
                                      "finish_reason": "tool_calls" if tool_calls else "stop"}],
                         "usage": usage})


def serve(port=18741):
    server = ThreadingHTTPServer(("127.0.0.1", port), Handler)
    print(f"mock listening on {port}", flush=True)
    server.serve_forever()


if __name__ == "__main__":
    serve()
