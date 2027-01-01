param(
    [string]$HostExePath = (Join-Path $PSScriptRoot "rustdownload-native-host.exe"),
    [string]$ManifestDir = (Join-Path $env:LOCALAPPDATA "rustdownload\native-messaging"),
    [Alias("Unregister")]
    [switch]$Uninstall
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$FirefoxKey = "HKCU:\Software\Mozilla\NativeMessagingHosts\com.rustdownload.host"
$ChromeKey = "HKCU:\Software\Google\Chrome\NativeMessagingHosts\com.rustdownload.host"
$EdgeKey = "HKCU:\Software\Microsoft\Edge\NativeMessagingHosts\com.rustdownload.host"

function Write-Utf8NoBom {
    param([string]$Path, [string]$Content)
    $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
    [System.IO.File]::WriteAllText($Path, $Content, $utf8NoBom)
}

function Resolve-ExistingHostExe {
    param([string]$Path)
    if ([string]::IsNullOrWhiteSpace($Path)) {
        throw "HostExePath must not be empty."
    }
    if ([System.IO.Path]::IsPathRooted($Path)) {
        $resolved = [System.IO.Path]::GetFullPath($Path)
    } else {
        $sibling = Join-Path $PSScriptRoot $Path
        if (Test-Path -LiteralPath $sibling -PathType Leaf) {
            $resolved = [System.IO.Path]::GetFullPath($sibling)
        } else {
            $resolved = [System.IO.Path]::GetFullPath((Join-Path (Get-Location).Path $Path))
        }
    }
    if (-not (Test-Path -LiteralPath $resolved -PathType Leaf)) {
        throw "Native host executable not found: $resolved"
    }
    return $resolved
}

function Resolve-AbsoluteDir {
    param([string]$Path)
    if ([string]::IsNullOrWhiteSpace($Path)) {
        throw "ManifestDir must not be empty."
    }
    if ([System.IO.Path]::IsPathRooted($Path)) {
        return [System.IO.Path]::GetFullPath($Path)
    }
    return [System.IO.Path]::GetFullPath((Join-Path (Get-Location).Path $Path))
}

function Register-HostKey {
    param([string]$RegPath, [string]$ManifestPath)
    if (-not [System.IO.Path]::IsPathRooted($ManifestPath) -or -not (Test-Path -LiteralPath $ManifestPath -PathType Leaf)) {
        throw "Native messaging manifest must be an existing absolute path: $ManifestPath"
    }
    New-Item -Path $RegPath -Force | Out-Null
    Set-ItemProperty -Path $RegPath -Name "(Default)" -Value $ManifestPath
}

$ResolvedManifestDir = Resolve-AbsoluteDir -Path $ManifestDir

if ($Uninstall) {
    foreach ($key in @($FirefoxKey, $ChromeKey, $EdgeKey)) {
        if (Test-Path -LiteralPath $key) {
            Remove-Item -LiteralPath $key -Recurse -Force
        }
    }
    foreach ($name in @("com.rustdownload.host.firefox.json", "com.rustdownload.host.chrome.json", "com.rustdownload.host.edge.json")) {
        $file = Join-Path $ResolvedManifestDir $name
        if (Test-Path -LiteralPath $file -PathType Leaf) {
            Remove-Item -LiteralPath $file -Force
        }
    }
    exit 0
}

$ResolvedHostExe = Resolve-ExistingHostExe -Path $HostExePath
New-Item -ItemType Directory -Path $ResolvedManifestDir -Force | Out-Null

$FirefoxManifestPath = Join-Path $ResolvedManifestDir "com.rustdownload.host.firefox.json"
$FirefoxManifest = [ordered]@{
    name = "com.rustdownload.host"
    description = "rustdownload extension token bootstrap"
    path = $ResolvedHostExe
    type = "stdio"
    allowed_extensions = @("rustdownload@jrproq.dev")
} | ConvertTo-Json -Depth 3
Write-Utf8NoBom -Path $FirefoxManifestPath -Content "$FirefoxManifest`n"
Register-HostKey -RegPath $FirefoxKey -ManifestPath $FirefoxManifestPath
