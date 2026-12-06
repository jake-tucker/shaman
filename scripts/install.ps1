# Installs Shaman from its GitHub releases on Windows; re-running it upgrades the install in place.
#
#   irm https://raw.githubusercontent.com/jake-tucker/shaman/main/scripts/install.ps1 | iex
#
# Environment:
#   SHAMAN_VERSION      Release to install, e.g. v0.1.1. Defaults to the latest release.
#   SHAMAN_INSTALL_DIR  Directory the executables go in. Defaults to %LOCALAPPDATA%\Programs\shaman.
#   SHAMAN_DESKTOP      Set to 1 to install the desktop app as well, or 0 to skip it, silencing the question.
#   SHAMAN_YES          Set to 1 to answer yes to stopping Shaman and updating PATH, for unattended installs.
#                       Does not answer whether to install the desktop app.
#
# Talks only to GitHub's release pages and downloads, never its API, whose anonymous rate limit is shared by
# everyone behind one IP address.
#
# Runs on Windows PowerShell 5.1 and PowerShell 7. Everything lives in one function that reports failure by
# throwing: piped into iex the script runs in the caller's own session, which `exit` would close.

function Install-Shaman {
    param(
        [scriptblock] $Prompt = $null
    )

    $ErrorActionPreference = 'Stop'
    # Windows PowerShell draws a progress bar that slows downloads to a crawl.
    $ProgressPreference = 'SilentlyContinue'

    if ($PSVersionTable.PSVersion.Major -ge 6 -and -not $IsWindows) {
        throw 'This script installs Shaman on Windows. On Linux and macOS, use install.sh.'
    }
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

    $releases = if ($env:SHAMAN_RELEASES_URL) { $env:SHAMAN_RELEASES_URL.TrimEnd('/') } else { 'https://github.com/jake-tucker/shaman/releases' }
    $assumeYes = $env:SHAMAN_YES -eq '1'
    $promptCallback = $Prompt

    # Answers $null when there is no one to ask, which every caller treats as a no.
    function Confirm-Step([string] $Question, [switch] $AlwaysAsk) {
        if ($assumeYes -and -not $AlwaysAsk) { return $true }
        if ($null -ne $promptCallback) {
            $reply = & $promptCallback $Question
            if ($null -eq $reply) { return $null }
            return ([string]$reply) -match '^(y|yes)$'
        }
        if (-not [Environment]::UserInteractive -or [Console]::IsInputRedirected) { return $null }
        try { $reply = Read-Host "$Question [y/N]" } catch { return $null }
        return $reply -match '^(y|yes)$'
    }

    # The machine's own architecture, which an emulated PowerShell's environment misreports.
    $arch = try { [string][Runtime.InteropServices.RuntimeInformation]::OSArchitecture } catch { $null }
    if (-not $arch) {
        $arch = if ($env:PROCESSOR_ARCHITEW6432) { $env:PROCESSOR_ARCHITEW6432 } else { $env:PROCESSOR_ARCHITECTURE }
    }
    $target = switch ($arch.ToUpperInvariant()) {
        { $_ -in 'X64', 'AMD64' } { 'x86_64-pc-windows-msvc' }
        'ARM64' { 'aarch64-pc-windows-msvc' }
        default { throw "$arch Windows is not supported. Shaman is built for x64 and ARM64 Windows." }
    }

    $installDir = if ($env:SHAMAN_INSTALL_DIR) { $env:SHAMAN_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA 'Programs\shaman' }
    $dest = Join-Path $installDir 'shaman.exe'
    $desktopDest = Join-Path $installDir 'shaman-desktop.exe'
    $iconDest = Join-Path $installDir 'app-icon-256.png'
    $startMenuPrograms = Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs'
    $shortcutPath = Join-Path $startMenuPrograms 'Shaman.lnk'

    # Asks before adding the install directory to the user's PATH, and only when it is not already there.
    function Add-ToPath {
        $entry = $installDir.TrimEnd('\')
        $environment = Get-Item 'HKCU:\Environment'
        # Read and written unexpanded, so entries such as %USERPROFILE%\bin survive the edit.
        $userPath = [string]$environment.GetValue('Path', '', 'DoNotExpandEnvironmentNames')
        $present = @($userPath -split ';') + @($env:Path -split ';') |
            Where-Object { $_ -and [Environment]::ExpandEnvironmentVariables($_).TrimEnd('\') -ieq $entry }
        if ($present) { return }

        if (Confirm-Step "$installDir is not on your PATH. Add it?") {
            $kind = if ($userPath) { $environment.GetValueKind('Path') } else { 'ExpandString' }
            $newPath = if ($userPath) { $userPath.TrimEnd(';') + ';' + $installDir } else { $installDir }
            Set-ItemProperty -Path 'HKCU:\Environment' -Name 'Path' -Value $newPath -Type $kind
            # Writing the registry tells no one; setting any user variable through .NET broadcasts the change,
            # so newly opened terminals see the new PATH.
            [Environment]::SetEnvironmentVariable('SHAMAN_PATH_BROADCAST', '1', 'User')
            [Environment]::SetEnvironmentVariable('SHAMAN_PATH_BROADCAST', $null, 'User')
            $env:Path = $env:Path.TrimEnd(';') + ';' + $installDir
            Write-Host "Added $installDir to your PATH."
        }
        else {
            Write-Host "$installDir is not on your PATH. Add it to run shaman from anywhere."
        }
    }

    if ($env:SHAMAN_VERSION) {
        $tag = $env:SHAMAN_VERSION
        try { Invoke-WebRequest -Uri "$releases/tag/$tag" -Method Head -UseBasicParsing | Out-Null }
        catch { throw "Could not find the Shaman release $tag. $_" }
    }
    else {
        # The latest release's page redirects to the release's own, which names its tag. Asked through .NET's
        # own request, which hands back a redirect it is told not to follow; Invoke-WebRequest counts that an
        # error, differently in each PowerShell.
        try {
            $request = [Net.WebRequest]::CreateHttp("$releases/latest")
            $request.Method = 'HEAD'
            $request.AllowAutoRedirect = $false
            $response = $request.GetResponse()
            try { $location = [string]$response.Headers['Location'] } finally { $response.Close() }
        }
        catch { throw "Could not read the latest Shaman release from GitHub. $_" }
        if (-not $location) { throw 'Could not read the latest Shaman release from GitHub: its releases page did not name one.' }
        $tag = $location.Substring($location.LastIndexOf('/') + 1)
    }
    # The repository releases its Relay too, under tags of its own, never marked latest; anything but a Shaman
    # release tag here is not one this installs.
    if ($tag -notmatch '^v\d+\.\d+\.\d+$') {
        throw "The release $tag is not a Shaman release, which are tagged like v0.1.2. Set SHAMAN_VERSION to the Shaman release to install."
    }

    if ($env:SHAMAN_DESKTOP -and $env:SHAMAN_DESKTOP -ne '0' -and $env:SHAMAN_DESKTOP -ne '1') {
        throw "SHAMAN_DESKTOP must be 0 or 1, got '$($env:SHAMAN_DESKTOP)'."
    }

    $desktopInstalled = Test-Path $desktopDest
    $existingInstall = (Test-Path $dest) -or $desktopInstalled
    $installed = $null
    if (Test-Path $dest) {
        $installed = try { (& $dest --version) -split ' ' | Select-Object -Last 1 } catch { $null }
    }
    $kept = if ($installed) { "v$installed" } else { 'the installed version' }

    # Asked before the "already installed" return so re-running can add the desktop app to an existing install.
    # SHAMAN_YES does not answer this question.
    if ($desktopInstalled) {
        $wantDesktop = $true
    }
    elseif ($env:SHAMAN_DESKTOP -eq '1') {
        $wantDesktop = $true
    }
    elseif ($env:SHAMAN_DESKTOP -eq '0') {
        $wantDesktop = $false
    }
    else {
        $wantDesktop = [bool](Confirm-Step 'Install the desktop app as well?' -AlwaysAsk)
    }

    if (-not $wantDesktop) {
        if ((Test-Path $dest) -and ("v$installed" -eq $tag)) {
            Write-Host "Shaman $tag is already installed at $dest."
            Add-ToPath
            return
        }
    }
    elseif ($desktopInstalled) {
        if ((Test-Path $dest) -and ("v$installed" -eq $tag) -and (Test-Path $shortcutPath)) {
            Write-Host "Shaman $tag is already installed at $installDir."
            Add-ToPath
            return
        }
    }

    # Each release attaches its checksum beside each archive, so the archive is verified without GitHub's API.
    if ($wantDesktop) {
        $file = "shaman-desktop-$tag-$target.zip"
        try {
            $checksum = (Invoke-WebRequest -Uri "$releases/download/$tag/$file.sha256" -UseBasicParsing).Content
        }
        catch {
            if ($desktopInstalled) {
                throw "Shaman $tag has no desktop app build for $target, or publishes no checksum for it. Because the desktop app is installed, nothing was upgraded so $kept stays installed. $_"
            }
            throw "Shaman $tag has no desktop app build for $target, or publishes no checksum for it, so it cannot be verified. $_"
        }
    }
    else {
        $file = "shaman-$tag-$target.zip"
        try {
            $checksum = (Invoke-WebRequest -Uri "$releases/download/$tag/$file.sha256" -UseBasicParsing).Content
        }
        catch { throw "Shaman $tag has no build for $target, or publishes no checksum for it, so it cannot be verified. $_" }
    }
    if ($checksum -is [byte[]]) { $checksum = [Text.Encoding]::ASCII.GetString($checksum) }
    $digest = ([string]$checksum -split '\s+')[0]
    if ($digest -notmatch '^[0-9a-fA-F]{64}$') { throw "The published checksum for $file is not a SHA-256 digest, so it cannot be verified." }

    # Windows will not replace an executable any process is running, a Client's as much as the Server's.
    # Asked before anything is downloaded, and acted on only once the new binary is verified.
    function Get-RunningProcess([string] $ProcessName, [string] $ExecutablePath) {
        if (-not (Test-Path $ExecutablePath)) { return @() }
        $resolved = (Resolve-Path $ExecutablePath).Path
        @(Get-Process -Name $ProcessName -ErrorAction SilentlyContinue | Where-Object { $_.Path -ieq $resolved })
    }
    $appRunning = @(Get-RunningProcess -ProcessName 'shaman-desktop' -ExecutablePath $desktopDest).Count -gt 0
    $shamanRunning = @(Get-RunningProcess -ProcessName 'shaman' -ExecutablePath $dest).Count -gt 0
    $running = $appRunning -or $shamanRunning
    if ($running) {
        $answer = Confirm-Step 'Shaman is running. Stopping it will interrupt any work in progress. Stop it and continue?'
        if ($null -eq $answer) {
            throw "Shaman is running and there is no terminal to ask on. Close it and run 'shaman server stop', or set SHAMAN_YES=1, and try again."
        }
        if (-not $answer) { throw "Shaman is still running, so $kept stays installed." }
    }

    function Copy-FileWithRetry([string] $Source, [string] $Destination) {
        # A process that has just exited can hold its executable for a moment longer.
        for ($attempt = 1; ; $attempt++) {
            try {
                Copy-Item -Path $Source -Destination $Destination -Force
                break
            }
            catch {
                if ($attempt -ge 10) { throw "Could not replace $Destination, so $kept stays installed. $_" }
                Start-Sleep -Milliseconds 300
            }
        }
    }

    $tmp = Join-Path ([IO.Path]::GetTempPath()) "shaman-install-$([Guid]::NewGuid().ToString('N'))"
    New-Item -ItemType Directory -Path $tmp | Out-Null
    try {
        Write-Host "Downloading Shaman $tag for $target"
        $archive = Join-Path $tmp $file
        Invoke-WebRequest -Uri "$releases/download/$tag/$file" -OutFile $archive -UseBasicParsing

        $actual = (Get-FileHash -Path $archive -Algorithm SHA256).Hash
        if ($actual -ine $digest) {
            throw "$file does not match its published checksum (expected $digest, got $($actual.ToLowerInvariant()))."
        }
        Expand-Archive -Path $archive -DestinationPath $tmp

        # Quit the desktop app before stopping the Server so the window closes cleanly first.
        if ($appRunning) {
            Write-Host 'Closing Shaman'
            $runningApps = @(Get-RunningProcess -ProcessName 'shaman-desktop' -ExecutablePath $desktopDest)
            foreach ($proc in $runningApps) {
                try { $proc.CloseMainWindow() | Out-Null } catch { Write-Verbose "CloseMainWindow failed: $_" }
            }
            if ($runningApps.Count -gt 0) {
                $runningApps | Wait-Process -Timeout 5 -ErrorAction SilentlyContinue
            }
            $leftApps = @(Get-RunningProcess -ProcessName 'shaman-desktop' -ExecutablePath $desktopDest)
            if ($leftApps.Count -gt 0) {
                $leftApps | Stop-Process -Force -ErrorAction SilentlyContinue
                $leftApps | Wait-Process -Timeout 10 -ErrorAction SilentlyContinue
            }
            if (@(Get-RunningProcess -ProcessName 'shaman-desktop' -ExecutablePath $desktopDest).Count -gt 0) {
                throw "Could not close Shaman; $kept stays installed."
            }
        }

        if ($shamanRunning -or ($appRunning -and @(Get-RunningProcess -ProcessName 'shaman' -ExecutablePath $dest).Count -gt 0)) {
            Write-Host 'Stopping Shaman'
            # The Server is asked to shut down cleanly; whatever is still running after that is ended.
            try { & $dest server stop *> $null } catch { Write-Verbose "Shaman server stop failed: $_" }
            $left = @(Get-RunningProcess -ProcessName 'shaman' -ExecutablePath $dest)
            if ($left.Count -gt 0) {
                $left | Stop-Process -Force -ErrorAction SilentlyContinue
                $left | Wait-Process -Timeout 10 -ErrorAction SilentlyContinue
            }
        }

        if (Test-Path -LiteralPath $installDir) {
            # Best-effort sweep of leftover backup files from earlier in-app updates.
            foreach ($pattern in @('.shaman*.old.*', '.app-icon-256.old.*')) {
                Get-ChildItem -LiteralPath $installDir -Filter $pattern -File -Force -ErrorAction SilentlyContinue |
                    ForEach-Object {
                        try {
                            Remove-Item -LiteralPath $_.FullName -Force -ErrorAction SilentlyContinue
                        }
                        catch {
                            Write-Verbose "Could not remove $($_.FullName): $_"
                        }
                    }
            }
        }

        New-Item -ItemType Directory -Path $installDir -Force | Out-Null
        if ($wantDesktop) {
            $pkgDir = Join-Path $tmp "shaman-desktop-$tag-$target"
            Copy-FileWithRetry -Source (Join-Path $pkgDir 'shaman.exe') -Destination $dest
            Copy-FileWithRetry -Source (Join-Path $pkgDir 'shaman-desktop.exe') -Destination $desktopDest
            Copy-FileWithRetry -Source (Join-Path $pkgDir 'app-icon-256.png') -Destination $iconDest

            # The desktop app registers its own AppUserModelId on start, so the shortcut carries no identity.
            New-Item -ItemType Directory -Path $startMenuPrograms -Force | Out-Null
            $resolvedDesktop = (Resolve-Path $desktopDest).Path
            $resolvedInstallDir = (Resolve-Path $installDir).Path
            $shell = New-Object -ComObject WScript.Shell
            $shortcut = $null
            try {
                $shortcut = $shell.CreateShortcut($shortcutPath)
                $shortcut.TargetPath = $resolvedDesktop
                $shortcut.WorkingDirectory = $resolvedInstallDir
                $shortcut.IconLocation = "$resolvedDesktop,0"
                $shortcut.Description = 'Shaman'
                $shortcut.Save()
            }
            finally {
                if ($null -ne $shortcut) {
                    [Runtime.InteropServices.Marshal]::ReleaseComObject($shortcut) | Out-Null
                }
                [Runtime.InteropServices.Marshal]::ReleaseComObject($shell) | Out-Null
            }
        }
        else {
            $binary = Join-Path $tmp "shaman-$tag-$target\shaman.exe"
            Copy-FileWithRetry -Source $binary -Destination $dest
        }
    }
    finally {
        Remove-Item -Path $tmp -Recurse -Force -ErrorAction SilentlyContinue
    }

    if ($wantDesktop) {
        Write-Host "Installed Shaman $tag to $installDir"
    }
    else {
        Write-Host "Installed Shaman $tag to $dest"
    }
    if ($appRunning) {
        Write-Host 'Shaman was closed for the upgrade. Open Shaman again when you are ready.'
    }
    if ($existingInstall -and -not $env:SHAMAN_VERSION -and (-not $wantDesktop -or $desktopInstalled)) {
        Write-Host "Tip: next time you can also run 'shaman update'."
    }
    Add-ToPath
}

if ($MyInvocation.InvocationName -ne '.') {
    Install-Shaman
}
