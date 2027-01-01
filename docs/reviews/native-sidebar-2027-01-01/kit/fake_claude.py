#!/usr/bin/env -S python3 -S
"""Stand-in for the `claude` CLI (stream-json). Never contacts a model.
The prompt may hold directives, run in order:
  {say TEXT} {work SECONDS} {hang} {ask} {approve} {plan} {fail} {signin} {limit}
  {crash} {sub NAME SECONDS} {subhang NAME} {subfail NAME} {bg SECONDS} {tool NAME ARGSJSON}
With none it replies "Done: <prompt>". An answer or a decision ends the turn.
{tool} calls a Workspacer MCP tool as the agent (spawn_agent, send_message, ...).
"""
import json, os, re, sys, threading, time, queue, urllib.request
args = sys.argv[1:]
if "--version" in args or "-v" in args:
    print("2.1.299 (Claude Code)"); sys.exit(0)
named = [f for f in ("--session-id", "--resume") if f in args]
if not named:
    # one-shot calls (titles, summaries)
    print("stand-in"); sys.exit(0)
SID = args[args.index(named[0]) + 1]
MODEL = "claude-sonnet-4-6"
if "--model" in args:
    m = args[args.index("--model") + 1]
    MODEL = {"opus": "claude-opus-4-6", "haiku": "claude-haiku-4-5", "sonnet": "claude-sonnet-4-6"}.get(m, m)
lock = threading.Lock(); stop = threading.Event(); reply_q = queue.Queue(); prompts = queue.Queue()
n = 0; current = None
def emit(v):
    with lock:
        print(json.dumps(v), flush=True)
def mid():
    global n; n += 1; return f"msg_{os.getpid()}_{n}"
def say(text):
    m = mid()
    emit({"type": "stream_event", "event": {"type": "message_start", "message": {"id": m, "model": MODEL}}})
    emit({"type": "stream_event", "event": {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": text}}})
def done(error=None, **extra):
    global current
    v = {"type": "result", "subtype": "error_during_execution" if error else "success", "is_error": bool(error), "total_cost_usd": 0.01,
         "usage": {"input_tokens": 1000, "output_tokens": 50}, "modelUsage": {MODEL: {"contextWindow": 200000}}}
    if error: v["result"] = error; v["errors"] = [error]
    v.update(extra); emit(v)
    if current: emit({"type": "command_lifecycle", "command_uuid": current, "state": "completed"})
    current = None
def ask(kind, tool, inp):
    rid = f"{kind}-{SID}-{time.time_ns()}"
    emit({"type": "control_request", "request_id": rid, "request": {"subtype": "can_use_tool", "tool_name": tool, "input": inp, "tool_use_id": "tu-" + rid}})
    while not stop.is_set():
        try: return reply_q.get(timeout=.1)
        except queue.Empty: pass
mcp = {"headers": None, "n": 0}
def rpc(method, params=None, note=False):
    cfg = args[args.index("--mcp-config") + 1]
    text = open(cfg).read() if not cfg.lstrip().startswith("{") else cfg
    s = json.loads(text)["mcpServers"]["workspacer"]
    if mcp["headers"] is None:
        mcp["headers"] = {**s["headers"], "Content-Type": "application/json", "Accept": "application/json, text/event-stream"}
        init = rpc("initialize", {"protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": {"name": "stand-in", "version": "1"}})
        mcp["headers"]["MCP-Protocol-Version"] = init["protocolVersion"]; rpc("notifications/initialized", note=True)
    mcp["n"] += 1; body = {"jsonrpc": "2.0", "method": method}
    if not note: body["id"] = mcp["n"]
    if params is not None: body["params"] = params
    req = urllib.request.Request(s["url"], data=json.dumps(body).encode(), headers=mcp["headers"])
    with urllib.request.build_opener(urllib.request.ProxyHandler({})).open(req, timeout=60) as r:
        if r.headers.get("Mcp-Session-Id"): mcp["headers"]["Mcp-Session-Id"] = r.headers["Mcp-Session-Id"]
        if note: r.read(); return None
        if "event-stream" in r.headers.get("Content-Type", ""):
            for line in r:
                if line.startswith(b"data:"):
                    v = json.loads(line[5:])
                    if v.get("id") == body["id"]: break
        else: v = json.load(r)
    if "error" in v: raise RuntimeError(v["error"])
    return v["result"]
def sub(name, secs, status="completed"):
    tid = "a" + os.urandom(7).hex(); tool = "toolu_" + os.urandom(6).hex()
    base = {"type": "system", "task_id": tid, "tool_use_id": tool, "session_id": SID}
    emit({"type": "assistant", "parent_tool_use_id": None, "message": {"id": mid(), "role": "assistant", "model": MODEL, "content": [{"type": "tool_use", "id": tool, "name": "Agent", "input": {"description": name, "subagent_type": "general-purpose", "prompt": name}}]}})
    emit({**base, "subtype": "task_started", "description": name, "subagent_type": "general-purpose", "is_backgrounded": False, "task_type": "local_agent", "prompt": name})
    emit({**base, "subtype": "task_progress", "description": "Reading README.md", "subagent_type": "general-purpose", "usage": {"total_tokens": 900, "tool_uses": 1, "duration_ms": 10}, "last_tool_name": "Read"})
    end = time.time() + secs
    while time.time() < end and not stop.is_set(): time.sleep(.1)
    emit({**base, "subtype": "task_updated", "patch": {"status": status, "end_time": int(time.time() * 1000)}})
    emit({**base, "subtype": "task_notification", "status": status, "summary": name + " " + status, "usage": {"total_tokens": 1000, "tool_uses": 1, "duration_ms": 20}})
    emit({"type": "user", "parent_tool_use_id": None, "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": tool, "content": name + " " + status}]}})
