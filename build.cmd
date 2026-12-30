@echo off
rem Test, build and package the plugin.
rem   dist\AppleMusicTP\      the plugin folder, ready to copy into Touch Portal
rem   dist\AppleMusicTP.tpp   the same folder packaged for Touch Portal's "Import plug-in"
setlocal
cd /d "%~dp0"
cargo test --locked || goto failed
cargo build --release --locked || goto failed
if exist dist rmdir /s /q dist
mkdir dist\AppleMusicTP || goto failed
copy /y "target\release\AppleMusicTP.exe" dist\AppleMusicTP\ >nul || goto failed
xcopy /y /q plugin\* dist\AppleMusicTP\ >nul || goto failed
powershell -NoProfile -Command "Compress-Archive -Path dist\AppleMusicTP -DestinationPath dist\AppleMusicTP.zip -Force" || goto failed
ren dist\AppleMusicTP.zip AppleMusicTP.tpp || goto failed
echo Built dist\AppleMusicTP and dist\AppleMusicTP.tpp
exit /b 0
:failed
echo Build failed.
exit /b 1
