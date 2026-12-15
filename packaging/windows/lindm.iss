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
AppName=LinDM
AppVersion={#AppVersion}
VersionInfoVersion={#NumericVersion}
AppPublisher=LinDM
DefaultDirName={autopf}\LinDM
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
UninstallDisplayName=LinDM
UninstallDisplayIcon={app}\lindm-ui-win.exe
LicenseFile=..\..\LICENSE
OutputDir=..\..\dist\windows
OutputBaseFilename=LinDM-Setup-{#AppVersion}-x64
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
CloseApplications=yes
RestartApplications=no

[Tasks]
Name: "autostart"; Description: "Start LinDM automatically at sign-in"

[Files]
Source: "..\..\target\release\lindm-daemon.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\target\release\lindm-native-host.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\target\release\lindm-ui-win.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\target\release\lindm-tray.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "com.lindm.host.firefox.json"; DestDir: "{app}"; Flags: ignoreversion
Source: "register-native-host.ps1"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\LinDM"; Filename: "{app}\lindm-ui-win.exe"

[Registry]
Root: HKCU; Subkey: "Software\Mozilla\NativeMessagingHosts\com.lindm.host"; ValueType: string; ValueName: ""; ValueData: "{app}\com.lindm.host.firefox.json"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "LinDM"; ValueData: """{app}\lindm-tray.exe"""; Tasks: autostart; Flags: uninsdeletevalue

[Run]
Filename: "{app}\lindm-tray.exe"; Description: "Launch LinDM"; Flags: nowait postinstall skipifsilent

[Code]
procedure StopLinDMProcesses;
var
  ResultCode: Integer;
begin
  // Request graceful shutdown first so active downloads can pause and flush state cleanly.
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/IM lindm-ui-win.exe', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/IM lindm-tray.exe', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/IM lindm-daemon.exe', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/IM lindm-native-host.exe', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Sleep(1000);
  // Fallback force-kill for any process that did not exit within the grace period.
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/IM lindm-ui-win.exe /F', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/IM lindm-tray.exe /F', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/IM lindm-daemon.exe /F', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/IM lindm-native-host.exe /F', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  StopLinDMProcesses;
  Result := '';
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if (CurStep = ssPostInstall) and (not WizardIsTaskSelected('autostart')) then
  begin
    RegDeleteValue(HKEY_CURRENT_USER, 'Software\Microsoft\Windows\CurrentVersion\Run', 'LinDM');
  end;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  NativeDir: String;
begin
  if CurUninstallStep = usUninstall then
  begin
    StopLinDMProcesses;
    // Also clean up autostart if the daemon enabled it after an install with the task unchecked.
    RegDeleteValue(HKEY_CURRENT_USER, 'Software\Microsoft\Windows\CurrentVersion\Run', 'LinDM');
    // Clean up any native-messaging manifests/keys created by register-native-host.ps1 or legacy installs.
    RegDeleteKeyIncludingSubkeys(HKEY_CURRENT_USER, 'Software\Google\Chrome\NativeMessagingHosts\com.lindm.host');
    RegDeleteKeyIncludingSubkeys(HKEY_CURRENT_USER, 'Software\Microsoft\Edge\NativeMessagingHosts\com.lindm.host');
    NativeDir := ExpandConstant('{localappdata}\lindm\native-messaging');
    DeleteFile(NativeDir + '\com.lindm.host.firefox.json');
    DeleteFile(NativeDir + '\com.lindm.host.chrome.json');
    DeleteFile(NativeDir + '\com.lindm.host.edge.json');
    RemoveDir(NativeDir);
  end;
end;
