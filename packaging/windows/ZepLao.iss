; ZepLao - bộ cài Windows (Inno Setup 6).
; scripts\build-windows.ps1 gọi: ISCC /DMyAppVersion=<version> packaging\windows\ZepLao.iss
; Kết quả: dist\ZepLao-<version>-windows-x64-setup.exe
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
; Cài cho riêng user hiện tại (%LOCALAPPDATA%\Programs\ZepLao): không cần quyền admin,
; và app tự cập nhật được vì thư mục này ghi được.
PrivilegesRequired=lowest
DefaultDirName={autopf}\{#MyAppName}
DefaultGroupName={#MyAppName}
DisableProgramGroupPage=yes
DisableWelcomePage=no
UsePreviousAppDir=yes
OutputDir=..\..\dist
OutputBaseFilename=ZepLao-{#MyAppVersion}-windows-x64-setup
; Người dùng phải đọc và đồng ý tuyên bố miễn trừ trách nhiệm trước khi cài.
LicenseFile=disclaimer.txt
SetupIconFile=..\..\src\assets\app_icon.ico
UninstallDisplayIcon={app}\{#MyAppExeName}
UninstallDisplayName={#MyAppName}
; Nén ZIP không solid + VersionInfo đầy đủ để Defender đỡ báo nhầm bộ cài chưa ký.
Compression=zip/9
SolidCompression=no
VersionInfoVersion={#MyAppVersion}.0
VersionInfoCompany={#MyAppPublisher}
VersionInfoDescription=ZepLao Setup
VersionInfoTextVersion={#MyAppVersion}
VersionInfoProductName={#MyAppName}
VersionInfoProductVersion={#MyAppVersion}.0
VersionInfoCopyright=ZepLao contributors, dựa trên ctdozlite (MIT OR Apache-2.0)
WizardStyle=modern
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
CloseApplications=force
RestartApplications=no

[Languages]
Name: "vi"; MessagesFile: "Vietnamese.isl"

[Tasks]
Name: "desktopicon"; Description: "Tạo biểu tượng ngoài màn hình Desktop"; GroupDescription: "Biểu tượng:"

[Files]
Source: "..\..\target\release\{#MyAppExeName}"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\LICENSE-MIT"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\LICENSE-APACHE"; DestDir: "{app}"; Flags: ignoreversion
Source: "disclaimer.txt"; DestDir: "{app}"; DestName: "DISCLAIMER.txt"; Flags: ignoreversion

[Icons]
Name: "{group}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; WorkingDir: "{app}"
Name: "{group}\Gỡ cài đặt {#MyAppName}"; Filename: "{uninstallexe}"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; WorkingDir: "{app}"; Tasks: desktopicon

[Run]
Filename: "{app}\{#MyAppExeName}"; WorkingDir: "{app}"; Description: "Mở ZepLao ngay"; Flags: nowait postinstall skipifsilent

[UninstallRun]
Filename: "{sys}\taskkill.exe"; Parameters: "/F /IM {#MyAppExeName}"; Flags: runhidden; RunOnceId: "KillZepLao"

[Code]
// Tắt ZepLao đang chạy để chép đè exe.
function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  Code: Integer;
begin
  Exec(ExpandConstant('{sys}	askkill.exe'), '/F /IM {#MyAppExeName}', '', SW_HIDE, ewWaitUntilTerminated, Code);
  Sleep(800);
  Result := '';
end;
