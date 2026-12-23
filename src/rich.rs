use grammers_client::{
    message::InputMessage,
    tl::{enums::MessageEntity, types::*},
};

pub fn escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn tag_name(tag: &str) -> &str {
    tag.trim().split_whitespace().next().unwrap_or("")
}

fn attr_value<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let (_, mut rest) = tag.trim().split_once(char::is_whitespace)?;
    loop {
        rest = rest.trim_start();
        if rest.is_empty() {
            return None;
        }
        let key_end = rest
            .find(|c: char| c == '=' || c.is_whitespace())
            .unwrap_or(rest.len());
        let key = &rest[..key_end];
        if key.is_empty() {
            return None;
        }
        rest = rest[key_end..].trim_start();
        let Some(after_eq) = rest.strip_prefix('=') else {
            continue;
        };
        rest = after_eq.trim_start();
        let (val, tail) = if let Some(s) = rest.strip_prefix('"') {
            s.split_once('"')?
        } else if let Some(s) = rest.strip_prefix('\'') {
            s.split_once('\'')?
        } else {
            let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
            (&rest[..end], &rest[end..])
        };
        if key.eq_ignore_ascii_case(name) {
            return Some(val);
        }
        rest = tail;
    }
}

fn code_language(tag: &str) -> Option<String> {
    attr_value(tag, "class")?
        .split_whitespace()
        .find_map(|token| token.strip_prefix("language-"))
        .filter(|lang| !lang.is_empty())
        .map(str::to_owned)
}

struct OpenTag<'a> {
    open: &'a str,
    offset: i32,
    language: Option<String>,
    suppress: bool,
}

// Ratko templates use Telegram entities measured in UTF-16 code units.
pub(crate) fn parse(mut input: &str) -> (String, Vec<MessageEntity>) {
    let mut text = String::new();
    let mut entities = Vec::new();
    let mut stack: Vec<OpenTag<'_>> = Vec::new();
    let mut pos = 0i32;
    while !input.is_empty() {
        let (part, rest) = input.split_at(input.find('<').unwrap_or(input.len()));
        let part = part
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&#39;", "'")
            .replace("&amp;", "&");
        text.push_str(&part);
        pos += part.encode_utf16().count() as i32;
        let Some((tag, tail)) = rest.strip_prefix('<').and_then(|s| s.split_once('>')) else {
            break;
        };
        input = tail;
        let Some(close) = tag.strip_prefix('/') else {
            if tag.trim_end().ends_with('/') {
                continue;
            }
            let name = tag_name(tag);
            if name.is_empty() {
                continue;
            }
            let mut suppress = false;
            if name.eq_ignore_ascii_case("code")
                && let Some(top) = stack.last_mut()
                && tag_name(top.open).eq_ignore_ascii_case("pre")
            {
                if top.language.is_none() {
                    top.language = code_language(tag);
                }
                suppress = true;
            }
            stack.push(OpenTag {
                open: tag,
                offset: pos,
                language: None,
                suppress,
            });
            continue;
        };
        let close_name = tag_name(close);
        let Some(idx) = stack
            .iter()
            .rposition(|item| tag_name(item.open).eq_ignore_ascii_case(close_name))
        else {
            continue;
        };
        let OpenTag {
            open,
            offset,
            language,
            suppress,
        } = stack.remove(idx);
        if suppress {
            continue;
        }
        let length = pos - offset;
        if length == 0 {
            continue;
        }
        let entity: MessageEntity = match tag_name(open).to_ascii_lowercase().as_str() {
            "b" | "strong" => MessageEntityBold { offset, length }.into(),
            "i" | "em" => MessageEntityItalic { offset, length }.into(),
            "u" => MessageEntityUnderline { offset, length }.into(),
            "s" | "strike" | "del" => MessageEntityStrike { offset, length }.into(),
            "tg-spoiler" => MessageEntitySpoiler { offset, length }.into(),
            "pre" => MessageEntityPre {
                offset,
                length,
                language: language
                    .or_else(|| attr_value(open, "language").map(str::to_owned))
                    .unwrap_or_default(),
            }
            .into(),
            "a" => {
                let Some(url) = attr_value(open, "href") else {
                    continue;
                };
                MessageEntityTextUrl {
                    offset,
                    length,
                    url: url.to_string(),
                }
                .into()
            }
            "code" => MessageEntityCode { offset, length }.into(),
            "blockquote" => MessageEntityBlockquote {
                offset,
                length,
                collapsed: open
                    .split_whitespace()
                    .skip(1)
                    .any(|attr| attr.eq_ignore_ascii_case("expandable")),
            }
            .into(),
            "tg-emoji" => {
                let Some(document_id) = attr_value(open, "emoji-id").and_then(|s| s.parse().ok())
                else {
                    continue;
                };
                MessageEntityCustomEmoji {
                    offset,
                    length,
                    document_id,
                }
                .into()
            }
            "emoji" => {
                let Some(document_id) =
                    attr_value(open, "document_id").and_then(|s| s.parse().ok())
                else {
                    continue;
                };
                MessageEntityCustomEmoji {
                    offset,
                    length,
                    document_id,
                }
                .into()
            }
            _ => continue,
        };
        entities.push((offset, entity));
    }
    entities.sort_by_key(|(offset, _)| *offset);
    (
        text,
        entities.into_iter().map(|(_, entity)| entity).collect(),
    )
}
pub fn render(source: &str) -> InputMessage {
    render_for(source, false)
}
pub fn plain(source: &str) -> String {
    parse(source).0
}
pub fn render_for(source: &str, emoji_links: bool) -> InputMessage {
    let (text, entities) = parse(source);
    let entities = entities.into_iter().map(|e| match e {
        MessageEntity::CustomEmoji(emoji) if emoji_links => MessageEntityTextUrl {
            offset: emoji.offset,
            length: emoji.length,
            url: format!("tg://emoji?id={}", emoji.document_id),
        }
        .into(),
        other => other,
    });
    InputMessage::new().text(text).fmt_entities(entities)
}