live={}
def bgrun(name, secs, kind, status='completed'):
    tid='b'+os.urandom(5).hex(); tool='toolu_'+os.urandom(6).hex(); live[tid]=(kind,name)
    lst=lambda: emit({"type":"system","subtype":"background_tasks_changed","tasks":[{"task_id":t,"task_type":k,"description":n_} for t,(k,n_) in live.items()],"session_id":SID})
    agent=kind=='local_agent'
    emit({"type":"assistant","parent_tool_use_id":None,"message":{"id":mid(),"role":"assistant","model":MODEL,"content":[{"type":"tool_use","id":tool,"name":"Agent" if agent else "Bash","input":{"description":name,"subagent_type":"general-purpose","prompt":name,"run_in_background":True} if agent else {"command":name,"run_in_background":True}}]}})
    lst(); base={"type":"system","task_id":tid,"tool_use_id":tool,"session_id":SID}
    emit({**base,"subtype":"task_started","description":name,"is_backgrounded":True,"task_type":kind,**({"subagent_type":"general-purpose","prompt":name} if agent else {})})
    emit({"type":"user","parent_tool_use_id":None,"message":{"role":"user","content":[{"type":"tool_result","tool_use_id":tool,"content":"Running in background with ID "+tid}]}})
    def end():
        time.sleep(secs); live.pop(tid,None)
        emit({**base,"subtype":"task_updated","patch":{"status":status,"end_time":int(time.time()*1000)}})
        emit({**base,"subtype":"task_notification","status":status,"summary":name+" "+status,"usage":{"total_tokens":1000,"tool_uses":1,"duration_ms":20}}); lst()
    threading.Thread(target=end,daemon=True).start()
NAMES="say work hang ask approve plan fail signin limit crash subhang subfail sub bgsub bg tool".split()
def parse(p):
    out=[]; i=0
    while i<len(p):
        if p[i]=="{":
            d=0
            for j in range(i,len(p)):
                d+=(p[j]=="{")-(p[j]=="}")
                if d==0: break
            body=p[i+1:j]; n,_,r=body.partition(" ")
            if n in NAMES and d==0: out.append((n,r)); i=j
        i+=1
    return out
