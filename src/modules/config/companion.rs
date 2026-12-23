use super::*;
use grammers_client::{
    SenderPool,
    client::UpdateStream,
    update::{Article, CallbackQuery, InlineQuery, Update},
};
use grammers_session::{
    storages::SqliteSession,
    types::{PeerId, PeerRef},
};
use std::{collections::BTreeMap, env, sync::Arc};
pub(super) type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
use super::bot_api::Api;
use crate::runtime::{Restart, RestartTarget};
use grammers_client::tl;
use serde_json::Value;
const HOURS: [u8; 9] = [1, 2, 4, 6, 8, 12, 24, 48, 168];

fn settings_page(s: &Settings, path: &str) -> Page {
    // Shorten raw values before HTML escaping, only in the module overview.
    let mut preview = None;
    for &(key, _, _) in OPTIONS {
        if key.split_once('.').map(|p| p.0) != Some(path) {
            continue;
        }
        let raw = value(s, key);
        if let Some((end, _)) = raw.char_indices().nth(200) {
            preview
                .get_or_insert_with(|| s.clone())
                .options
                .insert(key.into(), format!("{}…", &raw[..end]));
        }
    }
    let mut screen = page(preview.as_ref().unwrap_or(s), path);
    if let Some((default, _)) = option(s, path) {
        let hint = match default {
            "true" | "false" => "true / false",
            _ if path == "Tester.tglog_level" => "ALL / DEBUG / INFO / WARNING / ERROR / CRITICAL / DISABLE",
            _ if path.ends_with(".banner_url") => "HTTPS-ссылка или None",
            _ if path == "Translator.provider" => "telegram / google",
            _ if path == "Updater.GIT_ORIGIN_URL" || path == "Loader.MODULES_REPO" => "HTTPS-ссылка репозитория",
            _ if path.starts_with("APILimiter.") => "Положительное целое число",
            _ if path.ends_with(".custom_message") => "Текст до 1200 единиц UTF-16",
            _ if s.defaults.contains_key(path) => "Значение до 512 байт (одна строка)",
            _ => "Текст до 100 символов",
        };
        screen.text.push_str(&format!("\n\nℹ️ {hint}"));
    }
    screen
}

fn invalid_input(s: &Settings, key: &str, error: &str) -> Page {
    let mut screen = settings_page(s, key);
    screen.text = format!("{}\n\n{}", validation_error(s, error), screen.text);
    screen
}

#[cfg(test)]
mod settings_tests {
    use super::*;

