; QuickUp v1.0.1 Inno Setup 6 标准安装脚本（CI/CD 与二次定制备用）
#define MyAppName "QuickUp"
#define MyAppVersion "1.0.1"
#define MyAppPublisher "Nookloom"
#define MyAppExeName "quickup.exe"
#define MyServiceExeName "quickup_index_service.exe"
#define ServiceName "QuickUpIndexService"

[Setup]
AppId={{7B6E0C54-3F4C-4B3A-9C71-QUICKUP0100}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppPublisher={#MyAppPublisher}
DefaultDirName={autopf}\nookloom\quickup
DefaultGroupName={#MyAppName}
ArchitecturesInstallIn64BitMode=x64compatible
PrivilegesRequired=admin
SetupIconFile=..\assets\quickup.ico
OutputDir=..\dist
OutputBaseFilename=QuickUp-InnoSetup-{#MyAppVersion}-x64
Compression=lzma2/ultra64
SolidCompression=yes
WizardStyle=modern

[Languages]
Name: "chinesesimp"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "创建桌面快捷方式"; GroupDescription: "附加任务:"

[Files]
Source: "..\target\release\quickup.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\target\release\quickup_index_service.exe"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{group}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"
Name: "{group}\卸载 {#MyAppName}"; Filename: "{uninstallexe}"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; Tasks: desktopicon

[Run]
Filename: "sc.exe"; Parameters: "stop {#ServiceName}"; Flags: runhidden
Filename: "sc.exe"; Parameters: "delete {#ServiceName}"; Flags: runhidden
Filename: "sc.exe"; Parameters: "create {#ServiceName} binPath= ""\""{app}\{#MyServiceExeName}\"" --service"" start= auto DisplayName= ""QuickUp File Index Service"""; Flags: runhidden
Filename: "sc.exe"; Parameters: "failure {#ServiceName} reset= 86400 actions= restart/5000/restart/10000/restart/30000"; Flags: runhidden
Filename: "sc.exe"; Parameters: "start {#ServiceName}"; Flags: runhidden
Filename: "{app}\{#MyAppExeName}"; Description: "立即启动 {#MyAppName}"; Flags: nowait postinstall skipifsilent runasoriginaluser

[UninstallRun]
Filename: "taskkill.exe"; Parameters: "/F /IM quickup.exe"; Flags: runhidden; RunOnceId: "KillLauncher"
Filename: "sc.exe"; Parameters: "stop {#ServiceName}"; Flags: runhidden; RunOnceId: "StopSvc"
Filename: "sc.exe"; Parameters: "delete {#ServiceName}"; Flags: runhidden; RunOnceId: "DelSvc"
