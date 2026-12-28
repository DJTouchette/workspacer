#!/usr/bin/env python3
"""Regressions for scripts/aur-update.py and the AUR PKGBUILD (no network,
no makepkg: bash sources the PKGBUILD the way makepkg would)."""
import contextlib
import hashlib
import importlib.util
import io
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

SCRIPT = Path(__file__).with_name('aur-update.py')
spec = importlib.util.spec_from_file_location('aur_update', SCRIPT)
aur = importlib.util.module_from_spec(spec)
spec.loader.exec_module(aur)

PKGBUILD = aur.PACKAGE / 'PKGBUILD'
X64, ARM = 'a' * 64, 'b' * 64


def quiet(function, *args):
    with contextlib.redirect_stderr(io.StringIO()), contextlib.redirect_stdout(io.StringIO()):
        return function(*args)


class RenderTests(unittest.TestCase):
    def test_fills_version_pkgrel_and_each_arch_checksum(self):
        text = aur.render(PKGBUILD.read_text(), '1.2.3', 2, {'x86_64': X64, 'aarch64': ARM})
        lines = text.splitlines()
        self.assertIn('pkgver=1.2.3', lines)
        self.assertIn('pkgrel=2', lines)
        self.assertIn(f"sha256sums_x86_64=('{X64}')", lines)
        self.assertIn(f"sha256sums_aarch64=('{ARM}')", lines)
        self.assertNotIn('SKIP', text)
        # Everything else is the committed PKGBUILD, unchanged.
        before = [l for l in PKGBUILD.read_text().splitlines()
                  if not l.startswith(('pkgver=', 'pkgrel=', 'sha256sums_'))]
        after = [l for l in lines if not l.startswith(('pkgver=', 'pkgrel=', 'sha256sums_'))]
        self.assertEqual(before, after)

    def test_refuses_what_the_aur_must_never_get(self):
        good = {'x86_64': X64, 'aarch64': ARM}
        template = PKGBUILD.read_text()
        for version in ('1.2.3-nightly.202612050800', 'v1.2.3', '1.2', ''):
            with self.assertRaises(aur.UpdateError, msg=version):
                aur.render(template, version, 1, good)
        with self.assertRaises(aur.UpdateError):
            aur.render(template, '1.2.3', 1, {'x86_64': X64, 'aarch64': 'SKIP'})
        with self.assertRaises(aur.UpdateError):
            aur.render(template, '1.2.3', 1, {'x86_64': X64})
        with self.assertRaises(aur.UpdateError):
            aur.render(template, '1.2.3', 0, good)
        with self.assertRaises(aur.UpdateError):
            aur.render(template.replace('pkgrel=1\n', ''), '1.2.3', 1, good)


class ArchiveTests(unittest.TestCase):
    def setUp(self):
        self.dir = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.dir, True)
        for arch, body in (('x64', b'x64 archive'), ('arm64', b'arm64 archive')):
            name = f'workspacer-1.2.3-linux-{arch}.tar.gz'
            (self.dir / name).write_bytes(body)
            digest = hashlib.sha256(body).hexdigest()
            (self.dir / f'{name}.sha256').write_text(f'{digest}  {name}\n')

    def test_hashes_each_archive_and_agrees_with_its_sha256(self):
        sums = aur.sums_from_dir(self.dir, '1.2.3')
        self.assertEqual(sums, {'x86_64': hashlib.sha256(b'x64 archive').hexdigest(),
                                'aarch64': hashlib.sha256(b'arm64 archive').hexdigest()})

    def test_a_disagreeing_or_missing_archive_fails(self):
        (self.dir / 'workspacer-1.2.3-linux-arm64.tar.gz').write_bytes(b'tampered')
        with self.assertRaises(aur.UpdateError):
            aur.sums_from_dir(self.dir, '1.2.3')
        (self.dir / 'workspacer-1.2.3-linux-arm64.tar.gz').unlink()
        with self.assertRaises(aur.UpdateError):
            aur.sums_from_dir(self.dir, '1.2.3')

    def test_main_writes_a_complete_package(self):
        out = self.dir / 'out'
        self.assertEqual(quiet(aur.main, ['--version', '1.2.3', '--from-dir', str(self.dir),
                                          '--out', str(out)]), 0)
        srcinfo = (out / '.SRCINFO').read_text()
        x64 = hashlib.sha256(b'x64 archive').hexdigest()
        self.assertIn(f'\tsha256sums_x86_64 = {x64}\n', srcinfo)
        self.assertIn('\tsource_x86_64 = workspacer-1.2.3-linux-x64.tar.gz::'
                      'https://github.com/DJTouchette/workspacer/releases/download/v1.2.3/'
                      'workspacer-1.2.3-linux-x64.tar.gz\n', srcinfo)
        self.assertEqual(srcinfo, aur.srcinfo(out / 'PKGBUILD'))
        self.assertNotEqual(quiet(aur.main, ['--version', '1.2.3-nightly.1', '--from-dir',
                                             str(self.dir), '--out', str(out)]), 0)