#[test]
fn unicode_offsets() {
    let (text, entities) = parse("🌘 <b>Я</b> &lt;b&gt;");
    assert_eq!(text, "🌘 Я <b>");
    let MessageEntity::Bold(b) = &entities[0] else {
        panic!()
    };
    assert_eq!((b.offset, b.length), (3, 1));
    let (t2, e2) = parse("<emoji document_id=5224450179368767019>🌎</emoji> <pre>x</pre> <s>y</s>");
    assert_eq!(t2, "🌎 x y");
    assert!(matches!(
        e2[0],
        MessageEntity::CustomEmoji(MessageEntityCustomEmoji {
            document_id: 5224450179368767019,
            ..
        })
    ));
    assert!(matches!(e2[1], MessageEntity::Pre(_)));
    assert!(matches!(e2[2], MessageEntity::Strike(_)));
}

#[test]
fn pre_code_language_and_mismatched_tags() {
    let (text, entities) = parse(
        "Use <pre><code class=\"language-heroku\">.setprefix !</code></pre> or <pre><code class='language-rust'>fn a()</code></pre>",
    );
    assert_eq!(text, "Use .setprefix ! or fn a()");
    assert_eq!(entities.len(), 2);
    let MessageEntity::Pre(first) = &entities[0] else {
        panic!("expected Pre entity");
    };
    assert_eq!(first.offset, 4);
    assert_eq!(first.length, 12);
    assert_eq!(first.language, "heroku");
    let MessageEntity::Pre(second) = &entities[1] else {
        panic!("expected Pre entity");
    };
    assert_eq!(second.offset, 20);
    assert_eq!(second.length, 6);
    assert_eq!(second.language, "rust");

    let (plain_pre, pre_entities) = parse("<pre><code>plain</code></pre> <code>inline</code>");
    assert_eq!(plain_pre, "plain inline");
    assert_eq!(pre_entities.len(), 2);
    assert!(matches!(
        &pre_entities[0],
        MessageEntity::Pre(MessageEntityPre {
            offset: 0,
            length: 5,
            language,
        }) if language.is_empty()
    ));
    assert!(matches!(
        &pre_entities[1],
        MessageEntity::Code(MessageEntityCode {
            offset: 6,
            length: 6,
        })
    ));

    let (broken_text, broken_entities) = parse("<b>head </span><i>nested</i> tail</b>");
    assert_eq!(broken_text, "head nested tail");
    assert_eq!(broken_entities.len(), 2);
    assert!(matches!(
        &broken_entities[0],
        MessageEntity::Bold(MessageEntityBold {
            offset: 0,
            length: 16,
        })
    ));
    assert!(matches!(
        &broken_entities[1],
        MessageEntity::Italic(MessageEntityItalic {
            offset: 5,
            length: 6,
        })
    ));

    let (unclosed_text, unclosed_entities) = parse("<b>unclosed <i>still italic</i>");
    assert_eq!(unclosed_text, "unclosed still italic");
    assert_eq!(unclosed_entities.len(), 1);
    assert!(matches!(
        &unclosed_entities[0],
        MessageEntity::Italic(MessageEntityItalic {
            offset: 9,
            length: 12,
        })
    ));
}
