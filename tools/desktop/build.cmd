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
set "output=%TEMP%"
set "localArgs="
if /i "%~1"=="--local" set "name=OpenSky-Local"
if /i "%~1"=="--test-rows" if /i "%~2"=="--local" set "name=OpenSky-Local"
if /i "%~1"=="--test-web" if /i "%~3"=="--local" set "name=OpenSky-Local"
if "%name%"=="OpenSky-Local" set localArgs=/define:LOCAL_DESKTOP "%~dp0Local.cs"
if /i "%~1"=="--test-rows" (
  if defined localArgs (set "name=OpenSky-Local-RowTest") else set "name=NearDesk-RowTest"
  set "target=exe"
  set test=/main:RowTest /r:System.Windows.Forms.dll /r:"%fx%\WPF\UIAutomationProvider.dll" /r:"%fx%\WPF\PresentationCore.dll" /r:"%fx%\WPF\PresentationFramework.dll" /r:System.Xaml.dll "%~dp0DraftFixture.cs" "%~dp0RowTest.cs"
)
rem Optional isolated Chromium integration test. The specified directory contains
rem the net462 Core/WinForms DLLs and x64 WebView2Loader from Microsoft.Web.WebView2.
if /i "%~1"=="--test-web" (
  if not exist "%~f2\WebView2Loader.dll" exit /b 2
  set "output=%~f2"
  set "name=NearDesk-WebDraftTest"
  if defined localArgs set "name=OpenSky-Local-WebTest"
  rem Layered child HWNDs in the compositor fixture require a Windows 8+ manifest.
  set test=/main:WebDraftFixture /win32manifest:"%~dp0..\..\flutter\windows\runner\runner.exe.manifest" /r:System.Windows.Forms.dll /r:"%~f2\Microsoft.Web.WebView2.Core.dll" /r:"%~f2\Microsoft.Web.WebView2.WinForms.dll" "%~dp0WebDraftFixture.cs" "%~dp0FileDialogFixture.cs"
)
"%fx%\csc.exe" /nologo /target:%target% /codepage:65001 /platform:x64 /optimize+ /warnaserror+ /out:"%output%\%name%.exe" %test% %localArgs% ^
  /r:System.Web.Extensions.dll /r:System.Drawing.dll /r:Microsoft.CSharp.dll /r:Accessibility.dll ^
  /r:"%fx%\WPF\UIAutomationClient.dll" /r:"%fx%\WPF\UIAutomationTypes.dll" /r:"%fx%\WPF\WindowsBase.dll" ^
  /r:"%fx%\System.Runtime.dll" /r:"%fx%\System.Runtime.WindowsRuntime.dll" /r:"%fx%\System.Runtime.InteropServices.WindowsRuntime.dll" ^
  /r:"%meta%\Windows.Foundation.winmd" /r:"%meta%\Windows.Media.winmd" /r:"%meta%\Windows.Globalization.winmd" ^
  /r:"%meta%\Windows.Storage.winmd" /r:"%meta%\Windows.Graphics.winmd" ^
  /resource:"%TEMP%\opensky\LICENSE",OpenSky.LICENSE "%TEMP%\opensky\OpenSkyWindows.cs" ^
  "%~dp0OpenSkyControls.cs" "%~dp0Foreground.cs" "%~dp0Draft.cs" "%~dp0WebDraft.cs" "%~dp0AccessibleDraft.cs" "%~dp0Hover.cs" "%~dp0FilePicker.cs" ^
  "%~dp0Session.cs" "%~dp0Desktop.cs" "%~dp0Rows.cs" "%~dp0Vision.cs" "%~dp0Region.cs" "%~dp0OpenSky.cs"
if errorlevel 1 exit /b 1
if defined test "%output%\%name%.exe" "%~2"
exit /b %errorlevel%
