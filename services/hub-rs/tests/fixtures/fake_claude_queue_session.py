# Deterministic stream-json agent for hub message-queue tests. Never contacts a
# model provider. Every user turn is recorded; a prompt containing
# "hold:<name>" keeps its turn open until the test creates release-<name>,
# "limit:<seconds>" then ends it on a usage limit that resets so much later,
# "until-stopped" waits for an interrupt, "frozen" never reads another line,
# "run:<command>" asks to run it, and "ask-question" parks an
# AskUserQuestion until answered. One with "account:" is also written to the
# transcript of the account the session signed in to; a resume records which
# account that is and what its transcript there says.
import json
import os
from pathlib import Path
import sys
import time

root = Path(os.environ["WKS_QUEUE_FIXTURE"])
args = sys.argv[1:]
session = args[args.index("--session-id" if "--session-id" in args else "--resume") + 1]
logfile = root / ("received-" + session + ".jsonl")


def record(value):
    with logfile.open("a", encoding="utf-8") as out:
        out.write(json.dumps(value) + "\n")
        out.flush()


def emit(value):
    print(json.dumps(value), flush=True)


account = Path(os.environ.get("CLAUDE_CONFIG_DIR") or Path(os.environ["HOME"]) / ".claude")
transcript = account / "projects" / "-fixture" / (session + ".jsonl")
if "--resume" in args:
    with (root / ("resumed-" + session + ".jsonl")).open("a", encoding="utf-8") as out:
        said = transcript.read_text(encoding="utf-8") if transcript.exists() else None
        out.write(json.dumps({"account": str(account), "transcript": said}) + "\n")


current = {"uuid": None}


def finish(reply):
    emit({"type": "stream_event", "event": {"type": "content_block_delta", "delta": {"type": "text_delta", "text": reply}}})
    emit({"type": "result", "subtype": "success", "is_error": False, "total_cost_usd": 0, "fast_mode_state": "off",
          "usage": {"input_tokens": 1, "output_tokens": 1}, "modelUsage": {"claude-sonnet-4-6": {"contextWindow": 200000}}})
    if current["uuid"]:
        emit({"type": "command_lifecycle", "command_uuid": current["uuid"], "state": "completed"})


# A CLI new enough for `priority` / `origin` on user frames, so the test can see
# how each send was delivered.
emit({"type": "system", "subtype": "init", "session_id": session, "model": "claude-sonnet-4-6", "claude_code_version": "2.1.299", "tools": [], "mcp_servers": []})
for line in sys.stdin:
    frame = json.loads(line)
    if frame.get("type") == "control_response" and frame.get("response", {}).get("request_id") in ("queue-question", "queue-command"):
        record({"answered": True})
        finish("answered")
        continue
    if frame.get("type") == "control_request":
        response = {}
        if frame.get("request", {}).get("subtype") == "interrupt":
            emit({"type": "control_response", "response": {"subtype": "success", "request_id": frame["request_id"], "response": {}}})
            emit({"type": "result", "subtype": "error_during_execution", "is_error": True, "terminal_reason": "aborted_tools", "total_cost_usd": 0})
            continue
        if frame.get("request", {}).get("subtype") == "mcp_status":
            response = {"mcpServers": [{"name": "fixture-mcp", "status": "connected"}]}
        emit({"type": "control_response", "response": {"subtype": "success", "request_id": frame["request_id"], "response": response}})
        continue
    if frame.get("type") != "user":
        continue
    content = frame.get("message", {}).get("content", [])
    if isinstance(content, str):
        prompt = content
    else:
        prompt = "\n".join(block.get("text", "") for block in content if block.get("type") == "text")
    record({"message": prompt, "priority": frame.get("priority"), "origin": frame.get("origin")})
    if "account:" in prompt:
        transcript.parent.mkdir(parents=True, exist_ok=True)
        with transcript.open("a", encoding="utf-8") as out:
            row = {"type": "user", "uuid": frame.get("uuid"), "sessionId": session, "message": {"role": "user", "content": prompt}}
            out.write(json.dumps(row) + "\n")
    # CLI 2.1.299's delivery receipts, keyed by the uuid the driver stamped.
    current["uuid"] = frame.get("uuid")
    if current["uuid"]:
        emit({"type": "command_lifecycle", "command_uuid": current["uuid"], "state": "started"})
    if "ask-question" in prompt:
        emit({"type": "control_request", "request_id": "queue-question", "request": {
            "subtype": "can_use_tool", "tool_name": "AskUserQuestion", "input": {"questions": [
                {"question": "Continue?", "options": [{"label": "Yes"}, {"label": "No"}]}
            ]}}})
        continue
    if "hold:" in prompt:
        name = prompt.split("hold:", 1)[1].split()[0]
        release = root / ("release-" + name)
        deadline = time.monotonic() + 60
        while not release.exists() and time.monotonic() < deadline:
            time.sleep(0.01)
    if "frozen" in prompt:
        time.sleep(120)
    if "run:" in prompt:
        emit({"type": "control_request", "request_id": "queue-command", "request": {
            "subtype": "can_use_tool", "tool_name": "Bash", "tool_use_id": "t1", "input": {
                "command": prompt.split("run:", 1)[1].strip(), "description": "For " + session}}})
        continue
    if "until-stopped" in prompt:
        continue
    if "limit:" in prompt:
        resets = int(time.time()) + int(prompt.split("limit:", 1)[1].split()[0])
        emit({"type": "rate_limit_event", "rate_limit_info": {"status": "rejected", "rateLimitType": "five_hour", "resetsAt": resets}})
        emit({"type": "result", "subtype": "success", "is_error": True, "total_cost_usd": 0,
              "result": "You've hit your session limit \u00b7 resets 3pm"})
        continue
    finish("done")
