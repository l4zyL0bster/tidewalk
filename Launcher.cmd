@echo off
rem Double click: opens the launcher window (scripts\launcher.ps1, docs\launcher.md). ASCII only.
rem   Launcher.cmd            the window
rem   Launcher.cmd -DryRun    prints the command line and starts nothing
rem   Launcher.cmd -Play      starts with the saved settings, no window
setlocal
set "PS1=%~dp0scripts\launcher.ps1"
if not exist "%PS1%" (
  echo Not found: %PS1%
  pause
  exit /b 1
)
if "%~1"=="" (
  rem No console window behind the launcher window.
  start "" powershell -NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File "%PS1%"
  exit /b 0
)
powershell -NoProfile -ExecutionPolicy Bypass -File "%PS1%" %*
exit /b %errorlevel%
