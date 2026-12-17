@echo off
setlocal
call "%~dp0..\set-dev-temp.cmd" || exit /b 1
python.exe -I -B "%~dp0opensky.py" || exit /b 1
set "fx=%SystemRoot%\Microsoft.NET\Framework64\v4.0.30319"
set "meta=%SystemRoot%\System32\WinMetadata"
set "name=NearDesk-Desktop"
rem A console subsystem worker opens Windows Terminal before Main can run.
set "target=winexe"
set "test="
if /i "%~1"=="--test-rows" (
  set "name=NearDesk-RowTest"
  set "target=exe"
  set test=/main:RowTest /r:System.Windows.Forms.dll "%~dp0RowTest.cs"
)
"%fx%\csc.exe" /nologo /target:%target% /codepage:65001 /platform:x64 /optimize+ /warnaserror+ /out:"%TEMP%\%name%.exe" %test% ^
  /r:System.Web.Extensions.dll /r:System.Drawing.dll /r:Microsoft.CSharp.dll ^
  /r:"%fx%\WPF\UIAutomationClient.dll" /r:"%fx%\WPF\UIAutomationTypes.dll" /r:"%fx%\WPF\WindowsBase.dll" ^
  /r:"%fx%\System.Runtime.dll" /r:"%fx%\System.Runtime.WindowsRuntime.dll" /r:"%fx%\System.Runtime.InteropServices.WindowsRuntime.dll" ^
  /r:"%meta%\Windows.Foundation.winmd" /r:"%meta%\Windows.Media.winmd" /r:"%meta%\Windows.Globalization.winmd" ^
  /r:"%meta%\Windows.Storage.winmd" /r:"%meta%\Windows.Graphics.winmd" ^
  /resource:"%TEMP%\opensky\LICENSE",OpenSky.LICENSE "%TEMP%\opensky\OpenSkyWindows.cs" ^
  "%~dp0OpenSkyControls.cs" "%~dp0Foreground.cs" ^
  "%~dp0Session.cs" "%~dp0Desktop.cs" "%~dp0Rows.cs" "%~dp0Vision.cs" "%~dp0OpenSky.cs"
if errorlevel 1 exit /b 1
if defined test "%TEMP%\%name%.exe" "%~2"
exit /b %errorlevel%
