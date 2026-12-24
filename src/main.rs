mod commands;
mod convert;
mod forum;
mod modules;
mod native_deps;
mod plugin_host;
mod plugins;
mod rich;
mod runtime;

use commands::Settings;
use grammers_client::{Client, SignInError, update::Update};
use grammers_mtsender::SenderPool;
use grammers_session::storages::SqliteSession;
use rpassword::prompt_password;
use std::{env, fs, sync::Arc, time::Instant};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    if env::args().nth(1).as_deref() == Some("--tl-schema") {
        let (methods, types) = convert::schema_counts();
        println!("Telegram TL: {methods} сигнатур методов, {types} конструкторов");
        println!(
            "Дополнительные запросы по схеме: {}",
            plugin_host::catalog_count()
        );
        return Ok(());
    }
    if env::args().nth(1).as_deref() == Some("--convert-worker") {
        return Ok(convert::worker()?);
    }
    std::sync::LazyLock::force(&plugin_host::STARTED);
    if env::args().nth(1).as_deref() == Some("--verify-wasm") {
        let path = env::args().nth(2).ok_or("Укажи путь к .wasm")?;
        let arg = env::args().nth(3).unwrap_or_default();
        let bytes = fs::read(path)?;
        let dir = tempfile::tempdir()?;
        let mut plugins = plugins::Plugins::open(dir.path())?;
        let id = plugins.install(&bytes, &Default::default())?;
        let plugin = &plugins.items[&id];
        if arg == "--all" && env::args().nth(4).is_none() {
            let mut handlers = plugin.info.commands.keys().cloned().collect::<Vec<_>>();
            if plugin.info.watch_mode.is_some() {
                handlers.push("__watch".into());
            }
            for event in &plugin.info.events {
                handlers.push(
                    match event.as_str() {
                        "NewMessage" => "__event_new",
                        "MessageEdited" => "__event_edit",
                        "MessageDeleted" => "__event_delete",
                        "MessageRead" => "__event_read",
                        "ChatAction" => "__event_action",
                        "UserUpdate" => "__event_user",
                        "Raw" => "__event_raw",
                        _ => continue,
                    }
                    .into(),
                );
            }
            for lp in &plugin.info.loops {
                handlers.push(format!("__loop:{}", lp.name));
            }
            for cmd in handlers {
                for input in ["", "тест 123", "2"] {
                    let (status, detail) =
                        match plugin.preview(&cmd, input, &Default::default(), None, 1) {
                            Err(e) => ("error", e.to_string()),
                            Ok((text, inline)) => {
                                if let Some(form) = inline.form {
                                    match modules::verify_buttons(plugin, form.clone(), &[0]) {
                                        Ok(s) => ("inline", s),
                                        Err(e) if e.to_string() == "Нет такой кнопки" => {
                                            ("form", text)
                                        }
                                        Err(e) => ("callback_error", e.to_string()),
                                    }
                                } else if text.trim().is_empty() {
                                    ("empty", text)
                                } else {
                                    ("reply", text)
                                }
                            }
                        };
                    println!(
                        "{}",
                        serde_json::json!({"handler":cmd,"input":input,"status":status,"detail":detail.chars().take(240).collect::<String>()})
                    );
                }
            }
            return Ok(());
        }
        let mut cmd = env::args()
            .nth(4)
            .or_else(|| plugin.info.commands.keys().next().cloned())
            .ok_or("У модуля нет команд")?;
        if plugin.info.events.contains(&cmd) {
            cmd = match cmd.as_str() {
                "NewMessage" => "__event_new",
                "MessageEdited" => "__event_edit",
                "MessageDeleted" => "__event_delete",
                "MessageRead" => "__event_read",
                "ChatAction" => "__event_action",
                "UserUpdate" => "__event_user",
                "Raw" => "__event_raw",
                _ => return Err("Неизвестное событие".into()),
            }
            .into();
        } else if !plugin.info.commands.contains_key(&cmd) {
            return Err("Команда отсутствует в манифесте".into());
        }
        let clicks = env::args()
            .skip(5)
            .map(|s| s.parse::<usize>())
            .collect::<Result<Vec<_>, _>>()?;
        let (reply, inline) = plugin.preview(&cmd, &arg, &Default::default(), None, 1)?;
        if let Some(form) = inline.form {
            println!(
                "Inline: {}",
                modules::verify_buttons(plugin, form, &clicks)?
            );
        } else if !clicks.is_empty() {
            return Err("Модуль не вернул inline-форму".into());
        }
        let preview: String = reply.replace('\n', " | ").chars().take(140).collect();
        println!(
            "OK id={id} name={} cmds={} opts={} watch={:?} -> {preview}",
            plugin.info.name,
            plugin.info.commands.len(),
            plugin.info.options.len(),
            plugin.info.watch_mode,
        );
        return Ok(());
    }
    let base = env::current_dir()?;
    if let Some(name) = env::args().skip_while(|arg| arg != "--account").nth(1) {
        let path = modules::profile(&base, &name)?;
        fs::create_dir_all(&path)?;
        env::set_current_dir(path)?;
    }
    let api_id = match env::var("API_ID") {
        Ok(value) => value,
        Err(_) => prompt_password("API_ID: ")?,
    }
    .trim()
    .parse()?;
    let mut notice = None;
    while run(&base, api_id, &mut notice).await? {}
    Ok(())
}

