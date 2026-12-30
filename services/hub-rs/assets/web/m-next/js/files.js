// The pictures and files an agent names, read from the computer its session
// runs on (native conversation/links.rs). Only Full control may read them;
// for any other pairing they stay words.
import { can, call } from './bus.js';
import { sessions, qualify } from './store.js';
import { renderMarkdown, highlight, localTarget } from './markdown.js';
import { esc, ic, basename, errText } from './util.js';
import { sheet } from './ui.js';

const PICTURE = /\.(png|jpe?g|gif|webp|bmp|svg|ico|avif)$/i;
/** Pictures held, so a chat drawn again does not read them again. */
const KEPT = 24;
const MAX_LINES = 5000, MAX_CHARS = 400000;
const held = new Map();   // sessionId + path -> promise of a data: address

export const canSeePictures = (id) => can('fs.readImage', sessions.get(id));
export const canReadFiles = (id) => can('fs.read', sessions.get(id));

/** `path` as the session's computer names it: relative to its folder. */
export function fullPath(cwd, path) {
  if (/^(\/|[A-Za-z]:[\\/]|\\\\)/.test(path)) return path;
  return `${String(cwd || '').replace(/[\\/]+$/, '')}/${path.replace(/^\.\//, '')}`;
}
function picture(sessionId, path) {
  const s = sessions.get(sessionId), full = fullPath(s && s.cwd, path), key = sessionId + '\n' + full;
  let got = held.get(key);
  if (!got) {
    got = call(qualify(sessionId, 'fs.readImage'), { path: full }, 60000).then((r) => {
      const url = String((r && r.dataUrl) || '');
      if (!url.startsWith('data:image/')) throw new Error('it is not a picture');
      return url;
    });
    // One that could not be read is asked for again the next time.
    got.catch(() => held.delete(key));
    held.set(key, got);
    if (held.size > KEPT) held.delete(held.keys().next().value);
  }
  return got;
}
/** Draw the pictures under `root` as they come near the screen: each is a
 *  button with its name until then. `after(el)`: one took its height. */
export function pictures(root, sessionId, after) {
  const draw = async (el) => {
    try {
      const img = new Image();
      img.alt = el.dataset.alt || basename(el.dataset.img);
      img.src = await picture(sessionId, el.dataset.img);
      await img.decode();
      if (!el.isConnected) return;
      el.replaceChildren(img);
      el.classList.add('on');
      after(el);
    } catch (e) {
      if (el.isConnected) el.querySelector('.why')?.replaceChildren(`Could not load it: ${errText(e) || 'it is not a picture'}`);
    }
  };
  const near = new IntersectionObserver((seen) => {
    for (const { isIntersecting, target } of seen) if (isIntersecting) { near.unobserve(target); draw(target); }
  }, { root, rootMargin: '600px 0px' });
  return {
    /** Look for new ones, after a draw. */
    look() {
      root.classList.toggle('nopics', !canSeePictures(sessionId));
      root.classList.toggle('nofiles', !canReadFiles(sessionId));
      if (!canSeePictures(sessionId)) return;
      for (const el of root.querySelectorAll('[data-img]:not([data-seen])')) { el.dataset.seen = ''; near.observe(el); }
    },
    stop() { near.disconnect(); },
  };
}

/** What a tap on a file or a picture opens: read-only, over the chat. */
export async function openFile(sessionId, link) {
  const s = sessions.get(sessionId), { path, line } = localTarget(link);
  const isPicture = PICTURE.test(path);
  if (!(isPicture ? canSeePictures(sessionId) : canReadFiles(sessionId))) return;
  const full = fullPath(s && s.cwd, path);
  const top = `<div class="sh"><h3 class="mono small">${esc(basename(full))}</h3><button class="ibtn" data-close aria-label="Close">${ic('x', 's18')}</button></div><div class="path muted small mono">${esc(full)}</div>`;
  let up = true;
  const show = (body, bind) => sheet(top + body, { label: basename(full), cls: 'tall', bind, onClose: () => { up = false; } });
  show('<div class="empty"><p>Reading the file…</p></div>');
  let body, at = 0;
  try {
    if (isPicture) body = `<div class="scrolly viewpic"><img alt="${esc(basename(full))}" src="${esc(await picture(sessionId, path))}"></div>`;
    else {
      const r = await call(qualify(sessionId, 'fs.read'), { path: full }, 60000);
      const text = String((r && r.contents) || ''), lines = text.slice(0, MAX_CHARS).split('\n');
      const cut = text.length > MAX_CHARS || lines.length > MAX_LINES;
      const shown = lines.slice(0, MAX_LINES).join('\n');
      at = line;
      body = (!text ? '<div class="empty"><p>The file is empty.</p></div>'
        : /\.(md|markdown)$/i.test(full) && !line ? `<div class="scrolly prose viewdoc nofiles nopics">${renderMarkdown(shown)}</div>`
        : `<pre class="scrolly viewfile"><code>${highlight(shown, (/\.([\w+]+)$/.exec(full) || [])[1])}</code></pre>`) +
        (cut ? '<p class="muted small">Only the start of the file is shown.</p>' : '');
    }
  } catch (e) { body = `<div class="empty"><b>Could not open it</b><p>${esc(errText(e))}</p></div>`; }
  if (!up) return;
  show(body, (el) => {
    const code = at > 1 && el.querySelector('.viewfile');
    if (code) requestAnimationFrame(() => { code.scrollTop = (at - 3) * parseFloat(getComputedStyle(code).lineHeight); });
  });
}