def turn(prompt):
    steps = parse(prompt)
    if not steps: say("Done: " + prompt[:160]); return done()
    said = False
    for name, rest in steps:
        if stop.is_set(): return
        if name == "say": say(rest); said = True
        elif name in ("work", "hang"):
            end = time.time() + (float(rest or 5) if name == "work" else 1e9); i = 0
            while time.time() < end and not stop.is_set():
                if i % 20 == 0: say(f"Step {i // 20 + 1}. ")
                i += 1; time.sleep(.1)
        elif name == "ask":
            r = ask("question", "AskUserQuestion", {"questions": [{"question": rest or "Which colour should the button be?", "header": "Colour", "options": [{"label": "Red", "description": "Loud"}, {"label": "Blue", "description": "Calm"}]}]})
            if stop.is_set(): return
            say("Thanks, going on."); said = True
        elif name == "approve":
            ask("approval", "Bash", {"command": rest or "make release", "description": "Build the release"})
            if stop.is_set(): return
            say("Decision noted."); said = True
        elif name == "plan": ask("plan", "ExitPlanMode", {"plan": "# Plan\n\n1. Do it"}); said = True
        elif name == "fail": return done(rest or "API Error: 500 the model is on holiday")
        elif name == "signin":
            emit({"type": "assistant", "error": "authentication_failed", "message": {"id": mid(), "role": "assistant", "model": "<synthetic>", "content": [{"type": "text", "text": "Please run /login"}]}}); return done("Please run /login")
        elif name == "limit":
            emit({"type": "rate_limit_event", "rate_limit_info": {"status": "rejected", "rateLimitType": "five_hour", "resetsAt": int(time.time()) + 3600}})
            emit({"type": "assistant", "error": "rate_limit", "message": {"id": mid(), "role": "assistant", "model": "<synthetic>", "content": [{"type": "text", "text": "You've hit your session limit · resets 9pm"}]}}); return done("You've hit your session limit · resets 9pm")
        elif name == "crash": os._exit(3)
        elif name == "bg": bgrun("npm run dev", float(rest or 20), "local_bash")
        elif name == "bgsub":
            m = re.match(r"(.*?)(?: ([\d.]+))?$", rest); bgrun(m[1], float(m[2] or 20), "local_agent")
        elif name in ("sub", "subhang", "subfail"):
            m = re.match(r"(.*?)(?: ([\d.]+))?$", rest); sub(m[1], 1e9 if name == "subhang" else float(m[2] or 1), "failed" if name == "subfail" else "completed")
        elif name == "tool":
            tool, _, a = rest.partition(" ")
            try: r = rpc("tools/call", {"name": tool, "arguments": json.loads(a or "{}")}); say("Tool: " + json.dumps(r)[:600])
            except Exception as e: say("Tool error: " + str(e)[:600])
            said = True
    if stop.is_set(): return
    if not said: say("All done: " + prompt[:80])
    done()
def worker():
    global current
    while True:
        uuid, prompt = prompts.get(); current = uuid
        if uuid: emit({"type": "command_lifecycle", "command_uuid": uuid, "state": "started"})
        turn(prompt)
        if stop.is_set(): stop.clear(); done("interrupted")
emit({"type": "system", "subtype": "init", "session_id": SID, "model": MODEL, "claude_code_version": "2.1.299", "tools": [], "mcp_servers": [], "slash_commands": []})
threading.Thread(target=worker, daemon=True).start()
for line in sys.stdin:
    f = json.loads(line); t = f.get("type")
    if t == "control_response": reply_q.put(f["response"].get("response"))
    elif t == "control_request":
        emit({"type": "control_response", "response": {"subtype": "success", "request_id": f["request_id"], "response": {}}})
        if f.get("request", {}).get("subtype") == "interrupt": stop.set()
    elif t == "user":
        c = f.get("message", {}).get("content", [])
        p = c if isinstance(c, str) else "\n".join(b.get("text", "") for b in c if b.get("type") == "text")
        emit({"type": "user", "message": {"role": "user", "content": [{"type": "text", "text": p}]}, "parent_tool_use_id": None, "uuid": f.get("uuid"), "isReplay": True})
        prompts.put((f.get("uuid"), p))
