#!/usr/bin/env python3
"""Generate/check services/hub-rs/assets/launch-instructions.json.

Sources (edit these, then rerun this script):
  services/hub-rs/assets/skills/        the agent skill plugins (plugins.json
                                        names each plugin's skills)
  services/hub-rs/assets/manager-doctrine.md
                                        the Fleet Manager doctrine, verbatim
The bundle version is a hash of the plugin files, so editing a skill gives it
a new content-addressed directory under ~/.workspacer/agent-skills/.
"""
import argparse
import hashlib
import json
import pathlib

root = pathlib.Path(__file__).resolve().parents[1]
parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("--check", action="store_true")
args = parser.parse_args()
assets_dir = root / "services/hub-rs/assets"
# Read exact UTF-8 bytes, including any CRLF. Locale-default text I/O can
# change both Unicode content and the immutable version on Windows.
def utf8(path):
    return path.read_bytes().decode("utf-8")

skills_dir = assets_dir / "skills"
plugins = json.loads(utf8(skills_dir / "plugins.json"))
files = {}
members = {}
instructions = {}
for plugin, spec in plugins.items():
    skills = list(spec["skills"])
    members[plugin] = skills
    manifest = {"name": plugin, "description": spec["description"]}
    files[f"{plugin}/.claude-plugin/plugin.json"] = json.dumps(manifest, ensure_ascii=False, indent=2) + "\n"
    for skill in skills:
        base = skills_dir / skill
        for path in base.rglob("*"):
            if path.is_file():
                files[f"{plugin}/skills/{skill}/{path.relative_to(base).as_posix()}"] = utf8(path)
    uses = list(spec["skills"].items())
    instructions[plugin] = {
        "native": "Workspacer loads these skills into this session: "
        + ", ".join(f"{skill} ({use})" for skill, use in uses)
        + ". If one is missing from your available skills, read its SKILL.md under {dir}.",
        "pointer": "Workspacer provides these skills: "
        + ", ".join(
            f"{'and ' if i == len(uses) - 1 else ''}read {{skill:{skill}}} {use}"
            for i, (skill, use) in enumerate(uses)
        )
        + ".",
    }
files = {key: files[key] for key in sorted(files)}
version = hashlib.sha256(json.dumps(files, ensure_ascii=False, separators=(",", ":")).encode()).hexdigest()[:16]
doctrine = utf8(assets_dir / "manager-doctrine.md")
if doctrine.endswith("\r\n"):
    doctrine = doctrine[:-2]
elif doctrine.endswith("\n"):
    doctrine = doctrine[:-1]
if "SELECTED FLEET POLICY: " not in doctrine:
    raise SystemExit("manager-doctrine.md must name the SELECTED FLEET POLICY")
assets = {
    "version": version,
    "plugins": members,
    "instructions": instructions,
    "files": files,
    "manager": doctrine,
}
target = root / "services/hub-rs/assets/launch-instructions.json"
text = json.dumps(assets, ensure_ascii=False, indent=2) + "\n"
if args.check:
    if not target.exists() or target.read_bytes() != text.encode("utf-8"):
        raise SystemExit("Rust launch assets are stale; run scripts/generate-rust-launch-assets.py")
else:
    target.write_bytes(text.encode("utf-8"))
