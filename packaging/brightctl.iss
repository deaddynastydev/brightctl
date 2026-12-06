; Inno Setup 6 script for brightctl — per-user installer (no admin required:
; autostart uses HKCU and config lives in %APPDATA%).
;
; Compile from the repository root, e.g.:
;   "C:\Program Files (x86)\Inno Setup 6\ISCC.exe" packaging\brightctl.iss
; The version can be overridden on the command line (CI passes the git tag):
;   ISCC.exe /DVersion=0.1.0 packaging\brightctl.iss

#ifndef Version
#define Version "0.1.0"
#endif

[Setup]
AppId={{8C5B2A9E-0F1C-4E2A-B3D4-5E6F708192A3}
AppName=brightctl
AppVersion={#Version}
AppPublisher=brightctl contributors
DefaultDirName={localappdata}\Programs\brightctl
PrivilegesRequired=lowest
DefaultGroupName=brightctl
OutputDir=output
OutputBaseFilename=brightctl-{#Version}-setup
Compression=lzma2/max
SolidCompression=yes
ArchitecturesInstallIn64BitMode=x64compatible
UninstallDisplayIcon={app}\brightgui.exe
WizardStyle=modern
DisableProgramGroupPage=yes

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"
Name: "russian"; MessagesFile: "compiler:Languages\Russian.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "..\target\release\brightctl.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\target\release\brightgui.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\README.md"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{group}\brightgui"; Filename: "{app}\brightgui.exe"
Name: "{group}\brightctl CLI"; Filename: "{app}\brightctl.exe"
Name: "{userdesktop}\brightgui"; Filename: "{app}\brightgui.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\brightgui.exe"; Description: "{cm:LaunchProgram,brightgui}"; Flags: postinstall skipifsilent nowait
