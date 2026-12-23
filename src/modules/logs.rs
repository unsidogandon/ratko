use super::*;
use crate::{rich::render, runtime::Runtime};
use grammers_session::types::PeerRef;
pub(super) const LEVELS: [(&str, i32); 6] = [
    ("🚫 Critical", 50),
    ("🚫 Error", 40),
    ("⚠️ Warning", 30),
    ("ℹ️ Info", 20),
    ("⚠️ Debug", 10),
    ("🧑‍💻 All", 0),
];
fn level(name: &str) -> Option<i32> {
    Some(match name.to_ascii_uppercase().as_str() {
        "CRITICAL" | "FATAL" => 50,
        "ERROR" => 40,
        "WARN" | "WARNING" => 30,
        "INFO" => 20,
        "DEBUG" => 10,
        "ALL" | "NOTSET" => 0,
        _ => name.parse().ok()?,
    })
}
pub(super) fn title(n: i32) -> String {
    match n {
        50 => "CRITICAL",
        40 => "ERROR",
        30 => "WARNING",
        20 => "INFO",
        10 => "DEBUG",
        0 => "NOTSET",
        _ => return n.to_string(),
    }
    .into()
}
fn collect_logs(rt: &Runtime, n: i32) -> String {
    rt.log
        .iter()
        .filter(|(entry_level, _)| i32::from(*entry_level) >= n)
        .map(|(_, line)| line.as_str())
        .collect::<Vec<_>>()
        .join("\n")
}
fn reply_target(msg: &Message) -> Option<i32> {
    if let Some(grammers_client::tl::enums::MessageReplyHeader::Header(header)) = msg.reply_header()
    {
        return header.reply_to_top_id.or(header.reply_to_msg_id);
    }
    msg.reply_to_message_id()
}
pub(super) async fn send(
    client: &Client,
    peer: PeerRef,
    s: &Settings,
    rt: &Runtime,
    n: i32,
) -> Reply {
    send_in_topic(client, peer, s, rt, n, None).await
}
pub(super) async fn send_in_topic(
    client: &Client,
    peer: PeerRef,
    s: &Settings,
    rt: &Runtime,
    n: i32,
    reply_to: Option<i32>,
) -> Reply {
    let text = collect_logs(rt, n);
    let name = title(n);
    if text.is_empty() {
        return Ok(s
            .label("test.no_logs", "Нет записей {}")
            .replace("{}", &name));
    }
    let mut caption = s.label("test.logs_caption", "Ratko {}").to_owned();
    for item in [
        name.as_str(),
        env!("CARGO_PKG_VERSION_MAJOR"),
        env!("CARGO_PKG_VERSION_MINOR"),
        env!("CARGO_PKG_VERSION_PATCH"),
        "",
    ] {
        caption = caption.replacen("{}", item, 1);
    }
    let file = client
        .upload_stream(&mut text.as_bytes(), text.len(), "ratko-logs.txt".into())
        .await?;
    client
        .send_message(peer, render(&caption).document(file).reply_to(reply_to))
        .await?;
    Ok(String::new())
}
pub async fn run(ctx: Context<'_>) -> Reply {
    if ctx.cmd == "clearlogs" {
        ctx.runtime.log.clear();
        ctx.runtime.log_menu = None;
        return Ok(ctx
            .settings
            .label("test.logs_cleared", "Журнал очищен")
            .into());
    }
    let force = ctx
        .args
        .split_whitespace()
        .any(|v| matches!(v, "-f" | "--force"));
    let n = ctx
        .args
        .split_whitespace()
        .find(|v| !matches!(*v, "-f" | "--force"))
        .and_then(level);
    let peer = ctx
        .msg
        .peer_ref()
        .await
        .map_err(|e| e.to_string())?
        .ok_or("Чат недоступен")?;
    if !force && n.is_none_or(|v| v < 30) && ctx.runtime.bot.is_some() {
        let mut bytes = [0; 8];
        getrandom::fill(&mut bytes).map_err(|_| "Не удалось создать меню")?;
        let key = format!("{:016x}", u64::from_le_bytes(bytes));
        let path = format!(
            "logs:{key}:{}",
            n.map_or_else(|| "menu".into(), |v| v.to_string())
        );
        ctx.runtime.log_menu = Some((key, std::time::Instant::now(), peer));
        return config::open(&ctx, &path).await;
    }
    let Some(n) = n else {
        return Ok(ctx
            .settings
            .label("test.set_loglevel", "Укажи уровень")
            .into());
    };
    if n < 30 && !force {
        return Ok(ctx
            .settings
            .label("test.confidential_text", "{0} — .logs {0} -f")
            .replace("{0}", &title(n))
            .replace(
                ".logs",
                &format!(
                    "{}logs",
                    crate::rich::escape(&ctx.settings.prefix.to_string())
                ),
            ));
    }
    let result = send_in_topic(
        ctx.client,
        peer,
        ctx.settings,
        ctx.runtime,
        n,
        reply_target(ctx.msg),
    )
    .await?;
    if result.is_empty() {
        let _ = ctx.msg.delete().await;
    }
    Ok(result)
}

#[test]
fn level_filtering() {
    use crate::runtime::{LOG_CRITICAL, LOG_DEBUG, LOG_ERROR, LOG_INFO, LOG_WARNING};

    let mut rt = Runtime::default();
    rt.record_entry(LOG_DEBUG, "dbg");
    rt.record_entry(LOG_INFO, "inf");
    rt.record_entry(LOG_WARNING, "wrn");
    rt.record_entry(LOG_ERROR, "err");
    rt.record_entry(LOG_CRITICAL, "crt");

    assert_eq!(title(LEVELS[0].1), "CRITICAL");
    assert_eq!(collect_logs(&rt, 50).lines().count(), 1);
    assert!(collect_logs(&rt, 50).contains("crt"));
    assert_eq!(collect_logs(&rt, 40).lines().count(), 2);
    assert_eq!(collect_logs(&rt, 30).lines().count(), 3);
    assert_eq!(collect_logs(&rt, 20).lines().count(), 4);
    assert_eq!(collect_logs(&rt, 10).lines().count(), 5);
    assert_eq!(collect_logs(&rt, 0).lines().count(), 5);
}
