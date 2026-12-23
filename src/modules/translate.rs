use super::*;
use grammers_client::{message::InputMessage, tl};
mod document;

fn entity_offset(entity: &tl::enums::MessageEntity) -> i32 {
    use tl::enums::MessageEntity as ME;
    match entity {
        ME::Unknown(e) => e.offset,
        ME::Mention(e) => e.offset,
        ME::Hashtag(e) => e.offset,
        ME::BotCommand(e) => e.offset,
        ME::Url(e) => e.offset,
        ME::Email(e) => e.offset,
        ME::Bold(e) => e.offset,
        ME::Italic(e) => e.offset,
        ME::Code(e) => e.offset,
        ME::Pre(e) => e.offset,
        ME::TextUrl(e) => e.offset,
        ME::MentionName(e) => e.offset,
        ME::InputMessageEntityMentionName(e) => e.offset,
        ME::Phone(e) => e.offset,
        ME::Cashtag(e) => e.offset,
        ME::Underline(e) => e.offset,
        ME::Strike(e) => e.offset,
        ME::BankCard(e) => e.offset,
        ME::Spoiler(e) => e.offset,
        ME::CustomEmoji(e) => e.offset,
        ME::Blockquote(e) => e.offset,
        ME::FormattedDate(e) => e.offset,
        ME::DiffInsert(e) => e.offset,
        ME::DiffReplace(e) => e.offset,
        ME::DiffDelete(e) => e.offset,
        ME::TonAddress(e) => e.offset,
    }
}

fn entity_offset_mut(entity: &mut tl::enums::MessageEntity) -> &mut i32 {
    use tl::enums::MessageEntity as ME;
    match entity {
        ME::Unknown(e) => &mut e.offset,
        ME::Mention(e) => &mut e.offset,
        ME::Hashtag(e) => &mut e.offset,
        ME::BotCommand(e) => &mut e.offset,
        ME::Url(e) => &mut e.offset,
        ME::Email(e) => &mut e.offset,
        ME::Bold(e) => &mut e.offset,
        ME::Italic(e) => &mut e.offset,
        ME::Code(e) => &mut e.offset,
        ME::Pre(e) => &mut e.offset,
        ME::TextUrl(e) => &mut e.offset,
        ME::MentionName(e) => &mut e.offset,
        ME::InputMessageEntityMentionName(e) => &mut e.offset,
        ME::Phone(e) => &mut e.offset,
        ME::Cashtag(e) => &mut e.offset,
        ME::Underline(e) => &mut e.offset,
        ME::Strike(e) => &mut e.offset,
        ME::BankCard(e) => &mut e.offset,
        ME::Spoiler(e) => &mut e.offset,
        ME::CustomEmoji(e) => &mut e.offset,
        ME::Blockquote(e) => &mut e.offset,
        ME::FormattedDate(e) => &mut e.offset,
        ME::DiffInsert(e) => &mut e.offset,
        ME::DiffReplace(e) => &mut e.offset,
        ME::DiffDelete(e) => &mut e.offset,
        ME::TonAddress(e) => &mut e.offset,
    }
}

fn map_emoji_links(
    entities: Vec<tl::enums::MessageEntity>,
    emoji_links: bool,
) -> Vec<tl::enums::MessageEntity> {
    if !emoji_links {
        return entities;
    }
    entities
        .into_iter()
        .map(|entity| match entity {
            tl::enums::MessageEntity::CustomEmoji(emoji) => tl::types::MessageEntityTextUrl {
                offset: emoji.offset,
                length: emoji.length,
                url: format!("tg://emoji?id={}", emoji.document_id),
            }
            .into(),
            other => other,
        })
        .collect()
}

