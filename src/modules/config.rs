use super::*;
use crate::rich::{escape, render};
use grammers_client::message::{Button, InputMessage, ReplyMarkup};
mod bot_api;
pub(crate) use bot_api::Api as LogApi;
mod companion;
mod forms;
pub(crate) use forms::verify_buttons;
pub(super) use forms::open_form;
mod interactive;
mod presentation;
mod provision;
pub use companion::Companion;
pub use presentation::{deliver, verify_inline};

const OPTIONS: &[(&str, &str, &str)] = &[
    (
        "Settings.keep_message_state",
        "true",
        "Сохранять состояние исходного сообщения",
    ),
    (
        "Settings.allow_nonstandart_prefixes",
        "false",
        "Разрешить многосимвольные префиксы",
    ),
    (
        "Settings.rich_mode",
        "true",
        "Расширенное оформление .ratko",
    ),
    (
        "Settings.alias_emoji",
        "<tg-emoji emoji-id=4974259868996207180>▪️</tg-emoji>",
        "Эмодзи в .aliases",
    ),
    ("Help.rich_mode", "true", "Сворачиваемые разделы справки"),
    ("Help.banner_url", "", "Баннер для .help"),
    (
        "Help.media_quote",
        "false",
        "Показывать баннер как предпросмотр ссылки",
    ),
    (
        "Help.invert_media",
        "false",
        "Показывать баннер над текстом",
    ),
    ("Help.plain_emoji", "☃️", "Эмодзи внешнего модуля"),
    ("Help.empty_emoji", "☃️", "Эмодзи модулей без команд"),
    (
        "Help.show_preview_in_help",
        "true",
        "Показывать баннер в справке по модулю",
    ),
    ("Tester.rich_mode", "true", "Расширенное оформление пинга"),
    ("Tester.tglog_level", "ERROR", "Уровень логов в Telegram: ALL, DEBUG, INFO, WARNING, ERROR, CRITICAL, DISABLE"),
    ("Tester.hint", "", "Подсказка для {ping_hint}"),
    ("Tester.banner_url", "", "Баннер для .ping"),
    (
        "Tester.quote_media",
        "false",
        "Показывать баннер как предпросмотр ссылки",
    ),
    (
        "Tester.invert_media",
        "false",
        "Показывать баннер над текстом",
    ),
    (
        "RatkoInfo.rich_mode",
        "true",
        "Показывать информацию в таблицах",
    ),
    (
        "RatkoInfo.banner_url",
        "https://raw.githubusercontent.com/unsidogandon/ratko/main/banner.jpg",
        "Баннер для .info",
    ),
    (
        "RatkoInfo.quote_media",
        "false",
        "Показывать баннер как предпросмотр ссылки",
    ),
    (
        "RatkoInfo.invert_media",
        "false",
        "Показывать баннер над текстом",
    ),
    (
        "RatkoInfo.random_cats",
        "false",
        "Показывать случайных котов в .info",
    ),
    ("RatkoInfo.ping_emoji", "☃️", "Эмодзи пинга"),
    ("Translator.only_text", "false", "Выводить только перевод"),
    (
        "Translator.provider",
        "telegram",
        "Сервис перевода: telegram или google",
    ),
    ("Help.core_emoji", "☃️", "Эмодзи встроенного модуля"),
    (
        "Help.desc_icon",
        "<tg-emoji emoji-id=5471950641918121951>🌘</tg-emoji>",
        "Значок заголовка справки",
    ),
    (
        "Help.command_emoji",
        "<tg-emoji emoji-id=5197195523794157505>▫️</tg-emoji>",
        "Эмодзи команды",
    ),
    ("Tester.ping_emoji", "☃️", "Эмодзи во время измерения пинга"),
    (
        "Tester.custom_message",
        "<tg-emoji emoji-id=5920515922505765329>⚡️</tg-emoji> <b>𝙿𝚒𝚗𝚐: </b><code>{ping}</code><b> 𝚖𝚜 </b>\n<tg-emoji emoji-id=5900104897885376843>🕓</tg-emoji><b> 𝚄𝚙𝚝𝚒𝚖𝚎: </b><code>{uptime}</code>",
        "Шаблон пинга: {ping}, {uptime}",
    ),
    (
        "RatkoInfo.custom_message",
        "",
        "Шаблон информации: {me}, {version}, {prefix}, {ping}, {uptime}, {ram_usage}, {platform}",
    ),
    ("RatkoConfig.cfg_emoji", "☃️", "Эмодзи меню настроек"),
    (
        "Tester.force_send_all",
        "false",
        "Отправлять все логи в Telegram-форум",
    ),
    (
        "Tester.ignore_common",
        "true",
        "Игнорировать частые сетевые предупреждения",
    ),
    (
        "Tester.disable_internet_warn",
        "false",
        "Отключить предупреждения о сети",
    ),
    (
        "Updater.GIT_ORIGIN_URL",
        "https://github.com/unsidogandon/ratko",
        "URL репозитория исходного кода",
    ),
    ("Updater.GIT_BRANCH", "main", "Ветка обновлений"),
    (
        "Updater.disable_notifications",
        "false",
        "Отключить уведомления об обновлениях",
    ),
    (
        "Updater.autoupdate",
        "false",
        "Автоматическая проверка обновлений",
    ),
    (
        "Loader.MODULES_REPO",
        "https://github.com/unsidogandon/ratkoheta",
        "Основной репозиторий модулей",
    ),
    (
        "Loader.auto_update_modules",
        "false",
        "Автообновление внешних модулей",
    ),
    (
        "Loader.share_link",
        "true",
        "Добавлять ссылку источника при экспорте",
    ),
    ("Loader.command_emoji", "▫️", "Эмодзи команды загрузчика"),
    (
        "Loader.rich_mode",
        "true",
        "Расширенное оформление карточек загрузчика",
    ),
    ("Loader.show_banner", "true", "Показывать баннер модуля"),
    (
        "APILimiter.time_sample",
        "15",
        "Окно подсчёта запросов API (сек)",
    ),
    (
        "APILimiter.threshold",
        "100",
        "Порог числа запросов API за окно",
    ),
    (
        "APILimiter.local_floodwait",
        "30",
        "Локальная пауза при превышении лимита (сек)",
    ),
];
fn option<'a>(s: &'a Settings, key: &str) -> Option<(&'a str, &'a str)> {
    OPTIONS
        .iter()
        .find(|o| o.0 == key)
        .map(|o| (o.1, o.2))
        .or_else(|| {
            s.defaults
                .get(key)
                .map(|v| (v.as_str(), "Параметр внешнего модуля"))
        })
}
pub(super) fn value<'a>(s: &'a Settings, key: &str) -> &'a str {
    s.options
        .get(key)
        .map(String::as_str)
        .unwrap_or_else(|| option(s, key).map(|o| o.0).unwrap_or(""))
}
fn apply_option(
    next: &mut Settings,
    module: &str,
    name: &str,
    v: &str,
) -> Result<(), &'static str> {
    let s = &*next;
    let key = format!("{module}.{name}");
    let (default, _) = option(s, &key).ok_or("У модуля нет такого значения конфига")?;
    let v = v.trim();
    let lower = v.to_lowercase();
    let upper;
    let v=if key=="Tester.tglog_level" && v!="--reset" {
        upper=v.to_uppercase();
        if crate::forum::level(&upper).is_none(){return Err("Укажи ALL, DEBUG, INFO, WARNING, ERROR, CRITICAL или DISABLE")}
        upper.as_str()
    }else{v};
    let v = if matches!(default, "false" | "true") && !s.defaults.contains_key(&key) {
        match lower.as_str() {
            "true" | "on" | "1" => "true",
            "false" | "off" | "0" => "false",
            "--reset" => "--reset",
            _ => return Err("Укажи true или false"),
        }
    } else {
        v
    };
    if name == "banner_url"
        && v != "--reset"
        && v != "None"
        && (!v.starts_with("https://")
            || v.contains(['<', '>', '"', '\''])
            || v.contains(char::is_whitespace))
    {
        return Err("Укажи HTTPS-ссылку на баннер или None");
    }
    if v != "--reset"
        && ((key == "Translator.only_text" && !matches!(v, "true" | "false"))
            || (key == "Translator.provider" && !matches!(v, "telegram" | "google"))
            || (key == "APILimiter.time_sample" && !v.parse::<u32>().is_ok_and(|n| (1..=3600).contains(&n)))
            || (key == "APILimiter.threshold" && !v.parse::<u32>().is_ok_and(|n| (10..=10000).contains(&n)))
            || (key == "APILimiter.local_floodwait" && !v.parse::<u32>().is_ok_and(|n| (10..=3600).contains(&n)))
            || ((key == "Updater.GIT_ORIGIN_URL" || key == "Loader.MODULES_REPO")
                && (!v.starts_with("https://") || v.contains(char::is_whitespace))))
    {
        return Err("Введено некорректное значение конфига");
    }
    if v.is_empty()
        || (s.defaults.contains_key(&key) && (v.contains(['\0', '\n']) || v.len() > 512))
        || v.encode_utf16().count() > 1200
        || (!s.defaults.contains_key(&key)
            && !name.ends_with("message")
            && name != "banner_url"
            && v.chars().count() > 100)
    {
        return Err("Введено некорректное значение конфига");
    }
    if v == "--reset" || v == default {
        next.options.remove(&key);
    } else {
        next.options.insert(
            key,
            if name == "banner_url" && v == "None" {
                String::new()
            } else {
                v.into()
            },
        );
    }
    Ok(())
}
fn parse_updates<'a>(
    raw: &'a str,
    reply: Option<&'a str>,
) -> Result<Vec<(&'a str, &'a str)>, &'static str> {
    let mut updates = vec![];
    for part in raw.split("&&").map(str::trim).filter(|p| !p.is_empty()) {
        let pair = part
            .split_once(char::is_whitespace)
            .or_else(|| {
                if updates.is_empty() {
                    reply.map(|v| (part, v))
                } else {
                    None
                }
            })
            .ok_or("Ты указал неверные аргументы")?;
        updates.push(pair);
    }
    Ok(updates)
}
#[cfg(test)]
fn update(s: &Settings, module: &str, raw: &str) -> Result<Settings, &'static str> {
    let mut next = s.clone();
    for (name, v) in parse_updates(raw, None)? {
        apply_option(&mut next, module, name, v)?
    }
    Ok(next)
}
fn validation_error(s: &Settings, e: &str) -> String {
    if e == "У модуля нет такого значения конфига" {
        return s.label("heroku_config.no_option", e).into();
    }
    s.label("heroku_config.validation_error", "🚫 <b>{}</b>")
        .replace("{}", &escape(e))
}
fn resolve_module<'a>(s: &'a Settings, query: &str) -> Option<&'a str> {
    if query.is_empty() {
        return None;
    }
    let q = query.to_lowercase();
    let names = OPTIONS
        .iter()
        .map(|o| o.0)
        .chain(s.defaults.keys().map(String::as_str))
        .filter_map(|k| k.split_once('.').map(|p| p.0))
        .collect::<std::collections::BTreeSet<_>>();
    if let Some(name) = names.iter().find(|n| n.eq_ignore_ascii_case(&q)) {
        return Some(name);
    }
    if let Some(title) = help::lookup(&q)
        .map(help::title)
        .filter(|n| names.contains(n))
    {
        return Some(title);
    }
    let q = q.strip_suffix("mod").unwrap_or(&q);
    names
        .into_iter()
        .max_by_key(|name| similarity(q, &name.to_lowercase()))
}
// Match the longest common contiguous run, then compare the two remaining sides.
fn similarity(query: &str, candidate: &str) -> usize {
    fn matched(a: &[char], b: &[char]) -> usize {
        let mut best = (0, 0, 0);
        let mut lengths = vec![0; b.len() + 1];
        for (i, x) in a.iter().enumerate() {
            for j in (0..b.len()).rev() {
                lengths[j + 1] = if *x == b[j] { lengths[j] + 1 } else { 0 };
                let n = lengths[j + 1];
                if n > best.0 || (n > 0 && n == best.0 && i + 1 - n == best.1 && j + 1 - n < best.2)
                {
                    best = (n, i + 1 - n, j + 1 - n)
                }
            }
        }
        let (n, i, j) = best;
        if n == 0 {
            return 0;
        }
        n + matched(&a[..i], &b[..j]) + matched(&a[i + n..], &b[j + n..])
    }
    let a = query.chars().collect::<Vec<_>>();
    let b = candidate.chars().collect::<Vec<_>>();
    20000 * matched(&a, &b) / (a.len() + b.len()).max(1)
}

