@echo off
cd /d "%~dp0"
if not exist "AppleMusicTP.exe" (
 echo AppleMusicTP.exe is missing. Reinstall the plugin.
 pause
 exit /b 1
)
echo Open the full Apple Music window, expand Playlists and leave it visible.
pause
start "" /wait "AppleMusicTP.exe" --uia diagnostic
if errorlevel 1 (
 echo Diagnostic failed. Please check uia-worker.log and plugin.log instead.
) else (
 echo Saved uia-diagnostic.json. Review it before sharing.
)
explorer "%~dp0."
pause
