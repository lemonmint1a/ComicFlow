; ComicFlow Inno Setup script.
; Build with tools/build.ps1, or directly:
;   ISCC.exe /DAppVersion=1.1.8 /DSourceDir=..\dist\ComicFlow /DOutputDir=..\dist installer.iss

#ifndef AppVersion
  #define AppVersion "1.1.8"
#endif
#ifndef SourceDir
  #define SourceDir "dist\ComicFlow"
#endif
#ifndef OutputDir
  #define OutputDir "dist"
#endif

#define AppName "ComicFlow"
#define AppPublisher "ComicFlow"
#define AppExe "comicflow.exe"
#define AppId "{{8F7C0E1E-2B0E-4C4A-9B3D-6F5D1E7A2C11}"

[Setup]
AppId={#AppId}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion}
AppPublisher={#AppPublisher}
DefaultDirName={localappdata}\Programs\ComicFlow
DefaultGroupName={#AppName}
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
OutputDir={#OutputDir}
OutputBaseFilename=ComicFlow-Setup-{#AppVersion}
Compression=lzma2/ultra64
SolidCompression=yes
WizardStyle=modern
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
SetupIconFile=crates\comicflow-app\assets\icon.ico
UninstallDisplayIcon={app}\{#AppExe}
CloseApplications=yes
RestartApplications=no

[Languages]
Name: "korean"; MessagesFile: "compiler:Languages\Korean.isl"
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "바탕 화면 아이콘 만들기"; GroupDescription: "추가 아이콘:"
Name: "shellmenu"; Description: "탐색기 우클릭 메뉴에 'ComicFlow로 열기' 등록"; GroupDescription: "Windows 통합:"; Flags: checkedonce

[Files]
Source: "{#SourceDir}\{#AppExe}"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\README.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\LICENSE-MIT"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\LICENSE-APACHE"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\THIRD_PARTY_NOTICES.txt"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\SOURCE-OFFER.txt"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\licenses\LGPL-2.1.txt"; DestDir: "{app}\licenses"; Flags: ignoreversion
Source: "{#SourceDir}\pdfium.dll"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{group}\{#AppName}"; Filename: "{app}\{#AppExe}"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#AppExe}"; Tasks: desktopicon

[Run]
Filename: "{app}\{#AppExe}"; Parameters: "--register-shell"; Flags: runhidden waituntilterminated; Tasks: shellmenu
; Default Apps registration is independent of the optional Explorer context
; menu task: unchecking "shellmenu" must not hide ComicFlow from Open With.
Filename: "{app}\{#AppExe}"; Parameters: "--register-defaults"; Flags: runhidden waituntilterminated
; --register-shell already refreshes its own entries; only an upgrade without
; the shell task needs an explicit refresh.
Filename: "{app}\{#AppExe}"; Parameters: "--refresh-shell"; Flags: runhidden waituntilterminated; Tasks: not shellmenu
Filename: "{app}\{#AppExe}"; Description: "{cm:LaunchProgram,{#AppName}}"; Flags: nowait postinstall skipifsilent runasoriginaluser

[UninstallRun]
Filename: "{app}\{#AppExe}"; Parameters: "--unregister-shell"; Flags: runhidden waituntilterminated; RunOnceId: "RemoveComicFlowShellMenu"
Filename: "{app}\{#AppExe}"; Parameters: "--unregister-defaults"; Flags: runhidden waituntilterminated; RunOnceId: "RemoveComicFlowDefaults"
