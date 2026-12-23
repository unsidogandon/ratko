use super::*;
use crate::{plugins::MAX_BYTES, rich::escape};
use grammers_client::{media::Media, message::InputMessage};
async fn install(
    bytes: Vec<u8>,
    plugins: &mut crate::plugins::Plugins,
    s: &Settings,
    native_only: bool,
) -> Result<(String, Option<String>), String> {
    let (wasm, source) = if bytes.starts_with(b"\0asm") {
        (bytes, None)
    } else {
        let (wasm, source) = crate::convert::convert(&bytes, native_only).await?;
        (wasm, Some(source))
    };
    let id = plugins
        .install(&wasm, &s.aliases)
        .map_err(|e| e.to_string())?;
    let saved = source.and_then(|src| {
        plugins.save_source(&id, &src).ok()?;
        let mode = if crate::convert::uses_compat(&src) {
            "Rust + SDK совместимости"
        } else {
            "Rust без рантайма Python"
        };
        Some(format!("{mode} · {} Б → WASM {} Б", src.len(), wasm.len()))
    });
    Ok((id, saved))
}

pub(super) async fn download(url: String) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let bytes = tokio::task::spawn_blocking(move || {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .https_only(true)
            .timeout_global(Some(std::time::Duration::from_secs(20)))
            .build()
            .into();
        agent
            .get(url)
            .call()?
            .body_mut()
            .with_config()
            .limit(MAX_BYTES as u64)
            .read_to_vec()
    })
    .await??;
    Ok(bytes)
}

fn normalize_module_url(raw: &str) -> String {
    let url = raw.trim();
    if let Some(rest) = url
        .strip_prefix("https://github.com/")
        .or_else(|| url.strip_prefix("https://www.github.com/"))
        && let Some((repo, tail)) = rest.split_once("/blob/")
    {
        return format!("https://raw.githubusercontent.com/{repo}/{tail}");
    }
    if let Some(rest) = url
        .strip_prefix("https://gitlab.com/")
        .or_else(|| url.strip_prefix("https://www.gitlab.com/"))
    {
        if let Some((repo, tail)) = rest.split_once("/-/blob/") {
            return format!("https://gitlab.com/{repo}/-/raw/{tail}");
        }
        if let Some((repo, tail)) = rest.split_once("/blob/") {
            return format!("https://gitlab.com/{repo}/raw/{tail}");
        }
    }
    if url.starts_with("https://") && url.contains("/-/blob/") {
        return url.replacen("/-/blob/", "/-/raw/", 1);
    }
    url.to_owned()
}

fn valid_repo_module_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && !name.starts_with('/')
        && !name.ends_with('/')
        && !name.contains("..")
        && !name.contains("//")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'/'))
}

fn short_reason(err: &str) -> String {
    let line = err
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("ошибка");
    let mut out: String = line.chars().take(80).collect();
    if line.chars().count() > 80 {
        out.push('…');
    }
    out
}

fn parse_unload_args(raw: &str) -> (bool, Vec<&str>) {
    let mut purge = false;
    let mut targets = Vec::new();
    for tok in raw
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|s| !s.is_empty())
    {
        if matches!(tok, "-f" | "--force") {
            purge = true;
        } else {
            targets.push(tok);
        }
    }
    (purge, targets)
}

async fn fetch_dlmod_target(target: &str, repos: &[String]) -> Result<Vec<u8>, String> {
    if target.starts_with("https://") {
        let url = normalize_module_url(target);
        return download(url).await.map_err(|e| e.to_string());
    }
    let (base, exts): (&str, &[&str]) = if let Some(s) = target.strip_suffix(".wasm") {
        (s, &["wasm"])
    } else if let Some(s) = target.strip_suffix(".py") {
        (s, &["py"])
    } else {
        (target, &["wasm", "py"])
    };
    if !valid_repo_module_name(base) {
        return Err("Некорректный URL или имя модуля".into());
    }
    if repos.is_empty() {
        return Err("Нет добавленных репозиториев".into());
    }
    let lower = base.to_lowercase();
    let candidates: Vec<&str> = if lower == base {
        vec![base]
    } else {
        vec![base, lower.as_str()]
    };
    for repo in repos {
        for cand in &candidates {
            for ext in exts {
                if let Ok(bytes) = download(format!("{repo}/{cand}.{ext}")).await {
                    return Ok(bytes);
                }
            }
        }
    }
    Err("Модуль недоступен в репозитории".into())
}

