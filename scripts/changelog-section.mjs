#!/usr/bin/env node
// Print one release's section of CHANGELOG.md, for the GitHub Release body.
//
//   node scripts/changelog-section.mjs 1.2.3      (or v1.2.3)
//   node scripts/changelog-section.mjs Unreleased (with the notes in changelog.d/)
//   node scripts/changelog-section.mjs --fold     (move those notes into CHANGELOG.md)
//
// Unreleased notes are one file per change in changelog.d/ (see its README), so
// two open pull requests never edit the same lines. --fold is the release step.
//
// Exits 1 with a message when that version has no section, which is deliberate:
// release.yml runs this on a version tag, so tagging a release nobody wrote
// notes for FAILS THE BUILD instead of publishing an empty release page. The
// notes and the installers ship together or not at all.

import { existsSync, readdirSync, readFileSync, unlinkSync, writeFileSync } from 'fs';
import { fileURLToPath } from 'url';
import { dirname, join } from 'path';

const repoRoot = join(dirname(fileURLToPath(import.meta.url)), '..');

/** The lines under `## [<version>]`, up to the next `## ` heading. */
export function sectionFor(markdown, version) {
  const want = version.replace(/^v/, '');
  const lines = markdown.split('\n');
  const start = lines.findIndex((l) => new RegExp(`^##\\s+\\[${escapeRe(want)}\\]`).test(l));
  if (start < 0) return null;
  const rest = lines.slice(start + 1);
  const end = rest.findIndex((l) => /^##\s/.test(l));
  const body = (end < 0 ? rest : rest.slice(0, end)).join('\n').trim();
  return body || null;
}

const HEADINGS = ['Added', 'Changed', 'Improved', 'Fixed', 'Removed', 'Security'];

/** The notes in `directory`: [{ file, heading, text }], by file name. */
export function readNotes(directory) {
  if (!existsSync(directory)) return [];
  return readdirSync(directory)
    .filter((file) => file !== 'README.md')
    .sort()
    .map((file) => {
      const kind = file.match(/^[\w-]+\.([a-z]+)\.md$/)?.[1];
      const heading = HEADINGS.find((h) => h.toLowerCase() === kind);
      if (!heading) {
        throw new Error(`changelog.d/${file}: name it <change>.<${HEADINGS.join('|').toLowerCase()}>.md`);
      }
      const text = readFileSync(join(directory, file), 'utf8').replace(/\r\n/g, '\n').trim();
      if (!text.startsWith('- ')) throw new Error(`changelog.d/${file}: start each note with "- "`);
      return { file, heading, text };
    });
}

/**
 * `markdown` with each note added at the end of its heading in [Unreleased].
 * A release leaves no [Unreleased] behind, so the first note starts one.
 */
export function foldNotes(markdown, notes) {
  if (!notes.length) return markdown;
  const lines = markdown.split('\n');
  let start = lines.findIndex((l) => /^##\s+\[Unreleased\]/.test(l));
  if (start < 0) {
    start = lines.findIndex((l) => /^##\s+\[/.test(l));
    if (start < 0) throw new Error('CHANGELOG.md has no release headings');
    lines.splice(start, 0, '## [Unreleased]', '');
  }
  for (const { heading, text } of notes) {
    const next = lines.findIndex((l, i) => i > start && /^##\s/.test(l));
    const end = next < 0 ? lines.length : next;
    let at = lines.findIndex((l, i) => i > start && i < end && l.trim() === `### ${heading}`);
    if (at < 0) {
      // Keep the headings in their usual order.
      const later = HEADINGS.slice(HEADINGS.indexOf(heading) + 1).map((h) => `### ${h}`);
      at = lines.findIndex((l, i) => i > start && i < end && later.includes(l.trim()));
      if (at < 0) at = end;
      lines.splice(at, 0, `### ${heading}`, '');
    }
    let stop = lines.findIndex((l, i) => i > at && /^###?\s/.test(l));
    if (stop < 0) stop = lines.length;
    while (stop > at + 1 && !lines[stop - 1].trim()) stop--;
    lines.splice(stop, 0, ...text.split('\n'));
  }
  return lines.join('\n');
}

function escapeRe(s) {
  return s.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
}

if (process.argv[1] && import.meta.url === new URL(`file://${process.argv[1]}`).href) {
  const version = process.argv[2];
  if (!version) {
    console.error('usage: changelog-section.mjs <version> | --fold');
    process.exit(2);
  }
  const changelog = join(repoRoot, 'CHANGELOG.md');
  const directory = join(repoRoot, 'changelog.d');
  let md = readFileSync(changelog, 'utf8');
  const notes = readNotes(directory);
  if (version === '--fold') {
    writeFileSync(changelog, foldNotes(md, notes));
    for (const { file } of notes) unlinkSync(join(directory, file));
    console.log(`Moved ${notes.length} notes into CHANGELOG.md`);
    process.exit(0);
  }
  if (version === 'Unreleased') md = foldNotes(md, notes);
  else if (notes.length) {
    console.error(`::warning::${notes.length} notes in changelog.d/ are not in the ${version} section`);
  }
  const body = sectionFor(md, version);
  if (!body) {
    console.error(
      `CHANGELOG.md has no entries for ${version}. Add a "## [${version.replace(/^v/, '')}] - YYYY-MM-DD" ` +
        `section before tagging — a release with no notes is a release nobody can read.`,
    );
    process.exit(1);
  }
  process.stdout.write(body + '\n');
}
