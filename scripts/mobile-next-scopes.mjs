// What each pairing may call, from the hub's own vocabulary: shared by the
// phone tests that run the page as Read-only, Triage and Full control.
import fs from 'node:fs';
const { scopes } = JSON.parse(fs.readFileSync(new URL('../services/hub-rs/assets/hub-vocabulary.json', import.meta.url), 'utf8'));
export const SCOPES = { view: scopes.view, triage: scopes.triage, operator: ['*'] };
