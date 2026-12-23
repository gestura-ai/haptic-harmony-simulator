# Windows code signing

The release workflow signs the Windows program and both installers with Gestura's SSL.com certificate, the same one that signs Gestura.app. The certificate stays with SSL.com's eSigner service, so there is no certificate file to store. [Jsign](https://ebourg.github.io/jsign/) sends eSigner the hash of each file and adds the signature and a timestamp.

## Settings

Under **Settings**, **Secrets and variables**, **Actions**, for the repository or the organization:

| Secret | What it is |
|---|---|
| `ESIGNER_USERNAME` | The SSL.com account's user name |
| `ESIGNER_PASSWORD` | Its password |
| `ESIGNER_CREDENTIAL_ID` | The signing credential's ID, on the certificate's page at SSL.com |
| `ESIGNER_TOTP_SECRET` | The secret behind the one-time codes, shown when eSigner's sign-in is set up |

## Building the installers

Run the **Release** workflow on `main` with **sign_windows** ticked. It is off by default, because each signature counts against the SSL.com plan. A run signs the program, the installers and the parts the `.exe` installer unpacks, about ten files.

`scripts/sign_windows.py` signs one file, and `packaging/windows/signing.conf.json` tells Tauri to use it. The workflow fails if any signature isn't valid.

## Checking a file

In PowerShell:

```powershell
Get-AuthenticodeSignature .\haptic-harmony-simulation-windows-x64.exe | Format-List Status, SignerCertificate, TimeStamperCertificate
```

`Status` should be `Valid` and the signer Gestura AI LLC. The files also carry GitHub's build provenance:

```bash
gh attestation verify haptic-harmony-simulation-windows-x64.exe --repo gestura-ai/haptic-harmony-simulator
```
