@echo off
chcp 65001 >nul
rem Проверка, что всё собирается: Rust (хост, ph, SDK) и .NET (SDK модулей, tables, клиент).
cd /d "%~dp0"
cargo build --release -p ph || exit /b 1
cargo test --workspace || exit /b 1
dotnet build ProtoHost.slnx -c Release
