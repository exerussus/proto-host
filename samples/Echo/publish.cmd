@echo off
chcp 65001 >nul
rem Сборка модуля под сервер (linux-x64, всё в одной папке) и выкатка.
setlocal
cd /d "%~dp0"
dotnet publish -c Release -r linux-x64 --self-contained -p:PublishSingleFile=true -p:IncludeNativeLibrariesForSelfExtract=true -o out || exit /b 1
if "%1"=="deploy" ph deploy echo out
