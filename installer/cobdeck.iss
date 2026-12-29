; Inno Setup script for CobDeck (Windows x64).
;
;   powershell -ExecutionPolicy Bypass -File .\scripts\installer.ps1
;
; The installer is a thin wrapper around the single self-contained release
; executable: CobDeck needs no VC++ redistributable, .NET, WebView2, MinGW
; runtime DLLs, OpenSSH client or Nerd Font, because every import is a Windows
; system DLL and fonts, icons and the GPUI shader bytecode are embedded in the
; exe (see scripts/build.ps1 -Package and scripts/verify-portable.ps1).
;
; The version has one source: [workspace.package] version in Cargo.toml.
; scripts/installer.ps1 reads it and passes /DAppVersion; this script has no
; fallback literal, so a stale copy cannot drift from the crates. Pass
; /DAppNumericVersion to override just the version resource (which rejects a
; pre-release suffix); it defaults to AppVersion.

#ifndef AppVersion
  #error AppVersion is not defined. Build the installer with scripts\installer.ps1, which reads the version from Cargo.toml and passes /DAppVersion.
#endif

; VersionInfoVersion must be numeric (x.y.z[.w]), unlike AppVersion.
#ifndef AppNumericVersion
  #define AppNumericVersion AppVersion
#endif

#define AppName "CobDeck"
#define AppPublisher "CobDeck contributors"
#define AppExeName "cobdeck.exe"
#define AppSourceExeName "cobdeck.exe"
#define RepoRoot ".."

