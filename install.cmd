@echo off
rem Copy the built plugin into this user's Touch Portal plugins folder.
rem Exit Touch Portal first: Windows cannot replace the executable while it runs.
rem An existing config.json is kept.
setlocal
cd /d "%~dp0"
set "DEST=%APPDATA%\TouchPortal\plugins\AppleMusicTP"
if not exist "dist\AppleMusicTP\AppleMusicTP.exe" (
 echo Run build.cmd first.
 exit /b 1
)
if not exist "%DEST%" mkdir "%DEST%" || goto failed
for %%F in (dist\AppleMusicTP\*) do (
 if /i "%%~nxF"=="config.json" (
  if not exist "%DEST%\config.json" copy /y "%%F" "%DEST%\" >nul || goto failed
 ) else (
  copy /y "%%F" "%DEST%\" >nul || goto failed
 )
)
echo Installed to %DEST%. Start Touch Portal.
exit /b 0
:failed
echo Install failed. Exit Touch Portal and try again.
exit /b 1
