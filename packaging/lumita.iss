; Lumita Photos installer (Inno Setup 6). Per user, no administrator rights, no autostart
; (design §3, §14). Build: ISCC /DAppVersion=0.1.0 /DSourceDir=<folder with Lumita.exe> lumita.iss

#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif
#ifndef SourceDir
  #define SourceDir "..\target\release"
#endif

[Setup]
AppId={{7a312722-3d37-4a91-8cd5-df60f9492b5a}
AppName=Lumita Photos
AppVersion={#AppVersion}
AppPublisher=Vapor-ex
AppPublisherURL=https://github.com/Vapor-ex/Lumita
AppSupportURL=https://github.com/Vapor-ex/Lumita/issues
DefaultDirName={autopf}\Lumita
DefaultGroupName=Lumita Photos
DisableProgramGroupPage=yes
; The folder can be chosen (another drive, for example); upgrades keep it.
DisableDirPage=no
; Per user: installs to %LOCALAPPDATA%\Programs\Lumita and writes only to HKEY_CURRENT_USER.
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0.22000
OutputBaseFilename=Lumita-{#AppVersion}-setup-x64
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
UninstallDisplayIcon={app}\Lumita.exe
UninstallDisplayName=Lumita Photos
; Lumita must not be running while files are replaced; it exits when its window closes.
CloseApplications=yes
RestartApplications=no
LicenseFile=..\LICENSE
SetupIconFile=..\assets\icon\lumita.ico

[Files]
Source: "{#SourceDir}\Lumita.exe"; DestDir: "{app}"; Flags: ignoreversion
; Native libraries (HEIC: libheif, libde265, Kvazaar, dav1d), loaded only when needed.
Source: "{#SourceDir}\*.dll"; DestDir: "{app}"; Flags: ignoreversion skipifsourcedoesntexist
Source: "..\LICENSE"; DestDir: "{app}"; DestName: "LICENSE.txt"
Source: "..\README.md"; DestDir: "{app}"
; Third-party licenses of the bundled native libraries (from the Native libraries workflow).
Source: "{#SourceDir}\licenses\*"; DestDir: "{app}\licenses"; Flags: skipifsourcedoesntexist recursesubdirs

[Dirs]
; Installed outside the usual place: Lumita keeps its data (library index, thumbnails, the
; originals cache) next to itself, so nothing large lands on the system drive. Kept on uninstall.
Name: "{app}\data"; Check: OutsideDefaultFolder; Flags: uninsneveruninstall

[Icons]
Name: "{autoprograms}\Lumita Photos"; Filename: "{app}\Lumita.exe"; AppUserModelID: "VaporEx.Lumita"

[Run]
; File types, "Open with" and the Settings → Default apps entry (HKEY_CURRENT_USER only).
Filename: "{app}\Lumita.exe"; Parameters: "--register"; Flags: runhidden waituntilterminated
; Windows lets only the user choose default apps: offer to open that page (onboarding, #53).
Filename: "ms-settings:defaultapps?registeredAppUser=Lumita%20Photos"; Description: "Choose Lumita for photos and videos (opens Settings)"; Flags: shellexec postinstall skipifsilent nowait

[UninstallRun]
Filename: "{app}\Lumita.exe"; Parameters: "--unregister"; Flags: runhidden waituntilterminated; RunOnceId: "Unregister"

[Code]
function OutsideDefaultFolder: Boolean;
begin
  Result := CompareText(ExpandConstant('{app}'), ExpandConstant('{autopf}\Lumita')) <> 0;
end;
