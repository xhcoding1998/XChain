; X链 (XChain) Windows Modern Installer Script (Inno Setup 6)
#define MyAppName "X链"
#define MyAppEnName "XChain"
#define MyAppVersion "1.0.0"
#define MyAppPublisher "XChain"
#define MyAppExeName "XChain.exe"

[Setup]
AppId={{B4E2A91F-6C3D-4F8B-9A21-7E5C4D108B29}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppVerName={#MyAppName} {#MyAppVersion}
AppPublisher={#MyAppPublisher}
DefaultDirName={autopf}\{#MyAppEnName}
; Automatically detect & overwrite existing installation directory (e.g. D:\Program\XChain)
UsePreviousAppDir=yes
UsePreviousPrivileges=yes
UsePreviousTasks=yes
DefaultGroupName={#MyAppName}
DisableWelcomePage=no
DisableReadyPage=yes
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
OutputDir=..\dist
OutputBaseFilename=XChain-Setup-{#MyAppVersion}-x64
SetupIconFile=..\assets\XChain.ico
UninstallDisplayIcon={app}\{#MyAppExeName}
UninstallDisplayName={#MyAppName} {#MyAppVersion}
Compression=lzma2/ultra64
SolidCompression=yes
WizardStyle=modern
WizardImageFile=..\assets\installer-sidebar.bmp
WizardSmallImageFile=..\assets\installer-small.bmp
WizardImageStretch=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
; Handled reliably in [Code] PrepareToInstall (force-kills tray GUI + mihomo.exe + elevated TUN!)
CloseApplications=no
RestartApplications=no

[Languages]
Name: "chinesesimp"; MessagesFile: "compiler:Default.isl"

[Messages]
SetupWindowTitle=安装 — %1
UninstallAppTitle=卸载 %1
UninstallAppFullTitle=卸载 %1
ButtonBack=< 上一步(&B)
ButtonNext=下一步(&N) >
ButtonInstall=立即安装(&I)
ButtonOK=确定
ButtonCancel=取消
ButtonYes=是(&Y)
ButtonYesToAll=全部是(&A)
ButtonNo=否(&N)
ButtonNoToAll=全部否(&O)
ButtonFinish=完成(&F)
ButtonBrowse=浏览(&R)...
ButtonWizardBrowse=更改目录(&R)...
ButtonNewFolder=新建文件夹(&M)
WelcomeLabel1=欢迎使用 [name] 安装向导
WelcomeLabel2=即将安装 [name/ver] 桌面客户端。%n%n若本机已安装旧版 X链，向导将自动关闭正在运行的旧进程并原位覆盖升级，完整保留您的订阅、节点与分流规则配置。
ClickNext=点击“下一步”继续，或点击“取消”退出安装向导。
WizardSelectDir=选择安装位置
SelectDirDesc=您想将 [name] 安装到哪里？
SelectDirLabel3=安装程序将把 [name] 安装到以下文件夹（检测到旧版时已自动定位到原安装目录进行覆盖升级）：
SelectDirBrowseLabel=点击“下一步”继续，或点击“更改目录”选择其他路径。
DiskSpaceMBLabel=至少需要 [mb] MB 可用磁盘空间。
WizardSelectTasks=选择附加选项
SelectTasksDesc=您希望执行哪些附加任务？
SelectTasksLabel2=勾选您需要的附加选项，然后点击“立即安装”：
WizardInstalling=正在安装
InstallingLabel=正在自动关闭旧进程并写入 [name] 文件，请稍候...
FinishedHeadingLabel=[name] 安装完成
FinishedLabelNoIcons=[name] 已成功安装到您的计算机。
FinishedLabel=[name] 已成功安装并覆盖升级完成。您可以立即启动客户端。
ClickFinish=点击“完成”退出安装向导。
RunEntryShellExec=立即启动 %1
ExitSetupTitle=退出安装
ExitSetupMessage=安装尚未完成，确定要退出吗？
ConfirmUninstall=确定要彻底卸载 %1 及其组件吗？%n（不会删除您已保存的订阅配置文件）
UninstallStatusLabel=正在关闭运行中的进程并卸载 %1，请稍候...
UninstalledAll=%1 已成功从您的计算机卸载。

[Tasks]
Name: "desktopicon"; Description: "创建桌面快捷方式"; GroupDescription: "快捷方式与启动项："; Flags: checkedonce
Name: "autostart"; Description: "开机自动启动 X链"; GroupDescription: "快捷方式与启动项："; Flags: unchecked

[Files]
Source: "..\target\release\XChain.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\target\release\mihomo.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\assets\XChain.ico"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; IconFilename: "{app}\XChain.ico"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; IconFilename: "{app}\XChain.ico"; Tasks: desktopicon

[Registry]
; Clean up legacy ClashFly autostart entry on upgrade
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueName: "ClashFly"; Flags: deletevalue
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "XChain"; ValueData: """{app}\{#MyAppExeName}"""; Flags: uninsdeletevalue; Tasks: autostart

[Run]
Filename: "{app}\{#MyAppExeName}"; Description: "立即启动 {#MyAppName}"; Flags: nowait postinstall skipifsilent

[Code]
function FindExistingInstallDir(): String;
var
  SubKey: String;
  Val: String;
begin
  Result := '';
  SubKey := 'Software\Microsoft\Windows\CurrentVersion\Uninstall\{B4E2A91F-6C3D-4F8B-9A21-7E5C4D108B29}_is1';
  // Check BOTH HKCU and HKLM (64-bit & 32-bit) so any prior install (e.g. D:\Program\XChain) is always found & overwritten!
  if RegQueryStringValue(HKCU, SubKey, 'InstallLocation', Val) and (Val <> '') then
    Result := RemoveBackslashUnlessRoot(Val)
  else if RegQueryStringValue(HKLM, SubKey, 'InstallLocation', Val) and (Val <> '') then
    Result := RemoveBackslashUnlessRoot(Val)
  else if RegQueryStringValue(HKLM64, SubKey, 'InstallLocation', Val) and (Val <> '') then
    Result := RemoveBackslashUnlessRoot(Val)
  else if RegQueryStringValue(HKCU, SubKey, 'Inno Setup: App Path', Val) and (Val <> '') then
    Result := RemoveBackslashUnlessRoot(Val)
  else if RegQueryStringValue(HKLM, SubKey, 'Inno Setup: App Path', Val) and (Val <> '') then
    Result := RemoveBackslashUnlessRoot(Val);
end;

procedure InitializeWizard();
var
  OldDir: String;
begin
  OldDir := FindExistingInstallDir();
  if OldDir <> '' then
  begin
    WizardForm.DirEdit.Text := OldDir;
  end;
end;

function IsProcessRunning(const ExeName: String): Boolean;
var
  ResultCode: Integer;
begin
  Result := False;
  if Exec(ExpandConstant('{cmd}'), '/C tasklist /FI "IMAGENAME eq ' + ExeName + '" /NH | find /I "' + ExeName + '" >nul', '', SW_HIDE, ewWaitUntilTerminated, ResultCode) then
  begin
    Result := (ResultCode = 0);
  end;
end;

procedure ClearSystemProxy();
begin
  // Prevent stranded Windows system proxy when force-closing running XChain/mihomo
  RegWriteDWordValue(HKCU, 'Software\Microsoft\Windows\CurrentVersion\Internet Settings', 'ProxyEnable', 0);
end;

procedure ForceCloseRunningApp();
var
  ResultCode: Integer;
  ErrCode: Integer;
  Retries: Integer;
begin
  // 1. Force-kill normal user instances (tray GUI + mihomo engine)
  Exec('taskkill.exe', '/F /T /IM XChain.exe', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Exec('taskkill.exe', '/F /T /IM mihomo.exe', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  ClearSystemProxy();
  Sleep(250);

  // 2. If still running (e.g. elevated TUN Admin mode), request UAC once to terminate cleanly!
  if IsProcessRunning('XChain.exe') or IsProcessRunning('mihomo.exe') then
  begin
    ShellExec('runas', ExpandConstant('{cmd}'), '/C taskkill /F /T /IM XChain.exe & taskkill /F /T /IM mihomo.exe', '', SW_HIDE, ewWaitUntilTerminated, ErrCode);
    ClearSystemProxy();
  end;

  // 3. Wait until Windows releases all .exe file locks before overwriting
  Retries := 0;
  while (Retries < 20) and (IsProcessRunning('XChain.exe') or IsProcessRunning('mihomo.exe')) do
  begin
    Sleep(150);
    Retries := Retries + 1;
  end;
  Sleep(200);
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  ForceCloseRunningApp();
  if IsProcessRunning('XChain.exe') or IsProcessRunning('mihomo.exe') then
  begin
    Result := '检测到 X链 或代理内核正以管理员权限运行且无法自动关闭，请先右键托盘图标选择「彻底退出」后重试。';
  end
  else
  begin
    Result := '';
  end;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usUninstall then
  begin
    ForceCloseRunningApp();
  end;
end;
