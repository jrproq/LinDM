Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

# Wrap in a scriptblock so errors throw instead of calling `exit` (which would close an interactive shell under `irm ... | iex`).
& {
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

    if (-not [Environment]::Is64BitOperatingSystem) {
        throw "LinDM only supports 64-bit Windows."
    }

    $repo = "jrproq/LinDM"
    $apiUrl = "https://api.github.com/repos/$repo/releases/latest"
    $downloadPrefix = "https://github.com/$repo/releases/download/"

    $headers = @{
        "Accept"     = "application/vnd.github+json"
        "User-Agent" = "LinDM-Installer"
    }
    if ($env:GITHUB_TOKEN) {
        $headers["Authorization"] = "Bearer $($env:GITHUB_TOKEN)"
    }

    Write-Host "Checking for the latest version of LinDM..."
    $release = Invoke-RestMethod -Uri $apiUrl -Headers $headers -UseBasicParsing

    if (-not $release -or -not $release.PSObject.Properties["assets"] -or -not $release.assets) {
        throw "Could not find any download files in the latest LinDM release."
    }

    $exeAsset = $release.assets | Where-Object { $_.name -match '^LinDM-Setup-[A-Za-z0-9._+-]+-x64\.exe$' } | Select-Object -First 1
    $sumsAsset = $release.assets | Where-Object { $_.name -eq 'SHA256SUMS.txt' } | Select-Object -First 1

    if (-not $exeAsset) {
        throw "Could not find the Windows installer in the latest LinDM release."
    }
    if (-not $sumsAsset) {
        throw "Could not verify the installer because the checksum file is missing from the release."
    }

    $exeUrl = [string]$exeAsset.browser_download_url
    $sumsUrl = [string]$sumsAsset.browser_download_url
    if (-not $exeUrl.StartsWith($downloadPrefix, [System.StringComparison]::Ordinal) -or
        -not $sumsUrl.StartsWith($downloadPrefix, [System.StringComparison]::Ordinal)) {
        throw "Blocked the download because the release link does not point to GitHub Releases."
    }

    $tempDir = Join-Path ([IO.Path]::GetTempPath()) ("lindm-install-" + [Guid]::NewGuid().ToString("N"))
    New-Item -ItemType Directory -Path $tempDir -Force | Out-Null

    try {
        $exeName = [string]$exeAsset.name
        $exePath = Join-Path $tempDir $exeName
        $sumsPath = Join-Path $tempDir "SHA256SUMS.txt"

        Write-Host "Downloading LinDM installer ($exeName)..."
        Invoke-WebRequest -Uri $exeUrl -OutFile $exePath -Headers @{ "User-Agent" = "LinDM-Installer" } -UseBasicParsing
        Invoke-WebRequest -Uri $sumsUrl -OutFile $sumsPath -Headers @{ "User-Agent" = "LinDM-Installer" } -UseBasicParsing

        Write-Host "Verifying the download..."
        $expectedHash = $null
        foreach ($line in (Get-Content -LiteralPath $sumsPath)) {
            if ($line -match '^\s*([0-9a-fA-F]{64})\s+\*?(.+?)\s*$') {
                if ($Matches[2] -eq $exeName) {
                    $expectedHash = $Matches[1].ToLowerInvariant()
                    break
                }
            }
        }
        if (-not $expectedHash) {
            throw "Could not verify $exeName because it is missing from the release checksums."
        }

        $actualHash = (Get-FileHash -LiteralPath $exePath -Algorithm SHA256).Hash.ToLowerInvariant()
        if ($actualHash -ne $expectedHash) {
            throw "Download verification failed for $exeName. Please try again or download it from GitHub Releases."
        }

        Write-Host "Opening the LinDM installer..."
        $proc = Start-Process -FilePath $exePath -Wait -PassThru
        if ($proc.ExitCode -ne 0) {
            throw "The LinDM installer did not finish (exit code $($proc.ExitCode))."
        }

        Write-Host ""
        Write-Host "LinDM is installed."
        Write-Host "Firefox: the extension connects to LinDM automatically."
        Write-Host "Chromium-based browsers: open the extension popup, click 'Connect to LinDM', then click Approve in LinDM."
    }
    finally {
        Remove-Item -LiteralPath $tempDir -Recurse -Force -ErrorAction SilentlyContinue
    }
}
