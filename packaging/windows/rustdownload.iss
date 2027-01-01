#ifndef AppVersion
  #error "AppVersion must be defined via /DAppVersion=<version>"
#endif

#define DashPos Pos("-", AppVersion)
#if DashPos > 0
  #define NumericVersion Copy(AppVersion, 1, DashPos - 1)
#else
  #define NumericVersion AppVersion
#endif

[Setup]
AppId={{7B6E3E2A-4D8F-4A1E-9C3B-2F1D8E5A6C4B}
AppName=rustdownload
AppVersion={#AppVersion}
VersionInfoVersion={#NumericVersion}
AppPublisher=rustdownload
DefaultDirName={autopf}\rustdownload
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
UninstallDisplayName=rustdownload
UninstallDisplayIcon={app}\rustdownload.exe
SetupIconFile=rustdownload.ico
LicenseFile=..\..\LICENSE
OutputDir=..\..\dist\windows
OutputBaseFilename=rustdownload-setup-{#AppVersion}-x64
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
CloseApplications=yes
RestartApplications=no

[Tasks]
Name: "autostart"; Description: "Start rustdownload automatically at sign-in"

[Files]
Source: "..\..\target\release\rustdownload-daemon.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\target\release\rustdownload-native-host.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\target\release\rustdownload.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "com.rustdownload.host.firefox.json"; DestDir: "{app}"; Flags: ignoreversion
Source: "register-native-host.ps1"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\rustdownload"; Filename: "{app}\rustdownload.exe"

[Registry]
Root: HKCU; Subkey: "Software\Mozilla\NativeMessagingHosts\com.rustdownload.host"; ValueType: string; ValueName: ""; ValueData: "{app}\com.rustdownload.host.firefox.json"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "rustdownload"; ValueData: """{app}\rustdownload.exe"" --minimized"; Tasks: autostart; Flags: uninsdeletevalue

[Run]
Filename: "{app}\rustdownload.exe"; Description: "Launch rustdownload"; Flags: nowait postinstall skipifsilent

[Code]
function RequestDaemonShutdown: Boolean;
var
  TokenPath: String;
  RawToken: AnsiString;
  Token: String;
  Http: Variant;
begin
  Result := False;
  TokenPath := ExpandConstant('{localappdata}\rustdownload\auth.token');
  if not FileExists(TokenPath) then
    Exit;
  if not LoadStringFromFile(TokenPath, RawToken) then
    Exit;
  Token := Trim(String(RawToken));
  if Token = '' then
    Exit;
  try
    Http := CreateOleObject('WinHttp.WinHttpRequest.5.1');
    Http.SetTimeouts(2000, 2000, 2000, 2000);
    Http.Open('POST', 'http://127.0.0.1:47291/api/v1/shutdown', False);
    Http.SetRequestHeader('Authorization', 'Bearer ' + Token);
    Http.Send('');
    Result := (Http.Status >= 200) and (Http.Status < 300);
  except
    Result := False;
  end;
end;

procedure StopRustdownloadProcesses;
var
  ResultCode: Integer;
  Attempts: Integer;
begin
  // Request graceful shutdown first so active downloads can pause and flush state cleanly.
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/IM rustdownload.exe', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/IM rustdownload-native-host.exe', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  if RequestDaemonShutdown then
  begin
    // Wait up to 2s for rustdownload-daemon.exe to pause active downloads and exit cleanly.
    for Attempts := 1 to 10 do
    begin
      Sleep(200);
      if Exec(ExpandConstant('{sys}\taskkill.exe'), '/IM rustdownload-daemon.exe', '', SW_HIDE, ewWaitUntilTerminated, ResultCode) and (ResultCode = 128) then
        Break;
    end;
  end
  else
  begin
    Exec(ExpandConstant('{sys}\taskkill.exe'), '/IM rustdownload-daemon.exe', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
    Sleep(1000);
  end;
  // Fallback force-kill for any process that did not exit within the grace period.
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/IM rustdownload.exe /F', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/IM rustdownload-daemon.exe /F', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/IM rustdownload-native-host.exe /F', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  StopRustdownloadProcesses;
  Result := '';
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep = ssPostInstall then
  begin
    if WizardIsTaskSelected('autostart') then
    begin
      // Clear any stale Task Manager StartupApproved disabled flag so sign-in launch works.
      RegDeleteValue(HKEY_CURRENT_USER, 'Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run', 'rustdownload');
    end
    else
    begin
      RegDeleteValue(HKEY_CURRENT_USER, 'Software\Microsoft\Windows\CurrentVersion\Run', 'rustdownload');
    end;
  end;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  NativeDir: String;
begin
  if CurUninstallStep = usUninstall then
  begin
    StopRustdownloadProcesses;
    // Also clean up autostart if the daemon enabled it after an install with the task unchecked.
    RegDeleteValue(HKEY_CURRENT_USER, 'Software\Microsoft\Windows\CurrentVersion\Run', 'rustdownload');
    // Clean up any native-messaging manifests/keys created by register-native-host.ps1 or legacy installs.
    RegDeleteKeyIncludingSubkeys(HKEY_CURRENT_USER, 'Software\Google\Chrome\NativeMessagingHosts\com.rustdownload.host');
    RegDeleteKeyIncludingSubkeys(HKEY_CURRENT_USER, 'Software\Microsoft\Edge\NativeMessagingHosts\com.rustdownload.host');
    NativeDir := ExpandConstant('{localappdata}\rustdownload\native-messaging');
    DeleteFile(NativeDir + '\com.rustdownload.host.firefox.json');
    DeleteFile(NativeDir + '\com.rustdownload.host.chrome.json');
    DeleteFile(NativeDir + '\com.rustdownload.host.edge.json');
    RemoveDir(NativeDir);
  end;
end;
