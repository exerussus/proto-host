@echo off
chcp 65001 >nul
rem Сборка модуля таблиц под сервер. Выкатка: publish.cmd deploy ID
setlocal
cd /d "%~dp0"
dotnet publish -c Release -r linux-x64 --self-contained -p:PublishSingleFile=true -p:IncludeNativeLibrariesForSelfExtract=true -o out || exit /b 1
if "%1"=="deploy" ph deploy %2 out
