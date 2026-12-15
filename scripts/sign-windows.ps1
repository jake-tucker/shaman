# The Windows release jobs package and attest the file at its original path. The live test uses a disposable file.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Executable,
    [string]$BundledCli
)

$ErrorActionPreference = 'Stop'
function Assert-Signed([string]$Path) {
    $signature = Get-AuthenticodeSignature -LiteralPath $Path
    if ($signature.Status -ne 'Valid' -or $signature.SignatureType -ne 'Authenticode' -or
        !$signature.TimeStamperCertificate) {
        throw "$Path needs a valid, timestamped Authenticode signature (status $($signature.Status))."
    }
    return $signature.SignerCertificate.Thumbprint
}

foreach ($name in 'ES_USERNAME', 'ES_PASSWORD', 'ES_CREDENTIAL_ID', 'ES_TOTP_SECRET') {
    if (![Environment]::GetEnvironmentVariable($name)) {
        throw "Missing $name. Run scripts/windows-signing-wizard.sh to configure the windows-signing environment."
    }
}
$source = Get-Item -LiteralPath $Executable
if ($BundledCli) {
    # The desktop archive reuses the exact CLI that build.yml signed. Never pay to sign it again.
    $cliSigner = Assert-Signed $BundledCli
}

$work = New-Item -ItemType Directory -Path (Join-Path $env:RUNNER_TEMP ([guid]::NewGuid().ToString()))
Push-Location $work.FullName
try {
    # SSL.com's portable distribution contains the same JAR as the Windows one, without a bundled x64 JDK.
    # Review and update both pins when SSL.com changes the download.
    $url = 'https://www.ssl.com/download/codesigntool-for-linux-and-macos/'
    $digest = 'ecdb16fb60c9be1145f450924b8b1e615bee08ac45180d5f66b47712a223a6ec'
    & curl.exe --fail --silent --show-error --location --retry 2 --max-time 90 --output tool.zip $url
    if ($LASTEXITCODE -ne 0) { throw 'Could not download SSL.com CodeSignTool.' }
    if ((Get-FileHash tool.zip -Algorithm SHA256).Hash -ne $digest) {
        throw 'Unexpected SSL.com CodeSignTool download. Check the release and its SHA-256 before updating the pin.'
    }
    Expand-Archive -LiteralPath tool.zip -DestinationPath .
    $output = New-Item -ItemType Directory -Path signed
    $signed = Join-Path $output.FullName $source.Name

    # Avoid cmd.exe interpolation of the password. Keep tool diagnostics (which may quote arguments) off Actions logs.
    $diagnostics = & java -jar jar/code_sign_tool-1.3.3.jar sign `
        "-username=$env:ES_USERNAME" "-password=$env:ES_PASSWORD" `
        "-credential_id=$env:ES_CREDENTIAL_ID" "-totp_secret=$env:ES_TOTP_SECRET" `
        "-input_file_path=$($source.FullName)" "-output_dir_path=$($output.FullName)" 2>&1
    if ($LASTEXITCODE -ne 0 -or !(Test-Path -LiteralPath $signed -PathType Leaf)) {
        $message = $diagnostics -join ' '
        if ($message -match 'invalid otp|invalid totp|invalid one.time password') {
            throw 'eSigner rejected the one-time code. Check the secret beside the signing credential QR code.'
        }
        if ($message -match 'invalid_grant|invalid username|invalid password|invalid login') {
            throw 'SSL.com rejected the account login. Check the username and password.'
        }
        if ($message -match 'invalid credential id|credential not found|invalid credential_id') {
            throw 'eSigner could not find the signing credential. Check the credential ID for this account.'
        }
        if ($message -match 'QuotaExceeded') { throw 'Check the signing and malware scanning quotas at SSL.com.' }
        throw "CodeSignTool failed (exit $LASTEXITCODE). Check eSigner enrollment, credentials and quota."
    }
    $signer = Assert-Signed $signed
    if ($BundledCli -and $signer -ne $cliSigner) {
        throw 'The desktop app and bundled CLI were signed by different certificates.'
    }
    Copy-Item -LiteralPath $signed -Destination $source.FullName -Force
    "Verified one timestamped eSigner signature for $($source.Name) ($env:TARGET)." >> $env:GITHUB_STEP_SUMMARY
} finally {
    Pop-Location
    Remove-Item -LiteralPath $work.FullName -Recurse -Force
}