class SrcinfoTests(unittest.TestCase):
    def test_committed_srcinfo_matches_the_committed_pkgbuild(self):
        self.assertEqual((aur.PACKAGE / '.SRCINFO').read_text(), aur.srcinfo(PKGBUILD))
        self.assertEqual(quiet(aur.main, ['--check']), 0)

    def test_layout_follows_makepkg(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / 'PKGBUILD'
            path.write_text(
                "pkgname=demo-bin\npkgver=1.0.0\npkgrel=1\npkgdesc='  two   spaces '\n"
                "arch=('x86_64' 'aarch64')\nurl='https://example.invalid'\nlicense=('MIT')\n"
                "depends=('a' 'b')\noptdepends=('git: worktrees')\n"
                "source_x86_64=(\"x::${url}/x\")\nsha256sums_x86_64=('1')\n"
                "depends_aarch64=('c')\nsource_aarch64=(\"y::${url}/y\")\nsha256sums_aarch64=('2')\n"
                "package() { :; }\n")
            self.assertEqual(aur.srcinfo(path), (
                'pkgbase = demo-bin\n'
                '\tpkgdesc = two spaces\n'
                '\tpkgver = 1.0.0\n'
                '\tpkgrel = 1\n'
                '\turl = https://example.invalid\n'
                '\tarch = x86_64\n'
                '\tarch = aarch64\n'
                '\tlicense = MIT\n'
                '\tdepends = a\n'
                '\tdepends = b\n'
                '\toptdepends = git: worktrees\n'
                '\tsource_x86_64 = x::https://example.invalid/x\n'
                '\tsha256sums_x86_64 = 1\n'
                '\tsource_aarch64 = y::https://example.invalid/y\n'
                '\tdepends_aarch64 = c\n'
                '\tsha256sums_aarch64 = 2\n'
                '\n'
                'pkgname = demo-bin\n'))


class PackageFunctionTests(unittest.TestCase):
    """package() against the layout package-linux.sh writes."""

    @staticmethod
    def completions(tool):
        return (f'share/bash-completion/completions/{tool}', f'share/zsh/site-functions/_{tool}',
                f'share/fish/vendor_completions.d/{tool}.fish')

    def run_package(self, carch, release_arch, shim=True):
        tmp = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, tmp, True)
        tree = tmp / 'src' / f'workspacer-0.170.1-linux-{release_arch}'
        files = {
            'lib/workspacer-native/wks-native': 0o755,
            'lib/workspacer-native/build-stamp.json': 0o644,
            'share/applications/workspacer-native.desktop': 0o644,
            'share/icons/hicolor/scalable/apps/workspacer-native.svg': 0o644,
            'share/licenses/workspacer-native/LICENSE': 0o644,
            'share/licenses/workspacer-native/Inter-LICENSE.txt': 0o644,
            'README.txt': 0o644, 'install.sh': 0o755, 'uninstall.sh': 0o755,
        }
        for tool in ('workspacer', 'wks-tui'):
            files[f'lib/workspacer-native/{tool}'] = 0o755
            files.update({path: 0o644 for path in self.completions(tool)})
        if shim:
            files['lib/workspacer-native/wks-shim'] = 0o755
        for name, mode in files.items():
            path = tree / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(name)
            path.chmod(mode)
        pkgdir = tmp / 'pkg'
        pkgdir.mkdir()
        subprocess.run(['bash', '--noprofile', '--norc', '-c',
                        'set -e; source "$1"; cd "$srcdir"; package', 'package', str(PKGBUILD)],
                       env={'PATH': os.environ['PATH'], 'CARCH': carch, 'srcdir': str(tmp / 'src'),
                            'pkgdir': str(pkgdir)}, check=True)
        return pkgdir, {str(p.relative_to(pkgdir)) for p in pkgdir.rglob('*') if not p.is_dir()}

    def test_installs_the_release_binary_launcher_icon_and_licences(self):
        for carch, release_arch in (('x86_64', 'x64'), ('aarch64', 'arm64')):
            pkgdir, installed = self.run_package(carch, release_arch)
            self.assertEqual(installed, {
                'usr/bin/wks-native',
                'usr/lib/workspacer-native/wks-native',
                'usr/lib/workspacer-native/wks-shim',
                'usr/lib/workspacer-native/build-stamp.json',
                'usr/share/applications/workspacer-native.desktop',
                'usr/share/icons/hicolor/scalable/apps/workspacer-native.svg',
                'usr/share/licenses/workspacer-bin/LICENSE',
                'usr/share/licenses/workspacer-bin/Inter-LICENSE.txt',
                *(f'usr/{folder}/{tool}' for folder in ('bin', 'lib/workspacer-native')
                  for tool in ('workspacer', 'wks-tui')),
                *(f'usr/{path}' for tool in ('workspacer', 'wks-tui') for path in self.completions(tool)),
            })
            for tool in ('workspacer', 'wks-tui'):
                self.assertEqual(os.readlink(pkgdir / 'usr/bin' / tool), f'/usr/lib/workspacer-native/{tool}')
            self.assertEqual(os.readlink(pkgdir / 'usr/bin/wks-native'),
                             '/usr/lib/workspacer-native/wks-native')
            self.assertEqual((pkgdir / 'usr/lib/workspacer-native/wks-shim').stat().st_mode & 0o777, 0o755)

    def test_an_archive_without_the_shim_still_packages(self):
        _, installed = self.run_package('x86_64', 'x64', shim=False)
        self.assertNotIn('usr/lib/workspacer-native/wks-shim', installed)
        self.assertIn('usr/lib/workspacer-native/wks-native', installed)

    def test_pkgbuild_parses(self):
        subprocess.run(['bash', '-n', str(PKGBUILD)], check=True)


if __name__ == '__main__':
    unittest.main()
