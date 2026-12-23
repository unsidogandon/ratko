use super::companion::Result;
use grammers_client::{Client, peer::Peer};
use grammers_session::types::PeerRef;
use std::{fs, io::Write, path::Path, time::Duration};

pub(super) const FILE: &str = ".ratko/inline.json";
const PENDING: &str = ".ratko/inline.pending";
const BOTFATHER: i64 = 93372553;

#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct Registration {
    pub username: String,
    pub token: String,
    pub configured: bool,
}
impl Registration {
    pub fn save(&self) -> Result<()> {
        let mut tmp = tempfile::NamedTempFile::new_in(".ratko")?;
        tmp.write_all(&serde_json::to_vec(self)?)?;
        tmp.as_file().sync_all()?;
        tmp.persist(FILE)?;
        Ok(())
    }
}
fn username() -> Result<String> {
    let mut suffix = [0; 8];
    getrandom::fill(&mut suffix).map_err(|_| "Не удалось сгенерировать username")?;
    let letters = b"abcdefghijklmnopqrstuvwxyz0123456789";
    Ok(format!(
        "Ratko_{}_bot",
        suffix
            .iter()
            .map(|n| letters[*n as usize % letters.len()] as char)
            .collect::<String>()
    ))
}
async fn botfather(user: &Client) -> Result<PeerRef> {
    let Some(Peer::User(bot)) = user.resolve_username("BotFather").await? else {
        return Err("Не найден @BotFather".into());
    };
    if !bot.verified() || !bot.is_bot() || bot.id().bare_id() != Some(BOTFATHER) {
        return Err("Не удалось подтвердить @BotFather".into());
    }
    bot.to_ref()
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "@BotFather недоступен".into())
}
async fn ask(user: &Client, peer: PeerRef, question: &str) -> Result<String> {
    let sent = user.send_message(peer, question).await?;
    // Only accept a new direct reply from the verified BotFather.
    tokio::time::timeout(Duration::from_secs(45), async {
        loop {
            tokio::time::sleep(Duration::from_millis(1200)).await;
            let mut replies = user
                .iter_messages(peer)
                .offset_id(sent.id())
                .reverse(true)
                .limit(3);
            while let Some(m) = replies.next().await? {
                if m.id() > sent.id()
                    && !m.outgoing()
                    && m.sender_id().and_then(|s| s.bare_id()) == Some(BOTFATHER)
                    && m.forward_header().is_none()
                    && !m.text().is_empty()
                {
                    return Ok(m.text().to_owned());
                }
            }
        }
    })
    .await
    .map_err(|_| "Нет ответа от @BotFather за 45 секунд")?
}
fn issued(reply: &str, name: &str) -> Option<String> {
    let link = format!("t.me/{}", name.to_ascii_lowercase());
    if !reply.to_ascii_lowercase().split_whitespace().any(|s| {
        s.trim_end_matches(['.', ',', '!'])
            .trim_start_matches("https://")
            == link
    }) {
        return None;
    }
    let mut matches = reply.split_whitespace().filter(|s| {
        s.split_once(':').is_some_and(|(id, suffix)| {
            (5..=16).contains(&id.len())
                && id.bytes().all(|b| b.is_ascii_digit())
                && (30..=64).contains(&suffix.len())
                && suffix
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        })
    });
    let token = matches.next()?;
    matches.next().is_none().then(|| token.to_owned())
}
pub(super) async fn ensure(user: &Client) -> Result<Registration> {
    if Path::new(FILE).exists() {
        return Ok(serde_json::from_slice(&fs::read(FILE)?)?);
    }
    if Path::new(PENDING).exists() {
        return Err("Регистрация уже начата. Проверь диалог @BotFather. Для подключения созданного бота: .ch_bot_token".into());
    }
    let father = botfather(user).await?;
    let name = username()?;
    if user.resolve_username(&name).await?.is_some() {
        return Err("Сгенерированное имя уже занято".into());
    }
    let mut lock = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(PENDING)?;
    lock.write_all(name.as_bytes())?;
    lock.sync_all()?;
    println!("Ratko: создаю @{name} через @BotFather");
    let reply = ask(user, father, "/newbot").await?.to_lowercase();
    if !reply.contains("name") && !reply.contains("имя") {
        fs::remove_file(PENDING)?;
        return Err("BotFather не принял /newbot. Проверь его ответ в Telegram".into());
    }
    let reply = ask(user, father, "Ratko userbot").await?.to_lowercase();
    if !reply.contains("username") && !reply.contains("имя пользователя") {
        return Err("BotFather не запросил username".into());
    }
    let reply = ask(user, father, &name).await?;
    let token = issued(&reply, &name)
        .ok_or("BotFather не подтвердил создание бота. Проверь его ответ в Telegram")?;
    let registration = Registration {
        username: name,
        token,
        configured: false,
    };
    registration.save()?;
    fs::remove_file(PENDING)?;
    Ok(registration)
}
pub(super) async fn configure(user: &Client, name: &str) -> Result<()> {
    let father = botfather(user).await?;
    let target = format!("@{name}");
    for command in [
        "/setinline",
        &target,
        "user@ratko:~$",
        "/setinlinefeedback",
        &target,
        "Enabled",
    ] {
        ask(user, father, command).await?;
    }
    Ok(())
}
#[test]
fn match_new_registration_only() {
    let fake = format!("{}:{}", "123456789", "x".repeat(35));
    let reply = format!("Done! t.me/Ratko_example_bot.\n{fake}\n");
    assert_eq!(
        issued(&reply, "ratko_example_bot").as_deref(),
        Some(fake.as_str())
    );
    assert!(issued(&reply, "ratko_other_bot").is_none());
    assert!(issued(&fake, "ratko_example_bot").is_none());
    assert!(issued(&format!("{reply}{fake}"), "ratko_example_bot").is_none());
}
