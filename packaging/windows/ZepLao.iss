; ZepLao - Windows installer (Inno Setup 6), English + Vietnamese.
; scripts\build-windows.ps1 runs: ISCC /DMyAppVersion=<version> packaging\windows\ZepLao.iss
; Output: dist\ZepLao-<version>-windows-x64-setup.exe
#define MyAppName "ZepLao"
#ifndef MyAppVersion
#define MyAppVersion "0.0.0"
#endif
#define MyAppPublisher "ZepLao"
#define MyAppExeName "ZepLao.exe"

[Setup]
AppId={{562359F6-C537-44EA-B30D-67A5199BF9CF}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppVerName={#MyAppName} {#MyAppVersion}
AppPublisher={#MyAppPublisher}
AppPublisherURL=https://github.com/tuancris/zeplao
AppSupportURL=https://github.com/tuancris/zeplao/issues
; Per-user install (%LOCALAPPDATA%\Programs\ZepLao): no admin rights needed,
; and the app can update itself because this folder is writable.
PrivilegesRequired=lowest
; Show the initial confirmation before SetupLdr starts the wizard process.
DisableStartupPrompt=no
DefaultDirName={autopf}\{#MyAppName}
DefaultGroupName={#MyAppName}
DisableProgramGroupPage=yes
DisableWelcomePage=yes
UsePreviousAppDir=yes
OutputDir=..\..\dist
OutputBaseFilename=ZepLao-{#MyAppVersion}-windows-x64-setup
; Language dialog (English / Tiếng Việt), preselected from the Windows display language.
; The disclaimer page (LicenseFile) is set per language in [Languages]; it must be accepted.
ShowLanguageDialog=yes
LanguageDetectionMethod=uilanguage
SetupIconFile=..\..\src\assets\app_icon.ico
UninstallDisplayIcon={app}\{#MyAppExeName}
UninstallDisplayName={#MyAppName}
; Non-solid ZIP + full VersionInfo so Defender is less likely to flag the unsigned installer.
Compression=zip/9
SolidCompression=no
VersionInfoVersion={#MyAppVersion}.0
VersionInfoCompany={#MyAppPublisher}
VersionInfoDescription=ZepLao Setup
VersionInfoTextVersion={#MyAppVersion}
VersionInfoProductName={#MyAppName}
VersionInfoProductVersion={#MyAppVersion}.0
VersionInfoCopyright=ZepLao contributors, based on ctdozlite (MIT)
WizardStyle=modern
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
CloseApplications=force
RestartApplications=no

[Languages]
; The first entry is the fallback when Windows is neither English nor Vietnamese.
Name: "en"; MessagesFile: "compiler:Default.isl"; LicenseFile: "disclaimer.en.txt"
Name: "vi"; MessagesFile: "Vietnamese.isl"; LicenseFile: "disclaimer.vi.txt"

[CustomMessages]
en.DesktopIcon=Create a &desktop shortcut
en.IconsGroup=Shortcuts:
en.UninstallApp=Uninstall %1
en.LaunchApp=Launch %1 now
vi.DesktopIcon=Tạo biểu tượng ngoài màn hình &Desktop
vi.IconsGroup=Biểu tượng:
vi.UninstallApp=Gỡ cài đặt %1
vi.LaunchApp=Mở %1 ngay

[Tasks]
Name: "desktopicon"; Description: "{cm:DesktopIcon}"; GroupDescription: "{cm:IconsGroup}"

[Files]
Source: "..\..\target\release\{#MyAppExeName}"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\LICENSE"; DestDir: "{app}"; DestName: "LICENSE.txt"; Flags: ignoreversion
Source: "disclaimer.en.txt"; DestDir: "{app}"; DestName: "DISCLAIMER.txt"; Flags: ignoreversion
Source: "disclaimer.vi.txt"; DestDir: "{app}"; DestName: "DISCLAIMER.vi.txt"; Flags: ignoreversion

[Icons]
Name: "{group}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; WorkingDir: "{app}"
Name: "{group}\{cm:UninstallApp,{#MyAppName}}"; Filename: "{uninstallexe}"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; WorkingDir: "{app}"; Tasks: desktopicon

[Registry]
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: none; ValueName: "ZepLao"; Flags: uninsdeletevalue

[Run]
Filename: "{app}\{#MyAppExeName}"; WorkingDir: "{app}"; Description: "{cm:LaunchApp,{#MyAppName}}"; Flags: nowait postinstall skipifsilent

[UninstallRun]
Filename: "{sys}\taskkill.exe"; Parameters: "/F /IM {#MyAppExeName}"; Flags: runhidden; RunOnceId: "KillZepLao"

[Code]
// Only wait for file handles to close when taskkill stopped a running copy.
function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  Code: Integer;
begin
  if Exec(ExpandConstant('{sys}\taskkill.exe'), '/F /IM {#MyAppExeName}', '', SW_HIDE, ewWaitUntilTerminated, Code) then
    if Code = 0 then
      Sleep(800);
  Result := '';
end;
