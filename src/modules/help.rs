use super::*;
use crate::rich::escape;

pub(super) fn title(name: &str) -> &str {
    match name {
        "help" => "Help",
        "accounts" => "RatkoAccounts",
        "inline" => "InlineStuff",
        "translations" => "Translations",
        "protection" => "APILimiter",
        "security" => "RatkoSecurity",
        "interface" => "RatkoSettings",
        "control" => "Updater",
        "config" => "RatkoConfig",
        "info" => "RatkoInfo",
        "backup" => "RatkoBackup",
        "loader" => "Loader",
        "diagnostics" => "Tester",
        "translate" => "Translator",
        "shakal" => "h:shakal",
        "settings" => "Settings",
        "logs" => "Logs",
        _ => name,
    }
}
pub(super) fn lookup(query: &str) -> Option<&'static str> {
    if query.eq_ignore_ascii_case("test") {
        return Some("diagnostics");
    }
    if query.eq_ignore_ascii_case("ratkoweb") {
        return Some("accounts");
    }
    MODULES
        .iter()
        .find(|(name, commands)| {
            name.eq_ignore_ascii_case(query)
                || title(name).eq_ignore_ascii_case(query)
                || commands.contains(&query)
        })
        .map(|m| m.0)
}
fn help_target(name: &'static str) -> &'static str {
    if name == "logs" { "diagnostics" } else { name }
}
fn module_commands(name: &str) -> Vec<&'static str> {
    let mut cmds = MODULES
        .iter()
        .find(|m| m.0 == name)
        .map(|m| m.1.to_vec())
        .unwrap_or_default();
    if name == "diagnostics"
        && let Some((_, log_cmds)) = MODULES.iter().find(|m| m.0 == "logs")
    {
        cmds.extend_from_slice(log_cmds);
    }
    cmds
}
fn closest(query: &str) -> &'static str {
    MODULES
        .iter()
        .filter(|(name, _)| *name != "logs")
        .min_by_key(|(name, _)| {
            let candidate = title(name).to_lowercase();
            let mut costs = (0..=candidate.chars().count()).collect::<Vec<_>>();
            for (i, a) in query.chars().enumerate() {
                let mut diag = costs[0];
                costs[0] = i + 1;
                for (j, b) in candidate.chars().enumerate() {
                    let old = costs[j + 1];
                    costs[j + 1] = (diag + usize::from(a != b)).min(old + 1).min(costs[j] + 1);
                    diag = old;
                }
            }
            *costs.last().unwrap()
        })
        .unwrap()
        .0
}
fn aliases(command: &str) -> &'static [&'static str] {
    match command {
        "loadmod" => &["lm"],
        "dlmod" => &["dlm"],
        "unloadmod" => &["ulm"],
        "ratko" => &["heroku"],
        "cfg" => &["fcfg"],
        "shakal" => &["шакал"],
        "ch_ratko_bot" => &["ch_heroku_bot"],
        _ => &[],
    }
}
fn command_list(cmds: &[&str]) -> Vec<String> {
    let mut names = cmds
        .iter()
        .filter(|name| !cmds.iter().any(|base| aliases(base).contains(name)))
        .map(|name| name.to_string())
        .collect::<Vec<_>>();
    names.sort();
    names
}
fn section(label: &str, lines: &[String]) -> String {
    if lines.is_empty() {
        return String::new();
    }
    let body = lines
        .iter()
        .map(|line| format!("<p>{}</p>", line.replace('\n', "<br>")))
        .collect::<String>();
    format!("<details><summary>{label}</summary>{body}</details>")
}
fn doc(cmd: &str) -> &'static str {
    match cmd {
        "help" => "[модуль | команда] — показать справку",
        "autoupdate" => "Переключить автоматическую проверку обновлений Git",
        "addacc" => "[имя профиля] — подготовить отдельный аккаунт для входа в терминале",
        "switchacc" => "[имя профиля] — сменить аккаунт с подтверждением в терминале",
        "ch_bot_token" => "Сменить токен inline-бота в терминале",
        "ch_ratko_bot" | "ch_heroku_bot" => "[@username] — подключить другого inline-бота",
        "watchers" => "Показать смотрителей",
        "watcher" => "[модуль] [-c|-p] [-o|-i] — переключить смотрителя или изменить фильтры",
        "watcherbl" => "[модуль] — переключить смотрителя в этом чате",
        "ownerlist" => "Показать владельца и дополнительных операторов",
        "owneradd" => "[-f] [ID или ответ] — выдать доступ к разрешённым командам",
        "ownerrm" => "[ID или ответ] — отозвать доступ оператора",
        "querysec" => "Переключить доступ операторов к inline-запросам",
        "inlinesec" => "[команда] — настроить доступ к inline-командам модулей",
        "setlang" => "[язык] — изменить язык",
        "dllangpack" => "[ссылка] — добавить внешний пакет переводов",
        "dlmall" => "Выбрать репозиторий и установить все модули",
        "api_fw_protection" => "Включить/выключить защиту API",
        "suspend_api_protect" => "[секунды] — временно отключить защиту API",
        "support" => "Поддержка Ratko",
        "cleardb" => "Сбросить настройки",
        "clearmodule" => "[модуль] — очистить настройки модуля",
        "suspend" => "[секунды] — временно остановить обработку команд",
        "ffmpeg" => "Проверить или установить локальный FFmpeg",
        "nonickuser" => "В ответ на сообщение — переключить NoNick для пользователя",
        "nonickchat" => "Переключить NoNick в текущем чате",
        "nonickcmd" => "[команда] — переключить NoNick для команды",
        "nonickusers" | "nonickchats" | "nonickcmds" => "Список исключений NoNick",
        "settings" => "Дополнительные настройки Ratko",
        "installation" => "Руководство по установке",
        "addrepo" => "[HTTPS-адрес] — добавить репозиторий модулей",
        "delrepo" => "[HTTPS-адрес] — удалить репозиторий модулей",
        "repos" => "Показать репозитории модулей",
        "heroku" => "Показать версию Ratko",
        "ubinfo" => "Что такое Userbot?",
        "ubstop" => "[-f] — остановить юзербота",
        "source" => "Ссылка на исходный проект",
        "changelog" => "Изменения текущей версии",
        "update" => "Обновить Rust-сборку из настроенной ветки Git",
        "rollback" => "Вернуть предыдущую сборку",
        "security" => "[команда] — проверить доступ",
        "sgroups" => "Список групп безопасности",
        "sgroup" => "[имя] — показать группу безопасности",
        "newsgroup" => "[имя] — создать группу безопасности",
        "delsgroup" => "[имя] — удалить группу безопасности",
        "sgroupadd" => "[группа] [пользователь или ответ] — добавить участника",
        "sgroupdel" => "[группа] [пользователь или ответ] — удалить участника",
        "tsec" => "[user/chat/sgroup] [цель] [команда] [срок] — выдать доступ или показать правила",
        "tsecrm" => "[user/chat/sgroup] [цель] [команда] — удалить правило",
        "tsecclr" => "[user/chat/sgroup] [цель] — очистить правила",
        "blacklistuser" => "[пользователь или ответ] — запретить команды",
        "unblacklistuser" => "[пользователь или ответ] — убрать запрет",
        "helphide" => "[модули] — скрыть или показать в справке",
        "modules" => "Показать список модулей",
        "ml" => "[модуль] — отправить файл модуля",
        "lm" | "loadmod" => "В ответ на .wasm — загрузить модуль",
        "dlm" | "dlmod" => "[HTTPS-ссылка] — загрузить модуль",
        "ulm" | "unloadmod" => "[модуль] — выгрузить модуль",
        "clearmodules" => "Удалить все внешние модули",
        "enable" => "[модуль] — включить модуль",
        "disable" => "[модуль] — отключить модуль",
        "setprefix" => "[символ] — изменить префикс команд",
        "aliases" => "Показать список алиасов",
        "addalias" => "[алиас] [команда] — добавить алиас",
        "delalias" => "[алиас] — удалить алиас",
        "blacklist" => "Отключить команды в текущем чате",
        "unblacklist" => "Включить команды в текущем чате",
        "cfg" | "config" | "fconfig" | "fcfg" => {
            "[модуль] [параметр] [значение] — настроить модуль"
        }
        "info" | "ratko" => "Показать информацию о юзерботе",
        "uptime" => "Время работы юзербота",
        "id" => "ID текущего чата",
        "ping" => "Проверить пинг юзербота",
        "version" => "Версия Ratko",
        "backupdb" => "Создать резервную копию настроек",
        "set_backup_period" => "[0–199] — интервал резервирования в часах, 0 отключает",
        "backupmods" => "Сохранить внешние модули в ZIP",
        "restoremods" => "confirm — восстановить модули из ZIP",
        "backupall" => "Сохранить настройки и модули",
        "restoreall" => "confirm — восстановить настройки и модули",
        "restoredb" => "confirm — восстановить настройки из копии",
        "tr" => "[язык] [текст или ответ] — перевести текст",
        "shakal" | "шакал" => "[1-50] <реплай> - ухудшить качество медиа",
        "logs" => "Показать журнал команд",
        "clearlogs" => "Очистить журнал команд",
        "restart" => "Перезапустить клиент",
        "limits" => "Показать ограничения частоты команд",
        _ => "💫 Нет описания",
    }
}

