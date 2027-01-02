// What the engine says a call did (`call` on a conversation's tool item), for
// the tools the scripted chats of these scripts use. The real one is
// crates/workspacer-kernel/src/tool_call.rs, for every provider's tools.
const KINDS = { Read: 'read', Edit: 'edit', MultiEdit: 'edit', Write: 'write', Bash: 'command' };
const lines = (text) => (text ? text.replace(/\n$/, '').split('\n').length : 0);

/** `{ call }` to spread into a tool item, or nothing for other tools. */
export function toldCall(name, input = {}) {
  const tool = /^mcp__workspacer[^_]*__(.+)$/.exec(name)?.[1];
  if (tool) return { call: { kind: 'hub', tool } };
  const kind = KINDS[name];
  if (!kind) return {};
  if (kind === 'command') return { call: { kind, command: input.command } };
  const edits = input.edits || [input];
  const sum = (key) => edits.reduce((n, edit) => n + lines(edit[key]), 0);
  const added = lines(input.content) + sum('new_string');
  return { call: { kind, files: [{ path: input.file_path, added, removed: sum('old_string') }] } };
}
