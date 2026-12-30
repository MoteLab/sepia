param(
    [string]$OutDir = "dist",
    [string]$BinaryPath = "target/release/sepia.exe",
    [switch]$SkipNsis
)

$ErrorActionPreference = "Stop"

$root = (Resolve-Path "$PSScriptRoot/../..").Path
$cargoToml = Get-Content (Join-Path $root "Cargo.toml") -Raw
if ($cargoToml -notmatch '(?m)^version\s*=\s*"([^"]+)"') {
    throw "Unable to read workspace version from Cargo.toml"
}
$version = $Matches[1]
$numericParts = ($version -replace '-.*$', '').Split('.')
while ($numericParts.Count -lt 4) { $numericParts += '0' }
$viVersion = ($numericParts[0..3] -join '.')

$exePath = if ([IO.Path]::IsPathRooted($BinaryPath)) { $BinaryPath } else { Join-Path $root $BinaryPath }
if (-not (Test-Path -LiteralPath $exePath)) {
    throw "Release binary not found at '$exePath'. Build first with: cargo build --release --locked -p sepia-app --bin sepia"
}

$exeSize = (Get-Item -LiteralPath $exePath).Length
if ($exeSize -gt 25000000) {
    throw "sepia.exe exceeds 25 MB limit ($exeSize bytes)"
}

$requiredFonts = @(
    "LXGWWenKaiGBScreen.ttf",
    "Literata[opsz,wght].ttf",
    "Literata-Italic[opsz,wght].ttf",
    "NotoSansDevanagari-Regular.ttf",
    "SepiaTitles.ttf",
    "NotoSansSymbols2-Regular.ttf",
    "JetBrainsMono-Regular.ttf",
    "JetBrainsMono-Bold.ttf"
)
$requiredFontLicenses = @(
    "LXGWWenKai-OFL.txt",
    "Literata-OFL.txt",
    "NotoFallback-OFL.txt",
    "JetBrainsMono-OFL.txt",
    "NotoSansSC-OFL.txt"
)

$outPath = if ([IO.Path]::IsPathRooted($OutDir)) { $OutDir } else { Join-Path $root $OutDir }
$stage = Join-Path $root "target/package-stage/windows-x64"
if (Test-Path -LiteralPath $stage) { Remove-Item -LiteralPath $stage -Recurse -Force }
New-Item -ItemType Directory -Force -Path $outPath, "$stage/assets/fonts/licenses" | Out-Null

Copy-Item -LiteralPath $exePath -Destination "$stage/sepia.exe" -Force
Copy-Item -LiteralPath (Join-Path $root "LICENSE-MIT") -Destination "$stage/LICENSE-MIT" -Force
Copy-Item -LiteralPath (Join-Path $root "LICENSE-APACHE") -Destination "$stage/LICENSE-APACHE" -Force

foreach ($font in $requiredFonts) {
    $src = Join-Path $root "assets/fonts/$font"
    if (-not (Test-Path -LiteralPath $src)) { throw "Missing bundled font: $font" }
    if ((Get-Item -LiteralPath $src).Length -lt 100000) {
        throw "Bundled font '$font' looks like a Git LFS pointer (<100 KB). Run 'git lfs pull' first."
    }
    Copy-Item -LiteralPath $src -Destination "$stage/assets/fonts/$font" -Force
}

foreach ($lic in $requiredFontLicenses) {
    $src = Join-Path $root "assets/fonts/licenses/$lic"
    if (-not (Test-Path -LiteralPath $src)) { throw "Missing font OFL license: $lic" }
    Copy-Item -LiteralPath $src -Destination "$stage/assets/fonts/licenses/$lic" -Force
}

Push-Location $root
try {
    & cargo xtask icon "$stage/sepia.ico"
    if ($LASTEXITCODE -ne 0) { throw "cargo xtask icon failed with exit code $LASTEXITCODE" }
} finally {
    Pop-Location
}

$mit = Get-Content (Join-Path $root "LICENSE-MIT") -Raw
$licenseNotice = @"
Sepia v$version
Dual-licensed under MIT OR Apache-2.0 (see LICENSE-MIT and LICENSE-APACHE).

