# Проверка на ПК без сервера: хост на 127.0.0.1:5080, выкатка echo (сборка под Windows), вход, echo, ключ-значение.
# Запуск: powershell -ExecutionPolicy Bypass -File test-local.ps1
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
Set-Location $PSScriptRoot

$root = Join-Path $env:TEMP 'proto-host-test'
if (Test-Path $root) { Remove-Item $root -Recurse -Force }
New-Item -ItemType Directory $root | Out-Null
$env:PROTOHOST_ROOT = Join-Path $root 'data'
$env:PH_CONFIG = Join-Path $root 'ph.json'   # ph login пишет сюда, а не в настоящий профиль

function Step($text) { Write-Host "`n== $text" -ForegroundColor Cyan }

# GET с подменой заголовка Host (Invoke-WebRequest в Windows PowerShell его не задаёт)
function Get-WithHost($url, $hostName) {
    $req = [Net.HttpWebRequest]::Create($url)
    $req.Host = $hostName
    $resp = $req.GetResponse()
    try { (New-Object IO.StreamReader($resp.GetResponseStream(), [Text.Encoding]::UTF8)).ReadToEnd() } finally { $resp.Close() }
}

function Get-Status($url) {
    try { (Invoke-WebRequest $url -UseBasicParsing).StatusCode } catch { $_.Exception.Response.StatusCode.value__ }
}

Step 'Сборка'
dotnet publish src\ProtoHost\ProtoHost.csproj -c Release -r win-x64 --self-contained -o "$root\host" | Out-Null
dotnet publish src\Ph\Ph.csproj -c Release -r win-x64 --self-contained -o "$root\host" | Out-Null
dotnet publish samples\Echo\Echo.csproj -c Release -r win-x64 --self-contained -o "$root\echo" | Out-Null
dotnet publish modules\Tables\Tables.csproj -c Release -r win-x64 --self-contained -o "$root\tables" | Out-Null
$tm = Get-Content "$root\tables\module.json" -Raw | ConvertFrom-Json
$tm.cmd = 'Tables.exe'
$tm | ConvertTo-Json | Set-Content "$root\tables\module.json" -Encoding UTF8
$manifest = Get-Content "$root\echo\module.json" -Raw | ConvertFrom-Json
$manifest.cmd = 'Echo.exe'
$manifest | ConvertTo-Json | Set-Content "$root\echo\module.json" -Encoding UTF8
$ph = "$root\host\ph.exe"

Step 'init'
$init = & "$root\host\ProtoHost.exe" init --domain localhost
$init | Where-Object { $_ -notmatch '^ADMIN_KEY=' }
$key = ($init | Where-Object { $_ -match '^ADMIN_KEY=' }) -replace '^ADMIN_KEY=', ''
if (-not $key) { throw 'init не выдал ключ' }

