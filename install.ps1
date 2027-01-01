# Wrap everything in a scriptblock so strict mode, preferences, and errors stay scoped and never close the shell under `irm ... | iex`.
& {
    Set-StrictMode -Version Latest
    $ErrorActionPreference = 'Stop'
    $ProgressPreference = 'SilentlyContinue'

    $step = 'Checking environment'
    $target = ''
    $tempDir = $null

    try {
        if ($PSVersionTable.PSVersion.Major -lt 6) {
            try {
                [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
            }
            catch { }
        }

        if (-not [Environment]::Is64BitOperatingSystem) {
            throw 'rustdownload only supports 64-bit Windows.'
        }

        $repo = 'jrproq/rustdownload'
        $latestUrl = "https://github.com/$repo/releases/latest"
        $tagPrefix = "https://github.com/$repo/releases/tag/"
        $downloadPrefix = "https://github.com/$repo/releases/download/"

        $webParams = @{
            Headers = @{ 'User-Agent' = 'rustdownload-Installer' }
        }
        if ((Get-Command Invoke-WebRequest).Parameters.ContainsKey('UseBasicParsing')) {
            $webParams['UseBasicParsing'] = $true
        }

        $step = 'Resolving latest release'
        $target = $latestUrl
        Write-Host 'Checking for the latest version of rustdownload...'

        $finalUri = $null
        $resolveNote = $null
        foreach ($method in @('Head', 'Get')) {
            try {
                $response = Invoke-WebRequest -Uri $latestUrl -Method $method @webParams
                $baseResponse = if ($response -and $response.PSObject.Properties['BaseResponse']) { $response.BaseResponse } else { $null }
                $candidate = if ($baseResponse -and $baseResponse.PSObject.Properties['ResponseUri'] -and $baseResponse.ResponseUri) {
                    $baseResponse.ResponseUri
                }
                elseif ($baseResponse -and $baseResponse.PSObject.Properties['RequestMessage'] -and $baseResponse.RequestMessage -and $baseResponse.RequestMessage.PSObject.Properties['RequestUri']) {
                    $baseResponse.RequestMessage.RequestUri
                }
                else {
                    $null
                }

                if ($candidate -and $candidate.AbsoluteUri.StartsWith($tagPrefix, [System.StringComparison]::OrdinalIgnoreCase)) {
                    $finalUri = $candidate
                    break
                }

                $resolveNote = "unexpected redirect target '$(if ($candidate) { $candidate.AbsoluteUri } else { '<none>' })'"
            }
            catch {
                if ($method -eq 'Get') { throw }
                $resolveNote = $_.Exception.Message
            }
        }

        if (-not $finalUri) {
            throw "Could not determine the latest rustdownload release URL ($resolveNote)."
        }

        $tagPath = $finalUri.GetLeftPart([System.UriPartial]::Path).TrimEnd('/')
        $tag = $tagPath -replace '.*/', ''
        if ([string]::IsNullOrWhiteSpace($tag) -or $tag -eq 'latest' -or $tag -match '[/\\]|\.\.') {
            throw "Could not determine a valid rustdownload release tag from '$($finalUri.AbsoluteUri)'."
        }

        $step = 'Creating temporary directory'
        $tempRoot = if ($env:TEMP) { $env:TEMP } else { [IO.Path]::GetTempPath() }
        $tempDir = Join-Path $tempRoot ('rustdownload-install-' + [Guid]::NewGuid().ToString('N'))
        $target = $tempDir
        New-Item -ItemType Directory -Path $tempDir -Force | Out-Null

        $step = 'Downloading SHA256SUMS.txt'
        $sumsUrl = "${downloadPrefix}${tag}/SHA256SUMS.txt"
        $sumsPath = Join-Path $tempDir 'SHA256SUMS.txt'
        $target = $sumsUrl
        Invoke-WebRequest -Uri $sumsUrl -OutFile $sumsPath @webParams

        $step = 'Parsing SHA256SUMS.txt'
        $target = $sumsPath
        $sumsText = Get-Content -LiteralPath $sumsPath -Raw
        if ([string]::IsNullOrWhiteSpace($sumsText)) {
            throw "SHA256SUMS.txt for $tag is empty."
        }

        $exeName = $null
        $expectedHash = $null
        foreach ($rawLine in ($sumsText -split '\r?\n')) {
            $line = $rawLine.Trim()
            if ([string]::IsNullOrEmpty($line)) { continue }
            if ($line -match '^([0-9a-fA-F]{64})\s+\*?(.+)$') {
                $candidateHash = $Matches[1].ToLowerInvariant()
                $candidateFile = $Matches[2].Trim()
                if ($candidateFile -match '^rustdownload-setup-[A-Za-z0-9._+-]+-x64\.exe$') {
                    $expectedHash = $candidateHash
                    $exeName = $candidateFile
                    break
                }
            }
        }
        if (-not $exeName -or -not $expectedHash) {
            throw "Could not find a rustdownload-setup-*-x64.exe entry in SHA256SUMS.txt for $tag."
        }

        $step = 'Downloading installer'
        $exeUrl = "${downloadPrefix}${tag}/$exeName"
        $exePath = Join-Path $tempDir $exeName
        $target = $exeUrl
        Write-Host "Downloading rustdownload installer ($exeName)..."
        Invoke-WebRequest -Uri $exeUrl -OutFile $exePath @webParams

        $step = 'Verifying SHA-256'
        $target = $exePath
        Write-Host 'Verifying SHA-256 checksum...'
        $actualHash = (Get-FileHash -LiteralPath $exePath -Algorithm SHA256).Hash.ToLowerInvariant()
        if ($actualHash -ine $expectedHash) {
            throw "SHA-256 mismatch for $exeName. Expected: $expectedHash, Actual: $actualHash."
        }

        $step = 'Running installer'
        $target = $exePath
        Write-Host 'Launching the rustdownload installer...'
        $proc = Start-Process -FilePath $exePath -Wait -PassThru
        if ($null -eq $proc) {
            throw 'The rustdownload installer process could not be started.'
        }
        if ($null -ne $proc.ExitCode -and $proc.ExitCode -ne 0) {
            throw "The rustdownload installer did not complete successfully (code $($proc.ExitCode))."
        }

        Write-Host ''
        Write-Host 'rustdownload is installed.'
        Write-Host 'Firefox: the extension connects to rustdownload automatically.'
        Write-Host "Chromium-based browsers: open the extension popup, click 'Connect', then click Approve in rustdownload."
    }
    catch {
        $ex = $_.Exception
        $httpStatus = $null
        $win32Code = $null

        $cursor = $ex
        while ($cursor) {
            if (-not $httpStatus -and $cursor.PSObject.Properties['Response'] -and $cursor.Response -and $cursor.Response.PSObject.Properties['StatusCode']) {
                $statusObj = $cursor.Response.StatusCode
                $httpStatus = "$([int]$statusObj) ($statusObj)"
            }
            if (-not $win32Code -and $cursor.PSObject.Properties['NativeErrorCode']) {
                $win32Code = $cursor.NativeErrorCode
            }
            $cursor = if ($cursor.PSObject.Properties['InnerException']) { $cursor.InnerException } else { $null }
        }

        $detail = if ($step -eq 'Running installer' -and $win32Code -eq 1223) {
            'Installation was canceled at the administrator (UAC) prompt.'
        }
        elseif ($ex -and $ex.Message) {
            $ex.Message
        }
        else {
            "$($_)"
        }

        $lines = @(
            "rustdownload installation failed at step '$step'."
        )
        if ($target) {
            $lines += "  Target: $target"
        }
        if ($httpStatus) {
            $lines += "  HTTP status: $httpStatus"
        }
        $lines += "  Error: $detail"

        Write-Error -Message ($lines -join [Environment]::NewLine) -ErrorAction Continue
        return
    }
    finally {
        if ($tempDir -and (Test-Path -LiteralPath $tempDir)) {
            Remove-Item -LiteralPath $tempDir -Recurse -Force -ErrorAction SilentlyContinue
        }
    }
}
