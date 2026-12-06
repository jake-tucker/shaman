# End-to-end tests for scripts/install.ps1 against a local HTTP release server and real Windows executables.
# Runs on Windows PowerShell 5.1 and PowerShell 7 without modifying the user's real Start menu, PATH, or install dir.

$ErrorActionPreference = 'Stop'

if ($PSVersionTable.PSVersion.Major -ge 6 -and -not $IsWindows) {
    throw 'scripts/test-install.ps1 runs on Windows only.'
}

$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$installScript = Join-Path $repoRoot 'scripts\install.ps1'
$iconSource = Join-Path $repoRoot 'assets\icon\app-icon-256.png'

$arch = try { [string][Runtime.InteropServices.RuntimeInformation]::OSArchitecture } catch { $null }
if (-not $arch) {
    $arch = if ($env:PROCESSOR_ARCHITEW6432) { $env:PROCESSOR_ARCHITEW6432 } else { $env:PROCESSOR_ARCHITECTURE }
}
$target = switch ($arch.ToUpperInvariant()) {
    { $_ -in 'X64', 'AMD64' } { 'x86_64-pc-windows-msvc' }
    'ARM64' { 'aarch64-pc-windows-msvc' }
    default { throw "Unsupported Windows architecture for test: $arch" }
}

$work = Join-Path ([IO.Path]::GetTempPath()) "shaman-install-test-$([Guid]::NewGuid().ToString('N'))"
New-Item -ItemType Directory -Path $work | Out-Null

$script:passed = 0
$script:failed = 0
$script:bgProcs = New-Object System.Collections.ArrayList

function Test-Condition([bool] $Condition, [string] $Message) {
    if (-not $Condition) {
        $script:failed++
        throw "FAIL: $Message"
    }
}

function Write-Pass([string] $Message) {
    $script:passed++
    Write-Host "PASS: $Message"
}

function Find-CSharpCompiler {
    $candidates = @(
        (Join-Path $env:WINDIR 'Microsoft.NET\Framework64\v4.0.30319\csc.exe'),
        (Join-Path $env:WINDIR 'Microsoft.NET\Framework\v4.0.30319\csc.exe')
    )
    foreach ($candidate in $candidates) {
        if (Test-Path $candidate) { return $candidate }
    }
    return $null
}

