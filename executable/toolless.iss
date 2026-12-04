; ============================================================
;  Toolless - Inno Setup script
;
;  Build:   1) cargo build --release        (in the project folder)
;           2) open this file in Inno Setup 6 and compile (Ctrl+F9)
;  Result:  executable\output\Toolless-Setup-<version>.exe
; ============================================================

#define MyAppName      "Toolless"
#define MyAppVersion   "0.9.3"
#define MyAppPublisher "kapperpro"
#define MyAppURL       "https://github.com/kapperpro/toolless"
#define MyAppExeName   "toolless.exe"

[Setup]
; Unique ID of the app - never change it, otherwise updates are not recognised.
AppId={{B7D3F2A4-5C1E-4E8B-9A60-3F1D7C2E9B15}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppVerName={#MyAppName} {#MyAppVersion}
AppPublisher={#MyAppPublisher}
AppPublisherURL={#MyAppURL}
AppSupportURL={#MyAppURL}/issues
AppUpdatesURL={#MyAppURL}/releases
AppCopyright=Copyright (C) 2026 {#MyAppPublisher}
VersionInfoVersion={#MyAppVersion}.0
VersionInfoCompany={#MyAppPublisher}
VersionInfoProductName={#MyAppName}
VersionInfoDescription={#MyAppName} Setup
VersionInfoCopyright=Copyright (C) 2026 {#MyAppPublisher}

; Installation target and rights: administrator recommended, the user may switch to "only me".
DefaultDirName={autopf}\{#MyAppName}
DefaultGroupName={#MyAppName}
DisableProgramGroupPage=yes
PrivilegesRequired=admin
PrivilegesRequiredOverridesAllowed=dialog
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0

; Look of the setup window.
WizardStyle=modern
WizardImageFile=wizard-164.bmp,wizard-246.bmp,wizard-328.bmp
WizardSmallImageFile=wizard-small-55.bmp,wizard-small-83.bmp,wizard-small-110.bmp
SetupIconFile=icon.ico
UninstallDisplayIcon={app}\{#MyAppExeName}
UninstallDisplayName={#MyAppName}
LicenseFile=..\LICENSE
DisableWelcomePage=no
DisableReadyPage=no
ShowLanguageDialog=auto

; Output.
OutputDir=output
OutputBaseFilename=Toolless-Setup-{#MyAppVersion}
Compression=lzma2/ultra64
SolidCompression=yes

; A running Toolless is detected (same name as the single-instance lock in the app),
; the installer offers to close it and does not restart it automatically.
AppMutex=xyz.toolless.desktop
CloseApplications=yes
RestartApplications=no

[Languages]
Name: "german";  MessagesFile: "compiler:Languages\German.isl"
Name: "english"; MessagesFile: "compiler:Default.isl"

[CustomMessages]
german.RemoveData=Sollen auch deine gespeicherten Toolless-Daten (Einstellungen, Notizen, Zwischenablage, Verlauf) gelöscht werden?%n%nWähle "Nein", wenn du Toolless später erneut installieren willst.
english.RemoveData=Do you also want to delete your saved Toolless data (settings, notes, clipboard, history)?%n%nChoose "No" if you plan to install Toolless again later.
german.ReadmeLink=Projektseite auf GitHub öffnen
english.ReadmeLink=Open the project page on GitHub

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "..\target\release\{#MyAppExeName}"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE";   DestDir: "{app}"; Flags: ignoreversion
Source: "..\README.md"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"
Name: "{autodesktop}\{#MyAppName}";  Filename: "{app}\{#MyAppExeName}"; Tasks: desktopicon

[Registry]
; Remove the autostart entry that Toolless itself may have created.
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueName: "{#MyAppName}"; ValueType: none; Flags: dontcreatekey uninsdeletevalue

[Run]
; Firewall-Freigabe für die Handy-App (nur bei Installation mit Administratorrechten).
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall delete rule name=""Toolless Sync"""; Flags: runhidden; Check: IsAdminInstallMode
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall add rule name=""Toolless Sync"" dir=in action=allow protocol=TCP localport=47800 remoteip=localsubnet,100.64.0.0/10"; Flags: runhidden; Check: IsAdminInstallMode
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall add rule name=""Toolless Sync"" dir=in action=allow protocol=UDP localport=47801 remoteip=localsubnet,100.64.0.0/10"; Flags: runhidden; Check: IsAdminInstallMode
Filename: "{app}\{#MyAppExeName}"; Description: "{cm:LaunchProgram,{#StringChange(MyAppName, '&', '&&')}}"; Flags: nowait postinstall skipifsilent
Filename: "{#MyAppURL}"; Description: "{cm:ReadmeLink}"; Flags: shellexec nowait postinstall skipifsilent unchecked

[UninstallRun]
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall delete rule name=""Toolless Sync"""; Flags: runhidden; RunOnceId: "RemoveFirewallRule"

[Code]
// On uninstall, ask whether the personal data folder should be removed as well.
procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  DataDir: String;
begin
  if CurUninstallStep = usPostUninstall then
  begin
    DataDir := ExpandConstant('{userappdata}\Toolless');
    if (not UninstallSilent) and DirExists(DataDir) then
      if MsgBox(CustomMessage('RemoveData'), mbConfirmation, MB_YESNO or MB_DEFBUTTON2) = IDYES then
        DelTree(DataDir, True, True, True);
  end;
end;
