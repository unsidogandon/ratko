use grammers_client::{
    Client,
    peer::Peer,
    tl::{enums as e, functions as f, types as t},
};
use grammers_session::types::{PeerAuth, PeerId, PeerRef};
use serde_json::{Value, json};
use tokio::sync::mpsc;

type Result<T> = std::result::Result<T, String>;
const TITLE: &str = "ratko-userbot";

fn channel(p: &Peer) -> Option<&t::Channel> {
    match p {
        Peer::Group(g) => match &g.raw {
            e::Chat::Channel(c) => Some(c),
            _ => None,
        },
        Peer::Channel(c) => Some(&c.raw),
        _ => None,
    }
}

fn private(c: &t::Channel) -> bool {
    c.creator
        && c.forum
        && c.megagroup
        && !c.left
        && c.username.is_none()
        && !c
            .usernames
            .as_ref()
            .is_some_and(|names| names.iter().any(|e::Username::Username(n)| n.active))
}

fn unpack(response: e::Updates) -> Result<(Vec<e::Chat>, Vec<e::Update>)> {
    match response {
        e::Updates::Updates(u) => Ok((u.chats, u.updates)),
        e::Updates::Combined(u) => Ok((u.chats, u.updates)),
        e::Updates::UpdateShort(u) => Ok((vec![], vec![u.update])),
        _ => Err("Telegram не вернул обновления форума".into()),
    }
}

async fn service(client: &Client) -> Result<PeerRef> {
    let mut dialogs = client.iter_dialogs();
    let mut legacy = None;
    while let Some(d) = dialogs.next().await.map_err(|e| e.to_string())? {
        let Some(c) = channel(d.peer()).filter(|c| private(c)) else {
            continue;
        };
        if c.title.eq_ignore_ascii_case(TITLE) {
            return Ok(d.peer_ref());
        }
        if c.title.eq_ignore_ascii_case("heroku-userbot") {
            legacy = Some(d.peer_ref())
        }
    }
    if let Some(p) = legacy {
        return Ok(p);
    }
    let response = client
        .invoke(&f::channels::CreateChannel {
            megagroup: true,
            forum: true,
            broadcast: false,
            for_import: false,
            title: TITLE.into(),
            about: "Content related to Ratko will be here".into(),
            geo_point: None,
            address: None,
            ttl_period: None,
        })
        .await
        .map_err(|e| e.to_string())?;
    for chat in unpack(response)?.0 {
        if let e::Chat::Channel(c) = chat
            && private(&c)
            && c.title == TITLE
        {
            return Ok(PeerRef {
                id: PeerId::channel(c.id).ok_or("ID форума")?,
                auth: PeerAuth::from_hash(c.access_hash.ok_or("Нет доступа к форуму")?),
            });
        }
    }
    Err("Не найден созданный форум".into())
}

async fn create(
    client: &Client,
    peer: PeerRef,
    title: &str,
    random_id: i64,
    color: Option<i32>,
    emoji: Option<i64>,
) -> Result<i32> {
    if title.trim().is_empty() || title.chars().count() > 128 {
        return Err("Недопустимое название топика".into());
    }
    let result = client
        .invoke(&f::messages::CreateForumTopic {
            peer: peer.into(),
            title: title.into(),
            title_missing: false,
            random_id,
            icon_color: color,
            icon_emoji_id: emoji,
            send_as: None,
        })
        .await
        .map_err(|e| e.to_string())?;
    let (_, updates) = unpack(result)?;
    updates.iter().find_map(|u|match u{
        e::Update::MessageId(m) if m.random_id==random_id=>Some(m.id),
        _=>None
    }).or_else(||updates.iter().find_map(|u|match u{
        e::Update::NewChannelMessage(m)=>match &m.message{
            e::Message::Service(s) if matches!(&s.action,e::MessageAction::TopicCreate(a) if a.title==title)=>Some(s.id),
            _=>None
        },
        _=>None
    })).ok_or_else(||"Нет ID созданного топика".into())
}

