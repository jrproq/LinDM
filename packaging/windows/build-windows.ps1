Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$RepoRoot = [System.IO.Path]::GetFullPath((Join-Path $PSScriptRoot "..\.."))
$CargoTomlPath = Join-Path $RepoRoot "Cargo.toml"

function Get-WorkspaceVersion {
    param([string]$Path)
    $inWorkspacePackage = $false
    foreach ($line in (Get-Content -LiteralPath $Path)) {
        $trimmed = $line.Trim()
        if ($trimmed -match '^\[(.+)\]$') {
            $inWorkspacePackage = ($Matches[1] -eq 'workspace.package')
            continue
        }
        if ($inWorkspacePackage -and $trimmed -match '^version\s*=\s*"([^"]+)"') {
            return $Matches[1]
        }
    }
    throw "Failed to read [workspace.package].version from $Path"
}

function Find-Iscc {
    $cmd = Get-Command "ISCC.exe" -ErrorAction SilentlyContinue
    if ($cmd) {
        return $cmd.Source
    }
    $candidates = @()
    if (${env:ProgramFiles(x86)}) {
        $candidates += Join-Path ${env:ProgramFiles(x86)} "Inno Setup 6\ISCC.exe"
    }
    if ($env:ProgramFiles) {
        $candidates += Join-Path $env:ProgramFiles "Inno Setup 6\ISCC.exe"
    }
    if ($env:LOCALAPPDATA) {
        $candidates += Join-Path $env:LOCALAPPDATA "Programs\Inno Setup 6\ISCC.exe"
    }
    foreach ($candidate in $candidates) {
        if (Test-Path -LiteralPath $candidate -PathType Leaf) {
            return $candidate
        }
    }
    throw "ISCC.exe not found in PATH or standard Inno Setup 6 install directories."
}

$Version = Get-WorkspaceVersion -Path $CargoTomlPath
$FirefoxManifest = Join-Path $PSScriptRoot "com.lindm.host.firefox.json"
$RegisterScript = Join-Path $PSScriptRoot "register-native-host.ps1"
$IssScript = Join-Path $PSScriptRoot "lindm.iss"
$LicenseFile = Join-Path $RepoRoot "LICENSE"

$ManifestObj = Get-Content -LiteralPath $FirefoxManifest -Raw | ConvertFrom-Json
if ($ManifestObj.path -ne "lindm-native-host.exe" -or
    $ManifestObj.type -ne "stdio" -or
    @($ManifestObj.allowed_extensions) -notcontains "lindm@local.dev") {
    throw "Invalid Firefox native messaging manifest: $FirefoxManifest"
}

Push-Location $RepoRoot
try {
    # Build each package separately so Cargo feature unification does not pull
    # lindm-daemon's reqwest/rustls-tls and lindm-core/engine into lindm-ui-win/lindm-tray.
    & cargo build --release --locked -p lindm-daemon --bin lindm-daemon --bin lindm-native-host
    if ($LASTEXITCODE -ne 0) {
        throw "cargo build (lindm-daemon) failed with exit code $LASTEXITCODE"
    }
    & cargo build --release --locked -p lindm-ui-win --bin lindm-ui-win --bin lindm-tray
    if ($LASTEXITCODE -ne 0) {
        throw "cargo build (lindm-ui-win) failed with exit code $LASTEXITCODE"
    }
} finally {
    Pop-Location
}

$ReleaseDir = Join-Path $RepoRoot "target\release"
$DaemonExe = Join-Path $ReleaseDir "lindm-daemon.exe"
$NativeHostExe = Join-Path $ReleaseDir "lindm-native-host.exe"
$UiExe = Join-Path $ReleaseDir "lindm-ui-win.exe"
$TrayExe = Join-Path $ReleaseDir "lindm-tray.exe"
foreach ($required in @($DaemonExe, $NativeHostExe, $UiExe, $TrayExe, $FirefoxManifest, $RegisterScript, $IssScript, $LicenseFile)) {
    if (-not (Test-Path -LiteralPath $required -PathType Leaf)) {
        throw "Missing required build input: $required"
    }
}

$DistDir = Join-Path $RepoRoot "dist\windows"
New-Item -ItemType Directory -Path $DistDir -Force | Out-Null

$ZipPath = Join-Path $DistDir "LinDM-portable-$Version-x64.zip"
if (Test-Path -LiteralPath $ZipPath) {
    Remove-Item -LiteralPath $ZipPath -Force
}
Compress-Archive `
    -LiteralPath @($DaemonExe, $NativeHostExe, $UiExe, $TrayExe, $FirefoxManifest, $RegisterScript, $LicenseFile) `
    -DestinationPath $ZipPath `
    -CompressionLevel Optimal

$Iscc = Find-Iscc
& $Iscc "/DAppVersion=$Version" $IssScript
if ($LASTEXITCODE -ne 0) {
    throw "ISCC.exe failed with exit code $LASTEXITCODE"
}

$InstallerPath = Join-Path $DistDir "LinDM-Setup-$Version-x64.exe"
if (-not (Test-Path -LiteralPath $InstallerPath -PathType Leaf)) {
    throw "Expected installer was not produced: $InstallerPath"
}

$SumLines = foreach ($artifact in @($InstallerPath, $ZipPath)) {
    $hash = (Get-FileHash -LiteralPath $artifact -Algorithm SHA256).Hash.ToLowerInvariant()
    "$hash  $([System.IO.Path]::GetFileName($artifact))"
}
$SumsPath = Join-Path $DistDir "SHA256SUMS.txt"
$utf8NoBom = New-Object System.Text.UTF8Encoding($false)
[System.IO.File]::WriteAllText($SumsPath, ($SumLines -join "`n") + "`n", $utf8NoBom)

Write-Host "Built Windows artifacts in $DistDir"
Write-Host "  - $(Split-Path -Leaf $InstallerPath)"
Write-Host "  - $(Split-Path -Leaf $ZipPath)"
Write-Host "  - $(Split-Path -Leaf $SumsPath)"
