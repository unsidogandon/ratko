use super::*;
use crate::{rich, runtime::Runtime};
use grammers_client::{message::InputRichMessage, tl};
use std::time::{Duration, Instant};

fn view(rt: &mut Runtime, html: String) -> Option<String> {
    let mut random = [0; 16];
    getrandom::fill(&mut random).ok()?;
    let key = format!("view {:032x}", u128::from_le_bytes(random));
    rt.views
        .retain(|_, (created, _)| created.elapsed() < Duration::from_secs(60));
    if rt.views.len() >= 64 {
        return None;
    }
    rt.views.insert(key.clone(), (Instant::now(), html));
    Some(key)
}

fn emoji_links(html: &str) -> String {
    let mut output = String::new();
    let mut rest = html;
    loop {
        let tg = rest.find("<tg-emoji emoji-id=");
        let hk = rest.find("<emoji document_id=");
        let (idx, prefix_len, close_tag) = match (tg, hk) {
            (Some(a), Some(b)) if a <= b => (a, "<tg-emoji emoji-id=".len(), "</tg-emoji>"),
            (Some(a), None) => (a, "<tg-emoji emoji-id=".len(), "</tg-emoji>"),
            (_, Some(b)) => (b, "<emoji document_id=".len(), "</emoji>"),
            (None, None) => break,
        };
        let (before, after_start) = rest.split_at(idx);
        let after = &after_start[prefix_len..];
        let Some((id, content)) = after.split_once('>') else {
            break;
        };
        let Some((emoji, tail)) = content.split_once(close_tag) else {
            break;
        };
        output.push_str(before);
        if let Ok(id) = id.trim_matches(['"', '\'']).parse::<u64>() {
            output.push_str(&format!("<a href=\"tg://emoji?id={id}\">{emoji}</a>"));
        } else {
            output.push_str(emoji)
        }
        rest = tail;
    }
    output.push_str(rest);
    output
}

async fn edit_rich(client: &Client, msg: &Message, html: &str) -> bool {
    let Ok(Some(peer)) = msg.peer_ref().await else {
        return false;
    };
    client
        .invoke(&tl::functions::messages::EditMessage {
            no_webpage: true,
            invert_media: false,
            peer: peer.into(),
            id: msg.id(),
            message: None,
            media: None,
            reply_markup: None,
            entities: None,
            schedule_date: None,
            schedule_repeat_period: None,
            quick_reply_shortcut_id: None,
            rich_message: Some(InputRichMessage::html(html).raw),
        })
        .await
        .is_ok()
}

