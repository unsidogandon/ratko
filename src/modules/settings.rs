use super::*;
use crate::rich::escape;
use grammers_session::types::{PeerId, PeerKind};

fn canonical_peer_id(peer_id: PeerId, me_id: i64) -> String {
    peer_id.bot_api_dialog_id().unwrap_or(me_id).to_string()
}

fn scope_key(chat: &str, module: Option<&str>) -> String {
    match module {
        Some(m) => format!("{chat}.{m}"),
        None => chat.to_owned(),
    }
}

fn is_scoped_blocked(settings: &Settings, chat: &str, module: Option<&str>) -> bool {
    match module {
        Some(m) => settings.module_blocked(chat, m),
        None => settings.blocked(chat),
    }
}

fn chat_id_candidates(id: i64) -> Vec<String> {
    let mut out = Vec::new();
    let mut push = |s: String| {
        if !out.contains(&s) {
            out.push(s);
        }
    };
    if let Some(peer) = PeerId::from_bot_api_dialog_id(id) {
        match peer.kind() {
            PeerKind::Channel | PeerKind::Chat => {
                push(peer.to_string());
                if let Some(bare) = peer.bare_id() {
                    push(bare.to_string());
                }
            }
            PeerKind::User => {
                if let Some(ch) = PeerId::channel(id) {
                    push(ch.to_string());
                }
                if let Some(chat) = PeerId::chat(id) {
                    push(chat.to_string());
                }
                push(id.to_string());
            }
        }
    } else {
        push(id.to_string());
    }
    out
}

fn normalize_explicit_id(
    id: i64,
    current_peer: PeerId,
    me_id: i64,
    settings: &Settings,
    module: Option<&str>,
    prefer_existing: bool,
) -> Option<String> {
    if current_peer.bot_api_dialog_id() == Some(id) || current_peer.bare_id() == Some(id) {
        return Some(canonical_peer_id(current_peer, me_id));
    }
    if prefer_existing {
        for candidate in chat_id_candidates(id) {
            if is_scoped_blocked(settings, &candidate, module) {
                return Some(candidate);
            }
        }
    }
    if id < 0 {
        return Some(id.to_string());
    }
    None
}

async fn resolve_dialog_id(client: &Client, id: i64) -> Option<String> {
    let mut dialogs = client.iter_dialogs();
    let mut user_match = None;
    let mut seen = 0usize;
    while let Ok(Some(d)) = dialogs.next().await {
        let peer_id = d.peer_ref().id;
        if peer_id.bare_id() == Some(id) || peer_id.bot_api_dialog_id() == Some(id) {
            if peer_id.kind() != PeerKind::User {
                return Some(peer_id.to_string());
            }
            user_match = Some(peer_id.to_string());
        }
        seen += 1;
        if seen >= 500 {
            break;
        }
    }
    user_match
}

