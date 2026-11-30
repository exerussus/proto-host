@echo off
chcp 65001 >nul
rem Проверка, что всё собирается.
cd /d "%~dp0"
dotnet build ProtoHost.slnx -c Release
