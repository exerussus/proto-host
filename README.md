# proto-host

Хост бэкендов и сайтов для прототипов и небольших проектов. Модуль — любая программа под Linux (Rust, .NET, что угодно):
хост запускает его под своим пользователем, сторожит, перезапускает при падении, держит лимит памяти, хранит данные
и делает бэкапы. Сайт — статика без своего процесса: релизы, мгновенный откат, свой домен. В комплекте — утилита
`ph` (с ПК и для агентов) и Deck — окно с терминалами серверов.

```
Интернет :443/:8443 → Caddy (HTTPS, Let's Encrypt) ─┬─ свой домен модуля       → модуль 127.0.0.1:<порт>
                                                     ├─ свой домен сайта        → файлы релиза (+ /api → модуль)
                                                     ├─ <хост>/m/<id>/…         → модуль (префикс срезается)
                                                     ├─ <хост>/m/<id>/www/…     → статика модуля
                                                     ├─ <хост>/s/<id>/…         → сайт
                                                     └─ остальное               → хост (healthz, админ-API по ключу)
ph на ПК ──ssh──→ protohost api → админ-сокет хоста (только root)
```

Хост в пути запросов не стоит: маршруты собирает он, а запросы и файлы обслуживает Caddy.

## Состав

| Папка | Что это |
|---|---|
| `crates/host` | хост `protohost` (Rust): модули, маршруты Caddy, сайты, бэкапы, админ-API |
| `crates/ph` | `ph` — управление с ПК, на сервере и для агентов |
| `crates/deck-core` | ядро Deck: серверы, ssh-доступ, рецепты, кнопки, канал efc для агентов |
| `crates/contracts` | общие типы |
| `crates/module` | SDK модуля на Rust (`proto-module`) |
| `apps/deck` | Deck — окно (Tauri 2) |
| `deploy/install.sh`, `deploy/recipes` | установка хоста, подготовка сервера |
| `src/ProtoHost.Module.Sdk` | SDK модуля на .NET |
| `modules/Tables` | готовый модуль «таблицы» (.NET) |
| `samples/echo-rs`, `samples/Echo` | минимальные модули на Rust и .NET |
| `unity/com.exerussus.protohost` | клиент для Unity; в редакторе — вызов `ph` |
| `tests/e2e.sh` | сквозная проверка на Linux от root |

## Сервер с нуля

Нужны: VPS с Ubuntu/Debian, пароль root от хостинга, A-запись домена на IP сервера, `ph` на ПК.

```
ph server add s2 203.0.113.5 --domain api.example.com    ключ этого ПК → сервер (пароль root — один раз, прямо в ssh)
ph server setup s2 base                                  обновления, swap, брандмауэр, fail2ban
ph server setup s2 proto-host api.example.com --port 443  хост; профиль ph создаётся сам
ph server setup s2 ssh-harden                            вход только по ключу
```

После этого `ssh s2` открывает терминал сервера, а `ph -s s2 …` управляет хостом через ssh — ключи и пароли нигде
хранить не нужно. Порт 443, если он свободен; если на нём другая программа — 8443.

Без `ph server`: на сервере от root
`curl -fsSL https://github.com/exerussus/proto-host/releases/latest/download/install.sh | bash -s -- api.example.com [--port 443]`.
Повторный запуск обновляет хост; данные, модули, сайты и ключи сохраняются. Хост 0.x (.NET) обновляется так же:
установщик сначала делает снимок `/var/lib/proto-host` и `/etc/caddy` в `/root`.

## Каждый день

```
ph status                        хост и модули
ph deploy echo out               выкатить модуль (новый — сразу включается)
ph on | off | restart echo
ph rollback echo                 прошлый выпуск (хранятся 3)
ph logs echo [строк]
ph secret echo TG_TOKEN=…        секрет модулю (пустое значение — удалить)
ph domain echo app.example.com   свой домен модулю
ph backup echo                   скачать данные (снимок согласован: модуль на миг замирает)
ph backups echo                  ночные бэкапы на сервере
ph restore echo file.zip         вернуть данные (прежние — в корзину на сервере); --from <имя> — из ночного
ph remove echo                   удалить (в корзину на сервере)
-s <сервер>                      другой сервер, не меняя текущий; --json — ответ JSON; --yes — без вопросов
```

Серверы: `ph profiles`, `ph use <имя>`, `ph connect <имя> <ssh-цель>` (через ssh, хост 1.x),
`ph login <адрес> <админ-ключ>` (по HTTPS, как в 0.x). На самом сервере `ph` работает без входа.

## Сайты

```
ph site publish land ./build              опубликовать (новый сайт создаётся); повтор без изменений не передаёт ничего
ph site publish stands ./build --add      только добавить и заменить файлы (старое остаётся)
ph site rollback land [релиз]             откат мгновенный; хранятся 5 релизов
ph site domain land example.com           свой домен; сертификат — сам
ph site alias land www.example.com        перенаправление на основной домен
ph site route land /api api               /api и /api/… на домене сайта → модуль api (один источник: без CORS)
ph site key land new ci                   ключ публикации для тех, у кого нет доступа к серверу:
ph site publish land ./build --key PHS-… --url https://api.example.com
ph site download land                     текущий релиз одним zip
```

Файлы хранятся по SHA-256, релиз — жёсткие ссылки на них. Сжатые копии (gzip) готовятся при публикации; файлы
с хешем в имени (`main.4OKZPFFG.js`) и `/_app/immutable/` кэшируются на год, остальное — с проверкой (ETag).
Заголовки безопасности по умолчанию: `nosniff`, `X-Frame-Options`, `Referrer-Policy`, HSTS на порту 443.
Без своего домена сайт виден по `https://<хост>/s/<id>/`.