pub(super) async fn install_repo(
    index: usize,
    plugins: &mut crate::plugins::Plugins,
    s: &mut Settings,
) -> Reply {
    let Some(repo) = s.ui.repos.get(index).cloned() else {
        return Ok("🚫 Репозиторий не найден".into());
    };
    let list = String::from_utf8(download(format!("{repo}/full.txt")).await?)?;
    let mut loaded = 0usize;
    let mut failed: Vec<(String, String)> = Vec::new();
    let mut names = std::collections::BTreeSet::new();
    for line in list.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (name, explicit_ext) = if let Some(n) = line.strip_suffix(".wasm") {
            (n, Some("wasm"))
        } else if let Some(n) = line.strip_suffix(".py") {
            (n, Some("py"))
        } else {
            (line, None)
        };
        if !valid_repo_module_name(name) {
            return Ok("🚫 Неверный формат full.txt".into());
        }
        names.insert((name, explicit_ext));
        if names.len() > 64 {
            return Ok("🚫 В репозитории более 64 модулей".into());
        }
    }
    for (name, explicit_ext) in names {
        let fetched = match explicit_ext {
            Some(ext) => download(format!("{repo}/{name}.{ext}"))
                .await
                .map_err(|e| e.to_string()),
            None => match download(format!("{repo}/{name}.wasm")).await {
                Ok(b) => Ok(b),
                Err(_) => download(format!("{repo}/{name}.py"))
                    .await
                    .map_err(|e| e.to_string()),
            },
        };
        match fetched {
            Ok(bytes) => match install(bytes, plugins, s, false).await {
                Ok(_) => loaded += 1,
                Err(e) => failed.push((name.to_owned(), short_reason(&e))),
            },
            Err(e) => failed.push((name.to_owned(), short_reason(&e))),
        }
    }
    plugins.sync(s);
    let mut out = format!(
        "🪐 <b>Загружено модулей: {loaded}. Ошибок: {}.</b>",
        failed.len()
    );
    if !failed.is_empty() {
        let details = failed
            .iter()
            .map(|(n, reason)| format!("▫️ <code>{}</code>: {}", escape(n), escape(reason)))
            .collect::<Vec<_>>()
            .join("\n");
        out.push_str(&format!("\n<blockquote expandable>{details}</blockquote>"));
    }
    Ok(out)
}

