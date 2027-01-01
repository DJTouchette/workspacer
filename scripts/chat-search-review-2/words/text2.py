"""Odd texts put into chats.db as an engine without an index writes them, then
searched: at once, when indexed, and after items changed.  search_text.py [seed]"""
import sys, sqlite3, glob, random, uuid, json, time, datetime
from rig import *; import search_oracle as o; import oracle2; oracle2.patch_all()
seed = int(sys.argv[1]) if len(sys.argv) > 1 else 1; R = random.Random(seed)
ALPH = ['猫犬𠮷𩸽の가🎉👍🏽❤️', '–—−‐ａ－ｂ', 'a\u00adb\u200bc\ufe0fd\u2060', 'abcdefghij klmno pqrstu vwxyz', 'éèêàçñöüßøłđıİŁØ ÉÀÇ', 'абвгдеёжзийкл ЁЙ мн', '東京都渋谷区日本語検索 のテスト機能がぎぐ', 'ｶﾞﾊﾟﾀﾅ ＡＢＣ１２３', '한국어 검색 기능 각', 'العربية بحث نص', 'हिन्दी खोज पाठ', 'ไทยค้นหา', '🎉👩‍👩‍👧❤️🇨🇦🚀👍🏽 ', 'ﬁﬂﬀ ﬃ', 'Ελλάς ΟΔΟΣ ς', 'x::<u8>(0xFF) => {a[i]++; } // /usr/lib-2.0/a_b.rs#L42 "q" \'s\' %20 & * \\n', '0123456789 1.2.3 42 142 #12 PR-7', 'e\u0301 a\u0308 o\u0302\u0323 n\u0303', '\u00a0\u2003\t\n  ', '“smart” ‘quotes’ „low” …', '\u200b\u00ad\u2011-–—\u200d']
def text(n):
    out = ''
    while len(out) < n:
        a = R.choice(ALPH); k = R.randint(1, 9); i = R.randrange(len(a)); out += a[i:i + k] + R.choice(['', ' ', ' ', '\n'])
    return out
rig = Rig('text2-%d' % seed)
try:
    rig.start(); s0 = rig.launch('acp', 'SAY first'); rig.has(s0, 'first', 30); time.sleep(1); rig.stop()
    path = [p for p in glob.glob(rig.root + '/data/*chats.db')][0]; db = sqlite3.connect(path); ids = []; now = int(time.time() * 1000)
    stamp = lambda ms: datetime.datetime.fromtimestamp(ms / 1000, datetime.timezone.utc).strftime('%Y-%m-%dT%H:%M:%S.000Z')
    for c in range(26):
        id = str(uuid.uuid4()); ids.append(id); n = R.choice([1, 3, 20, 120]); at = now - R.randint(1, 400) * 3600_000
        row = db.execute('INSERT INTO chats (session_id, agent_id, provider, cwd, seq, revision, created_at, updated_at) VALUES (?,?,?,?,?,?,?,?)', (id, '', 'claude', rig.project, n * 2, 1, at - 10, at)).lastrowid
        for k in range(1, n + 1):
            kind = R.choice(['user_message', 'assistant_text', 'assistant_text', 'tool_result', 'reasoning', 'assistant_notice', 'slash_command'])
            t = text(R.choice([2, 10, 60, 400, 400] + ([200_000] if c < 1 and not os.environ.get("SHORT") else [])))
            t += ' tooltrap%d' % k if kind in ('tool_result', 'reasoning', 'assistant_notice') else ''
            body = {'user_message': {'text': t, 'uuid': str(uuid.uuid4())}, 'assistant_text': {'text': t, 'message_id': 'm%d' % k}, 'tool_result': {'tool_use_id': 't%d' % k, 'content': t, 'is_error': False}, 'reasoning': {'item_id': 'r%d' % k, 'text': t}, 'assistant_notice': {'text': t, 'notice': True}, 'slash_command': {'name': 'cmd', 'args': t.strip()}}[kind]
            body['timestamp'] = stamp(at)
            db.execute('INSERT INTO items (chat, id, seq, kind, at, body) VALUES (?,?,?,?,?,?)', (row, k * 2, k * 2, kind, stamp(at), json.dumps(body, ensure_ascii=False)))
    db.commit(); db.close(); rig.start()
    def run(name, n):
        known = o.chats(rig, ids); qs = o.sampled(known, n, seed) + ['tooltrap1', 'tooltrap', 'straße', 'gaß', '東京', 'かき', '❤', '❤️', '42', '0x', '::<', '/usr', '\\n', '%20', '…“', 'PR-7', '"1.2"', '猫', '"猫"', 'a 猫', '🎉', '👍', '👍🏽', '𠮷', '1', '#1', '1 2', 'の', '가', '…', '–', '猫犬', '猫 犬', '猫 🎉', '❤', 'x-y', '->', '-']
        t = time.time(); bad = o.audit(rig, known, qs, R.choice([30, 100])); print(name, sum(map(len, known.values())), 'messages', len(qs), 'queries', round(time.time() - t, 1), 's; problems', len(bad), flush=True)
        for b in bad[:14]: print('  ', b.replace('\n', '⏎')[:420])
    run('before the index', 40); print('indexed', o.until_indexed(rig, 40)); run('indexed', 120)
    rig.kill(); db = sqlite3.connect(path)
    for id, k, body in db.execute("SELECT rowid, id, body FROM items WHERE kind='assistant_text' ORDER BY random() LIMIT 30").fetchall():
        b = json.loads(body); b['text'] = text(80); db.execute('UPDATE items SET body=? WHERE rowid=?', (json.dumps(b), id))
    db.execute("DELETE FROM items WHERE rowid IN (SELECT rowid FROM items WHERE kind='user_message' ORDER BY random() LIMIT 30)"); db.commit(); db.close()
    rig.start(); run('changed, at once', 40); print('indexed', o.until_indexed(rig, 40)); run('changed, indexed', 60)
finally: rig.close()
