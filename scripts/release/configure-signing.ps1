# Prepares Microsoft Artifact Signing (Azure Trusted Signing) for Keystone Windows builds.
# Never accepts credentials or private key files. Uses Azure CLI OIDC in GitHub Actions,
# or interactive/Azure CLI auth when -Local is specified on a developer workstation.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Directory,
    [string]$Package,
    [switch]$Local,
    [switch]$Rehearse
)
$ErrorActionPreference = 'Stop'

# Pinned Microsoft Artifact Signing client package (same verified package used by Scout IDE)
$version = '1.0.151'
$sha = '35375A4BC4E1102DA729FC3D8D9925F774C3BAAE6B8B7FF6398D948CA9AB0D8A'

$root = [IO.Path]::GetFullPath($Directory)
if (Test-Path -LiteralPath $root) {
    throw "Use a new, empty signing directory (already exists: $root)."
}

if ($Rehearse) {
    $endpoint = 'https://wus2.codesigning.azure.net'
    $account = 'offline-check'
    $profile = 'offline-check'
} else {
    $endpoint = if ($env:SIGNING_ENDPOINT) { $env:SIGNING_ENDPOINT } elseif ($Local) { 'https://wus2.codesigning.azure.net' } else { '' }
    $account = if ($env:SIGNING_ACCOUNT) { $env:SIGNING_ACCOUNT } elseif ($Local) { 'andrewr3k' } else { '' }
    $profile = if ($env:SIGNING_PROFILE) { $env:SIGNING_PROFILE } elseif ($Local) { 'production' } else { '' }
    $publisher = if ($env:SIGNING_PUBLISHER) { $env:SIGNING_PUBLISHER } elseif ($Local) { 'Andrew Martin' } else { '' }
    if ($endpoint -notmatch '^https://[a-z0-9-]+\.codesigning\.azure\.net/?$' -or
        $account -notmatch '^[a-zA-Z0-9_-]+$' -or
        $profile -notmatch '^[a-zA-Z0-9_-]+$' -or
        [string]::IsNullOrWhiteSpace($publisher)) {
        throw 'Set SIGNING_ENDPOINT, SIGNING_ACCOUNT, SIGNING_PROFILE, and SIGNING_PUBLISHER (see docs/releasing.md).'
    }
}

$sdk = Get-ChildItem -Path "${env:ProgramFiles(x86)}/Windows Kits/10/bin/*/x64/signtool.exe" -File -ErrorAction SilentlyContinue |
    Where-Object { [version]$_.Directory.Parent.Name -ge [version]'10.0.22621.0' } |
    Sort-Object { [version]$_.Directory.Parent.Name } -Descending |
    Select-Object -First 1
if (!$sdk) {
    throw 'Install a current Windows 10/11 SDK (>= 10.0.22621.0) with the x64 SignTool.'
}

New-Item -ItemType Directory -Path $root | Out-Null
if (!$Package) {
    $name = 'microsoft.artifactsigning.client'
    $Package = Join-Path $root 'client.nupkg'
    Invoke-WebRequest -Uri "https://api.nuget.org/v3-flatcontainer/$name/$version/$name.$version.nupkg" -OutFile $Package
}
if ((Get-FileHash -LiteralPath $Package -Algorithm SHA256).Hash -ne $sha) {
    throw 'The Microsoft Artifact Signing client package does not match its pinned SHA-256 checksum.'
}

Add-Type -AssemblyName System.IO.Compression.FileSystem
[IO.Compression.ZipFile]::ExtractToDirectory((Resolve-Path -LiteralPath $Package).Path, $root)

$lib = (Resolve-Path -LiteralPath (Join-Path $root 'bin/x64/Azure.CodeSigning.Dlib.dll')).Path
$metadata = Join-Path $root 'metadata.json'

# In CI (azure/login OIDC), restrict strictly to AzureCliCredential (matching Scout IDE hardening).
# In -Local mode, allow AzureCliCredential, VisualStudioCredential, and InteractiveBrowserCredential.
$excluded = if ($Local) {
    @('EnvironmentCredential','ManagedIdentityCredential','WorkloadIdentityCredential','SharedTokenCacheCredential','AzurePowerShellCredential')
} else {
    @('EnvironmentCredential','ManagedIdentityCredential','WorkloadIdentityCredential',
      'SharedTokenCacheCredential','VisualStudioCredential','VisualStudioCodeCredential',
      'AzurePowerShellCredential','AzureDeveloperCliCredential','InteractiveBrowserCredential')
}

$metaJson = @{
    Endpoint = $endpoint
    CodeSigningAccountName = $account
    CertificateProfileName = $profile
    ExcludeCredentials = $excluded
} | ConvertTo-Json
[IO.File]::WriteAllText($metadata, $metaJson, [Text.UTF8Encoding]::new($false))

$signArgs = @(
    'sign', '/fd', 'SHA256',
    '/tr', 'http://timestamp.acs.microsoft.com',
    '/td', 'SHA256',
    '/dlib', $lib,
    '/dmdf', $metadata,
    '%1'
)

$command = @{
    cmd = $sdk.FullName
    args = $signArgs
}

if ($Rehearse) {
    Write-Output "Checked SDK ($($sdk.FullName)), client digest, signing library, and argument construction. No signing was attempted."
    return
}

$tauriOverlay = @{ bundle = @{ windows = @{ signCommand = $command } } } | ConvertTo-Json -Depth 6
[IO.File]::WriteAllText((Join-Path $root 'sign.json'), $tauriOverlay, [Text.UTF8Encoding]::new($false))

# Also emit a standalone file-signing helper for keystone.exe, keystone-desktop.exe, and installers.
$helper = @"
param([Parameter(Mandatory)][string[]]`$Files)
`$ErrorActionPreference = 'Stop'
foreach (`$f in `$Files) {
    `$full = (Resolve-Path -LiteralPath `$f).Path
    Write-Host "Signing `$full ..."
    & '$($sdk.FullName)' sign /fd SHA256 /tr 'http://timestamp.acs.microsoft.com' /td SHA256 /dlib '$lib' /dmdf '$metadata' `$full
    if (`$LASTEXITCODE -ne 0) { throw "SignTool failed on `$full (exit `$LASTEXITCODE)" }
}
"@
[IO.File]::WriteAllText((Join-Path $root 'sign-file.ps1'), $helper, [Text.UTF8Encoding]::new($false))

Write-Output "Configured Microsoft Artifact Signing in $root (endpoint=$endpoint, account=$account, profile=$profile)"