pub async fn run(ctx: Context<'_>) -> Reply {
    if ctx.cmd == "dlmall" {
        if ctx.settings.ui.repos.is_empty() {
            return Ok("🚫 <b>Сначала добавь репозиторий через addrepo</b>".into());
        }
        if let Some(index) = ctx
            .args
            .parse::<usize>()
            .ok()
            .and_then(|i| i.checked_sub(1))
        {
            return install_repo(index, &mut ctx.runtime.plugins, ctx.settings).await;
        }
        if ctx.runtime.bot.is_some() {
            return config::open(&ctx, "dlmall").await;
        }
        let rows = ctx
            .settings
            .ui
            .repos
            .iter()
            .enumerate()
            .map(|(i, r)| {
                format!(
                    "<code>{}dlmall {}</code> {}",
                    escape(&ctx.settings.prefix.to_string()),
                    i + 1,
                    escape(r)
                )
            })
            .collect::<Vec<_>>();
        return Ok(format!(
            "🗂️ <b>Выбери репозиторий, из которого установить все модули:</b>\n{}",
            rows.join("\n")
        ));
    }
    let plugins = &mut ctx.runtime.plugins;
    let p = escape(&ctx.settings.prefix.to_string());
    let (name, format) = match ctx.args.rsplit_once(' ') {
        Some((name, flag @ ("--rs" | "--standalone"))) if ctx.cmd == "ml" => (name.trim(), flag),
        _ => (ctx.args, ""),
    };
    let name = name.to_lowercase();
    let key = plugins.find(&name).map(|(key, _)| key.clone());
    match ctx.cmd {
        "repos" => {
            if ctx.settings.ui.repos.is_empty() {
                return Ok("📦 <b>Дополнительных репозиториев нет</b>".into());
            }
            Ok(ctx
                .settings
                .ui
                .repos
                .iter()
                .map(|r| format!("📦 <code>{}</code>", escape(r)))
                .collect::<Vec<_>>()
                .join("\n"))
        }
        "addrepo" | "delrepo" => {
            let raw = ctx.args.trim().trim_end_matches('/');
            let url = if raw.contains("://") {
                raw.to_owned()
            } else {
                format!("https://{raw}")
            };
            let Some(host) = url
                .strip_prefix("https://")
                .and_then(|s| s.split('/').next())
                .filter(|s| !s.is_empty())
            else {
                return Ok("🚫 <b>Укажи HTTPS-адрес репозитория</b>".into());
            };
            if host.contains('@') || url.contains(['?', '#']) || url.contains(char::is_whitespace) {
                return Ok("🚫 <b>Неверный адрес репозитория</b>".into());
            }
            let mut next = ctx.settings.clone();
            let action = if ctx.cmd == "addrepo" {
                if next.ui.repos.contains(&url) {
                    return Ok("🚫 <b>Репозиторий уже добавлен</b>".into());
                }
                if next.ui.repos.len() >= 10 {
                    return Ok("🚫 Лимит: 10 репозиториев".into());
                }
                let raw_list = match download(format!("{url}/full.txt")).await {
                    Ok(bytes) => bytes,
                    Err(e) => {
                        return Ok(format!(
                            "🚫 <b>Не удалось получить</b> <code>{}/full.txt</code>: {}",
                            escape(&url),
                            escape(&short_reason(&e.to_string()))
                        ));
                    }
                };
                if std::str::from_utf8(&raw_list).is_err() {
                    return Ok(format!(
                        "🚫 <b>Неверный формат</b> <code>{}/full.txt</code>",
                        escape(&url)
                    ));
                }
                next.ui.repos.push(url.clone());
                "добавлен"
            } else {
                if !next.ui.repos.contains(&url) {
                    return Ok("🚫 <b>Репозиторий не добавлен</b>".into());
                }
                next.ui.repos.retain(|r| r != &url);
                "удалён"
            };
            ctx.settings.replace(next)?;
            Ok(format!(
                "<tg-emoji emoji-id=5784993237412351403>✅</tg-emoji> <b>Репозиторий</b> <code>{}</code> <b>{action}</b>",
                escape(&url)
            ))
        }
        "enable" | "disable" => {
            let Some(name) = key.or_else(|| help::lookup(&name).map(str::to_string)) else {
                return Ok("🚫 Модуль не существует".into());
            };
            if required(&name) {
                return Ok("🔒 Это обязательный модуль".into());
            }
            let mut next = ctx.settings.clone();
            let status = if ctx.cmd == "enable" {
                next.disabled.remove(&name);
                "включён"
            } else {
                next.disabled.insert(name.clone());
                "отключён"
            };
            ctx.settings.replace(next)?;
            Ok(format!("{name}: {status}"))
        }
        "unloadmod" | "ulm" => {
            let (purge, targets) = parse_unload_args(ctx.args);
            if targets.is_empty() {
                return Ok("🚫 <b>Внешний модуль не найден</b>".into());
            }
            let db_dir = plugins.db_dir();
            let mut next = ctx.settings.clone();
            let mut unloaded = Vec::new();
            let mut missing = Vec::new();
            let mut seen = std::collections::BTreeSet::new();
            for query in &targets {
                let q = query.to_lowercase();
                let Some((id, mod_name)) = plugins
                    .find(&q)
                    .map(|(k, p)| (k.clone(), p.info.name.clone()))
                else {
                    missing.push((*query).to_owned());
                    continue;
                };
                if !seen.insert(id.clone()) {
                    continue;
                }
                plugins.remove(&id)?;
                if purge {
                    let db_file = db_dir.join(format!("{id}.json"));
                    let _ = std::fs::remove_file(&db_file);
                    let _ = std::fs::remove_file(db_file.with_extension("json.tmp"));
                    let prefix_name = format!("{mod_name}.");
                    let prefix_id = format!("{id}.");
                    next.options
                        .retain(|k, _| !k.starts_with(&prefix_name) && !k.starts_with(&prefix_id));
                }
                unloaded.push(id);
            }
            plugins.sync(ctx.settings);
            if purge && !unloaded.is_empty() {
                ctx.settings.replace(next)?;
            }
            if unloaded.is_empty() {
                if missing.len() == 1 {
                    return Ok("🚫 <b>Внешний модуль не найден</b>".into());
                }
                let list = missing
                    .iter()
                    .map(|m| format!("<code>{}</code>", escape(m)))
                    .collect::<Vec<_>>()
                    .join(", ");
                return Ok(format!("🚫 <b>Модули не найдены:</b> {list}"));
            }
            let purge_note = if purge {
                " (БД и настройки удалены)"
            } else {
                ""
            };
            if targets.len() == 1 && unloaded.len() == 1 && missing.is_empty() {
                return Ok(format!(
                    "☃️ <b>Модуль {} выгружен{purge_note}.</b>",
                    escape(&unloaded[0])
                ));
            }
            let list = unloaded
                .iter()
                .map(|id| format!("<code>{}</code>", escape(id)))
                .collect::<Vec<_>>()
                .join(", ");
            let mut out = format!(
                "☃️ <b>Выгружено ({}){purge_note}:</b> {list}",
                unloaded.len()
            );
            if !missing.is_empty() {
                let miss = missing
                    .iter()
                    .map(|m| format!("<code>{}</code>", escape(m)))
                    .collect::<Vec<_>>()
                    .join(", ");
                out.push_str(&format!("\n🚫 <b>Не найдены:</b> {miss}"));
            }
            Ok(out)
        }
        "clearmodules" => {
            if name != "confirm" {
                if ctx.runtime.bot.is_some() {
                    return config::open(&ctx, "clearmodules").await;
                }
                return Ok(format!(
                    "Удалить внешние модули? <code>{p}clearmodules confirm</code>"
                ));
            }
            for key in plugins.items.keys().cloned().collect::<Vec<_>>() {
                plugins.remove(&key)?;
                plugins.sync(ctx.settings);
            }
            Ok("✅ <b>Все внешние модули выгружены</b>".into())
        }
        "ml" => {
            if ctx.args == "--sdk" {
                let data = crate::convert::sdk_source();
                let file = ctx
                    .client
                    .upload_stream(&mut data.as_slice(), data.len(), "ratko_compat.rs".into())
                    .await?;
                ctx.msg.reply(InputMessage::new().document(file)).await?;
                return Ok(
                    "📁 <code>ratko_compat.rs</code> — положи рядом с исходником модуля.".into(),
                );
            }
            let Some(id) = key else {
                return Ok("⚠️ <b>Укажи внешний модуль</b>".into());
            };
            let (data, ext) = if !format.is_empty() {
                let Ok(src) = plugins.source(&id) else {
                    return Ok("🚫 Нет сохранённого исходника Rust".into());
                };
                let src = if format == "--standalone" {
                    crate::convert::standalone(src)?
                } else {
                    src
                };
                (src, "rs")
            } else {
                (plugins.export(&id)?, "wasm")
            };
            let file = ctx
                .client
                .upload_stream(&mut data.as_slice(), data.len(), format!("{id}.{ext}"))
                .await?;
            ctx.msg.reply(InputMessage::new().document(file)).await?;
            let mut status = format!("📁 <code>{id}.{ext}</code> · {} байт", data.len());
            if ext == "rs" && crate::convert::uses_compat(&data) {
                status.push_str(&format!("\nSDK: <code>{p}ml --sdk</code>\nВсё одним файлом: <code>{p}ml {id} --standalone</code>"));
            }
            Ok(status)
        }
        _ => {
            let mut native_only = ctx.args.trim() == "--native";
            let bytes = if matches!(ctx.cmd, "dlmod" | "dlm") {
                native_only = false;
                let mut targets = Vec::new();
                for tok in ctx.args.split_whitespace() {
                    if tok == "--native" {
                        native_only = true;
                    } else {
                        targets.push(tok);
                    }
                }
                if targets.is_empty() {
                    return Ok(format!("⚠️ <code>{p}dlmod https://…/module.wasm</code>"));
                }
                if targets.len() > 10 {
                    return Ok("🚫 <b>Лимит: не более 10 модулей за одну команду</b>".into());
                }
                if targets.len() > 1 {
                    let _ = ctx
                        .msg
                        .edit(format!("⏳ Загружаю {} модул(-я/-ей)…", targets.len()))
                        .await;
                    let mut loaded = Vec::new();
                    let mut failed = Vec::new();
                    let mut last_error = None;
                    for target in &targets {
                        match fetch_dlmod_target(target, &ctx.settings.ui.repos).await {
                            Ok(bytes) => match install(bytes, plugins, ctx.settings, native_only)
                                .await
                            {
                                Ok((id, _)) => loaded.push(plugins.items[&id].info.name.clone()),
                                Err(e) => {
                                    last_error =
                                        Some(format!("Не удалось загрузить {target}\n{e}"));
                                    failed.push(((*target).to_owned(), short_reason(&e)));
                                }
                            },
                            Err(e) => {
                                failed.push(((*target).to_owned(), short_reason(&e)));
                            }
                        }
                    }
                    plugins.sync(ctx.settings);
                    if let Some(err) = last_error {
                        ctx.runtime.module_error = Some(err);
                    }
                    let mut out =
                        format!("🪐 <b>Загружено: {} из {}</b>", loaded.len(), targets.len());
                    if !loaded.is_empty() {
                        let ok_list = loaded
                            .iter()
                            .map(|n| format!("✅ <code>{}</code>", escape(n)))
                            .collect::<Vec<_>>()
                            .join("\n");
                        out.push_str(&format!("\n{ok_list}"));
                    }
                    if !failed.is_empty() {
                        let fail_list = failed
                            .iter()
                            .map(|(t, r)| format!("🚫 <code>{}</code>: {}", escape(t), escape(r)))
                            .collect::<Vec<_>>()
                            .join("\n");
                        out.push_str(&format!(
                            "\n<blockquote expandable>{fail_list}</blockquote>"
                        ));
                    }
                    return Ok(out);
                }
                match fetch_dlmod_target(targets[0], &ctx.settings.ui.repos).await {
                    Ok(bytes) => bytes,
                    Err(e) if e == "Некорректный URL или имя модуля" => {
                        return Ok(format!("⚠️ <code>{p}dlmod https://…/module.wasm</code>"));
                    }
                    Err(e) => {
                        return Ok(format!("🚫 <b>{}.</b>", escape(&short_reason(&e))));
                    }
                }
            } else {
                let reply = if matches!(ctx.msg.media(), Some(Media::Document(_))) {
                    None
                } else {
                    ctx.msg.get_reply().await?
                };
                let Some(Media::Document(doc)) = reply.as_ref().unwrap_or(ctx.msg).media() else {
                    return Ok("⚠️ <b>Ответь на документ .py или .wasm</b>".into());
                };
                let Some(size) = doc.size().filter(|&n| n <= MAX_BYTES) else {
                    return Ok(
                        "⚠️ <b>Ответь на файл .wasm до 16 МиБ или .py до 2 МиБ</b>".into(),
                    );
                };
                let filename = escape(doc.name().unwrap_or("Без имени"));
                if size == 0 {
                    return Ok(format!(
                        "🚫 Telegram указал размер 0 байт для <code>{filename}</code>. Отправь файл заново."
                    ));
                }
                let mut download = ctx.client.iter_download(&doc);
                let mut data = Vec::with_capacity(size);
                while data.len() < size {
                    let Some(chunk) = download.next().await? else {
                        break;
                    };
                    if chunk.is_empty() {
                        break;
                    }
                    if chunk.len() > size - data.len() {
                        return Ok(format!(
                            "🚫 Размер <code>{filename}</code> превышает заявленные {size} байт."
                        ));
                    }
                    data.extend_from_slice(&chunk);
                }
                if data.len() != size {
                    return Ok(format!(
                        "🚫 <code>{filename}</code>: загружено {} из {size} байт. Повтори загрузку.",
                        data.len()
                    ));
                }
                data
            };
            let converting = !bytes.starts_with(b"\0asm");
            if converting {
                let _ = ctx
                    .msg
                    .edit("🦀 Переношу модуль на Rust и собираю WASM…")
                    .await;
            }
            let (id, saved) = match install(bytes, plugins, ctx.settings, native_only).await {
                Ok(id) => id,
                Err(e) => {
                    ctx.runtime.module_error = Some(format!("Не удалось загрузить модуль\n{e}"));
                    return Ok(format!(
                        "🚫 <b>Не удалось загрузить модуль</b>\n<code>{}</code>",
                        escape(&e.to_string().chars().take(300).collect::<String>())
                    ));
                }
            };
            plugins.sync(ctx.settings);
            let info = &plugins.items[&id].info;
            let mut answer = format!(
                "<tg-emoji emoji-id=5134452506935427991>🪐</tg-emoji> <b>Модуль</b> <code>{}</code> <b>загружен</b>\n{}",
                escape(&info.name),
                super::help::external_docs(info, &p)
            );
            if converting {
                answer.push_str("\n🦀 Python → Rust → WASM");
                if let Some(summary) = saved {
                    answer.push_str(&format!(
                        "\n{summary}\nИсходник: <code>{p}ml {id} --rs</code>"
                    ))
                }
            }
            if ctx.settings.ui.suggest_subscribe {
                if let Some(channel) = &info.channel {
                    answer.push_str(&format!(
                        "\n\n⭐️ <b>Подписаться на канал разработчика?</b> @{channel}"
                    ));
                }
            }
            Ok(answer)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blob_urls_convert_to_raw() {
        assert_eq!(
            normalize_module_url("https://github.com/user/repo/blob/main/dir/mod.py"),
            "https://raw.githubusercontent.com/user/repo/main/dir/mod.py"
        );
        assert_eq!(
            normalize_module_url("https://gitlab.com/group/repo/-/blob/main/mod.py"),
            "https://gitlab.com/group/repo/-/raw/main/mod.py"
        );
        assert_eq!(
            normalize_module_url("https://gitlab.com/group/repo/blob/main/mod.py"),
            "https://gitlab.com/group/repo/raw/main/mod.py"
        );
        assert_eq!(
            normalize_module_url("https://example.org/mod.wasm"),
            "https://example.org/mod.wasm"
        );
    }

    #[test]
    fn repo_names_and_unload_args_parse() {
        assert!(valid_repo_module_name("hello"));
        assert!(valid_repo_module_name("my-mod"));
        assert!(valid_repo_module_name("sub/my-mod_1"));
        assert!(!valid_repo_module_name("/leading"));
        assert!(!valid_repo_module_name("trailing/"));
        assert!(!valid_repo_module_name("../evil"));
        assert!(!valid_repo_module_name("a/../b"));
        assert!(!valid_repo_module_name("a//b"));
        assert!(!valid_repo_module_name(""));

        assert_eq!(parse_unload_args("-f a, b c"), (true, vec!["a", "b", "c"]));
        assert_eq!(
            parse_unload_args("foo,bar --force"),
            (true, vec!["foo", "bar"])
        );
        assert_eq!(parse_unload_args("hello"), (false, vec!["hello"]));
    }
}
