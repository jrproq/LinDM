param(
    [string]$DistDir = "dist\windows"
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$installer = @(Get-ChildItem -Path (Join-Path $DistDir "LinDM-Setup-*-x64.exe"))
if ($installer.Count -ne 1) {
    throw "Expected exactly one installer in $DistDir, found $($installer.Count)"
}

$smokeDir = Join-Path $env:TEMP "lindm-smoke"
$smokeConfigDir = Join-Path $env:TEMP "lindm-smoke-config"
$firefoxKey = "HKCU:\Software\Mozilla\NativeMessagingHosts\com.lindm.host"
$runKey = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Run"
$daemonProc = $null

function Stop-SmokeProcesses {
    param([int[]]$Pids = @())
    foreach ($pidVal in $Pids) {
        if ($pidVal -gt 0) {
            Stop-Process -Id $pidVal -Force -ErrorAction SilentlyContinue
        }
    }
    foreach ($procName in @("lindm-daemon", "lindm-tray", "lindm-ui-win")) {
        Get-Process -Name $procName -ErrorAction SilentlyContinue | ForEach-Object {
            if (-not $_.Path -or $_.Path.StartsWith($smokeDir, [System.StringComparison]::OrdinalIgnoreCase)) {
                Stop-Process -Id $_.Id -Force -ErrorAction SilentlyContinue
            }
        }
    }
}

try {
    if (Test-Path -LiteralPath $smokeDir) {
        Remove-Item -LiteralPath $smokeDir -Recurse -Force
    }
    if (Test-Path -LiteralPath $smokeConfigDir) {
        Remove-Item -LiteralPath $smokeConfigDir -Recurse -Force
    }

    $installProc = Start-Process -FilePath $installer[0].FullName `
        -ArgumentList "/VERYSILENT /SUPPRESSMSGBOXES /NORESTART /DIR=`"$smokeDir`"" `
        -Wait -PassThru
    if ($installProc.ExitCode -ne 0) {
        throw "Silent install failed with exit code $($installProc.ExitCode)"
    }

    foreach ($name in @("lindm-daemon.exe", "lindm-native-host.exe", "lindm-ui-win.exe", "lindm-tray.exe", "com.lindm.host.firefox.json", "register-native-host.ps1")) {
        $path = Join-Path $smokeDir $name
        if (-not (Test-Path -LiteralPath $path -PathType Leaf)) {
            throw "Missing installed file: $path"
        }
    }

    $startMenuShortcut = Join-Path ([Environment]::GetFolderPath("Programs")) "LinDM.lnk"
    if (-not (Test-Path -LiteralPath $startMenuShortcut -PathType Leaf)) {
        throw "Missing Start Menu shortcut: $startMenuShortcut"
    }

    foreach ($procName in @("lindm-daemon", "lindm-tray", "lindm-ui-win")) {
        if (Get-Process -Name $procName -ErrorAction SilentlyContinue) {
            throw "$procName.exe should not auto-launch during silent install"
        }
    }

    $expectedManifest = Join-Path $smokeDir "com.lindm.host.firefox.json"
    $actualManifest = (Get-ItemProperty -Path $firefoxKey -Name "(Default)")."(Default)"
    if ($actualManifest -ne $expectedManifest) {
        throw "Firefox manifest registry mismatch: expected '$expectedManifest', got '$actualManifest'"
    }

    $expectedRun = "`"$(Join-Path $smokeDir 'lindm-tray.exe')`""
    $actualRun = (Get-ItemProperty -Path $runKey -Name "LinDM").LinDM
    if ($actualRun -ne $expectedRun) {
        throw "Run\LinDM mismatch: expected '$expectedRun', got '$actualRun'"
    }

    New-Item -ItemType Directory -Path $smokeConfigDir -Force | Out-Null

    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = Join-Path $smokeDir "lindm-native-host.exe"
    $psi.Arguments = "--config-dir `"$smokeConfigDir`""
    $psi.UseShellExecute = $false
    $psi.RedirectStandardInput = $true
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $psi.CreateNoWindow = $true

    $hostProc = [System.Diagnostics.Process]::Start($psi)
    $reqBytes = [System.Text.Encoding]::UTF8.GetBytes('{"type":"get_token"}')
    $lenBytes = [System.BitConverter]::GetBytes([uint32]$reqBytes.Length)
    $hostProc.StandardInput.BaseStream.Write($lenBytes, 0, 4)
    $hostProc.StandardInput.BaseStream.Write($reqBytes, 0, $reqBytes.Length)
    $hostProc.StandardInput.BaseStream.Flush()
    $hostProc.StandardInput.Close()

    $ms = New-Object System.IO.MemoryStream
    $hostProc.StandardOutput.BaseStream.CopyTo($ms)
    $stderr = $hostProc.StandardError.ReadToEnd()
    $hostProc.WaitForExit()

    if ($hostProc.ExitCode -ne 0) {
        throw "lindm-native-host.exe exited with $($hostProc.ExitCode): $stderr"
    }
    $outBytes = $ms.ToArray()
    if ($outBytes.Length -lt 4) {
        throw "Native host output shorter than 4 bytes ($($outBytes.Length))"
    }
    $respLen = [System.BitConverter]::ToUInt32($outBytes, 0)
    if ($outBytes.Length -ne (4 + $respLen)) {
        throw "Native host frame length mismatch: header=$respLen total=$($outBytes.Length)"
    }
    $respJson = [System.Text.Encoding]::UTF8.GetString($outBytes, 4, [int]$respLen)
    $resp = $respJson | ConvertFrom-Json
    if ($resp.ok -ne $true -or [string]::IsNullOrWhiteSpace($resp.token)) {
        throw "Unexpected native host response: $respJson"
    }

    $tcpProbe = [System.Net.Sockets.TcpListener]::new([System.Net.IPAddress]::Loopback, 0)
    $tcpProbe.Start()
    $smokePort = $tcpProbe.LocalEndpoint.Port
    $tcpProbe.Stop()

    $daemonExe = Join-Path $smokeDir "lindm-daemon.exe"
    $daemonProc = Start-Process -FilePath $daemonExe `
        -ArgumentList "--port $smokePort --config-dir `"$smokeConfigDir`"" `
        -WindowStyle Hidden -PassThru

    $healthReady = $false
    $healthUrl = "http://127.0.0.1:$smokePort/health"
    for ($i = 0; $i -lt 40; $i++) {
        if ($daemonProc.HasExited) {
            throw "lindm-daemon.exe exited prematurely with code $($daemonProc.ExitCode)"
        }
        try {
            $health = Invoke-RestMethod -Uri $healthUrl -TimeoutSec 2
            if ($health.status -eq "ok") {
                $healthReady = $true
                break
            }
        } catch {
            Start-Sleep -Milliseconds 250
        }
    }
    if (-not $healthReady) {
        throw "lindm-daemon.exe did not become ready on $healthUrl"
    }

    foreach ($checkBin in @("lindm-ui-win.exe", "lindm-tray.exe")) {
        $checkProc = Start-Process -FilePath (Join-Path $smokeDir $checkBin) `
            -ArgumentList "--port $smokePort --config-dir `"$smokeConfigDir`" --check" `
            -WindowStyle Hidden -Wait -PassThru
        if ($checkProc.ExitCode -ne 0) {
            throw "$checkBin --check failed with exit code $($checkProc.ExitCode)"
        }
    }

    $tokenPath = Join-Path $smokeConfigDir "auth.token"
    if (-not (Test-Path -LiteralPath $tokenPath -PathType Leaf)) {
        throw "Missing daemon auth token at $tokenPath"
    }
    $authToken = (Get-Content -LiteralPath $tokenPath -Raw).Trim()
    $null = Invoke-RestMethod -Method Post -Uri "http://127.0.0.1:$smokePort/api/v1/shutdown" `
        -Headers @{ Authorization = "Bearer $authToken" } -TimeoutSec 5
    $null = $daemonProc.WaitForExit(5000)
    if (-not $daemonProc.HasExited) {
        throw "lindm-daemon.exe did not exit cleanly after /api/v1/shutdown"
    }

    $uninstaller = Join-Path $smokeDir "unins000.exe"
    $uninstallProc = Start-Process -FilePath $uninstaller `
        -ArgumentList "/VERYSILENT /SUPPRESSMSGBOXES /NORESTART" `
        -Wait -PassThru
    if ($uninstallProc.ExitCode -ne 0) {
        throw "Silent uninstall failed with exit code $($uninstallProc.ExitCode)"
    }

    for ($i = 0; $i -lt 10; $i++) {
        $firefoxExists = Test-Path -Path $firefoxKey
        $runProps = Get-ItemProperty -Path $runKey -ErrorAction SilentlyContinue
        $runExists = ($null -ne $runProps -and $runProps.PSObject.Properties.Name -contains "LinDM")
        if (-not $firefoxExists -and -not $runExists) {
            break
        }
        Start-Sleep -Milliseconds 500
    }
    if (Test-Path -Path $firefoxKey) {
        throw "Firefox native messaging registry key was not removed on uninstall"
    }
    $runProps = Get-ItemProperty -Path $runKey -ErrorAction SilentlyContinue
    if ($null -ne $runProps -and $runProps.PSObject.Properties.Name -contains "LinDM") {
        throw "Run\LinDM registry value was not removed on uninstall"
    }
} finally {
    $pids = @()
    if ($null -ne $daemonProc -and -not $daemonProc.HasExited) {
        $pids += $daemonProc.Id
    }
    Stop-SmokeProcesses -Pids $pids
    if (Test-Path -LiteralPath $smokeConfigDir) {
        Remove-Item -LiteralPath $smokeConfigDir -Recurse -Force -ErrorAction SilentlyContinue
    }
    if (Test-Path -LiteralPath $smokeDir) {
        Remove-Item -LiteralPath $smokeDir -Recurse -Force -ErrorAction SilentlyContinue
    }
}
