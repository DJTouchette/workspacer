#!/usr/bin/env python3
"""build-input.py hands over exactly what was built, and refuses anything else."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

SCRIPT = Path(__file__).with_name('build-input.py')
IDENTITY = {'--kind': 'app', '--platform': 'darwin-arm64', '--version': '1.2.3'}


class BuildInput(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        root = Path(temp.name)
        (root / 'bin').mkdir()
        rustc = root / 'bin/rustc'
        rustc.write_text('#!/bin/sh\necho rustc 1.0.0\n')
        rustc.chmod(0o755)
        self.env = {**os.environ, 'PATH': f'{root / "bin"}:{os.environ["PATH"]}',
                    'GITHUB_SHA': 'a' * 40, 'GITHUB_RUN_ID': '7'}
        self.sources = [root / 'one', root / 'two']
        for source in self.sources:
            source.write_text(source.name)
        self.dir = root / 'input'
        self.assertEqual(self.run_script('pack', *self.sources).returncode, 0)

    def run_script(self, command, *files, env=None, **changed):
        options = {**IDENTITY, **{f'--{key}': value for key, value in changed.items()}}
        return subprocess.run([sys.executable, SCRIPT, command, self.dir, *sum(options.items(), ()), *files],
                              env={**self.env, **(env or {})}, text=True, capture_output=True)

    def refused(self, *files, **changed):
        self.assertNotEqual(self.run_script('verify', *(files or ('one', 'two')), **changed).returncode, 0)

    def test_what_was_packed_is_accepted_and_executable(self):
        (self.dir / 'one').chmod(0o644)
        result = self.run_script('verify', 'one', 'two')
        self.assertEqual((result.returncode, result.stdout), (0, 'rustc 1.0.0\n'), result.stderr)
        self.assertTrue(os.access(self.dir / 'one', os.X_OK))

    def test_another_build_is_refused(self):
        for option, value in (('kind', 'tools'), ('platform', 'darwin-x64'), ('version', '1.2.4')):
            with self.subTest(option):
                self.refused(**{option: value})
        self.refused(env={'GITHUB_SHA': 'b' * 40})
        self.refused(env={'GITHUB_RUN_ID': '8'})

    def test_a_changed_file_is_refused(self):
        (self.dir / 'one').write_text('changed')
        self.refused()

    def test_a_missing_or_extra_file_is_refused(self):
        self.refused('one')
        self.refused('one', 'two', 'three')
        (self.dir / 'three').write_text('three')
        self.refused()
        self.refused('one', 'two', 'three')
        (self.dir / 'three').unlink()
        (self.dir / 'two').unlink()
        self.refused()

    def test_a_receipt_without_a_compiler_is_refused(self):
        path = self.dir / 'receipt.json'
        path.write_text(json.dumps({**json.loads(path.read_text()), 'rustc': ''}))
        self.refused()

    def test_an_existing_folder_is_not_packed_into(self):
        self.assertNotEqual(self.run_script('pack', *self.sources).returncode, 0)


if __name__ == '__main__':
    unittest.main()
