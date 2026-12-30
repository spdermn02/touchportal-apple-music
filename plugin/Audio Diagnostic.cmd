@echo off
setlocal
cd /d "%~dp0"
if not exist "AppleMusicTP.exe" (
 echo AppleMusicTP.exe is missing. Reinstall the plugin.
 pause
 exit /b 1
)
echo Start a song in the standalone Apple Music app before continuing.
pause
start "" /wait "AppleMusicTP.exe" --audio-diagnostic
if errorlevel 1 echo Audio diagnostic failed; see plugin.log.
if exist audio-diagnostic.json echo Report: %CD%\audio-diagnostic.json
pause
