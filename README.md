# Ratko Rust

Самостоятельный порт части функций [Ratko](https://github.com/unsidogandon/ratko) на основе Heroku и Hikka. Лицензия AGPL-3.0. Ядро и встроенные модули собираются Cargo в единый бинарник. Сторонние модули на Rust компилируются в WebAssembly.

## Запуск

Нужны стабильный Rust и C-компилятор для зависимостей SQLite. Получи API ID и hash на https://my.telegram.org/apps.

```bash
cargo test --locked
cargo build --release --locked
export API_ID=123456
read -rsp 'API_HASH: ' API_HASH
export API_HASH
./target/release/ratko
```

При первом запуске введи в терминале телефон, код Telegram и пароль 2FA, если установлен. Ввод скрыт. Запускай из одной и той же директории: сессия и настройки хранятся в `.ratko/`. Остановка — Ctrl+C.

Docker с теми же переменными окружения:

```bash
docker build -t ratko-rs .
docker run --rm -it -e API_ID -e API_HASH -v ratko-data:/data ratko-rs
```

## Модули

Команды отправляются от своего аккаунта. Ответ заменяет исходное сообщение и виден участникам чата. Для личных данных используй «Избранное».

| Модуль | Команды |
|---|---|
| help | `.help`, `.modules`, `.help translate`, `.help -c` (встроенные), `.help -l` (внешние), `.helphide Tester`, `.help -f` |
| loader | `.disable shakal`, `.enable shakal`, `.lm`, `.dlmod`, `.ulm`, `.ml`, `.clearmodules confirm`, `.addrepo`, `.delrepo`, `.repos`, `.dlmall` |
| RatkoSettings | `.settings`, `.nonickcmd ping`, `.nonickuser` в ответ на сообщение, `.nonickchat`, `.nonickusers`, `.nonickcmds`, `.nonickchats`, `.watchers`, `.watcher`, `.watcherbl` |
| Translations | `.setlang`, `.setlang ru`, `.setlang en ru`, `.dllangpack https://…/pack.yml`. Поддерживаются YAML и JSON. В меню 7 официальных и 4 мемных перевода. Последний скачанный пакет можно снова включить или удалить в разделе «Скачанные». Перевод интерфейса частичный. |
| RatkoWeb | `.addacc work`, `.switchacc main` — отдельные локальные профили с подтверждением в терминале. |
| InlineStuff | `.ch_ratko_bot @ExampleBot`, `.ch_heroku_bot`, `.ch_bot_token` без аргументов. Токен вводится в терминале. |
| APILimiter | `.api_fw_protection`, `.suspend_api_protect 30`. Ограничитель учитывает команды, а не все отдельные вызовы MTProto. |
| settings | `.setprefix . !` — несколько префиксов, `.setprefix --user 123456 !` — персональный префикс для пользователя с доступом. `.addalias п ping`, `.aliases`, `.delalias п`. `.blacklist`, `.unblacklist` принимают необязательный ID чата и имя модуля. |
| RatkoConfig | `.config`, `.cfg`, `.fconfig`, `.fcfg` — меню и изменение параметров Help, Tester, RatkoInfo, Translator и внешних модулей. |
| info | `.info`, `.ratko`, `.uptime`, `.id` |
| diagnostics | `.ping`, `.version` |
| backup | `.backupdb`, `.backupmods`, `.backupall` — копия локально и в Избранном. `.restoredb confirm`, `.restoremods confirm`, `.restoreall confirm` — в ответ на архив или из локальной копии. Сессии не копируются. `.set_backup_period 24` включает ежедневное копирование настроек, `0` отключает. |
| translate | `.tr en Привет` или `.tr` в ответ на текст. Провайдер Telegram также переводит Rich Messages с заголовками, списками, таблицами и сворачиваемыми разделами. Из медиа переносятся подписи. `.cfg Translator only_text true`, `.cfg Translator provider google` или `telegram` (по умолчанию). |
| RatkoSecurity | `.security`, `.sgroups`, `.sgroup`, `.newsgroup`, `.delsgroup`, `.sgroupadd`, `.sgroupdel`, `.tsec`, `.tsecrm`, `.tsecclr`, `.blacklistuser`, `.unblacklistuser` |
| h:shakal | `.shakal 25`, `.шакал 25` в ответ на фото, статичный стикер или видео. Уровень ухудшения 1–50. Видео требует FFmpeg с libx264. `.ffmpeg` показывает команду установки. |
| logs | `.logs` — выбор уровня, `.logs ERROR` или `.logs INFO -f` — файл `ratko-logs.txt`. `.clearlogs` очищает последние 30 результатов обработчиков. Аргументы не записываются. |
| Updater | `.restart` — перезапуск с подтверждением, `.restart -f` — сразу. `.restart -sb` или `.restart --secure-boot` пропускает загрузку внешних модулей до следующего обычного перезапуска. Флаги можно совмещать. Без inline перезапуск выполняется сразу. Также: `.ubstop`, `.changelog`, `.source`, `.limits`, `.update`, `.rollback`, `.autoupdate`. |

### Сообщения Ratko

`.cfg Settings allow_nonstandart_prefixes true` разрешает многосимвольные префиксы. Если префиксы пересекаются, выбирается самый длинный. При стандартном префиксе `юзштп` распознаётся как `.ping`, а `..ping` оставляет в чате текст `.ping` без выполнения. `.blacklist Tester` отключает модуль в текущем чате, `.unblacklist Tester` снимает ограничение.

`.help`, `.info` и `.ping` используют Rich Messages. Для обычного аккаунта Ratko запрашивает готовое сообщение у inline-бота; Premium сначала использует прямое редактирование. Если Telegram отклоняет оформление, клиент пробует ответ без баннера или обычное форматированное сообщение.

```
.cfg Help rich_mode false
.cfg RatkoInfo random_cats true
.cfg RatkoInfo banner_url None
.cfg RatkoInfo banner_url --reset
.cfg Tester banner_url https://example.org/banner.jpg
.cfg Tester hint Проверь обновления
.cfg Tester custom_message {img} <b>Ping:</b> {ping} ms · {uptime} {ping_hint}
```

В Rich Message пинга `{img}` задаёт место баннера. `{ping_hint}` показывает подсказку примерно в трети ответов. Также доступны `{hostname}`, `{platform}`, `{user}`.

`.help -c` выводит встроенные модули, `.help -l` — внешние, `.help -f` — все, включая скрытые. `.help ping` открывает список команд модуля. `.config` → «Встроенные» → `Help` → `rich_mode` позволяет включить или выключить формат кнопкой.

`.settings grep on` включает отбор строк, например `.help | grep ping` и `.logs | grep -v ERR`. `||grep` передаёт буквальный текст. В группах входящие команды требуют суффикса `@username`, кроме персональных правил и исключений NoNick. NoNick не выдаёт прав. `.settings` показывает доступные ключи.

`.update -f` собирает локальный проект через Cargo с одним потоком. В Git-копии сначала выполняется `git pull --ff-only`. Для автоматической проверки каждый час нужна настроенная ветка Rust-репозитория и `.autoupdate`. В архиве Git-источника нет. На Linux после `.update` или `.rollback` актуальный бинарник находится в `.ratko/releases/current`. Копия исходников при откате не меняется.

Для дополнительного профиля введи `.addacc work`, подтверди переход в терминале словом `yes` и войди через Telegram. Следующий запуск нужного профиля: `./target/release/ratko --account work`. Профили хранятся раздельно в `.ratko/profiles/`. Основной профиль — `main`.

## Сторонний модуль без перезагрузки

### Автоматический перенос Python-модулей (общий транспилятор AST → Rust → WASM)

Ответь `.lm` на файл `.py` (UTF-8, до 2 МиБ) или `.wasm` (до 16 МиБ), либо укажи прямую ссылку `.dlmod https://example.org/Module.py`. Загрузчик разбирает Python AST на Rust, без запуска Python и без заготовок под отдельные файлы. Для сборки нужен `rustc` с целью `wasm32-unknown-unknown`.

Сначала `src/convert/compact.rs` пробует сгенерировать прямой Rust: строки, списки, таблицы строк, условия, циклы с накоплением результата, локализация и выбор случайного элемента. В этом режиме модуль не зависит от `py_rt` или `Val`. Чтобы разрешить только этот режим для исходника, ответь `.lm --native`. Обычная `.lm` при необходимости использует `src/convert/transpile.rs` и Rust-слой совместимости `sdk/py_rt.rs`. В этом случае общий код подключается через `include!("ratko_compat.rs")`, но попадает в готовый WASM. Размеры исходника и WASM показываются отдельно.

Поддерживаются классы `loader.Module`, обычные классы и `Enum`, вложенные и модульные функции, `strings` / `strings_ru`, `loader.ModuleConfig`, `@loader.command`, `@loader.watcher`, `@loader.loop`, `self.db`/`self.get`/`self.set`, `try/except/finally` (включая опциональные импорты внутри `try: import ... except ImportError:`), `with/async with`, генераторы `yield`/`yield from` и `@contextmanager`/`@asynccontextmanager`, `locals()`/`globals()`/`vars()`, `re` (с хост-кэшем регулярных выражений), `json`, `random`, `hashlib.sha256`, `collections.OrderedDict`, `shlex.split`, `urlextract.URLExtract`, `aiohttp`/`requests`/`httpx` (с блокировкой локальных/приватных IP), базовые вызовы Telegram (`utils.answer`, `delete`, `edit`, `reply`, `iter_messages`, `get_messages`, `delete_messages`, `send_message`, `download_media`, `send_file`, `get_entity`, `iter_dialogs`, `get_participants`, `get_profile_photos`, `download_profile_photo`, `message.click`, `client.conversation`).

При загрузке `.py` обработчик проверяет импорты, `# packages:`, `# scope: ffmpeg` и зависимости из `# requires:`. Для Debian поддерживается локальная распаковка пакетов `ffmpeg`, `imagemagick`, `tesseract-ocr`, `mediainfo`, `sox`, `graphicsmagick`, `poppler-utils` через APT в `.ratko/`. Для незнакомых pure-Python библиотек (`*-none-any.whl`) загрузчик на Rust автоматически скачивает wheel с PyPI (проверяя SHA-256 и домен `files.pythonhosted.org`), распаковывает только `.py`-файлы в `.ratko/pylibs/` и объединяет их в общий AST для компиляции в единый WASM-модуль без Python и без `pip`. Сначала проверяются локальные и системные программы. Наличие программы не предоставляет модулю произвольный доступ к ней.

Для FFmpeg и ffprobe доступны ограниченные операции над временными файлами через `subprocess.run`, `check_call`, `check_output`, `asyncio.create_subprocess_exec`, поиск через `shutil.which` и `imageio_ffmpeg.get_ffmpeg_exe`. Поддерживаются Rust-адаптеры: `PIL` (`PIL.Image`, `PIL.ImageDraw`, `PIL.ImageOps.fit`, `PIL.ImageFilter.GaussianBlur`), `google.genai` и `google.generativeai` (REST-клиент к Gemini API с текстом и генерацией изображений, `x-goog-api-key` и HTTP/HTTPS прокси), `aiohttp_socks`/`aiohttp_proxy` (`ProxyConnector.from_url`), `cryptography` (`Fernet`, `Ed25519PrivateKey`/`Ed25519PublicKey`), `sqlite3` (изолированная БД в `.ratko/plugin_db/` на базе `libsql`), `pytesseract` (через локальный `tesseract-ocr`), `numpy` (базовые массивы и статистика). При сборке compat-модулей неиспользуемые подсистемы SDK автоматически исключаются флагами `--cfg rt_no_*`. Python-пакеты через pip не устанавливаются. `cv2`, `yt_dlp`, `py-tgcalls` и произвольный shell не поддерживаются.

Telegram: `herokutl`, `hikkatl` и `telethon` используют схему `sdk/api.tl` из grammers-tl-types 0.12.0. В исходник WASM попадают только задействованные сигнатуры. `./ratko --tl-schema` показывает статистику. Наличие сигнатуры не гарантирует выполнение: кроме специализированных обработчиков в `src/plugin_host.rs` поддерживается список запросов данных `QUERIES` в `src/plugin_host/tl_catalog.rs`. Остальные вызовы возвращают ошибку с именем метода. `SaveStarGiftRequest` и запросы форума доступны из исходящего сообщения вне callback.

События: `NewMessage`, `MessageEdited`, `MessageDeleted`, `MessageRead`, `UserUpdate` (статус), `ChatAction` (служебные сообщения) и `Raw` для этих обновлений. Поддерживаются `add_event_handler`, `remove_event_handler`, `list_event_handlers`, `@client.on`, `@events.register`, фильтры направления, ID, пересылок, шаблонов и `func`. Удаление вне каналов может не иметь `chat_id`. Обработчики и снимок состояния живут до перезагрузки модуля или процесса, до 256 КиБ. Для проверки без Telegram: `./ratko --verify-wasm module.wasm "текст" NewMessage`. Настройки `.watchers` распространяются на события.

Форумы (`messages` и `channels`, аргументы `peer` или `channel`): `CreateForumTopicRequest`, `EditForumTopicRequest`, `GetForumTopicsRequest`, `GetForumTopicsByIDRequest`, `UpdatePinnedForumTopicRequest`, `ReorderPinnedForumTopicsRequest`, `DeleteTopicHistoryRequest`, `ToggleForumRequest`, `ToggleViewForumAsMessagesRequest`, `ReadDiscussionRequest`, `GetRepliesRequest`. Поддерживаются `reply_to` для текста и файлов, `message.reply_to.forum_topic` и `reply_to_top_id`. Создание возвращает `UpdateMessageID` и `random_id`; остальные ответы передают основные поля объектов Telegram. `send_as` пока не поддерживается.

При запуске Ratko ищет собственный приватный форум `ratko-userbot` или `heroku-userbot`, при отсутствии создаёт `ratko-userbot`. Проверяются темы `Assets`, `Backups`, `Logs`. Резервные копии отправляются в `Backups`, при недоступности проверенного форума — в «Избранное». Inline-бот отправляет в `Logs` ошибки команд и загрузки модулей, inline и фоновых задач. Порог `Tester.tglog_level` по умолчанию `ERROR`, при `INFO` также публикуются названия команд без аргументов. `☃️ Full traceback` раскрывает подробности для владельца; в памяти хранится до 64 отчётов. Для цепочки вызовов WASM надо пересобрать модуль. Если обнаружены другие участники помимо владельца и подключённого бота, пересылка останавливается. `.clearlogs` очищает только локальный журнал.

`self.inline.form` поддерживает текст, ссылки, ряды кнопок, `callback` с `args`/`kwargs`, действия `answer`, `close` и `unload`. Нажатие повторно вызывает WASM со снимком состояния, `call.edit()` заменяет текст и клавиатуру, `call.answer()` показывает уведомление. Если не передать клавиатуру при редактировании, кнопки снимаются. Для сохранения передай `reply_markup=call.form["buttons"]`. Старые `.wasm` нужно пересобрать через `.lm` из исходного `.py`.

Формы доступны владельцу, если при создании явно не указано `disable_security=True`. Обработчики публичных форм и форм из прямых inline-запросов выполняются без сетевых запросов, операций с аккаунтом и постоянной БД. Состояние хранится в памяти до истечения `ttl` (по умолчанию 15 минут, максимум час), перезапуска или замены модуля. Фотографии, поля ввода и произвольные inline-результаты не поддерживаются.

`.ml <модуль> --rs` отправляет исходник Rust, `.ml <модуль>` — WASM. Если в исходнике указан `ratko_compat.rs`, получи его через `.ml --sdk` и положи рядом или запроси `.ml <модуль> --standalone` для сборки из одного файла. Исходник хранится рядом с модулем до его замены или удаления; архив модулей содержит только WASM. Для повторной конвертации ранее установленного модуля загрузи оригинальный `.py` заново.

`cargo run --locked --example corpus -- /путь/к/modules inventory.tsv` собирает статистику синтаксиса без исполнения модулей. `./ratko --verify-wasm module.wasm "аргументы" команда` запускает одну команду в изолированном режиме без Telegram, HTTP и постоянного хранилища.
Для проверки формы после команды можно дописать номера callback-кнопок с нуля, например `./ratko --verify-wasm module.wasm "" demo 0 1`. Ссылки в нумерацию не входят.

#### Слой совместимости

При повторной загрузке `.py` через `.lm` модуль собирается с текущей версией SDK. Уже установленные `.wasm` содержат прежний код. Команды, использующие прямой Rust, от SDK совместимости не зависят.

- В `for`, включениях и генераторах с прямым вызовом `range(...)` значения вычисляются по одному. При материализации диапазона действует предел 500 000 элементов: превышение даёт `MemoryError`, а не неполный список.
- Ошибки выполнения передаются хосту отдельно от текста ответа. Для обычных операторов диагностика содержит имя функции и номер строки входного `.py`. На границе ABI v2 длина ошибки кодируется как `-(число_байтов + 1)`, `-1` означает сбой передачи.
- Поддерживаются позиционные и именованные аргументы, `*args`, `**kwargs`, обязательные keyword-only параметры. `json.dumps` понимает `ensure_ascii`, `sort_keys`, `allow_nan`, `indent`, `separators`.
- Числа ограничены `i64` и `f64`. Слой совместимости не воспроизводит произвольную точность Python, идентичность всех изменяемых объектов и планировщик `asyncio`. Ограничения Wasmi на память и число инструкций действуют и для ленивых циклов.

### Готовые WASM-модули

В `plugins/` лежат исходник и готовый пример Hello. Чтобы пересобрать:

```bash
rustup target add wasm32-unknown-unknown
rustc --edition 2024 --crate-type cdylib --target wasm32-unknown-unknown -C opt-level=z -C strip=symbols -C panic=abort plugins/hello.rs -o plugins/hello.wasm
```

Отправь `hello.wasm` в Избранное. Ответь на файл `.lm` или `.loadmod`. Повторная установка заменяет версию. `.dlmod https://…/hello.wasm` (`.dlm`) принимает HTTPS-ссылку. Дальше:

```
.help Hello
.hello Саша
.cfg Hello greeting Здравствуй
.addalias привет hello
.привет Саша
.reverse абв
.ml Hello
.ulm Hello
```

`.ml` отправляет установленный файл в чат, `.ulm` (`.unloadmod`) удаляет его. Плагины сохраняются в `.ratko/modules`. В `plugins/hello.rs` измени `MANIFEST` и функцию `run`. SDK передаёт название команды, аргументы и объявленные в манифесте параметры. Для каждого вызова создаётся новый экземпляр Wasmi. В рабочем режиме через хост доступны операции Telegram, HTTP, медиа и БД плагина. Проверка манифеста и офлайн-вызовы не имеют такого доступа. Ограничения: файл 2 МиБ, память 8/32 МиБ, 3/50 млн единиц топлива Wasmi для ABI v1/v2 соответственно.

Для обработчика текста задай `watch_prefix` в манифесте и обработай `__watch` в `run`. Поддержка выключена до `.watcher Hello`. Пример `.watcher Hello -c -i` разрешает только входящие сообщения в группах. `-p` — личные сообщения, `-o` — исходящие, `.watcherbl Hello` исключает текущий чат. В примере триггер — `Привет, Ratko!`.

Формат репозитория: HTTPS-каталог с `full.txt` (по одному имени на строку, по умолчанию `.wasm`, для конвертации явно укажи `.py`). Импорт: `.addrepo https://example.org/modules`, затем `.dlmod hello` или `.dlmall 1`.

## Доступ

По умолчанию командует владелец. Пример: `.newsgroup friends`, `.sgroupadd friends` в ответ на сообщение пользователя, `.tsec sgroup friends ping 1h` разрешает группе пинг на час. `.tsec user 123456 ping 15m` задаёт персональное правило. `.tsec chat ping 1d` действует в текущем чате. Без срока правило бессрочное. `.tsecrm sgroup friends ping` удаляет правило, `.tsecclr sgroup friends` очищает права группы. Доступ можно выдать к `ping`, `version`, `uptime`, `id` и сторонним текстовым командам.

## Добавление встроенного модуля на Rust

Создай `src/modules/hello.rs`:

```rust
use super::*;

pub async fn run(ctx: Context<'_>) -> Reply {
    Ok(format!("Привет, {}!", ctx.args))
}
```

Добавь `hello => ["hello"],` в `registry!` внутри `src/modules/mod.rs` и описание команды в `doc` в `src/modules/help.rs`. Пересобери и запусти новый бинарник. Имена встроенных команд зарезервированы, поэтому при таком варианте пример `Hello.wasm` с одноимённой командой не загрузится. `.restart` сам по себе не заменяет бинарник.

## Кнопки Telegram

При первом запуске без настроенного inline-бота Ratko обращается к проверенному @BotFather, создаёт бота с именем `Ratko userbot` и случайным username, включает `/setinline` и запрашивает `/setinlinefeedback`. Можно запустить `./target/release/ratko --no-inline` для пропуска автоматической регистрации.

Учётные данные автоматически созданного бота хранятся в закрытом файле `.ratko/inline.json`. При перезапуске используется тот же бот. Файл не входит в резервные копии и архив исходников. `.ratko/inline.pending` предотвращает повторную отправку `/newbot` при обрыве регистрации. Если создание прервалось, сначала проверь ответ @BotFather.

Для привязки уже существующего бота включи ему `/setinline`, отправь `.ch_bot_token` без аргументов и введи токен и API_HASH в терминале Ratko. Альтернатива при первом запуске — `./target/release/ratko --setup-inline` или переменные `RATKO_BOT_TOKEN` и `API_HASH`. Ручное подключение использует отдельную сессию MTProto.

Без бота можно менять настройки командами. Примеры:

```
.cfg Help
.fcfg Help core_emoji ⭐ && desc_icon 🌙
.cfg Tester custom_message Пинг: {ping} мс. Аптайм: {uptime}
.cfg Tester custom_message --reset
.cfg RatkoInfo custom_message {me} · {version} · {uptime}
```

Если ответить на текст командой `.cfg Tester custom_message`, текст ответа станет шаблоном. Изменения через `&&` сохраняются вместе после проверки всех ключей.

`.owneradd -f 123456` назначает дополнительного оператора с ограниченным набором команд. `.ownerlist`, `.ownerrm 123456` управляют списком. `.querysec` и `.inlinesec` регулируют вызовы внешних inline-команд операторами. Управление самим юзерботом доступно основному владельцу.

## Проверка совместимости

`cargo test --locked upstream_inventory -- --nocapture` сравнивает имена с `src/modules/upstream.tsv`. Это проверка регистрации, не функционального паритета. `cargo test --locked -- --include-ignored` также тестирует реальную обработку видео и требует FFmpeg. `tools/import.rs` обновляет таблицы команд и переводов из исходников Ratko без запуска кода оригинала.

Для проверки авторизованного профиля добавь `--check-inline` при запуске вместо второго экземпляра. В терминале появятся результаты 16 запросов. Проверка не отправляет выбранные ответы в чаты и не нажимает кнопки. Сравнение с оригиналом — в [COMPATIBILITY.md](COMPATIBILITY.md).

`.cfg Settings rich_mode false` переключает `.ratko` и `.heroku` на классическую карточку. В расширенной карточке отображаются версия Rust-порта, библиотека Telegram, слой API и пользователь ОС. `.cfg Settings alias_emoji 🔗` меняет маркер списка `.aliases`. Повторное добавление занятого имени сохраняет прежнее назначение.

Если расписание ещё не настроено, автоматически подключённый бот предлагает в личном сообщении выбрать интервал от 1 до 168 часов или Never. До выбора автоматическое копирование выключено. Команда `.set_backup_period` отменяет ожидающий выбор.

Нет полного веб-интерфейса, удалённой оболочки, eval, переноса старых сессий и полной системы ролей. Формат резервных копий относится к Rust-версии.