Bundled Fonts (SIL Open Font License 1.1, see assets\fonts\licenses\):
- LXGW WenKai GB Screen (LXGWWenKai-OFL.txt)
- Literata (Literata-OFL.txt)
- Noto Sans Devanagari and Noto Sans Symbols 2 (NotoFallback-OFL.txt)
- JetBrains Mono (JetBrainsMono-OFL.txt)
- Sepia Interface and Sepia Titles, subsets of Noto Sans SC (NotoSansSC-OFL.txt)

---
$mit
"@
[IO.File]::WriteAllText("$stage/LICENSE-NOTICE.txt", $licenseNotice, (New-Object Text.UTF8Encoding $false))

$stem = "Sepia-$version-windows-x64"

# 1. Portable ZIP (excludes installer-only LICENSE-NOTICE.txt and sepia.ico).
$portableStage = Join-Path $root "target/package-stage/portable"
if (Test-Path -LiteralPath $portableStage) { Remove-Item -LiteralPath $portableStage -Recurse -Force }
New-Item -ItemType Directory -Force -Path "$portableStage/assets" | Out-Null
Copy-Item -LiteralPath "$stage/sepia.exe", "$stage/LICENSE-MIT", "$stage/LICENSE-APACHE" -Destination $portableStage -Force
Copy-Item -LiteralPath "$stage/assets/fonts" -Destination "$portableStage/assets/fonts" -Recurse -Force

$portableZip = Join-Path $outPath "$stem-portable.zip"
if (Test-Path -LiteralPath $portableZip) { Remove-Item -LiteralPath $portableZip -Force }
Add-Type -AssemblyName System.IO.Compression.FileSystem
[IO.Compression.ZipFile]::CreateFromDirectory($portableStage, $portableZip, [IO.Compression.CompressionLevel]::Optimal, $false)

$zipSize = (Get-Item -LiteralPath $portableZip).Length
Write-Host ("Portable ZIP: {0} ({1:N2} MB)" -f $portableZip, ($zipSize / 1MB))
if ($zipSize -gt 50000000) {
    throw "Portable ZIP exceeds 50 MB limit ($zipSize bytes)"
}

# 2. Windows NSIS installer.
if (-not $SkipNsis) {
    $makensis = (Get-Command makensis -ErrorAction SilentlyContinue | Select-Object -ExpandProperty Source -ErrorAction SilentlyContinue)
    if (-not $makensis -and (Test-Path "C:\Program Files (x86)\NSIS\makensis.exe")) {
        $makensis = "C:\Program Files (x86)\NSIS\makensis.exe"
    }
    if (-not $makensis) {
        throw "NSIS (makensis.exe) not found. Install NSIS 3.x or pass -SkipNsis."
    }
    $setupExe = Join-Path $outPath "$stem-setup.exe"
    $nsisArgs = @(
        "/V2",
        "/INPUTCHARSET", "UTF8",
        "/DVERSION=$version",
        "/DVIVERSION=$viVersion",
        "/DSOURCE=$stage",
        "/DOUT_FILE=$setupExe"
    )
    & $makensis @nsisArgs (Join-Path $root "packaging/windows/installer.nsi")
    if ($LASTEXITCODE -ne 0) { throw "makensis failed with exit code $LASTEXITCODE" }

    $setupSize = (Get-Item -LiteralPath $setupExe).Length
    Write-Host ("NSIS installer: {0} ({1:N2} MB)" -f $setupExe, ($setupSize / 1MB))
    if ($setupSize -gt 50000000) {
        throw "Windows installer exceeds 50 MB limit ($setupSize bytes)"
    }
}

# 3. SHA256SUMS.txt
$sumLines = @()
foreach ($file in (Get-ChildItem -LiteralPath $outPath -File -Filter "Sepia-*" | Sort-Object Name)) {
    $hash = (Get-FileHash -Algorithm SHA256 -LiteralPath $file.FullName).Hash.ToLowerInvariant()
    $sumLines += "$hash  $($file.Name)"
}
[IO.File]::WriteAllLines((Join-Path $outPath "SHA256SUMS.txt"), $sumLines, (New-Object Text.UTF8Encoding $false))
Get-Content (Join-Path $outPath "SHA256SUMS.txt")