struct Page {
    text: String,
    rows: Vec<Vec<Button>>,
}
impl Page {
    fn message(self) -> InputMessage {
        let msg = render(&self.text);
        if self.rows.is_empty() {
            msg
        } else {
            msg.reply_markup(ReplyMarkup::from_buttons(&self.rows))
        }
    }
}
fn button(label: &str, path: &str) -> Button {
    Button::data(label, format!("cfg:{path}"))
}
const GEAR: &str = "<tg-emoji emoji-id=5341715473882955310>⚙️</tg-emoji>";
fn page(s: &Settings, path: &str) -> Page {
    let mut rows = Vec::new();
    let (path, index) = path
        .split_once(':')
        .filter(|(kind, _)| matches!(*kind, "core" | "external"))
        .map_or((path, 0usize), |(kind, n)| (kind, n.parse().unwrap_or(0)));
    let mut back = "root";
    let text = match path {
        p if p.starts_with("logs:") => {
            let (key, choice) = p[5..].split_once(':').unwrap_or_default();
            let text = if let Ok(n) = choice.parse::<i32>() {
                rows.push(vec![button(
                    s.label("test.send_anyway", "Отправить"),
                    &format!("logs:{key}:send:{n}"),
                )]);
                s.label("test.confidential", "⚠️ {}")
                    .replace("{}", &logs::title(n))
            } else {
                for row in logs::LEVELS.chunks(2) {
                    rows.push(
                        row.iter()
                            .map(|(label, n)| button(label, &format!("logs:{key}:{n}")))
                            .collect(),
                    )
                }
                s.label("test.choose_loglevel", "Выбери уровень").into()
            };
            rows.push(vec![button(
                s.label("test.cancel", "Отмена"),
                &format!("logs:{key}:cancel"),
            )]);
            return Page { text, rows };
        }
        "querysec" => {
            back = "";
            rows.push(vec![button(
                if s.access.inline { "✅" } else { "❌" },
                "access:query",
            )]);
            "🔐 <b>Разрешить дополнительные inline-запросы операторам?</b>".into()
        }
        "inlinesec" => {
            back = "";
            for cmd in s.external.iter().take(90) {
                rows.push(vec![button(
                    &format!(
                        "{} {cmd}",
                        if s.access.inline_commands.contains(cmd) {
                            "✅"
                        } else {
                            "🚫"
                        }
                    ),
                    &format!("access:cmd:{cmd}"),
                )])
            }
            "🔐 <b>Доступ операторов к inline-командам</b>".into()
        }
        "setlang" | "memelang" => {
            let meme = path == "memelang";
            let packs = if meme {
                translations::MEME
            } else {
                translations::OFFICIAL
            };
            for pair in packs.chunks(2) {
                rows.push(
                    pair.iter()
                        .map(|(key, label)| button(label, &format!("lang:{key}")))
                        .collect(),
                );
            }
            rows.push(vec![if meme {
                button(
                    s.label("translations.off_langs", "Официальные переводы"),
                    "setlang",
                )
            } else {
                button(
                    s.label("translations.meme_langs", "Мемные переводы"),
                    "memelang",
                )
            }]);
            rows.push(vec![button(
                s.label("translations.downloaded_langs", "Скачанные"),
                "langfiles",
            )]);
            return Page {
                text: s
                    .label("translations.choose_language", "Выберите язык")
                    .into(),
                rows,
            };
        }
        "langfiles" => {
            let text = if let Some((id, file)) = &s.ui.language_file {
                rows.push(vec![button(file, &format!("langfile:{id}"))]);
                s.label("translations.choose_downloaded", "Скачанные языки")
            } else {
                s.label("translations.no_downloaded", "Список пуст")
            };
            rows.push(vec![button(
                s.label("translations.btn_back", "Назад"),
                "setlang",
            )]);
            return Page {
                text: text.into(),
                rows,
            };
        }
        p if p.starts_with("langfile:") => {
            let Some((id, file)) = s.ui.language_file.as_ref().filter(|(id, _)| p[9..] == **id)
            else {
                return Page {
                    text: s.label("translations.no_downloaded", "Список пуст").into(),
                    rows,
                };
            };
            for (key, action) in [
                ("btn_yes", "use"),
                ("btn_cancel", "cancel"),
                ("btn_delete", "delete"),
            ] {
                rows.push(vec![button(
                    s.label(&format!("translations.{key}"), action),
                    &format!("pack:{id}:{action}"),
                )]);
            }
            return Page {
                text: s
                    .label("translations.confirm_lang", "Установить этот язык?")
                    .replace("{}", &escape(file)),
                rows,
            };
        }
        "dlmall" => {
            back = "";
            for (i, repo) in s.ui.repos.iter().enumerate() {
                let label = repo
                    .trim_end_matches('/')
                    .strip_prefix("https://github.com/")
                    .or_else(|| repo.trim_end_matches('/').strip_prefix("https://raw.githubusercontent.com/"))
                    .or_else(|| repo.trim_end_matches('/').strip_prefix("https://"))
                    .unwrap_or(repo);
                rows.push(vec![button(label, &format!("repo:{i}"))])
            }
            "<tg-emoji emoji-id=5873153278023307367>🗂️</tg-emoji> <b>Выбери репозиторий, из которого установить все модули:</b>".into()
        }
        "cleardb" => {
            rows.push(vec![
                button(
                    s.label("settings.cleardb_confirm", "✅ Да"),
                    "confirm:cleardb",
                ),
                button(s.label("settings.cancel", "Отмена"), "close"),
            ]);
            return Page {
                text: s
                    .label("settings.confirm_cleardb", "Сбросить базу данных?")
                    .into(),
                rows,
            };
        }
        "clearmodules" | "api_fw_protection" => {
            let title = match path {
                "clearmodules" => "Вы уверены, что хотите выгрузить все модули?",
                _ => "Ты уверен?",
            };
            rows.push(vec![
                button("🚫 Нет", "close"),
                button("✅ Да", &format!("confirm:{path}")),
            ]);
            return Page {
                text: format!("⚠️ <b>{title}</b>"),
                rows,
            };
        }
        "settings" => {
            for row in s.ui.summary() {
                rows.push(
                    row.into_iter()
                        .map(|(name, label, on)| {
                            let fallback = format!("{} {label}", if on { "✅" } else { "🚫" });
                            let label = if name == "suggest_subscribe" {
                                s.label(
                                    if on {
                                        "heroku_settings.suggest_subscribe"
                                    } else {
                                        "heroku_settings.do_not_suggest_subscribe"
                                    },
                                    &fallback,
                                )
                            } else {
                                &fallback
                            };
                            button(label, &format!("flag:{name}:{}", !on))
                        })
                        .collect(),
                );
            }
            rows.push(vec![
                button(
                    s.label("heroku_settings.btn_restart", "🔄 Перезагрузка"),
                    "settings-restart",
                ),
                button(
                    s.label("heroku_settings.btn_update", "🧭 Обновление"),
                    "update",
                ),
            ]);
            rows.push(vec![button(
                s.label("heroku_settings.close_menu", "😌 Закрыть меню"),
                "close",
            )]);
            return Page {
                text: s
                    .label("heroku_settings.inline_settings", interface::HEADER)
                    .into(),
                rows,
            };
        }
        "installation" => {
            rows.push(vec![Button::url(
                "📖 Ratko",
                "https://github.com/unsidogandon/ratko/blob/main/README_RU.md",
            )]);
            back = "";
            "<b>Use the maintained Ratko installation guide.</b>\nRust: <code>cargo build --release --locked -j1</code>".into()
        }
        "restart" | "restart-safe" => {
            let key = if path == "restart-safe" {
                "updater.secure_boot_confirm"
            } else {
                "updater.restart_confirm"
            };
            rows.push(vec![
                button(
                    s.label("updater.btn_restart", "🔄 Перезагрузиться"),
                    &format!("confirm:{path}"),
                ),
                button(s.label("updater.cancel", "🚫 Отмена"), "close"),
            ]);
            return Page {
                text: s.label(key, "❓ Перезагрузиться?").into(),
                rows,
            };
        }
        "settings-restart" | "update" | "ubstop" | "rollback" => {
            let (prompt, label) = match path {
                "settings-restart" => (
                    s.label(
                        "heroku_settings.confirm_restart",
                        "🔄 <b>Подтвердите перезагрузку</b>",
                    ),
                    "🔄 Restart",
                ),
                "update" => (
                    s.label(
                        "heroku_settings.confirm_update",
                        "🧭 <b>Подтвердите обновление. Юзербот будет перезагружен</b>",
                    ),
                    "🪂 Update",
                ),
                "rollback" => ("↩️ <b>Вернуть предыдущую сборку?</b>", "↩️ Rollback"),
                _ => ("⚠️ <b>Остановить юзербота?</b>", "🛑 Stop"),
            };
            rows.push(vec![
                button(label, &format!("confirm:{path}")),
                button("🚫 Cancel", "close"),
            ]);
            return Page {
                text: prompt.into(),
                rows,
            };
        }
        "close" => {
            return Page {
                text: "🔻 Закрыто".into(),
                rows,
            };
        }
        "core" | "external" => {
            let names = OPTIONS
                .iter()
                .filter(|_| path == "core")
                .map(|o| o.0)
                .chain(
                    s.defaults
                        .keys()
                        .filter(|_| path == "external")
                        .map(String::as_str),
                )
                .filter_map(|k| k.split_once('.').map(|p| p.0))
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect::<Vec<_>>();
            let pages = names.len().div_ceil(15);
            let current = index.min(pages.saturating_sub(1));
            for row in names.chunks(15).nth(current).unwrap_or_default().chunks(3) {
                rows.push(row.iter().map(|name| button(name, name)).collect())
            }
            if pages > 1 {
                let start = current.saturating_sub(2).min(pages.saturating_sub(5));
                rows.push(
                    (start..pages.min(start + 5))
                        .map(|i| {
                            let n = i + 1;
                            let label = if i == current {
                                format!("· {n} ·")
                            } else {
                                n.to_string()
                            };
                            button(&label, &format!("{path}:{i}"))
                        })
                        .collect(),
                );
            }
            if names.is_empty() {
                "🛸 <b>Нет внешних модулей с настройками</b>".into()
            } else {
                s.label("heroku_config.configure", "Выбери модуль для настройки")
                    .into()
            }
        }
        key if option(s, key).is_some() => {
            let (default, description) = option(s, key).unwrap();
            let (module, name) = key.split_once('.').unwrap();
            back = module;
            if matches!(default, "true" | "false") {
                let set = s.label("heroku_config.set", "поставить");
                let (label, new) = if value(s, key) == "true" {
                    (format!("❌ {set} `False`"), "false")
                } else {
                    (format!("✅ {set} `True`"), "true")
                };
                rows.push(vec![button(&label, &format!("pick:{key}:{new}"))]);
            } else if key == "Translator.provider" {
                rows.push(
                    ["telegram", "google"]
                        .iter()
                        .map(|item| {
                            button(
                                &format!(
                                    "{} {item}",
                                    if value(s, key) == *item {
                                        "✅"
                                    } else {
                                        "▫️"
                                    }
                                ),
                                &format!("pick:{key}:{item}"),
                            )
                        })
                        .collect(),
                );
            } else if key == "Tester.tglog_level" {
                let current = value(s, key);
                for chunk in [
                    &["ALL", "DEBUG", "INFO", "WARNING"][..],
                    &["ERROR", "CRITICAL", "DISABLE"][..],
                ] {
                    rows.push(
                        chunk
                            .iter()
                            .map(|item| {
                                button(
                                    &format!("{} {item}", if current == *item { "✅" } else { "▫️" }),
                                    &format!("pick:{key}:{item}"),
                                )
                            })
                            .collect(),
                    );
                }
            } else {
                rows.push(vec![Button::switch(
                    s.label("heroku_config.enter_value_btn", "✍️ Ввести значение"),
                    format!("set {key} "),
                )]);
            }
            if s.options.contains_key(key) {
                rows.push(vec![button(
                    s.label("heroku_config.set_default_btn", "♻️ Значение по умолчанию"),
                    &format!("reset:{key}"),
                )]);
            }
            let fields = [
                escape(name),
                escape(module),
                escape(description),
                format!("<code>{}</code>", escape(default)),
                format!("<code>{}</code>", escape(value(s, key))),
                String::new(),
            ];
            let mut parts = s
                .label("heroku_config.configuring_option", "{} {} {} {} {} {}")
                .split("{}");
            let mut text = parts.next().unwrap_or_default().to_string();
            for (field, part) in fields.iter().zip(parts) {
                text.push_str(field);
                text.push_str(part)
            }
            text.trim_end().to_owned()
        }
        module
            if OPTIONS
                .iter()
                .any(|o| o.0.split_once('.').unwrap().0 == module)
                || s.defaults
                    .keys()
                    .any(|k| k.starts_with(&format!("{module}."))) =>
        {
            back = "core";
            let mut list = Vec::new();
            let mut row = Vec::new();
            for key in OPTIONS
                .iter()
                .map(|o| o.0)
                .chain(s.defaults.keys().map(String::as_str))
            {
                let Some(name) = key.strip_prefix(&format!("{module}.")) else {
                    continue;
                };
                row.push(button(name, key));
                if row.len() == 2 {
                    rows.push(std::mem::take(&mut row))
                }
                if s.defaults.contains_key(key) {
                    back = "external"
                }
                list.push(format!(
                    "<tg-emoji emoji-id=5253713110111365241>▫️</tg-emoji> <code>{name}</code>: <code>{}</code>",
                    escape(value(s, key))
                ))
            }
            if !row.is_empty() {
                rows.push(row)
            }
            s.label("heroku_config.configuring_mod", "<b>{}</b>\n{}")
                .replacen("{}", module, 1)
                .replacen("{}", &list.join("\n"), 1)
        }
        _ => {
            rows.push(vec![
                button(s.label("heroku_config.builtin", "🛰 Встроенные"), "core"),
                button(s.label("heroku_config.external", "🛸 Внешние"), "external"),
            ]);
            back = "";
            s.label("heroku_config.choose_core", "Выбери категорию")
                .into()
        }
    };
    let mut nav = vec![];
    if !back.is_empty() {
        nav.push(button(s.label("heroku_config.back_btn", "👈 Назад"), back))
    }
    nav.push(button(
        s.label("heroku_config.close_btn", "🔻 Закрыть"),
        "close",
    ));
    rows.push(nav);
    Page { text, rows }
}

