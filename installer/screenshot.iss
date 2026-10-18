; Inno Setup script for the Windows installer. CI passes /DAppVersion=x.y.z.
; Build locally with: iscc /DAppVersion=0.1.0 installer\screenshot.iss
;
; A release build also passes /DSignedSetup. The uninstaller is the same program that setup
; unpacks to a temp folder and runs, so Smart App Control blocks both unless it is signed. With
; SignedSetup the first compile writes an unsigned copy to installer\signing and stops; CI has it
; signed, puts it back, and the second compile builds that signature into the installer.

#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif

[Setup]
AppId={{6F0B2A1E-3C4D-4B5A-9E8F-71C2D3A4B5C6}
AppName=Screenshot
AppVersion={#AppVersion}
AppPublisher=Tim
AppPublisherURL=https://github.com/TimWJT/screenshot
AppSupportURL=https://github.com/TimWJT/screenshot/issues
; Code signing checks the product name and version on every signed file, and setup's copy of
; them would otherwise be Inno Setup's own.
VersionInfoProductName=Screenshot
VersionInfoVersion={#AppVersion}.0
VersionInfoTextVersion={#AppVersion}
VersionInfoProductVersion={#AppVersion}.0
VersionInfoProductTextVersion={#AppVersion}
DefaultDirName={localappdata}\Programs\Screenshot
DefaultGroupName=Screenshot
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
LicenseFile=..\LICENSE
; The update check talks to GitHub, so the privacy notice is shown before installing.
InfoBeforeFile=..\PRIVACY.md
OutputDir=..\dist
OutputBaseFilename=Screenshot_{#AppVersion}_x64-setup
SetupIconFile=..\assets\icon.ico
UninstallDisplayIcon={app}\screenshot.exe
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
; The app holds this mutex while running, so setup asks to close it before updating.
AppMutex=TimWJT.Screenshot.Instance
CloseApplications=yes
#ifdef SignedSetup
SignedUninstaller=yes
SignedUninstallerDir=signing
#endif

[Tasks]
; Only offered on a first install. After that it belongs to Settings, and an update (which runs
; silently and would otherwise apply the first install's choice again) must leave it alone.
Name: "startup"; Description: "Start with Windows (stays in the tray)"; GroupDescription: "Options:"; Check: not IsUpgrade

[Files]
Source: "..\target\release\screenshot.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; DestName: "LICENSE.txt"; Flags: ignoreversion
Source: "..\PRIVACY.md"; DestDir: "{app}"; DestName: "PRIVACY.txt"; Flags: ignoreversion

[Icons]
Name: "{group}\Screenshot"; Filename: "{app}\screenshot.exe"
Name: "{group}\Uninstall Screenshot"; Filename: "{uninstallexe}"

[Registry]
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "Screenshot"; ValueData: """{app}\screenshot.exe"" --tray"; Flags: uninsdeletevalue; Tasks: startup
; Settings can turn "start with Windows" on later, so remove the value on uninstall either way.
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: none; ValueName: "Screenshot"; Flags: uninsdeletevalue dontcreatekey
; The app asks Windows for the power-saving graphics chip; forget that on uninstall.
Root: HKCU; Subkey: "Software\Microsoft\DirectX\UserGpuPreferences"; ValueType: none; ValueName: "{app}\screenshot.exe"; Flags: uninsdeletevalue dontcreatekey

[Run]
Filename: "{app}\screenshot.exe"; Parameters: "--tray"; Description: "Start Screenshot now"; Flags: nowait postinstall skipifsilent
; An update from inside the app runs setup silently; start the app again afterwards.
Filename: "{app}\screenshot.exe"; Parameters: "--tray"; Flags: nowait; Check: WizardSilent

[UninstallRun]
; Closes this app's tray icon, pins and any open capture (not every process that happens to be
; called screenshot.exe) and waits for them to exit.
Filename: "{app}\screenshot.exe"; Parameters: "--quit"; Flags: runhidden waituntilterminated; RunOnceId: "StopScreenshot"

[UninstallDelete]
Type: filesandordirs; Name: "{userappdata}\Screenshot"

[Code]
// Already installed for this user: this run is an update.
function IsUpgrade: Boolean;
begin
  Result := RegValueExists(HKCU, ExpandConstant('Software\Microsoft\Windows\CurrentVersion\Uninstall\{#SetupSetting("AppId")}_is1'), 'UninstallString');
end;
