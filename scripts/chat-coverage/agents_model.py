"""fake_model.py, with one more word: a message with a line `OWN` calls the
agent's own tool where one of the hub's has the same name (Codex and the hub
both have spawn_agent). Dumps the agents' own tools to <log>.tools."""
import os
source = open(os.path.dirname(os.path.abspath(__file__)) + '/fake_model.py').read().split("\nServer(('127.0.0.1'")[0]
exec(compile(source, 'fake_model.py', 'exec'))
all_tools = tools


def tools(body):
    if not re.search(r'^\s*OWN$', '\n'.join(t for r, t in turns(body, '') if r == 'user'), re.M): return all_tools(body)
    kept = [t for t in body.get('tools') or [] if t.get('type') != 'namespace' or 'workspacer' not in t.get('name', '')]
    open(log + '.tools', 'a').write(json.dumps(kept) + '\n')
    return all_tools(dict(body, tools=kept))


Server(('127.0.0.1', port), Model).serve_forever()
