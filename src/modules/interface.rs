use super::*;
use crate::rich::escape;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Preferences {
    watchers: std::collections::BTreeMap<String, Watcher>,
    pub languages: Vec<String>,
    pub labels: std::collections::BTreeMap<String, String>,
    pub language_file: Option<(String, String)>,
    pub language_paused: bool,
    pub protection: bool,
    pub no_nickname: bool,
    pub grep: bool,
    pub inlinelogs: bool,
    pub suggest_subscribe: bool,
    pub exteragram_emoji: bool,
    pub repos: Vec<String>,
    users: BTreeSet<String>,
    chats: BTreeSet<String>,
    commands: BTreeSet<String>,
}
impl Default for Preferences {
    fn default() -> Self {
        Self {
            watchers: Default::default(),
            languages: vec!["ru".into()],
            labels: Default::default(),
            language_file: None,
            language_paused: false,
            protection: true,
            no_nickname: false,
            grep: false,
            inlinelogs: true,
            suggest_subscribe: true,
            exteragram_emoji: true,
            repos: vec![],
            users: BTreeSet::new(),
            chats: BTreeSet::new(),
            commands: BTreeSet::new(),
        }
    }
}
impl Preferences {
    pub fn set(&mut self, key: &str, enabled: bool) -> bool {
        let field = match key {
            "nonick" => &mut self.no_nickname,
            "grep" => &mut self.grep,
            "inlinelogs" => &mut self.inlinelogs,
            "suggest_subscribe" => &mut self.suggest_subscribe,
            "exteragram_emoji" => &mut self.exteragram_emoji,
            _ => return false,
        };
        *field = enabled;
        true
    }
    pub fn untagged(&self, user: i64, chat: i64, cmd: &str) -> bool {
        chat > 0
            || self.no_nickname
            || self.users.contains(&user.to_string())
            || self.chats.contains(&chat.to_string())
            || self.commands.contains(cmd)
    }
    pub fn summary(&self) -> Vec<Vec<(&'static str, &'static str, bool)>> {
        vec![
            vec![
                ("nonick", "NoNick", self.no_nickname),
                ("grep", "Grep", self.grep),
                ("inlinelogs", "InlineLogs", self.inlinelogs),
            ],
            vec![(
                "suggest_subscribe",
                "Предлагать подписку на канал",
                self.suggest_subscribe,
            )],
            vec![(
                "exteragram_emoji",
                "exteraGram эмодзи",
                self.exteragram_emoji,
            )],
        ]
    }
}
pub const HEADER: &str = "⚙️ <b>Здесь можно управлять настройками Ratko</b>";
const MAGIC: &str = "<tg-emoji emoji-id=5469791106591890404>🪄</tg-emoji>";
pub async fn run(ctx: Context<'_>) -> Reply {
    if ctx.cmd.starts_with("watcher") {
        return configure_watcher(ctx);
    }
    let mut next = ctx.settings.clone();
    let ui = &mut next.ui;
    let value = ctx.args.trim().to_lowercase();
    let key = ctx.settings.strip_prefix(&value, None).unwrap_or(&value);
    if ctx.cmd == "installation" {
        if ctx.runtime.bot.is_some() {
            return config::open(&ctx, "installation").await;
        }
        return Ok("<b>Установка Ratko Rust</b>\n<code>cargo build --release --locked -j1</code>\n<code>./target/release/ratko</code>\nПодробности в README.md".into());
    }
    if ctx.cmd == "settings" {
        if key.is_empty() && ctx.runtime.bot.is_some() {
            return config::open(&ctx, "settings").await;
        }
        if !key.is_empty() {
            let Some((name, state)) = key.split_once(' ') else {
                return Ok("🚫 Пример: <code>settings grep on</code>".into());
            };
            if !matches!(state, "on" | "off") || !ui.set(name, state == "on") {
                return Ok("🚫 Неизвестный параметр или состояние".into());
            }
        }
        let lines = ui
            .summary()
            .into_iter()
            .flatten()
            .map(|(k, label, on)| {
                format!(
                    "{} {label} · <code>{k}</code>",
                    if on { "✅" } else { "🚫" }
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        if !key.is_empty() {
            ctx.settings.replace(next)?
        }
        return Ok(format!(
            "{HEADER}\n\n{lines}\n\n<code>{}settings grep on</code>",
            escape(&ctx.settings.prefix.to_string())
        ));
    }
    let (list, label, id) = match ctx.cmd {
        "nonickuser" => {
            let Some(id) = ctx
                .msg
                .get_reply()
                .await?
                .and_then(|m| m.sender_id())
                .and_then(|id| id.bot_api_dialog_id())
                .filter(|id| *id > 0)
            else {
                return Ok(ctx
                    .settings
                    .label(
                        "heroku_settings.reply_required",
                        "🚫 Ответь на сообщение пользователя",
                    )
                    .into());
            };
            (&mut ui.users, "пользователей", id.to_string())
        }
        "nonickchat" => {
            let Some(chat) = ctx.msg.peer_id().bot_api_dialog_id().filter(|id| *id < 0) else {
                return Ok(ctx
                    .settings
                    .label(
                        "heroku_settings.private_not_allowed",
                        "🚫 Эту команду нужно выполнять в чате",
                    )
                    .into());
            };
            (&mut ui.chats, "чатов", chat.to_string())
        }
        "nonickcmd" => {
            if key.is_empty() {
                return Ok(ctx
                    .settings
                    .label("heroku_settings.no_cmd", "Укажи команду")
                    .into());
            }
            if !known(key) && !next.external.contains(key) {
                return Ok(ctx
                    .settings
                    .label("heroku_settings.cmd404", "Команда не найдена")
                    .into());
            }
            (&mut ui.commands, "команд", key.to_owned())
        }
        "nonickusers" => (&mut ui.users, "пользователей", String::new()),
        "nonickchats" => (&mut ui.chats, "чатов", String::new()),
        _ => (&mut ui.commands, "команд", String::new()),
    };
    if id.is_empty() {
        if list.is_empty() {
            return Ok(ctx
                .settings
                .label("heroku_settings.nothing", "Нечего показывать...")
                .into());
        }
        let text = list
            .iter()
            .map(|item| format!("<code>{}</code>", escape(item)))
            .collect::<Vec<_>>()
            .join("\n");
        let key = match ctx.cmd {
            "nonickusers" => "heroku_settings.user_nn_list",
            "nonickchats" => "heroku_settings.chat_nn_list",
            _ => "heroku_settings.cmd_nn_list",
        };
        return Ok(ctx
            .settings
            .label(key, &format!("{MAGIC} NoNick для {label}: {{}}"))
            .replace("{}", &text));
    }
    let state = if list.remove(&id) {
        "off"
    } else {
        list.insert(id.clone());
        "on"
    };
    ctx.settings.replace(next)?;
    if ctx.cmd == "nonickuser" {
        return Ok(ctx
            .settings
            .label("heroku_settings.user_nn", "NoNick: {}")
            .replace("{}", state));
    }
    Ok(ctx
        .settings
        .label("heroku_settings.cmd_nn", "NoNick {}: {}")
        .replacen("{}", &escape(&id), 1)
        .replacen("{}", state, 1))
}

#[derive(Default, Serialize, Deserialize, Clone)]
struct Watcher {
    active: bool,
    flags: BTreeSet<String>,
    excluded: BTreeSet<String>,
}
impl Watcher {
    fn restrictions(&self) -> String {
        let mut rules = Vec::new();
        if !self.active {
            rules.push("'*'".to_string());
        }
        for (flag, label) in [
            ("-c", "only_chats"),
            ("-p", "only_pm"),
            ("-o", "out"),
            ("-i", "in"),
        ] {
            if self.flags.contains(flag) {
                rules.push(format!("'{label}'"))
            }
        }
        rules.extend(self.excluded.iter().map(|id| escape(id)));
        format!("[{}]", rules.join(", "))
    }
    fn accepts(&self, chat: &str, private: bool, outgoing: bool) -> bool {
        self.active
            && !self.excluded.contains(chat)
            && !self.flags.contains(if private { "-c" } else { "-p" })
            && !self.flags.contains(if outgoing { "-i" } else { "-o" })
    }
}
fn configure_watcher(ctx: Context<'_>) -> Reply {
    let plugins = &ctx.runtime.plugins;
    if ctx.cmd == "watchers" {
        let mut lines = plugins
            .items
            .iter()
            .filter(|(_, m)| m.has_watcher())
            .map(|(id, m)| {
                let default_rules = if m.info.watch_mode.is_some() {
                    "[]".to_string()
                } else {
                    "['*']".to_string()
                };
                let rules = ctx
                    .settings
                    .ui
                    .watchers
                    .get(id)
                    .map(Watcher::restrictions)
                    .unwrap_or(default_rules);
                let name = escape(&m.info.name);
                if rules == "[]" {
                    format!("♻️ {name}")
                } else {
                    format!("💢 {name} {rules}")
                }
            })
            .collect::<Vec<_>>();
        lines.sort_by_key(|line| line.starts_with("💢"));
        return Ok(ctx
            .settings
            .label("heroku_settings.watchers", "👀 {}")
            .replace("{}", &lines.join("\n")));
    }
    let mut flags = BTreeSet::new();
    let mut words = Vec::new();
    for arg in ctx.args.split_whitespace() {
        if ctx.cmd == "watcher" && matches!(arg, "-c" | "-p" | "-o" | "-i") {
            flags.insert(arg.to_string());
        } else {
            words.push(arg)
        }
    }
    let name = words.join(" ");
    if name.is_empty() {
        return Ok(ctx
            .settings
            .label("heroku_settings.args", "🚫 Укажи имя смотрителя")
            .into());
    }
    let Some((id, module)) = plugins.items.iter().find(|(id, m)| {
        m.has_watcher()
            && (m.info.name.to_lowercase() == name.to_lowercase()
                || id.eq_ignore_ascii_case(&name))
    }) else {
        return Ok(ctx
            .settings
            .label("heroku_settings.mod404", "🚫 {}")
            .replace("{}", &escape(&name)));
    };
    let default_active = module.info.watch_mode.is_some();
    let mut next = ctx.settings.clone();
    let state = next.ui.watchers.entry(id.clone()).or_insert_with(|| Watcher {
        active: default_active,
        flags: BTreeSet::new(),
        excluded: BTreeSet::new(),
    });
    let enabled = if ctx.cmd == "watcherbl" {
        let chat = ctx.msg.peer_id().to_string();
        if state.excluded.remove(&chat) {
            true
        } else {
            state.excluded.insert(chat);
            false
        }
    } else {
        if flags.contains("-c") {
            flags.remove("-p");
        }
        if flags.contains("-o") {
            flags.remove("-i");
        }
        state.active = !flags.is_empty() || !state.active;
        state.flags = flags;
        state.active
    };
    let suffix = if ctx.cmd == "watcherbl" {
        " <b>in current chat</b>".into()
    } else if !state.flags.is_empty() {
        format!(" (<code>{}</code>)", state.restrictions())
    } else {
        String::new()
    };
    ctx.settings.replace(next)?;
    let key = if enabled {
        "heroku_settings.enabled"
    } else {
        "heroku_settings.disabled"
    };
    Ok(ctx
        .settings
        .label(key, "👀 {}")
        .replace("{}", &escape(&module.info.name))
        + &suffix)
}
pub(crate) async fn dispatch_event(
    client:&Client,update:&grammers_client::update::Update,s:&mut Settings,rt:&mut crate::runtime::Runtime,me_id:i64,links:bool,logger:&crate::forum::Logger,
){
    use grammers_client::{update::Update,tl::enums::{Update as Raw,Peer}};
    use grammers_session::types::PeerId;
    use serde_json::json;
    if !rt.plugins.items.values().any(|m|!m.info.events.is_empty()){return}
    let peer_id=|p:&Peer|match p{Peer::User(u)=>PeerId::user(u.user_id),Peer::Chat(c)=>PeerId::chat(c.chat_id),Peer::Channel(c)=>PeerId::channel(c.channel_id)};
    let (kind,cmd,msg,chat_id,extra):(_,_,Option<&Message>,_,_)=match update{
        Update::NewMessage(m) if m.action().is_some()=>("ChatAction","__event_action",Some(m),Some(m.peer_id()),json!(null)),
        Update::NewMessage(m)=>("NewMessage","__event_new",Some(m),Some(m.peer_id()),json!(null)),
        Update::MessageEdited(m)=>("MessageEdited","__event_edit",Some(m),Some(m.peer_id()),json!(null)),
        Update::MessageDeleted(d)=>("MessageDeleted","__event_delete",None,d.channel_id().and_then(PeerId::channel),json!({"deleted_ids":d.messages()})),
        _=>match update.raw(){
            Raw::ReadHistoryInbox(r)=>("MessageRead","__event_read",None,peer_id(&r.peer),json!({"inbox":true,"outbox":false,"max_id":r.max_id})),
            Raw::ReadHistoryOutbox(r)=>("MessageRead","__event_read",None,peer_id(&r.peer),json!({"inbox":false,"outbox":true,"max_id":r.max_id})),
            Raw::ReadChannelInbox(r)=>("MessageRead","__event_read",None,PeerId::channel(r.channel_id),json!({"inbox":true,"outbox":false,"max_id":r.max_id})),
            Raw::ReadChannelOutbox(r)=>("MessageRead","__event_read",None,PeerId::channel(r.channel_id),json!({"inbox":false,"outbox":true,"max_id":r.max_id})),
            Raw::UserStatus(r)=>("UserUpdate","__event_user",None,PeerId::user(r.user_id),json!({"user_id":r.user_id})),
            _=>return
        }
    };
    let interested=|name:&str|rt.plugins.items.values().any(|m|m.info.events.iter().any(|k|k==name));
    if !interested(kind) && !interested("Raw"){return}
    let chat=chat_id.map(|id|id.to_string()).unwrap_or_default();
    if s.blocked(&chat){return}
    let private=chat_id.and_then(|id|id.bot_api_dialog_id()).is_some_and(|n|n>0);
    let peer=if let Some(m)=msg{let Ok(Some(p))=m.peer_ref().await else{return};Some(p)}else{None};
    for (kind,cmd) in [(kind,cmd),("Raw","__event_raw")]{
    if !interested(kind){continue}
    let args=if matches!(kind,"NewMessage"|"MessageEdited"){msg.unwrap().text().to_owned()}else{
        let mut data=extra.clone();
        data["chat_id"]=json!(chat_id.and_then(|id|id.bot_api_dialog_id()));
        if matches!(kind,"Raw"|"ChatAction"|"UserUpdate"){
            let Ok(raw)=crate::plugin_host::update_json(update.raw()) else{continue};
            if kind=="Raw"{data=raw}
            else if kind=="UserUpdate"{
                data["status"]=raw["status"].clone();
                data["online"]=json!(data["status"]["_type"]=="UserStatusOnline");
            }else{
                let action=&raw["message"]["action"];
                let name=action["_type"].as_str().unwrap_or("");
                data["action"]=action.clone();
                data["new_title"]=action["title"].clone();
                data["user_added"]=json!(name=="MessageActionChatAddUser");
                data["user_joined"]=json!(matches!(name,"MessageActionChatJoinedByLink"|"MessageActionChatJoinedByRequest"));
                data["user_left"]=json!(name=="MessageActionChatDeleteUser" && action["user_id"]==raw["message"]["from_id"]["user_id"]);
                data["user_kicked"]=json!(name=="MessageActionChatDeleteUser" && data["user_left"]!=true);
                data["user_id"]=action["user_id"].as_i64().or_else(||action["users"][0].as_i64()).map_or(serde_json::Value::Null,Into::into);
                data["user_ids"]=action["users"].clone();
            }
        }
        data.to_string()
    };
    if args.len()>60000{continue}
    let lang=s.ui.languages.first().cloned().unwrap_or_else(||"ru".into());
    for (id,module) in &rt.plugins.items{
        if !module.info.events.iter().any(|k|k==kind) || s.disabled.contains(id) || s.module_blocked(&chat,id){continue}
        if let Some(rule)=s.ui.watchers.get(id) && (!rule.accepts(&chat,private,msg.is_some_and(Message::outgoing)) || chat_id.is_none() && (!rule.excluded.is_empty() || !rule.flags.is_empty())){continue}
        match module.call_live(id,rt.plugins.db_dir(),client.clone(),msg.cloned(),peer,None,cmd,&args,me_id,&lang,links,&s.options,None).await{
            Ok(out)=>{
                if !out.dirty_options.is_empty(){
                    let mut next=s.clone();
                    next.options.extend(out.dirty_options);
                    let _=s.replace(next);
                }
                if let Some(m)=msg && !out.answered && !out.text.trim().is_empty(){
                    let _=m.reply(crate::rich::render_for(&out.text,links)).await;
                }
            }
            Err(e)=>{eprintln!("Event {kind} ({id}): {e}");logger.record(s,&format!("{id}.{kind}"),Some(e.to_string()))},
        }
    }
    }
}

pub async fn watch(
    client: &Client,
    msg: &Message,
    s: &mut Settings,
    rt: &mut crate::runtime::Runtime,
    elapsed: std::time::Duration,
    me_id: i64,
    links: bool,
) {
    if rt.plugins.items.is_empty()
        || msg.forward_header().is_some()
        || msg.via_bot_id().is_some()
    {
        return;
    }
    let chat = msg.peer_id().to_string();
    if s.blocked(&chat) {
        return;
    }
    let private = msg.peer_id().bot_api_dialog_id().is_some_and(|n| n > 0);
    let ids: Vec<String> = rt
        .plugins
        .items
        .iter()
        .filter(|(_, m)| m.info.watch_mode.is_some() || m.info.watch_prefix.is_some())
        .map(|(id, _)| id.clone())
        .collect();
    let db_dir = rt.plugins.db_dir();
    let lang = s
        .ui
        .languages
        .first()
        .cloned()
        .unwrap_or_else(|| "ru".into());
    for id in ids {
        if s.disabled.contains(&id) || s.module_blocked(&chat, &id) {
            continue;
        }
        let Some(module) = rt.plugins.items.get(&id) else {
            continue;
        };
        if let Some(mode) = module.info.watch_mode.as_deref() {
            let mode_ok = match mode {
                "in" => !msg.outgoing(),
                "out" => msg.outgoing(),
                _ => true,
            };
            if !mode_ok {
                continue;
            }
            if let Some(state) = s.ui.watchers.get(&id) {
                if !state.accepts(&chat, private, msg.outgoing()) {
                    continue;
                }
            }
            let Ok(Some(peer)) = msg.peer_ref().await else {
                continue;
            };
            if !rt.accept(elapsed) {
                return;
            }
            let Some(module) = rt.plugins.items.get(&id) else {
                continue;
            };
            match module
                .call_live(
                    &id,
                    db_dir.clone(),
                    client.clone(),
                    msg.clone(),
                    peer,
                    None,
                    "__watch",
                    msg.text(),
                    me_id,
                    &lang,
                    links,
                    &s.options,
                    None,
                )
                .await
            {
                Ok(out) => {
                    if !out.dirty_options.is_empty() {
                        let mut next = s.clone();
                        next.options.extend(out.dirty_options);
                        let _ = s.replace(next);
                    }
                    if !out.answered && !out.text.trim().is_empty() {
                        let _ = msg.reply(crate::rich::render_for(&out.text, links)).await;
                    }
                }
                Err(e) => eprintln!("Watcher {id}: {e}"),
            }
            continue;
        }
        if msg.text().is_empty() {
            continue;
        }
        let Some(state) = s.ui.watchers.get(&id) else {
            continue;
        };
        if !state.accepts(&chat, private, msg.outgoing()) {
            continue;
        }
        let Some(args) = module
            .info
            .watch_prefix
            .as_deref()
            .and_then(|prefix| msg.text().strip_prefix(prefix))
        else {
            continue;
        };
        if !rt.accept(elapsed) {
            return;
        }
        if let Ok(answer) = rt.plugins.items[&id].call("__watch", args, &s.options) {
            if !answer.trim().is_empty()
                && s.command_line(&answer, None).is_none()
                && !rt.plugins.items.values().any(|m| {
                    m.info
                        .watch_prefix
                        .as_ref()
                        .is_some_and(|p| answer.starts_with(p))
                })
            {
                if let Err(e) = msg.reply(answer).await {
                    eprintln!("Watcher {id}: {e}")
                }
            }
        }
    }
}
#[test]
fn watcher_rules() {
    let state = Watcher {
        active: true,
        flags: BTreeSet::from(["-c".into(), "-i".into()]),
        excluded: BTreeSet::from(["123".into()]),
    };
    assert!(state.accepts("321", false, false));
    assert!(!state.accepts("321", true, false));
    assert!(!state.accepts("321", false, true));
    assert!(!state.accepts("123", false, false));
    assert_eq!(state.restrictions(), "['only_chats', 'in', 123]");
}

pub struct Filter<'a> {
    include: &'a str,
    exclude: &'a str,
}
impl<'a> Filter<'a> {
    pub fn split(text: &'a str, enabled: bool) -> (String, Option<Self>) {
        if !enabled {
            return (text.to_owned(), None);
        }
        if text.contains("||grep") || text.contains("|| grep") {
            return (
                text.replace("||grep", "| grep")
                    .replace("|| grep", "| grep"),
                None,
            );
        }
        let Some((left, right)) = text.rsplit_once('|') else {
            return (text.to_owned(), None);
        };
        let Some(pattern) = right
            .trim_start()
            .strip_prefix("grep ")
            .map(str::trim)
            .filter(|v| !v.is_empty())
        else {
            return (text.to_owned(), None);
        };
        let (include, exclude) = if let Some(v) = pattern.strip_prefix("-v ") {
            ("", v)
        } else {
            pattern.split_once(" -v ").unwrap_or((pattern, ""))
        };
        (left.trim_end().into(), Some(Self { include, exclude }))
    }
    pub fn apply(&self, text: &str) -> String {
        let mut criteria = vec![];
        let inc = escape(self.include);
        if !inc.is_empty() {
            criteria.push(format!("contain <b>{inc}</b>"))
        }
        if !self.exclude.is_empty() {
            criteria.push(format!("do not contain <b>{}</b>", escape(self.exclude)))
        }
        let label = criteria.join(" and ");
        let lines = text
            .lines()
            .filter(|line| {
                line.contains(self.include)
                    && (self.exclude.is_empty() || !line.contains(self.exclude))
            })
            .map(|line| {
                let line = escape(line);
                if inc.is_empty() {
                    line
                } else {
                    line.replace(&inc, &format!("<u>{inc}</u>"))
                }
            })
            .collect::<Vec<_>>();
        if lines.is_empty() {
            format!("💬 <i>No lines that {label}</i>")
        } else {
            format!("<i>💬 Lines that {label}:</i>\n{}", lines.join("\n"))
        }
    }
}
#[test]
fn grep_filters_and_escape() {
    let (cmd, filter) = Filter::split(".logs | grep ping -v ERR", true);
    assert_eq!(cmd, ".logs");
    let result = filter.unwrap().apply("OK ping\nERR ping\nOK test");
    assert_eq!(result.lines().last(), Some("OK <u>ping</u>"));
    assert_eq!(Filter::split(".tr ||grep test", true).0, ".tr | grep test");
}
