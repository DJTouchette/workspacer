"""A chat in one line: U(ser) A(nswer) C(all) R(esult)."""
from walk import *
line = lambda items: ' '.join({'user_message': 'U', 'assistant_text': 'A', 'tool_use': 'C', 'tool_result': 'R', 'decision': 'D'}.get(k, k) + ('' if k == 'user_message' else ':' + (mark(x) if 'm-' in x else x[:28].replace('\n', '|').replace(' ', '_'))) for k, _, x in flat(items))
