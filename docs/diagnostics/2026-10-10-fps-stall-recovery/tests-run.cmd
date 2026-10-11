@echo off
call "C:\Program Files\Microsoft Visual Studio\2022\Community\VC\Auxiliary\Build\vcvars64.bat" >nul
if errorlevel 1 exit /b %errorlevel%
set "PATH=C:\Users\Administrator\.cargo\bin;%PATH%"
cd /d D:\projects\neardesk\nearDesk
set "TEMP=D:\projects\neardesk\nearDesk\target\fps-20261010\test-tmp"
set "TMP=D:\projects\neardesk\nearDesk\target\fps-20261010\test-tmp"
target\fps-20261010\tests.exe --test-threads=1
exit /b %errorlevel%
