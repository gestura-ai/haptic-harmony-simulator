#!/usr/bin/env python3
"""Sign one Windows file with Gestura's SSL.com certificate.

Tauri runs this for the program and for each installer. The certificate stays
with SSL.com's eSigner service; Jsign sends it the file's hash. Jsign takes the
credentials from its environment, so they are never on a command line.

Each signature counts against the SSL.com plan.
"""
import base64
import os
import re
import subprocess
import sys

TIMESTAMP_URL = "http://ts.ssl.com"


def totp_secret(secret):
    """Jsign wants base64. SSL.com shows the secret in base32."""
    secret = "".join(secret.split())
    if re.fullmatch(r"[A-Z2-7]+=*", secret):
        padded = secret.rstrip("=")
        padded += "=" * (-len(padded) % 8)
        return base64.b64encode(base64.b32decode(padded)).decode("ascii")
    base64.b64decode(secret, validate=True)
    return secret


def command(jar, target, credential_id):
    return ["java", "-jar", jar,
            "--storetype", "ESIGNER", "--alias", credential_id,
            "--storepass", "env:JSIGN_STOREPASS", "--keypass", "env:JSIGN_KEYPASS",
            "--alg", "SHA-256", "--tsaurl", TIMESTAMP_URL, "--tsmode", "RFC3161",
            target]


def main():
    if len(sys.argv) != 2:
        sys.exit("Usage: sign_windows.py <file>")
    # Tauri also asks for WiX's own files, which build the .msi and aren't in it.
    if "/wix/x64/wix/" in sys.argv[1].replace("\\", "/"):
        print(f"Not ours to sign: {sys.argv[1]}")
        return
    env = dict(os.environ)
    env["JSIGN_STOREPASS"] = f"{env['ESIGNER_USERNAME']}|{env['ESIGNER_PASSWORD']}"
    env["JSIGN_KEYPASS"] = totp_secret(env["ESIGNER_TOTP_SECRET"])
    run = command(env["JSIGN_JAR"], sys.argv[1], env["ESIGNER_CREDENTIAL_ID"])
    sys.exit(subprocess.run(run, env=env).returncode)


if __name__ == "__main__":
    main()
