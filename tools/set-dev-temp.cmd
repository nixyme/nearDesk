@echo off
rem Called before the toolchain, inside the caller's process-local environment.
for %%I in ("%~dp0..\target\tmp") do set "TMPDIR=%%~fI"
if /i "%~d0"=="C:" set "TMPDIR=D:\projects\neardesk\nearDesk\target\tmp"
if not exist "%TMPDIR%\." mkdir "%TMPDIR%"
if not exist "%TMPDIR%\." exit /b 1
set "TEMP=%TMPDIR%"
set "TMP=%TMPDIR%"
exit /b 0
