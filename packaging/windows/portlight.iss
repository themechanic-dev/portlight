; Portlight for Windows: the app's installer (M9, 20/11/2026). Inno Setup 7 (free), built by
; scripts/build-windows.ps1 after the app:
;   ISCC /DAppVersion=0.1.0 packaging\windows\portlight.iss   ->   out\windows\Portlight-0.1.0-Setup.exe
; For every user of the computer (Program Files), once as administrator. It also lets Portlight through the
; Windows firewall: Tailscale is built into the app, and without the rule Windows asks the first time.
; Not signed (no paid certificate): Windows SmartScreen asks once ("More info", "Run anyway").

#ifndef AppVersion
  #define AppVersion "0.1.0"
#endif
#define Here AddBackslash(SourcePath)
#define Root Here + "..\.."
#define Release Root + "\app\build\windows\x64\runner\Release"

[Setup]
AppId={{53ECEA38-996F-4AAC-A718-4C14EAD0D2DC}
AppName=Portlight
AppVersion={#AppVersion}
AppVerName=Portlight {#AppVersion}
AppPublisher=the mechanic
AppPublisherURL=https://themechanic.store
AppCopyright=Copyright (C) 2026 the mechanic
VersionInfoVersion={#AppVersion}
VersionInfoCompany=the mechanic
VersionInfoDescription=Portlight setup
VersionInfoProductName=Portlight
DefaultDirName={autopf}\Portlight
DisableProgramGroupPage=yes
PrivilegesRequired=admin
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
; Windows 11 24H2 (26100) and later: what Microsoft still supports; 25H2, where it is tested, is 24H2 with an
; enablement package (his choice, 02/12/2026: «24H2 και μετά»; Windows 10 no longer, Microsoft left it).
MinVersion=10.0.26100
OutputDir={#Root}\out\windows
OutputBaseFilename=Portlight-{#AppVersion}-Setup
SetupIconFile={#Root}\app\windows\runner\resources\app_icon.ico
UninstallDisplayIcon={app}\portlight.exe
UninstallDisplayName=Portlight
WizardStyle=modern
; The Portlight logo in place of Inno Setup's own pictures (made from packaging/linux/icons/512.png).
WizardImageFile={#Here}wizard-side.png,{#Here}wizard-side@2x.png
WizardSmallImageFile={#Here}wizard-small.png,{#Here}wizard-small@2x.png
Compression=lzma2/ultra64
SolidCompression=yes
; An update closes a running Portlight first.
CloseApplications=yes
RestartApplications=no
; The uninstaller deletes the settings of the user who removes it, when asked to ([Code]): meant, not a mistake.
UsedUserAreasWarning=no

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

; His mark at the bottom left of every page (his «Ναι, βάλ' τη», 29/11/2026); the file is UTF-8 with a BOM for the dot.
[Messages]
BeveledLabel=HOME LAB · by the mechanic

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#Release}\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
Name: "{autoprograms}\Portlight"; Filename: "{app}\portlight.exe"
Name: "{autodesktop}\Portlight"; Filename: "{app}\portlight.exe"; Tasks: desktopicon

[Run]
; One rule for the app, also in place of a "Cancel" given to Windows' own question before (same name).
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall delete rule name=""Portlight"" program=""{app}\portlight.exe"""; Flags: runhidden; StatusMsg: "Letting Portlight through the Windows firewall..."
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall add rule name=""Portlight"" dir=in action=allow program=""{app}\portlight.exe"" enable=yes profile=any"; Flags: runhidden; StatusMsg: "Letting Portlight through the Windows firewall..."
; The updater (Phase 3, his choice of 21/11/2026): every 15 minutes as SYSTEM, it puts new versions in while
; Portlight is closed (no "Yes" needed). /F: an update replaces the task.
Filename: "{sys}\schtasks.exe"; Parameters: "/Create /F /TN ""Portlight Updater"" /RU SYSTEM /RL HIGHEST /SC MINUTE /MO 15 /TR ""\""{app}\portlight-update.exe\"""""; Flags: runhidden; StatusMsg: "Setting up automatic updates..."
; Its first round now, as the Linux timer does: otherwise the task's first round came 15 minutes later, and until
; then Settings said "Automatic updates are not set up on this computer" (Windows 10, 28/11/2026).
Filename: "{sys}\schtasks.exe"; Parameters: "/Run /TN ""Portlight Updater"""; Flags: runhidden; StatusMsg: "Setting up automatic updates..."
Filename: "{app}\portlight.exe"; Description: "{cm:LaunchProgram,Portlight}"; Flags: nowait postinstall skipifsilent runasoriginaluser

[UninstallDelete]
; The updater's state and log (its task goes with this program): left behind, a later install would read an
; old state, and nothing else ever removes them (29/11/2026, VM 300).
Type: filesandordirs; Name: "{commonappdata}\Portlight\update"
Type: dirifempty; Name: "{commonappdata}\Portlight"

[UninstallRun]
Filename: "{sys}\schtasks.exe"; Parameters: "/Delete /F /TN ""Portlight Updater"""; Flags: runhidden; RunOnceId: "updater"
; Whatever runs from this folder (Portlight, the portlight-mcp Claude started, the updater) is closed next:
; CloseApplications is Setup's only, and an uninstall with an app open leaves its files behind ("Some
; elements could not be removed", measured 2026-11-27 with Voice Console's installer). Asked to close first,
; so Portlight ends its connections; then ended.
Filename: "{sys}\WindowsPowerShell\v1.0\powershell.exe"; \
  Parameters: "-NoProfile -ExecutionPolicy Bypass -Command ""$ours = {{ Get-CimInstance Win32_Process | Where-Object {{ $_.ExecutablePath -like '{app}\*' } }; & $ours | ForEach-Object {{ taskkill.exe /PID $_.ProcessId | Out-Null }; Start-Sleep -Seconds 4; & $ours | ForEach-Object {{ Stop-Process -Id $_.ProcessId -Force }"""; \
  Flags: runhidden waituntilterminated; RunOnceId: "close"
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall delete rule name=""Portlight"" program=""{app}\portlight.exe"""; Flags: runhidden; RunOnceId: "firewall"

[Code]
var
  LeaveTailnet: Boolean;

{ Portlight and whatever runs from its folder (portlight-mcp), closed as [UninstallRun] does, but before the
  sign-out: an open Portlight holds the same tailnet state. }
procedure CloseOurs;
var
  ResultCode: Integer;
begin
  Exec(ExpandConstant('{sys}\WindowsPowerShell\v1.0\powershell.exe'),
    '-NoProfile -ExecutionPolicy Bypass -Command "$ours = { Get-CimInstance Win32_Process | Where-Object { $_.ExecutablePath -like ''' +
    ExpandConstant('{app}') + '\*'' } }; & $ours | ForEach-Object { taskkill.exe /PID $_.ProcessId | Out-Null }; ' +
    'Start-Sleep -Seconds 4; & $ours | ForEach-Object { Stop-Process -Id $_.ProcessId -Force }"',
    '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
end;

{ His choice of 30/11/2026: the app's uninstaller asks about the tailnet as the agent's does. Removed while
  signed in, Portlight stayed in the tailnet, offline (29/11/2026, VM 300). }
procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  ResultCode: Integer;
begin
  if CurUninstallStep = usUninstall then
  begin
    { Asked after Windows' own "Are you sure"; a silent removal keeps them, as the agent's does. }
    LeaveTailnet := False;
    if not UninstallSilent then
      LeaveTailnet := MsgBox('Also take Portlight out of your tailnet and delete its settings on this computer?' + #13#10#13#10 +
        'Choose No to keep them for a later install: Portlight then stays in your tailnet, offline.',
        mbConfirmation, MB_YESNO or MB_DEFBUTTON2) = IDYES;
    if LeaveTailnet then
    begin
      CloseOurs;
      if not Exec(ExpandConstant('{app}\portlight.exe'), '--sign-out', '', SW_HIDE, ewWaitUntilTerminated, ResultCode)
        or (ResultCode <> 0) then
        MsgBox('Portlight could not leave your tailnet (is this computer online?). Its settings are deleted all the same.' + #13#10#13#10 +
          'To take it out of the tailnet, remove it in Tailscale''s admin console, under Machines.',
          mbInformation, MB_OK);
    end;
  end;
  if (CurUninstallStep = usPostUninstall) and LeaveTailnet then
  begin
    { Its device in the tailnet and the known computers; then the settings. Recordings are in Videos and stay. }
    DelTree(ExpandConstant('{localappdata}\Portlight'), True, True, True);
    DelTree(ExpandConstant('{userappdata}\Portlight'), True, True, True);
  end;
end;
