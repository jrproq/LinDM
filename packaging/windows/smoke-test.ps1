param(
    [string]$DistDir = "dist\windows"
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

Add-Type @"
using System;
using System.Runtime.InteropServices;

public static class Win32WindowCheck {
    [DllImport("user32.dll")]
    public static extern bool IsWindowVisible(IntPtr hWnd);
}
"@

$installer = @(Get-ChildItem -Path (Join-Path $DistDir "rustdownload-setup-*-x64.exe"))
if ($installer.Count -ne 1) {
    throw "Expected exactly one installer in $DistDir, found $($installer.Count)"
}

$smokeDir = Join-Path $env:TEMP "rustdownload-smoke"
$smokeConfigDir = Join-Path $env:TEMP "rustdownload-smoke-config"
$firefoxKey = "HKCU:\Software\Mozilla\NativeMessagingHosts\com.rustdownload.host"
$runKey = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Run"
$daemonProc = $null
$uiProc = $null

function Stop-SmokeProcesses {
    param([int[]]$Pids = @())
    foreach ($pidVal in $Pids) {
        if ($pidVal -gt 0) {
            Stop-Process -Id $pidVal -Force -ErrorAction SilentlyContinue
        }
    }
    foreach ($procName in @("rustdownload-daemon", "rustdownload")) {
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

    foreach ($name in @("rustdownload-daemon.exe", "rustdownload-native-host.exe", "rustdownload.exe", "com.rustdownload.host.firefox.json", "register-native-host.ps1")) {
        $path = Join-Path $smokeDir $name
        if (-not (Test-Path -LiteralPath $path -PathType Leaf)) {
            throw "Missing installed file: $path"
        }
    }

    $startMenuShortcut = Join-Path ([Environment]::GetFolderPath("Programs")) "rustdownload.lnk"
    if (-not (Test-Path -LiteralPath $startMenuShortcut -PathType Leaf)) {
        throw "Missing Start Menu shortcut: $startMenuShortcut"
    }

    foreach ($procName in @("rustdownload-daemon", "rustdownload")) {
        if (Get-Process -Name $procName -ErrorAction SilentlyContinue) {
            throw "$procName.exe should not auto-launch during silent install"
        }
    }

    $expectedManifest = Join-Path $smokeDir "com.rustdownload.host.firefox.json"
    $actualManifest = (Get-ItemProperty -Path $firefoxKey -Name "(Default)")."(Default)"
    if ($actualManifest -ne $expectedManifest) {
        throw "Firefox manifest registry mismatch: expected '$expectedManifest', got '$actualManifest'"
    }

    $expectedRun = "`"$(Join-Path $smokeDir 'rustdownload.exe')`" --minimized"
    $actualRun = (Get-ItemProperty -Path $runKey -Name "rustdownload").rustdownload
    if ($actualRun -ne $expectedRun) {
        throw "Run\rustdownload mismatch: expected '$expectedRun', got '$actualRun'"
    }

    New-Item -ItemType Directory -Path $smokeConfigDir -Force | Out-Null

    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = Join-Path $smokeDir "rustdownload-native-host.exe"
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
        throw "rustdownload-native-host.exe exited with $($hostProc.ExitCode): $stderr"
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

    $daemonExe = Join-Path $smokeDir "rustdownload-daemon.exe"
    $daemonProc = Start-Process -FilePath $daemonExe `
        -ArgumentList "--port $smokePort --config-dir `"$smokeConfigDir`"" `
        -WindowStyle Hidden -PassThru

    $healthReady = $false
    $healthUrl = "http://127.0.0.1:$smokePort/health"
    for ($i = 0; $i -lt 40; $i++) {
        if ($daemonProc.HasExited) {
            throw "rustdownload-daemon.exe exited prematurely with code $($daemonProc.ExitCode)"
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
        throw "rustdownload-daemon.exe did not become ready on $healthUrl"
    }

    $uiExe = Join-Path $smokeDir "rustdownload.exe"
    $checkProc = Start-Process -FilePath $uiExe `
        -ArgumentList "--port $smokePort --config-dir `"$smokeConfigDir`" --check" `
        -WindowStyle Hidden -Wait -PassThru
    if ($checkProc.ExitCode -ne 0) {
        throw "rustdownload.exe --check failed with exit code $($checkProc.ExitCode)"
    }

    # Verify rustdownload.exe creates a real visible top-level Win32 window.
    $uiProc = Start-Process -FilePath $uiExe `
        -ArgumentList "--port $smokePort --config-dir `"$smokeConfigDir`"" `
        -PassThru
    $windowVisible = $false
    for ($i = 0; $i -lt 60; $i++) {
        if ($uiProc.HasExited) {
            throw "rustdownload.exe exited prematurely with code $($uiProc.ExitCode)"
        }
        $uiProc.Refresh()
        $hwnd = $uiProc.MainWindowHandle
        if ($hwnd -ne [IntPtr]::Zero -and [Win32WindowCheck]::IsWindowVisible($hwnd)) {
            $windowVisible = $true
            break
        }
        Start-Sleep -Milliseconds 250
    }
    if (-not $windowVisible) {
        throw "rustdownload.exe did not present a visible top-level Win32 window within 15s"
    }
    Stop-Process -Id $uiProc.Id -Force -ErrorAction SilentlyContinue
    $null = $uiProc.WaitForExit(5000)

    $tokenPath = Join-Path $smokeConfigDir "auth.token"
    if (-not (Test-Path -LiteralPath $tokenPath -PathType Leaf)) {
        throw "Missing daemon auth token at $tokenPath"
    }
    $authToken = (Get-Content -LiteralPath $tokenPath -Raw).Trim()
    $null = Invoke-RestMethod -Method Post -Uri "http://127.0.0.1:$smokePort/api/v1/shutdown" `
        -Headers @{ Authorization = "Bearer $authToken" } -TimeoutSec 5
    $null = $daemonProc.WaitForExit(5000)
    if (-not $daemonProc.HasExited) {
        throw "rustdownload-daemon.exe did not exit cleanly after /api/v1/shutdown"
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
        $runExists = ($null -ne $runProps -and $runProps.PSObject.Properties.Name -contains "rustdownload")
        if (-not $firefoxExists -and -not $runExists) {
            break
        }
        Start-Sleep -Milliseconds 500
    }
    if (Test-Path -Path $firefoxKey) {
        throw "Firefox native messaging registry key was not removed on uninstall"
    }
    $runProps = Get-ItemProperty -Path $runKey -ErrorAction SilentlyContinue
    if ($null -ne $runProps -and $runProps.PSObject.Properties.Name -contains "rustdownload") {
        throw "Run\rustdownload registry value was not removed on uninstall"
    }
} finally {
    $pids = @()
    if ($null -ne $uiProc -and -not $uiProc.HasExited) {
        $pids += $uiProc.Id
    }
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
