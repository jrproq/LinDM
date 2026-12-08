param(
    [string]$HostExePath = (Join-Path $PSScriptRoot "lindm-native-host.exe"),
    [string]$ManifestDir = (Join-Path $env:LOCALAPPDATA "lindm\native-messaging"),
    [string]$ChromeExtensionId = "",
    [string]$EdgeExtensionId = "",
    [switch]$Unregister
)

$ErrorActionPreference = "Stop"

$FirefoxKey = "HKCU:\Software\Mozilla\NativeMessagingHosts\com.lindm.host"
$ChromeKey = "HKCU:\Software\Google\Chrome\NativeMessagingHosts\com.lindm.host"
$EdgeKey = "HKCU:\Software\Microsoft\Edge\NativeMessagingHosts\com.lindm.host"

function Write-Utf8NoBom {
    param([string]$Path, [string]$Content)
    $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
    [System.IO.File]::WriteAllText($Path, $Content, $utf8NoBom)
}

function Register-HostKey {
    param([string]$RegPath, [string]$ManifestPath)
    New-Item -Path $RegPath -Force | Out-Null
    Set-ItemProperty -Path $RegPath -Name "(Default)" -Value $ManifestPath
}

function Assert-ChromiumExtensionId {
    param([string]$Name, [string]$Value)
    if ($Value -notmatch '^[a-p]{32}$') {
        throw "$Name must be a 32-character lowercase extension ID (a-p)."
    }
}

if ($Unregister) {
    foreach ($key in @($FirefoxKey, $ChromeKey, $EdgeKey)) {
        if (Test-Path $key) {
            Remove-Item -Path $key -Recurse -Force
        }
    }
    foreach ($name in @("com.lindm.host.firefox.json", "com.lindm.host.chrome.json", "com.lindm.host.edge.json")) {
        $file = Join-Path $ManifestDir $name
        if (Test-Path $file) {
            Remove-Item -Path $file -Force
        }
    }
    exit 0
}

$ResolvedHostExe = [System.IO.Path]::GetFullPath($HostExePath)
New-Item -ItemType Directory -Path $ManifestDir -Force | Out-Null

$FirefoxManifestPath = Join-Path $ManifestDir "com.lindm.host.firefox.json"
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
    $ChromeManifestPath = Join-Path $ManifestDir "com.lindm.host.chrome.json"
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
    $EdgeManifestPath = Join-Path $ManifestDir "com.lindm.host.edge.json"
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
