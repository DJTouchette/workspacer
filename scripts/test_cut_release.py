"""The button that starts a release refuses anything but a finished, green main."""
import importlib.util
from pathlib import Path
import subprocess
import unittest

spec = importlib.util.spec_from_file_location('cut_release', Path(__file__).with_name('cut-release.py'))
cut = importlib.util.module_from_spec(spec)
spec.loader.exec_module(cut)
SHA = 'a' * 40


def run(**overrides):
    return {'id': 5, 'head_sha': SHA, 'head_branch': 'main', 'event': 'push', 'status': 'completed',
            'conclusion': 'success', 'path': '.github/workflows/ci.yml', 'html_url': 'https://example/5',
            **overrides}


class CutReleaseTests(unittest.TestCase):
    def test_only_by_hand_on_the_default_branch(self):
        cut.check_context('workflow_dispatch', 'refs/heads/main', 'main', SHA)
        for event, ref, sha in [('push', 'refs/heads/main', SHA),
                                ('workflow_dispatch', 'refs/heads/feature', SHA),
                                ('workflow_dispatch', 'refs/tags/main', SHA),
                                ('workflow_dispatch', 'refs/heads/main', 'main')]:
            with self.subTest(event=event, ref=ref, sha=sha), self.assertRaises(cut.Refused):
                cut.check_context(event, ref, 'main', sha)

    def test_notes_must_all_be_under_the_version(self):
        good = '# Changelog\n\n## [1.2.3] - 2026-01-02\n\n- A note\n\n## [1.2.2] - 2026-01-01\n'
        cut.check_notes('1.2.3', good, '- A note', False)
        for changelog, section, waiting in [
                (good, '', False), (good, '- A note', True),
                ('## [Unreleased]\n' + good, '- A note', False),
                ('## [1.2.3] - 2026-01-03\n\n- Newer\n\n' + good, '- Newer', False)]:
            with self.subTest(changelog=changelog, waiting=waiting), self.assertRaises(cut.Refused):
                cut.check_notes('1.2.3', changelog, section, waiting)

    def test_a_rerun_after_main_moved_on_is_refused(self):
        cut.check_newest('main', SHA, SHA)
        with self.assertRaisesRegex(cut.Refused, 'moved on'):
            cut.check_newest('main', 'b' * 40, SHA)

    def test_a_used_name_is_refused_and_a_longer_one_is_not_it(self):
        cut.check_unused('v1.2.3', [{'ref': 'refs/tags/v1.2.30'}], [{'tag_name': 'v1.2.2'}])
        for refs, releases in [([{'ref': 'refs/tags/v1.2.3'}], []),
                               ([], [{'tag_name': 'v1.2.3', 'draft': True}])]:
            with self.subTest(refs=refs), self.assertRaises(cut.Refused):
                cut.check_unused('v1.2.3', refs, releases)

    def test_checks_must_have_passed_on_exactly_this_commit_of_main(self):
        for event in ('push', 'schedule', 'workflow_dispatch'):
            cut.check_green('ci.yml', [run(event=event)], 'main', SHA)
        for runs in [[], [run(head_sha='b' * 40)], [run(head_branch='feature')], [run(event='pull_request')],
                     [run(path='.github/workflows/release.yml')], [run(conclusion='failure')],
                     [run(conclusion='cancelled')], [run(conclusion='skipped')],
                     [run(status='in_progress', conclusion=None)]]:
            with self.subTest(runs=runs), self.assertRaises(cut.Refused):
                cut.check_green('ci.yml', runs, 'main', SHA)

    def test_the_newest_run_decides(self):
        cut.check_green('ci.yml', [run(id=4, conclusion='failure'), run()], 'main', SHA)
        with self.assertRaises(cut.Refused):
            cut.check_green('ci.yml', [run(), run(id=6, conclusion='failure')], 'main', SHA)

    def test_the_tag_is_made_before_the_build_starts_on_it(self):
        calls = []
        cut.start(lambda path, body=None, method=None: calls.append((path, body, method)), 'v1.2.3', SHA)
        self.assertEqual(calls, [
            ('git/refs', {'ref': 'refs/tags/v1.2.3', 'sha': SHA}, None),
            ('actions/workflows/release.yml/dispatches', {'ref': 'refs/tags/v1.2.3'}, None)])

    def test_a_build_that_does_not_start_leaves_no_tag(self):
        calls = []

        def api(path, body=None, method=None):
            calls.append((method, path))
            if path.endswith('dispatches'):
                raise subprocess.CalledProcessError(1, 'gh', stderr='gh: Not allowed (HTTP 403)')
        with self.assertRaisesRegex(cut.Refused, 'HTTP 403'):
            cut.start(api, 'v1.2.3', SHA)
        self.assertEqual(calls[-1], ('DELETE', 'git/refs/tags/v1.2.3'))

    def test_a_tag_whose_build_may_be_running_stays(self):
        for error in (subprocess.TimeoutExpired('gh', 60),
                      subprocess.CalledProcessError(1, 'gh', stderr='gh: Bad gateway (HTTP 502)')):
            calls = []

            def api(path, body=None, method=None):
                calls.append(path)
                if path.endswith('dispatches'):
                    raise error
            with self.subTest(error=error), self.assertRaisesRegex(cut.Refused, 'not clear'):
                cut.start(api, 'v1.2.3', SHA)
            self.assertEqual(len(calls), 2)

    def test_a_tag_that_cannot_be_removed_is_named_with_the_first_error(self):
        def api(path, body=None, method=None):
            if path != 'git/refs':
                code = 'HTTP 500' if method == 'DELETE' else 'HTTP 403'
                raise subprocess.CalledProcessError(1, 'gh', stderr=f'gh: No ({code})')
        with self.assertRaisesRegex(cut.Refused, 'could not be removed.*HTTP 403'):
            cut.start(api, 'v1.2.3', SHA)

    def test_a_tag_that_cannot_be_made_starts_no_build_and_deletes_nothing(self):
        calls = []

        def api(path, body=None, method=None):
            calls.append(path)
            raise subprocess.CalledProcessError(1, 'gh', stderr='HTTP 422')
        with self.assertRaises(subprocess.CalledProcessError):
            cut.start(api, 'v1.2.3', SHA)
        self.assertEqual(calls, ['git/refs'])


if __name__ == '__main__':
    unittest.main()