function Write-FakeBinarySet([string] $OutDir, [string] $Version) {
    New-Item -ItemType Directory -Path $OutDir -Force | Out-Null
    $shamanExe = Join-Path $OutDir 'shaman.exe'
    $desktopExe = Join-Path $OutDir 'shaman-desktop.exe'
    $csc = Find-CSharpCompiler

    if ($null -ne $csc) {
        $shamanCs = Join-Path $OutDir 'shaman.cs'
        $desktopCs = Join-Path $OutDir 'shaman-desktop.cs'

        @"
using System;
using System.Diagnostics;
using System.IO;
using System.Threading;

class Program {
    static int Main(string[] args) {
        if (args.Length > 0 && args[0] == "--version") {
            Console.WriteLine("shaman $Version");
            return 0;
        }
        if (args.Length > 0 && args[0] == "hold") {
            string flag = Environment.GetEnvironmentVariable("SHAMAN_TEST_SERVER_FILE");
            for (int i = 0; i < 600; i++) {
                if (!string.IsNullOrEmpty(flag) && !File.Exists(flag)) { return 0; }
                Thread.Sleep(100);
            }
            return 0;
        }
        if (args.Length > 1 && args[0] == "server" && args[1] == "stop") {
            string log = Environment.GetEnvironmentVariable("SHAMAN_TEST_EVENT_LOG");
            string appPidText = Environment.GetEnvironmentVariable("SHAMAN_TEST_APP_PID");
            if (!string.IsNullOrEmpty(log)) {
                bool alive = false;
                int pid;
                if (!string.IsNullOrEmpty(appPidText) && int.TryParse(appPidText, out pid)) {
                    try {
                        Process p = Process.GetProcessById(pid);
                        alive = !p.HasExited;
                    } catch {
                        alive = false;
                    }
                }
                File.AppendAllText(log, alive ? "server-stop:app-still-running\n" : "server-stop:app-already-gone\n");
            }
            string flag = Environment.GetEnvironmentVariable("SHAMAN_TEST_SERVER_FILE");
            if (!string.IsNullOrEmpty(flag) && File.Exists(flag)) {
                File.Delete(flag);
            }
            return 0;
        }
        return 0;
    }
}
"@ | Set-Content -Path $shamanCs -Encoding Ascii

        @"
using System;
using System.Threading;

class Program {
    static int Main(string[] args) {
        if (args.Length > 0 && args[0] == "hold") {
            Thread.Sleep(60000);
            return 0;
        }
        Console.WriteLine("shaman-desktop $Version");
        return 0;
    }
}
"@ | Set-Content -Path $desktopCs -Encoding Ascii

        & $csc /nologo /optimize /out:$shamanExe $shamanCs | Out-Null
        if ($LASTEXITCODE -ne 0) { throw "csc failed compiling $shamanExe" }
        & $csc /nologo /optimize /out:$desktopExe $desktopCs | Out-Null
        if ($LASTEXITCODE -ne 0) { throw "csc failed compiling $desktopExe" }
    }
    else {
        $shamanRs = Join-Path $OutDir 'shaman.rs'
        $desktopRs = Join-Path $OutDir 'shaman-desktop.rs'
        @"
use std::{env, fs, io::Write, path::Path, thread, time::Duration};

fn main() {
    let args: Vec<String> = env::args().collect();
    if args.get(1).map(String::as_str) == Some("--version") {
        println!("shaman $Version");
        return;
    }
    if args.get(1).map(String::as_str) == Some("hold") {
        let flag = env::var("SHAMAN_TEST_SERVER_FILE").ok();
        for _ in 0..600 {
            if let Some(ref f) = flag {
                if !Path::new(f).exists() { return; }
            }
            thread::sleep(Duration::from_millis(100));
        }
        return;
    }
    if args.get(1).map(String::as_str) == Some("server") && args.get(2).map(String::as_str) == Some("stop") {
        if let Ok(log) = env::var("SHAMAN_TEST_EVENT_LOG") {
            if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(log) {
                let _ = writeln!(f, "server-stop:called");
            }
        }
        if let Ok(flag) = env::var("SHAMAN_TEST_SERVER_FILE") {
            let _ = fs::remove_file(flag);
        }
    }
}
"@ | Set-Content -Path $shamanRs -Encoding Ascii

        @"
use std::{env, thread, time::Duration};

fn main() {
    let args: Vec<String> = env::args().collect();
    if args.get(1).map(String::as_str) == Some("hold") {
        thread::sleep(Duration::from_secs(60));
        return;
    }
    println!("shaman-desktop $Version");
}
"@ | Set-Content -Path $desktopRs -Encoding Ascii

        & rustc $shamanRs -o $shamanExe
        if ($LASTEXITCODE -ne 0) { throw "rustc failed compiling $shamanExe" }
        & rustc $desktopRs -o $desktopExe
        if ($LASTEXITCODE -ne 0) { throw "rustc failed compiling $desktopExe" }
    }
}

function Write-ArchiveWithSha256([string] $SourceDir, [string] $ArchivePath) {
    Compress-Archive -Path $SourceDir -DestinationPath $ArchivePath -Force
    $hash = (Get-FileHash -Path $ArchivePath -Algorithm SHA256).Hash.ToLowerInvariant()
    $name = Split-Path -Leaf $ArchivePath
    "$hash  $name" | Set-Content -Path "$ArchivePath.sha256" -Encoding Ascii
}

function Get-ShortcutInfo([string] $ShortcutPath) {
    $shell = New-Object -ComObject WScript.Shell
    $sc = $null
    try {
        $sc = $shell.CreateShortcut($ShortcutPath)
        return [pscustomobject]@{
            TargetPath       = $sc.TargetPath
            WorkingDirectory = $sc.WorkingDirectory
            IconLocation     = $sc.IconLocation
            Description      = $sc.Description
        }
    }
    finally {
        if ($null -ne $sc) { [Runtime.InteropServices.Marshal]::ReleaseComObject($sc) | Out-Null }
        [Runtime.InteropServices.Marshal]::ReleaseComObject($shell) | Out-Null
    }
}