fn build_translated_message(
    template: Option<&str>,
    text: String,
    entities: Vec<tl::enums::MessageEntity>,
    emoji_links: bool,
) -> (String, Vec<tl::enums::MessageEntity>) {
    let Some(tpl) = template else {
        return (text, map_emoji_links(entities, emoji_links));
    };
    let Some((before, after)) = tpl.split_once("{tr_text}") else {
        let (plain, tpl_entities) = crate::rich::parse(tpl);
        return (plain, map_emoji_links(tpl_entities, emoji_links));
    };
    let (prefix_plain, _) = crate::rich::parse(before);
    let base_offset = prefix_plain.encode_utf16().count() as i32;
    let text_len = text.encode_utf16().count() as i32;
    let full_html = format!("{before}{}{after}", crate::rich::escape(&text));
    let (full_text, mut merged) = crate::rich::parse(&full_html);
    let in_blockquote = merged.iter().any(|entity| match entity {
        tl::enums::MessageEntity::Blockquote(b) => {
            b.offset <= base_offset && b.offset + b.length >= base_offset + text_len
        }
        _ => false,
    });
    for mut entity in entities {
        if in_blockquote && matches!(entity, tl::enums::MessageEntity::Blockquote(_)) {
            continue;
        }
        *entity_offset_mut(&mut entity) += base_offset;
        merged.push(entity);
    }
    merged.sort_by_key(entity_offset);
    (full_text, map_emoji_links(merged, emoji_links))
}

fn parse(args: &str) -> (&str, &str) {
    let (first, rest) = args.split_once(char::is_whitespace).unwrap_or((args, ""));
    if first.len() == 2 && first.bytes().all(|b| b.is_ascii_alphabetic()) {
        (first, rest.trim())
    } else {
        ("ru", args)
    }
}
async fn google(language: String, text: String) -> Reply {
    let bytes = tokio::task::spawn_blocking(move || {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(std::time::Duration::from_secs(15)))
            .build()
            .into();
        agent
            .get("https://translate.googleapis.com/translate_a/single")
            .query("client", "gtx")
            .query("sl", "auto")
            .query("tl", language)
            .query("dt", "t")
            .query("q", text)
            .call()?
            .body_mut()
            .with_config()
            .limit(512 * 1024)
            .read_to_vec()
    })
    .await??;
    let json: serde_json::Value = serde_json::from_slice(&bytes)?;
    let result: String = json[0]
        .as_array()
        .ok_or("Нет перевода")?
        .iter()
        .filter_map(|part| part[0].as_str())
        .collect();
    if result.is_empty() {
        return Err("Нет перевода".into());
    }
    Ok(result)
}