pub(super) fn external_docs(info: &crate::plugins::Manifest, p: &str) -> String {
    info.commands
        .iter()
        .map(|(cmd, doc)| format!("▫️ <code>{p}{cmd}</code> {}", escape(doc)))
        .collect::<Vec<_>>()
        .join("\n")
}
fn format_external_entry(settings: &Settings, info: &crate::plugins::Manifest) -> String {
    if info.commands.is_empty() {
        format!(
            "{} <code>{}</code>",
            config::value(settings, "Help.empty_emoji"),
            escape(&info.name)
        )
    } else {
        format!(
            "{} <code>{}</code>: ( {} )",
            config::value(settings, "Help.plain_emoji"),
            escape(&info.name),
            info.commands
                .keys()
                .cloned()
                .collect::<Vec<_>>()
                .join(" | ")
        )
    }
}
fn format_all_html(
    settings: &Settings,
    header: &str,
    core_lines: &[String],
    ext_lines: &[String],
) -> String {
    let icon = config::value(settings, "Help.desc_icon");
    let mut parts = vec![format!("{icon} {header}")];
    if !core_lines.is_empty() && !ext_lines.is_empty() {
        parts.push(format!(
            "<b>{}</b>\n<blockquote expandable>{}</blockquote>",
            settings.label("help.rich_core", "Встроенные модули"),
            core_lines.join("\n")
        ));
        parts.push(format!(
            "<b>{}</b>\n<blockquote expandable>{}</blockquote>",
            settings.label("help.rich_modules", "Модули"),
            ext_lines.join("\n")
        ));
    } else if !core_lines.is_empty() {
        parts.push(format!(
            "<blockquote expandable>{}</blockquote>",
            core_lines.join("\n")
        ));
    } else if !ext_lines.is_empty() {
        parts.push(format!(
            "<blockquote expandable>{}</blockquote>",
            ext_lines.join("\n")
        ));
    }
    parts.join("\n")
}
fn format_external_module_help(
    settings: &Settings,
    info: &crate::plugins::Manifest,
) -> (String, String) {
    let header = format!("🪐 <b>{}</b>:", escape(&info.name));
    let docs = external_docs(info, &escape(&settings.prefix.to_string()));
    let lines = if docs.is_empty() {
        Vec::new()
    } else {
        docs.lines().map(str::to_string).collect::<Vec<_>>()
    };
    let channel_notice = info.channel.as_deref().map(|ch| {
        let ch = escape(ch.trim_start_matches('@'));
        format!("📢 <b>Канал разработчика:</b> <a href=\"https://t.me/{ch}\">@{ch}</a>")
    });
    let mut rich = format!(
        "{header}{}",
        section(settings.label("help.rich_commands", "Команды"), &lines)
    );
    let mut plain = header;
    if !docs.is_empty() {
        plain.push_str(&format!("\n<blockquote expandable>{docs}</blockquote>"));
    } else {
        let empty_note = "<i>Нет команд</i>";
        rich.push_str(&format!("<p>{empty_note}</p>"));
        plain.push_str(&format!("\n{empty_note}"));
    }
    if let Some(note) = channel_notice {
        rich.push_str(&format!("<p>{note}</p>"));
        plain.push_str(&format!("\n{note}"));
    }
    (plain, rich)
}
pub async fn run(ctx: Context<'_>) -> Reply {
    if ctx.cmd == "support" {
        return Ok("<a href=\"https://github.com/unsidogandon/ratko/issues\"><b>Ratko support and issue tracker</b></a>".into());
    }
    let plugins = &ctx.runtime.plugins;
    let args = ctx.args.to_lowercase();
    let args = ctx.settings.strip_prefix(&args, None).unwrap_or(&args);
    if ctx.cmd == "helphide" {
        let mut next = ctx.settings.clone();
        let mut hidden = Vec::new();
        let mut shown = Vec::new();
        for name in args.split_whitespace().filter_map(|s| {
            lookup(s)
                .map(help_target)
                .or_else(|| plugins.find(s).map(|(k, _)| k.as_str()))
        }) {
            if next.hidden.remove(name) {
                shown.push(format!("👁 <i>{}</i>", title(name)))
            } else {
                next.hidden.insert(name.into());
                hidden.push(format!("👁‍🗨 <i>{}</i>", title(name)))
            }
        }
        if hidden.is_empty() && shown.is_empty() {
            return Ok("🚫 <b>Укажи модуль(-и), которые нужно скрыть</b>".into());
        }
        ctx.settings.replace(next)?;
        return Ok(format!(
            "<b>{} модулей скрыто, {} модулей показано:</b>\n{}\n{}",
            hidden.len(),
            shown.len(),
            hidden.join("\n"),
            shown.join("\n")
        ));
    }
    let force = args
        .split_whitespace()
        .any(|s| matches!(s, "-f" | "-c" | "-l"));
    let query = args
        .split_whitespace()
        .find(|s| !matches!(*s, "-f" | "-c" | "-l"));
    let rich_mode = config::value(ctx.settings, "Help.rich_mode") == "true";
    if let Some(args) = query {
        let show_preview = config::value(ctx.settings, "Help.show_preview_in_help") == "true";
        let banner = config::value(ctx.settings, "Help.banner_url");
        let (plain, rich) = if let Some((_, module)) = plugins.find(args) {
            format_external_module_help(ctx.settings, &module.info)
        } else {
            let matched = lookup(args).or_else(|| {
                ctx.settings
                    .aliases
                    .get(args)?
                    .split_whitespace()
                    .next()
                    .and_then(lookup)
            });
            let name = help_target(matched.unwrap_or_else(|| closest(args)));
            let commands = module_commands(name);
            let p = escape(&ctx.settings.prefix.to_string());
            let header = format!(
                "<tg-emoji emoji-id=5134452506935427991>🪐</tg-emoji> <b>{}</b>:",
                title(name)
            );
            let mut lines = Vec::new();
            for cmd in command_list(&commands) {
                let aka = aliases(&cmd)
                    .iter()
                    .map(|c| format!("<code>{p}{c}</code>"))
                    .collect::<Vec<_>>();
                let aka = if aka.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", aka.join(", "))
                };
                lines.push(format!(
                    "{} <code>{p}{cmd}</code>{aka} {}",
                    config::value(ctx.settings, "Help.command_emoji"),
                    escape(ctx.settings.label(&format!("doc.{cmd}"), doc(&cmd)))
                ))
            }
            let mut notices = vec![];
            if matched.is_none() {
                notices.push(
                    ctx.settings
                        .label("help.not_exact", "Точного совпадения нет"),
                )
            }
            notices.push(
                ctx.settings
                    .label("help.core_notice", "Это встроенный модуль"),
            );
            let commands_rich =
                section(ctx.settings.label("help.rich_commands", "Команды"), &lines);
            let rich = format!("{header}{commands_rich}<p>{}</p>", notices.join("</p><p>"));
            let plain = format!(
                "{header}\n<blockquote expandable>{}</blockquote>\n{}",
                lines.join("\n"),
                notices.join("\n")
            );
            (plain, rich)
        };
        if !show_preview && !banner.is_empty() && ctx.msg.outgoing() {
            ctx.runtime.rich_response = None;
            ctx.msg
                .edit(crate::rich::render_for(&plain, ctx.links).link_preview(false))
                .await?;
            return Ok(String::new());
        }
        if rich_mode {
            let full_rich = if show_preview && !banner.is_empty() {
                format!(
                    "<figure><img src=\"{}\"/></figure>{rich}",
                    escape(banner).replace('"', "&quot;")
                )
            } else {
                rich
            };
            ctx.runtime.rich_response = Some(full_rich);
        } else {
            ctx.runtime.rich_response = None;
        }
        return Ok(plain);
    }
    let mut core_lines = Vec::new();
    let mut hidden = 0;
    for &(name, _) in MODULES {
        if name == "logs" {
            continue;
        }
        if !force && ctx.settings.hidden.contains(name) {
            hidden += 1;
            continue;
        }
        if args.split_whitespace().any(|s| s == "-l") {
            continue;
        }
        let commands = module_commands(name);
        core_lines.push(format!(
            "{} <code>{}</code>: ( {} )",
            config::value(ctx.settings, "Help.core_emoji"),
            title(name),
            command_list(&commands).join(" | ")
        ));
    }
    core_lines.sort_by_key(|s| s.to_lowercase());
    let mut ext_lines = Vec::new();
    if !args.split_whitespace().any(|s| s == "-c") {
        for (id, plugin) in &plugins.items {
            if !force && ctx.settings.hidden.contains(id) {
                hidden += 1;
                continue;
            }
            ext_lines.push(format_external_entry(ctx.settings, &plugin.info));
        }
    }
    ext_lines.sort_by_key(|s| s.to_lowercase());
    let total_core = MODULES.iter().filter(|(n, _)| *n != "logs").count();
    let header = ctx
        .settings
        .label("help.all_header", "<b>{} модулей доступно, {} скрыто:</b>")
        .replacen("{}", &(total_core + plugins.items.len()).to_string(), 1)
        .replacen("{}", &hidden.to_string(), 1);
    if rich_mode {
        let builtins = section(
            ctx.settings.label("help.rich_core", "Встроенные модули"),
            &core_lines,
        );
        let external = section(
            ctx.settings.label("help.rich_modules", "Модули"),
            &ext_lines,
        );
        ctx.runtime.rich_response = Some(format!(
            "{} {header}{builtins}{external}",
            config::value(ctx.settings, "Help.desc_icon")
        ));
    } else {
        ctx.runtime.rich_response = None;
    }
    Ok(format_all_html(
        ctx.settings,
        &header,
        &core_lines,
        &ext_lines,
    ))
}
#[test]
fn module_and_command_names() {
    assert_eq!(closest("ratkoinf"), "info");
    assert_eq!(
        command_list(&["dlm", "dlmod", "loadmod", "lm"]),
        ["dlmod", "loadmod"]
    );
    assert_eq!(lookup("RatkoInfo"), lookup("uptime"));
    assert_eq!(lookup("ping"), Some("diagnostics"));
    assert_eq!(lookup("logs"), Some("logs"));
    assert_eq!(help_target("logs"), "diagnostics");
    let tester_cmds = module_commands("diagnostics");
    assert!(tester_cmds.contains(&"ping"));
    assert!(tester_cmds.contains(&"logs"));
    assert!(tester_cmds.contains(&"clearlogs"));
    assert!(doc("ffmpeg").contains("FFmpeg"));
    for (_, cmds) in MODULES {
        for cmd in *cmds {
            assert_ne!(doc(cmd), "💫 Нет описания")
        }
    }
}
#[test]
fn html_split_empty_emoji_and_channel() {
    let mut s: Settings =
        serde_json::from_str(r#"{"prefix":".","aliases":{},"blocked":[]}"#).unwrap();
    s.options.insert("Help.empty_emoji".into(), "👻".into());
    s.options.insert("Help.rich_mode".into(), "false".into());
    let empty_manifest: crate::plugins::Manifest = serde_json::from_str(
        r#"{"abi":2,"watch_mode":"in","events":["NewMessage"],"channel":"dev_channel","name":"WatcherOnly","commands":{}}"#,
    )
    .unwrap();
    let entry = format_external_entry(&s, &empty_manifest);
    assert_eq!(entry, "👻 <code>WatcherOnly</code>");

    let (plain, rich) = format_external_module_help(&s, &empty_manifest);
    assert!(plain.contains("@dev_channel"));
    assert!(rich.contains("@dev_channel"));

    let html = format_all_html(
        &s,
        "<b>2 модулей доступно, 0 скрыто:</b>",
        &["☃️ <code>Help</code>: ( help )".into()],
        &[entry],
    );
    assert_eq!(html.matches("<blockquote expandable>").count(), 2);
}
