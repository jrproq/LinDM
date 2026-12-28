Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

# Wrap in a scriptblock so errors throw instead of calling `exit` (which would close an interactive shell under `irm ... | iex`).
& {
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

    if (-not [Environment]::Is64BitOperatingSystem) {
        throw "LinDM only supports 64-bit Windows."
    }

    $repo = "jrproq/LinDM"
    $latestUrl = "https://github.com/$repo/releases/latest"
    $tagPrefix = "https://github.com/$repo/releases/tag/"
    $downloadPrefix = "https://github.com/$repo/releases/download/"

    Write-Host "Checking for the latest version of LinDM..."
    $response = Invoke-WebRequest -Uri $latestUrl -Method Head -Headers @{ "User-Agent" = "LinDM-Installer" } -UseBasicParsing
    $baseResponse = $response.BaseResponse
    $finalUri = if ($baseResponse.PSObject.Properties["ResponseUri"]) {
        $baseResponse.ResponseUri
    }
    elseif ($baseResponse.PSObject.Properties["RequestMessage"] -and $baseResponse.RequestMessage) {
        $baseResponse.RequestMessage.RequestUri
    }
    else {
        $null
    }

    if (-not $finalUri -or -not $finalUri.AbsoluteUri.StartsWith($tagPrefix, [System.StringComparison]::Ordinal)) {
        throw "Could not determine the latest LinDM release URL."
    }

    $Tag = $finalUri.AbsoluteUri.TrimEnd('/') -replace '.*/', ''
    if ([string]::IsNullOrWhiteSpace($Tag) -or $Tag -eq "latest") {
        throw "Could not determine the latest LinDM release tag from $($finalUri.AbsoluteUri)."
    }

    $sumsUrl = "${downloadPrefix}${Tag}/SHA256SUMS.txt"

    $tempDir = Join-Path ([IO.Path]::GetTempPath()) ("lindm-install-" + [Guid]::NewGuid().ToString("N"))
    New-Item -ItemType Directory -Path $tempDir -Force | Out-Null

    try {
        $sumsPath = Join-Path $tempDir "SHA256SUMS.txt"
        Invoke-WebRequest -Uri $sumsUrl -OutFile $sumsPath -Headers @{ "User-Agent" = "LinDM-Installer" } -UseBasicParsing

        $exeName = $null
        $expectedHash = $null
        foreach ($line in (Get-Content -LiteralPath $sumsPath)) {
            if ($line -match '^\s*([0-9a-fA-F]{64})\s+\*?(.+?)\s*$') {
                if ($Matches[2] -match '^LinDM-Setup-[A-Za-z0-9._+-]+-x64\.exe$') {
                    $expectedHash = $Matches[1].ToLowerInvariant()
                    $exeName = $Matches[2]
                    break
                }
            }
        }
        if (-not $exeName -or -not $expectedHash) {
            throw "Could not find Windows installer entry in SHA256SUMS.txt for $Tag."
        }

        $exeUrl = "${downloadPrefix}${Tag}/$exeName"
        $exePath = Join-Path $tempDir $exeName

        Write-Host "Downloading LinDM installer ($exeName)..."
        Invoke-WebRequest -Uri $exeUrl -OutFile $exePath -Headers @{ "User-Agent" = "LinDM-Installer" } -UseBasicParsing

        Write-Host "Verifying the download..."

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