async fn topic(client: &Client, p: PeerRef, title: &str, desc: &str, premium: bool) -> Result<i32> {
    let e::messages::ForumTopics::Topics(r) = client
        .invoke(&f::messages::GetForumTopics {
            peer: p.into(),
            q: Some(title.into()),
            offset_date: 0,
            offset_id: 0,
            offset_topic: 0,
            limit: 100,
        })
        .await
        .map_err(|e| e.to_string())?;
    for topic in r.topics {
        if let e::ForumTopic::Topic(t) = topic
            && t.title.eq_ignore_ascii_case(title)
        {
            if title == "Logs" && t.top_message == t.id + 1 {
                let msgs = client
                    .get_messages_by_id(p, &[t.top_message])
                    .await
                    .map_err(|e| e.to_string())?;
                if let Some(Some(m)) = msgs.first()
                    && m.outgoing()
                    && m.text() == "INFO Ratko запущен"
                {
                    let _ = m.edit(desc).await;
                }
            }
            return Ok(t.id);
        }
    }
    let mut bytes = [0; 8];
    getrandom::fill(&mut bytes).map_err(|e| e.to_string())?;
    let id = create(
        client,
        p,
        title,
        i64::from_le_bytes(bytes),
        None,
        premium.then_some(5877307202888273539),
    )
    .await?;
    client
        .send_message(
            p,
            grammers_client::message::InputMessage::new()
                .text(desc)
                .reply_to(Some(id)),
        )
        .await
        .map_err(|e| e.to_string())?;
    Ok(id)
}

async fn verify(client: &Client, p: PeerRef, owner: PeerId, bot: Option<PeerId>) -> Result<bool> {
    let peer = client.resolve_peer(p).await.map_err(|e| e.to_string())?;
    if !channel(&peer).is_some_and(private) {
        return Err("Форум не приватный".into());
    }
    verify_members(client, p, owner, bot).await
}

async fn verify_members(
    client: &Client,
    p: PeerRef,
    owner: PeerId,
    bot: Option<PeerId>,
) -> Result<bool> {
    let mut members = client.iter_participants(p);
    let mut found = false;
    let mut invited = false;
    while let Some(m) = members.next().await.map_err(|e| e.to_string())? {
        if m.user.id() == owner {
            found = true
        } else if Some(m.user.id()) == bot {
            invited = true
        } else {
            return Err("В форуме есть другие участники".into());
        }
    }
    if !found {
        return Err("Не найден владелец форума".into());
    }
    Ok(invited)
}

struct ForumTopicsState {
    peer: PeerRef,
    owner: PeerId,
    bot: Option<PeerId>,
    bot_ref: Option<PeerRef>,
    premium: bool,
    backups: Option<i32>,
    assets: Option<i32>,
}

static TOPICS: std::sync::Mutex<Option<ForumTopicsState>> = std::sync::Mutex::new(None);