pub async fn run(ctx: Context<'_>) -> Reply {
    let (query, rest) = ctx
        .args
        .split_once(char::is_whitespace)
        .unwrap_or((ctx.args, ""));
    let module_name = ctx
        .runtime
        .plugins
        .find(&query.to_lowercase())
        .filter(|(_, p)| !p.info.options.is_empty())
        .map(|(_, p)| p.info.name.as_str())
        .or_else(|| resolve_module(ctx.settings, query))
        .unwrap_or("root")
        .to_owned();
    let module = module_name.as_str();
    let raw = rest.trim();
    let first = raw.split("&&").next().unwrap_or_default().trim();
    let key = format!("{module}.{first}");
    let reply = if option(ctx.settings, &key).is_some() {
        ctx.msg
            .get_reply()
            .await?
            .map(|m| m.text().to_owned())
            .filter(|v| !v.is_empty())
    } else {
        None
    };
    if first.contains(char::is_whitespace) || reply.is_some() {
        let names = match parse_updates(raw, reply.as_deref()) {
            Ok(v) => v,
            Err(e) => return Ok(validation_error(ctx.settings, e)),
        };
        let mut next = ctx.settings.clone();
        let mut lines = vec![];
        for (name, input) in names {
            if let Err(e) = apply_option(&mut next, module, name, input) {
                return Ok(validation_error(ctx.settings, e));
            }
            let val = value(&next, &format!("{module}.{name}"));
            let key = if input.trim() == "--reset" {
                "heroku_config.option_reset"
            } else {
                "heroku_config.option_saved"
            };
            lines.push(
                ctx.settings
                    .label(key, "{} {} {}")
                    .replacen("{}", &escape(name), 1)
                    .replacen("{}", &escape(module), 1)
                    .replacen("{}", &format!("<code>{}</code>", escape(val)), 1),
            )
        }
        ctx.settings.replace(next)?;
        return Ok(lines.join("\n"));
    }
    let path = if raw.is_empty() {
        module
    } else if option(ctx.settings, &key).is_some() {
        &key
    } else {
        "root"
    };
    if ctx.runtime.bot.is_some() {
        return open(&ctx, path).await;
    }
    let p = escape(&ctx.settings.prefix.to_string());
    let hint = if module == "root" {
        let mut mods: Vec<&str> = Vec::new();
        for key in OPTIONS
            .iter()
            .map(|o| o.0)
            .chain(ctx.settings.defaults.keys().map(String::as_str))
        {
            if let Some((m, _)) = key.split_once('.')
                && !mods.contains(&m)
            {
                mods.push(m);
            }
        }
        mods.into_iter()
            .map(|m| format!("<code>{p}cfg {}</code>", escape(m)))
            .collect::<Vec<_>>()
            .join(" · ")
    } else {
        format!(
            "<code>{p}cfg {module} {} значение</code>",
            if option(ctx.settings, &key).is_some() {
                raw
            } else {
                "параметр"
            }
        )
    };
    Ok(format!(
        "{}\n\n{hint}\nДля кнопок подключи inline-бота.",
        page(ctx.settings, path).text
    ))
}

