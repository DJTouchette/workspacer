#!/usr/bin/env python3
"""Fill the AUR PKGBUILD for a stable release and write its .SRCINFO.

packaging/aur/workspacer-bin/PKGBUILD is the package's source, with
placeholder pkgver/pkgrel/checksums. This writes a copy with the release's
values, and the .SRCINFO the AUR requires beside it, into --out:

  # checksums from the release's Linux archives in a directory
  scripts/aur-update.py --version 0.171.0 --from-dir dist --out aur-out
  # or given explicitly
  scripts/aur-update.py --version 0.171.0 --sha256-x86_64 HEX --sha256-aarch64 HEX
  # after editing the committed PKGBUILD: rewrite / verify its .SRCINFO
  scripts/aur-update.py --srcinfo
  scripts/aur-update.py --check

--from-dir reads workspacer-<version>-linux-{x64,arm64}.tar.gz, hashes them,
and requires any .sha256 file beside each to agree. Only plain X.Y.Z
versions are accepted: the AUR package follows stable releases, never the
nightly. The .SRCINFO is generated the way `makepkg --printsrcinfo` writes
it, by sourcing the PKGBUILD in bash; release.yml also regenerates it with
makepkg itself in an Arch container before publishing.
"""

import argparse
import hashlib
from pathlib import Path
import re
import subprocess
import sys

ROOT = Path(__file__).resolve().parent.parent
PACKAGE = ROOT / "packaging" / "aur" / "workspacer-bin"
# pacman arch -> the release archive's arch suffix
ARCHES = {"x86_64": "x64", "aarch64": "arm64"}
VERSION = re.compile(r"[0-9]+\.[0-9]+\.[0-9]+")
SHA256 = re.compile(r"[0-9a-f]{64}")

# The attributes, and their order, of makepkg's srcinfo writer
# (pacman's scripts/libmakepkg/srcinfo.sh.in, global section).
SUMS = ("cksums", "md5sums", "sha1sums", "sha224sums", "sha256sums",
        "sha384sums", "sha512sums", "b2sums")
SINGLE = ("pkgdesc", "pkgver", "pkgrel", "epoch", "url", "install", "changelog")
MULTI = ("arch", "groups", "license", "checkdepends", "makedepends", "depends",
         "optdepends", "provides", "conflicts", "replaces", "noextract", "options",
         "backup", "source", "validpgpkeys") + SUMS
MULTI_ARCH = ("source", "provides", "conflicts", "depends", "replaces", "optdepends",
              "makedepends", "checkdepends") + SUMS

# Sourced with a clean environment; prints NUL-separated name/value pairs.
DUMP = r'''
set -e
source "$1"
emit() { local name=$1 value; shift; for value in "$@"; do printf '%s\0%s\0' "$name" "$value"; done; }
for name in ''' + " ".join(SINGLE) + r'''; do
    if [ -n "${!name-}" ]; then emit "$name" "${!name}"; fi
done
for name in ''' + " ".join(MULTI) + r'''; do
    eval "emit \"\$name\" \"\${$name[@]}\""
done
for a in "${arch[@]}"; do
    [ "$a" = any ] && continue
    for name in ''' + " ".join(MULTI_ARCH) + r'''; do
        eval "emit \"\${name}_\$a\" \"\${${name}_$a[@]}\""
    done
done
emit __pkgbase "${pkgbase:-${pkgname[0]}}"
emit __pkgname "${pkgname[@]}"
'''


class UpdateError(Exception):
    pass


