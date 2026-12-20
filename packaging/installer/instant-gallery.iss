; Per-user installer for Instant Gallery. Build with Inno Setup 6:
;   ISCC.exe /DVersion=0.4.0 packaging\installer\instant-gallery.iss
; The release exe must already exist at target\release\instant-gallery.exe.
; The output goes to dist\InstantGallery-v<Version>-setup.exe.
;
; Open with / Default apps registration is not described here: the app does it
; itself (instant-gallery.exe --register-open-with), so there is one copy of
; the registry layout, in crates/win/src/openwith.rs.

#ifndef Version
  #define Version "0.0.0"
#endif
#ifndef SourceExe
  #define SourceExe "..\..\target\release\instant-gallery.exe"
#endif

[Setup]
; Never change this: it is how a newer installer finds and upgrades an older one.
AppId={{AC9293A3-F9ED-46E5-B153-A0FB9A4932A3}
AppName=Instant Gallery
AppVersion={#Version}
AppVerName=Instant Gallery {#Version}
AppPublisher=Skamat Applications
AppPublisherURL=https://github.com/sparsh-kamat/instant-gallery
AppSupportURL=https://github.com/sparsh-kamat/instant-gallery/issues
AppUpdatesURL=https://github.com/sparsh-kamat/instant-gallery/releases
VersionInfoVersion={#Version}
PrivilegesRequired=lowest
DefaultDirName={localappdata}\Programs\Instant Gallery
DisableDirPage=yes
DisableProgramGroupPage=yes
DefaultGroupName=Instant Gallery
UninstallDisplayIcon={app}\instant-gallery.exe
UninstallDisplayName=Instant Gallery
SetupIconFile=..\..\assets\instant-gallery.ico
OutputDir=..\..\dist
OutputBaseFilename=InstantGallery-v{#Version}-setup
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0.19041
; Close a running copy so files can be replaced (or removed on uninstall).
CloseApplications=yes
RestartApplications=no
; TODO(signing): once the release exe is signed through SignPath, the setup exe
; itself can be signed too (SignTool= plus a [Setup] SignedUninstaller=yes).

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "Create a &desktop shortcut"; Flags: unchecked

[Files]
Source: "{#SourceExe}"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\README.md"; DestDir: "{app}"; Flags: ignoreversion isreadme

[Icons]
Name: "{autoprograms}\Instant Gallery"; Filename: "{app}\instant-gallery.exe"
Name: "{autodesktop}\Instant Gallery"; Filename: "{app}\instant-gallery.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\instant-gallery.exe"; Parameters: "--register-open-with"; Flags: runhidden waituntilterminated; StatusMsg: "Adding Instant Gallery to Open with..."
Filename: "{app}\instant-gallery.exe"; Description: "Launch Instant Gallery"; Flags: nowait postinstall skipifsilent

[UninstallRun]
Filename: "{app}\instant-gallery.exe"; Parameters: "--unregister-open-with"; Flags: runhidden waituntilterminated; RunOnceId: "UnregisterOpenWith"