pub(super) async fn open_game(ctx: &mut Context<'_>, plugin_id: String, ai: bool) -> Reply {
    let Some(token) = interactive::create_game(
        ctx.runtime,
        plugin_id,
        ai,
        ctx.me_id,
        ctx.owner_name.to_owned(),
    ) else {
        return Ok("🚫 Слишком много активных игр".into());
    };
    open(ctx, &format!("game:{token}")).await
}

pub(super) async fn open_pager(
    ctx: &mut Context<'_>,
    pages: Vec<String>,
    prev: String,
    next: String,
    close: String,
) -> Reply {
    let Some(token) = interactive::create_pager(ctx.runtime, pages, prev, next, close) else {
        return Ok("🚫 Слишком много активных страниц".into());
    };
    open(ctx, &format!("pager:{token}")).await
}

pub(super) async fn open(ctx: &Context<'_>, path: &str) -> Reply {
    if let Some(bot) = ctx.runtime.bot {
        let peer = ctx
            .msg
            .peer_ref()
            .await
            .map_err(|e| e.to_string())?
            .ok_or("Чат недоступен")?;
        let mut results = ctx
            .client
            .inline_query(bot, &format!("cfg {path}"))
            .peer(peer);
        let msg = ctx.msg.clone();
        // The main loop must stay free to answer the companion's inline query.
        tokio::spawn(async move {
            let sent = match results.next().await {
                Ok(Some(result)) => result.send(peer).await.is_ok(),
                _ => false,
            };
            if sent {
                let _ = msg.delete().await;
            } else {
                let _ = msg
                    .edit("Не удалось открыть меню. Проверь /setinline в @BotFather.")
                    .await;
            }
        });
        return Ok(String::new());
    }
    Err("Inline-бот не настроен".into())
}

#[test]
fn batch_settings_and_reset() {
    let s: Settings = serde_json::from_str(r#"{"prefix":".","aliases":{},"blocked":[]}"#).unwrap();
    assert_eq!(resolve_module(&s, "Settings"), Some("Settings"));
    assert_eq!(resolve_module(&s, "Testr"), Some("Tester"));
    assert_eq!(
        parse_updates("custom_message && rich_mode true", Some("A && B")).unwrap(),
        vec![("custom_message", "A && B"), ("rich_mode", "true")]
    );
    assert!(update(&s, "Help", "core_emoji ⭐ && unknown no").is_err());
    let next = update(&s, "Help", "core_emoji ⭐ && desc_icon 🌚").unwrap();
    assert_eq!(value(&next, "Help.desc_icon"), "🌚");
    assert_eq!(value(&s, "Help.core_emoji"), "☃️");
    assert_eq!(page(&next, "Help.core_emoji").rows.len(), 3);
    assert_eq!(
        value(
            &update(&next, "Help", "core_emoji --reset").unwrap(),
            "Help.core_emoji"
        ),
        "☃️"
    );
}
