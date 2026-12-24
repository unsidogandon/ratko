use super::{
    Button, Client, Context, Page, Reply, Settings,
    companion::{Endpoint, Result},
};
use crate::{
    plugin_host::ReplyInfo,
    runtime::{PluginForm, Runtime},
};
use grammers_session::types::PeerRef;
use serde_json::{Value, json};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

const EXPIRED: &str = "Форма устарела. Выполни команду заново.";

// Neither function names nor plugin arguments are accepted from Telegram.
fn layout(data: &Value, revision: u32) -> Result<(Page, Vec<&Value>)> {
    let token = data["uid"].as_str().ok_or(EXPIRED)?;
    let text = data["text"].as_str().ok_or("Нет текста формы")?;
    if text.trim().is_empty() || crate::rich::plain(text).encode_utf16().count() > 4096 {
        return Err("Недопустимая длина текста формы".into());
    }
    let keys = &data["reply_markup"];
    let raw: Vec<&[Value]> = match keys {
        Value::Null => vec![],
        Value::Object(_) => vec![std::slice::from_ref(keys)],
        Value::Array(rows) if rows.iter().all(Value::is_object) => vec![rows],
        Value::Array(rows) => rows
            .iter()
            .map(|row| {
                row.as_array()
                    .map(Vec::as_slice)
                    .ok_or("Неверный ряд кнопок")
            })
            .collect::<std::result::Result<_, _>>()?,
        _ => return Err("Неверная клавиатура".into()),
    };
    let mut actions = Vec::new();
    let mut rows = Vec::new();
    let mut count = 0;
    for row in raw {
        if row.is_empty() {
            continue;
        }
        count += row.len();
        if row.len() > 8 || count > 100 {
            return Err("Клавиатура превышает ограничения Telegram".into());
        }
        let mut buttons = Vec::new();
        for key in row {
            let label = key["text"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or("Нет текста кнопки")?;
            if let Some(url) = key["url"].as_str() {
                if !["https://", "http://", "tg://"]
                    .iter()
                    .any(|p| url.starts_with(p))
                {
                    return Err("Неподдерживаемая ссылка кнопки".into());
                }
                buttons.push(Button::url(label, url));
            } else {
                let valid = key["callback"].as_str().is_some_and(|name| {
                    name=="__ratko_gallery" || ["__pym:", "__fn:", "__pyfn:", "__pycs:"]
                        .iter()
                        .any(|p| name.starts_with(p))
                });
                if !valid && !matches!(key["action"].as_str(), Some("close" | "unload" | "answer"))
                {
                    return Err("Неподдерживаемое действие inline-кнопки".into());
                }
                let id = format!("pf:{token}:{revision}:{}", actions.len());
                if id.len() > 64 {
                    return Err("Слишком длинный ID кнопки".into());
                }
                buttons.push(Button::data(label, id));
                actions.push(key);
            }
        }
        rows.push(buttons);
    }
    Ok((
        Page {
            text: text.to_owned(),
            rows,
        },
        actions,
    ))
}

fn active<'a>(rt: &'a Runtime, s: &Settings, token: &str) -> Option<&'a PluginForm> {
    let f = rt.forms.get(token)?;
    let plugin = rt.plugins.items.get(&f.plugin_id)?;
    (f.expires > Instant::now()
        && Arc::ptr_eq(&f.generation, &plugin.generation)
        && !s.disabled.contains(&f.plugin_id)
        && f.origin
            .as_ref()
            .is_none_or(|o| !s.module_blocked(&o.message.peer_id().to_string(), &f.plugin_id)))
    .then_some(f)
}

pub(super) fn lookup(rt: &Runtime, s: &Settings, token: &str) -> Option<Page> {
    let f = active(rt, s, token)?;
    Some(layout(&f.data, f.revision).ok()?.0)
}

