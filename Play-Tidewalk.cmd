@echo off
rem Play-Tidewalk.cmd: the simple start without a window. Launcher.cmd is the window with the settings.
rem Use: set TIDEWALK_GAME_DIR to your own dump folder (the one with MicrosoftGame.config), then run
rem   Play-Tidewalk.cmd          (console profile series-s)
rem   Play-Tidewalk.cmd series-x (console profile series-x)
rem The exe is the first of: tidewalk.exe beside this script, target\release, target-plain\diag, target\diag.
setlocal EnableExtensions DisableDelayedExpansion
set "profile=series-s"
if /i "%~1"=="series-x" set "profile=series-x"
if not "%~1"=="" if /i not "%~1"=="series-s" if /i not "%~1"=="series-x" (
  echo Usage: Play-Tidewalk.cmd [series-s or series-x] 1>&2
  exit /b 2
)
if not exist "%TIDEWALK_GAME_DIR%\MicrosoftGame.config" (
  echo Set TIDEWALK_GAME_DIR to your own dump folder, the one that holds the title's MicrosoftGame.config. 1>&2
  exit /b 2
)
set "runner="
for %%P in ("%~dp0tidewalk.exe" "%~dp0target\release\tidewalk.exe" "%~dp0target-plain\diag\tidewalk.exe" "%~dp0target\diag\tidewalk.exe") do if not defined runner if exist "%%~P" set "runner=%%~P"
if not defined runner (
  echo Tidewalk exe not found. Looked in: tidewalk.exe beside this script, target\release\tidewalk.exe, target-plain\diag\tidewalk.exe, target\diag\tidewalk.exe. Extract the Windows release beside this script or run cargo build --release --locked -p tidewalk. 1>&2
  exit /b 2
)
if not defined TIDEWALK_AMBIENT_AIR set "TIDEWALK_AMBIENT_AIR=1.5"
if not defined TIDEWALK_TEXTURE_NO_WAIT set "TIDEWALK_TEXTURE_NO_WAIT=1"
if not defined TIDEWALK_RELAY set "TIDEWALK_RELAY=2"
if not defined TIDEWALK_WIDE_BACK set "TIDEWALK_WIDE_BACK=1"
if not defined TIDEWALK_CARD_REHASH_RUNS set "TIDEWALK_CARD_REHASH_RUNS=1"
if not defined TIDEWALK_JOIN_COPIES set "TIDEWALK_JOIN_COPIES=1"
if not defined TIDEWALK_INDIRECT_WINDOW set "TIDEWALK_INDIRECT_WINDOW=1"
if not defined TIDEWALK_RELAY_COPY set "TIDEWALK_RELAY_COPY=1"
if not defined TIDEWALK_CARD_STEPS set "TIDEWALK_CARD_STEPS=2"
if not defined TIDEWALK_INDIRECT_BATCH set "TIDEWALK_INDIRECT_BATCH=2"
if not defined TIDEWALK_MAP_THREADS set "TIDEWALK_MAP_THREADS=1"
if not defined TIDEWALK_CARD_AWAKE set "TIDEWALK_CARD_AWAKE=0"
if not defined TIDEWALK_SHOW_AFTER set "TIDEWALK_SHOW_AFTER=1"
if not defined TIDEWALK_AMBIENT set "TIDEWALK_AMBIENT=0.8"
if not defined TIDEWALK_THIN set "TIDEWALK_THIN=1"
if not defined TIDEWALK_JOIN_PARTS set "TIDEWALK_JOIN_PARTS=8"
if not defined TIDEWALK_UPLOAD_AHEAD set "TIDEWALK_UPLOAD_AHEAD=1"
if not defined TIDEWALK_LEVELS_ON_DEMAND set "TIDEWALK_LEVELS_ON_DEMAND=1"
if not defined TIDEWALK_CARD_BUFFERS_MIN_KB set "TIDEWALK_CARD_BUFFERS_MIN_KB=64"
if not defined TIDEWALK_LOG if not defined RUST_LOG set "TIDEWALK_LOG=warn"
"%runner%" run "%TIDEWALK_GAME_DIR%" --console %profile% --execute
exit /b %errorlevel%