fn remove_plugin_db_in(dirs: &[&std::path::Path], name: &str) -> std::io::Result<()> {
    let plugin_id = crate::plugins::sanitize_id(name);
    if plugin_id.is_empty()
        || !plugin_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return Ok(());
    }
    for dir in dirs {
        let path = dir.join(format!("{plugin_id}.json"));
        if let Err(e) = std::fs::remove_file(&path)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            return Err(e);
        }
    }
    Ok(())
}
async fn set_prefix(ctx: Context<'_>) -> Reply {
    let s = ctx.settings;
    let mut args = ctx.args.split_whitespace().collect::<Vec<_>>();
    let target = if let Some(i) = args.iter().position(|v| *v == "--user") {
        if i + 1 >= args.len() {
            return Ok(s.label("settings.what_prefix", "Укажи префикс").into());
        }
        args.remove(i);
        Some(args.remove(i))
    } else if args.len() > 1
        && args.last().is_some_and(|a| {
            (a.starts_with('@') && a.len() > 1)
                || (a.len() >= 5 && a.bytes().all(|b| b.is_ascii_digit()))
        })
    {
        args.pop()
    } else {
        None
    };
    if args.is_empty() {
        return Ok(s.label("settings.what_prefix", "Укажи префикс").into());
    }
    let multi = config::value(s, "Settings.allow_nonstandart_prefixes") == "true";
    let mut prefixes = Vec::<String>::new();
    for p in args {
        if p == "s" || p.contains(char::is_control) || (!multi && p.chars().count() != 1) {
            return Ok(s
                .label("settings.prefix_incorrect", "Неверный префикс")
                .into());
        }
        if !prefixes.iter().any(|v| v == p) {
            prefixes.push(p.into())
        }
    }
    let mut name = String::new();
    let mut user = None;
    if let Some(target) = target {
        let invalid = || {
            s.label("settings.invalid_id_or_username", "Неверный ID")
                .to_owned()
        };
        let id = if let Ok(id) = target.parse::<i64>() {
            if id <= 0 {
                return Ok(invalid());
            }
            name = id.to_string();
            id
        } else {
            let Ok(Some(peer)) = ctx
                .client
                .resolve_username(target.trim_start_matches('@'))
                .await
            else {
                return Ok(invalid());
            };
            let grammers_client::peer::Peer::User(u) = peer else {
                return Ok(s
                    .label("settings.not_a_user", "{} не пользователь")
                    .replace("{}", &escape(target)));
            };
            name = u.first_name().unwrap_or(target).into();
            u.id().bare_id().ok_or("Нет ID")?
        };
        if id != ctx.me_id {
            if !s.access.has_personal_access(id) {
                return Ok(s
                    .label("settings.id_not_found_scgroup", "Нет прав доступа")
                    .into());
            }
            user = Some(id);
        }
    }
    let old = s.prefixes(user).collect::<Vec<_>>().join(" ");
    let mut next = s.clone();
    let new_prefixes = prefixes.join(" ");
    let key = if let Some(id) = user {
        next.personal_prefixes.insert(id, prefixes);
        "settings.entity_prefix_set"
    } else {
        next.prefix = prefixes.remove(0);
        next.prefix_aliases = prefixes;
        "settings.prefix_set"
    };
    let text = s
        .label(key, "{} {newprefix}")
        .replace("{}", "<tg-emoji emoji-id=5197474765387864959>👍</tg-emoji>");
    let answer = info::format_template(
        &text,
        &[
            ("entity_name", escape(&name)),
            ("entity_id", user.unwrap_or_default().to_string()),
            (
                "newprefix",
                escape(if user.is_some() {
                    &s.prefix
                } else {
                    &new_prefixes
                }),
            ),
            ("oldprefix", escape(&old)),
        ],
    );
    s.replace(next)?;
    Ok(answer)
}
pub async fn run(ctx: Context<'_>) -> Reply {
    if matches!(ctx.cmd, "blacklist" | "unblacklist") {
        let mut words = ctx.args.split_whitespace().peekable();
        let explicit_id = words
            .peek()
            .and_then(|v| v.parse::<i64>().ok())
            .filter(|&id| id != 0);
        if explicit_id.is_some() {
            words.next();
        }
        let module = if let Some(raw) = words.next() {
            if words.next().is_some() {
                return Ok(ctx
                    .settings
                    .label("settings.too_many_args", "Слишком много аргументов")
                    .into());
            }
            let query = raw.to_lowercase();
            let module = MODULES
                .iter()
                .find(|(id, _)| help::title(id).eq_ignore_ascii_case(raw))
                .map(|m| m.0)
                .or_else(|| help::lookup(&query))
                .or_else(|| ctx.runtime.plugins.find(&query).map(|(id, _)| id.as_str()));
            let Some(module) = module else {
                return Ok(ctx
                    .settings
                    .label("settings.no_command", "🚫 {}")
                    .replace("{}", &escape(raw)));
            };
            Some(module.to_owned())
        } else {
            None
        };
        let chat = if let Some(id) = explicit_id {
            if let Some(normalized) = normalize_explicit_id(
                id,
                ctx.msg.peer_id(),
                ctx.me_id,
                ctx.settings,
                module.as_deref(),
                ctx.cmd == "unblacklist",
            ) {
                normalized
            } else if let Some(resolved) = resolve_dialog_id(ctx.client, id).await {
                resolved
            } else {
                id.to_string()
            }
        } else {
            canonical_peer_id(ctx.msg.peer_id(), ctx.me_id)
        };
        if ctx.cmd == "unblacklist"
            && !is_scoped_blocked(ctx.settings, &chat, module.as_deref())
            && let Ok(id) = chat.parse::<i64>()
        {
            for alias in chat_id_candidates(id) {
                if alias != chat && is_scoped_blocked(ctx.settings, &alias, module.as_deref()) {
                    let _ = ctx.settings.run(
                        "unblacklist",
                        ctx.args,
                        scope_key(&alias, module.as_deref()),
                    );
                }
            }
        }
        let scope = scope_key(&chat, module.as_deref());
        return Ok(ctx.settings.run(ctx.cmd, ctx.args, scope)?);
    }
    if ctx.cmd == "setprefix" {
        return set_prefix(ctx).await;
    }
    if ctx.cmd == "cleardb" {
        if ctx.args != "confirm" {
            if ctx.runtime.bot.is_some() {
                return config::open(&ctx, "cleardb").await;
            }
            return Ok(format!(
                "⚠️ <b>Вы уверены, что хотите сбросить базу данных?</b>\n<code>{}cleardb confirm</code>",
                crate::rich::escape(&ctx.settings.prefix.to_string())
            ));
        }
        ctx.settings.reset()?;
        return Ok(ctx
            .settings
            .label("settings.db_cleared", "👍 База очищена")
            .into());
    }
    if ctx.cmd == "aliases" {
        let emoji = config::value(ctx.settings, "Settings.alias_emoji");
        let list = ctx
            .settings
            .aliases
            .iter()
            .map(|(a, c)| {
                format!(
                    "{emoji} <code>{}</code> &lt;- {}",
                    crate::rich::escape(a),
                    crate::rich::escape(c)
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        return Ok(format!(
            "{}<blockquote expandable>{list}</blockquote>",
            ctx.settings.label("settings.aliases", "🔗 Алиасы:\n")
        ));
    }
    if ctx.cmd == "clearmodule" {
        let arg = ctx.args.to_lowercase();
        let Some(name) =
            help::lookup(&arg).or_else(|| ctx.runtime.plugins.find(&arg).map(|(k, _)| k.as_str()))
        else {
            return Ok("Использование: clearmodule &lt;модуль&gt;".into());
        };
        let is_plugin = ctx.runtime.plugins.items.contains_key(name);
        let title = ctx
            .runtime
            .plugins
            .items
            .get(name)
            .map(|m| m.info.name.as_str())
            .unwrap_or_else(|| help::title(name));
        let mut next = ctx.settings.clone();
        next.options
            .retain(|key, _| !key.starts_with(&format!("{title}.")));
        match name {
            "security" => next.access = Default::default(),
            "help" => next.hidden.clear(),
            "interface" => next.ui = Default::default(),
            "backup" => {
                next.backup_hours = 0;
                next.last_backup = 0
            }
            "loader" => next.ui.repos.clear(),
            "settings" => next.aliases.clear(),
            _ => {}
        }
        ctx.settings.replace(next)?;
        if is_plugin {
            let db_dir = ctx.runtime.plugins.db_dir();
            remove_plugin_db_in(
                &[db_dir.as_path(), std::path::Path::new(".ratko/modules/db")],
                name,
            )?;
        }
        return Ok(format!(
            "<b>База данных очищена для модуля {}</b>",
            escape(title)
        ));
    }
    Ok(ctx
        .settings
        .run(ctx.cmd, ctx.args, ctx.msg.peer_id().to_string())?)
}

#[test]
fn chat_id_normalization_and_plugin_db_cleanup() {
    let channel = PeerId::channel(1234567890).unwrap();
    let settings: Settings =
        serde_json::from_str(r#"{"prefix":".","aliases":{},"blocked":["-1001234567890"]}"#)
            .unwrap();

    assert_eq!(
        normalize_explicit_id(1234567890, channel, 42, &settings, None, false),
        Some("-1001234567890".into())
    );
    assert_eq!(
        normalize_explicit_id(-1001234567890, channel, 42, &settings, None, false),
        Some("-1001234567890".into())
    );
    assert_eq!(
        normalize_explicit_id(1234567890, PeerId::self_user(), 42, &settings, None, true),
        Some("-1001234567890".into())
    );
    assert_eq!(canonical_peer_id(PeerId::self_user(), 42), "42");

    let dir = tempfile::tempdir().unwrap();
    let db_file = dir.path().join("demo_mod.json");
    std::fs::write(&db_file, "{}").unwrap();
    remove_plugin_db_in(&[dir.path()], "demo:mod").unwrap();
    assert!(!db_file.exists());
    remove_plugin_db_in(&[dir.path()], "../etc/passwd").unwrap();
}
