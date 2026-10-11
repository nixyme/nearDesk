@echo off
call "C:\Program Files\Microsoft Visual Studio\2022\Community\VC\Auxiliary\Build\vcvars64.bat" >nul
if errorlevel 1 exit /b 1
set "PATH=C:\Users\Administrator\.cargo\bin;%PATH%"
set "VCPKG_ROOT=D:\projects\vcpkg"
set "LIBCLANG_PATH=C:\Program Files\LLVM\bin"
set "CARGO_TARGET_DIR=D:\projects\neardesk\nearDesk\target"
cd /d D:\projects\neardesk\nearDesk\target\fps-stall-snapshot\nearDesk
if errorlevel 1 exit /b %errorlevel%
cargo build --locked --offline --release --features hwcodec,vram,flutter --lib > D:\projects\neardesk\nearDesk\target\fps-20261010\final-build.log 2>&1
if errorlevel 1 exit /b %errorlevel%
copy /b /y "%CARGO_TARGET_DIR%\release\neardesk.dll" "%CARGO_TARGET_DIR%\fps-20261010\final.dll" >nul
exit /b %errorlevel%
