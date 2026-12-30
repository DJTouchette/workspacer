#!/usr/bin/env python3
"""Start a release from GitHub's web page: tag this commit of main and build it.

cut-release.yml runs this when someone presses Run workflow. It creates the tag
for the version in VERSION and starts release.yml on it, which puts the files
in a DRAFT release. Publishing stays a human step.

Everything is checked before the tag exists, and any doubt refuses:
  - the run was started by hand, on the default branch's newest commit;
  - the notes are in CHANGELOG.md under this version, once, with none left over;
  - neither the tag nor a release of that name (a draft counts) exists;
  - ci.yml and native-client.yml last passed on exactly this commit.
"""
import argparse
import json
from pathlib import Path
import re
import subprocess

CHECKS = ('ci.yml', 'native-client.yml')
ROOT = Path(__file__).resolve().parent.parent


class Refused(Exception):
    """A reason not to release, worded for whoever pressed the button."""


def check_context(event, ref, branch, sha):
    if event != 'workflow_dispatch':
        raise Refused('a release is only started by hand')
    if ref != f'refs/heads/{branch}':
        raise Refused(f'run this on {branch}, not on {ref}')
    if not re.fullmatch(r'[0-9a-f]{40}', sha):
        raise Refused(f'expected a full commit id, got {sha!r}')


def check_newest(branch, newest, sha):
    """Re-running an old run keeps its commit, which main may have left behind."""
    if newest != sha:
        raise Refused(f'{branch} has moved on from {sha[:8]} to {newest[:8]}. Start a new run with '
                      'Run workflow instead of re-running this one')


def check_notes(version, changelog, section, waiting):
    headings = re.findall(r'^##\s+\[([^\]]+)\]', changelog, re.M)
    if headings.count(version) > 1:
        # Only the first would reach the release page.
        raise Refused(f'CHANGELOG.md has more than one section for {version}: join them')
    if waiting or 'Unreleased' in headings:
        raise Refused(f'some notes are not in the {version} section yet: fold changelog.d/ and '
                      '[Unreleased] into it first (CONTRIBUTING.md, "Cutting a release")')
    if not section:
        raise Refused(f'CHANGELOG.md has no section for {version}')


def check_unused(tag, refs, releases):
    if any(ref.get('ref') == f'refs/tags/{tag}' for ref in refs):
        raise Refused(f'{tag} exists already. If its build failed by chance, re-run the failed jobs of '
                      f'its release run. If it has no release run, start one: Actions, release, Run '
                      f'workflow, on the tag {tag}. If the code has to change, delete the tag and its '
                      'draft release first')
    if any(release.get('tag_name') == tag for release in releases):
        raise Refused(f'a release or draft named {tag} exists already')


def check_green(workflow, runs, branch, sha):
    """The newest run of `workflow` on this commit of main must have passed."""
    name = workflow.removesuffix('.yml')
    runs = [run for run in runs
            if run.get('head_sha') == sha and run.get('head_branch') == branch
            and run.get('event') in ('push', 'schedule', 'workflow_dispatch')
            and run.get('path', '').split('@')[0] == f'.github/workflows/{workflow}']
    if not runs:
        raise Refused(f'{name} has not run on {sha[:8]}. Start it from the Actions page '
                      f'({name}, Run workflow, on {branch}) and come back when it is green')
    newest = max(runs, key=lambda run: run['id'])
    if newest.get('status') != 'completed':
        raise Refused(f'{name} is still running on {sha[:8]}: {newest.get("html_url")}')
    if newest.get('conclusion') != 'success':
        raise Refused(f'{name} ended as {newest.get("conclusion")} on {sha[:8]}: {newest.get("html_url")}')


def start(api, tag, sha):
    """Tag the commit, then build the tag.

    A tag made with the workflow's own token starts nothing by itself, so
    release.yml is started on it. If GitHub refuses that, the tag is taken back:
    left behind, it would block the next try. Without a clear refusal the build
    may be running, and it needs its tag.
    """
    api('git/refs', {'ref': f'refs/tags/{tag}', 'sha': sha})
    try:
        api('actions/workflows/release.yml/dispatches', {'ref': f'refs/tags/{tag}'})
    except subprocess.SubprocessError as error:
        said = f'GitHub said: {detail(error)}'
        look = (f'Look for a run on {tag} under Actions, release. If there is none, press Run workflow '
                f'there and choose the tag {tag}')
        if not re.search(r'\(HTTP 4\d\d\)', said):
            raise Refused(f'{tag} was made, but it is not clear whether its build started. {look}. {said}')
        try:
            api(f'git/refs/tags/{tag}', method='DELETE')
        except subprocess.SubprocessError:
            raise Refused(f'the build of {tag} did not start and the tag could not be removed. {look}. {said}')
        raise Refused(f'the build of {tag} did not start, so the tag was removed again. {said}')


def detail(error):
    return ' '.join((getattr(error, 'stderr', '') or str(error)).split())


def github(repo):
    def api(path, body=None, method=None):
        command = ['gh', 'api', '--method', method or ('POST' if body else 'GET'), f'repos/{repo}/{path}']
        if body:
            command += ['--input', '-']
        done = subprocess.run(command, input=json.dumps(body) if body else None, check=True,
                              capture_output=True, text=True, timeout=60)
        return json.loads(done.stdout) if done.stdout.strip() else None
    return api


def node(*command, check=True):
    done = subprocess.run(['node', *command], cwd=ROOT, check=check, capture_output=True, text=True, timeout=60)
    return done.stdout.strip() if done.returncode == 0 else ''


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    for name in ('repo', 'sha', 'event', 'ref', 'default-branch'):
        parser.add_argument(f'--{name}', required=True)
    parser.add_argument('--check-only', action='store_true', help='stop before the tag is made')
    args = parser.parse_args()
    api = github(args.repo)
    try:
        check_context(args.event, args.ref, args.default_branch, args.sha)
        check_newest(args.default_branch, api(f'git/ref/heads/{args.default_branch}')['object']['sha'], args.sha)
        version = node('scripts/check-version.mjs', '--print')
        tag = f'v{version}'
        check_notes(version, (ROOT / 'CHANGELOG.md').read_text(encoding='utf-8'),
                    node('scripts/changelog-section.mjs', version, check=False),
                    any(path.name != 'README.md' for path in (ROOT / 'changelog.d').glob('*')))
        check_unused(tag, api(f'git/matching-refs/tags/{tag}'), api('releases?per_page=100'))
        for workflow in CHECKS:
            runs = api(f'actions/workflows/{workflow}/runs?head_sha={args.sha}&per_page=100')
            check_green(workflow, runs['workflow_runs'], args.default_branch, args.sha)
        if args.check_only:
            print(f'{tag} can be released from {args.sha}.')
            return
        start(api, tag, args.sha)
    except Refused as reason:
        parser.exit(1, f'::error::Stopped: {reason}\n')
    except subprocess.SubprocessError as error:
        parser.exit(1, f'::error::Not released: {detail(error)}\n')
    print(f'Tagged {args.sha} as {tag} and started its build: '
          f'https://github.com/{args.repo}/actions/workflows/release.yml\n\n'
          f'When the build is done, {tag} is a draft at https://github.com/{args.repo}/releases. '
          'Nobody sees it until you publish it.')


if __name__ == '__main__':
    main()