$listener = $null
$serverRunspace = $null
$serverPs = $null
$serverAsync = $null

$savedEnv = @{
    SHAMAN_RELEASES_URL     = $env:SHAMAN_RELEASES_URL
    SHAMAN_INSTALL_DIR      = $env:SHAMAN_INSTALL_DIR
    SHAMAN_VERSION          = $env:SHAMAN_VERSION
    SHAMAN_DESKTOP          = $env:SHAMAN_DESKTOP
    SHAMAN_YES              = $env:SHAMAN_YES
    APPDATA                 = $env:APPDATA
    PATH                    = $env:Path
    SHAMAN_TEST_SERVER_FILE = $env:SHAMAN_TEST_SERVER_FILE
    SHAMAN_TEST_EVENT_LOG   = $env:SHAMAN_TEST_EVENT_LOG
    SHAMAN_TEST_APP_PID     = $env:SHAMAN_TEST_APP_PID
}

try {
    # Build fixtures for v0.1.0 (bare + desktop), v0.2.0 (bare + desktop), v0.3.0 (bare ONLY).
    $fixtures = Join-Path $work 'releases'
    foreach ($ver in @('0.1.0', '0.2.0', '0.3.0')) {
        $tag = "v$ver"
        $binDir = Join-Path $work "bins\$tag"
        $tagDir = Join-Path $fixtures $tag
        New-Item -ItemType Directory -Path $tagDir -Force | Out-Null
        Write-FakeBinarySet -OutDir $binDir -Version $ver

        $bareStem = "shaman-$tag-$target"
        $bareStage = Join-Path $work "stage\$bareStem"
        New-Item -ItemType Directory -Path $bareStage -Force | Out-Null
        Copy-Item -Path (Join-Path $binDir 'shaman.exe') -Destination (Join-Path $bareStage 'shaman.exe') -Force
        Write-ArchiveWithSha256 -SourceDir $bareStage -ArchivePath (Join-Path $tagDir "$bareStem.zip")

        if ($ver -ne '0.3.0') {
            $deskStem = "shaman-desktop-$tag-$target"
            $deskStage = Join-Path $work "stage\$deskStem"
            New-Item -ItemType Directory -Path $deskStage -Force | Out-Null
            Copy-Item -Path (Join-Path $binDir 'shaman.exe') -Destination (Join-Path $deskStage 'shaman.exe') -Force
            Copy-Item -Path (Join-Path $binDir 'shaman-desktop.exe') -Destination (Join-Path $deskStage 'shaman-desktop.exe') -Force
            Copy-Item -Path $iconSource -Destination (Join-Path $deskStage 'app-icon-256.png') -Force
            Write-ArchiveWithSha256 -SourceDir $deskStage -ArchivePath (Join-Path $tagDir "$deskStem.zip")
        }
    }

    # Find an ephemeral port and start a local HttpListener bound to localhost (permitted for non-admin users).
    $tcp = New-Object System.Net.Sockets.TcpListener([Net.IPAddress]::Loopback, 0)
    $tcp.Start()
    $port = $tcp.LocalEndpoint.Port
    $tcp.Stop()

    $prefix = "http://localhost:$port/"
    $listener = New-Object System.Net.HttpListener
    $listener.Prefixes.Add($prefix)
    $listener.Start()

    $serverRunspace = [RunspaceFactory]::CreateRunspace()
    $serverRunspace.Open()
    $serverPs = [PowerShell]::Create()
    $serverPs.Runspace = $serverRunspace
    [void]$serverPs.AddScript({
        param($httpListener, $rootDir, $listenPort)
        while ($httpListener.IsListening) {
            try { $ctx = $httpListener.GetContext() } catch { break }
            $req = $ctx.Request
            $resp = $ctx.Response
            try {
                $path = $req.Url.AbsolutePath
                if ($path -eq '/releases/latest') {
                    $resp.StatusCode = 302
                    $resp.RedirectLocation = "http://localhost:$listenPort/releases/tag/v0.2.0"
                }
                elseif ($path.StartsWith('/releases/tag/')) {
                    $tagName = $path.Substring('/releases/tag/'.Length)
                    if (Test-Path (Join-Path $rootDir $tagName)) { $resp.StatusCode = 200 } else { $resp.StatusCode = 404 }
                }
                elseif ($path.StartsWith('/releases/download/')) {
                    $rel = $path.Substring('/releases/download/'.Length).Replace('/', '\')
                    $full = Join-Path $rootDir $rel
                    if (Test-Path $full -PathType Leaf) {
                        $bytes = [IO.File]::ReadAllBytes($full)
                        $resp.StatusCode = 200
                        $resp.ContentLength64 = $bytes.Length
                        if ($req.HttpMethod -ne 'HEAD') {
                            $resp.OutputStream.Write($bytes, 0, $bytes.Length)
                        }
                    }
                    else {
                        $resp.StatusCode = 404
                    }
                }
                else {
                    $resp.StatusCode = 404
                }
            }
            finally {
                $resp.Close()
            }
        }
    }).AddArgument($listener).AddArgument($fixtures).AddArgument($port)
    $serverAsync = $serverPs.BeginInvoke()

    $releasesUrl = "http://localhost:$port/releases"

    # Dot-source install.ps1 to load Install-Shaman for interactive -Prompt tests.
    . $installScript

    function Get-Sandbox([string] $Name) {
        $dir = Join-Path $work "case-$Name"
        $bin = Join-Path $dir 'bin'
        $appdata = Join-Path $dir 'appdata'
        New-Item -ItemType Directory -Path $bin, $appdata -Force | Out-Null
        return [pscustomobject]@{
            Dir          = $dir
            Bin          = $bin
            AppData      = $appdata
            Shaman       = (Join-Path $bin 'shaman.exe')
            Desktop      = (Join-Path $bin 'shaman-desktop.exe')
            Icon         = (Join-Path $bin 'app-icon-256.png')
            ShortcutPath = (Join-Path $appdata 'Microsoft\Windows\Start Menu\Programs\Shaman.lnk')
        }
    }

    function Invoke-Case([pscustomobject] $Box, [hashtable] $Vars, [scriptblock] $Prompt) {
        $env:SHAMAN_RELEASES_URL = $releasesUrl
        $env:SHAMAN_INSTALL_DIR = $Box.Bin
        $env:APPDATA = $Box.AppData
        $env:Path = "$($Box.Bin);$($savedEnv.PATH)"
        $env:SHAMAN_VERSION = $null
        $env:SHAMAN_DESKTOP = $null
        $env:SHAMAN_YES = $null
        $env:SHAMAN_TEST_SERVER_FILE = $null
        $env:SHAMAN_TEST_EVENT_LOG = $null
        $env:SHAMAN_TEST_APP_PID = $null
        foreach ($k in $Vars.Keys) {
            [Environment]::SetEnvironmentVariable($k, $Vars[$k], 'Process')
        }
        Install-Shaman -Prompt $Prompt
    }

    # 1. Real non-interactive child process (stdin redirected): answer is no, installs bare shaman.exe only.
    $box = Get-Sandbox 'non-interactive-child'
    $pwshExe = (Get-Process -Id $PID).Path
    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = $pwshExe
    $psi.Arguments = "-NoProfile -ExecutionPolicy Bypass -File `"$installScript`""
    $psi.RedirectStandardInput = $true
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $psi.UseShellExecute = $false
    $psi.EnvironmentVariables['SHAMAN_RELEASES_URL'] = $releasesUrl
    $psi.EnvironmentVariables['SHAMAN_INSTALL_DIR'] = $box.Bin
    $psi.EnvironmentVariables['APPDATA'] = $box.AppData
    $psi.EnvironmentVariables['SHAMAN_VERSION'] = 'v0.1.0'
    $psi.EnvironmentVariables['SHAMAN_YES'] = '1'
    $psi.EnvironmentVariables['PATH'] = "$($box.Bin);$($savedEnv.PATH)"
    $psi.EnvironmentVariables.Remove('SHAMAN_DESKTOP')
    $child = [System.Diagnostics.Process]::Start($psi)
    $child.StandardInput.Close()
    $childOut = $child.StandardOutput.ReadToEnd()
    $childErr = $child.StandardError.ReadToEnd()
    $child.WaitForExit()
    Test-Condition ($child.ExitCode -eq 0) "non-interactive child exited $($child.ExitCode): $childOut $childErr"
    Test-Condition (Test-Path $box.Shaman) 'non-interactive child installed shaman.exe'
    Test-Condition (-not (Test-Path $box.Desktop)) 'non-interactive child with SHAMAN_YES=1 must not install desktop app'
    Test-Condition (-not (Test-Path $box.ShortcutPath)) 'non-interactive child must not write Shaman.lnk'
    Write-Pass 'non-interactive child (even with SHAMAN_YES=1) defaults to no and installs bare shaman.exe only'

    # 2. Interactive with SHAMAN_YES=1 still asks desktop question, Enter defaults to no.
    $box = Get-Sandbox 'interactive-yes-still-asks'
    $asked = New-Object System.Collections.ArrayList
    Invoke-Case -Box $box -Vars @{ SHAMAN_VERSION = 'v0.1.0'; SHAMAN_YES = '1' } -Prompt {
        param($q)
        [void]$asked.Add($q)
        return ''
    }
    Test-Condition ($asked.Count -eq 1 -and $asked[0] -eq 'Install the desktop app as well?') "expected desktop prompt, got: $($asked -join '; ')"
    Test-Condition (Test-Path $box.Shaman) 'shaman.exe installed'
    Test-Condition (-not (Test-Path $box.Desktop)) 'Enter defaults to no'
    Write-Pass 'SHAMAN_YES=1 does not answer desktop question and Enter defaults to no'

    # 3. SHAMAN_DESKTOP=0 silences question and installs bare only.
    $box = Get-Sandbox 'desktop-0'
    $asked = New-Object System.Collections.ArrayList
    Invoke-Case -Box $box -Vars @{ SHAMAN_VERSION = 'v0.1.0'; SHAMAN_DESKTOP = '0' } -Prompt {
        param($q)
        [void]$asked.Add($q)
        return 'y'
    }
    Test-Condition ($asked.Count -eq 0) 'SHAMAN_DESKTOP=0 must silence prompt'
    Test-Condition (-not (Test-Path $box.Desktop)) 'SHAMAN_DESKTOP=0 skips desktop app'
    Write-Pass 'SHAMAN_DESKTOP=0 silences question and skips desktop app'

    # 4. SHAMAN_DESKTOP=1 silences question and installs both exes, PNG, and Start menu Shaman.lnk.
    $box = Get-Sandbox 'desktop-1'
    $asked = New-Object System.Collections.ArrayList
    Invoke-Case -Box $box -Vars @{ SHAMAN_VERSION = 'v0.1.0'; SHAMAN_DESKTOP = '1' } -Prompt {
        param($q)
        [void]$asked.Add($q)
        return 'n'
    }
    Test-Condition ($asked.Count -eq 0) 'SHAMAN_DESKTOP=1 must silence prompt'
    Test-Condition ((& $box.Shaman --version) -eq 'shaman 0.1.0') 'shaman.exe v0.1.0 installed'
    Test-Condition ((& $box.Desktop) -eq 'shaman-desktop 0.1.0') 'shaman-desktop.exe v0.1.0 installed'
    Test-Condition (Test-Path $box.Icon) 'app-icon-256.png installed'
    Test-Condition ((Get-FileHash $box.Icon -Algorithm SHA256).Hash -eq (Get-FileHash $iconSource -Algorithm SHA256).Hash) 'app-icon-256.png matches source'
    Test-Condition (Test-Path $box.ShortcutPath) 'Shaman.lnk written in Start menu Programs folder'
    $scInfo = Get-ShortcutInfo $box.ShortcutPath
    Test-Condition ($scInfo.TargetPath -ieq (Resolve-Path $box.Desktop).Path) "Shaman.lnk TargetPath expected $($box.Desktop), got $($scInfo.TargetPath)"
    Write-Pass 'SHAMAN_DESKTOP=1 installs both executables, PNG, and Start menu Shaman.lnk'

    # 5. Invalid SHAMAN_DESKTOP throws cleanly.
    $box = Get-Sandbox 'desktop-invalid'
    $threw = $false
    try { Invoke-Case -Box $box -Vars @{ SHAMAN_VERSION = 'v0.1.0'; SHAMAN_DESKTOP = 'maybe' } -Prompt { return 'n' } }
    catch { $threw = $_.Exception.Message -like '*SHAMAN_DESKTOP must be 0 or 1*' }
    Test-Condition $threw 'invalid SHAMAN_DESKTOP must throw'
    Write-Pass 'invalid SHAMAN_DESKTOP fails cleanly'

    # 6. Bare shaman.exe already at tag still asks desktop question BEFORE already-installed return.
    $box = Get-Sandbox 'bare-already-installed'
    Invoke-Case -Box $box -Vars @{ SHAMAN_VERSION = 'v0.1.0'; SHAMAN_DESKTOP = '0' } -Prompt { return 'n' }
    $asked = New-Object System.Collections.ArrayList
    Invoke-Case -Box $box -Vars @{ SHAMAN_VERSION = 'v0.1.0' } -Prompt {
        param($q)
        [void]$asked.Add($q)
        return 'n'
    }
    Test-Condition ($asked.Count -eq 1 -and $asked[0] -eq 'Install the desktop app as well?') 're-run at same tag must ask desktop question'
    Test-Condition (-not (Test-Path $box.Desktop)) 'declining stays bare'
    Invoke-Case -Box $box -Vars @{ SHAMAN_VERSION = 'v0.1.0' } -Prompt { return 'y' }
    Test-Condition (Test-Path $box.Desktop) 'accepting installs desktop app at same tag'
    Test-Condition (Test-Path $box.ShortcutPath) 'accepting creates Shaman.lnk'
    Write-Pass 'bare install at same tag asks desktop question before already-installed return'

    # 7. Upgrade when desktop app is already installed asks nothing and upgrades to latest (v0.2.0).
    $asked = New-Object System.Collections.ArrayList
    $desktopUpgradeOut = Invoke-Case -Box $box -Vars @{} -Prompt {
        param($q)
        [void]$asked.Add($q)
        return 'n'
    } 6>&1
    $desktopUpgradeText = ($desktopUpgradeOut | ForEach-Object { [string]$_ }) -join "`n"
    Test-Condition ($asked.Count -eq 0) 'upgrade of installed desktop app must ask nothing'
    Test-Condition ($desktopUpgradeText -like "*Tip: next time you can also run 'shaman update'.*") "unpinned desktop upgrade must print upgrade tip, got: $desktopUpgradeText"
    Test-Condition ((& $box.Shaman --version) -eq 'shaman 0.2.0') 'upgrade updates shaman.exe to v0.2.0'
    Test-Condition ((& $box.Desktop) -eq 'shaman-desktop 0.2.0') 'upgrade updates shaman-desktop.exe to v0.2.0'
    Write-Pass 'upgrade with desktop app installed asks nothing, upgrades all files, and prints upgrade tip'

    # 8. Missing desktop asset guard: v0.3.0 has bare shaman.exe only -> stops and upgrades nothing.
    $threw = $false
    try { Invoke-Case -Box $box -Vars @{ SHAMAN_VERSION = 'v0.3.0' } -Prompt { return 'y' } }
    catch { $threw = $_.Exception.Message -like '*nothing was upgraded*' }
    Test-Condition $threw 'missing desktop asset must throw with nothing-was-upgraded message'
    Test-Condition ((& $box.Shaman --version) -eq 'shaman 0.2.0') 'missing asset leaves shaman.exe at v0.2.0'
    Test-Condition ((& $box.Desktop) -eq 'shaman-desktop 0.2.0') 'missing asset leaves shaman-desktop.exe at v0.2.0'
    Write-Pass 'missing desktop asset stops and upgrades nothing'

    # 9. Running desktop app + running shaman.exe upgrade: quits app BEFORE stopping Server, says to open again.
    $box = Get-Sandbox 'running-upgrade'
    Invoke-Case -Box $box -Vars @{ SHAMAN_VERSION = 'v0.1.0'; SHAMAN_DESKTOP = '1' } -Prompt { return 'n' }
    $serverFile = Join-Path $box.Dir 'server.running'
    $eventLog = Join-Path $box.Dir 'events.log'
    Set-Content -Path $serverFile -Value 'running' -Encoding Ascii

    $env:SHAMAN_TEST_SERVER_FILE = $serverFile
    $appProc = Start-Process -FilePath $box.Desktop -ArgumentList 'hold' -PassThru -WindowStyle Hidden
    [void]$script:bgProcs.Add($appProc)
    $shamanProc = Start-Process -FilePath $box.Shaman -ArgumentList 'hold' -PassThru -WindowStyle Hidden
    [void]$script:bgProcs.Add($shamanProc)
    Start-Sleep -Milliseconds 300

    # 9a. Declining running prompt leaves v0.1.0 installed and processes alive.
    $asked = New-Object System.Collections.ArrayList
    $threw = $false
    try {
        Invoke-Case -Box $box -Vars @{
            SHAMAN_VERSION          = 'v0.2.0'
            SHAMAN_TEST_SERVER_FILE = $serverFile
            SHAMAN_TEST_EVENT_LOG   = $eventLog
            SHAMAN_TEST_APP_PID     = [string]$appProc.Id
        } -Prompt {
            param($q)
            [void]$asked.Add($q)
            return 'n'
        }
    }
    catch { $threw = $true }
    Test-Condition $threw 'declining running prompt must throw'
    Test-Condition ($asked.Count -eq 1 -and $asked[0] -like 'Shaman is running.*') "expected Shaman-is-running prompt, got: $($asked -join '; ')"
    Test-Condition (-not $appProc.HasExited) 'declining must keep running app alive'
    Test-Condition ((& $box.Shaman --version) -eq 'shaman 0.1.0') 'declining keeps v0.1.0'

    # 9b. Accepting running prompt quits app BEFORE stopping Server, upgrades to v0.2.0, and says to open again.
    $upgradeOut = Invoke-Case -Box $box -Vars @{
        SHAMAN_VERSION          = 'v0.2.0'
        SHAMAN_TEST_SERVER_FILE = $serverFile
        SHAMAN_TEST_EVENT_LOG   = $eventLog
        SHAMAN_TEST_APP_PID     = [string]$appProc.Id
    } -Prompt { return 'y' } 6>&1
    $upgradeText = ($upgradeOut | ForEach-Object { [string]$_ }) -join "`n"
    Test-Condition ($upgradeText -like '*Open Shaman again*') "expected reopen message, got: $upgradeText"
    Test-Condition (-not ($upgradeText -like "*Tip: next time you can also run 'shaman update'.*")) "pinned SHAMAN_VERSION upgrade must not print upgrade tip, got: $upgradeText"
    Test-Condition $appProc.HasExited 'accepting must close running shaman-desktop.exe'
    Test-Condition (-not (Test-Path $serverFile)) 'accepting must stop running Server'
    Test-Condition ((& $box.Shaman --version) -eq 'shaman 0.2.0') 'running upgrade updates shaman.exe to v0.2.0'
    Test-Condition ((& $box.Desktop) -eq 'shaman-desktop 0.2.0') 'running upgrade updates shaman-desktop.exe to v0.2.0'
    $events = (Get-Content -Path $eventLog -Raw).Trim()
    if ($null -ne (Find-CSharpCompiler)) {
        Test-Condition ($events -eq 'server-stop:app-already-gone') "expected app exited before server stop, got: $events"
    }
    Write-Pass 'running window + Server upgrade quits app before stopping Server, upgrades, and says to open again'

    # 10. Upgrade tip edge cases: fresh install and desktop addition omit tip; unpinned bare upgrade prints tip.
    $tipLine = "Tip: next time you can also run 'shaman update'."
    $box = Get-Sandbox 'upgrade-tip-fresh'
    $freshOut = Invoke-Case -Box $box -Vars @{ SHAMAN_DESKTOP = '0' } -Prompt { return 'n' } 6>&1
    $freshText = ($freshOut | ForEach-Object { [string]$_ }) -join "`n"
    Test-Condition (-not ($freshText -like "*$tipLine*")) "fresh install must not print upgrade tip, got: $freshText"

    $box = Get-Sandbox 'upgrade-tip-bare'
    Invoke-Case -Box $box -Vars @{ SHAMAN_VERSION = 'v0.1.0'; SHAMAN_DESKTOP = '0' } -Prompt { return 'n' }
    $bareUpgradeOut = Invoke-Case -Box $box -Vars @{ SHAMAN_DESKTOP = '0' } -Prompt { return 'n' } 6>&1
    $bareUpgradeText = ($bareUpgradeOut | ForEach-Object { [string]$_ }) -join "`n"
    Test-Condition ($bareUpgradeText -like "*$tipLine*") "unpinned bare upgrade must print upgrade tip, got: $bareUpgradeText"

    $box = Get-Sandbox 'upgrade-tip-add-desktop'
    Invoke-Case -Box $box -Vars @{ SHAMAN_VERSION = 'v0.1.0'; SHAMAN_DESKTOP = '0' } -Prompt { return 'n' }
    $addDesktopOut = Invoke-Case -Box $box -Vars @{ SHAMAN_DESKTOP = '1' } -Prompt { return 'n' } 6>&1
    $addDesktopText = ($addDesktopOut | ForEach-Object { [string]$_ }) -join "`n"
    Test-Condition (-not ($addDesktopText -like "*$tipLine*")) "adding desktop app must not print upgrade tip, got: $addDesktopText"
    Write-Pass 'upgrade tip prints only for unpinned upgrades without desktop addition'

    # 11. Best-effort sweep of leftover .shaman*.old.* and .app-icon-256.old.* files in install dir.
    $box = Get-Sandbox 'old-sweep'
    Invoke-Case -Box $box -Vars @{ SHAMAN_VERSION = 'v0.1.0'; SHAMAN_DESKTOP = '1' } -Prompt { return 'n' }
    $oldShaman = Join-Path $box.Bin '.shaman.old.abc123'
    $oldDesktop = Join-Path $box.Bin '.shaman-desktop.old.abc123'
    $oldIcon = Join-Path $box.Bin '.app-icon-256.old.abc123'
    $keepFile = Join-Path $box.Bin 'keep-me.txt'
    Set-Content -Path $oldShaman -Value 'old' -Encoding Ascii
    Set-Content -Path $oldDesktop -Value 'old' -Encoding Ascii
    Set-Content -Path $oldIcon -Value 'old' -Encoding Ascii
    Set-Content -Path $keepFile -Value 'keep' -Encoding Ascii

    Invoke-Case -Box $box -Vars @{} -Prompt { return 'n' }
    Test-Condition (-not (Test-Path $oldShaman)) 'sweep must remove leftover .shaman.old.*'
    Test-Condition (-not (Test-Path $oldDesktop)) 'sweep must remove leftover .shaman-desktop.old.*'
    Test-Condition (-not (Test-Path $oldIcon)) 'sweep must remove leftover .app-icon-256.old.*'
    Test-Condition (Test-Path $keepFile) 'sweep must not remove unrelated files'
    Test-Condition ((& $box.Shaman --version) -eq 'shaman 0.2.0') 'upgrade succeeds alongside .old.* sweep'
    Write-Pass 'install.ps1 sweeps leftover .shaman*.old.* and .app-icon-256.old.* files'

    Write-Host "`nSummary: $($script:passed) passed, $($script:failed) failed"
}
finally {
    foreach ($p in $script:bgProcs) {
        if ($null -ne $p -and -not $p.HasExited) {
            try { $p.Kill() } catch { Write-Verbose "Kill failed: $_" }
        }
    }
    if ($null -ne $listener) {
        try { $listener.Stop() } catch { Write-Verbose "Listener stop failed: $_" }
        try { $listener.Close() } catch { Write-Verbose "Listener close failed: $_" }
    }
    if ($null -ne $serverPs) {
        if ($null -ne $serverAsync) {
            try { $serverPs.EndInvoke($serverAsync) | Out-Null } catch { Write-Verbose "EndInvoke failed: $_" }
        }
        $serverPs.Dispose()
    }
    if ($null -ne $serverRunspace) {
        $serverRunspace.Close()
        $serverRunspace.Dispose()
    }
    foreach ($k in $savedEnv.Keys) {
        [Environment]::SetEnvironmentVariable($k, $savedEnv[$k], 'Process')
    }
    Remove-Item -Path $work -Recurse -Force -ErrorAction SilentlyContinue
}
