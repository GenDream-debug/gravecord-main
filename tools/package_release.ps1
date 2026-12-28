param(
    [string]$Version = "",
    [string]$OutDir = "dist",
    [string]$PrebuiltApp = "",
    [string]$RuntimeDllDir = "",
    [switch]$SkipSums
)

$ErrorActionPreference = "Stop"

$repoRoot = Split-Path -Parent $PSScriptRoot
Set-Location $repoRoot

$cargoToml = Get-Content (Join-Path $repoRoot "app\Cargo.toml") -Raw
$pkgVersion = ""
if ($cargoToml -match '(?m)^version\s*=\s*"([^"]+)"') {
    $pkgVersion = $Matches[1]
}
if (-not $Version) {
    if ($pkgVersion) {
        $Version = "v$pkgVersion"
    } else {
        $Version = "build-$(Get-Date -Format 'yyyyMMdd')"
    }
}
if ($Version -match '^v(\d+\.\d+\.\d+)$') {
    $tagSemver = $Matches[1]
    if (-not $pkgVersion -or $pkgVersion -ne $tagSemver) {
        throw "Version mismatch: tag '$Version' expects app/Cargo.toml version '$tagSemver', found '$pkgVersion'"
    }
    $env:GRAVECORD_BUILD_VERSION = $tagSemver
}

if ($env:OPENH264_NO_ASM -eq "1") {
    throw "Refusing to build release with OPENH264_NO_ASM=1"
}

$env:GRAVECORD_BUILD_TAG = $Version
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

if (-not (Get-Command nasm -ErrorAction SilentlyContinue)) {
    throw "NASM was not found on PATH; cannot build release with assembly enabled"
}

