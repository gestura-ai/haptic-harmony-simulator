#!/usr/bin/env python3
"""Lists what the release workflow builds: Linux always, macOS and Windows
only when every secret that signs them is set. Reads HAS_<SECRET> variables, so
no secret's value ever reaches this script."""

import json
import os

LINUX = [
    dict(runner="ubuntu-22.04", platform="linux", display_name="Linux x64",
         target="x86_64-unknown-linux-gnu", arch="x64", bundles="appimage,deb,rpm"),
]
MACOS = [
    dict(runner="macos-15-intel", platform="macos", display_name="macOS x64",
         target="x86_64-apple-darwin", arch="x64", bundles="dmg"),
    dict(runner="macos-15", platform="macos", display_name="macOS arm64",
         target="aarch64-apple-darwin", arch="arm64", bundles="dmg"),
]
WINDOWS = [
    dict(runner="windows-latest", platform="windows", display_name="Windows x64",
         target="x86_64-pc-windows-msvc", arch="x64", bundles="nsis,msi"),
]
SIGNED = {
    "macOS": (MACOS, ["APPLE_CERTIFICATE", "APPLE_CERTIFICATE_PASSWORD",
                      "APPLE_SIGNING_IDENTITY", "APPLE_ID", "APPLE_PASSWORD",
                      "APPLE_TEAM_ID"]),
    "Windows": (WINDOWS, ["WINDOWS_CERTIFICATE", "WINDOWS_CERTIFICATE_PASSWORD"]),
}

packages, left_out = list(LINUX), []
for name, (builds, secrets) in SIGNED.items():
    missing = [s for s in secrets if os.environ.get(f"HAS_{s}") != "true"]
    if missing:
        left_out.append(name)
        print(f"::warning title=No {name} installer::Missing secrets: {', '.join(missing)}")
    else:
        packages += builds

with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as out:
    print(f"packages={json.dumps(packages)}", file=out)
    print(f"left_out={' or '.join(left_out)}", file=out)
