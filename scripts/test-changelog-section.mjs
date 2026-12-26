import assert from 'node:assert/strict';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import { foldNotes, readNotes, sectionFor } from './changelog-section.mjs';

const root = join(dirname(fileURLToPath(import.meta.url)), '..');
const note = (heading, text) => ({ heading, text });

test('notes land under their heading, in order, and touch nothing else', () => {
  const before = '# C\n\n## [Unreleased]\n\n### Added\n- a\n  more\n\n### Removed\n- r\n\n## [1.0.0]\n\n### Fixed\n- old\n';
  const after = foldNotes(before, [note('Added', '- b\n  more b'), note('Fixed', '- f'), note('Fixed', '- g'), note('Security', '- s')]);
  assert.equal(
    after,
    '# C\n\n## [Unreleased]\n\n### Added\n- a\n  more\n- b\n  more b\n\n### Fixed\n- f\n- g\n\n### Removed\n- r\n\n### Security\n- s\n\n## [1.0.0]\n\n### Fixed\n- old\n',
  );
  assert.equal(sectionFor(after, '1.0.0'), '### Fixed\n- old');
  assert.equal(foldNotes(before, []), before);
});

test('an empty Unreleased section takes the first note', () => {
  const after = foldNotes('## [Unreleased]\n\n## [1.0.0]\n- x\n', [note('Fixed', '- f')]);
  assert.equal(sectionFor(after, 'Unreleased'), '### Fixed\n- f');
  // A release renames the heading and leaves none behind.
  assert.equal(foldNotes('# C\n\n## [1.0.0]\n- x\n', [note('Fixed', '- f')]), `# C\n\n${after}`);
  assert.throws(() => foldNotes('# C\n', [note('Fixed', '- f')]), /release headings/);
});

test('a note that would be lost is refused', () => {
  const dir = mkdtempSync(join(tmpdir(), 'changelog-'));
  try {
    writeFileSync(join(dir, 'README.md'), 'not a note');
    writeFileSync(join(dir, 'good.fixed.md'), '- f\r\n');
    assert.deepEqual(readNotes(dir), [{ file: 'good.fixed.md', heading: 'Fixed', text: '- f' }]);
    writeFileSync(join(dir, 'bad.repaired.md'), '- f');
    assert.throws(() => readNotes(dir), /bad\.repaired\.md/);
    rmSync(join(dir, 'bad.repaired.md'));
    writeFileSync(join(dir, 'prose.fixed.md'), 'f');
    assert.throws(() => readNotes(dir), /start each note/);
  } finally {
    rmSync(dir, { recursive: true });
  }
});

test('the notes in this repository fold', () => {
  foldNotes(readFileSync(join(root, 'CHANGELOG.md'), 'utf8'), readNotes(join(root, 'changelog.d')));
});
