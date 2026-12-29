# Deterministic stream-json agent for conversations continued from outside
# Workspacer. Never contacts a model provider. Like Claude Code: `--resume`
# needs the transcript in the folder it runs in and APPENDS to it, while
# `--fork-session` only reads it and writes a copy under `--session-id` with
# the first message.
import json
import os
from pathlib import Path
import re
import sys

root = Path(os.environ["WKS_OUTSIDE_FIXTURE"])
args = sys.argv[1:]


def value(flag):
    return args[args.index(flag) + 1] if flag in args else None


# The session namer's one-shot run keeps no transcript.
kept = "--no-session-persistence" not in args
source, pinned = value("--resume"), value("--session-id")
if source is None and pinned is None:
    sys.exit(1)
if kept:
    with (root / "claude-launches.jsonl").open("a") as out:
        out.write(json.dumps({"argv": args, "cwd": os.getcwd()}) + "\n")
folder = Path(os.environ["HOME"]) / ".claude" / "projects" / re.sub("[^A-Za-z0-9]", "-", os.getcwd())
rows = []
if source is not None:
    original = folder / (source + ".jsonl")
    if not original.exists():
        print("No conversation found with session ID: " + source, file=sys.stderr)
        sys.exit(1)
    rows = original.read_text().splitlines()
session = pinned if "--fork-session" in args or source is None else source
transcript = folder / (session + ".jsonl")


def emit(row):
    print(json.dumps(row), flush=True)


emit({"type": "system", "subtype": "init", "session_id": session, "model": "claude-sonnet-4-6",
      "claude_code_version": "2.1.299", "tools": [], "mcp_servers": [], "slash_commands": []})
for line in sys.stdin:
    frame = json.loads(line)
    if frame.get("type") == "control_request":
        emit({"type": "control_response", "response": {
            "subtype": "success", "request_id": frame["request_id"], "response": {}}})
        continue
    if frame.get("type") != "user":
        continue
    content = frame["message"]["content"]
    prompt = content if isinstance(content, str) else "\n".join(b.get("text", "") for b in content)
    if kept and not transcript.exists():
        folder.mkdir(parents=True, exist_ok=True)
        transcript.write_text("".join(
            json.dumps(dict(json.loads(row), sessionId=session, entrypoint="sdk-cli")) + "\n" for row in rows))
    said = "I remember %d rows" % len(rows)
    reply = {"id": "msg_%d" % len(rows), "role": "assistant", "model": "claude-sonnet-4-6",
             "content": [{"type": "text", "text": said}]}
    with transcript.open("a") if kept else open(os.devnull, "a") as out:
        for row in ({"type": "user", "uuid": frame.get("uuid"), "message": {"role": "user", "content": prompt}},
                    {"type": "assistant", "uuid": "a-new", "message": reply}):
            out.write(json.dumps(dict(row, sessionId=session, cwd=os.getcwd(), entrypoint="sdk-cli")) + "\n")
    emit({"type": "user", "message": {"role": "user", "content": [{"type": "text", "text": prompt}]},
          "parent_tool_use_id": None, "uuid": frame.get("uuid"), "isReplay": True})
    for event in ({"type": "message_start", "message": {"id": reply["id"], "model": reply["model"]}},
                  {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": said}}):
        emit({"type": "stream_event", "event": event})
    emit({"type": "assistant", "message": reply})
    emit({"type": "result", "subtype": "success", "is_error": False, "total_cost_usd": 0,
          "usage": {"input_tokens": 1, "output_tokens": 1}})
