; Inno Setup recipe for the Windows IME payload assembled by ime/build-windows-package.mjs.
#define AppName "dsh-speech-ime"
#define AppVersion "0.1.0"

[Setup]
AppId={{A69C3F0C-5A5D-4C4F-9C1D-9B2E7E2E7A10}
AppName={#AppName}
AppVersion={#AppVersion}
DefaultDirName={autopf}\{#AppName}
DefaultGroupName={#AppName}
PrivilegesRequired=admin
OutputDir=dist
OutputBaseFilename=dsh-speech-ime-setup
Compression=lzma2
SolidCompression=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible

[Files]
Source: "..\dist\windows\root\*"; DestDir: "{app}"; Flags: recursesubdirs ignoreversion

[Icons]
Name: "{group}\{#AppName}"; Filename: "{app}\dsh-speech-ime-windows.exe"
Name: "{userstartup}\{#AppName}"; Filename: "{app}\dsh-speech-ime-windows.exe"

[Run]
Filename: "{app}\dsh-speech-ime-windows.exe"; Description: "Start {#AppName}"; Flags: nowait postinstall skipifsilent
Filename: "regsvr32.exe"; Parameters: "/s ""{app}\dsh-speech-ime-tsf.dll"""; StatusMsg: "Registering DSH voice input text service..."; Flags: runhidden waituntilterminated

[UninstallRun]
Filename: "{cmd}"; Parameters: "/c taskkill /IM dsh-speech-ime-windows.exe /T /F"; Flags: runhidden
Filename: "regsvr32.exe"; Parameters: "/u /s ""{app}\dsh-speech-ime-tsf.dll"""; Flags: runhidden waituntilterminated

[UninstallDelete]
Type: filesandordirs; Name: "{app}\app"
