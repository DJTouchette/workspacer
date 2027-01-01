"""cody_model.py for a user who keeps saying `go on`: the n-th of those has the model run `echo m-go-<n>` twice and say
`end-go-<n>`. Its calls are counted from call_0 in every turn (a turn is over with an `end-...`)."""
import os, sys
where = os.environ.get('CODY', '/home/user/rev/cody')
source = open(where + '/cody_model.py').read().split("\nServer(('127.0.0.1'")[0]
exec(compile(source, 'cody_model.py', 'exec'))
ids, first = 'turn', script
def script(body):
    history, have = turns(body, ''), tools(body)
    over = max((i for i, (role, t) in enumerate(history) if role == 'assistant' and 'end-' in t), default=-1)
    said = [i for i, (role, t) in enumerate(history) if role == 'user' and t.strip() == 'go on']
    users = [i for i, (role, t) in enumerate(history) if role == 'user' and '<' not in t[:1]]
    count = sum(role == 'result' for role, _ in history[over + 1:])
    if said and said[-1] == users[-1]:
        n, done = len(said), sum(role == 'result' for role, _ in history[said[-1]:])
        steps = [('TOOL', 'echo m-go-%d-%s' % (n, 'ab'[done]))] if done < 2 else [('SLOW', '5'), ('SAY', ' '.join('v%d' % i for i in range(30)) + ' end-go-%d' % n)]
        return steps, have, count
    return first(body)[:2] + (count,)
Server(('127.0.0.1', port), Model).serve_forever()
