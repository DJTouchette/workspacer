/** The sidebar a scripted hub serves in the /m-next tests: enough of the
 *  hub's `sidebar.get` answer for a fleet of idle, working and asking rows.
 *  The real rules are crates/workspacer-kernel/src/sidebar, held to
 *  contracts/sidebar-cases.json. `view: 'status'` answers as a hub from before
 *  the sidebar was one list. Self-contained, so a page can be given its
 *  source. */
export function sidebarOf(fleet, { version = 1, view = 'triage', triage = {}, hidden = [], hosts = [], unseen = [], ...head } = {}) {
  const marks = (kind) => triage[kind] || {};
  const shown = fleet.filter((s) => !hidden.includes(s.sessionId));
  const byId = new Map(shown.map((s) => [s.sessionId, s]));
  const parent = (s) => s.parentSessionId || s.parent_session_id || '';
  const asks = (s) => !!(s.pendingApproval || s.browserAsk || (s.pendingQuestions || []).length);
  const site = (s) => (s.browserAsk || {}).site;
  const works = (s) => !asks(s) && ['responding', 'working'].includes(s.mode);
  const lineages = shown.filter((s) => !byId.has(parent(s))).map((root) => {
    const rows = [];
    const walk = (s, depth) => { rows.push([s, depth]); for (const kid of shown) if (parent(kid) === s.sessionId) walk(kid, depth + 1); };
    walk(root, 0);
    return rows;
  });
  const sectionOf = (rows) => {
    const id = rows[0][0].sessionId;
    if (view === 'triage') return ['later', 'done', 'pinned'].find((kind) => marks(kind)[id]) || 'open';
    if (rows.some(([s]) => asks(s) || unseen.includes(s.sessionId))) return 'needsYou';
    if (rows.some(([s]) => works(s))) return 'working';
    return 'inactive';
  };
  const labels = { pinned: 'PINNED', needsYou: 'NEEDS YOU', working: 'WORKING', inactive: 'INACTIVE', open: '', later: 'LATER', done: 'DONE' };
  const sections = Object.entries(labels).map(([id, label]) => ({
    id, label, collapsible: id === 'later' || id === 'done',
    lineages: lineages.filter((rows) => sectionOf(rows) === id).map((rows) => ({
      rows: rows.map(([s, depth]) => ({ id: s.sessionId, depth })),
      ...(view !== 'triage' ? {} : id === 'later' ? { until: marks('later')[rows[0][0].sessionId].until } : { at: rows[0][0].lastActivity }),
    })),
  })).filter((sec) => sec.lineages.length);
  const rows = {};
  for (const lineage of lineages) {
    for (const [s, depth] of lineage) {
      const id = s.sessionId, root = lineage[0][0].sessionId, ended = s.mode === 'stopped';
      const [status, tone] = site(s) ? ['Allow a site?', 'warning'] : asks(s) ? ['Needs approval', 'warning'] : unseen.includes(id) ? ['Finished', 'success']
        : works(s) ? ['Working', 'busy'] : ended ? ['Ended', 'muted'] : ['Idle', 'muted'];
      const pinned = !!marks('pinned')[root], aside = !!(marks('done')[root] || marks('later')[root]);
      const child = depth > 0 && !works(s) && !asks(s);
      rows[id] = {
        root, title: s.label || id, cwd: s.cwd || '', project: (s.cwd || '').split('/').pop() || 'Workspace', provider: s.provider || 'claude', model: '',
        ...(asks(s) ? { mark: 'waiting' } : unseen.includes(id) ? { mark: 'finished' } : works(s) ? { mark: 'working' } : {}),
        status, tone, working: works(s), midTurn: works(s), asks: asks(s),
        menu: ['open', 'rename', ...(works(s) ? ['stop'] : []), 'new-here', 'filter-project', 'copy-folder', 'copy-id',
          ...(view === 'triage' ? [pinned ? 'unpin' : 'pin', ...(aside ? ['bring-back'] : ['later-hour', 'later-evening', 'later-tomorrow', 'later-next-week', 'later-open', 'done'])]
            : aside ? ['bring-back'] : []),
          child ? 'clear' : 'archive'],
        ...(child ? { clear: `session:${id}` } : {}),
        ...(site(s) ? { line: `Open ${site(s)} in its browser?` } : {}),
        ...(view === 'triage' ? {} : marks('later')[root] ? { later: { until: marks('later')[root].until } } : marks('done')[root] ? { done: true } : {}),
        ...(unseen.includes(id) ? { unseen: true } : {}),
        ...(s.host ? { host: s.host } : {}),
      };
    }
  }
  const item = (label, icon, group = 0, danger = false) => ({ label, icon, group, danger });
  return {
    version, view, sections, total: shown.length, hosts, rows, ...head,
    menuItems: {
      open: item('Open', 'arrow-right'), rename: item('Rename…', 'replace'), stop: item('Stop current turn', 'circle-x', 0, true),
      'new-here': item('New session in this folder', 'plus'), 'filter-project': item('Show only this project', 'search'),
      'copy-folder': item('Copy folder path', 'copy'), 'copy-id': item('Copy session ID', 'copy'),
      pin: item('Pin', 'star', 1), unpin: item('Unpin', 'star-off', 1),
      'later-hour': item('Do later · in 1 hour', 'calendar', 1), 'later-evening': item('Do later · this evening', 'calendar', 1),
      'later-tomorrow': item('Do later · tomorrow', 'calendar', 1), 'later-next-week': item('Do later · next week', 'calendar', 1),
      'later-open': item('Do later · until I bring it back', 'calendar', 1),
      done: item('Mark done', 'circle-check', 1), 'bring-back': item('Bring back', 'undo', 1),
      clear: item('Clear from sidebar', 'eye-off', 2), archive: item('Archive', 'inbox', 2, true),
    },
  };
}
