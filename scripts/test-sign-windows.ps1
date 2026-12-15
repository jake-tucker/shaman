# Exercise the release gate offline with a fake signer. No network, private credentials or signing quota.
$ErrorActionPreference = 'Stop'
$root = New-Item -ItemType Directory -Path (Join-Path ([IO.Path]::GetTempPath()) ([guid]::NewGuid().ToString()))
$env:RUNNER_TEMP = $root.FullName
$env:GITHUB_STEP_SUMMARY = Join-Path $root.FullName summary
$env:ES_USERNAME = 'test'
$env:ES_PASSWORD = 'test & % ! $ space'
$env:ES_CREDENTIAL_ID = 'fake'
$env:ES_TOTP_SECRET = 'fake'
$cli = Join-Path $root.FullName 'shaman.exe'
$app = Join-Path $root.FullName 'shaman-desktop.exe'

function curl.exe { $global:LASTEXITCODE = 0 }
function Get-FileHash {
    # Use the expected hash in the calling scope unless simulating a changed archive.
    @{ Hash = if ($case -eq 'download') { 'bad' } else { $digest } }
}
function Expand-Archive { }
function java {
    if ($args -cnotcontains "-password=$env:ES_PASSWORD" -or $args -cnotcontains "-input_file_path=$app") {
        throw 'Wrong arguments to the signing tool.'
    }
    $global:LASTEXITCODE = [int]($case -eq 'tool')
    if ($case -ne 'missing') { Set-Content -LiteralPath 'signed/shaman-desktop.exe' -Value 'signed' }
}
function Get-AuthenticodeSignature($LiteralPath) {
    $nested = $LiteralPath -eq $cli
    @{
        Status = if (($nested -and $case -eq 'cli') -or (!$nested -and $case -eq 'invalid')) { 'HashMismatch' } else { 'Valid' }
        SignatureType = 'Authenticode'
        TimeStamperCertificate = $nested -or $case -ne 'timestamp'
        SignerCertificate = @{ Thumbprint = if ($nested -and $case -eq 'publisher') { 'other' } else { 'expected' } }
    }
}

try {
    Set-Content -LiteralPath $cli -Value 'cli'
    foreach ($case in 'download', 'tool', 'missing', 'cli', 'invalid', 'timestamp', 'publisher', 'valid') {
        Set-Content -LiteralPath $app -Value 'unsigned'
        $failure = $null
        try {
            & "$PSScriptRoot/sign-windows.ps1" -Executable $app -BundledCli $cli
        } catch {
            $failure = $_
        }
        if ($case -eq 'valid') {
            if ($failure) { throw $failure }
            if ((Get-Content $app) -ne 'signed') { throw 'The verified binary should be packaged.' }
        } elseif (!$failure -or (Get-Content $app) -ne 'unsigned') {
            throw "Signing did not fail safely for $case."
        }
        if ((Get-Content $cli) -ne 'cli') { throw 'The bundled CLI changed.' }
    }
    if (@(Get-Content $env:GITHUB_STEP_SUMMARY).Count -ne 1) { throw 'Expected one successful signing.' }
} finally {
    Remove-Item -LiteralPath $root.FullName -Recurse -Force
}
