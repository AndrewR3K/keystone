# Verifies Authenticode signature, RFC 3161 timestamp, and expected publisher on signed Windows artifacts.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string[]]$Paths,
    [string]$Publisher = $env:SIGNING_PUBLISHER
)
$ErrorActionPreference = 'Stop'
if ([string]::IsNullOrWhiteSpace($Publisher)) {
    throw 'Specify the verified Windows publisher name via -Publisher or SIGNING_PUBLISHER.'
}

foreach ($raw in $Paths) {
    $resolved = Resolve-Path -LiteralPath $raw -ErrorAction Stop
    foreach ($item in $resolved) {
        $file = $item.Path
        $sig = Get-AuthenticodeSignature -LiteralPath $file
        if ($sig.Status -ne 'Valid' -or !$sig.TimeStamperCertificate) {
            throw "Missing a trusted, timestamped Windows signature on $(Split-Path $file -Leaf) (Status=$($sig.Status))."
        }
        $cert = $sig.SignerCertificate
        $name = $cert.GetNameInfo([Security.Cryptography.X509Certificates.X509NameType]::SimpleName, $false)
        if ($name -cne $Publisher) {
            throw "Unexpected Windows publisher on $(Split-Path $file -Leaf): expected '$Publisher', got '$name'."
        }
        if ($cert.Subject -match '(?:^|,\s*)(?:STREET|PostalCode|E|OID\.2\.5\.4\.(?:9|17))=') {
            throw "Unexpected street address, postal code, or email in signing certificate subject for $(Split-Path $file -Leaf)."
        }
        Write-Host "Verified trusted publisher ('$Publisher') and timestamp on $(Split-Path $file -Leaf)"
    }
}