[Setup]
; One AppId for every release: a newer setup upgrades an existing install and
; reuses its directory instead of appearing as a second product.
AppId={{8F4C2E51-7A6D-4C1B-9E3A-5D2B6F0C7A19}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion}
AppPublisher={#AppPublisher}
VersionInfoVersion={#AppNumericVersion}
VersionInfoProductName={#AppName}
VersionInfoDescription={#AppName} {#AppVersion} Setup

; Per-user by default: %LOCALAPPDATA%\Programs\CobDeck, no elevation needed.
; "Install for all users" in the dialog switches {autopf} to Program Files.
DefaultDirName={autopf}\{#AppName}
DefaultGroupName={#AppName}
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
AllowNoIcons=yes

; CobDeck is Windows 10 x64 or newer (D3D11 + DirectWrite + GPUI); Windows 10
; 22H2 / Windows 11 is the supported baseline, 1809 is the tested floor.
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0.17763

; The product icon: setup.exe and the Programs-and-Features entry.
SetupIconFile={#RepoRoot}\apps\desktop\assets\icon.ico
UninstallDisplayIcon={app}\{#AppExeName}
UninstallDisplayName={#AppName}

OutputDir={#RepoRoot}\target\dist
OutputBaseFilename=CobDeck-Setup-{#AppVersion}-x64
Compression=lzma2/ultra64
SolidCompression=yes
WizardStyle=modern
SetupLogging=yes

; Upgrade over a running instance: Inno asks the app to close (files in use)
; and starts nothing again by itself.
CloseApplications=yes
RestartApplications=no

; These entries choose the language of Inno Setup's wizard, buttons and
; installer messages only. CobDeck reads its own language from settings.json;
; this selection neither seeds nor overrides the app's language.
[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"
Name: "chinesesimplified"; MessagesFile: "compiler:Languages\ChineseSimplified.isl"

[CustomMessages]
english.MissingDeps=CobDeck needs Windows 10 22H2 or Windows 11 x64, but these system components are missing:
chinesesimplified.MissingDeps=CobDeck 需要 Windows 10 22H2 或 Windows 11 x64，但缺少以下系统组件：
english.GitMissing=Git was not found on PATH.%n%nThe GIT panel needs git.exe; every other feature works without it. Install Git for Windows if you want it.
chinesesimplified.GitMissing=未在 PATH 中找到 Git。%n%nGIT 面板需要 git.exe，其它功能不受影响；需要时请安装 Git for Windows。
english.DeleteConfig=Also delete CobDeck settings, workspaces and logs?%n%n%1%n%nChoose No to keep them for a later reinstall.
chinesesimplified.DeleteConfig=是否同时删除 CobDeck 的设置、工作区和日志？%n%n%1%n%n选择“否”将保留这些数据，便于以后重新安装。

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
; The desktop pins this directory to the Cargo version, even for custom installer labels.
Source: "{#LocalServerDir}\cobdeck-server.exe"; DestDir: "{app}\server\local\{#LocalVersion}"; Flags: ignoreversion
Source: "{#LocalServerDir}\cobdeck-server.exe.sha256"; DestDir: "{app}\server\local\{#LocalVersion}"; Flags: ignoreversion
Source: "{#LocalServerDir}\conpty.dll"; DestDir: "{app}\server\local\{#LocalVersion}"; Flags: ignoreversion
Source: "{#LocalServerDir}\OpenConsole.exe"; DestDir: "{app}\server\local\{#LocalVersion}"; Flags: ignoreversion
; Remote server assets live in server\<target>\cobdeck-server beside the exe,
; matching apps/desktop/src/remote_server.rs. Each target is included only when
; the verified asset bundle contains it (installer.ps1 delivers the verified
; subset and warns about missing targets).
#if FileExists(AddBackslash(ServerAssetsDir) + "x86_64-unknown-linux-musl\cobdeck-server")
Source: "{#ServerAssetsDir}\x86_64-unknown-linux-musl\cobdeck-server"; DestDir: "{app}\server\x86_64-unknown-linux-musl"; Flags: ignoreversion
#endif
#if FileExists(AddBackslash(ServerAssetsDir) + "aarch64-unknown-linux-musl\cobdeck-server")
Source: "{#ServerAssetsDir}\aarch64-unknown-linux-musl\cobdeck-server"; DestDir: "{app}\server\aarch64-unknown-linux-musl"; Flags: ignoreversion
#endif
#if FileExists(AddBackslash(ServerAssetsDir) + "x86_64-apple-darwin\cobdeck-server")
Source: "{#ServerAssetsDir}\x86_64-apple-darwin\cobdeck-server"; DestDir: "{app}\server\x86_64-apple-darwin"; Flags: ignoreversion
#endif
#if FileExists(AddBackslash(ServerAssetsDir) + "aarch64-apple-darwin\cobdeck-server")
Source: "{#ServerAssetsDir}\aarch64-apple-darwin\cobdeck-server"; DestDir: "{app}\server\aarch64-apple-darwin"; Flags: ignoreversion
#endif
Source: "{#ReleaseDir}\{#AppSourceExeName}"; DestDir: "{app}"; DestName: "{#AppExeName}"; Flags: ignoreversion
; Vendored ConPTY host (Microsoft, MIT): portable-pty prefers it over the
; inbox host, which drops cursor moves made while a program hides the cursor.
Source: "{#RepoRoot}\vendor\conpty\1.25.261109001\x64\conpty.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#RepoRoot}\vendor\conpty\1.25.261109001\x64\OpenConsole.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#RepoRoot}\LICENSE"; DestDir: "{app}"; DestName: "LICENSE.txt"; Flags: ignoreversion
Source: "{#RepoRoot}\THIRD-PARTY-NOTICES.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#RepoRoot}\apps\desktop\resources\fonts\LICENSE"; DestDir: "{app}\LICENSES"; DestName: "CaskaydiaMono.txt"; Flags: ignoreversion
Source: "{#RepoRoot}\vendor\conpty\1.25.261109001\LICENSE"; DestDir: "{app}\LICENSES"; DestName: "conpty.txt"; Flags: ignoreversion
; The default build links libghostty-vt (MIT) statically, so its license ships
; with the binary.
Source: "{#RepoRoot}\vendor\libghostty-vt\1.0.1\x86_64-windows-gnu\LICENSE"; DestDir: "{app}\LICENSES"; DestName: "libghostty-vt.txt"; Flags: ignoreversion

[Icons]
Name: "{group}\{#AppName}"; Filename: "{app}\{#AppExeName}"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#AppExeName}"; Tasks: desktopicon

[Registry]
; Plain "cobdeck" (and "cobdeck.exe") from Win+R, cmd or PowerShell.
Root: HKA; Subkey: "Software\Microsoft\Windows\CurrentVersion\App Paths\{#AppExeName}"; ValueType: string; ValueName: ""; ValueData: "{app}\{#AppExeName}"; Flags: uninsdeletekey
Root: HKA; Subkey: "Software\Microsoft\Windows\CurrentVersion\App Paths\{#AppExeName}"; ValueType: string; ValueName: "Path"; ValueData: "{app}"

[Run]
Filename: "{app}\{#AppExeName}"; Description: "{cm:LaunchProgram,{#StringChange(AppName, '&', '&&')}}"; Flags: nowait postinstall skipifsilent

[Code]
const
  AppDataDir = 'cobdeck';

function SystemDllPresent(const FileName: String): Boolean;
begin
  // {sysnative} is System32 even when Setup runs as a 32-bit process, which is
  // where a 64-bit app resolves its imports; {sys} covers 32-bit Windows and
  // the 32-bit copies Windows keeps in SysWOW64.
  Result := FileExists(ExpandConstant('{sysnative}\' + FileName)) or
            FileExists(ExpandConstant('{sys}\' + FileName));
end;

function GitOnPath(): Boolean;
var
  Code: Integer;
begin
  Result := Exec('where.exe', 'git.exe', '', SW_HIDE, ewWaitUntilTerminated, Code) and (Code = 0);
end;

// Windows 10 22H2 and Windows 11 ship every DLL below; a stripped or very old
// image does not, and CobDeck would then fail to create its window. Say which
// one is missing instead of dying at first launch. icuuc.dll is a hard import
// of the 64-bit exe (see scripts/verify-portable.ps1), so it is checked too.
function InitializeSetup(): Boolean;
var
  Missing: String;
begin
  Missing := '';
  if not SystemDllPresent('d3d11.dll') then
    Missing := Missing + '  Direct3D 11 (d3d11.dll)' + #13#10;
  if not SystemDllPresent('d3dcompiler_47.dll') then
    Missing := Missing + '  Direct3D shader compiler (d3dcompiler_47.dll)' + #13#10;
  if not SystemDllPresent('dwrite.dll') then
    Missing := Missing + '  DirectWrite (dwrite.dll)' + #13#10;
  if not SystemDllPresent('icuuc.dll') then
    Missing := Missing + '  ICU (icuuc.dll)' + #13#10;

  if Missing <> '' then
  begin
    MsgBox(ExpandConstant('{cm:MissingDeps}') + #13#10#13#10 + Missing,
      mbCriticalError, MB_OK);
    Result := False;
  end
  else
    Result := True;
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep = ssPostInstall then
    if (not WizardSilent()) and (not GitOnPath()) then
      MsgBox(ExpandConstant('{cm:GitMissing}'), mbInformation, MB_OK);
end;

// Uninstalling keeps the state directory beside the executable and
// %APPDATA%\cobdeck (settings, workspaces, SSH sessions) / %LOCALAPPDATA%\cobdeck
// (logs) unless the user explicitly asks for deletion.
procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  PortableDir: String;
  DataDirs: String;
begin
  if CurUninstallStep = usPostUninstall then
  begin
    PortableDir := ExpandConstant('{app}') + '\.cobdeck';
    DataDirs := PortableDir + #13#10 +
                ExpandConstant('{userappdata}') + '\' + AppDataDir + #13#10 +
                ExpandConstant('{localappdata}') + '\' + AppDataDir;
    if DirExists(PortableDir) or
       DirExists(ExpandConstant('{userappdata}') + '\' + AppDataDir) or
       DirExists(ExpandConstant('{localappdata}') + '\' + AppDataDir) then
      if SuppressibleMsgBox(FmtMessage(ExpandConstant('{cm:DeleteConfig}'), [DataDirs]),
           mbConfirmation, MB_YESNO, IDNO) = IDYES then
      begin
        DelTree(PortableDir, True, True, True);
        DelTree(ExpandConstant('{userappdata}') + '\' + AppDataDir, True, True, True);
        DelTree(ExpandConstant('{localappdata}') + '\' + AppDataDir, True, True, True);
      end;
  end;
end;
