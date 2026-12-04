; Portlight agent for Windows: its installer (M9, 20/11/2026). Inno Setup 7 (free), built by
; scripts/build-windows.ps1 after the agent:
;   ISCC /DAppVersion=0.1.0 packaging\windows\portlight-agent.iss   ->   out\windows\Portlight-Agent-0.1.0-Setup.exe
; Installs the service (PortlightAgent, as SYSTEM, automatic start), lets the agent through the Windows
; firewall, and shows the link that adds the computer to the tailnet (as "portlight-agent sign-in" does).
; An update stops the service, replaces the files and starts it again: the computer stays in the tailnet.
; Removing it asks whether the computer should also leave the tailnet (silent: it stays, as with apt remove).
; Not signed (no paid certificate): Windows SmartScreen asks once ("More info", "Run anyway").

#ifndef AppVersion
  #define AppVersion "0.1.0"
#endif
#define Here AddBackslash(SourcePath)
#define Root Here + "..\.."
#define Out Root + "\out\windows"

[Setup]
AppId={{8922C27E-FEFD-44B4-810C-2CB3B03E25AC}
AppName=Portlight agent
AppVersion={#AppVersion}
AppVerName=Portlight agent {#AppVersion}
AppPublisher=the mechanic
AppPublisherURL=https://themechanic.store
AppCopyright=Copyright (C) 2026 the mechanic
VersionInfoVersion={#AppVersion}
VersionInfoCompany=the mechanic
VersionInfoDescription=Portlight agent setup
VersionInfoProductName=Portlight agent
DefaultDirName={autopf}\Portlight Agent
DisableProgramGroupPage=yes
PrivilegesRequired=admin
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
; Windows 11 24H2 (26100) and later: what Microsoft still supports; 25H2, where it is tested, is 24H2 with an
; enablement package (his choice, 02/12/2026: «24H2 και μετά»; Windows 10 no longer, Microsoft left it).
MinVersion=10.0.26100
OutputDir={#Out}
OutputBaseFilename=Portlight-Agent-{#AppVersion}-Setup
SetupIconFile={#Root}\app\windows\runner\resources\app_icon.ico
UninstallDisplayIcon={app}\portlight.ico
UninstallDisplayName=Portlight agent
WizardStyle=modern
; The Portlight logo in place of Inno Setup's own pictures (made from packaging/linux/icons/512.png).
WizardImageFile={#Here}wizard-side.png,{#Here}wizard-side@2x.png
WizardSmallImageFile={#Here}wizard-small.png,{#Here}wizard-small@2x.png
Compression=lzma2/ultra64
SolidCompression=yes
; The service is stopped and started by the code below, not by the Restart Manager.
CloseApplications=no

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

; His mark at the bottom left of every page (his «Ναι, βάλ' τη», 29/11/2026); the file is UTF-8 with a BOM for the dot.
[Messages]
BeveledLabel=HOME LAB · by the mechanic

[Files]
Source: "{#Out}\portlight-agent.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Out}\pltsnet.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Root}\app\windows\runner\resources\app_icon.ico"; DestDir: "{app}"; DestName: "portlight.ico"; Flags: ignoreversion

[Code]
const
  ServiceName = 'PortlightAgent';
  RuleName = 'Portlight agent';

var
  HadService: Boolean;
  RemoveData: Boolean;
  SignInPage: TWizardPage;
  StatusText: TNewStaticText;
  LinkEdit: TNewEdit;
  OpenButton: TNewButton;
  SignInUrl: String;

{ A program run hidden, waited for; its exit code, or -1 when it could not start. }
function Run(const FileName, Params: String): Integer;
var
  Code: Integer;
begin
  if not Exec(FileName, Params, '', SW_HIDE, ewWaitUntilTerminated, Code) then
    Code := -1;
  Result := Code;
end;

function ServiceExists: Boolean;
begin
  Result := Run(ExpandConstant('{sys}\sc.exe'), 'query ' + ServiceName) = 0;
end;

procedure StopService;
begin
  { "net stop" returns once the service has stopped. }
  Run(ExpandConstant('{sys}\net.exe'), 'stop ' + ServiceName);
end;

procedure FirewallRule(const Add: Boolean);
var
  Exe: String;
begin
  Exe := ExpandConstant('{app}\portlight-agent.exe');
  Run(ExpandConstant('{sys}\netsh.exe'), 'advfirewall firewall delete rule name="' + RuleName + '" program="' + Exe + '"');
  if Add then
    Run(ExpandConstant('{sys}\netsh.exe'), 'advfirewall firewall add rule name="' + RuleName +
      '" dir=in action=allow program="' + Exe + '" enable=yes profile=any');
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  Result := '';
  HadService := ServiceExists;
  if HadService then
    StopService;
end;

{ A string value of status.json (written by the service; no escapes in what it holds). }
function JsonText(const Json, Key: String): String;
var
  P: Integer;
  Rest: String;
begin
  Result := '';
  P := Pos('"' + Key + '":"', Json);
  if P = 0 then
    Exit;
  Rest := Copy(Json, P + Length(Key) + 4, MaxInt);
  P := Pos('"', Rest);
  if P > 0 then
    Result := Copy(Rest, 1, P - 1);
end;

{ What the service says, waiting up to 20 seconds as "portlight-agent sign-in" does. }
procedure ReadStatus;
var
  Raw: AnsiString;
  Json, State: String;
  Tries: Integer;
begin
  SignInUrl := '';
  for Tries := 1 to 67 do
  begin
    if LoadStringFromFile(ExpandConstant('{commonappdata}\Portlight\agent\status.json'), Raw) then
    begin
      Json := String(Raw);
      State := JsonText(Json, 'state');
      if State = 'Running' then
      begin
        StatusText.Caption := 'This computer is in your tailnet as ' + JsonText(Json, 'name') +
          '. The Portlight app on your other devices can reach it now.';
        Exit;
      end;
      if State = 'NeedsLogin' then
      begin
        SignInUrl := JsonText(Json, 'url');
        StatusText.Caption := 'One step left: to add this computer to your tailnet, open this link on any ' +
          'device and sign in to Tailscale.';
        LinkEdit.Text := SignInUrl;
        LinkEdit.Visible := True;
        OpenButton.Visible := True;
        Exit;
      end;
    end;
    Sleep(300);
  end;
  StatusText.Caption := 'The agent is still starting. For the link later, run "portlight-agent sign-in" ' +
    'as administrator in ' + ExpandConstant('{app}') + '.';
end;

procedure OpenSignIn(Sender: TObject);
var
  Code: Integer;
begin
  { In the user's own browser, not as administrator. }
  ShellExecAsOriginalUser('open', SignInUrl, '', '', SW_SHOWNORMAL, ewNoWait, Code);
end;

procedure InitializeWizard;
begin
  SignInPage := CreateCustomPage(wpInstalling, 'Add this computer to your tailnet',
    'Portlight reaches this computer through your tailnet (Tailscale is built in).');
  StatusText := TNewStaticText.Create(SignInPage);
  StatusText.Parent := SignInPage.Surface;
  StatusText.AutoSize := False;
  StatusText.WordWrap := True;
  StatusText.Width := SignInPage.SurfaceWidth;
  StatusText.Height := ScaleY(52);
  StatusText.Caption := 'Starting the agent...';
  LinkEdit := TNewEdit.Create(SignInPage);
  LinkEdit.Parent := SignInPage.Surface;
  LinkEdit.ReadOnly := True;
  LinkEdit.Top := StatusText.Top + StatusText.Height + ScaleY(8);
  LinkEdit.Width := SignInPage.SurfaceWidth;
  LinkEdit.Visible := False;
  OpenButton := TNewButton.Create(SignInPage);
  OpenButton.Parent := SignInPage.Surface;
  OpenButton.Caption := 'Open the sign-in page';
  OpenButton.Top := LinkEdit.Top + LinkEdit.Height + ScaleY(10);
  OpenButton.Width := ScaleX(180);
  OpenButton.Height := ScaleY(28);
  OpenButton.OnClick := @OpenSignIn;
  OpenButton.Visible := False;
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep = ssPostInstall then
  begin
    FirewallRule(True);
    if HadService then
      Run(ExpandConstant('{sys}\net.exe'), 'start ' + ServiceName)
    else
      Run(ExpandConstant('{app}\portlight-agent.exe'), 'install');
    ReadStatus;
  end;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usUninstall then
  begin
    { Asked after Windows' own "Are you sure" (a silent removal keeps them, as apt remove does). }
    RemoveData := False;
    if not UninstallSilent then
      RemoveData := MsgBox('Also take this computer out of your tailnet and delete the agent''s data?' + #13#10#13#10 +
        'Choose No to keep them for a later install: the computer then stays in your tailnet, offline.',
        mbConfirmation, MB_YESNO or MB_DEFBUTTON2) = IDYES;
    if RemoveData then
      Run(ExpandConstant('{app}\portlight-agent.exe'), 'sign-out');
    StopService;
    Run(ExpandConstant('{app}\portlight-agent.exe'), 'uninstall');
    FirewallRule(False);
  end;
  if (CurUninstallStep = usPostUninstall) and RemoveData then
  begin
    DelTree(ExpandConstant('{commonappdata}\Portlight\agent'), True, True, True);
    RemoveDir(ExpandConstant('{commonappdata}\Portlight'));
  end;
end;