Настройки — `proto-site.json` в корне папки (на сайт не попадает, откатывается вместе с релизом):

```json
{ "spa": true, "csp": "default-src 'self'", "headers": { "X-Robots-Tag": "noindex" },
  "redirects": [{ "from": "/old", "to": "/new", "status": 308 }], "immutable": ["/assets/*"] }
```

`404.html` в корне — своя страница «не найдено» (кроме `spa`).

## Модули

Что модуль получает от хоста: `PROTO_MODULE`, `PROTO_PORT` (слушать 127.0.0.1), `PROTO_DATA` (данные: переживают
выкатки, попадают в бэкапы), `PROTO_URL`, секреты из `ph secret`. Папка выпуска — только для чтения.

`module.json` в корне выкладываемой папки:

```json
{ "id": "mygame", "name": "Моя игра", "cmd": "mygame", "memoryMb": 256, "static": "www" }
```

`id` пуст — модуль универсальный (id задаётся при выкатке). `static` — папка, которая раздаётся по `/m/<id>/www/`
(сжатые сборки Unity WebGL `.br`/`.gz` — с правильными заголовками).

**Rust** (`crates/module`, пример — `samples/echo-rs`):

```rust
let proto = Proto::from_env()?;                    // окружение, SQLite (module.db, WAL), ключ-значение, токены
let app = proto.router()                           // POST /auth/anon, /kv/me[/{key}], GET /kv/global/{key}
    .route("/echo", post(|Player(id): Player, body: String| async move { format!("{id}: {body}") }))
    .with_state(proto.clone());
proto_module::serve(app, &proto).await            // 127.0.0.1:PROTO_PORT, CORS, остановка по SIGTERM
```

Сборка для сервера: `cargo build --release --target x86_64-unknown-linux-musl -p <модуль>`.

**.NET** (`src/ProtoHost.Module.Sdk`, пример — `samples/Echo`): `dotnet publish -c Release -r linux-x64 --self-contained
-p:PublishSingleFile=true -o out`. База, ключ-значение и токены игроков у SDK одинаковые: модуль можно переписать
с одного языка на другой, не разлогинив игроков.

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

В редакторе (`Exerussus.ProtoHost.Editor`): `PhCli.SitePublish(server, "land", folder)`, `PhCli.Deploy(…)`,
`PhCli.Run(server, "status")` — вызов `ph --json` для страниц и команд Nexus.

```csharp
var echo = new ProtoClient("https://api.example.com:8443", "echo");
await echo.LoginAnonymous();
await echo.KvSet("save", JsonUtility.ToJson(save));
string json = await echo.KvGet("save");
string reply = await echo.Post("/echo", "{\"text\":\"привет\"}");
```

## Deck и агенты

Deck (`apps/deck`, установщик — в релизе) — вкладка на каждый сервер: справа живой терминал ssh, слева кнопки
(«Сервер», «proto-host» и свои), модули с фильтром и сортировкой, сайты, рецепты. Опасные кнопки — с подтверждением.
Новый сервер добавляется там же (`ph server add` во вкладке терминала).

Описание серверов — `deck.json` (удобно держать в своём приватном проекте: `ph server config <папка>`):

```json
{
  "servers": [{ "name": "s2", "host": "203.0.113.5", "domain": "api.example.com", "sets": ["server", "proto-host", "mine"] }],
  "actions": [{ "set": "mine", "id": "relay", "title": "Мой сервис", "cmd": "systemctl status my-service --no-pager", "level": "read" }],
  "recipes": [{ "id": "my-service", "title": "Поставить мой сервис", "script": "recipes/my-service.sh", "sets": ["mine"] }],
  "agent": { "confirm": "danger" }
}
```

Уровни кнопок и команд: `read`, `change`, `danger`. Агенты работают через канал efc (папка `.efc-deck` рядом с
deck.json), пока открыт Deck или запущен `ph agent serve`:

```
efc --channel <папка> call servers | status s2 | ph s2 deploy echo out | action s2 state | recipe s2 base | exec s2 <команда>
```

Что требует подтверждения человека — по `agent.confirm`: `danger` (по умолчанию: удаления, восстановление,
произвольные команды, перезагрузка), `change` (и любые изменения), `none`. Вызов ждёт ответа в окне Deck или в консоли
`ph agent serve`.

## На сервере

- Хост: `/opt/proto-host/current` (`protohost`, `ph`), служба `proto-host` от root с собственной веткой cgroup.
- Данные: `/var/lib/proto-host` — `host.json`, `modules/<id>/{releases,data,logs,state.json,secrets.json}`,
  `sites/<id>/{blobs,releases,site.json}`, `backups/`, `trash/`, `caddy.json`, `admin.sock`.
- Модуль работает под своим пользователем `ph-<id>`: ему доступны только его данные; лимит памяти держит ядро.
- Caddy: служба `caddy`, конфиг собирает хост (`caddy.json`), админка Caddy — только на unix-сокете.
- Ночной бэкап в 4:00 (время сервера): `backups/<id>/`, хранятся 7. Копия на другой сервер — `backupPeer` в
  `host.json`: `{ "ssh": "root@<другой сервер>" }` (ssh-ключ root этого сервера добавлен там).
- Журналы: `journalctl -u proto-host -n 100`, `journalctl -u caddy -n 100`.

## Выпуск

`git tag v1.2.3 && git push origin v1.2.3` — GitHub Actions проверяет (тесты, `tests/e2e.sh` от root), собирает
статические `protohost` и `ph` под Linux, `ph.exe` и установщик Deck и выкладывает релиз. Обновить серверы —
кнопка «Обновить proto-host» в Deck или установщик ещё раз. Локально: `build.cmd` (проверка), `release.cmd` (`ph.exe`
для этого ПК), на Linux/WSL — `sudo tests/e2e.sh`.
