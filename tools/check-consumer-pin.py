#!/usr/bin/env python3
"""Verify a consumer's locked Runtrell Git dependencies against this release."""

import argparse
from collections import Counter
import json
from pathlib import Path
import re
import sys
import tomllib


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("lockfile", type=Path, help="consumer Cargo.lock")
    parser.add_argument("git_url", help="trusted repository URL without a query or fragment")
    parser.add_argument("commit", help="full resolved release commit")
    parser.add_argument("required", nargs="+", help="Runtrell crates the consumer expects to use")
    args = parser.parse_args()
    if re.fullmatch(r"[0-9a-f]{40}", args.commit) is None:
        parser.error("commit must be a full lowercase Git SHA")
    if "?" in args.git_url or "#" in args.git_url or args.git_url.startswith("git+"):
        parser.error("git_url must be the bare Git repository URL")

    manifest_path = Path(__file__).resolve().parent.parent / "docs/adoption/consumer-compatibility.json"
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    release_crates = set(manifest["crates"])
    required = set(args.required)
    unknown = required - release_crates
    if unknown:
        parser.error("unknown Runtrell crates: " + ", ".join(sorted(unknown)))

    try:
        with args.lockfile.open("rb") as lockfile:
            packages = tomllib.load(lockfile).get("package", [])
    except (OSError, tomllib.TOMLDecodeError) as error:
        parser.error(f"cannot read Cargo.lock: {error}")

    errors = []
    seen = Counter()
    for package in packages:
        name = package["name"]
        if name not in release_crates:
            continue
        seen[name] += 1
        if package["version"] != manifest["release"]:
            errors.append(f"{name}: expected release {manifest['release']}")
        source, separator, commit = package.get("source", "").partition("#")
        if (source.partition("?")[0], separator, commit) != (f"git+{args.git_url}", "#", args.commit):
            errors.append(f"{name}: expected the selected Git URL and commit")
    errors.extend(f"{name}: multiple locked copies" for name, count in seen.items() if count > 1)
    errors.extend(f"{name}: required crate is missing" for name in sorted(required - seen.keys()))
    if errors:
        print("\n".join(errors), file=sys.stderr)
        return 1

    crates = ", ".join(sorted(seen))
    print(f"Verified Runtrell {manifest['release']} at {args.commit} ({crates})")
    return 0


if __name__ == "__main__":
    sys.exit(main())
