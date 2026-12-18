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
# Discover the Visual Studio installation(s) on this machine: vswhere + the env that vcvars64.bat sets,
# then scan both the VC\Redist and the MSVC toolset's own redist folders (some CI images only keep the latter).
$vsRoots = New-Object System.Collections.Generic.List[string]
$vsWhere = Join-Path ${env:ProgramFiles(x86)} "Microsoft Visual Studio\Installer\vswhere.exe"
if (Test-Path $vsWhere) {
    & $vsWhere -products * -property installationPath 2>$null | ForEach-Object {
        if ($_ -and (Test-Path $_)) { $vsRoots.Add($_) }
    }
}
foreach ($pf in @($env:ProgramFiles, ${env:ProgramFiles(x86)})) {
    if (-not $pf) { continue }
    $vsBase = Join-Path $pf "Microsoft Visual Studio"
    if (Test-Path $vsBase) {
        Get-ChildItem $vsBase -Directory -ErrorAction SilentlyContinue | ForEach-Object {
            Get-ChildItem $_.FullName -Directory -ErrorAction SilentlyContinue | ForEach-Object {
                $vsRoots.Add($_.FullName)
            }
        }
    }
}
$crtDirs = New-Object System.Collections.Generic.List[string]
foreach ($root in ($vsRoots | Sort-Object -Unique)) {
    $vcvarsForRoot = Join-Path $root "VC\Auxiliary\Build\vcvars64.bat"
    if (Test-Path $vcvarsForRoot) {
        $vcEnv = cmd /c "`"$vcvarsForRoot`" >nul && echo VCToolsRedistDir=%VCToolsRedistDir%&& echo VCToolsInstallDir=%VCToolsInstallDir%&& echo VCINSTALLDIR=%VCINSTALLDIR%" 2>$null
        foreach ($line in $vcEnv) {
            if ($line -match '^VCToolsRedistDir=(.+)$') {
                $redistDir = $Matches[1].Trim()
                if ($redistDir -and (Test-Path $redistDir)) { $crtDirs.Add($redistDir) }
            } elseif ($line -match '^VCToolsInstallDir=(.+)$') {
                $toolsDir = $Matches[1].Trim()
                if ($toolsDir) { $crtDirs.Add((Join-Path $toolsDir "redist")) }
            } elseif ($line -match '^VCINSTALLDIR=(.+)$') {
                $vcDir = $Matches[1].Trim()
                if ($vcDir) { $crtDirs.Add((Join-Path $vcDir "Redist\MSVC")) }
            }
        }
    }
    $crtDirs.Add((Join-Path $root "VC\Redist\MSVC"))
    $toolsMsvc = Join-Path $root "VC\Tools\MSVC"
    if (Test-Path $toolsMsvc) {
        Get-ChildItem $toolsMsvc -Directory -ErrorAction SilentlyContinue | ForEach-Object {
            $crtDirs.Add((Join-Path $_.FullName "redist"))
        }
    }
}
$crtGlobs = @(
    "C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Redist\MSVC\*\x64\Microsoft.VC*.CRT\*.dll",
    "C:\Program Files\Microsoft Visual Studio\2022\*\VC\Redist\MSVC\*\x64\Microsoft.VC*.CRT\*.dll",
    "C:\Program Files\Microsoft Visual Studio\2022\*\VC\Tools\MSVC\*\redist\x64\Microsoft.VC*.CRT\*.dll"
)
foreach ($dir in ($crtDirs | Sort-Object -Unique)) {
    if (-not $dir -or -not (Test-Path $dir)) { continue }
    $crtGlobs += (Join-Path $dir "x64\Microsoft.VC*.CRT\*.dll")
    $crtGlobs += (Join-Path $dir "*\x64\Microsoft.VC*.CRT\*.dll")
    $crtGlobs += (Join-Path $dir "x64\Microsoft.VC*.CRT\*.dll")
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
