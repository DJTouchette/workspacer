#!/usr/bin/env python3
"""Programs one release job builds and another packages, with a receipt.

  build-input.py pack DIR --kind K --platform P --version V FILE...
  build-input.py verify DIR --kind K --platform P --version V NAME...

`pack` copies the files to DIR and writes DIR/receipt.json: their hashes, the
commit and run (GITHUB_SHA, GITHUB_RUN_ID), and the compiler. `verify` refuses
anything but exactly the named files from this commit, run, version and platform,
makes them executable again (an artifact loses that) and prints the compiler.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys


def sha256(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def identity(args):
    return {'kind': args.kind, 'platform': args.platform, 'version': args.version,
            'commit': os.environ['GITHUB_SHA'], 'run': os.environ['GITHUB_RUN_ID']}


def pack(args):
    args.dir.mkdir(parents=True)  # must be new: nothing unrecorded gets in
    files = {}
    for source in map(Path, args.files):
        if source.name in files:
            raise SystemExit(f'two files named {source.name}')
        shutil.copy2(source, args.dir / source.name)
        files[source.name] = sha256(args.dir / source.name)
    rustc = subprocess.run(['rustc', '--version'], check=True, capture_output=True, text=True).stdout.strip()
    receipt = {**identity(args), 'rustc': rustc, 'files': files}
    (args.dir / 'receipt.json').write_text(json.dumps(receipt, indent=2) + '\n')
    print(json.dumps(receipt, indent=2))


def verify(args):
    receipt = json.loads((args.dir / 'receipt.json').read_text())
    for key, wanted in identity(args).items():
        if receipt.get(key) != wanted:
            raise SystemExit(f'{args.dir}: {key} is {receipt.get(key)!r}, not {wanted!r}')
    if not receipt.get('rustc'):
        raise SystemExit(f'{args.dir}: no compiler recorded')
    recorded = receipt['files']
    present = {str(path.relative_to(args.dir)) for path in args.dir.rglob('*') if not path.is_dir()}
    for what, names in (('recorded', set(recorded)), ('present', present - {'receipt.json'})):
        if names != set(args.files):
            raise SystemExit(f'{args.dir}: files {what} are {sorted(names)}, not {sorted(args.files)}')
    for name, wanted in recorded.items():
        path = args.dir / name
        if path.is_symlink() or sha256(path) != wanted:
            raise SystemExit(f'{path}: not the file that was built')
        path.chmod(0o755)
    print(receipt['rustc'])


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(required=True)
    for name, run in (('pack', pack), ('verify', verify)):
        command = commands.add_parser(name)
        command.set_defaults(run=run)
        command.add_argument('dir', type=Path)
        for option in ('--kind', '--platform', '--version'):
            command.add_argument(option, required=True)
        command.add_argument('files', nargs='+')
    args = parser.parse_args()
    args.run(args)


if __name__ == '__main__':
    sys.exit(main())
