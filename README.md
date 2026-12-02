# proto-host

Хост бэкендов для прототипов. Модуль — любая программа под Linux (обычно .NET), хост запускает его,
пускает к нему запросы по `https://<домен>:8443/m/<id>/…`, перезапускает при падении, хранит данные и делает бэкапы.

```
Интернет :8443 → Caddy (HTTPS, сертификат Let's Encrypt) → proto-host :5080 ─┬─ /m/echo/…  → процесс echo
                                                                             └─ /m/echo/www/ → статика (WebGL)
```

## Состав

| Папка | Что это |
|---|---|
| `src/ProtoHost` | хост (служба на сервере) |
| `src/Ph` | утилита `ph` — управление с ПК и на сервере |
| `src/ProtoHost.Module.Sdk` | заготовка модуля: вход, SQLite, ключ-значение |
| `src/ProtoHost.Contracts` | общие типы хоста и `ph` |
| `modules/Tables` | готовый модуль «таблицы» для конфигов и контента |
| `samples/Echo` | минимальный модуль для проверки |
| `unity/com.exerussus.protohost` | клиент для Unity |
| `deploy/install.sh` | установка на сервер |

## Первая установка

1. На ПК: `release.cmd` → в `out` появятся `proto-host-linux-x64.tar.gz`, `install.sh`, `win\ph.exe`.
2. Загрузить `proto-host-linux-x64.tar.gz` и `install.sh` в релиз GitHub этого репозитория.
3. На сервере от root (по SSH или в консоли хостинга):
   ```
   curl -fsSL https://github.com/exerussus/proto-host/releases/latest/download/install.sh | bash -s -- api.example.com
   ```
   В конце будет **админ-ключ** — сохраните его, повторно он не показывается.
4. На ПК: положить `out\win\ph.exe` в папку из PATH и выполнить `ph login https://api.example.com:8443 <ключ>`.

Порты: 80 (только для выдачи сертификата) и 8443. Если у хостинга есть брандмауэр в панели — откройте их там.

## Каждый день

```
ph status                    хост и модули
ph deploy echo samples\Echo\out
ph on | off | restart echo
ph rollback echo             прошлый выпуск (хранятся 3)
ph logs echo [строк]
ph secret echo TG_TOKEN=…    секрет модулю (пустое значение — удалить)
ph backup echo               скачать данные модуля
ph domain echo app.example.com   свой домен модулю (см. ниже)
ph remove echo               удалить (данные — в корзину на сервере)
ph self-update out\linux     обновить сам хост после release.cmd
```

## Новый модуль

1. Новый проект `Microsoft.NET.Sdk.Web`, ссылка на `ProtoHost.Module.Sdk`, файл `module.json` с копированием в publish
   (см. `samples/Echo`).
2. `module.json`:
   ```json
   { "id": "mygame", "name": "Моя игра", "cmd": "MyGame", "memoryMb": 256, "static": "www" }
   ```
   `cmd` — имя исполняемого файла после publish, `static` (необязательно) — папка, которая раздаётся по `/m/mygame/www/`.
3. Сборка: `dotnet publish -c Release -r linux-x64 --self-contained -p:PublishSingleFile=true -p:IncludeNativeLibrariesForSelfExtract=true -o out`
4. `ph deploy mygame out`

Локально модуль запускается обычным `dotnet run` на `http://localhost:5100`, данные — в `./data`.

Что получает модуль от хоста (переменные окружения): `PROTO_MODULE`, `PROTO_PORT`, `PROTO_DATA` (папка данных,
переживает выкатки и попадает в бэкапы), `PROTO_URL` (публичный адрес), плюс секреты из `ph secret`.

## Свой домен для модуля

Модуль доступен по `https://<домен хоста>:<порт>/m/<id>/`. Можно отдать ему и отдельный домен — тогда весь сайт
модуля открывается с корня: `https://app.example.com:<порт>/` (порт — тот же публичный порт хоста).

1. DNS: A-запись домена на IP сервера. Удобно один раз завести `*` (все поддомены) — тогда для новых доменов DNS
   больше не трогается.
2. `ph domain mymodule app.example.com` — домен за модулем. Сертификат Let's Encrypt выпускается при первом заходе
   (несколько секунд): Caddy спрашивает хост, его ли это домен, и выпускает только для доменов из `ph domain`.
3. `ph domain mymodule` — список, `ph domain mymodule --remove app.example.com` — снять.

Запросы на свой домен уходят модулю целиком, без префикса `/m/<id>`; `/admin` и чужие модули на нём не видны.
Хосты, установленные до появления этой функции, получают настройку Caddy повторным запуском установщика
(команда из «Первая установка»; данные и модули он не трогает).

## Модуль «таблицы»

Именованные таблицы: первая строка — заголовки, первая колонка — ID строки. Читаются целиком текстом TSV,
меняются точечными командами (строка, ячейки по именам колонок, колонки) или заливкой целиком.

```
modules\Tables\publish.cmd deploy mygame     сборка и выкатка под id mygame (id в module.json не задан)
ph secret mygame EDITOR_TOKEN=<случайная строка>   токен на запись
```

| Запрос | Что делает |
|---|---|
| `GET /m/mygame/tables?sheet=Items` или `/tables/Items` | таблица текстом TSV (без входа) |
| `GET /m/mygame/tables` | список таблиц |
| `POST /m/mygame/tables` | JSON `{token, sheet, id, row}` — вставить/заменить строку; `action`: `delete`, `upsertNamed` (`columns`, `values`), `renameColumn` (`from`, `to`), `deleteColumn` (`from`) |
| `PUT /m/mygame/tables/Items` | заменить таблицу целиком телом TSV, заголовок `Authorization: Bearer <токен>` |

## Unity

Package Manager → Add package from git URL:
`https://github.com/exerussus/proto-host.git?path=/unity/com.exerussus.protohost`
(сборка `Exerussus.ProtoHost` — добавьте её в references своего asmdef).

```csharp
var echo = new ProtoClient("https://api.example.com:8443", "echo");
await echo.LoginAnonymous();
await echo.KvSet("save", JsonUtility.ToJson(save));
string json = await echo.KvGet("save");
string reply = await echo.Post("/echo", "{\"text\":\"привет\"}");
```

## На сервере

- Хост: `/opt/proto-host/current`, данные `/var/lib/proto-host`, служба `proto-host` (`journalctl -u proto-host -f`).
- Caddy: `/etc/caddy/Caddyfile`, служба `caddy`.
- Модули работают от пользователя `protohost` без прав root.
- Ночной бэкап в 4:00: `/var/lib/proto-host/backups/<id>/`, хранятся 7.
