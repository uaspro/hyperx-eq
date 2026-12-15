; Per-user installer: one page, no admin rights, opens the app when done.
; Build: cargo build --release --locked, then ISCC.exe installer\hyperx-eq.iss
; Output: target\installer\HyperX-EQ-Setup.exe

#define AppVersion ReadIni(SourcePath + "..\Cargo.toml", "package", "version")
#define RunKey "Software\Microsoft\Windows\CurrentVersion\Run"

[Setup]
AppId={{6E0B5C0B-6C0E-4E0B-9B1E-6B2F3C0A7D41}
AppName=HyperX EQ
AppVersion={#AppVersion}
AppVerName=HyperX EQ {#AppVersion}
AppPublisher=uaspro
AppPublisherURL=https://github.com/uaspro/hyperx-eq
VersionInfoVersion={#AppVersion}
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
; Same folder as scripts\install.ps1, so either one upgrades the other in place.
DefaultDirName={localappdata}\hyperx-eq
DisableWelcomePage=yes
DisableDirPage=yes
DisableProgramGroupPage=yes
DisableReadyPage=yes
DisableFinishedPage=yes
UsePreviousTasks=no
; PrepareToInstall closes the app itself, including a portable copy run from another folder.
CloseApplications=no
WizardStyle=modern dynamic
SetupIconFile=..\assets\hyperx-eq.ico
WizardSmallImageFile=wizard-small.png
WizardSmallImageFileDynamicDark=wizard-small.png
UninstallDisplayIcon={app}\hyperx-eq.exe
OutputDir=..\target\installer
OutputBaseFilename=HyperX-EQ-Setup
Compression=lzma2
SolidCompression=yes

[Messages]
; The task list is the only page, so its button installs.
ButtonNext=&Install
WizardSelectTasks=Install HyperX EQ
SelectTasksDesc=Equalizer, gain and lights for HyperX Cloud Alpha 2 Wireless.
SelectTasksLabel2=Click Install. The app opens when it is done.

[Tasks]
Name: startup; Description: "Start with Windows (recommended)"
Name: desktop; Description: "Add a desktop shortcut"; Flags: unchecked

[Files]
Source: "..\target\release\hyperx-eq.exe"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{userprograms}\HyperX EQ"; Filename: "{app}\hyperx-eq.exe"
Name: "{userdesktop}\HyperX EQ"; Filename: "{app}\hyperx-eq.exe"; Tasks: desktop

[Registry]
; Must match src\startup.rs, so the switch in the app shows and controls the same entry.
Root: HKCU; Subkey: "{#RunKey}"; ValueType: string; ValueName: "HyperXEQ"; ValueData: """{app}\hyperx-eq.exe"" --background"; Tasks: startup; Check: not KeepStartupOff
Root: HKCU; Subkey: "{#RunKey}"; ValueType: none; ValueName: "HyperXEQ"; Flags: deletevalue; Tasks: not startup

[Run]
Filename: "{app}\hyperx-eq.exe"; Flags: nowait; Check: not WizardSilent
Filename: "{app}\hyperx-eq.exe"; Parameters: "--background"; Flags: nowait; Check: WizardSilent

[UninstallDelete]
Type: files; Name: "{app}\hyperx-eq.log"
Type: files; Name: "{app}\hyperx-eq.log.old"
Type: dirifempty; Name: "{app}"

[Code]
const
  // Must match SINGLETON_MUTEX_NAME in src\startup.rs: the app holds it while it runs.
  AppMutex = 'Local\HyperXEQ_SingleInstance_v1';

var
  StartupChoiceLoaded, StartupOff: Boolean;

// Asks a running app to quit, so it finishes any headset write and removes its tray icon, then
// waits up to 5 seconds for it to exit. CloseApp handles whatever still runs after that.
procedure QuitApp(FromSetup: Boolean);
var
  Exe: String;
  Code, Waited: Integer;
begin
  if not CheckForMutexes(AppMutex) then
    Exit;
  Exe := ExpandConstant('{app}\hyperx-eq.exe');
  // Setup runs its own new copy, which also reaches an older version that has no --quit.
  if FromSetup then
  begin
    try
      ExtractTemporaryFile('hyperx-eq.exe');
      Exe := ExpandConstant('{tmp}\hyperx-eq.exe');
    except
      Log('Could not extract hyperx-eq.exe: ' + GetExceptionMessage);
    end;
  end;
  if not FileExists(Exe) then
    Exit;
  // No waiting on the command itself: if the app does not answer, this still ends after 5 seconds.
  if not Exec(Exe, '--quit', '', SW_HIDE, ewNoWait, Code) then
    Exit;
  Waited := 0;
  while CheckForMutexes(AppMutex) and (Waited < 5000) do
  begin
    Sleep(100);
    Waited := Waited + 100;
  end;
end;

// Fallback for app windows, an older version and an app that did not quit in time.
procedure CloseApp;
var
  Code: Integer;
begin
  // Ask first so the tray icon is removed cleanly, then make sure it is gone.
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/IM hyperx-eq.exe', '', SW_HIDE, ewWaitUntilTerminated, Code);
  if Code <> 128 then
  begin
    Sleep(1500);
    Exec(ExpandConstant('{sys}\taskkill.exe'), '/F /IM hyperx-eq.exe', '', SW_HIDE, ewWaitUntilTerminated, Code);
    Sleep(300);
  end;
end;

// An update keeps the startup choice made in the app.
function StartupTurnedOff: Boolean;
begin
  Result := FileExists(ExpandConstant('{app}\hyperx-eq.exe'))
    and not RegValueExists(HKCU, '{#RunKey}', 'HyperXEQ');
end;

function KeepStartupOff: Boolean;
begin
  Result := StartupOff;
end;

procedure CurPageChanged(CurPageID: Integer);
begin
  if (CurPageID = wpSelectTasks) and not StartupChoiceLoaded then
  begin
    StartupChoiceLoaded := True;
    if StartupTurnedOff then
      WizardSelectTasks('!startup');
  end;
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  // A silent update has no checkbox to read the choice from.
  StartupOff := WizardSilent and StartupTurnedOff;
  QuitApp(True);
  CloseApp;
  Result := '';
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usUninstall then
  begin
    QuitApp(False);
    CloseApp;
    RegDeleteValue(HKCU, '{#RunKey}', 'HyperXEQ');
  end;
end;
