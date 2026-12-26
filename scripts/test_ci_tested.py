import importlib.util
from pathlib import Path
import re
import unittest

ROOT = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location('ci_tested', ROOT / 'scripts/ci-tested.py')
ci = importlib.util.module_from_spec(spec)
spec.loader.exec_module(ci)


class Tested(unittest.TestCase):
    def ask(self, **changed):
        run = {'id': 7, 'event': 'pull_request', 'head_sha': 'head'}
        given = {
            'before': 'main', 'parents': ['main', 'head'],
            'comparison': {'status': 'ahead', 'behind_by': 0},
            'files': ['services/hub-rs/src/lib.rs'], 'runs': [run], 'job': 'mac',
            'jobs_of': lambda run_id: [{'name': 'mac', 'conclusion': 'success'}, {'name': 'x', 'conclusion': 'failure'}],
        }
        return ci.reusable(**{**given, **changed})

    def test_the_same_tree_passed_already(self):
        self.assertTrue(self.ask())

    def test_a_different_tree_is_tested(self):
        for comparison in ({}, {'status': 'diverged', 'behind_by': 1}, {'status': 'identical', 'behind_by': 0}):
            self.assertFalse(self.ask(comparison=comparison), comparison)
        for parents in (['main'], ['main', 'head', 'other'], ['other', 'head'], []):
            self.assertFalse(self.ask(parents=parents), parents)

    def test_only_a_success_counts(self):
        for conclusion in ('failure', 'cancelled', 'skipped', None):
            self.assertFalse(self.ask(jobs_of=lambda run_id: [{'name': 'mac', 'conclusion': conclusion}]), conclusion)
        self.assertFalse(self.ask(jobs_of=lambda run_id: []))
        self.assertFalse(self.ask(runs=[]))
        self.assertFalse(self.ask(runs=[{'id': 7, 'event': 'push', 'head_sha': 'head'}]))
        self.assertFalse(self.ask(runs=[{'id': 7, 'event': 'pull_request', 'head_sha': 'older'}]))

    def test_the_newest_run_decides(self):
        runs = [{'id': n, 'event': 'pull_request', 'head_sha': 'head'} for n in (7, 9, 8)]
        self.assertFalse(self.ask(runs=runs, jobs_of=lambda run_id: [
            {'name': 'mac', 'conclusion': 'failure' if run_id == 9 else 'success'}]))
        self.assertTrue(self.ask(runs=runs, jobs_of=lambda run_id: [
            {'name': 'mac', 'conclusion': 'skipped' if run_id == 9 else 'success'}]))

    def test_main_still_writes_caches_for_new_dependencies(self):
        for path in ('services/hub-rs/Cargo.lock', 'apps/native/Cargo.toml', '.github/workflows/ci.yml'):
            self.assertFalse(self.ask(files=['a.rs', path]), path)
        self.assertFalse(self.ask(files=[]))

    def test_workflows_ask_about_jobs_that_exist(self):
        asked = 0
        for path in (ROOT / '.github/workflows').glob('*.yml'):
            for workflow, job in re.findall(r"scripts/ci-tested\.py (\S+) (?:'([^']+)'|\S+)", path.read_text()):
                asked += 1
                self.assertEqual(workflow, path.name)
        self.assertEqual(asked, 2)

    def test_closing_a_pull_request_names_the_groups_of_its_workflows(self):
        folder = ROOT / '.github/workflows'
        named = re.search(r'workflow: \[(.*)\]', (folder / 'pr-closed.yml').read_text())[1].split(', ')
        for path in folder.glob('*.yml'):
            text = path.read_text()
            if path.stem != 'pr-closed' and 'macos-' in text:
                self.assertIn(path.stem, named)
                self.assertRegex(text, rf'\n  group: {path.stem}-.*github\.ref\b')

    def test_the_jobs_asked_about_exist(self):
        self.assertIn('\n  hub-macos:\n', (ROOT / '.github/workflows/ci.yml').read_text())
        native = (ROOT / '.github/workflows/native-client.yml').read_text()
        self.assertRegex(native, r'\n  native:\n(?:.*\n)*?        os: \[.*macos-latest')


if __name__ == '__main__':
    unittest.main()
