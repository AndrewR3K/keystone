# Convenience script for signing local Keystone Windows binaries using Microsoft Artifact Signing
# (same account/profile as Scout IDE: wus2 / andrewr3k / production / Andrew Martin).
#
# Usage:
#   .\scripts\release\sign-local.ps1
#   .\scripts\release\sign-local.ps1 -Files .\bin\keystone-desktop.exe, .\bin\keystone.exe
[CmdletBinding()]
param(
    [string[]]$Files = @('.\bin\keystone.exe', '.\bin\keystone-desktop.exe'),
    [string]$Publisher = $(if ($env:SIGNING_PUBLISHER) { $env:SIGNING_PUBLISHER } else { 'Andrew Martin' })
)
$ErrorActionPreference = 'Stop'

$existing = @($Files | Where-Object { Test-Path -LiteralPath $_ })
if ($existing.Count -eq 0) {
    throw "No files found to sign. Build release binaries first or pass -Files."
}

$tmpDir = Join-Path ([IO.Path]::GetTempPath()) ("keystone-sign-" + [guid]::NewGuid().ToString('N').Substring(0, 8))
try {
    & "$PSScriptRoot\configure-signing.ps1" -Directory $tmpDir -Local
    & "$tmpDir\sign-file.ps1" -Files $existing
    & "$PSScriptRoot\check-publisher.ps1" -Paths $existing -Publisher $Publisher
} finally {
    if (Test-Path -LiteralPath $tmpDir) {
        Remove-Item -LiteralPath $tmpDir -Recurse -Force -ErrorAction SilentlyContinue
    }
}
