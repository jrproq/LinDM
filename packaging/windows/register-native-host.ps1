param(
    [string]$HostExePath = (Join-Path $PSScriptRoot "lindm-native-host.exe"),
    [string]$ManifestDir = (Join-Path $env:LOCALAPPDATA "lindm\native-messaging"),
    [string]$ChromeExtensionId = "",
    [string]$EdgeExtensionId = "",
    [Alias("Unregister")]
    [switch]$Uninstall
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$FirefoxKey = "HKCU:\Software\Mozilla\NativeMessagingHosts\com.lindm.host"
$ChromeKey = "HKCU:\Software\Google\Chrome\NativeMessagingHosts\com.lindm.host"
$EdgeKey = "HKCU:\Software\Microsoft\Edge\NativeMessagingHosts\com.lindm.host"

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

function Assert-ChromiumExtensionId {
    param([string]$Name, [string]$Value)
    if ($Value -cnotmatch '\A[a-p]{32}\z') {
        throw "$Name must be a 32-character lowercase extension ID (a-p)."
    }
}

$ResolvedManifestDir = Resolve-AbsoluteDir -Path $ManifestDir

if ($Uninstall) {
    foreach ($key in @($FirefoxKey, $ChromeKey, $EdgeKey)) {
        if (Test-Path -LiteralPath $key) {
            Remove-Item -LiteralPath $key -Recurse -Force
        }
    }
    foreach ($name in @("com.lindm.host.firefox.json", "com.lindm.host.chrome.json", "com.lindm.host.edge.json")) {
        $file = Join-Path $ResolvedManifestDir $name
        if (Test-Path -LiteralPath $file -PathType Leaf) {
            Remove-Item -LiteralPath $file -Force
        }
    }
    exit 0
}

$ResolvedHostExe = Resolve-ExistingHostExe -Path $HostExePath
New-Item -ItemType Directory -Path $ResolvedManifestDir -Force | Out-Null

$FirefoxManifestPath = Join-Path $ResolvedManifestDir "com.lindm.host.firefox.json"
$FirefoxManifest = [ordered]@{
    name = "com.lindm.host"
    description = "LinDM extension token bootstrap"
    path = $ResolvedHostExe
    type = "stdio"
    allowed_extensions = @("lindm@local.dev")
} | ConvertTo-Json -Depth 3
Write-Utf8NoBom -Path $FirefoxManifestPath -Content "$FirefoxManifest`n"
Register-HostKey -RegPath $FirefoxKey -ManifestPath $FirefoxManifestPath

if (-not [string]::IsNullOrWhiteSpace($ChromeExtensionId)) {
    Assert-ChromiumExtensionId -Name "ChromeExtensionId" -Value $ChromeExtensionId
    $ChromeManifestPath = Join-Path $ResolvedManifestDir "com.lindm.host.chrome.json"
    $ChromeManifest = [ordered]@{
        name = "com.lindm.host"
        description = "LinDM extension token bootstrap"
        path = $ResolvedHostExe
        type = "stdio"
        allowed_origins = @("chrome-extension://$ChromeExtensionId/")
    } | ConvertTo-Json -Depth 3
    Write-Utf8NoBom -Path $ChromeManifestPath -Content "$ChromeManifest`n"
    Register-HostKey -RegPath $ChromeKey -ManifestPath $ChromeManifestPath
}

if (-not [string]::IsNullOrWhiteSpace($EdgeExtensionId)) {
    Assert-ChromiumExtensionId -Name "EdgeExtensionId" -Value $EdgeExtensionId
    $EdgeManifestPath = Join-Path $ResolvedManifestDir "com.lindm.host.edge.json"
    $EdgeManifest = [ordered]@{
        name = "com.lindm.host"
        description = "LinDM extension token bootstrap"
        path = $ResolvedHostExe
        type = "stdio"
        allowed_origins = @("chrome-extension://$EdgeExtensionId/")
    } | ConvertTo-Json -Depth 3
    Write-Utf8NoBom -Path $EdgeManifestPath -Content "$EdgeManifest`n"
    Register-HostKey -RegPath $EdgeKey -ManifestPath $EdgeManifestPath
}
