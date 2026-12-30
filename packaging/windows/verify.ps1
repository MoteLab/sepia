param(
    [string]$DistDir = "dist",
    [string]$BinaryPath = "target/release/sepia.exe"
)

$ErrorActionPreference = "Stop"

$root = (Resolve-Path "$PSScriptRoot/../..").Path
$cargoToml = Get-Content (Join-Path $root "Cargo.toml") -Raw
if ($cargoToml -notmatch '(?m)^version\s*=\s*"([^"]+)"') {
    throw "Unable to read workspace version from Cargo.toml"
}
$version = $Matches[1]
$stem = "Sepia-$version-windows-x64"

$outPath = if ([IO.Path]::IsPathRooted($DistDir)) { $DistDir } else { Join-Path $root $DistDir }
$exePath = if ([IO.Path]::IsPathRooted($BinaryPath)) { $BinaryPath } else { Join-Path $root $BinaryPath }
$setupExe = (Resolve-Path (Join-Path $outPath "$stem-setup.exe")).Path
$portableZip = (Resolve-Path (Join-Path $outPath "$stem-portable.zip")).Path

# 1. Verify embedded icon and size ceilings.
$shell = Add-Type -Name ShellIcon -Namespace SepiaVerify -PassThru -MemberDefinition '[DllImport("shell32.dll", CharSet = CharSet.Unicode)] public static extern uint ExtractIconEx(string file, int index, IntPtr large, IntPtr small, uint count);'
if ($shell::ExtractIconEx($exePath, -1, [IntPtr]::Zero, [IntPtr]::Zero, 0) -lt 1) {
    throw "sepia.exe has no embedded icon"
}
if ((Get-Item -LiteralPath $exePath).Length -gt 25000000) {
    throw "sepia.exe exceeds 25 MB"
}
if ((Get-Item -LiteralPath $setupExe).Length -gt 50000000) {
    throw "NSIS installer exceeds 50 MB"
}
if ((Get-Item -LiteralPath $portableZip).Length -gt 50000000) {
    throw "Portable ZIP exceeds 50 MB"
}

# Generate a sample EPUB and copy it to a nested Chinese path outside the workspace.
Push-Location $root
try {
    & cargo xtask samples | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "cargo xtask samples failed" }
} finally {
    Pop-Location
}

$work = Join-Path ([IO.Path]::GetTempPath()) ("sepia-verify-" + [Guid]::NewGuid().ToString("N"))
$installDir = Join-Path $work "Sepia 安装验证\v1.0"
$chineseDir = Join-Path $work "中文书库（测试）"
$chineseEpub = Join-Path $chineseDir "红楼梦·第一卷.epub"
New-Item -ItemType Directory -Force -Path $chineseDir | Out-Null
Copy-Item -LiteralPath (Join-Path $root "target/samples/mixed.epub") -Destination $chineseEpub -Force

$requiredFiles = @(
    "sepia.exe",
    "LICENSE-MIT",
    "LICENSE-APACHE",
    "assets\fonts\LXGWWenKaiGBScreen.ttf",
    "assets\fonts\Literata[opsz,wght].ttf",
    "assets\fonts\Literata-Italic[opsz,wght].ttf",
    "assets\fonts\NotoSansDevanagari-Regular.ttf",
    "assets\fonts\SepiaTitles.ttf",
    "assets\fonts\NotoSansSymbols2-Regular.ttf",
    "assets\fonts\JetBrainsMono-Regular.ttf",
    "assets\fonts\JetBrainsMono-Bold.ttf",
    "assets\fonts\licenses\LXGWWenKai-OFL.txt",
    "assets\fonts\licenses\Literata-OFL.txt",
    "assets\fonts\licenses\NotoFallback-OFL.txt",
    "assets\fonts\licenses\JetBrainsMono-OFL.txt",
    "assets\fonts\licenses\NotoSansSC-OFL.txt"
)

$menuShortcut = Join-Path ([Environment]::GetFolderPath("Programs")) "Sepia.lnk"

