; Inno Setup 6 script for Thunder Share (per-machine install, adds firewall rules).
; Build: iscc /DVersion=0.1.0 /DBinDir=..\..\target\x86_64-pc-windows-msvc\release packaging\windows\thunder-share.iss

#ifndef Version
  #define Version "0.1.0"
#endif
#ifndef BinDir
  #define BinDir "..\..\target\release"
#endif
#ifndef Arch
  #define Arch "x64compatible"
#endif

[Setup]
AppId={{6E3C1B6A-2F7D-4C1E-9B7A-5D1F0C9A8E21}
AppName=Thunder Share
AppVersion={#Version}
AppPublisher=thunder-share project
DefaultDirName={autopf}\Thunder Share
DefaultGroupName=Thunder Share
DisableProgramGroupPage=yes
OutputDir=..\..\dist
OutputBaseFilename=ThunderShare-{#Version}-setup
Compression=lzma2
SolidCompression=yes
ArchitecturesAllowed={#Arch}
ArchitecturesInstallIn64BitMode={#Arch}
PrivilegesRequired=admin
MinVersion=10.0
UninstallDisplayIcon={app}\tshare-gui.exe
SetupIconFile=..\..\crates\tshare-gui\windows\app.ico
WizardStyle=modern
VersionInfoVersion={#Version}

[Files]
Source: "{#BinDir}\tshare-gui.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\README.md"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{group}\Thunder Share"; Filename: "{app}\tshare-gui.exe"
Name: "{autodesktop}\Thunder Share"; Filename: "{app}\tshare-gui.exe"; Tasks: desktopicon

[Tasks]
Name: "desktopicon"; Description: "Create a desktop shortcut"; Flags: unchecked

[Run]
; Allow inbound TCP 47100 (transfers) and UDP 47101 (discovery) for the app only.
; Delete rules of the same name first, so upgrades and reinstalls never add duplicates
; (netsh fails harmlessly when there is nothing to delete; Inno ignores that exit code).
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall delete rule name=""Thunder Share (TCP)"""; Flags: runhidden
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall delete rule name=""Thunder Share (UDP)"""; Flags: runhidden
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall add rule name=""Thunder Share (TCP)"" dir=in action=allow program=""{app}\tshare-gui.exe"" protocol=TCP localport=47100 profile=any"; Flags: runhidden
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall add rule name=""Thunder Share (UDP)"" dir=in action=allow program=""{app}\tshare-gui.exe"" protocol=UDP localport=47101 profile=any"; Flags: runhidden
Filename: "{app}\tshare-gui.exe"; Description: "Launch Thunder Share"; Flags: nowait postinstall skipifsilent

[UninstallRun]
; Remove the rules added above (and any app-created rules with the same name).
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall delete rule name=""Thunder Share (TCP)"""; Flags: runhidden; RunOnceId: "fw1"
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall delete rule name=""Thunder Share (UDP)"""; Flags: runhidden; RunOnceId: "fw2"
