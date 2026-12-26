# Deterministic stream-json agent for automatic-title tests. Never contacts a
# model provider: every user turn is answered with a fixed sentence.
# A `--print` run without stream-json is the titler: its argv is recorded in
# claude-title-calls.jsonl beside bin/, and it answers with a title.
import json
from pathlib import Path
import sys

args = sys.argv[1:]
if "--print" in args and "stream-json" not in args:
    prompt = sys.stdin.read()
    with (Path(__file__).resolve().parent.parent / "claude-title-calls.jsonl").open("a", encoding="utf-8") as out:
        out.write(json.dumps({"argv": args, "stdin": prompt}) + "\n")
    print("Check the export job")
    sys.exit(0)
session = args[args.index("--session-id") + 1]


def emit(value):
    print(json.dumps(value), flush=True)


emit({"type": "system", "subtype": "init", "session_id": session, "model": "claude-sonnet-4-6", "tools": [], "mcp_servers": []})
for line in sys.stdin:
    frame = json.loads(line)
    if frame.get("type") == "control_request":
        emit({"type": "control_response", "response": {"subtype": "success", "request_id": frame["request_id"], "response": {}}})
        continue
    if frame.get("type") != "user":
        continue
    emit({"type": "stream_event", "event": {"type": "content_block_delta", "delta": {
        "type": "text_delta", "text": "I traced the redirect to the session cookie check."}}})
    emit({"type": "result", "subtype": "success", "is_error": False, "total_cost_usd": 0,
          "usage": {"input_tokens": 1, "output_tokens": 1}, "modelUsage": {"claude-sonnet-4-6": {"contextWindow": 200000}}})