try {
    # 2. Clean silent install into a directory with spaces and Chinese characters.
    $installProc = Start-Process -FilePath $setupExe -ArgumentList "/S /D=$installDir" -Wait -PassThru
    if ($installProc.ExitCode -ne 0) {
        throw "NSIS silent install failed with exit code $($installProc.ExitCode)"
    }

    foreach ($rel in ($requiredFiles + @("sepia.ico", "uninstall.exe"))) {
        $p = Join-Path $installDir $rel
        if (-not (Test-Path -LiteralPath $p)) { throw "Installed package missing: $rel" }
    }

    # 3. Verify .epub file association, ProgID, App Paths, Uninstall entry, and Start Menu shortcut.
    $progCmd = (Get-ItemProperty -LiteralPath "HKCU:\Software\Classes\Sepia.EPUB\shell\open\command").'(default)'
    if ($progCmd -ne "`"$installDir\sepia.exe`" `"%1`"") {
        throw "Unexpected Sepia.EPUB open command: $progCmd"
    }
    $progIcon = (Get-ItemProperty -LiteralPath "HKCU:\Software\Classes\Sepia.EPUB\DefaultIcon").'(default)'
    if ($progIcon -ne "$installDir\sepia.ico") {
        throw "Unexpected Sepia.EPUB DefaultIcon: $progIcon"
    }
    if ($null -eq (Get-ItemProperty -LiteralPath "HKCU:\Software\Classes\.epub\OpenWithProgids").'Sepia.EPUB') {
        throw ".epub OpenWithProgids does not list Sepia.EPUB"
    }
    if ($null -eq (Get-ItemProperty -LiteralPath "HKCU:\Software\Classes\Applications\sepia.exe\SupportedTypes").'.epub') {
        throw "Applications\sepia.exe\SupportedTypes missing .epub"
    }
    $appPath = (Get-ItemProperty -LiteralPath "HKCU:\Software\Microsoft\Windows\CurrentVersion\App Paths\sepia.exe").'(default)'
    if ($appPath -ne "$installDir\sepia.exe") {
        throw "Unexpected App Paths entry: $appPath"
    }
    $displayVer = (Get-ItemProperty -LiteralPath "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\Sepia").DisplayVersion
    if ($displayVer -ne $version) {
        throw "Unexpected Uninstall DisplayVersion: $displayVer"
    }
    if (-not (Test-Path -LiteralPath $menuShortcut)) {
        throw "Start Menu shortcut missing: $menuShortcut"
    }

    # 4. Verify Chinese-path EPUB direct open from outside the source repository.
    Push-Location ([IO.Path]::GetTempPath())
    try {
        $benchOut = & (Join-Path $installDir "sepia.exe") --bench-mode open $chineseEpub 2>&1 | Out-String
        if ($LASTEXITCODE -ne 0 -or $benchOut -notmatch "bench_open") {
            throw "Installed sepia.exe failed Chinese-path direct open (exit=$LASTEXITCODE): $benchOut"
        }
        Write-Host "Installed Chinese-path open verified: $($benchOut.Trim())"
    } finally {
        Pop-Location
    }
} finally {
    # 5. Clean silent uninstall and verify no leftovers.
    $uninstaller = Join-Path $installDir "uninstall.exe"
    if (Test-Path -LiteralPath $uninstaller) {
        $uninstallProc = Start-Process -FilePath $uninstaller -ArgumentList "/S" -Wait -PassThru
        if ($uninstallProc.ExitCode -ne 0) {
            throw "NSIS silent uninstall failed with exit code $($uninstallProc.ExitCode)"
        }
        # NSIS copies uninstall.exe to %TEMP% and exits asynchronously when deleting itself; wait briefly.
        for ($i = 0; $i -lt 20 -and (Test-Path -LiteralPath $installDir); $i++) {
            Start-Sleep -Milliseconds 250
        }
    }
}

if (Test-Path -LiteralPath (Join-Path $installDir "sepia.exe")) { throw "Uninstall left sepia.exe behind" }
if (Test-Path -LiteralPath $menuShortcut) { throw "Uninstall left Start Menu shortcut behind" }
foreach ($reg in @(
    "HKCU:\Software\Classes\Sepia.EPUB",
    "HKCU:\Software\Classes\Applications\sepia.exe",
    "HKCU:\Software\Microsoft\Windows\CurrentVersion\App Paths\sepia.exe",
    "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\Sepia",
    "HKCU:\Software\Sepia"
)) {
    if (Test-Path -LiteralPath $reg) { throw "Uninstall left registry key behind: $reg" }
}
if ($null -ne (Get-ItemProperty -LiteralPath "HKCU:\Software\Classes\.epub\OpenWithProgids" -ErrorAction SilentlyContinue).'Sepia.EPUB') {
    throw "Uninstall left Sepia.EPUB in .epub OpenWithProgids"
}

# 6. Verify portable ZIP layout and Chinese-path direct open.
$portableDir = Join-Path $work "portable"
Expand-Archive -LiteralPath $portableZip -DestinationPath $portableDir -Force
foreach ($rel in $requiredFiles) {
    if (-not (Test-Path -LiteralPath (Join-Path $portableDir $rel))) {
        throw "Portable ZIP missing: $rel"
    }
}
Push-Location ([IO.Path]::GetTempPath())
try {
    $portableOut = & (Join-Path $portableDir "sepia.exe") --bench-mode open $chineseEpub 2>&1 | Out-String
    if ($LASTEXITCODE -ne 0 -or $portableOut -notmatch "bench_open") {
        throw "Portable sepia.exe failed Chinese-path direct open (exit=$LASTEXITCODE): $portableOut"
    }
    Write-Host "Portable Chinese-path open verified: $($portableOut.Trim())"
} finally {
    Pop-Location
}

Remove-Item -LiteralPath $work -Recurse -Force
Write-Host "Windows installer and portable package verification PASSED."