pub async fn run(ctx: Context<'_>) -> Reply {
    let error = ctx
        .settings
        .label("translate.error", "❌ Не удалось перевести текст")
        .to_owned();
    translate(ctx).await.or(Ok(error))
}
async fn translate(ctx: Context<'_>) -> Reply {
    let (lang, raw) = parse(ctx.args);
    let lang = if raw == ctx.args {
        ctx.settings.label("translate.language", "ru")
    } else {
        lang
    };
    let mut text = raw.to_owned();
    let mut entities = vec![];
    let google_provider = config::value(ctx.settings, "Translator.provider") == "google";
    if text.is_empty() {
        if let Some(reply) = ctx.msg.get_reply().await? {
            if !google_provider && reply.rich_message().is_some() {
                let peer = reply
                    .peer_ref()
                    .await
                    .map_err(|e| e.to_string())?
                    .ok_or("Чат недоступен")?;
                let tl::enums::messages::TranslatedRichMessage::Message(result) = ctx
                    .client
                    .invoke(&tl::functions::messages::TranslateRichMessage {
                        peer: Some(peer.into()),
                        id: Some(vec![reply.id()]),
                        text: None,
                        to_lang: lang.to_lowercase(),
                        tone: None,
                    })
                    .await?;
                let Some(tl::enums::RichMessage::Message(doc)) = result.result.first() else {
                    return Err("Пустой перевод".into());
                };
                let html = document::render(&doc.blocks);
                if html.trim().is_empty() {
                    return Err("Пустой перевод".into());
                }
                let plain = crate::rich::escape(&document::plain(&html));
                if config::value(ctx.settings, "Translator.only_text") != "true" {
                    ctx.runtime.rich_response = Some(html);
                }
                return Ok(plain);
            }
            text = reply.text().to_owned();
            entities = reply.fmt_entities().cloned().unwrap_or_default();
        }
    }
    if text.is_empty() {
        return Ok(ctx
            .settings
            .label("translate.no_args", "❌ Не указаны аргументы")
            .into());
    }
    let (output, output_entities) = if google_provider {
        (google(lang.to_lowercase(), text).await?, Vec::new())
    } else {
        let request = tl::functions::messages::TranslateText {
            peer: None,
            id: None,
            tone: None,
            to_lang: lang.to_lowercase(),
            text: Some(vec![tl::types::TextWithEntities { text, entities }.into()]),
        };
        let tl::enums::messages::TranslatedText::TranslateResult(result) =
            ctx.client.invoke(&request).await?;
        let Some(tl::enums::TextWithEntities::Entities(output)) = result.result.into_iter().next()
        else {
            return Err("Пустой перевод".into());
        };
        (output.text, output.entities)
    };
    let only_text = config::value(ctx.settings, "Translator.only_text") == "true";
    if !output_entities.is_empty() {
        let template = (!only_text).then(|| {
            ctx.settings
                .label("translate.translated_text", "🔁 {tr_text}")
        });
        let (final_text, final_entities) =
            build_translated_message(template, output.clone(), output_entities, ctx.links);
        let input = InputMessage::new()
            .text(final_text)
            .fmt_entities(final_entities);
        let sent = if ctx.msg.outgoing() {
            ctx.msg.edit(input).await
        } else {
            ctx.msg.reply(input).await.map(|_| ())
        };
        if sent.is_ok() {
            return Ok(String::new());
        }
    }
    let text = crate::rich::escape(&output);
    if only_text {
        return Ok(text);
    }
    Ok(ctx
        .settings
        .label("translate.translated_text", "🔁 {tr_text}")
        .replace("{tr_text}", &text))
}
#[test]
fn optional_language() {
    assert_eq!(parse("Hello World"), ("ru", "Hello World"));
    assert_eq!(parse("en Привет"), ("en", "Привет"));
    assert_eq!(parse("de"), ("de", ""));
    assert_eq!(parse(""), ("ru", ""));
}

#[test]
fn preserves_translated_entities() {
    let tpl = "<tg-emoji emoji-id=5787344001862471785>🔁</tg-emoji> Перевод:\n<blockquote>{tr_text}</blockquote>";
    let (text, entities) = build_translated_message(
        Some(tpl),
        "Hello world".into(),
        vec![
            tl::types::MessageEntityBold {
                offset: 0,
                length: 5,
            }
            .into(),
            tl::types::MessageEntityBlockquote {
                collapsed: false,
                offset: 0,
                length: 11,
            }
            .into(),
        ],
        false,
    );
    assert_eq!(text, "🔁 Перевод:\nHello world");
    assert_eq!(entities.len(), 3);
    assert!(matches!(
        &entities[0],
        tl::enums::MessageEntity::CustomEmoji(tl::types::MessageEntityCustomEmoji {
            offset: 0,
            length: 2,
            document_id: 5787344001862471785,
        })
    ));
    assert!(matches!(
        &entities[1],
        tl::enums::MessageEntity::Blockquote(tl::types::MessageEntityBlockquote {
            offset: 12,
            length: 11,
            collapsed: false,
        })
    ));
    assert!(matches!(
        &entities[2],
        tl::enums::MessageEntity::Bold(tl::types::MessageEntityBold {
            offset: 12,
            length: 5,
        })
    ));

    let (only, only_entities) = build_translated_message(
        None,
        "😀 hi".into(),
        vec![
            tl::types::MessageEntityCustomEmoji {
                offset: 0,
                length: 2,
                document_id: 123,
            }
            .into(),
        ],
        true,
    );
    assert_eq!(only, "😀 hi");
    assert!(matches!(
        &only_entities[0],
        tl::enums::MessageEntity::TextUrl(tl::types::MessageEntityTextUrl {
            offset: 0,
            length: 2,
            url,
        }) if url == "tg://emoji?id=123"
    ));
}
