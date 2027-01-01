#!/usr/bin/env python3
"""Pack the miner already built for the desktop client as a terminal download.

  python3 scripts/ops/pack-terminal-miner.py <linux-x86_64|win-x64|mac-arm64|mac-x64> [resources] [out]

The Linux archive also carries libOpenCL.so.1: the miner looks for it next to
itself, and a plain desktop often has none.
"""
import io
import json
import sys
import tarfile
import zipfile
from pathlib import Path

DESKTOP = Path(__file__).resolve().parents[2] / "clients" / "desktop"
FILES = {
    "linux-x86_64": ["zion-miner", "libOpenCL.so.1"],
    "win-x64": ["zion-miner.exe"],
    "mac-arm64": ["zion-miner"],
    "mac-x64": ["zion-miner"],
}


def pack(platform, resources, out, version):
    out.mkdir(parents=True, exist_ok=True)
    files = [(name, (resources / name).read_bytes(), 0o755) for name in FILES[platform]]
    files.append(("BUILD-INFO.txt", (resources / "BUILD-INFO.txt").read_bytes(), 0o644))
    files.append(("LICENSE", (DESKTOP.parents[1] / "LICENSE").read_bytes(), 0o644))
    base = f"zion-miner-{version}-{platform}"
    if platform.startswith("win"):
        target = out / f"{base}.zip"
        with zipfile.ZipFile(target, "w", zipfile.ZIP_DEFLATED) as archive:
            for name, data, _ in files:
                archive.writestr(name, data)
    else:
        target = out / f"{base}.tar.gz"
        with tarfile.open(target, "w:gz") as archive:
            for name, data, mode in files:
                item = tarfile.TarInfo(name)
                item.size, item.mode = len(data), mode
                archive.addfile(item, io.BytesIO(data))
    return target


if __name__ == "__main__":
    if len(sys.argv) < 2 or sys.argv[1] not in FILES:
        raise SystemExit(__doc__)
    args = [Path(arg).resolve() for arg in sys.argv[2:]]
    resources = args[0] if args else DESKTOP / "resources"
    out = args[1] if len(args) > 1 else DESKTOP / "release-local"
    print(pack(sys.argv[1], resources, out, json.loads((DESKTOP / "package.json").read_text())["version"]))
