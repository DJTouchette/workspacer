#!/usr/bin/env node
// The root VERSION file is the release version: native packaging, the release
// workflow and build stamps all read it. This fails when it is not a single
// line holding a release version.
//
//   node scripts/check-version.mjs           check, exit 1 when malformed
//   node scripts/check-version.mjs --print   check, then print the version
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const fail = message => {
  console.error(`check-version: ${message}`);
  process.exit(1);
};

let raw;
try {
  raw = fs.readFileSync(path.join(root, 'VERSION'), 'utf8');
} catch (error) {
  fail(`cannot read VERSION: ${error.message}`);
}
const version = raw.trim();
if (raw !== `${version}\n` && raw !== `${version}\r\n`) fail('VERSION must be a single line holding only the version');
if (!/^\d+\.\d+\.\d+(?:-[a-zA-Z0-9.-]+)?$/.test(version)) fail(`VERSION is not a release version: ${JSON.stringify(version)}`);

if (process.argv.includes('--print')) console.log(version);
else console.log(`check-version: ${version}`);
