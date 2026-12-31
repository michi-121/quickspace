"""Writes latest.json, which tells the in-app updater where the signed builds are.

    python3 .github/latest_json.py <version> <notes file> <folder with the builds>

Fails when a build or its signature is missing, or a file name isn't the version's.
"""

import datetime
import json
import pathlib
import sys

REPO = "https://github.com/michi-121/quickspace/releases/download"


def files(version: str) -> dict[str, str]:
    return {
        # An .msi install is updated by an .msi, or there would be two of them.
        "windows-x86_64-msi": f"QuickSpace_{version}_x64_en-US.msi",
        "windows-x86_64": f"QuickSpace_{version}_x64-setup.exe",
        "darwin-aarch64": "QuickSpace_aarch64.app.tar.gz",
        "darwin-x86_64": "QuickSpace_x64.app.tar.gz",
    }


def latest(version: str, notes: str, folder: pathlib.Path) -> dict:
    platforms = {}
    for target, name in files(version).items():
        for file in (name, f"{name}.sig"):
            if not (folder / file).is_file():
                sys.exit(f"{file} is missing")
        signature = (folder / f"{name}.sig").read_text(encoding="utf-8").strip()
        if not signature:
            sys.exit(f"{name}.sig is empty")
        platforms[target] = {"signature": signature, "url": f"{REPO}/v{version}/{name}"}
    now = datetime.datetime.now(datetime.timezone.utc)
    return {
        "version": version,
        "notes": notes.strip(),
        "pub_date": now.strftime("%Y-%m-%dT%H:%M:%SZ"),
        "platforms": platforms,
    }


if __name__ == "__main__":
    version, notes, folder = sys.argv[1], pathlib.Path(sys.argv[2]), pathlib.Path(sys.argv[3])
    data = latest(version, notes.read_text(encoding="utf-8"), folder)
    (folder / "latest.json").write_text(json.dumps(data, indent=2), encoding="utf-8")
    print("\n".join(f"{k}: {v['url']}" for k, v in data["platforms"].items()))
