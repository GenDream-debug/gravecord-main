param(
    [string]$Version = "",
    [string]$OutDir = "dist"
)

$ErrorActionPreference = "Stop"

$repoRoot = Split-Path -Parent $PSScriptRoot
Set-Location $repoRoot

if (-not $Version) {
    $cargoToml = Get-Content (Join-Path $repoRoot "app\Cargo.toml") -Raw
    if ($cargoToml -match 'version\s*=\s*"([^"]+)"') {
        $Version = "v$($Matches[1])"
    } else {
        $Version = "build-$(Get-Date -Format 'yyyyMMdd')"
    }
}

Write-Host "Building Gravecord release ($Version)..." -ForegroundColor Cyan

# Ensure MSVC + NASM + Git + CMake are available if installed in standard locations
$extraPaths = @(
    "C:\Program Files\NASM",
    "$env:LOCALAPPDATA\bin\NASM",
    "C:\Program Files\Git\cmd",
    "C:\Program Files\Git\usr\bin",
    "C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\Common7\IDE\CommonExtensions\Microsoft\CMake\CMake\bin"
) | Where-Object { Test-Path $_ }
if ($extraPaths.Count -gt 0) {
    $env:PATH = ($extraPaths -join ";") + ";" + $env:PATH
}

$vcvars = "C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvars64.bat"
if (Test-Path $vcvars) {
    cmd /c "`"$vcvars`" >nul && cargo build -p gravecord --release"
} else {
    cargo build -p gravecord --release
}
if ($LASTEXITCODE -ne 0) { throw "Release build failed with exit code $LASTEXITCODE" }

$distRoot = Join-Path $repoRoot $OutDir
$stageDir = Join-Path $distRoot "Gravecord-windows-x64-portable"
$zipPath = Join-Path $distRoot "Gravecord-windows-x64-portable.zip"
$sumsPath = Join-Path $distRoot "SHA256SUMS.txt"

if (Test-Path $stageDir) { Remove-Item $stageDir -Recurse -Force }
if (Test-Path $zipPath) { Remove-Item $zipPath -Force }
New-Item -ItemType Directory -Force -Path $stageDir | Out-Null

Copy-Item (Join-Path $repoRoot "target\release\gravecord.exe") (Join-Path $stageDir "gravecord.exe") -Force
Copy-Item (Join-Path $repoRoot "LICENSE") (Join-Path $stageDir "LICENSE") -Force

$assetsDst = Join-Path $stageDir "app\assets"
New-Item -ItemType Directory -Force -Path $assetsDst | Out-Null
Copy-Item (Join-Path $repoRoot "app\assets\*") $assetsDst -Recurse -Force
# Never ship a stale local build placed next to the runtime assets.
$staleExe = Join-Path $assetsDst "gravecord.exe"
if (Test-Path $staleExe) { Remove-Item $staleExe -Force }

# Copy the VC++ 14.x x64 runtime DLLs next to the exe so the portable folder runs on a clean machine.
$crtGlobs = @(
    "C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Redist\MSVC\*\x64\Microsoft.VC143.CRT\*.dll",
    "C:\Program Files\Microsoft Visual Studio\2022\*\VC\Redist\MSVC\*\x64\Microsoft.VC143.CRT\*.dll"
)
if ($env:VCToolsRedistDir) {
    $crtGlobs += (Join-Path $env:VCToolsRedistDir "x64\Microsoft.VC143.CRT\*.dll")
}
$crtDlls = @()
foreach ($crtGlob in $crtGlobs) {
    $crtDlls += Get-ChildItem $crtGlob -ErrorAction SilentlyContinue
}
$crtDlls = $crtDlls | Sort-Object Name -Unique
if (-not $crtDlls) {
    throw "VC++ x64 CRT redistributable DLLs not found; cannot build a self-contained portable package"
}
foreach ($dll in $crtDlls) {
    Copy-Item $dll.FullName (Join-Path $stageDir $dll.Name) -Force
}

Compress-Archive -Path (Join-Path $stageDir "*") -DestinationPath $zipPath -CompressionLevel Optimal -Force

$zipHash = (Get-FileHash $zipPath -Algorithm SHA256).Hash.ToLowerInvariant()
$exeHash = (Get-FileHash (Join-Path $stageDir "gravecord.exe") -Algorithm SHA256).Hash.ToLowerInvariant()
@(
    "$zipHash  Gravecord-windows-x64-portable.zip"
    "$exeHash  gravecord.exe"
) | Set-Content -Path $sumsPath -Encoding ASCII

Write-Host ""
Write-Host "Release artifacts ready in ${distRoot}:" -ForegroundColor Green
Write-Host "  - Gravecord-windows-x64-portable.zip ($zipHash)"
Write-Host "  - SHA256SUMS.txt"
Write-Host ""
Write-Host "Publish to GitHub with:" -ForegroundColor Yellow
Write-Host "  gh release create $Version `"$zipPath`" `"$sumsPath`" --repo GenDream-debug/gravecord-main --title `"Gravecord $Version`" --generate-notes"
