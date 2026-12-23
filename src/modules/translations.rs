use super::*;
use std::{collections::BTreeMap, sync::LazyLock};
type Dictionary = BTreeMap<String, String>;
pub(super) const OFFICIAL: &[(&str, &str)] = &[
    ("en", "🇬🇧 English"),
    ("ru", "🇷🇺 Русский"),
    ("uk", "🇺🇦 Український"),
    ("pz", "🇺🇦 потужні"),
    ("de", "🇩🇪 Deutsch"),
    ("ja", "🇯🇵 日本語"),
    ("unsido", "🏴‍☠️ Unsido"),
];
pub(super) const MEME: &[(&str, &str)] = &[
    ("leet", "🏴‍☠️ 1337"),
    ("uwu", "🏴‍☠️ UwU"),
    ("tiktok", "🏴‍☠️ TikTokKid"),
    ("neofit", "🏴‍☠️ Neofit"),
];
fn flag(lang: &str) -> String {
    let (emoji, id) = match lang {
        "en" => ("🇬🇧", "6323589145717376403"),
        "ru" => ("🇷🇺", "6323139226418284334"),
        "ua" | "pz" => ("🇺🇦", "5276140694891666474"),
        "de" => ("🇩🇪", "6320817337033295141"),
        "jp" => ("🇯🇵", "5456261908069885892"),
        _ => ("🏴‍☠️", "5386372293263892965"),
    };
    format!("<tg-emoji emoji-id={id}>{emoji}</tg-emoji>")
}
pub(super) static PACKS: LazyLock<BTreeMap<&'static str, Dictionary>> = LazyLock::new(|| {
    let mut packs = BTreeMap::<&str, Dictionary>::new();
    for row in include_str!("labels.tsv").lines() {
        let mut p = row.splitn(3, '\t');
        let (Some(lang), Some(key), Some(raw)) = (p.next(), p.next(), p.next()) else {
            continue;
        };
        let raw = raw.replace(r"<\b>", "</b>");
        let text = serde_json::from_str::<String>(&raw)
            .unwrap_or_else(|_| raw.trim_matches(['\'', '"']).replace("\\n", "\n"));
        packs.entry(lang).or_default().insert(key.into(), text);
    }
    packs
});
impl Settings {
    pub fn label<'a>(&'a self, key: &str, fallback: &'a str) -> &'a str {
        if !self.ui.language_paused
            && let Some(v) = self.ui.labels.get(key)
        {
            return v;
        }
        self.ui
            .languages
            .iter()
            .map(String::as_str)
            .chain(["ru"])
            .find_map(|lang| PACKS.get(lang)?.get(key).map(String::as_str))
            .unwrap_or(fallback)
    }
}
pub(super) fn select(s: &mut Settings, args: &str) -> Reply {
    let mut languages = vec![];
    for raw in args.to_lowercase().split_whitespace() {
        let lang = match raw {
            "ja" => "jp",
            "uk" => "ua",
            other => other,
        };
        if !PACKS.contains_key(lang) {
            return Ok(s
                .label("translations.incorrect_language", "🚫 Указан неверный язык")
                .into());
        }
        if !languages.iter().any(|l| l == lang) {
            languages.push(lang.to_string())
        }
    }
    if languages.is_empty() {
        return Err("Укажи язык".into());
    }
    let mut next = s.clone();
    next.ui.languages = languages;
    next.ui.language_paused = true;
    s.replace(next)?;
    Ok(s.label("translations.lang_saved", "{} Язык сохранён!")
        .replace(
            "{}",
            &s.ui.languages.iter().map(|id| flag(id)).collect::<String>(),
        ))
}

fn parse_pack(bytes: &[u8]) -> Option<Dictionary> {
    if bytes.len() > 1024 * 1024 {
        return None;
    }
    let data: serde_json::Value = serde_json::from_slice(bytes)
        .or_else(|_| serde_yaml_ng::from_slice(bytes))
        .ok()?;
    let mut labels = Dictionary::new();
    for (key, v) in data.as_object()? {
        if let Some(value) = v.as_str() {
            labels.insert(key.clone(), value.into());
        }
        if let Some(fields) = v.as_object() {
            for (name, value) in fields {
                if let Some(text) = value.as_str() {
                    let id = name
                        .strip_prefix("_cmd_doc_")
                        .map(|cmd| format!("doc.{cmd}"))
                        .unwrap_or_else(|| format!("{key}.{name}"));
                    labels.insert(id, text.into());
                }
            }
        }
    }
    labels.retain(|k, v| PACKS["ru"].contains_key(k) && v.len() < 4096);
    (!labels.is_empty()).then_some(labels)
}
pub async fn run(ctx: Context<'_>) -> Reply {
    if ctx.cmd == "dllangpack" || ctx.args.starts_with("https://") {
        if !ctx.args.starts_with("https://") || ctx.args.contains(char::is_whitespace) {
            return Ok(ctx
                .settings
                .label("translations.check_url", "🚫 Укажи HTTPS-ссылку")
                .into());
        }
        let Some(labels) = loader::download(ctx.args.into())
            .await
            .ok()
            .and_then(|bytes| parse_pack(&bytes))
        else {
            return Ok(ctx
                .settings
                .label("translations.check_pack", "🚫 Неверный пакет")
                .into());
        };
        let file = ctx
            .args
            .split(['?', '#'])
            .next()
            .unwrap_or_default()
            .rsplit('/')
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or("language.yml")
            .chars()
            .take(60)
            .collect();
        let mut id = [0; 8];
        getrandom::fill(&mut id).map_err(|_| "Не удалось создать ID пакета")?;
        let mut next = ctx.settings.clone();
        next.ui.labels = labels;
        next.ui.language_paused = false;
        next.ui.language_file = Some((format!("{:016x}", u64::from_le_bytes(id)), file));
        ctx.settings.replace(next)?;
        return Ok(ctx
            .settings
            .label("translations.pack_saved", "👍 Пакет переводов сохранён!")
            .into());
    }
    if !ctx.args.is_empty() {
        return select(ctx.settings, ctx.args);
    }
    if ctx.runtime.bot.is_some() {
        return config::open(&ctx, "setlang").await;
    }
    let rows = PACKS
        .iter()
        .map(|(id, lang)| {
            format!(
                "<code>{}setlang {id}</code> — {}",
                crate::rich::escape(&ctx.settings.prefix.to_string()),
                lang["quickstart.language"]
            )
        })
        .collect::<Vec<_>>();
    Ok(format!(
        "{}\n{}",
        ctx.settings
            .label("translations.choose_language", "Выберите язык"),
        rows.join("\n")
    ))
}

#[test]
fn external_yaml_and_json() {
    let yaml =
        parse_pack("help:\n  _cmd_doc_ping: 'Check'\n  unknown: ignored\n".as_bytes()).unwrap();
    let json = parse_pack(br#"{"doc.ping":"Check"}"#).unwrap();
    assert_eq!(yaml, json);
    assert!(parse_pack(b"unrelated: true").is_none());
    assert!(parse_pack(b"[").is_none());
}
#[test]
fn embedded_language_packs() {
    assert_eq!(PACKS.len(), 11);
    for labels in PACKS.values() {
        assert!(labels.contains_key("quickstart.language"))
    }
    assert!(PACKS["de"]["help.all_header"].contains("Module"));
    assert_eq!(
        PACKS["ru"]["doc.ping"],
        "Проверяет скорость отклика юзербота"
    );
}
