@echo off
setlocal
set "MODE="
if /i "%~1"=="--push-only" set "MODE=-PushOnly"
powershell.exe -NoLogo -NoProfile -ExecutionPolicy Bypass -File "%~dp0scripts\package.ps1" %MODE%
set "RESULT=%ERRORLEVEL%"
if /i not "%~1"=="--no-pause" if /i not "%~2"=="--no-pause" pause
exit /b %RESULT%
