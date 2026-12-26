#!/usr/bin/env python3
"""Has a pull request already tested exactly the tree this push to main has?

  python3 scripts/ci-tested.py WORKFLOW.yml 'JOB NAME'     prints tested=true|false

GitHub allows this repository five Macs at once, and most merges put on main a
tree the pull request's own Mac jobs just passed on. ci.yml and
native-client.yml ask here before they run the same tests on a Mac again.

Prints true only when all of this holds, and false for anything unexpected:
  - the push is one merge of a branch that already held the rest of main, so
    the tree the pull request was tested as is the tree main has now;
  - the job of that name succeeded in the newest pull request run of that
    branch's last commit that did not skip it;
  - no Cargo.toml, Cargo.lock or workflow changed: main writes the Rust caches,
    and a new dependency set needs a new one.
"""
import json
import os
import subprocess
import sys


def reusable(before, parents, comparison, files, runs, job, jobs_of):
    if len(parents) != 2 or parents[0] != before:
        return False
    if comparison.get('behind_by') != 0 or comparison.get('status') != 'ahead':
        return False
    if not files or any(f.rsplit('/', 1)[-1] in ('Cargo.toml', 'Cargo.lock') or f.startswith('.github/')
                        for f in files):
        return False
    runs = [run for run in runs if run.get('event') == 'pull_request' and run.get('head_sha') == parents[1]]
    for run in sorted(runs, key=lambda run: run['id'], reverse=True):
        for ran in jobs_of(run['id']):
            if ran.get('name') == job and ran.get('conclusion') != 'skipped':
                return ran.get('conclusion') == 'success'
    return False


def main():
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    workflow, job = sys.argv[1:]
    repo = os.environ['GITHUB_REPOSITORY']

    def run(*command):
        return subprocess.run(command, check=True, capture_output=True, text=True, timeout=30).stdout

    def api(path):
        return json.loads(run('gh', 'api', f'repos/{repo}/{path}'))

    tested = False
    try:
        with open(os.environ['GITHUB_EVENT_PATH']) as event:
            before = json.load(event).get('before')
        if os.environ['GITHUB_EVENT_NAME'] == 'push':
            parents = run('git', 'rev-parse', 'HEAD^@').split()
            if len(parents) == 2:
                tested = reusable(
                    before, parents, api(f'compare/{parents[0]}...{parents[1]}?per_page=1'),
                    run('git', 'diff', '--name-only', '--no-renames', parents[0], 'HEAD').splitlines(),
                    api(f'actions/workflows/{workflow}/runs?head_sha={parents[1]}&per_page=100')['workflow_runs'],
                    job, lambda run_id: api(f'actions/runs/{run_id}/jobs?per_page=100')['jobs'])
    except (OSError, KeyError, ValueError, subprocess.SubprocessError) as error:
        print(f'Not reusing an earlier result: {error}', file=sys.stderr)
    print(f'tested={"true" if tested else "false"}')


if __name__ == '__main__':
    main()
