/* The page reads fine without this file. With it, the sidebar sorts itself and the cards work. */
(function () {
  'use strict';
  var root = document.documentElement;
  var $ = function (s, el) { return (el || document).querySelector(s); };
  var $$ = function (s, el) { return Array.prototype.slice.call((el || document).querySelectorAll(s)); };
  var narrow = matchMedia('(max-width: 899px)');
  var still = matchMedia('(prefers-reduced-motion: reduce)');
  var chapters = $$('.chapter');
  var order = chapters.map(function (c) { return c.id; });
  var rows = {};
  $$('.row').forEach(function (r) { rows[r.dataset.id] = r; });
  var groups = {};
  $$('#list section').forEach(function (s) { groups[s.dataset.group] = s; });
  var words = { approval: 'Needs approval', input: 'Needs your input', finished: 'Finished', working: '', idle: 'Idle' };
  var current = 'start';
  var opened = {};
  var child = null;

  /* ---------- the sidebar ---------- */
  function groupOf(id) {
    if (id === 'agents' && child && child.dataset.s === 'working') return 'working';
    var s = rows[id].dataset.s;
    return s === 'working' ? 'working' : s === 'idle' ? 'inactive' : 'needs';
  }
  function setState(id, s, word) {
    var r = id === 'child' ? child : rows[id];
    if (!r) return;
    r.dataset.s = s;
    var st = $('.st', r);
    if (word || words[s]) st.textContent = word || words[s];
    else st.innerHTML = '<span class="vh">Working</span>';
  }
  function sort() {
    var before = {};
    var all = $$('.row');
    all.forEach(function (r) { before[r.dataset.id] = r.offsetTop; });
    var counts = { needs: 0, working: 0, inactive: 0 };
    order.forEach(function (id) {
      var g = groupOf(id);
      counts[g] += 1;
      var box = $('.rows', groups[g]);
      box.appendChild(rows[id]);
      if (id === 'agents' && child) { box.appendChild(child); counts[g] += 1; }
    });
    Object.keys(groups).forEach(function (g) {
      $('[data-count]', groups[g]).textContent = counts[g];
      groups[g].toggleAttribute('data-empty', !counts[g]);
    });
    $('#n-all').textContent = order.length + (child ? 1 : 0);
    if (!still.matches && root.dataset.view && !document.hidden) all.forEach(function (r) {
      var d = before[r.dataset.id] - r.offsetTop;
      if (d && r.animate) r.animate([{ transform: 'translateY(' + d + 'px)' }, { transform: 'none' }], { duration: 320, easing: 'cubic-bezier(.2,.8,.3,1)' });
    });
    juno();
  }
  function open() { return order.filter(function (id) { return /approval|input/.test(rows[id].dataset.s); }); }
  function title(id) { return $('.t', rows[id]).textContent; }

  function select(id) {
    var changed = id !== current;
    var prev = current;
    current = id;
    opened[id] = true;
    order.forEach(function (o) {
      rows[o].classList.toggle('on', o === id);
      if (o === id) rows[o].setAttribute('aria-current', 'true'); else rows[o].removeAttribute('aria-current');
    });
    if (changed) {
      if (/finished|working/.test(rows[prev].dataset.s)) { setState(prev, 'idle'); rows[prev].dataset.read = ''; }
    }
    if (ready(id)) setState(id, 'finished');
    // The chapter after this one finishes its work and moves up, so there is always something to read next.
    var nx = order[order.indexOf(id) + 1];
    if (nx && ready(nx)) setTimeout(function () {
      if (current === id && ready(nx)) { setState(nx, 'finished'); sort(); reveal(); }
    }, 1400);
    sort();
    pill();
    reveal();
    var n = Object.keys(opened).length;
    $('#meter').style.transform = 'scaleX(' + n / order.length + ')';
    $('#meter-n').textContent = n + ' of ' + order.length;
  }
  function ready(id) { var d = rows[id].dataset; return d.s === 'working' || (d.s === 'idle' && !('read' in d)); }
  function reveal() {
    if (narrow.matches) return;
    var list = $('#list'), r = rows[current];
    var top = r.offsetTop - list.offsetTop;
    if (top + r.offsetHeight < list.clientHeight - 8) list.scrollTop = 0;
    else if (top < list.scrollTop + 30) list.scrollTop = Math.max(0, top - 60);
    else if (top + r.offsetHeight > list.scrollTop + list.clientHeight - 8) list.scrollTop = top + r.offsetHeight - list.clientHeight + 40;
  }
  function pill() {
    var r = rows[current], p = $('#pill'), prov = $('.prov', r);
    $('.dot', p).dataset.s = r.dataset.s;
    $('strong', p).textContent = title(current);
    $('.crumb', p).firstChild.nodeValue = $('.proj', r).textContent + ' ';
    var chip = $('.chip', p);
    chip.innerHTML = prov.innerHTML;
    chip.classList.toggle('claude', prov.classList.contains('claude'));
  }

  /* ---------- moving about ---------- */
  var listY = 0;
  // The page before this one had other sections, and old links still point at them.
  var moved_to = { small: 'made', spawn: 'agents', simple: 'start', remote: 'phone', status: 'made', open: 'made', source: 'get' };
  function valid(h) { h = (h || '').replace('#', ''); h = moved_to[h] || h; return order.indexOf(h) > -1 ? h : ''; }
  function route(first) {
    var id = valid(location.hash);
    if (narrow.matches) {
      if (!id) {
        if (root.dataset.view === 'chat' && /finished|working/.test(rows[current].dataset.s)) { setState(current, 'idle'); rows[current].dataset.read = ''; sort(); }
        root.dataset.view = 'list';
        window.scrollTo(0, listY);
        return;
      }
      root.dataset.view = 'chat';
      chapters.forEach(function (c) { c.classList.toggle('open', c.id === id); });
      select(id);
      window.scrollTo(0, 0);
      setTimeout(function () { window.scrollTo(0, 0); }, 0);
    } else {
      root.dataset.view = id ? 'chat' : 'list';
      if (id) { document.getElementById(id).scrollIntoView({ block: 'start', behavior: 'instant' }); select(id); }
      else if (!first) { window.scrollTo(0, 0); select('start'); }
    }
  }
  addEventListener('hashchange', function () { route(false); });
  document.addEventListener('click', function (e) {
    var a = e.target.closest('a[href^="#"]');
    if (!a) return;
    if (narrow.matches && root.dataset.view === 'list') listY = window.scrollY;
    if (a.hasAttribute('data-back')) {
      e.preventDefault();
      go('');
      return;
    }
    var id = valid(a.getAttribute('href'));
    if (!id) return;
    e.preventDefault();
    closeSheet();
    go(id);
  });
  function go(id) {
    if (id && location.hash === '#' + id) { route(false); return; }
    try {
      history.pushState(null, '', id ? '#' + id : location.pathname + location.search);
      route(false);
    } catch (err) { location.hash = id; }
  }
  addEventListener('popstate', function () { route(false); });

  var ticking = false;
  function spy() {
    ticking = false;
    if (narrow.matches) return;
    var line = Math.min(innerHeight * 0.45, 420), id = order[0];
    chapters.forEach(function (c) { if (c.getBoundingClientRect().top <= line) id = c.id; });
    if (innerHeight + scrollY >= document.body.scrollHeight - 4 && scrollY > 0) id = order[order.length - 1];
    if (id !== current) {
      select(id);
      try { history.replaceState(null, '', id === 'start' ? location.pathname + location.search : '#' + id); } catch (err) { /* sandboxed frame */ }
    }
  }
  addEventListener('scroll', function () { if (!ticking) { ticking = true; requestAnimationFrame(spy); } }, { passive: true });
  narrow.addEventListener('change', function () { route(true); });

  var fab = $('.fab');
  if ('IntersectionObserver' in window) new IntersectionObserver(function (e) { fab.classList.toggle('away', e[0].isIntersecting); }).observe($('.cta'));

  /* ---------- keys ---------- */
  function typing(el) { return el && /^(INPUT|TEXTAREA|SELECT)$/.test(el.tagName) && el.type !== 'radio'; }
  addEventListener('keydown', function (e) {
    if (e.key === 'Escape') { closeSheet(); if (typing(document.activeElement)) document.activeElement.blur(); return; }
    if (e.ctrlKey || e.metaKey || e.altKey || typing(e.target)) return;
    var i = order.indexOf(current);
    if (e.key === 'j' && order[i + 1]) go(order[i + 1]);
    else if (e.key === 'k' && order[i - 1]) go(order[i - 1]);
    else if (e.key === 'i') $('#q').focus();
    else if (e.key === '/') $('#filter').focus();
    else if (e.key === 'y' && current === 'answer') decide('allow');
    else if (e.key === 'x' && current === 'answer') decide('deny');
    else return;
    e.preventDefault();
  });
  addEventListener('focusin', mode); addEventListener('focusout', function () { setTimeout(mode, 0); });
  function mode() {
    var t = typing(document.activeElement);
    $('#mode').textContent = t ? 'INSERT' : 'NORMAL';
    $('#mode-hint').innerHTML = t ? '<b>Esc</b> to navigate' : '<b>j</b> <b>k</b> move \u00b7 <b>i</b> ask';
  }

  $('#filter').addEventListener('input', function () {
    var q = this.value.trim().toLowerCase(), hits = 0;
    $$('.row').forEach(function (r) {
      var ok = !q || r.textContent.toLowerCase().indexOf(q) > -1;
      r.hidden = !ok; if (ok) hits += 1;
    });
    Object.keys(groups).forEach(function (g) { groups[g].hidden = !$('.row:not([hidden])', groups[g]); });
    $('#none').hidden = hits > 0;
  });

  /* ---------- theme, and the permission that changes it ---------- */
  var light = matchMedia('(prefers-color-scheme: light)');
  function theme() { return root.dataset.theme || (light.matches ? 'light' : 'dark'); }
  function other() { return theme() === 'light' ? 'dark' : 'light'; }
  function setTheme(t) { root.dataset.theme = t; }
  var asked = other(), decided = false;
  function askTheme() { if (!decided) { asked = other(); $('#perm-cmd').textContent = 'switch this page to the ' + asked + ' theme'; } }
  askTheme();
  light.addEventListener('change', askTheme);
  root.addEventListener('themechange', askTheme); // the button itself is in site.js, which also remembers the choice

  function receipt(el, text, action, fn) {
    el.hidden = false;
    el.textContent = '';
    var s = document.createElement('span'); s.textContent = text; el.appendChild(s);
    if (action) { var b = document.createElement('button'); b.type = 'button'; b.textContent = action; b.addEventListener('click', fn); el.appendChild(b); }
  }
  function decide(kind, note) {
    if (decided) return;
    if (kind === 'note' && note === undefined) { $('#perm-note').hidden = false; $('#note-in').focus(); return; }
    decided = true;
    $('#perm-acts').hidden = true;
    $('#perm').classList.add('done');
    var after = $('#perm-after');
    after.hidden = false;
    if (kind === 'allow') {
      var was = theme();
      setTheme(asked);
      receipt($('#perm-receipt'), 'You allowed this once.', 'Put it back', function () { setTheme(was); $('span', $('#perm-receipt')).textContent = 'You allowed this once, and changed your mind.'; this.remove(); });
      after.innerHTML = '<p class="reply pop">Done. The app has eight themes, or you can make your own.</p>';
    } else {
      receipt($('#perm-receipt'), note ? 'Denied, with your note: ' + note : 'Denied.');
      after.innerHTML = '<p class="reply pop"></p>';
      after.firstChild.textContent = note ? 'Thanks. In the app the agent reads your note and tries another way.' : 'Fair enough. The ' + theme() + ' theme stays.';
    }
    setState('answer', 'idle'); rows.answer.dataset.read = '';
    sort(); pill(); reveal();
  }
  $$('[data-perm]').forEach(function (b) { b.addEventListener('click', function () { decide(b.dataset.perm); }); });
  $('#perm-note').addEventListener('submit', function (e) { e.preventDefault(); decide('deny', $('#note-in').value.trim()); });

  /* ---------- a child session that does a real job ---------- */
  function visible(c) {
    var copy = c.cloneNode(true);
    $$('[hidden], .next, .vh, .narrow-only, [data-os="none"]', copy).forEach(function (e) { e.remove(); });
    return copy.textContent;
  }
  var spawn = $('#spawn');
  spawn.addEventListener('click', function () {
    if (child) return;
    spawn.setAttribute('aria-disabled', 'true');
    child = rows.agents.cloneNode(true);
    child.className = 'row child';
    child.removeAttribute('aria-current');
    child.dataset.id = 'child'; delete child.dataset.read;
    $('.t', child).textContent = 'Count the words';
    var prov = $('.prov', child); prov.className = 'prov openai'; prov.innerHTML = $('.prov', rows.phone).innerHTML;
    setState('child', 'working');
    rows.agents.dataset.s = 'finished'; $('.st', rows.agents).textContent = 'Agents working';
    var out = $('#child-out');
    out.innerHTML = '<div class="card strip pop"><span class="tile">' + $('.prov svg', rows.phone).outerHTML + '</span><span class="strip-main"><strong>Count the words</strong><span class="meta">Codex \u00b7 agents \u00b7 working</span></span></div>';
    sort();
    if (!narrow.matches) { var l = $('#list'); l.scrollTop = Math.max(0, rows.agents.offsetTop - l.offsetTop - 60); }
    setTimeout(function () {
      var n = chapters.reduce(function (t, c) { return t + visible(c).trim().split(/\s+/).length; }, 0);
      setState('child', 'idle');
      setState('agents', current === 'agents' ? 'finished' : 'idle');
      out.innerHTML = '<div class="card wake pop"><div class="wake-top"><svg class="i" aria-hidden="true"><use href="#i-check"/></svg><div><p class="kind">Worker finished</p><strong>Count the words</strong></div><span class="tag green">Finished</span></div><p>' +
        n.toLocaleString('en') + ' words in ' + order.length + ' chapters. About ' + Math.round(n / 230) + ' minutes, if you read all of it.</p></div>';
      spawn.hidden = true;
      sort();
    }, still.matches ? 900 : 3400);
  });

  /* ---------- hand over to the other provider ---------- */
  $('#handoff').addEventListener('click', function () {
    var prov = $('.prov', rows.switch), was = prov.innerHTML;
    prov.className = 'prov openai'; prov.innerHTML = $('.prov', rows.phone).innerHTML;
    $('#limit').hidden = true;
    var d = $('#switched');
    d.hidden = false;
    d.firstChild.innerHTML = 'Codex has taken over, from a summary. The sidebar shows it too. <button type="button">Go back to Claude</button>';
    $('button', d).addEventListener('click', function () {
      prov.className = 'prov claude'; prov.innerHTML = was;
      d.hidden = true; $('#limit').hidden = false; pill(); $('#handoff').focus();
    });
    pill();
  });

  /* ---------- a job ---------- */
  $$('[data-job]').forEach(function (b) {
    b.addEventListener('click', function () {
      var yes = b.dataset.job === 'yes', job = $('#job'), state = $('#job-state');
      $('#job-acts').hidden = true;
      job.classList.add(yes ? 'on' : 'done');
      state.lastChild.nodeValue = yes ? 'Scheduled' : 'Rejected';
      var t = new Date();
      if (t.getHours() >= 7) t.setDate(t.getDate() + 1);
      while (t.getDay() === 0 || t.getDay() === 6) t.setDate(t.getDate() + 1);
      receipt($('#job-receipt'), yes ? 'It would run next on ' + t.toLocaleDateString('en', { weekday: 'long' }) + ' at 7:00. This page will not.' : 'The proposal is removed. It will not run.');
    });
  });

  /* ---------- which machine ---------- */
  $$('#hosts button').forEach(function (b) {
    b.addEventListener('click', function () {
      $$('#hosts button').forEach(function (o) { o.setAttribute('aria-pressed', String(o === b)); });
      $$('#hosts li').forEach(function (l) { l.hidden = !!b.dataset.h && l.dataset.host !== b.dataset.h; });
    });
  });

  /* ---------- Juno, about this page ---------- */
  function juno() {
    var p = $('#juno-live'); if (!p) return;
    var w = open(), n = Object.keys(opened).length;
    var link = function (id) { return '<a href="#' + id + '">' + title(id) + '</a>'; };
    var why = { answer: ' is waiting for a yes or a no', get: ' wants to know what you are on' };
    var s = w.length === 0 ? 'Nothing. ' : w.length === 1 ? 'One thing. ' : 'Two things. ';
    s += w.map(function (id) { return link(id) + why[id]; }).join(', and ');
    p.innerHTML = s + (w.length ? '. ' : '') + 'You have opened ' + n + ' of ' + order.length + ' chapters.';
  }

  /* ---------- the download question ---------- */
  var os = $('#os'), names = { win: 'Windows', mac: 'macOS', linux: 'Linux' };
  // What each system can download. The links go to the release page until GitHub answers with the real files.
  var files = {
    win: [['Installer', 'x64', /^Workspacer-Setup-\d[\w.-]*-x64\.exe$/]],
    mac: [['Apple Silicon', 'M1 or newer', /^Workspacer-\d[\w.-]*-macos-arm64\.dmg$/], ['Intel', '.dmg', /^Workspacer-\d[\w.-]*-macos-x64\.dmg$/]],
    linux: [['Archive', 'x64', /^workspacer-\d[\w.-]*-linux-x64\.tar\.gz$/], ['AppImage', 'x64', /^Workspacer-\d[\w.-]*-linux-x64\.AppImage$/],
      ['Archive', 'arm64', /^workspacer-\d[\w.-]*-linux-arm64\.tar\.gz$/], ['AppImage', 'arm64', /^Workspacer-\d[\w.-]*-linux-arm64\.AppImage$/]]
  };
  var assets = [];
  function offer() {
    var v = os.dataset.pick, box = $('#files');
    if (!v) return;
    box.textContent = '';
    files[v].forEach(function (f) {
      var hit = assets.filter(function (x) { return f[2].test(x.name); })[0];
      var a = document.createElement('a'), b = document.createElement('strong'), s = document.createElement('span');
      a.href = hit ? hit.browser_download_url : $('#dl').href;
      b.textContent = f[0];
      s.textContent = f[1] + (hit ? ' \u00b7 ' + Math.round(hit.size / 1e6) + ' MB' : '');
      a.appendChild(b); a.appendChild(s);
      box.appendChild(document.createElement('li')).appendChild(a);
    });
    box.hidden = false;
    $('#dl').hidden = true;
  }
  if (window.fetch) fetch('https://api.github.com/repos/DJTouchette/workspacer/releases/latest').then(function (r) { return r.ok ? r.json() : null; }).then(function (r) {
    if (r && r.assets) { assets = r.assets; offer(); }
  }).catch(function () { /* the release page still works */ });

  function pick(v) {
    os.dataset.pick = v;
    os.classList.add('done');
    $('#os-state').lastChild.nodeValue = 'You are on ' + names[v];
    offer();
    setState('get', current === 'get' ? 'finished' : 'idle');
    sort(); pill();
  }
  $$('[name="os"]').forEach(function (r) { r.checked = false; r.addEventListener('change', function () { pick(r.value); }); });
  // Suggest the visitor's system without answering for them. Nothing here can tell the two kinds of Mac apart.
  (function () {
    var ua = navigator.userAgent;
    var g = /Android|iPhone|iPad|CrOS/.test(ua) || (/Mac/.test(ua) && navigator.maxTouchPoints > 1) ? '' : /Windows/.test(ua) ? 'win' : /Mac/.test(ua) ? 'mac' : /Linux|X11/.test(ua) ? 'linux' : '';
    if (!g) return;
    var o = $('[name="os"][value="' + g + '"]').closest('.opt');
    $('strong', o).insertAdjacentHTML('beforeend', '<em class="guess">looks like yours</em>');
    $('#dl').textContent = 'Download for ' + names[g];
    $('[data-os="none"]').textContent = 'Choose one for the install steps.';
  })();

  /* ---------- the composer ---------- */
  var A = [
    [/free|price|pric|cost|pay|money|license|licence|open.?source|mit\b/, 'The code is open under the MIT license, and there is no account to make. The agents run on your own accounts, so you pay their providers what you pay them now.', 'get'],
    [/quit|clos|shut|crash|updat|restart|surviv|keep running|\bstop/, 'Quitting stops your agents. With \u201cKeep running when closed\u201d on, closing the window only minimizes it, and the background hub needs no app at all. If the app updates or crashes, your agents keep running for up to 30 minutes while you open it again.', 'made'],
    [/leave|privacy|private|telemetr|^(?!.*issue.?track).*track|upload|cloud|account|\bdata\b|\bserver of/, 'It goes where your agents send it. Claude Code talks to its provider and Codex to its own, the same as without Workspacer. There is no account, no telemetry and no server of ours in between.', 'made'],
    [/safe|sandbox|secur|danger|trust|approv|permission|deny|allow/, 'Agents that ask for permission show you the command or the diff first. But it is not a sandbox. Agents run as you, on your files.', 'answer'],
    [/phone|iphone|android|mobile|couch|notif|tailscale|\bapp store/, 'Yes. Your own computer serves a page with the same list on it. It is off until you turn it on, and then only your own Tailscale network can reach it.', 'phone'],
    [/window|\bmac|linux|install|download|appimage|\bdmg|intel|silicon|\barm|sign|xattr|get it/, 'There is a Windows x64 installer, a macOS .dmg for Apple Silicon and one for Intel, and Linux builds for x64 and arm64. They are not signed yet, so Windows warns you and macOS needs one command.', 'get'],
    [/\blimits\b|catch|downside|drawback|alpha|beta|stable|production/, 'It is an alpha made by one person, so things can break between releases. The builds are not signed yet, and a worktree is not a sandbox. The docs have the full list under \u201cGood to know\u201d.', 'get'],
    [/limit|run out|runs out|switch|hand.?off|continue|quota/, 'Continue with Codex in the same folder. It starts from a written summary, and you can go back to Claude the same way.', 'switch'],
    [/ticket|jira|(github|gitlab|gitea) issue|issue.?tracker|^(?!.*(pull|\bprs?\b|\bgit\b|commit|review|branch|diff)).*(issue|\bjob|schedul|cron|every day|weekday)/, 'Start work from a Jira ticket or a GitHub, GitLab or Gitea issue, or ask any agent for a scheduled job. A schedule, or a ticket change proposed through Workspacer, waits until you approve it.', 'tickets'],
    [/pull|\bpr\b|\bprs\b|github|gitlab|gitea|azure|\bgit\b|commit|review|branch|diff/, 'Workspacer tells the agent about comments, failed checks and conflicts on its own pull request. It works with GitHub, GitHub Enterprise, Azure DevOps, GitLab and Gitea.', 'pr'],
    [/terminal|command line|\bcli\b|headless|ssh|server|remote|machine|background/, 'Run \u201cworkspacer run\u201d with a task and it prints an id and returns. The command comes with every download. You can also link your machines, so their agents join the same list.', 'terminal'],
    [/juno|assistant|summar/, 'Juno watches your other agents and tells you what got done and what is stuck. Juno and the agents it starts have full access unless you change that.', 'juno'],
    [/rust|electron|built|made of|tech|theme|colou?r|vim|key|shortcut|native|who made|who built|\bdark/, 'It is a native app written in Rust by one person. No Electron and no browser inside. It has eight themes and Vim keys.', 'made'],
    [/together|each other|parallel|several|\bmany|spawn|child|worktree|sub.?agent|team/, 'Any agent can start another one, on a different provider, and is woken when it finishes. A child can work in its own git worktree, on its own branch.', 'agents'],
    [/which|agent|claude|codex|copilot|antigravity|\bacp\b|gemini|model|support/, 'Claude Code, Codex and Antigravity, plus any agent that speaks ACP if you add it in the config file. Your agents can also call GitHub Copilot.', 'switch'],
    [/what is|what does|what\u2019s this|what's this|about|\bhow does|help|why/, 'A desktop app that runs several coding agents, keeps them in one list and lets them hand work to each other.', 'start']
  ];
  $('#under').textContent = 'No AI in here, just ' + A.length + ' prepared answers. Try one of these.';
  var sheet = $('#sheet'), thread = $('#thread'), q = $('#q');
  function openSheet() { sheet.hidden = false; }
  function closeSheet() { sheet.hidden = true; }
  $('#sheet-x').addEventListener('click', closeSheet);
  q.addEventListener('focus', openSheet);
  document.addEventListener('pointerdown', function (e) { if (!e.target.closest('#composer') && !e.target.closest('[data-focus-ask]')) closeSheet(); });
  $('[data-focus-ask]').addEventListener('click', function () { q.focus(); });
  function say(text) {
    text = text.trim(); if (!text) return;
    openSheet();
    var a = document.createElement('p'); a.className = 'ask pop'; a.textContent = text; thread.appendChild(a);
    var r = document.createElement('p'); r.className = 'reply'; r.innerHTML = $('.breath').outerHTML; thread.appendChild(r);
    sheet.scrollTop = sheet.scrollHeight;
    var low = text.toLowerCase(), hit = A.filter(function (x) { return x[0].test(low); })[0];
    setTimeout(function () {
      r.textContent = hit ? hit[1] + ' ' : 'I do not have an answer for that one, and I will not make one up. The docs might. ';
      r.classList.add('pop');
      var l = document.createElement('a');
      if (hit) { l.href = '#' + hit[2]; l.textContent = 'Open \u201c' + title(hit[2]) + '\u201d'; }
      else { l.href = 'https://www.workspacer.app/docs.html'; l.textContent = 'Open the docs'; }
      r.appendChild(l);
      sheet.scrollTop = sheet.scrollHeight;
    }, still.matches ? 0 : 700);
  }
  $('#ask').addEventListener('submit', function (e) { e.preventDefault(); say(q.value); q.value = ''; });
  $$('#suggest button').forEach(function (b) { b.addEventListener('click', function () { say(b.textContent); }); });

  // A linked chapter can shift while the fonts arrive, so settle it once more unless the reader has moved.
  var moved = false;
  ['wheel', 'touchstart', 'keydown', 'pointerdown'].forEach(function (n) { addEventListener(n, function () { moved = true; }, { passive: true, once: true }); });
  if (document.fonts && valid(location.hash)) document.fonts.ready.then(function () { if (!moved) route(true); });

  opened.start = true;
  route(true);
  if (!valid(location.hash)) { select('start'); if (narrow.matches) root.dataset.view = 'list'; }
})();
