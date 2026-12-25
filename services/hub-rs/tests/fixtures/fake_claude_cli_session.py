# Deterministic stream-json agent for the CLI's agent commands. Never contacts
# a model provider. What it does is the prompt's first word:
#   approve  asks to run a command, then replies with the decision
#   ask      asks a question, then replies with the answers
#   fail     ends the turn in an error
#   hang     works until interrupted
#   cli      runs the rest of the prompt as a shell command (`workspacer` is on
#            its PATH) and replies with the output and exit code
#   slow     thinks for two seconds, then replies "echo: <prompt>"
#   <else>   replies "echo: <prompt>"
import json
import os
import subprocess
import sys
import time

args = sys.argv[1:]
named = [flag for flag in ("--session-id", "--resume") if flag in args]
if not named:
    sys.exit(1)
session = args[args.index(named[0]) + 1]
count = 0
current = None


def emit(value):
    print(json.dumps(value), flush=True)


def reply(text):
    global count
    count += 1
    message = "msg_" + str(os.getpid()) + "_" + str(count)
    emit({"type": "stream_event", "event": {"type": "message_start", "message": {"id": message, "model": "claude-sonnet-4-6"}}})
    emit({"type": "stream_event", "event": {"type": "content_block_delta", "index": 0,
          "delta": {"type": "text_delta", "text": text}}})
    result()


def receipt(state):
    if current:
        emit({"type": "command_lifecycle", "command_uuid": current, "state": state})


def result(error=None):
    global current
    value = {"type": "result", "subtype": "error_during_execution" if error else "success", "is_error": bool(error),
             "total_cost_usd": 0, "usage": {"input_tokens": 1, "output_tokens": 1},
             "modelUsage": {"claude-sonnet-4-6": {"contextWindow": 200000}}}
    if error:
        value["result"] = error
        value["errors"] = [error]
    emit(value)
    receipt("completed")
    current = None


def ask(kind, tool, tool_input):
    emit({"type": "control_request", "request_id": kind + "-" + session, "request": {
        "subtype": "can_use_tool", "tool_name": tool, "input": tool_input}})


emit({"type": "system", "subtype": "init", "session_id": session, "model": "claude-sonnet-4-6",
      "claude_code_version": "2.1.299", "tools": [], "mcp_servers": [], "slash_commands": []})
for line in sys.stdin:
    frame = json.loads(line)
    if frame.get("type") == "control_response":
        reply("settled: " + json.dumps(frame["response"].get("response"), sort_keys=True))
        continue
    if frame.get("type") == "control_request":
        emit({"type": "control_response", "response": {
            "subtype": "success", "request_id": frame["request_id"], "response": {}}})
        if frame.get("request", {}).get("subtype") == "interrupt":
            result("interrupted")
        continue
    if frame.get("type") != "user":
        continue
    content = frame.get("message", {}).get("content", [])
    prompt = content if isinstance(content, str) else "\n".join(
        block.get("text", "") for block in content if block.get("type") == "text")
    emit({"type": "user", "message": {"role": "user", "content": [{"type": "text", "text": prompt}]},
          "parent_tool_use_id": None, "uuid": frame.get("uuid"), "isReplay": True})
    # CLI 2.1.299 reports on each message by the uuid it was sent with.
    current = frame.get("uuid")
    receipt("started")
    word, _, rest = prompt.partition(" ")
    if word == "approve":
        ask("approval", "Bash", {"command": "make release"})
    elif word == "ask":
        ask("question", "AskUserQuestion", {"questions": [
            {"question": "Which colour?", "header": "Colour", "options": [{"label": "Red"}, {"label": "Blue"}]}]})
    elif word == "fail":
        result("the model is on holiday")
    elif word == "hang":
        pass
    elif word == "cli":
        ran = subprocess.run(["/bin/sh", "-c", rest], capture_output=True, text=True, stdin=subprocess.DEVNULL)
        reply("exit " + str(ran.returncode) + "\n" + ran.stdout + ran.stderr)
    else:
        if word == "slow":
            time.sleep(2)
        reply("echo: " + prompt)
