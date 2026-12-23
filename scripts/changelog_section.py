#!/usr/bin/env python3
"""Prints one version's section of CHANGELOG.md, for its release notes."""

import pathlib
import re
import sys

version = sys.argv[1]
text = pathlib.Path("CHANGELOG.md").read_text(encoding="utf-8")
found = re.search(
    rf"^## \[{re.escape(version)}\][^\n]*\n(.*?)(?=^## \[|\Z)", text, re.S | re.M
)
if not found or not found[1].strip():
    sys.exit(f"CHANGELOG.md has no section for {version}")
print(found[1].strip())
