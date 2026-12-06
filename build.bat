@echo off
rem Builds Plex Media Server Service 2.0 (service, tray app, .msi and Setup.exe).
rem Double-click this file. The results go in the "dist" folder next to it.

setlocal
cd /d "%~dp0"

rem Set up the Visual Studio build tools (linker and resource compiler), if found.
set "VSWHERE=%ProgramFiles(x86)%\Microsoft Visual Studio\Installer\vswhere.exe"
if exist "%VSWHERE%" (
    for /f "usebackq tokens=*" %%i in (`"%VSWHERE%" -latest -products * -property installationPath`) do set "VSPATH=%%i"
)
if defined VSPATH if exist "%VSPATH%\Common7\Tools\VsDevCmd.bat" (
    call "%VSPATH%\Common7\Tools\VsDevCmd.bat" -arch=amd64 -host_arch=amd64 -no_logo
)

powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0build.ps1"
if errorlevel 1 (
    echo.
    echo The build stopped. Copy everything from the first red "error" line down and send it to Claude.
) else (
    echo.
    echo Opening the dist folder...
    start "" "%~dp0dist"
)
echo.
pause
