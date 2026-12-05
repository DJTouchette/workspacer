// The two states before any data: not paired yet (pair this phone), and a
// server whose stop was requested (reconnect paused until Wake). Native's
// "Connecting to your workspace" empty state.
import { bus, pairWith, wakeMachine } from '../bus.js';
import { brand } from '../util.js';

export function tokenGate(root) {
  root.innerHTML = `<div class="screen gate">
    <div class="gatebox">${brand}
      <h1>Connect to your workspace</h1>
      <p>Open a pairing link from Workspacer on your computer (Settings → Remote), or paste the link or its code here.</p>
      <p class="muted small">Installed on your Home Screen? Copy a fresh link on your computer and paste it here: the app keeps its own sign-in.</p>
      <input data-token type="password" autocomplete="off" autocapitalize="off" spellcheck="false" placeholder="Pairing link or code" aria-label="Pairing link or code">
      <button class="btn block primary" data-go>Pair</button>
      <p class="muted small" data-error role="status"></p>
    </div>
  </div>`;
  const input = root.querySelector('[data-token]');
  const error = root.querySelector('[data-error]');
  const go = async () => {
    if (!input.value.trim()) return;
    error.textContent = 'Pairing…';
    error.textContent = await pairWith(input.value);
  };
  root.querySelector('[data-go]').onclick = go;
  input.onkeydown = (e) => { if (e.key === 'Enter') go(); };
}

export function machineGate(root) {
  root.innerHTML = `<div class="screen gate">
    <div class="gatebox">${brand}
      <h1>Server disconnected</h1>
      <p>Stop was requested, so automatic reconnect is paused. Let the machine finish shutting down before waking it.</p>
      <button class="btn block primary" data-wake>Wake server</button>
      <p class="muted small">Starting may take a minute.${bus.machineWakeURL ? '' : ' This hub published no wake address; Wake only reconnects.'}</p>
    </div>
  </div>`;
  const b = root.querySelector('[data-wake]');
  b.onclick = async () => {
    b.disabled = true; b.textContent = 'Waking…';
    try { await wakeMachine(); }
    catch { b.disabled = false; b.textContent = 'Wake server'; alert('Could not reach the wake endpoint. Try again.'); }
  };

}