pub(in crate::modules) async fn open_form(
    ctx: &mut Context<'_>,
    plugin_id: String,
    data: Value,
    reply: Option<ReplyInfo>,
    peer: PeerRef,
) -> Reply {
    let (page, _) = layout(&data, 0)?;
    if page.rows.is_empty() {
        return Ok(page.text);
    }
    if ctx.runtime.bot.is_none() {
        return Err("Для кнопок нужен подключённый inline-бот".into());
    }
    let origin = crate::runtime::FormOrigin {
        message: ctx.msg.clone(),
        peer,
        reply,
        links: ctx.links,
    };
    let token = store(ctx.runtime, plugin_id, data, Some(origin))?;
    super::open(ctx, &format!("form:{token}")).await
}

fn store(
    rt: &mut Runtime,
    plugin_id: String,
    data: Value,
    origin: Option<crate::runtime::FormOrigin>,
) -> Result<String> {
    let now = Instant::now();
    rt.forms.retain(|_, f| f.expires > now);
    if rt.forms.len() >= 32 {
        return Err("Слишком много открытых форм".into());
    }
    let token = data["uid"].as_str().ok_or(EXPIRED)?.to_owned();
    let ttl = data["ttl"]
        .as_u64()
        .filter(|&n| n > 0)
        .unwrap_or(900)
        .min(3600);
    let generation = rt.plugins.items[&plugin_id].generation.clone();
    rt.forms.insert(
        token.clone(),
        PluginForm {
            expires: now + Duration::from_secs(ttl),
            plugin_id,
            generation,
            data,
            revision: 0,
            origin,
        },
    );
    Ok(token)
}

pub(super) fn query_form(rt: &mut Runtime, plugin_id: String, data: Value) -> Result<Page> {
    let (page, actions) = layout(&data, 0)?;
    if !actions.is_empty() {
        store(rt, plugin_id, data, None)?;
    }
    Ok(page)
}

pub(super) fn probe() -> Result<Page> {
    Ok(layout(&json!({"uid":"check","text":"Ratko · WASM",
        "reply_markup":[[{"text":"✓","callback":"__pym:check"},{"text":"Закрыть","action":"close"}]]}),0)?.0)
}

fn payload(data: &Value, key: &Value, sender: i64, sender_name: String) -> Value {
    json!({
        "uid":data["uid"], "text":data["text"], "state":data["state"], "buttons":data["reply_markup"],
        "public":data["public"] == true,
        "from_user":{"id":sender,"first_name":sender_name,"name":sender_name},
        "callback":key["callback"],
        "args":key.get("args").cloned().unwrap_or(json!([])),
        "kwargs":key.get("kwargs").cloned().unwrap_or(json!({})),
    })
}

fn merge(data: &mut Value, old: &Value) {
    for field in ["text", "state"] {
        if data.get(field).is_none() {
            data[field] = old[field].clone();
        }
    }
    data["public"] = old["public"].clone();
}

