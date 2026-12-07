# Create the portable ZIP. Usage: .\packaging\windows\package-portable.ps1 -BinDir target\x86_64-pc-windows-msvc\release -Arch x64
param([string]$BinDir = "target\release", [string]$Arch = "x64")
$ErrorActionPreference = "Stop"
$version = (Select-String -Path Cargo.toml -Pattern '^version = "(.+)"' | Select-Object -First 1).Matches[0].Groups[1].Value
$stage = Join-Path $env:TEMP "thunder-share-$version-windows-$Arch"
Remove-Item -Recurse -Force $stage -ErrorAction SilentlyContinue
New-Item -ItemType Directory $stage | Out-Null
Copy-Item "$BinDir\tshare-gui.exe", README.md, packaging\windows\firewall.cmd $stage
New-Item -ItemType Directory dist -Force | Out-Null
Compress-Archive -Path "$stage\*" -DestinationPath "dist\thunder-share-$version-windows-$Arch.zip" -Force
Write-Host "dist\thunder-share-$version-windows-$Arch.zip"
