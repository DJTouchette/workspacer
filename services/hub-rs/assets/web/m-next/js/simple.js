// Simplified chat: a turn's work as one line (views/transcript.js). The choice is
// the hub's `ui.simpleChat`, shared by every device and the native app. This
// phone keeps a copy for before the config is read, and its own choice where
// its token may not save the config or nobody has chosen yet. On until switched off.
import { bus, call, can, isOperator, on } from './bus.js';
import { cfg, loadConfig } from './store.js';
import { errText } from './util.js';

const KEY = 'wks.mnext.simpleChat';
const keep = (v) => localStorage.setItem(KEY, v ? '1' : '0');

/** Changing it here changes it on every device. */
export const simpleShared = () => can('config.save') && isOperator();
export function simpleChat() {
  const shared = cfg && cfg.ui && cfg.ui.simpleChat;
  const own = localStorage.getItem(KEY) !== '0';
  if (!simpleShared() || typeof shared !== 'boolean') return own;
  if (shared !== own) keep(shared);
  return shared;
}
/** Resolves '' or an error text; an error changes nothing. */
export async function setSimpleChat(want) {
  if (!simpleShared()) { keep(want); return ''; }
  if (!bus.connected) return 'Connect to your hub to change Simplified chat.';
  try {
    const saved = await call('config.save', { ui: { simpleChat: want } });
    if (!saved || !saved.ui || saved.ui.simpleChat !== want) return 'The hub did not save the setting. Its config may be locked by another writer; try again.';
    await loadConfig();
    return '';
  } catch (e) { return errText(e); }
}
on('event', (ev) => { if (ev.type === 'config.changed' && !ev.hub) loadConfig(); });
