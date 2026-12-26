import importlib.util
from pathlib import Path
import re
import subprocess
import sys
import unittest

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / 'scripts/ci-changes.py'
spec = importlib.util.spec_from_file_location('ci_changes', SCRIPT)
ci = importlib.util.module_from_spec(spec)
spec.loader.exec_module(ci)


class Changes(unittest.TestCase):
    def test_unknown_paths_run_everything(self):
        for path in ('Makefile', 'VERSION', 'contracts/x.json', '.gitattributes', 'new-dir/file',
                     '.github/workflows/ci.yml', 'scripts/ci-changes.py', 'crates/workspacer-kernel/src/lib.rs',
                     'crates/new/src/lib.rs', 'services/new/x', 'README.md.rs'):
            self.assertEqual(ci.affected([path]), ci.PARTS, path)
        self.assertEqual(ci.affected(['docs/a.md', 'surprise']), ci.PARTS)

    def test_prose_and_native_changes_skip_the_backend(self):
        self.assertEqual(ci.affected(['CHANGELOG.md', 'docs/a.md', 'apps/native/src/main.rs']), set())

    def test_dependents_run(self):
        self.assertEqual(ci.affected(['services/claudemon/src/lib.rs']), {'claudemon', 'shim_win', 'hub', 'hub_os'})
        self.assertEqual(ci.affected(['services/hub-rs/src/services/mod.rs']), ci.BACKEND)
        self.assertIn('latency', ci.affected(['services/hub-rs/src/runtime/broker.rs']))
        self.assertIn('latency', ci.affected(['services/hub-rs/src/runtime.rs']))
        self.assertIn('latency', ci.affected(['services/hub-rs/Cargo.lock']))
        self.assertIn('hub', ci.affected(['apps/tui/src/main.rs']))
        self.assertIn('crates', ci.affected(['services/hub-rs/assets/hub-vocabulary.json']))

    def test_no_input_runs_everything(self):
        for args, text in (([], ''), (['--all'], 'docs/a.md\n')):
            out = subprocess.run([sys.executable, SCRIPT, *args], input=text, text=True,
                                 capture_output=True, check=True).stdout
            self.assertEqual(set(out.split()), {f'{part}=true' for part in ci.PARTS})

    def test_rules_name_real_paths_and_known_parts(self):
        for prefix, parts in ci.RULES:
            self.assertLessEqual(parts, ci.PARTS)
            if prefix != 'changelog.d/':
                self.assertTrue(list(ROOT.glob(prefix.rstrip('/') + '*')), f'stale rule {prefix}')

    def test_workflow_uses_every_part_and_runs_all_off_pull_requests(self):
        workflow = (ROOT / '.github/workflows/ci.yml').read_text()
        # hub_macos_tested is scripts/ci-tested.py's answer, not a part.
        self.assertEqual(set(re.findall(r'needs\.changes\.outputs\.(\w+)', workflow)) - {'hub_macos_tested'}, ci.PARTS)
        self.assertEqual(set(re.findall(r'(\w+): \$\{\{ steps\.parts\.outputs\.\1 \}\}', workflow)), ci.PARTS)
        self.assertIn('ci-changes.py --all', workflow)

    def test_only_main_writes_rust_caches(self):
        for path in (ROOT / '.github/workflows').glob('*.yml'):
            text = path.read_text()
            self.assertEqual(text.count('uses: Swatinem/rust-cache@'),
                             len(re.findall(r"save-if: \$\{\{ github\.ref == 'refs/heads/main'( &&.*)? \}\}", text)), path.name)


if __name__ == '__main__':
    unittest.main()