Step 'Запуск хоста'
$host_ = Start-Process "$root\host\ProtoHost.exe" -ArgumentList 'run' -PassThru -NoNewWindow -RedirectStandardOutput "$root\host.out.log" -RedirectStandardError "$root\host.err.log"
try {
    $ok = $false
    for ($i = 0; $i -lt 30; $i++) {
        try { Invoke-RestMethod http://127.0.0.1:5080/healthz | Out-Null; $ok = $true; break } catch { Start-Sleep -Milliseconds 500 }
    }
    if (-not $ok) { throw 'хост не ответил на /healthz' }

    Step 'ph login / deploy / status'
    & $ph login http://127.0.0.1:5080 $key
    & $ph deploy echo "$root\echo"
    Start-Sleep -Seconds 2
    & $ph status

    Step 'Модуль через хост'
    $base = 'http://127.0.0.1:5080/m/echo'
    Invoke-RestMethod "$base/"
    $login = Invoke-RestMethod "$base/auth/anon" -Method Post -ContentType 'application/json' -Body '{"deviceId":"test-device-0123456789"}'
    "игрок: $($login.playerId)"
    $auth = @{ Authorization = "Bearer $($login.token)" }
    $reply = Invoke-RestMethod "$base/echo" -Method Post -Headers $auth -Body ([Text.Encoding]::UTF8.GetBytes('привет'))
    "echo: $($reply.text) · вызов №$($reply.count)"
    Invoke-RestMethod "$base/kv/me/save" -Method Put -Headers $auth -Body '{"level":3}' | Out-Null
    "kv: $(Invoke-RestMethod "$base/kv/me/save" -Headers $auth)"
    try { Invoke-RestMethod "$base/echo" -Method Post -Body ([Text.Encoding]::UTF8.GetBytes('без входа')) | Out-Null; throw 'без токена пустило' }
    catch { if ($_.Exception.Response.StatusCode.value__ -ne 401) { throw } ; 'без токена: 401 — верно' }

    Step 'Свой домен модуля'
    & $ph domain echo echo.example.test
    & $ph domain echo
    $direct = (New-Object Net.WebClient -Property @{ Encoding = [Text.Encoding]::UTF8 }).DownloadString("$base/")
    $viaDomain = Get-WithHost 'http://127.0.0.1:5080/' 'echo.example.test'
    if ($viaDomain -ne $direct) { throw "по домену ответил не модуль: $viaDomain" } else { "по домену: $viaDomain — верно" }
    $ask = 'http://127.0.0.1:5080/internal/tls-ask?domain='
    if ((Get-Status "${ask}echo.example.test") -ne 200) { throw 'сертификат для домена модуля не разрешён' }
    if ((Get-Status "${ask}other.example.test") -ne 404) { throw 'сертификат для чужого домена разрешён' }
    'сертификат: свой домен — да, чужой — нет'
    & $ph domain echo --remove echo.example.test
    if ((Get-Status "${ask}echo.example.test") -ne 404) { throw 'снятый домен всё ещё разрешён' }
    'домен снят'

    Step 'Модуль таблиц (универсальный, выкатывается как tbl)'
    & $ph deploy tbl "$root\tables"
    & $ph secret tbl EDITOR_TOKEN=test-token
    Start-Sleep -Seconds 2
    $t = 'http://127.0.0.1:5080/m/tbl'
    $utf8 = [Text.Encoding]::UTF8
    $put = Invoke-RestMethod "$t/tables/Items" -Method Put -Headers @{ Authorization = 'Bearer test-token' } -Body $utf8.GetBytes("id`tprice`tnote`nsword`t10`tпервый предмет`n")
    "PUT: строк $($put.rows), колонок $($put.columns)"
    $cmd = '{"token":"test-token","sheet":"Items","id":"shield","action":"upsertNamed","columns":["price","weight"],"values":["5","7"]}'
    "upsertNamed: ok=$((Invoke-RestMethod "$t/tables" -Method Post -ContentType 'text/plain' -Body $utf8.GetBytes($cmd)).ok)"
    $bad = Invoke-RestMethod "$t/tables" -Method Post -ContentType 'text/plain' -Body $utf8.GetBytes('{"token":"wrong","sheet":"Items","id":"x","row":["x"]}')
    if ($bad.ok) { throw 'запись с неверным токеном прошла' } else { "неверный токен: отказ ($($bad.error)) — верно" }
    $tsv = (New-Object Net.WebClient -Property @{ Encoding = $utf8 }).DownloadString("$t/tables?sheet=Items")
    "TSV:`n$tsv"
    if ($tsv -notmatch "shield\t5\t\t7") { throw 'TSV не совпал с ожидаемым' }

    Step 'Повторная выкатка, откат, выключение'
    & $ph deploy echo "$root\echo"
    & $ph rollback echo
    & $ph secret echo TEST_SECRET=1
    & $ph secret echo
    & $ph off echo
    & $ph logs echo 15
    & $ph backup echo "$root\echo-backup.zip"

    Write-Host "`nВСЁ ПРОШЛО" -ForegroundColor Green
}
finally {
    Stop-Process -Id $host_.Id -Force -ErrorAction SilentlyContinue
    Get-Process Echo, Tables -ErrorAction SilentlyContinue | Where-Object { $_.Path -like "$root*" } | Stop-Process -Force
    Write-Host "логи хоста: $root\host.out.log, $root\host.err.log"
}