pub async fn deliver(
    client: &Client,
    msg: &Message,
    rt: &mut Runtime,
    s: &Settings,
    cmd: &str,
    plain: &str,
    premium: bool,
) -> bool {
    let Some(module) = (match cmd {
        "help" | "modules" => Some("Help"),
        "info" => Some("RatkoInfo"),
        "ping" => Some("Tester"),
        "ratko" | "heroku" => Some("Settings"),
        "tr" if rt.rich_response.is_some() => Some("Translator"),
        _ => None,
    }) else {
        return false;
    };
    let links = !premium && s.ui.exteragram_emoji;
    let config = |option: &str| value(s, &format!("{module}.{option}"));
    let mut url = if module == "Settings" {
        info::RATKO_BANNER
    } else {
        config("banner_url")
    }
    .to_string();
    if module == "RatkoInfo" && config("random_cats") == "true" {
        url = format!(
            "https://cataas.com/cat?width=900&height=700&fit=cover&t={}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        );
    }
    if module == "Translator" || config("rich_mode") == "true" {
        let content = rt
            .rich_response
            .take()
            .unwrap_or_else(|| plain.replace('\n', "<br>"));
        let mut html = if links {
            emoji_links(&content)
        } else {
            content
        };
        if module != "Tester" && !url.is_empty() && !html.contains("<figure>") {
            html = format!("<figure><img src=\"{}\"/></figure>{html}", escape(&url))
        }
        if premium {
            if edit_rich(client, msg, &html).await {
                return true;
            }
            if let Some((_, without)) = html.split_once("</figure>") {
                if edit_rich(client, msg, without).await {
                    return true;
                }
            }
        }
        if let Some(bot) = rt.bot {
            if let (Some(key), Ok(Some(peer))) = (view(rt, html), msg.peer_ref().await) {
                let msg = msg.clone();
                let fallback = rich::render_for(plain, links);
                let mut query = client.inline_query(bot, &key).peer(peer);
                tokio::spawn(async move {
                    let sent =
                        match tokio::time::timeout(Duration::from_secs(15), query.next()).await {
                            Ok(Ok(Some(result))) => result.send(peer).await.is_ok(),
                            _ => false,
                        };
                    if sent {
                        let _ = msg.delete().await;
                    } else {
                        let _ = msg.edit(fallback).await;
                    }
                });
                return true;
            }
        }
    }
    if url.is_empty() {
        return false;
    }
    let text = rich::render_for(plain, links).invert_media(config("invert_media") == "true");
    let text = if !premium
        || config(if module == "Help" {
            "media_quote"
        } else {
            "quote_media"
        }) == "true"
    {
        text.link_preview(true).media(tl::types::InputMediaWebPage {
            force_large_media: false,
            force_small_media: false,
            optional: true,
            url,
        })
    } else {
        text.photo_url(url)
    };
    msg.edit(text).await.is_ok()
}

/// Request actual inline results without publishing a message to a chat.
pub fn verify_inline(client: &Client, rt: &mut Runtime, s: &Settings) {
    let Some(bot) = rt.bot else { return };
    let info = s
        .label("heroku_info.rich_info_message", "")
        .replace("{banner_url}", value(s, "RatkoInfo.banner_url"));
    let Some(info_key) = view(rt, emoji_links(&info)) else {
        return;
    };
    let Some(help_key) = view(
        rt,
        emoji_links(&format!(
            "{} <b>Ratko</b><details><summary>Встроенные модули</summary><p>☃️ <code>Help</code>: ( help | helphide | support )</p></details>",
            value(s, "Help.desc_icon")
        )),
    ) else {
        return;
    };
    let Some(ratko_key) = view(rt, emoji_links(&info::ratko_rich(s))) else {
        return;
    };
    let Some(ping_key) = view(
        rt,
        emoji_links(
            &value(s, "Tester.custom_message")
                .replace("{ping}", "1.00")
                .replace("{uptime}", "0:00:01")
                .replace('\n', "<br>"),
        ),
    ) else {
        return;
    };
    let client = client.clone();
    tokio::spawn(async move {
        for (label, query) in [
            ("plugin_form", "cfg form-probe"),
            ("config", "cfg root"),
            ("settings", "cfg settings"),
            ("restart", "cfg restart"),
            ("secure_boot", "cfg restart-safe"),
            ("core", "cfg core"),
            ("module", "cfg Help"),
            ("toggle", "cfg Help.rich_mode"),
            ("logs", "cfg logs:check:menu"),
            ("log_confirm", "cfg logs:check:20"),
            ("languages", "cfg setlang"),
            ("meme_languages", "cfg memelang"),
            ("downloaded", "cfg langfiles"),
            ("help", &help_key),
            ("info", &info_key),
            ("ping", &ping_key),
            ("ratko", &ratko_key),
        ] {
            let mut results = client.inline_query(bot, query);
            let status = match tokio::time::timeout(Duration::from_secs(15), results.next()).await {
                Ok(Ok(Some(result))) => match result.raw {
                    tl::enums::BotInlineResult::Result(r) => match r.send_message {
                        tl::enums::BotInlineMessage::RichMessage(_) => "rich",
                        tl::enums::BotInlineMessage::Text(t) if t.reply_markup.is_some() => {
                            "buttons"
                        }
                        _ => "unexpected content",
                    },
                    _ => "unexpected result",
                },
                Ok(Err(e)) => {
                    eprintln!("Telegram inline {label}: {e}");
                    "RPC error"
                }
                Ok(Ok(None)) => "empty",
                Err(_) => "timeout",
            };
            println!("Inline check {label}: {status}");
        }
    });
}

#[test]
fn preserve_emoji_and_text() {
    assert_eq!(
        emoji_links("a<tg-emoji emoji-id=123>🌘</tg-emoji>б"),
        "a<a href=\"tg://emoji?id=123\">🌘</a>б"
    )
}
