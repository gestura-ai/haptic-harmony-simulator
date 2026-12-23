#!/usr/bin/env python3
"""Lists what the release workflow builds: Linux always, macOS and Windows only
on main and with every setting that signs them. Windows also has to be asked
for, because each signature counts against the SSL.com plan. Reads HAS_<NAME>
variables, so no setting's value ever reaches this script."""

import json
import os

LINUX = [
    dict(runner="ubuntu-22.04", platform="linux", display_name="Linux x64",
         target="x86_64-unknown-linux-gnu", arch="x64", bundles="deb,rpm"),
]
MACOS = [
    dict(runner="macos-15-intel", platform="macos", display_name="macOS x64",
         target="x86_64-apple-darwin", arch="x64", bundles="app,dmg"),
    dict(runner="macos-15", platform="macos", display_name="macOS arm64",
         target="aarch64-apple-darwin", arch="arm64", bundles="app,dmg"),
]
WINDOWS = [
    dict(runner="windows-latest", platform="windows", display_name="Windows x64",
         target="x86_64-pc-windows-msvc", arch="x64", bundles="nsis,msi",
         signing="--config packaging/windows/signing.conf.json"),
]
SIGNED = {
    "macOS": (MACOS, ["APPLE_CERTIFICATE", "APPLE_CERTIFICATE_PASSWORD",
                      "APPLE_SIGNING_IDENTITY", "APPLE_ID", "APPLE_PASSWORD",
                      "APPLE_TEAM_ID"]),
    "Windows": (WINDOWS, ["ESIGNER_USERNAME", "ESIGNER_PASSWORD",
                          "ESIGNER_CREDENTIAL_ID", "ESIGNER_TOTP_SECRET"]),
}

packages, left_out = list(LINUX), []
for name, (builds, secrets) in SIGNED.items():
    missing = [s for s in secrets if os.environ.get(f"HAS_{s}") != "true"]
    if missing:
        reason = f"Missing settings: {', '.join(missing)}"
    elif os.environ.get("ON_MAIN") != "true":
        reason = "Installers are only signed on main"
    elif name == "Windows" and os.environ.get("SIGN_WINDOWS") != "true":
        reason = "Run the workflow with sign_windows to sign and build it"
    else:
        packages += builds
        continue
    left_out.append(name)
    print(f"::warning title=No {name} installer::{reason}")

with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as out:
    print(f"packages={json.dumps(packages)}", file=out)
    print(f"left_out={' or '.join(left_out)}", file=out)
