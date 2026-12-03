@echo off
chcp 65001 >nul
rem ph.exe для этого ПК: out\win\ph.exe. Сборки для серверов делает GitHub Actions по тегу vX.Y.Z (см. README).
setlocal
cd /d "%~dp0"
cargo build --release -p ph || exit /b 1
if not exist out\win mkdir out\win
copy /y target\release\ph.exe out\win\ph.exe >nul || exit /b 1
echo.
echo Готово: out\win\ph.exe
echo Поставить: copy /y out\win\ph.exe "%%LOCALAPPDATA%%\Microsoft\WindowsApps\ph.exe"
