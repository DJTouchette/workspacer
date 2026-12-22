# Deterministic stream-json agent for the pre-warm disconnect test. Never
# contacts a model provider. Each process records its pid and argv (written
# whole, then renamed into place) so the test can tell which CLI belongs to
# which resume and whether it is still running; a user message gets a reply.
import json
import os
from pathlib import Path
import sys

root = Path(os.environ["WKS_PREWARM_FIXTURE"])
args = sys.argv[1:]
procs = root / "procs"
procs.mkdir(exist_ok=True)
record = procs / (str(os.getpid()) + ".json")
partial = record.with_name(record.name + ".part")
partial.write_text(json.dumps({"pid": os.getpid(), "argv": args}))
os.replace(partial, record)


def emit(value):
    print(json.dumps(value), flush=True)


if "--resume" in args:
    session = args[args.index("--resume") + 1]
else:
    session = args[args.index("--session-id") + 1]
emit({"type": "system", "subtype": "init", "session_id": session, "model": "claude-sonnet-4-6",
      "claude_code_version": "2.1.299", "tools": [], "mcp_servers": [], "slash_commands": []})
for line in sys.stdin:
    frame = json.loads(line)
    if frame.get("type") == "control_request":
        emit({"type": "control_response", "response": {"subtype": "success",
              "request_id": frame["request_id"], "response": {}}})
        continue
    if frame.get("type") != "user":
        continue
    with (root / ("received-" + session + ".jsonl")).open("a", encoding="utf-8") as out:
        out.write(json.dumps({"pid": os.getpid()}) + "\n")
    emit({"type": "assistant", "message": {"id": "msg_1", "model": "claude-sonnet-4-6",
          "content": [{"type": "text", "text": "done"}]}})
    emit({"type": "result", "subtype": "success", "is_error": False, "total_cost_usd": 0,
          "usage": {"input_tokens": 1, "output_tokens": 1},
          "modelUsage": {"claude-sonnet-4-6": {"contextWindow": 200000}}})