pub(super) async fn click(
    rt: &mut Runtime,
    s: &mut Settings,
    client: &Client,
    q: &Endpoint<'_>,
    path: &str,
    owner: i64,
    sender: i64,
    sender_name: String,
) -> Result<()> {
    let (token, suffix) = path.split_once(':').ok_or(EXPIRED)?;
    let (rev, index) = suffix.split_once(':').ok_or(EXPIRED)?;
    let f = active(rt, s, token).ok_or(EXPIRED)?;
    if sender != owner && f.data["public"] != true {
        return Err("Только для владельца".into());
    }
    if rev.parse::<u32>().ok() != Some(f.revision) {
        return Err(EXPIRED.into());
    }
    let (_, buttons) = layout(&f.data, f.revision)?;
    let key = *buttons.get(index.parse::<usize>()?).ok_or(EXPIRED)?;
    match key["action"].as_str() {
        Some("close" | "unload") => {
            q.form_result(Some(super::page(s, "close")), None).await?;
            rt.forms.remove(token);
            return Ok(());
        }
        Some("answer") => {
            let text = key["message"]
                .as_str()
                .unwrap_or("")
                .chars()
                .take(200)
                .collect();
            return q
                .form_result(
                    None,
                    Some((text, key["show_alert"].as_bool().unwrap_or(false))),
                )
                .await;
        }
        _ => {}
    }
    let cb = payload(&f.data, key, sender, sender_name);
    let lang = s.ui.languages.first().map(String::as_str).unwrap_or("ru");
    let plugin = &rt.plugins.items[&f.plugin_id];
    let inline = if let Some(origin) = f.origin.as_ref() {
        let out = plugin
            .call_live(
                &f.plugin_id,
                rt.plugins.db_dir(),
                client.clone(),
                origin.message.clone(),
                origin.peer,
                origin.reply.clone(),
                "__callback",
                "",
                owner,
                lang,
                origin.links,
                &s.options,
                Some(cb),
            )
            .await?;
        if !out.dirty_options.is_empty() {
            let mut next = s.clone();
            next.options.extend(out.dirty_options);
            s.replace(next)?;
        }
        out.inline
    } else {
        plugin
            .preview("__callback", "", &s.options, Some(cb), owner)?
            .1
    };
    if inline.close {
        q.form_result(Some(super::page(s, "close")), inline.answer)
            .await?;
        rt.forms.remove(token);
    } else if let Some(mut data) = inline.form {
        let revision = f.revision.checked_add(1).ok_or(EXPIRED)?;
        merge(&mut data, &f.data);
        let (page, buttons) = layout(&data, revision)?;
        let finished = buttons.is_empty();
        q.form_result(Some(page), inline.answer).await?;
        if finished {
            rt.forms.remove(token);
            return Ok(());
        }
        let f = rt.forms.get_mut(token).ok_or(EXPIRED)?;
        f.data = data;
        f.revision = revision;
    } else {
        q.form_result(None, inline.answer).await?;
        if let Some(state) = inline.state {
            rt.forms.get_mut(token).ok_or(EXPIRED)?.data["state"] = state;
        }
    }
    Ok(())
}

pub(crate) fn verify_buttons(
    plugin: &crate::plugins::Plugin,
    mut data: Value,
    clicks: &[usize],
) -> Result<String> {
    let (first, _) = layout(&data, 0)?;
    let mut result = format!(
        "rows={} buttons={}",
        first.rows.len(),
        first.rows.iter().map(Vec::len).sum::<usize>()
    );
    for (i, &index) in clicks.iter().enumerate() {
        let (_, actions) = layout(&data, i as u32)?;
        let key = actions.get(index).ok_or("Нет такой кнопки")?;
        if matches!(key["action"].as_str(), Some("close" | "unload")) {
            result.push_str(" closed");
            break;
        }
        let sender = if data["public"] == true { 2 } else { 1 };
        let cb = payload(&data, key, sender, "Test".to_owned());
        let (_, out) = plugin.preview("__callback", "", &Default::default(), Some(cb), 1)?;
        if let Some((text, _)) = out.answer {
            result.push_str(&format!(" answer={text:?}"));
        }
        if out.close {
            result.push_str(" closed");
            break;
        }
        if let Some(mut updated) = out.form {
            merge(&mut updated, &data);
            let (page, _) = layout(&updated, i as u32 + 1)?;
            result.push_str(&format!(
                " edit={:?} rows={}",
                page.text.chars().take(100).collect::<String>(),
                page.rows.len()
            ));
            data = updated;
        } else if let Some(state) = out.state {
            data["state"] = state;
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use grammers_client::tl::enums::{InlineButtonType, KeyboardInlineButton};
    #[test]
    fn no_user_supplied_callback_data_or_arguments_on_wire() {
        let data = json!({"uid":"0123456789abcdef0123456789abcdef","text":"Panel",
            "reply_markup":{"text":"Go","callback":"__pym:go","args":["private"],"data":"cfg:restart"}});
        let (page, keys) = layout(&data, 12).unwrap();
        let KeyboardInlineButton::Button(raw) = &page.rows[0][0].raw;
        let InlineButtonType::Callback(cb) = &raw.r#type else {
            panic!()
        };
        assert_eq!(cb.data, b"pf:0123456789abcdef0123456789abcdef:12:0");
        assert_eq!(
            payload(&data, keys[0], 42, "Alex".to_owned())["args"][0],
            "private"
        );
        assert!(
            layout(
                &json!({"uid":"id","text":"x","reply_markup":{"text":"go","data":"cfg:restart"}}),
                0
            )
            .is_err()
        );
    }
}