pub(crate) async fn module_channel(
    client: &Client,
    req: &Value,
    can_create: bool,
) -> Result<Value> {
    static LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _guard = LOCK.lock().await;
    let title = req["title"].as_str().unwrap_or("").trim();
    if title.is_empty()
        || title.chars().count() > 128
        || title.eq_ignore_ascii_case(TITLE)
        || title.eq_ignore_ascii_case("heroku-userbot")
    {
        return Err("Недопустимое название канала модуля".into());
    }
    let (owner, bot) = {
        let guard = TOPICS.lock().map_err(|_| "Форум недоступен")?;
        let state = guard.as_ref().ok_or("Форум ещё не подключён")?;
        (state.owner, state.bot_ref)
    };
    let broadcast = req["channel"] == true;
    let forum = req["forum"] == true;
    if broadcast && forum {
        return Err("Канал не может быть форумом".into());
    }
    let matches = |c: &t::Channel| {
        c.title == title
            && c.creator
            && !c.left
            && c.username.is_none()
            && c.broadcast == broadcast
            && c.forum == forum
            && !c
                .usernames
                .as_ref()
                .is_some_and(|names| names.iter().any(|e::Username::Username(n)| n.active))
    };
    let mut dialogs = client.iter_dialogs();
    let mut found = None;
    while let Some(d) = dialogs.next().await.map_err(|e| e.to_string())? {
        if channel(d.peer()).is_some_and(matches) {
            found = Some(d.peer_ref());
            break;
        }
    }
    let created = found.is_none();
    let peer = if let Some(p) = found {
        p
    } else {
        if !can_create {
            return Err("Создание канала доступно из исходящей команды".into());
        }
        let res = client
            .invoke(&f::channels::CreateChannel {
                megagroup: !broadcast,
                forum,
                broadcast,
                for_import: false,
                title: title.into(),
                about: req["description"]
                    .as_str()
                    .unwrap_or("")
                    .chars()
                    .take(255)
                    .collect(),
                geo_point: None,
                address: None,
                ttl_period: None,
            })
            .await
            .map_err(|e| e.to_string())?;
        let c = unpack(res)?
            .0
            .into_iter()
            .find_map(|chat| match chat {
                e::Chat::Channel(c) if matches(&c) => Some(c),
                _ => None,
            })
            .ok_or("Не найден приватный канал")?;
        PeerRef {
            id: PeerId::channel(c.id).ok_or("ID канала")?,
            auth: PeerAuth::from_hash(c.access_hash.ok_or("Нет доступа к каналу")?),
        }
    };
    let bot_id = bot.map(|p| p.id);
    let invited = verify_members(client, peer, owner, bot_id).await?;
    let id = peer.id.bare_id().ok_or("ID канала")?;
    if req["invite_bot"] == true && !invited {
        if !can_create {
            return Err("Приглашение бота доступно из исходящей команды".into());
        }
        let e::InputPeer::User(u) = bot.ok_or("Нет inline-бота")?.into() else {
            return Err("Нет бота".into());
        };
        client
            .invoke(&f::channels::InviteToChannel {
                channel: e::InputChannel::Channel(t::InputChannel {
                    channel_id: id,
                    access_hash: peer.auth.hash(),
                }),
                users: vec![e::InputUser::User(t::InputUser {
                    user_id: u.user_id,
                    access_hash: u.access_hash,
                })],
            })
            .await
            .map_err(|e| e.to_string())?;
        if !verify_members(client, peer, owner, bot_id).await? {
            return Err("Бот не добавлен".into());
        }
    }
    Ok(
        json!({"id":id,"title":title,"created":created,"forum":forum,"broadcast":broadcast,"megagroup":!broadcast}),
    )
}

pub async fn backup(client: &Client) -> Option<(PeerRef, i32)> {
    let (p, owner, bot, premium, existing) = {
        let guard = TOPICS.lock().ok()?;
        let st = guard.as_ref()?;
        (st.peer, st.owner, st.bot, st.premium, st.backups)
    };
    verify(client, p, owner, bot).await.ok()?;
    if let Some(id) = existing {
        return Some((p, id));
    }
    let id = topic(
        client,
        p,
        "Backups",
        "Your Ratko backups will be stored here",
        premium,
    )
    .await
    .ok()?;
    if let Ok(mut guard) = TOPICS.lock()
        && let Some(st) = guard.as_mut()
    {
        st.backups = Some(id);
    }
    Some((p, id))
}

#[allow(dead_code)]
pub async fn assets(client: &Client) -> Option<(PeerRef, i32)> {
    let (p, owner, bot, premium, existing) = {
        let guard = TOPICS.lock().ok()?;
        let st = guard.as_ref()?;
        (st.peer, st.owner, st.bot, st.premium, st.assets)
    };
    verify(client, p, owner, bot).await.ok()?;
    if let Some(id) = existing {
        return Some((p, id));
    }
    let id = topic(
        client,
        p,
        "Assets",
        "Your Ratko assets will be stored here",
        premium,
    )
    .await
    .ok()?;
    if let Ok(mut guard) = TOPICS.lock()
        && let Some(st) = guard.as_mut()
    {
        st.assets = Some(id);
    }
    Some((p, id))
}