$appSourceExe = ""
if ($PrebuiltApp) {
    $resolvedApp = (Resolve-Path $PrebuiltApp).Path
    if (-not (Test-Path $resolvedApp -PathType Leaf)) {
        throw "PrebuiltApp not found: $PrebuiltApp"
    }
    $appBytes = [System.IO.File]::ReadAllBytes($resolvedApp)
    if ($appBytes.Length -lt 64 -or $appBytes[0] -ne 0x4D -or $appBytes[1] -ne 0x5A) {
        throw "PrebuiltApp is not a valid PE (missing MZ header): $resolvedApp"
    }
    $peOffset = [BitConverter]::ToInt32($appBytes, 0x3C)
    if ($peOffset -lt 0 -or ($peOffset + 6) -gt $appBytes.Length) {
        throw "PrebuiltApp has invalid PE header offset: $resolvedApp"
    }
    $peSig = [BitConverter]::ToUInt32($appBytes, $peOffset)
    $machine = [BitConverter]::ToUInt16($appBytes, $peOffset + 4)
    if ($peSig -ne 0x00004550 -or $machine -ne 0x8664) {
        throw "PrebuiltApp is not a valid x64 AMD64 PE (sig=0x$($peSig.ToString('X')), machine=0x$($machine.ToString('X')))"
    }
    $appSourceExe = $resolvedApp
    Write-Host "Using verified prebuilt x64 binary: $appSourceExe" -ForegroundColor Cyan
} else {
    $vcvars = "C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvars64.bat"
    if (Test-Path $vcvars) {
        cmd /c "`"$vcvars`" >nul && cargo +stable build -p gravecord --release --locked"
    } else {
        cargo +stable build -p gravecord --release --locked
    }
    if ($LASTEXITCODE -ne 0) { throw "Release build failed with exit code $LASTEXITCODE" }
    $appSourceExe = Join-Path $repoRoot "target\release\gravecord.exe"
}

$distRoot = Join-Path $repoRoot $OutDir
$stageDir = Join-Path $distRoot "Gravecord-windows-x64-portable"
$zipPath = Join-Path $distRoot "Gravecord-windows-x64-portable.zip"
$sumsPath = Join-Path $distRoot "SHA256SUMS.txt"

if (Test-Path $stageDir) { Remove-Item $stageDir -Recurse -Force }
if (Test-Path $zipPath) { Remove-Item $zipPath -Force }
New-Item -ItemType Directory -Force -Path $stageDir | Out-Null

Copy-Item $appSourceExe (Join-Path $stageDir "gravecord.exe") -Force
Copy-Item (Join-Path $repoRoot "LICENSE") (Join-Path $stageDir "LICENSE") -Force

$assetsDst = Join-Path $stageDir "app\assets"
New-Item -ItemType Directory -Force -Path $assetsDst | Out-Null
$assetsSrc = Join-Path $repoRoot "app\assets"
Get-ChildItem -Path $assetsSrc -Recurse -File | ForEach-Object {
    $rel = $_.FullName.Substring($assetsSrc.Length).TrimStart('\', '/')
    $lowerName = $_.Name.ToLowerInvariant()
    $relParts = $rel.ToLowerInvariant() -split '[\\/]'
    # Never ship executables (e.g. a stale local build in app/assets/gravecord.exe) or user data/caches.
    if ($lowerName -match '\.(exe|pdb|log|db|db-wal|db-shm|sqlite|sqlite3|bak)$') { return }
    if ($lowerName -eq 'storage.json' -or $lowerName -eq 'storage.json.bak' -or $lowerName.StartsWith('.env')) { return }
    if ($relParts -contains 'local_cosmetics_cache' -or $relParts -contains 'private_soundboard' -or $relParts -contains 'sessions' -or $relParts -contains 'session' -or $relParts -contains 'tokens' -or $relParts -contains 'auth' -or $relParts -contains 'cache' -or $relParts -contains 'banners' -or $relParts -contains 'logs') { return }
    $target = Join-Path $assetsDst $rel
    $targetParent = Split-Path -Parent $target
    if (-not (Test-Path $targetParent)) { New-Item -ItemType Directory -Force -Path $targetParent | Out-Null }
    Copy-Item $_.FullName $target -Force
}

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
if ($RuntimeDllDir -and (Test-Path $RuntimeDllDir)) {
    $crtDlls += Get-ChildItem (Join-Path $RuntimeDllDir "*.dll") -ErrorAction SilentlyContinue
}
$crtDlls = $crtDlls | Sort-Object Name -Unique
if (-not $crtDlls) {
    throw "VC++ x64 CRT redistributable DLLs not found; cannot build a self-contained portable package"
}
$dllAllowPattern = '^(vcruntime140.*\.dll|msvcp140.*\.dll|concrt140\.dll|vccorlib140\.dll)$'
foreach ($dll in $crtDlls) {
    if ($dll.Name.ToLowerInvariant() -match $dllAllowPattern) {
        Copy-Item $dll.FullName (Join-Path $stageDir $dll.Name) -Force
    }
}

# Strict pre-zip allowlist & user-data audit so releases can NEVER ship user files or stale app/assets/gravecord.exe.
$stagedFiles = Get-ChildItem -Path $stageDir -Recurse -File
foreach ($f in $stagedFiles) {
    $rel = $f.FullName.Substring($stageDir.Length).TrimStart('\', '/').Replace('\', '/')
    $lowerRel = $rel.ToLowerInvariant()
    $parts = $lowerRel -split '/'
    $name = $parts[-1]
    if ($name -eq 'storage.json' -or $name -eq 'storage.json.bak' -or $name -match '\.(db|db-wal|db-shm|sqlite|sqlite3|log|bak)$' -or $name.StartsWith('.env')) {
        throw "Refusing to package forbidden user file: $rel"
    }
    if ($parts -contains 'local_cosmetics_cache' -or $parts -contains 'private_soundboard' -or $parts -contains 'sessions' -or $parts -contains 'session' -or $parts -contains 'tokens' -or $parts -contains 'auth' -or $parts -contains 'cache' -or $parts -contains 'banners' -or $parts -contains 'logs') {
        throw "Refusing to package forbidden user directory entry: $rel"
    }
    if ($parts.Count -eq 1) {
        $okRoot = ($name -eq 'gravecord.exe' -or $name -eq 'license' -or $name -eq 'license.txt' -or ($name -match $dllAllowPattern))
        if (-not $okRoot) {
            throw "Refusing to package unexpected root file: $rel"
        }
    } elseif ($parts[0] -eq 'app' -and $parts[1] -eq 'assets') {
        if ($name.EndsWith('.exe')) {
            throw "Refusing to package executable inside app/assets: $rel"
        }
    } else {
        throw "Refusing to package unexpected path outside allowlist: $rel"
    }
}

Compress-Archive -Path (Join-Path $stageDir "*") -DestinationPath $zipPath -CompressionLevel Optimal -Force

# Post-zip verification against the exact archive entries (strict allowlist + required files).
Add-Type -AssemblyName System.IO.Compression.FileSystem
$archive = [System.IO.Compression.ZipFile]::OpenRead($zipPath)
try {
    $hasExe = $false
    $hasLicense = $false
    $hasVcRuntime = $false
    $hasAssets = $false
    foreach ($entry in $archive.Entries) {
        if (-not $entry.Name) { continue }
        $norm = $entry.FullName.Replace('\', '/').ToLowerInvariant()
        $parts = $norm -split '/'
        $name = $parts[-1]
        if ($norm -match '(^|/)(storage\.json(\.bak)?|local_cosmetics_cache|private_soundboard|sessions?|tokens|auth|cache|banners|logs)(/|$)' -or
            $norm -match '\.(db|db-wal|db-shm|sqlite|sqlite3|log|bak)$' -or
            ($norm.EndsWith('.exe') -and $norm -ne 'gravecord.exe')) {
            throw "Archive audit failed for entry: $($entry.FullName)"
        }
        if ($parts.Count -eq 1) {
            if ($name -eq 'gravecord.exe') { $hasExe = $true }
            elseif ($name -eq 'license' -or $name -eq 'license.txt') { $hasLicense = $true }
            elseif ($name -match $dllAllowPattern) {
                if ($name -match '^vcruntime140.*\.dll$') { $hasVcRuntime = $true }
            } else {
                throw "Archive audit failed: unexpected root file '$($entry.FullName)'"
            }
        } elseif ($parts[0] -eq 'app' -and $parts[1] -eq 'assets') {
            $hasAssets = $true
        } else {
            throw "Archive audit failed: unexpected path '$($entry.FullName)'"
        }
    }
    if (-not $hasExe) { throw "Archive audit failed: missing root gravecord.exe" }
    if (-not $hasLicense) { throw "Archive audit failed: missing root LICENSE" }
    if (-not $hasVcRuntime) { throw "Archive audit failed: missing VC++ 14.x runtime DLL" }
    if (-not $hasAssets) { throw "Archive audit failed: missing app/assets/ entries" }
} finally {
    $archive.Dispose()
}

$zipHash = (Get-FileHash $zipPath -Algorithm SHA256).Hash.ToLowerInvariant()
$exeHash = (Get-FileHash (Join-Path $stageDir "gravecord.exe") -Algorithm SHA256).Hash.ToLowerInvariant()
if (-not $SkipSums) {
    @(
        "$zipHash  Gravecord-windows-x64-portable.zip"
        "$exeHash  gravecord.exe"
    ) | Set-Content -Path $sumsPath -Encoding ASCII
}

Write-Host ""
Write-Host "Release artifacts ready in ${distRoot}:" -ForegroundColor Green
Write-Host "  - Gravecord-windows-x64-portable.zip ($zipHash)"
if (-not $SkipSums) {
    Write-Host "  - SHA256SUMS.txt"
}
Write-Host ""
Write-Host "Publish to GitHub with:" -ForegroundColor Yellow
Write-Host "  gh release create $Version `"$zipPath`" `"$sumsPath`" --repo GenDream-debug/gravecord-main --title `"Gravecord $Version`" --generate-notes"
