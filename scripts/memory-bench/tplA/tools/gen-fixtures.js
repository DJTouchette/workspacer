// Builds build/fixtures.json.
import { mkdirSync, writeFileSync } from 'node:fs';
const i = process.argv.indexOf('--schema');
const schema = i > 0 ? Number(process.argv[i + 1]) : 2;
mkdirSync('build', { recursive: true });
writeFileSync('build/fixtures.json', JSON.stringify({ schema, items: [-4, 5, 2000] }));
