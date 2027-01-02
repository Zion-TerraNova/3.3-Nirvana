#!/usr/bin/env python3
"""Scan tracked and untracked active-source files with gitleaks.

Build artefacts, node_modules, ignored files and historical archives are excluded
by scanning only active source prefixes. Untracked files are included so a new
security fix cannot bypass the gate merely because it has not been staged yet.
Known test-vector false positives are allowlisted by file + rule; every other
finding fails the gate.
"""
from __future__ import annotations

import json
import os
import shutil
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
ACTIVE_PREFIXES = ("apps/", "services/", "packages/", "clients/", "infra/", "scripts/", "V31/", "ZION_OS/")
MAX_BYTES = 5 * 1024 * 1024
ALLOWED = {
    ("apps/ops/test/repair.test.ts", "private-key"),
    # veřejný testovací vektor z RFC 6238, žádný skutečný klíč
    ("apps/lumi2/src/lib/totp.test.ts", "generic-api-key"),
    ("apps/portal/src/lib/keystore.ts", "generic-api-key"),
    ("apps/portal/src/lib/market.ts", "generic-api-key"),
    # port portálu — veřejné adresy tokenů, ne credential
    ("apps/dex/src/lib/market.ts", "generic-api-key"),
    ("infra/nginx/app-banner/zion33-banner.js", "generic-api-key"),
    # deterministický testovací vektor odvozený z veřejného TEST_MNEMONIC — není secret
    ("packages/sdk/test/fixtures/wallet-crypto-32-compat.json", "generic-api-key"),
    ("packages/sdk/test/wallet.test.ts", "generic-api-key"),
    ("services/identity/test/hardening.test.ts", "generic-api-key"),
    ("services/update-server/test/server.test.ts", "generic-api-key"),
    # upstream RandomX test vektory (hashy, žádný klíč)
    ("V31/L1/native-ffi/csrc/randomx/randomx_src/src/tests/tests.cpp", "generic-api-key"),
    ("V31/L2/multichain/contracts/non-evm/DEPLOY.md", "generic-api-key"),
    # `record.asset_key` je identifikátor aktiva, ne credential
    ("V31/L2/multichain/src/db.rs", "generic-api-key"),
    ("V31/L2/multichain/src/warp/evm_signer.rs", "generic-api-key"),
    # allowlist povolených hostů pro okna klienta
    ("clients/desktop/src/main/ipc.ts", "generic-api-key"),
    ("ZION_OS/desktop/src/components/MinerPanel.tsx", "generic-api-key"),
}


def active_files() -> list[str]:
    raw = subprocess.check_output(
        ["git", "ls-files", "--cached", "--others", "--exclude-standard", "-z"],
        cwd=ROOT,
    ).decode("utf-8")
    files = set()
    for name in raw.split("\0"):
        if not name or not name.startswith(ACTIVE_PREFIXES):
            continue
        path = ROOT / name
        try:
            if path.is_file() and path.stat().st_size <= MAX_BYTES:
                files.add(name)
        except OSError:
            continue
    return sorted(files)


def materialize(files: list[str], destination: Path) -> None:
    for name in files:
        source = ROOT / name
        target = destination / name
        target.parent.mkdir(parents=True, exist_ok=True)
        try:
            os.link(source, target)
        except OSError:
            shutil.copy2(source, target)


def main() -> int:
    if shutil.which("gitleaks") is None:
        print("ERROR: gitleaks neni nainstalovany", file=sys.stderr)
        return 2
    scan_root = ROOT / ".artifacts" / f"secret-scan-{os.getpid()}"
    report = scan_root / "gitleaks-report.json"
    shutil.rmtree(scan_root, ignore_errors=True)
    scan_root.mkdir(parents=True)
    try:
        files = active_files()
        materialize(files, scan_root)
        result = subprocess.run(
            [
                "gitleaks", "detect", "--source", str(scan_root), "--no-git",
                "--max-target-megabytes", "5", "--redact", "--no-banner",
                "--report-format", "json", "--report-path", str(report),
            ],
            cwd=ROOT,
            check=False,
        )
        findings = json.loads(report.read_text()) if report.exists() else []
        unexpected = []
        allowed = 0
        for finding in findings:
            raw_file = Path(finding.get("File", ""))
            try:
                relative_file = raw_file.relative_to(scan_root).as_posix()
            except ValueError:
                relative_file = raw_file.as_posix()
            key = (relative_file, finding.get("RuleID", ""))
            if key in ALLOWED:
                allowed += 1
            else:
                unexpected.append((relative_file, finding))
        if unexpected:
            for relative_file, finding in unexpected:
                print(
                    f"LEAK: {relative_file}:{finding.get('StartLine')} "
                    f"({finding.get('RuleID')})",
                    file=sys.stderr,
                )
            print(f"secret-scan: {len(unexpected)} nove nalezy", file=sys.stderr)
            return 1
        print(f"secret-scan: {len(files)} active souboru (tracked + untracked), 0 novych nalezu ({allowed} allowlist)")
        return 0 if result.returncode in (0, 1) else result.returncode
    finally:
        shutil.rmtree(scan_root, ignore_errors=True)


if __name__ == "__main__":
    raise SystemExit(main())