pub fn invalidate_backup() {
    if let Ok(mut guard) = TOPICS.lock()
        && let Some(st) = guard.as_mut()
    {
        st.backups = None;
    }
}

pub fn level(name: &str) -> Option<u16> {
    Some(match name {
        "ALL" => 0,
        "DEBUG" => 10,
        "INFO" => 20,
        "WARNING" => 30,
        "ERROR" => 40,
        "CRITICAL" => 50,
        "DISABLE" => 50000,
        _ => return None,
    })
}
pub struct Logger {
    tx: mpsc::Sender<(String, Option<String>)>,
    recent: std::sync::Mutex<std::collections::BTreeMap<(String, String), std::time::Instant>>,
}
impl Logger {
    fn new(tx: mpsc::Sender<(String, Option<String>)>) -> Self {
        Self {
            tx,
            recent: Default::default(),
        }
    }
}
#[test]
fn telegram_threshold_and_redaction() {
    let mut s: crate::commands::Settings =
        serde_json::from_str(r#"{"prefix":".","aliases":{},"blocked":[]}"#).unwrap();
    let (tx, mut rx) = mpsc::channel(4);
    let logger = Logger::new(tx);
    logger.record(&s, "ping", None);
    assert!(rx.try_recv().is_err());
    logger.record(&s, "lm", Some("token=example\n  ↳ load, строка 4".into()));
    let error = rx.try_recv().unwrap().1.unwrap();
    assert!(!error.contains("example") && error.contains("строка 4"));
    // Repeated identical error within cooldown is suppressed
    logger.record(&s, "lm", Some("token=example\n  ↳ load, строка 4".into()));
    assert!(rx.try_recv().is_err());
    logger.record_level(&s, 30, "warn", Some("warning".into()));
    assert!(rx.try_recv().is_err());
    s.options
        .insert("Tester.tglog_level".into(), "WARNING".into());
    logger.record_level(&s, 30, "warn", Some("warning".into()));
    assert!(rx.try_recv().is_ok());
    s.options
        .insert("Tester.tglog_level".into(), "DISABLE".into());
    logger.record(&s, "lm", Some("error".into()));
    assert!(rx.try_recv().is_err());
}
impl Logger {
    pub fn record(&self, s: &crate::commands::Settings, source: &str, error: Option<String>) {
        let lvl = if error.is_some() { 40 } else { 20 };
        self.record_level(s, lvl, source, error);
    }
    pub fn record_level(
        &self,
        s: &crate::commands::Settings,
        msg_level: u16,
        source: &str,
        error: Option<String>,
    ) {
        let threshold = s
            .options
            .get("Tester.tglog_level")
            .and_then(|v| level(v))
            .unwrap_or(40);
        if threshold > msg_level {
            return;
        }
        let label = match msg_level {
            0..=10 => "DEBUG",
            11..=20 => "INFO",
            21..=30 => "WARNING",
            31..=40 => "ERROR",
            _ => "CRITICAL",
        };
        let detail: Option<String> = error.map(|e| {
            static REDACT: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
            let re = REDACT.get_or_init(|| {
                regex::Regex::new(r"(?i)https?://\S+|\d{6,}:[\w-]{24,}|(?:token|password|api_hash|authorization)\s*[:=]\s*\S+").unwrap()
            });
            re.replace_all(&e, "[скрыто]").chars().take(4000).collect()
        });
        let summary = detail
            .as_deref()
            .and_then(|d| d.lines().next())
            .unwrap_or("")
            .chars()
            .take(160)
            .collect::<String>();
        let dedup_key = (source.chars().take(80).collect::<String>(), summary);
        let now = std::time::Instant::now();
        if let Ok(mut map) = self.recent.lock() {
            map.retain(|_, t| now.duration_since(*t).as_secs() < 60);
            if map.contains_key(&dedup_key) {
                return;
            }
            if map.len() >= 128 {
                map.pop_first();
            }
            map.insert(dedup_key, now);
        }
        let _ = self.tx.try_send((
            format!("{label} · {}", source.chars().take(80).collect::<String>()),
            detail,
        ));
    }
}

async fn avatar(client: &Client, p: PeerRef) -> Result<()> {
    let peer = client.resolve_peer(p).await.map_err(|e| e.to_string())?;
    if !channel(&peer).is_some_and(|c| matches!(c.photo, e::ChatPhoto::Empty)) {
        return Ok(());
    }
    let data = include_bytes!("forum-banner.jpg");
    let file = client
        .upload_stream(&mut data.as_slice(), data.len(), "banner.jpg".into())
        .await
        .map_err(|e| e.to_string())?;
    client
        .invoke(&f::channels::EditPhoto {
            channel: e::InputChannel::Channel(t::InputChannel {
                channel_id: p.id.bare_id().unwrap(),
                access_hash: p.auth.hash(),
            }),
            photo: e::InputChatPhoto::InputChatUploadedPhoto(t::InputChatUploadedPhoto {
                file: Some(file.raw),
                video: None,
                video_start_ts: None,
                video_emoji_markup: None,
            }),
        })
        .await
        .map_err(|e| e.to_string())?;
    Ok(())
}

async fn forward(
    client: Client,
    owner: PeerId,
    bot: Option<PeerRef>,
    api: Option<crate::modules::LogApi>,
    premium: bool,
    mut rx: mpsc::Receiver<(String, Option<String>)>,
) -> Result<()> {
    let p = service(&client).await?;
    let bot_id = bot.map(|b| b.id);
    let invited = verify(&client, p, owner, bot_id).await?;
    if let Err(e) = avatar(&client, p).await {
        eprintln!("Аватар форума: {e}")
    }
    let _ = client
        .invoke(&f::messages::EditForumTopic {
            peer: p.into(),
            topic_id: 1,
            title: None,
            icon_emoji_id: None,
            closed: None,
            hidden: Some(true),
        })
        .await;
    let mut assets_id = None;
    let mut backups_id = None;
    for (title, desc) in [
        ("Assets", "Your Ratko assets will be stored here"),
        ("Backups", "Your Ratko backups will be stored here"),
    ] {
        match topic(&client, p, title, desc, premium).await {
            Ok(id) => {
                if title == "Backups" {
                    backups_id = Some(id);
                } else if title == "Assets" {
                    assets_id = Some(id);
                }
                println!("{title}: https://t.me/c/{}/{id}", p.id.bare_id().unwrap());
            }
            Err(e) => eprintln!("{title}: {e}"),
        }
    }
    if let Ok(mut guard) = TOPICS.lock() {
        *guard = Some(ForumTopicsState {
            peer: p,
            owner,
            bot: bot_id,
            bot_ref: bot,
            premium,
            backups: backups_id,
            assets: assets_id,
        });
    }
    const DESC: &str = "📊 Inline logs and error reports will be stored here";
    let mut thread = topic(&client, p, "Logs", DESC, premium).await?;
    let api = api.ok_or("Для inline-логов нужен Bot API")?;
    if !invited && let Some(bot) = bot {
        let e::InputPeer::User(u) = bot.into() else {
            return Err("Нет бота".into());
        };
        let channel = e::InputChannel::Channel(t::InputChannel {
            channel_id: p.id.bare_id().unwrap(),
            access_hash: p.auth.hash(),
        });
        client
            .invoke(&f::channels::InviteToChannel {
                channel,
                users: vec![e::InputUser::User(t::InputUser {
                    user_id: u.user_id,
                    access_hash: u.access_hash,
                })],
            })
            .await
            .map_err(|e| e.to_string())?;
    }
    if !verify(&client, p, owner, bot_id).await? {
        return Err("Бот не добавлен в форум".into());
    }
    println!(
        "Logs: https://t.me/c/{}/{thread} · Bot API",
        p.id.bare_id().unwrap()
    );
    let chat = p.id.bot_api_dialog_id().ok_or("Нет ID форума")?;
    while let Some((text, detail)) = rx.recv().await {
        match verify(&client, p, owner, bot_id).await {
            Ok(true) => {}
            Ok(false) => {
                eprintln!("Logs: бот удалён из форума");
                tokio::time::sleep(std::time::Duration::from_secs(10)).await;
                continue;
            }
            Err(e) if e.contains("другие участники") || e.contains("не приватный") =>
            {
                return Err(e);
            }
            Err(e) => {
                eprintln!("Logs verify: {e}");
                tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                continue;
            }
        }
        if let Err(e) = api.log(chat, thread, &text, detail.as_deref()).await {
            eprintln!("Logs: {e}");
            if let Ok(id) = topic(&client, p, "Logs", DESC, premium).await
                && id != thread
            {
                thread = id;
                let _ = api.log(chat, thread, &text, detail.as_deref()).await;
            }
        }
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    }
    Ok(())
}

pub fn start(
    client: Client,
    owner: PeerId,
    bot: Option<PeerRef>,
    api: Option<crate::modules::LogApi>,
    premium: bool,
) -> Logger {
    let (tx, rx) = mpsc::channel(100);
    tokio::spawn(async move {
        if let Err(e) = forward(client, owner, bot, api, premium, rx).await {
            eprintln!("Logs: {e}")
        }
    });
    Logger::new(tx)
}

pub(crate) mod requests;
pub async fn resolve(
    client: &Client,
    current: PeerRef,
    value: &Value,
    name: &str,
) -> Result<PeerRef> {
    let value = value
        .get("id")
        .or_else(|| value.get("channel_id"))
        .unwrap_or(value);
    let peer = if let Some(id) = value.as_i64().or_else(|| value.as_str()?.parse().ok()) {
        let matches =
            |p: PeerRef| p.id.bot_api_dialog_id() == Some(id) || p.id.bare_id() == Some(id);
        if matches(current) && current.id.bot_api_dialog_id().is_some_and(|v| v < 0) {
            current
        } else {
            let mut dialogs = client.iter_dialogs();
            loop {
                let d = dialogs
                    .next()
                    .await
                    .map_err(|e| e.to_string())?
                    .ok_or("Форум не найден")?;
                if matches(d.peer_ref())
                    && channel(d.peer()).is_some_and(|c| {
                        c.megagroup
                            || c.forum
                            || name == "GetRepliesRequest"
                            || name == "ReadDiscussionRequest"
                    })
                {
                    break d.peer_ref();
                }
            }
        }
    } else {
        let name = value.as_str().ok_or("Некорректный peer")?;
        client
            .resolve_username(name.trim_start_matches('@'))
            .await
            .map_err(|e| e.to_string())?
            .ok_or("Форум не найден")?
            .to_ref()
            .await
            .map_err(|e| e.to_string())?
            .ok_or("Нет доступа к форуму")?
    };
    if name == "send"
        && !channel(&client.resolve_peer(peer).await.map_err(|e| e.to_string())?)
            .is_some_and(|c| c.forum)
    {
        return Err("Указанный чат не является форумом".into());
    }
    Ok(peer)
}
pub async fn request(
    client: &Client,
    current: PeerRef,
    method: &str,
    params: &Value,
) -> Result<Value> {
    let (_, name) = method.split_once('.').ok_or("Нет имени метода")?;
    let value = params
        .get("peer")
        .or_else(|| params.get("channel"))
        .ok_or("Нет peer")?;
    let peer = resolve(client, current, value, name).await?;
    if name != "CreateForumTopicRequest" {
        return requests::invoke(client, peer, name, params).await;
    }
    if !params["send_as"].is_null() {
        return Err("send_as пока не поддерживается".into());
    }
    let title = params["title"].as_str().ok_or("Нет title")?;
    let random = params["random_id"].as_i64().ok_or("Нет random_id")?;
    let color = serde_json::from_value(params["icon_color"].clone()).map_err(|e| e.to_string())?;
    let id = create(
        client,
        peer,
        title,
        random,
        color,
        params["icon_emoji_id"].as_i64(),
    )
    .await?;
    Ok(
        json!({"_type":"Updates","updates":[{"_type":"UpdateMessageID","random_id":random,"id":id}]}),
    )
}