async fn run(
    base: &std::path::Path,
    api_id: i32,
    notice: &mut Option<runtime::Restart>,
) -> Result<bool, Box<dyn std::error::Error>> {
    let mut runtime = runtime::Runtime::default();
    runtime.base = base.into();
    let mut dir = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut dir, 0o700);
    dir.recursive(true).create(".ratko")?;
    let mut settings = Settings::load()?;
    let session = Arc::new(SqliteSession::open(".ratko/account.session").await?);
    let SenderPool {
        runner,
        handle,
        updates,
    } = SenderPool::new(session, api_id);
    let client = Client::new(handle.clone());
    let task = tokio::spawn(runner.run());
    if !client.is_authorized().await? {
        let hash = match env::var("API_HASH") {
            Ok(value) => value,
            Err(_) => prompt_password("API_HASH: ")?,
        };
        let phone = prompt_password("Телефон с кодом страны: ")?;
        let token = client.request_login_code(phone.trim(), hash.trim()).await?;
        let code = prompt_password("Код Telegram: ")?;
        match client.sign_in(&token, code.trim()).await {
            Err(SignInError::PasswordRequired(token)) => {
                client
                    .check_password(token, prompt_password("Пароль 2FA: ")?)
                    .await?;
            }
            Err(e) => return Err(e.into()),
            Ok(_) => {}
        }
    }
    let me = client.get_me().await?;
    let owner = me.id();
    let me_id = owner.bot_api_dialog_id().unwrap_or(0);
    let owner_name = me.full_name();
    let username = me.username().unwrap_or("").to_lowercase();
    let premium = matches!(&me.raw,grammers_client::tl::enums::User::User(user) if user.premium);
    let mut companion = match modules::Companion::connect(&client, owner, api_id).await {
        Ok(bot) => bot,
        Err(e) => {
            eprintln!("Inline-бот недоступен: {e}");
            None
        }
    };
    runtime.bot = companion.as_ref().map(|bot| bot.peer);
    plugin_host::set_account(
        me_id,
        &owner_name,
        &username,
        premium,
        runtime.bot.and_then(|b| b.id.bare_id()),
    );
    plugin_host::set_companion(
        me_id,
        companion.as_ref().and_then(modules::Companion::log_api),
    );
    let links = !premium && settings.ui.exteragram_emoji;
    if let Some(prev) = notice.as_ref() {
        if let Err(e) = modules::Companion::restart_status(
            companion.as_ref(),
            &client,
            &settings,
            prev,
            None,
            links,
        )
        .await
        {
            eprintln!("Статус запуска: {e}")
        }
    }
    let dir = std::path::Path::new(".ratko/modules");
    runtime.plugins = if notice.as_ref().is_some_and(|n| n.secure) {
        plugins::Plugins::boot(dir, true)?
    } else {
        plugins::Plugins::open(dir)?
    };
    runtime.plugins.sync(&mut settings);
    if let Some(prev) = notice.take() {
        if let Err(e) = modules::Companion::restart_status(
            companion.as_ref(),
            &client,
            &settings,
            &prev,
            Some(runtime.plugins.items.len()),
            links,
        )
        .await
        {
            eprintln!("Статус перезапуска: {e}")
        }
    }
    if let Some(bot) = &companion {
        if let Err(e) = bot.offer_backup(&client, &mut settings).await {
            eprintln!("Меню резервных копий: {e}")
        }
    }
    let start = Instant::now();
    let mut stream = client
        .stream_updates(updates, Default::default())
        .await
        .map_err(|e| e as Box<dyn std::error::Error>)?;
    println!("Ratko запущен. Справка: {}help", settings.prefix);
    if env::args().any(|a| a == "--check-tl") {
        let client = client.clone();
        tokio::spawn(async move {
            match plugin_host::check_tl(&client).await {
                Ok(n) => println!("TL check help.GetCountriesList: {n}"),
                Err(e) => eprintln!("TL check: {e}"),
            }
        });
    }
    let log_tx = forum::start(
        client.clone(),
        owner,
        runtime.bot,
        companion.as_ref().and_then(modules::Companion::log_api),
        premium,
    );
    log_tx.record(&settings, "Ratko запущен", None);
    if env::args().any(|a| a == "--check-inline") {
        modules::verify_inline(&client, &mut runtime, &settings);
    }
    let mut disconnected = false;
    let mut heartbeat = tokio::time::interval(std::time::Duration::from_secs(60));
    let mut updates_timer = tokio::time::interval(std::time::Duration::from_secs(3600));
    let mut loop_timer = tokio::time::interval(std::time::Duration::from_secs(5));
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop_timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        let update = tokio::select! {
            _ = tokio::signal::ctrl_c() => break,
            _=loop_timer.tick()=>{
                if !runtime.suspended_until.is_some_and(|t| Instant::now() < t) {
                    let tasks: Vec<(String, String)> = runtime
                        .plugins
                        .items
                        .iter()
                        .filter(|(id, _)| !settings.disabled.contains(*id))
                        .flat_map(|(id, p)| {
                            p.due_loops().into_iter().map(move |name| (id.clone(), name))
                        })
                        .collect();
                    let db_dir = runtime.plugins.db_dir();
                    let lang = settings
                        .ui
                        .languages
                        .first()
                        .cloned()
                        .unwrap_or_else(|| "ru".into());
                    let links = !premium && settings.ui.exteragram_emoji;
                    for (id, name) in tasks {
                        let Some(plugin) = runtime.plugins.items.get(&id) else {
                            continue;
                        };
                        let cmd = format!("__loop:{name}");
                        match plugin
                            .call_live(
                                &id,
                                db_dir.clone(),
                                client.clone(),
                                None,
                                Some(grammers_session::types::PeerId::self_user().to_ambient_ref()),
                                None,
                                &cmd,
                                "",
                                me_id,
                                &lang,
                                links,
                                &settings.options,
                                None,
                            )
                            .await
                        {
                            Ok(out) => {
                                if !out.dirty_options.is_empty() {
                                    let mut next = settings.clone();
                                    next.options.extend(out.dirty_options);
                                    let _ = settings.replace(next);
                                }
                            }
                            Err(e) => {
                                eprintln!("Loop {id}.{name}: {e}");
                                log_tx.record(&settings, &format!("{id}.{name}"), Some(e.to_string()));
                            }
                        }
                    }
                }
                continue
            }
            _=updates_timer.tick()=>{
                match modules::check_update(&mut runtime).await{
                    Ok(text) if !text.is_empty()=>eprintln!("{}",rich::plain(&text)),
                    Err(e)=>{eprintln!("Автообновление: {e}");log_tx.record(&settings,"Автообновление",Some(format!("{e:?}")))},
                    _=>{}
                }
                if runtime.restart{break}
                continue
            }
            _=heartbeat.tick()=>{
                if let Err(e)=modules::scheduled_backup(&client,&mut settings).await{eprintln!("Резервное копирование: {e}");log_tx.record(&settings,"Backups",Some(format!("{e:?}")))}
                continue
            }
            event=modules::Companion::next(&mut companion)=>{
                match event{
                    Ok(update)=>{
                        if let Some(bot)=companion.as_mut(){
                            if let Err(e)=bot.handle(&client,update,&mut settings,&mut runtime).await{eprintln!("Inline: {e}");log_tx.record(&settings,"Inline",Some(format!("{e:?}")));}
                            if runtime.restart||runtime.stop{break}
                        }
                    }
                    Err(e)=>{eprintln!("Inline: {e}");companion=None;runtime.bot=None;}
                }
                continue
            }
            update = stream.next() => match update {
                Ok(update)=>update,
                Err(e)=>{
                    eprintln!("Связь с Telegram прервалась: {e}. Переподключение через 5 секунд.");
                    disconnected=true;
                    break;
                }
            },
        };
        if runtime.suspended_until.is_some_and(|t| Instant::now() < t) {
            continue;
        }
        let links = !premium && settings.ui.exteragram_emoji;
        modules::dispatch_event(
            &client,
            &update,
            &mut settings,
            &mut runtime,
            me_id,
            links,
            &log_tx,
        )
        .await;
        let Update::NewMessage(msg) = update else {
            continue;
        };
        let own = msg.outgoing() && msg.sender_id() == Some(owner);
        let sender = msg
            .sender_id()
            .and_then(|id| id.bot_api_dialog_id())
            .filter(|_| !own);
        let Some(line) = settings.command_line(msg.text(), sender) else {
            modules::watch(
                &client,
                &msg,
                &mut settings,
                &mut runtime,
                start.elapsed(),
                me_id,
                links,
            )
            .await;
            continue;
        };
        if msg.forward_header().is_some()
            || msg.via_bot_id().is_some()
            || (!own && (msg.outgoing() || settings.access.empty()))
        {
            modules::watch(
                &client,
                &msg,
                &mut settings,
                &mut runtime,
                start.elapsed(),
                me_id,
                links,
            )
            .await;
            continue;
        }
        if own && let std::borrow::Cow::Borrowed(raw) = &line {
            let prefix = &msg.text()[..msg.text().len() - raw.len()];
            if let Some(quoted) = raw.strip_prefix(prefix) {
                let cmd = quoted
                    .split_whitespace()
                    .next()
                    .unwrap_or_default()
                    .split('@')
                    .next()
                    .unwrap_or_default();
                if settings.parse_command(cmd).is_some() {
                    let _ = msg.edit(*raw).await;
                    continue;
                }
            }
        }
        let (text, filter) = modules::Filter::split(&line, settings.ui.grep);
        let (first, rest) = text.split_once(char::is_whitespace).unwrap_or((&text, ""));
        let mut tagged = false;
        let text = if let Some((cmd, tag)) = first.split_once('@') {
            if tag.is_empty() || !(tag.eq_ignore_ascii_case(&username) || (own && tag == "me")) {
                modules::watch(
                    &client,
                    &msg,
                    &mut settings,
                    &mut runtime,
                    start.elapsed(),
                    me_id,
                    links,
                )
                .await;
                continue;
            }
            tagged = true;
            format!("{cmd} {rest}")
        } else {
            text
        };
        let Some((cmd, args)) = settings.parse_command(&text) else {
            modules::watch(
                &client,
                &msg,
                &mut settings,
                &mut runtime,
                start.elapsed(),
                me_id,
                links,
            )
            .await;
            continue;
        };
        if !own {
            let Some(user) = msg
                .sender_id()
                .and_then(|id| id.bot_api_dialog_id())
                .filter(|id| *id > 0)
            else {
                continue;
            };
            let Some(chat) = msg.peer_id().bot_api_dialog_id() else {
                continue;
            };
            if !settings.access.allowed(user, chat, &cmd, &settings) {
                modules::watch(
                    &client,
                    &msg,
                    &mut settings,
                    &mut runtime,
                    start.elapsed(),
                    me_id,
                    links,
                )
                .await;
                continue;
            }
            if !tagged
                && !settings.ui.untagged(user, chat, &cmd)
                && !settings.access.direct(user, &cmd)
            {
                modules::watch(
                    &client,
                    &msg,
                    &mut settings,
                    &mut runtime,
                    start.elapsed(),
                    me_id,
                    links,
                )
                .await;
                continue;
            }
        }
        if cmd != "unblacklist" && settings.blocked(&msg.peer_id().to_string()) {
            continue;
        }
        if (!own
            || (settings.ui.protection
                && !runtime
                    .unprotected_until
                    .is_some_and(|t| Instant::now() < t)))
            && !runtime.accept(start.elapsed())
        {
            continue;
        }
        runtime.rich_response = None;
        let ctx = modules::Context {
            runtime: &mut runtime,
            client: &client,
            msg: &msg,
            settings: &mut settings,
            cmd: &cmd,
            args: &args,
            seconds: start.elapsed().as_secs(),
            me_id,
            owner_name: &owner_name,
            links,
        };
        let result = modules::dispatch(ctx).await;
        let error = runtime
            .module_error
            .take()
            .or_else(|| result.as_ref().err().map(|e| e.to_string()));
        runtime.record(&cmd, error.is_none());
        if !matches!(cmd.as_str(), "logs" | "clearlogs") {
            log_tx.record(&settings, &cmd, error);
        }
        let success = result.is_ok();
        let response = match result {
            Ok(text) => text,
            Err(e) => {
                eprintln!("{cmd}: {e}");
                "Ошибка выполнения команды".into()
            }
        };
        if response.is_empty() && runtime.rich_response.as_ref().is_none_or(String::is_empty) {
            continue;
        }
        if own
            && success
            && filter.is_none()
            && modules::deliver(
                &client,
                &msg,
                &mut runtime,
                &settings,
                &cmd,
                &response,
                premium,
            )
            .await
        {
            continue;
        }
        if response.is_empty() {
            continue;
        }
        let formatted = matches!(
            cmd.as_str(),
            "help"
                | "watchers"
                | "watcher"
                | "watcherbl"
                | "setlang"
                | "dllangpack"
                | "api_fw_protection"
                | "suspend_api_protect"
                | "dlmall"
                | "support"
                | "suspend"
                | "cleardb"
                | "clearmodule"
                | "ffmpeg"
                | "шакал"
                | "shakal"
                | "settings"
                | "nonickcmd"
                | "nonickuser"
                | "nonickchat"
                | "nonickcmds"
                | "nonickusers"
                | "nonickchats"
                | "installation"
                | "ubinfo"
                | "heroku"
                | "source"
                | "changelog"
                | "update"
                | "rollback"
                | "ubstop"
                | "restart"
                | "addrepo"
                | "delrepo"
                | "repos"
                | "tr"
                | "config"
                | "fconfig"
                | "cfg"
                | "fcfg"
                | "ml"
                | "loadmod"
                | "lm"
                | "dlmod"
                | "dlm"
                | "unloadmod"
                | "ulm"
                | "clearmodules"
                | "modules"
                | "helphide"
                | "ping"
                | "info"
                | "ratko"
                | "aliases"
                | "setprefix"
                | "blacklist"
                | "unblacklist"
                | "addalias"
                | "delalias"
                | "security"
                | "sgroups"
                | "sgroup"
                | "newsgroup"
                | "delsgroup"
                | "sgroupadd"
                | "sgroupdel"
                | "tsec"
                | "tsecrm"
                | "tsecclr"
                | "blacklistuser"
                | "unblacklistuser"
                | "ownerlist"
                | "owneradd"
                | "ownerrm"
                | "querysec"
                | "inlinesec"
                | "logs"
                | "clearlogs"
                | "set_backup_period"
                | "backupdb"
                | "restoredb"
                | "backupmods"
                | "restoremods"
                | "backupall"
                | "restoreall"
        ) || runtime.plugins.find(&cmd).is_some_and(|(_, p)| p.info.html);
        let links = !premium && settings.ui.exteragram_emoji;
        let message = if let Some(filter) = filter {
            let text = if formatted {
                rich::plain(&response)
            } else {
                response
            };
            rich::render(&filter.apply(&text))
        } else if formatted {
            rich::render_for(&response, links)
        } else {
            response.into()
        };
        let result = if own {
            msg.edit(message).await
        } else {
            msg.reply(message).await.map(|_| ())
        };
        if let Err(e) = result {
            eprintln!("{e}")
        }
        if let Some(name) = runtime.switch_profile.take() {
            let answer = prompt_password(format!(
                "Перейти в профиль {name}? Введи yes для подтверждения: "
            ))
            .unwrap_or_default();
            if answer.trim() == "yes" {
                runtime.switch_profile = Some(name);
                runtime.restart = true;
            }
        }
        if let Some(name) = runtime.setup_inline.take() {
            match modules::Companion::pair(&client, owner, api_id, &name).await {
                Ok(bot) => {
                    runtime.bot = Some(bot.peer);
                    companion = Some(bot);
                    println!("Inline-бот подключён")
                }
                Err(e) => eprintln!("Ошибка подключения inline-бота: {e}"),
            }
        }
        if runtime.restart || runtime.stop {
            break;
        }
    }
    *notice = runtime.notice.take();
    if let Err(e) = stream.sync_update_state().await {
        eprintln!("Ошибка сохранения состояния: {e}")
    }
    handle.quit();
    if let Err(e) = task.await {
        eprintln!("Telegram: {e}")
    }
    if let Some(name) = runtime.switch_profile {
        drop(companion);
        env::set_current_dir(modules::profile(base, &name)?)?;
    }
    if runtime.reload_binary {
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            return Err(std::process::Command::new("./.ratko/releases/current")
                .env("API_ID", api_id.to_string())
                .exec()
                .into());
        }
    }
    if disconnected {
        tokio::select! {
            _=tokio::signal::ctrl_c()=>return Ok(false),
            _=tokio::time::sleep(std::time::Duration::from_secs(5))=>return Ok(true),
        }
    }
    Ok(runtime.restart)
}