def sha256_file(path):
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for block in iter(lambda: handle.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def archive_name(version, arch):
    return f"workspacer-{version}-linux-{ARCHES[arch]}.tar.gz"


def sums_from_dir(directory, version):
    """sha256 of each arch's release archive, checked against its .sha256."""
    sums = {}
    for arch in ARCHES:
        name = archive_name(version, arch)
        archive = Path(directory) / name
        if not archive.is_file():
            raise UpdateError(f"missing {archive}")
        actual = sha256_file(archive)
        published = archive.with_name(name + ".sha256")
        if published.is_file():
            fields = published.read_text().split()
            if len(fields) != 2 or fields[0].lower() != actual or fields[1].lstrip("*") != name:
                raise UpdateError(f"{published.name} does not match {name}")
        sums[arch] = actual
    return sums


def render(template, version, pkgrel, sums):
    """The PKGBUILD text with this release's pkgver, pkgrel and checksums."""
    if not VERSION.fullmatch(version):
        raise UpdateError(f"not a stable X.Y.Z version: {version!r}")
    if not (isinstance(pkgrel, int) and pkgrel >= 1):
        raise UpdateError("pkgrel must be a positive integer")
    if set(sums) != set(ARCHES):
        raise UpdateError("need a checksum for each of " + ", ".join(ARCHES))
    for arch, value in sums.items():
        if not SHA256.fullmatch(value):
            raise UpdateError(f"not a sha256 for {arch}: {value!r}")
    replacements = [
        (r"^pkgver=.*$", f"pkgver={version}"),
        (r"^pkgrel=.*$", f"pkgrel={pkgrel}"),
    ] + [(rf"^sha256sums_{arch}=\(.*\)$", f"sha256sums_{arch}=('{value}')")
         for arch, value in sorted(sums.items())]
    text = template
    for pattern, line in replacements:
        text, count = re.subn(pattern, line, text, flags=re.MULTILINE)
        if count != 1:
            raise UpdateError(f"PKGBUILD must have exactly one line matching {pattern}")
    return text


def srcinfo(pkgbuild):
    """The .SRCINFO for a PKGBUILD file, as makepkg --printsrcinfo writes it."""
    result = subprocess.run(
        ["bash", "--noprofile", "--norc", "-c", DUMP, "srcinfo", str(pkgbuild)],
        cwd=Path(pkgbuild).parent, env={"PATH": "/usr/bin:/bin"},
        capture_output=True, check=False,
    )
    if result.returncode != 0:
        raise UpdateError("sourcing the PKGBUILD failed: " + result.stderr.decode(errors="replace").strip())
    fields = result.stdout.decode().split("\0")[:-1]
    pairs = list(zip(fields[0::2], fields[1::2]))
    pkgbase = [value for name, value in pairs if name == "__pkgbase"][0]
    names = [value for name, value in pairs if name == "__pkgname"]
    lines = [f"pkgbase = {pkgbase}"]
    for name, value in pairs:
        if not name.startswith("__"):
            # makepkg collapses runs of whitespace and trims each value.
            lines.append(f"\t{name} = {' '.join(value.split())}")
    # Package sections carry only what a package_<name>() overrides, which
    # this PKGBUILD's single package() does not.
    for name in names:
        lines += ["", f"pkgname = {name}"]
    return "\n".join(lines) + "\n"


def write_package(out, text):
    out = Path(out)
    out.mkdir(parents=True, exist_ok=True)
    (out / "PKGBUILD").write_text(text)
    (out / ".SRCINFO").write_text(srcinfo(out / "PKGBUILD"))


def parse_args(argv):
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--version", help="the stable release version, X.Y.Z (no leading v)")
    parser.add_argument("--pkgrel", type=int, default=1)
    parser.add_argument("--from-dir", type=Path, help="directory holding the release's Linux archives")
    for arch in ARCHES:
        parser.add_argument(f"--sha256-{arch}", dest=f"sha_{arch}")
    parser.add_argument("--template", type=Path, default=PACKAGE / "PKGBUILD")
    parser.add_argument("--out", type=Path, default=PACKAGE,
                        help="where PKGBUILD and .SRCINFO are written (default: in place)")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--check", action="store_true",
                      help="only verify the committed .SRCINFO matches the committed PKGBUILD")
    mode.add_argument("--srcinfo", action="store_true",
                      help="only rewrite the committed .SRCINFO from the committed PKGBUILD")
    args = parser.parse_args(argv)
    explicit = {arch: getattr(args, f"sha_{arch}") for arch in ARCHES}
    if args.check or args.srcinfo:
        return args, None
    if not args.version:
        parser.error("--version is required")
    if args.from_dir and any(explicit.values()):
        parser.error("use --from-dir or the --sha256-* flags, not both")
    if not args.from_dir and not all(explicit.values()):
        parser.error("give --from-dir, or every --sha256-* flag")
    return args, explicit


def main(argv=None):
    args, explicit = parse_args(sys.argv[1:] if argv is None else argv)
    try:
        if args.version is not None and not VERSION.fullmatch(args.version):
            raise UpdateError(f"not a stable X.Y.Z version: {args.version!r}")
        if args.check or args.srcinfo:
            expected = srcinfo(PACKAGE / "PKGBUILD")
            if args.srcinfo:
                (PACKAGE / ".SRCINFO").write_text(expected)
                return 0
            if expected != (PACKAGE / ".SRCINFO").read_text():
                print("packaging/aur/workspacer-bin/.SRCINFO is stale: run "
                      "scripts/aur-update.py --srcinfo", file=sys.stderr)
                return 1
            return 0
        sums = sums_from_dir(args.from_dir, args.version) if args.from_dir else \
            {arch: value.lower() for arch, value in explicit.items()}
        text = render(args.template.read_text(), args.version, args.pkgrel, sums)
        write_package(args.out, text)
    except UpdateError as error:
        print(f"aur-update: {error}", file=sys.stderr)
        return 1
    print(args.out / "PKGBUILD")
    return 0


if __name__ == "__main__":
    sys.exit(main())