    fn settings() -> Settings {
        serde_json::from_str(r#"{"prefix":".","aliases":{},"blocked":[]}"#).unwrap()
    }

    #[test]
    fn overview_shortens_unicode_before_escaping_only() {
        let mut s = settings();
        let raw = format!("{}<", "🌙".repeat(199));
        apply_option(&mut s, "Tester", "custom_message", &raw).unwrap();
        assert!(!settings_page(&s, "Tester").text.contains("…"));
        let full = format!("{raw}tail");
        apply_option(&mut s, "Tester", "custom_message", &full).unwrap();
        assert!(settings_page(&s, "Tester").text.contains("&lt;…"));
        let card = settings_page(&s, "Tester.custom_message");
        assert!(card.text.contains("&lt;tail"));
        assert_eq!(value(&s, "Tester.custom_message"), full);
    }

    #[test]
    fn rejected_banner_keeps_edit_controls_and_explains_format() {
        let mut s = settings();
        let err = apply_option(&mut s, "Help", "banner_url", "http://example.org").unwrap_err();
        let screen = invalid_input(&s, "Help.banner_url", err);
        assert!(screen.text.contains(err));
        assert!(screen.text.contains("HTTPS-ссылка или None"));
        assert_eq!(screen.rows.len(), 2);
        assert!(s.options.is_empty());
    }
}

fn period_choice(data: &str) -> Option<u8> {
    data.strip_prefix("cfg:period:")?
        .parse()
        .ok()
        .filter(|h| *h == 0 || HOURS.contains(h))
}
enum Transport {
    Native(UpdateStream, Client),
    Http(Api, tokio::sync::mpsc::Receiver<Value>),
}
pub enum Event {
    Native(Update),
    Http(Value),
}
pub(super) enum Endpoint<'a> {
    Query(&'a InlineQuery),
    Click(&'a CallbackQuery),
    Http(&'a Api, &'a str, &'a str),
}
impl Page {
    fn text(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            rows: vec![],
        }
    }
}
impl Endpoint<'_> {
    pub(super) async fn form_result(&self, page: Option<Page>, notice: Option<(String, bool)>) -> Result<()> {
        let (text, alert) = notice.unwrap_or_default();
        match self {
            Self::Click(q) => {
                let response = if alert { q.answer().alert(text) } else { q.answer().text(text) };
                if let Some(p) = page {
                    response.edit(p.message()).await?;
                } else {
                    response.send().await?;
                }
            }
            Self::Http(api, id, msg) => {
                let ack = api.answer_click(id, &text, alert).await;
                if let Some(p) = page { api.edit(msg,p).await?; } else { ack?; }
            }
            _ => return Err("Не callback".into()),
        }
        Ok(())
    }
    async fn rich(&self, html: &str) -> Result<()> {
        use grammers_client::{message::InputRichMessage, tl};
        match self {
            Self::Http(api, id, _) => api.rich(id, html).await?,
            Self::Query(q) => {
                let mut article: tl::enums::InputBotInlineResult =
                    Article::new("Ratko", "Ratko").into();
                if let tl::enums::InputBotInlineResult::Result(result) = &mut article {
                    result.send_message = tl::types::InputBotInlineMessageRichMessage {
                        rich_message: InputRichMessage::html(html).raw,
                        reply_markup: None,
                    }
                    .into();
                }
                q.answer([article]).private().cache_time(0).send().await?;
            }
            _ => return Err("Не inline-запрос".into()),
        }
        Ok(())
    }
    async fn inline(&self, title: &str, page: Page) -> Result<()> {
        match self {
            Self::Query(q) => {
                q.answer([Article::new(title, page.message())])
                    .private()
                    .cache_time(0)
                    .send()
                    .await?
            }
            Self::Http(api, id, _) => api.inline(id, title, page).await?,
            _ => return Err("Не inline-запрос".into()),
        }
        Ok(())
    }
    async fn ack(&self, text: &str) -> Result<()> {
        match self {
            Self::Click(q) => q.answer().text(text).send().await?,
            Self::Http(api, id, _) => api.ack(id, text).await?,
            _ => return Err("Не callback".into()),
        }
        Ok(())
    }
    async fn edit(&self, page: Page) -> Result<()> {
        match self {
            Self::Click(q) => q.answer().edit(page.message()).await?,
            Self::Http(api, id, msg) => {
                let _ = api.ack(id, "").await;
                api.edit(msg, page).await?
            }
            _ => return Err("Не callback".into()),
        }
        Ok(())
    }
}

pub struct Companion {
    runner: tokio::task::AbortHandle,
    stream: Transport,
    owner: PeerId,
    pub peer: PeerRef,
    pending: BTreeMap<i64, (String, String)>,
}
impl Drop for Companion {
    fn drop(&mut self) {
        self.runner.abort()
    }
}
impl Companion {
    pub(crate) fn log_api(&self)->Option<Api>{
        match &self.stream{Transport::Http(api,_)=>Some(api.clone()),_=>None}
    }
    pub async fn restart_status(
        bot: Option<&Self>,
        user: &Client,
        s: &Settings,
        notice: &Restart,
        loaded: Option<usize>,
        links: bool,
    ) -> Result<()> {
        let missing = if notice.secure {
            0
        } else {
            notice
                .modules
                .saturating_sub(loaded.unwrap_or(notice.modules))
        };
        let key = match (loaded, notice.secure, missing) {
            (None, _, _) => "updater.success",
            (_, true, _) => "updater.secure_boot_complete",
            (_, false, 0) => "updater.full_success",
            _ => "updater.full_fail",
        };
        let seconds = notice.started.elapsed().as_secs_f64().round() as u64;
        let text = s
            .label(key, "✅ Ratko {} · {} s")
            .replacen("{}", "ヽ(๑◠ܫ◠๑)ﾉ", 1)
            .replacen("{}", &seconds.to_string(), 1)
            .replacen("{}", &missing.to_string(), 1);
        match &notice.target {
            RestartTarget::Chat(peer, id) => {
                user.edit_message(*peer, *id, crate::rich::render_for(&text, links))
                    .await?;
                if loaded.is_some() {
                    let (user, peer, id) = (user.clone(), *peer, *id);
                    let expected = crate::rich::plain(&text);
                    tokio::spawn(async move {
                        tokio::time::sleep(std::time::Duration::from_secs(60)).await;
                        if let Ok(messages) = user.get_messages_by_id(peer, &[id]).await
                            && messages
                                .first()
                                .and_then(Option::as_ref)
                                .is_some_and(|m| m.text() == expected)
                        {
                            let _ = user.delete_messages(peer, &[id]).await;
                        }
                    });
                }
            }
            RestartTarget::Inline(id) => {
                let Some(Transport::Http(api, _)) = bot.map(|b| &b.stream) else {
                    return Err("Inline недоступен".into());
                };
                api.edit(id, Page::text(text)).await?;
            }
            RestartTarget::Native(id) => {
                let Some(Transport::Native(_, client)) = bot.map(|b| &b.stream) else {
                    return Err("Inline недоступен".into());
                };
                let (message, entities) = crate::rich::parse(&text);
                client
                    .invoke(&tl::functions::messages::EditInlineBotMessage {
                        id: id.clone(),
                        message: Some(message),
                        entities: Some(entities),
                        no_webpage: true,
                        invert_media: false,
                        media: None,
                        reply_markup: None,
                        rich_message: None,
                    })
                    .await?;
            }
        }
        Ok(())
    }
    pub async fn pair(user: &Client, owner: PeerId, api_id: i32, expected: &str) -> Result<Self> {
        let id = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos();
        let file = format!(".ratko/inline-{id}.session");
        let bot = Self::login(user, owner, api_id, &file, true, Some(expected)).await?;
        std::fs::write(".ratko/inline.active.tmp", id.to_string())?;
        std::fs::rename(".ratko/inline.active.tmp", ".ratko/inline.active")?;
        Ok(bot)
    }
    pub async fn connect(user: &Client, owner: PeerId, api_id: i32) -> Result<Option<Self>> {
        let file = match std::fs::read_to_string(".ratko/inline.active") {
            Ok(raw) => format!(".ratko/inline-{}.session", raw.parse::<u128>()?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                ".ratko/inline.session".to_string()
            }
            Err(e) => return Err(e.into()),
        };
        let setup = env::args().any(|arg| arg == "--setup-inline");
        if !setup
            && env::var_os("RATKO_BOT_TOKEN").is_none()
            && !std::path::Path::new(&file).exists()
        {
            if env::args().any(|arg| arg == "--no-inline") {
                return Ok(None);
            }
            let (api, peer) = Api::connect(user).await?;
            let (runner, rx) = api.listen();
            return Ok(Some(Self {
                runner,
                stream: Transport::Http(api, rx),
                owner,
                peer,
                pending: BTreeMap::new(),
            }));
        }
        Ok(Some(
            Self::login(user, owner, api_id, &file, setup, None).await?,
        ))
    }
    async fn login(
        user: &Client,
        owner: PeerId,
        api_id: i32,
        file: &str,
        setup: bool,
        expected: Option<&str>,
    ) -> Result<Self> {
        let session = Arc::new(SqliteSession::open(file).await?);
        let SenderPool {
            runner,
            handle,
            updates,
        } = SenderPool::new(session, api_id);
        let bot = Client::new(handle);
        let runner = tokio::spawn(runner.run()).abort_handle();
        if !bot.is_authorized().await? {
            let secret = |key: &str| -> Result<String> {
                if expected.is_some() && key == "RATKO_BOT_TOKEN" {
                    return Ok(rpassword::prompt_password("RATKO_BOT_TOKEN: ")?);
                }
                match env::var(key) {
                    Ok(v) => Ok(v),
                    Err(_) if setup => Ok(rpassword::prompt_password(format!("{key}: "))?),
                    Err(e) => Err(e.into()),
                }
            };
            let token = secret("RATKO_BOT_TOKEN")?;
            let hash = secret("API_HASH")?;
            bot.bot_sign_in(token.trim(), hash.trim()).await?;
        }
        let me = bot.get_me().await?;
        let name = me.username().ok_or("У бота нет username")?;
        if expected.is_some_and(|n| !n.is_empty() && !name.eq_ignore_ascii_case(n)) {
            return Err("Username не соответствует токену".into());
        }
        if !matches!(&me.raw,grammers_client::tl::enums::User::User(u) if u.bot_inline_placeholder.is_some())
        {
            return Err("Включи /setinline в @BotFather".into());
        }
        let peer = user.resolve_username(name).await?.ok_or("Бот не найден")?;
        if peer.id() != me.id() {
            return Err("Неверный ID бота".into());
        }
        let peer = peer
            .to_ref()
            .await
            .map_err(|e| e.to_string())?
            .ok_or("Бот недоступен")?;
        let stream = bot
            .stream_updates(updates, Default::default())
            .await
            .map_err(|e| e.to_string())?;
        Ok(Self {
            runner,
            stream: Transport::Native(stream, bot),
            owner,
            peer,
            pending: BTreeMap::new(),
        })
    }
    pub async fn offer_backup(&self, user: &Client, s: &mut Settings) -> Result<()> {
        let Transport::Http(api, _) = &self.stream else {
            return Ok(());
        };
        if s.backup_prompt.is_some()
            || s.last_backup != 0
            || s.backup_hours != 0
            || s.disabled.contains("backup")
        {
            return Ok(());
        }
        let mut rows: Vec<_> = HOURS
            .chunks(3)
            .map(|row| {
                row.iter()
                    .map(|h| button(&format!("🕰 {h} h"), &format!("period:{h}")))
                    .collect()
            })
            .collect();
        rows.push(vec![button("🚫 Never", "period:0")]);
        let page = Page {
            text: s
                .label(
                    "heroku_backup.period",
                    "Выберите периодичность резервного копирования",
                )
                .into(),
            rows,
        };
        let mut next = s.clone();
        let owner = self.owner.bare_id().ok_or("Нет ID владельца")?;
        next.backup_prompt = Some(match api.prompt(owner, &page).await {
            Err(e) if e.to_string().contains("can't initiate conversation") => {
                user.send_message(self.peer, "/start").await?;
                api.prompt(owner, &page).await?
            }
            other => other?,
        });
        s.replace(next)?;
        Ok(())
    }
    pub async fn next(bot: &mut Option<Self>) -> Result<Event> {
        match bot {
            Some(bot) => match &mut bot.stream {
                Transport::Native(stream, _) => Ok(Event::Native(stream.next().await?)),
                Transport::Http(_, rx) => {
                    Ok(Event::Http(rx.recv().await.ok_or("Inline-бот остановлен")?))
                }
            },
            None => std::future::pending().await,
        }
    }
    pub async fn handle(
        &mut self,
        client: &Client,
        update: Event,
        settings: &mut Settings,
        runtime: &mut crate::runtime::Runtime,
    ) -> Result<()> {
        let (q, sender, sender_name, text, id, click) = match &update {
            Event::Native(Update::InlineQuery(v)) => (
                Endpoint::Query(v),
                v.sender_id(),
                String::new(),
                v.text(),
                v.query_id(),
                false,
            ),
            Event::Native(Update::CallbackQuery(v)) => (
                Endpoint::Click(v),
                v.sender_id(),
                v.sender()
                    .and_then(|p| p.name())
                    .unwrap_or("Игрок")
                    .to_owned(),
                std::str::from_utf8(v.data())?,
                0,
                true,
            ),
            Event::Http(data) => {
                let Transport::Http(api, _) = &self.stream else {
                    return Ok(());
                };
                if let Some(dm) = data.get("message") {
                    let Some(sender) = dm["from"]["id"].as_i64().and_then(PeerId::user) else {
                        return Ok(());
                    };
                    let chat_id = dm["chat"]["id"].as_i64().unwrap_or(0);
                    if sender != self.owner || dm["chat"]["type"] != "private" {
                        return Ok(());
                    }
                    let cmd = dm["text"]
                        .as_str()
                        .unwrap_or("")
                        .split_whitespace()
                        .next()
                        .unwrap_or("");
                    if matches!(cmd, "/start" | "/profile") {
                        let page = Page {
                            text: format!(
                                "☃️ <b>Ratko Rust</b> <code>v{}</code>\n\n\
                                 ▫️ Префикс: <code>{}</code>\n\
                                 ▫️ Модулей: <code>{}</code>",
                                env!("CARGO_PKG_VERSION"),
                                escape(&settings.prefix.to_string()),
                                runtime.plugins.items.len()
                            ),
                            rows: vec![vec![
                                Button::data("🔄 Перезапуск", "ratko:dm_restart"),
                                Button::data("♻️ Сбросить префикс", "ratko:dm_prefix"),
                            ]],
                        };
                        api.send_dm(chat_id, &page).await?;
                    }
                    return Ok(());
                }
                let click = data.get("callback_query").is_some();
                let event = &data[if click {
                    "callback_query"
                } else {
                    "inline_query"
                }];
                let Some(sender) = event["from"]["id"].as_i64().and_then(PeerId::user) else {
                    return Ok(());
                };
                let sender_name = event["from"]["first_name"]
                    .as_str()
                    .unwrap_or("Игрок")
                    .to_owned();
                let Some(id) = event["id"].as_str() else {
                    return Ok(());
                };
                let msg = event["inline_message_id"].as_str().unwrap_or("");
                if click && msg.is_empty() {
                    let message = &event["message"];
                    let Some(mid) = message["message_id"].as_i64() else {
                        return Ok(());
                    };
                    if event["data"] == "ratko:trace" {
                        if sender != self.owner {
                            return api.ack(id, "Только для владельца").await;
                        }
                        return api
                            .show_trace(id, message["chat"]["id"].as_i64().ok_or("Нет ID чата")?, mid)
                            .await;
                    }
                    if sender == self.owner && message["chat"]["type"] == "private" {
                        if event["data"] == "ratko:dm_restart" {
                            let chat_id = self.owner.bare_id().ok_or("Нет ID владельца")?;
                            api.finish_prompt(id, chat_id, mid, &control::restarting(settings))
                                .await?;
                            runtime.restart = true;
                            return Ok(());
                        }
                        if event["data"] == "ratko:dm_prefix" {
                            let mut next = settings.clone();
                            next.prefix = ".".into();
                            settings.replace(next)?;
                            let chat_id = self.owner.bare_id().ok_or("Нет ID владельца")?;
                            api.finish_prompt(id, chat_id, mid, "✅ Префикс сброшен на <code>.</code>")
                                .await?;
                            return Ok(());
                        }
                    }
                    if sender != self.owner
                        || message["chat"]["id"].as_i64() != self.owner.bare_id()
                        || message["chat"]["type"] != "private"
                        || settings.backup_prompt != Some(mid)
                        || settings.disabled.contains("backup")
                    {
                        return Ok(());
                    }
                    if let Some(hours) = event["data"].as_str().and_then(period_choice) {
                        backup::set_period(settings, hours)?;
                        let key = if hours == 0 {
                            "heroku_backup.never_bot"
                        } else {
                            "heroku_backup.saved_bot"
                        };
                        let text = settings
                            .label(key, "✅ OK")
                            .replace("{prefix}", &settings.prefix.to_string());
                        api.finish_prompt(
                            id,
                            self.owner.bare_id().ok_or("Нет ID владельца")?,
                            mid,
                            &text,
                        )
                        .await?;
                    }
                    return Ok(());
                }
                let Some(text) = event[if click { "data" } else { "query" }].as_str() else {
                    return Ok(());
                };
                (
                    Endpoint::Http(api, id, msg),
                    sender,
                    sender_name,
                    text,
                    id.parse::<u64>().unwrap_or_default() as i64,
                    click,
                )
            }
            _ => return Ok(()),
        };
        match click {
            false if text.starts_with("view ") => {
                if sender != self.owner {
                    return Ok(());
                }
                if let Some((created, html)) = runtime.views.remove(text) {
                    if created.elapsed().as_secs() < 60 {
                        if let Err(e) = q.rich(&html).await {
                            if let Some((_, without)) = html.split_once("</figure>") {
                                q.rich(without).await?;
                            } else {
                                return Err(e);
                            }
                        }
                    }
                }
            }
            false if !text.starts_with("cfg ") && !text.starts_with("set ") => {
                let (name, args) = text.split_once(' ').unwrap_or((text, ""));
                let cmd = name.to_lowercase();
                if sender != self.owner
                    && !sender
                        .bot_api_dialog_id()
                        .is_some_and(|id| settings.access.inline_allowed(id, &cmd))
                {
                    return Ok(());
                }
                if let Some((key, plugin)) = runtime.plugins.find(&cmd) {
                    if plugin.info.commands.contains_key(&cmd) && !settings.disabled.contains(key) {
                        let owner = self.owner.bot_api_dialog_id().ok_or("Нет ID владельца")?;
                        let (response, inline) = plugin.preview(&cmd, args, &settings.options, None, owner)?;
                        let title = plugin.info.name.clone();
                        let page = if let Some(form) = inline.form {
                            if sender != self.owner { return Ok(()); }
                            forms::query_form(runtime, key.clone(), form)?
                        } else if plugin.info.html {
                            Page::text(response)
                        } else {
                            Page::text(escape(&response))
                        };
                        q.inline(&title, page).await?;
                    }
                }
            }
            false if sender == self.owner => {
                let page = if text == "cfg form-probe" {
                    forms::probe()?
                } else if let Some(token) = text.strip_prefix("cfg form:") {
                    let Some(p) = forms::lookup(runtime, settings, token) else {
                        return Ok(());
                    };
                    p
                } else if let Some(token) = text.strip_prefix("cfg game:") {
                    let Some(p) = interactive::game_page(runtime, token) else {
                        return Ok(());
                    };
                    p
                } else if let Some(token) = text.strip_prefix("cfg pager:") {
                    let Some(p) = interactive::pager_page(runtime, token, 0) else {
                        return Ok(());
                    };
                    p
                } else if let Some(path) = text.strip_prefix("cfg ") {
                    settings_page(settings, path)
                } else if let Some((key, v)) =
                    text.strip_prefix("set ").and_then(|s| s.split_once(' '))
                {
                    if option(settings, key).is_none() || v.trim().is_empty() {
                        return Ok(());
                    }
                    let (module, name) = key.split_once('.').unwrap();
                    if let Err(error) = apply_option(&mut settings.clone(), module, name, v) {
                        q.inline("RatkoConfig", invalid_input(settings, key, error))
                            .await?;
                        return Ok(());
                    }
                    if self.pending.len() >= 64 {
                        self.pending.pop_first();
                    }
                    self.pending.insert(id, (key.into(), v.into()));
                    Page {
                        text: format!("{GEAR} <code>{key}</code>\n<code>{}</code>", escape(v)),
                        rows: vec![vec![
                            button("💾 Сохранить", &format!("save:{id}")),
                            button("👈 Назад", key),
                        ]],
                    }
                } else {
                    return Ok(());
                };
                q.inline("RatkoConfig", page).await?;
            }
            true => {
                if let Some((token, action)) =
                    text.strip_prefix("game:").and_then(|s| s.split_once(':'))
                {
                    let clicker_id = sender.bot_api_dialog_id().unwrap_or(0);
                    match interactive::handle_game_click(
                        runtime,
                        token,
                        action,
                        clicker_id,
                        sender_name,
                        &settings.options,
                    ) {
                        Ok(p) => q.edit(p).await?,
                        Err(msg) => q.ack(msg).await?,
                    }
                    return Ok(());
                }
                if let Some(data) = text.strip_prefix("pf:") {
                    let owner = self.owner.bot_api_dialog_id().ok_or("Нет ID владельца")?;
                    let sender_id = sender.bot_api_dialog_id().ok_or("Нет ID пользователя")?;
                    if let Err(e) = forms::click(runtime,settings,client,&q,data,owner,sender_id,sender_name).await {
                        let detail = e.to_string().chars().take(180).collect::<String>();
                        let _ = q.ack(&detail).await;
                        return Err(e);
                    }
                    return Ok(());
                }
                if sender != self.owner {
                    q.ack("Только для владельца").await?;
                    return Ok(());
                }
                let Some(path) = text.strip_prefix("cfg:") else {
                    return Ok(());
                };
                if settings.ui.inlinelogs {
                    runtime.record("inline:config", true)
                }
                if let Some((token, action)) =
                    path.strip_prefix("pager:").and_then(|s| s.split_once(':'))
                {
                    if action == "close" {
                        runtime.pagers.remove(token);
                        q.edit(page(settings, "close")).await?;
                    } else if let Ok(idx) = action.parse::<usize>() {
                        if let Some(p) = interactive::pager_page(runtime, token, idx) {
                            q.edit(p).await?;
                        } else {
                            q.ack("Форма устарела").await?;
                        }
                    }
                    return Ok(());
                }
                if let Some((key, choice)) =
                    path.strip_prefix("logs:").and_then(|p| p.split_once(':'))
                {
                    let Some((_, _, peer)) =
                        runtime.log_menu.as_ref().filter(|(token, time, _)| {
                            token == key
                                && time.elapsed().as_secs() < 600
                                && !settings.disabled.contains("logs")
                        })
                    else {
                        q.ack("Форма устарела").await?;
                        return Ok(());
                    };
                    let peer = *peer;
                    if choice == "cancel" {
                        runtime.log_menu = None;
                        q.edit(page(settings, "close")).await?;
                    } else if let Ok(n) = choice.trim_start_matches("send:").parse::<i32>() {
                        if n < 30 && !choice.starts_with("send:") {
                            q.edit(page(settings, path)).await?;
                        } else {
                            let result = logs::send(client, peer, settings, runtime, n).await?;
                            if result.is_empty() {
                                runtime.log_menu = None;
                                q.edit(Page::text("✅ ratko-logs.txt")).await?;
                            } else {
                                q.edit(Page {
                                    text: result,
                                    rows: vec![vec![button(
                                        settings.label("test.back", "Назад"),
                                        &format!("logs:{key}:menu"),
                                    )]],
                                })
                                .await?;
                            }
                        }
                    } else {
                        q.edit(page(settings, path)).await?
                    }
                    return Ok(());
                }
                if let Some(key) = path.strip_prefix("access:") {
                    let mut next = settings.clone();
                    let screen = if key == "query" {
                        next.access.inline = !next.access.inline;
                        "querysec"
                    } else if let Some(cmd) = key
                        .strip_prefix("cmd:")
                        .filter(|cmd| settings.external.contains(*cmd))
                    {
                        if !next.access.inline_commands.remove(cmd) {
                            next.access.inline_commands.insert(cmd.to_string());
                        }
                        "inlinesec"
                    } else {
                        return Ok(());
                    };
                    settings.replace(next)?;
                    q.edit(page(settings, screen)).await?;
                    return Ok(());
                }
                if let Some((token, action)) =
                    path.strip_prefix("pack:").and_then(|p| p.split_once(':'))
                {
                    let Some((_, file)) = settings
                        .ui
                        .language_file
                        .as_ref()
                        .filter(|(id, _)| id == token)
                    else {
                        q.ack("Форма устарела").await?;
                        return Ok(());
                    };
                    let text = match action {
                        "use" => {
                            let file = escape(file);
                            let mut next = settings.clone();
                            next.ui.language_paused = false;
                            settings.replace(next)?;
                            settings
                                .label("translations.lang_saved", "{} ✅")
                                .replace("{}", &file)
                        }
                        "cancel" => settings
                            .label("translations.action_cancelled", "Отмена")
                            .into(),
                        "delete" => {
                            let mut next = settings.clone();
                            next.ui.labels.clear();
                            next.ui.language_file = None;
                            settings.replace(next)?;
                            settings
                                .label("translations.lang_deleted", "Язык удалён")
                                .into()
                        }
                        _ => return Ok(()),
                    };
                    q.edit(Page::text(text)).await?;
                    return Ok(());
                }
                if let Some(lang) = path.strip_prefix("lang:") {
                    q.edit(Page::text(translations::select(settings, lang)?))
                        .await?;
                    return Ok(());
                }
                if let Some(index) = path.strip_prefix("repo:") {
                    q.edit(Page::text("⏳ Устанавливаю модули из репозитория…"))
                        .await?;
                    let result =
                        loader::install_repo(index.parse()?, &mut runtime.plugins, settings)
                            .await?;
                    q.edit(Page::text(result)).await?;
                    return Ok(());
                }
                if let Some((key, state)) =
                    path.strip_prefix("flag:").and_then(|s| s.split_once(':'))
                {
                    let mut next = settings.clone();
                    if !next.ui.set(key, state.parse()?) {
                        return Ok(());
                    }
                    settings.replace(next)?;
                    q.edit(page(settings, "settings")).await?;
                    return Ok(());
                }
                if let Some(cmd) = path.strip_prefix("confirm:") {
                    if matches!(cmd, "restart" | "restart-safe" | "settings-restart") {
                        let target = match &q {
                            Endpoint::Http(_, _, msg) => RestartTarget::Inline(msg.to_string()),
                            Endpoint::Click(cb) => match &cb.raw {
                                tl::enums::Update::InlineBotCallbackQuery(u) => {
                                    RestartTarget::Native(u.msg_id.clone())
                                }
                                _ => return Ok(()),
                            },
                            _ => return Ok(()),
                        };
                        q.edit(Page::text(control::restarting(settings))).await?;
                        control::begin(runtime, target, cmd == "restart-safe");
                        return Ok(());
                    }
                    if cmd == "api_fw_protection" {
                        q.edit(Page::text(protection::toggle(settings)?)).await?;
                        return Ok(());
                    }
                    if cmd == "cleardb" {
                        settings.reset()?;
                        q.edit(Page::text(
                            settings.label("settings.db_cleared", "👍 База очищена"),
                        ))
                        .await?;
                        return Ok(());
                    }
                    if cmd == "clearmodules" {
                        runtime
                            .plugins
                            .replace_all(vec![], settings, None)
                            .map_err(|e| e.to_string())?;
                        q.edit(Page::text("✅ Все внешние модули выгружены"))
                            .await?;
                        return Ok(());
                    }
                    if cmd == "update" {
                        q.edit(Page::text("🧭 Собираю Ratko Rust…")).await?;
                        let response = control::perform(cmd, runtime).await?;
                        eprintln!("{}", crate::rich::plain(&response));
                        let _ = q.edit(Page::text(response)).await;
                    } else {
                        let response = control::perform(cmd, runtime).await?;
                        q.edit(Page::text(response)).await?;
                    }
                    return Ok(());
                }
                let change = if let Some((key, v)) =
                    path.strip_prefix("pick:").and_then(|s| s.split_once(':'))
                {
                    let allowed = match key {
                        "Translator.provider" => matches!(v, "telegram" | "google"),
                        "Tester.tglog_level" => crate::forum::level(v).is_some(),
                        _ => matches!(v, "true" | "false") && option(settings, key).is_some(),
                    };
                    if !allowed {
                        return Ok(());
                    }
                    Some((key.to_string(), v.to_string()))
                } else if let Some(id) = path.strip_prefix("save:") {
                    let Some(pair) = self.pending.remove(&id.parse()?) else {
                        q.ack("Форма устарела").await?;
                        return Ok(());
                    };
                    Some(pair)
                } else {
                    path.strip_prefix("reset:")
                        .map(|key| (key.to_string(), "--reset".to_string()))
                };
                let (screen, acked) = if let Some((key, val)) = change {
                    let (module, name) = key.split_once('.').ok_or("Нет параметра")?;
                    let mut next = settings.clone();
                    if let Err(e) = apply_option(&mut next, module, name, &val) {
                        q.edit(invalid_input(settings, &key, e)).await?;
                        return Ok(());
                    }
                    settings.replace(next)?;
                    (settings_page(settings, &key), true)
                } else {
                    (settings_page(settings, path), false)
                };
                if acked {
                    let _ = q.ack("✅").await;
                }
                q.edit(screen).await?;
            }
            _ => {}
        }
        Ok(())
    }
}
