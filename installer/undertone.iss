; Used by release.ps1, needs Inno Setup 6.
#define Version GetStringFileInfo("..\target\release\undertone.exe", "ProductVersion")

[Setup]
; Never change this: it is how a new version finds the old one.
AppId={{7E0C4B52-3C0D-4E0B-9B43-5D1B7F3A2C61}
AppName=Undertone
AppVersion={#Version}
AppVerName=Undertone {#Version}
; For the current user only, so it needs no administrator.
PrivilegesRequired=lowest
DefaultDirName={localappdata}\Programs\Undertone
DisableProgramGroupPage=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0.17763
; Held by the app while it runs, see only_instance in ui.rs.
AppMutex=Local\undertone
OutputDir=..\target\installer
OutputBaseFilename=Undertone-Setup-{#Version}
SetupIconFile=..\assets\undertone.ico
UninstallDisplayIcon={app}\undertone.exe
WizardStyle=modern
Compression=lzma2

[Files]
Source: "..\target\release\undertone.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; DestName: "LICENSE.txt"; Flags: ignoreversion
Source: "..\THIRD-PARTY-NOTICES.txt"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{userprograms}\Undertone"; Filename: "{app}\undertone.exe"

[Run]
Filename: "{app}\undertone.exe"; Description: "Start Undertone"; Flags: nowait postinstall skipifsilent

[UninstallDelete]
Type: filesandordirs; Name: "{localappdata}\undertone\webview"
Type: dirifempty; Name: "{localappdata}\undertone"

[Code]
procedure CurUninstallStepChanged(Step: TUninstallStep);
var
  Command: String;
begin
  if Step <> usPostUninstall then
    exit;
  { Start with Windows, if it was for this copy. }
  if RegQueryStringValue(HKCU, 'Software\Microsoft\Windows\CurrentVersion\Run', 'Undertone', Command)
    and (Pos(Lowercase(ExpandConstant('{app}\')), Lowercase(Command)) > 0) then
  begin
    RegDeleteValue(HKCU, 'Software\Microsoft\Windows\CurrentVersion\Run', 'Undertone');
    RegDeleteValue(HKCU, 'Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run', 'Undertone');
  end;
  if DirExists(ExpandConstant('{userappdata}\undertone'))
    and (SuppressibleMsgBox('Also delete your settings, words and history?', mbConfirmation, MB_YESNO or MB_DEFBUTTON2, IDNO) = IDYES) then
    DelTree(ExpandConstant('{userappdata}\undertone'), True, True, True);
end;
