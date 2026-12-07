@echo off
rem Portable build: allow Thunder Share through Windows Firewall (run once as Administrator:
rem right-click firewall.cmd, "Run as administrator"). Safe to run again; old rules are replaced.
setlocal
net session >nul 2>&1
if errorlevel 1 (
  echo This script needs administrator rights to change Windows Firewall rules.
  echo Right-click firewall.cmd and choose "Run as administrator".
  echo.
  pause
  exit /b 1
)
set "APP=%~dp0tshare-gui.exe"
netsh advfirewall firewall delete rule name="Thunder Share (TCP)" >nul 2>&1
netsh advfirewall firewall delete rule name="Thunder Share (UDP)" >nul 2>&1
netsh advfirewall firewall add rule name="Thunder Share (TCP)" dir=in action=allow program="%APP%" protocol=TCP localport=47100 profile=any
if errorlevel 1 goto failed
netsh advfirewall firewall add rule name="Thunder Share (UDP)" dir=in action=allow program="%APP%" protocol=UDP localport=47101 profile=any
if errorlevel 1 goto failed
echo.
echo Done: Thunder Share may now receive transfers (TCP 47100) and discovery (UDP 47101).
echo.
pause
exit /b 0
:failed
echo.
echo Could not add the firewall rules. A managed policy may prevent local rules.
echo.
pause
exit /b 1
