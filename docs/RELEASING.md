# Releasing & Signing Keystone (Windows & macOS)

## 0. Automatic Releases on `main`

Every push to `main` triggers [`.github/workflows/release.yml`](../.github/workflows/release.yml), builds three all-in-one installers (each bundling both the desktop app and the `keystone` CLI sidecar), and publishes a GitHub Release tagged `v<version>` targeting that exact commit (without pushing bot commits back to `main`):
- `Keystone-<version>-macOS.dmg` (Universal Apple Silicon + Intel)
- `Keystone-<version>-Windows-Setup.exe` (Windows x64 NSIS installer)
- `Keystone-<version>-Linux-x64.deb` (Debian/Ubuntu installer)
- Plus `latest.json` (with embedded SHA-256 + Ed25519 signatures) and `SHA256SUMS.txt` — no loose executables or `.sig` clutter.

Version resolution (`scripts/generate-update-manifest.mjs --next-version`):
- **First release (no `v*` tags):** `0.1.0-rc.1`
- **While on a prerelease series (e.g. `0.1.0-rc.1`):** increments the trailing prerelease counter (`0.1.0-rc.2`, `0.1.0-rc.3`, …)
- **Once on a stable version (e.g. `0.1.0`):** bumps `major` on `BREAKING CHANGE:` / `!:`, `minor` on `feat:`, and `patch` on all other pushes
- **Explicit promotion:** bump `Cargo.toml` to a higher SemVer (e.g. `0.1.0` or `1.0.0-rc.1`) before pushing, push a `v*` tag, or run **Release Keystone** via `workflow_dispatch`

## 1. Windows Code Signing (Microsoft Artifact Signing)

Keystone reuses the same Microsoft Artifact Signing (Azure Trusted Signing) account and verified certificate profile configured for Scout IDE:

| GitHub Repository Variable | Value |
| --- | --- |
| `SIGNING_ENDPOINT` | `https://wus2.codesigning.azure.net` |
| `SIGNING_ACCOUNT` | `andrewr3k` |
| `SIGNING_PROFILE` | `production` |
| `SIGNING_PUBLISHER` | `Andrew Martin` |
| `AZURE_CLIENT_ID` | `27fe1b2e-29cc-41f4-a842-b164a90d6f1e` |
| `AZURE_TENANT_ID` | `2d187328-6b5e-4188-8ee6-5f93fb593254` |
| `AZURE_SUBSCRIPTION_ID` | `e87ed87e-c08c-4bb8-bed5-5ae1e8eebcc9` |

No private keys or client secrets are stored in git or GitHub. CI authenticates via **Azure OIDC** (`azure/login@v2` + `id-token: write`) and pins `microsoft.artifactsigning.client` `1.0.151` by SHA-256 checksum inside [`scripts/release/configure-signing.ps1`](../scripts/release/configure-signing.ps1).

### One-time Azure OIDC Federation for `AndrewR3K/keystone`

Because Azure Entra ID binds OIDC tokens to a repository's exact subject claim, add a federated credential for `AndrewR3K/keystone` on your existing Managed Identity / App Registration (`27fe1b2e-29cc-41f4-a842-b164a90d6f1e`) with the **Artifact Signing Certificate Profile Signer** role:

- **Issuer:** `https://token.actions.githubusercontent.com`
- **Audience:** `api://AzureADTokenExchange`
- **Subject (GitHub Actions `release` environment — covers all `v*` tags and `main` releases permanently):**
  ```text
  repo:AndrewR3K@10902965/keystone@1504878668:environment:release
  ```
  (Note: GitHub emits the immutable owner/repo ID form `repo:<owner>@<owner_id>/<repo>@<repo_id>:environment:release` in this repository's OIDC token. Until that federated credential is added, set repository variable `WINDOWS_SIGNING_ENABLED=false` to build unsigned Windows RC releases explicitly; delete it or set it to `true` to re-enable strict signing.)

### Signing Windows Binaries Locally

On a Windows machine with the Windows 10/11 SDK (`signtool.exe`) installed and Azure sign-in (`az login` or interactive browser):

```powershell
.\scripts\release\sign-local.ps1
# or pass explicit paths:
.\scripts\release\sign-local.ps1 -Files .\bin\keystone.exe, .\bin\keystone-desktop.exe
```

To verify your local SDK and pinned Artifact Signing client without requesting a signature:

```powershell
.\scripts\release\configure-signing.ps1 -Directory "$env:TEMP\ks-sign-rehearse" -Rehearse
```

## 2. macOS Builds (Apple Silicon & Intel)

`.github/workflows/release.yml` automatically builds:
- **Apple Silicon (`darwin-aarch64`)**: `Keystone-<version>-darwin-aarch64.dmg`, `keystone-darwin-aarch64`, `keystone-desktop-darwin-aarch64`
- **Intel (`darwin-x86_64`)**: `Keystone-<version>-darwin-x86_64.dmg`, `keystone-darwin-x86_64`, `keystone-desktop-darwin-x86_64`

To enable Apple Developer ID signing and notarization in CI, add these optional GitHub Repository Secrets:
- `APPLE_CERTIFICATE` (base64-encoded `.p12` Developer ID Application cert)
- `APPLE_CERTIFICATE_PASSWORD`
- `APPLE_SIGNING_IDENTITY` (e.g. `Developer ID Application: Andrew Martin (TEAMID)`)
- `APPLE_ID`, `APPLE_PASSWORD` (app-specific password), `APPLE_TEAM_ID`

### macOS Permissions

`desktop/src-tauri/Info.plist` and `desktop/src-tauri/entitlements.plist` declare permissions for:
- Microphone & Speech Recognition (Live Voice / dictation)
- Screen Recording & Accessibility (optional Computer Use)
- Local Network (loopback engine & local dev server previews)

## 3. Auto-Update Signatures (Ed25519)

Keystone verifies downloaded updates with SHA-256 + Ed25519 (`KEYSTONE_SIGNING_PRIVATE_KEY` secret + `KEYSTONE_UPDATE_PUBKEY` repository variable). Generate or rotate keys anytime with:

```bash
node scripts/generate-update-manifest.mjs --keygen
```
