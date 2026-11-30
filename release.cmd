@echo off
chcp 65001 >nul
rem Сборка выпуска: out\linux (хост + ph для сервера), out\proto-host-linux-x64.tar.gz, out\install.sh, out\win\ph.exe.
setlocal
cd /d "%~dp0"
if exist out rmdir /s /q out
set PUB=-c Release --self-contained -p:PublishSingleFile=true -p:IncludeNativeLibrariesForSelfExtract=true
dotnet publish src\ProtoHost\ProtoHost.csproj -r linux-x64 %PUB% -o out\linux || exit /b 1
dotnet publish src\Ph\Ph.csproj -r linux-x64 %PUB% -o out\linux || exit /b 1
dotnet publish src\Ph\Ph.csproj -r win-x64 %PUB% -o out\win || exit /b 1
del /q out\linux\*.pdb out\win\*.pdb 2>nul
tar -czf out\proto-host-linux-x64.tar.gz -C out\linux . || exit /b 1
copy /y deploy\install.sh out\install.sh >nul
echo.
echo Готово:
echo   out\proto-host-linux-x64.tar.gz и out\install.sh — в релиз GitHub (первая установка)
echo   out\linux — для обновления: ph self-update out\linux
echo   out\win\ph.exe — утилита для ПК
