# Release Workflow

## Overview

Haptic Harmony Simulator's canonical release pipeline lives in `.github/workflows/release.yml`, which builds each platform with `.github/workflows/package.yml`, and follows the same **validate first, publish last** pattern used across Gestura repos. Downstream package-manager publishing lives in `.github/workflows/package-managers.yml` and runs separately after a GitHub release is published.

## Triggers

### Release build

- `push` to a tag matching `v*`
- `workflow_dispatch` with a required `tag` input such as `v0.1.0`

### Package-manager publishing

- `release.published`
- `workflow_dispatch` with a required `tag` input such as `v0.1.0`

## Version and tag rules

The release workflow validates these files before any platform packaging starts:

- `Cargo.toml` → `package.version`
- `tauri.conf.json` → `version`
- `ui/package.json` → `version`

The workflow fails immediately if:

- any version differs
- the version is not valid semver
- a tag-triggered run is not for `v<version>`

## Release job layout

1. **Prepare**
   - resolves the release version and prerelease status
   - validates tag/version consistency
2. **Validate**
   - runs cross-platform checks before packaging
   - runs the Linux all-features surface in CI
3. **Third-party notices**
   - writes the licence of every library that the program includes, and stops at a licence that `packaging/notices/about.toml` doesn't list
4. **Package**
   - builds the Linux bundles and CLI archive
   - builds and signs the macOS and Windows installers and CLI archives, each only on `main` and when all of its signing settings are there
   - puts `LICENSE`, `NOTICE`, `THIRD_PARTY_NOTICES.txt` and `RUST_LIBRARY_NOTICES.html` in every package and archive
   - normalizes release asset names
5. **Sign and draft the GitHub release**
   - generates a unified SHA256 manifest
   - signs every file with GitHub build provenance, which needs no secret, and checks each signature
   - creates a **draft** release with the version's section of `CHANGELOG.md`, saying what is signed and which platforms are left out

To try a change to this workflow, run it on its branch: it builds and checks every package, and signs and drafts nothing.

A person publishes the draft. The workflow never does, and it leaves a published release alone.

## Canonical release assets

The release workflow publishes normalized installer artifacts and companion CLI archives:

- macOS
  - `haptic-harmony-simulation-macos-x64.dmg`
  - `haptic-harmony-simulation-macos-arm64.dmg`
- Linux
  - `haptic-harmony-simulation-linux-x64.deb`
  - `haptic-harmony-simulation-linux-x64.rpm` when available
- Windows
  - `haptic-harmony-simulation-windows-x64.exe`
  - `haptic-harmony-simulation-windows-x64.msi`
- Checksums
  - `haptic-harmony-simulation-SHA256SUMS.txt`

## Required secrets for signed releases

### macOS

- `APPLE_CERTIFICATE`
- `APPLE_CERTIFICATE_PASSWORD`
- `APPLE_SIGNING_IDENTITY`
- `APPLE_ID`
- `APPLE_PASSWORD`
- `APPLE_TEAM_ID`

`APPLE_SIGNING_IDENTITY`, `APPLE_ID` and `APPLE_TEAM_ID` can be secrets or plain repository or organization variables. The build passes all three on as secrets, so its log hides them.

### Windows

- `ESIGNER_USERNAME`
- `ESIGNER_PASSWORD`
- `ESIGNER_CREDENTIAL_ID`
- `ESIGNER_TOTP_SECRET`

Windows installers are also only built when the run has **sign_windows** ticked, because each signature counts against the SSL.com plan. See [the Windows guide](../WINDOWS_CODE_SIGNING_SETUP.md).

If a platform's secrets are incomplete, the release has no files for that platform: an unsigned installer is never built. The run's summary names the missing secrets.

To check a downloaded file:

```bash
gh attestation verify haptic-harmony-simulation-linux-x64.deb --repo gestura-ai/haptic-harmony-simulator
```

## Optional downstream publishing secrets

- `HOMEBREW_TAP_TOKEN`
- `CHOCOLATEY_API_KEY`
- `WINGET_TOKEN`
- `SNAPCRAFT_STORE_CREDENTIALS`

If these are absent, `.github/workflows/package-managers.yml` skips the corresponding publishing job instead of blocking installer release creation.

## Recommended release process

1. Update the version consistently:
   - `just set-version X.Y.Z`
2. Run the canonical local validation workflow:
   - `just validate`
   - `just verify-github-actions`
   - `just show-version`
3. Give the version its own section in `CHANGELOG.md`
4. Merge it into `dev`, then `dev` into `main`, each by pull request with every check passing and an ordinary merge commit
5. Run the `Release` workflow on `main` with the tag
6. Read the draft release and its files, then publish it. Publishing makes the tag
7. If package-manager tokens are configured, monitor the `Package Managers` workflow, which publishing starts

## Manual dry-run examples

```bash
gh workflow run release.yml --ref main -f tag=v0.2.0 -F sign_windows=true
gh workflow run package-managers.yml -f tag=v0.1.0
```

## Notes

- Linux CI validates the broadest feature surface for this repo.
- macOS and Windows signed release behavior depends on configured secrets.
- Release publication is intentionally separate from downstream package-manager publishing so installer delivery is not blocked by optional publishing jobs.