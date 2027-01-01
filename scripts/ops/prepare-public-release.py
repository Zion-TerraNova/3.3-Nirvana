#!/usr/bin/env python3
"""Check all selected Actions jobs before preparing a public release."""
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import sys

DESKTOP = {
    "linux": (".AppImage", ".deb"),
    "windows": (".exe", ".zip"),
    "macos": (".dmg", ".zip"),
    "macos-x64": (".dmg", ".zip"),
}
ARCHIVES = ("linux-x86_64", "linux-arm64", "windows", "macos-arm64", "macos-x86_64")


def merge_mac_updater_yamls(paths):
    """Merge `latest-mac.yml` z arm64 a x64 jobů do jednoho updater feedu."""
    header, blocks, tail, seen = [], [], [], set()
    for idx, path in enumerate(paths):
        lines = path.read_text(encoding="utf-8").splitlines()
        if idx == 0:
            header = [line for line in lines if line.startswith("version:")]
        i = 0
        while i < len(lines):
            if lines[i].startswith("  - url: "):
                block = [lines[i]]
                j = i + 1
                while j < len(lines) and lines[j].startswith("    "):
                    block.append(lines[j])
                    j += 1
                url = lines[i].split("url: ", 1)[1]
                if url not in seen:
                    seen.add(url)
                    blocks.extend(block)
                i = j
            else:
                i += 1
        if idx == 0:
            tail = [line for line in lines if line.startswith(("path:", "sha512:", "releaseDate:"))]
    return "\n".join(header + ["files:"] + blocks + tail) + "\n"


def prepare(kind, results, root, version, notes):
    if kind not in ("cli", "miner", "desktop"):
        raise ValueError("Unknown release type")
    platforms = DESKTOP if kind == "desktop" else ARCHIVES
    if set(results) != {"build-" + key for key in platforms}:
        raise ValueError("Unexpected job list")
    files = {}
    mac_updater_yamls = []
    for key in platforms:
        state = results["build-" + key]["result"]
        if state == "skipped":
            continue
        if state != "success":
            raise ValueError(f"{key} did not succeed")
        target = "windows-x86_64" if kind != "desktop" and key == "windows" else key
        directory = root / f"{kind}-{target}"
        if directory.is_symlink() or not directory.is_dir():
            raise ValueError(f"Missing artifact {directory.name}")
        names = set()
        for item in directory.iterdir():
            if (item.is_symlink() or not item.is_file() or not item.stat().st_size
                    or not re.fullmatch(r"[a-zA-Z0-9][a-zA-Z0-9._+-]*", item.name)):
                raise ValueError(f"Invalid or empty artifact {item}")
            if item.name == "latest-mac.yml" and kind == "desktop":
                mac_updater_yamls.append(item)
                continue
            if item.name in files:
                raise ValueError(f"Duplicate asset {item.name}")
            names.add(item.name)
            files[item.name] = item
        if kind == "desktop":
            required = DESKTOP[key]
            # Terminal miner from the same build, see pack-terminal-miner.py.
            terminal = {n for n in names if re.fullmatch(r"zion-miner-[\d.]+-[a-z0-9_-]+\.(tar\.gz|zip)", n)}
            if len(terminal) != 1:
                raise ValueError(f"Missing terminal miner for {key}")
            names -= terminal
            if any(not any(n.endswith(ext) for n in names) for ext in required):
                raise ValueError(f"Incomplete desktop build for {key}")
            for name in names:
                if name in ("latest.yml", "latest-mac.yml", "latest-linux.yml"):
                    continue
                if not name.startswith("zion-boost-miner-") or not name.endswith((*required, ".blockmap")):
                    raise ValueError(f"Unexpected desktop asset {name}")
        else:
            ext = ".zip" if key == "windows" else ".tar.gz"
            if names != {f"zion-{kind}-v{version}-{target}{ext}"}:
                raise ValueError(f"Wrong archive for {target}")
    if not files:
        raise ValueError("No build selected")
    if mac_updater_yamls:
        merged = root / "merged-latest-mac.yml"
        merged.write_text(merge_mac_updater_yamls(mac_updater_yamls), encoding="utf-8")
        files["latest-mac.yml"] = merged
    # Clients up to 3.3.9 ask for `stable*.yml`; without the copies they never
    # see an update.
    for name in [n for n in files if n.startswith("latest") and n.endswith(".yml")]:
        files["stable" + name[len("latest"):]] = files[name]

    release = root / "release"
    release.mkdir()
    with (release / "SHA256SUMS.txt").open("x", encoding="utf-8") as sums:
        for name, source in sorted(files.items()):
            dest = release / name
            shutil.copyfile(source, dest)
            digest = hashlib.sha256()
            with dest.open("rb") as stream:
                for chunk in iter(lambda: stream.read(1024 * 1024), b""):
                    digest.update(chunk)
            sums.write(f"{digest.hexdigest()}  {name}\n")
    downloads = [f"- `{name}`" for name in sorted(files) if not name.endswith((".yml", ".blockmap"))]
    (root / "release-notes.md").write_text(
        notes.strip() + "\n\n### Downloads\n\n" + "\n".join(downloads)
        + "\n\nVerify downloads against `SHA256SUMS.txt`.\n", encoding="utf-8")


if __name__ == "__main__":
    prepare(sys.argv[1], json.loads(os.environ["BUILD_RESULTS"]), Path.cwd(),
            os.getenv("VERSION"), os.environ["RELEASE_NOTES"])
