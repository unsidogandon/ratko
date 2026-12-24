use super::{Page, companion::Result, provision};
use grammers_client::{
    Client,
    peer::Peer,
    tl::enums::{InlineButtonType, KeyboardInlineButton},
};
use grammers_session::types::PeerRef;
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};

#[derive(Clone)]
pub(crate) struct Api {
    pub(crate) username: Arc<str>,
    token: Arc<str>,
    agent: ureq::Agent,
    traces:Arc<std::sync::Mutex<std::collections::VecDeque<(i64,i64,String)>>>,
}
impl Api {
    pub(crate) async fn module_notice(&self, owner:i64,text:&str)->std::result::Result<Value,String>{
        let sent=self.request("sendMessage",json!({"chat_id":owner,"text":text,"link_preview_options":{"is_disabled":true}})).await.map_err(|e|e.to_string())?;
        Ok(json!({"id":sent["message_id"],"message_id":sent["message_id"],"text":text,"chat_id":owner}))
    }
    async fn request(&self, method: &'static str, params: Value) -> Result<Value> {
        let api = self.clone();
        // Never propagate an HTTP error containing the request URL.
        let reply = tokio::task::spawn_blocking(move || {
            let endpoint = format!("https://api.telegram.org/bot{}/{method}", api.token);
            let mut response = api
                .agent
                .post(endpoint)
                .header("Content-Type", "application/json")
                .send(params.to_string().as_str())
                .map_err(|_| format!("Telegram Bot API: {method}: transport error"))?;
            let status = response.status();
            let body = response
                .body_mut()
                .with_config()
                .limit(2_000_000)
                .read_to_vec()
                .map_err(|_| format!("{method}: invalid body, HTTP {status}"))?;
            let value = serde_json::from_slice::<Value>(&body)
                .map_err(|_| format!("{method}: HTTP {status}"))?;
            if value["ok"] != true {
                let detail = value["description"].as_str().unwrap_or_default();
                let reason = [
                    "can't initiate conversation",
                    "can't parse entities",
                    "query is too old",
                    "QUERY_ID_INVALID",
                    "BUTTON_DATA_INVALID",
                    "BUTTON_TYPE_INVALID",
                    "message is not modified",
                    "RICH_MESSAGE",
                    "PHOTO",
                    "can't parse",
                    "Too Many Requests",
                    "Conflict",
                    "invalid file",
                    "message text is empty",
                ]
                .into_iter()
                .find(|s| detail.contains(s))
                .unwrap_or("request rejected");
                return Err(format!("Telegram {method}: HTTP {status}, {reason}"));
            }
            Ok(value["result"].clone())
        })
        .await??;
        Ok(reply)
    }
    pub async fn connect(user: &Client) -> Result<(Self, PeerRef)> {
        let mut reg = provision::ensure(user).await?;
        let api = Self {
            username:Arc::from(reg.username.as_str()),
            traces:Default::default(),
            token: Arc::from(reg.token.as_str()),
            agent: ureq::Agent::config_builder()
                .https_only(true)
                .http_status_as_error(false)
                .max_redirects(0)
                .timeout_global(Some(Duration::from_secs(20)))
                .build()
                .into(),
        };
        let mut me = api.request("getMe", json!({})).await?;
        if !me["username"]
            .as_str()
            .is_some_and(|n| n.eq_ignore_ascii_case(&reg.username))
        {
            return Err("Бот не совпадает с регистрацией Ratko".into());
        }
        if !reg.configured {
            provision::configure(user, &reg.username).await?;
            me = api.request("getMe", json!({})).await?;
        }
        if me["supports_inline_queries"] != true {
            return Err("Inline-режим не включён. Проверь ответ @BotFather".into());
        }
        let Some(Peer::User(bot)) = user.resolve_username(&reg.username).await? else {
            return Err("Бот не найден".into());
        };
        if !bot.is_bot() || bot.id().bare_id() != me["id"].as_i64() {
            return Err("Неверный ID бота".into());
        }
        let peer = bot
            .to_ref()
            .await
            .map_err(|e| e.to_string())?
            .ok_or("Бот недоступен")?;
        if !reg.configured {
            reg.configured = true;
            reg.save()?
        }
        println!("Inline-бот @{} подключён", reg.username);
        Ok((api, peer))
    }
    pub fn listen(&self) -> (tokio::task::AbortHandle, tokio::sync::mpsc::Receiver<Value>) {
        let api = self.clone();
        let (send, rx) = tokio::sync::mpsc::channel(32);
        let task = tokio::spawn(async move {
            let mut offset = 0i64;
            loop {
                let result=api.request("getUpdates",json!({"offset":offset,"timeout":10,"limit":16,"allowed_updates":["inline_query","callback_query","message"]})).await.ok();
                let Some(items) = result.as_ref().and_then(Value::as_array) else {
                    tokio::time::sleep(Duration::from_secs(4)).await;
                    continue;
                };
                for item in items {
                    let Some(id) = item["update_id"].as_i64() else {
                        continue;
                    };
                    if send.send(item.clone()).await.is_err() {
                        return;
                    }
                    offset = id + 1;
                }
            }
        });
        (task.abort_handle(), rx)
    }
    pub(super) async fn send_dm(&self, chat: i64, page: &Page) -> Result<()> {
        let (text, entities) = formatted(&page.text);
        let keyboard = markup(page)?;
        self.request(
            "sendMessage",
            json!({"chat_id": chat, "text": text, "entities": entities, "reply_markup": keyboard}),
        )
        .await?;
        Ok(())
    }
    pub(super) async fn prompt(&self, owner: i64, page: &Page) -> Result<i64> {
        let (text, entities) = formatted(&page.text);
        let keyboard = markup(&page)?;
        let reply=match self.request("sendPhoto",json!({"chat_id":owner,"photo":"https://raw.githubusercontent.com/unsidogandon/ratko/main/banner.jpg","caption":text,"caption_entities":entities,"reply_markup":keyboard})).await{
            Err(e) if e.to_string().contains("400")=>self.request("sendMessage",json!({"chat_id":owner,"text":text,"entities":entities,"reply_markup":keyboard})).await?,
            other=>other?,
        };
        reply["message_id"]
            .as_i64()
            .ok_or_else(|| "Нет ID сообщения".into())
    }
    pub(crate) async fn log(&self,chat:i64,thread:i32,text:&str,detail:Option<&str>)->std::result::Result<(),String>{
        let esc=crate::rich::escape;
        let mut params=json!({"chat_id":chat,"message_thread_id":thread,"parse_mode":"HTML","disable_notification":true,"text":format!("<code>{}</code>",esc(text))});
        if let Some(error)=detail{
            let summary=error.lines().next().unwrap_or("").chars().take(300).collect::<String>();
            params["text"]=json!(format!("🎯 <b>Source:</b> <code>{}</code>\n❓ <b>Error:</b> <pre>{}</pre>",esc(text),esc(&summary)));
            params["reply_markup"]=json!({"inline_keyboard":[[{"text":"☃️ Full traceback","callback_data":"ratko:trace"}]]});
        }
        let msg=self.request("sendMessage",params).await.map_err(|e|e.to_string())?;
        if msg["message_thread_id"]!=thread{return Err("Telegram не подтвердил топик".into())}
        if let Some(error)=detail{
            let mid=msg["message_id"].as_i64().ok_or("Нет ID сообщения")?;
            let mut traces=self.traces.lock().unwrap();
            if traces.len()>=64{traces.pop_front();}
            traces.push_back((chat,mid,format!("🚫 <b>{}</b>\n\n<b>☃️ Full traceback:</b>\n<pre>{}</pre>",esc(text),esc(&error.chars().take(1800).collect::<String>()))));
        }
        Ok(())
    }
    pub(super) async fn show_trace(&self,id:&str,chat:i64,mid:i64)->Result<()>{
        let text=self.traces.lock().unwrap().iter().find(|(c,m,_)|(*c,*m)==(chat,mid)).map(|v|v.2.clone());
        let Some(text)=text else{return self.ack(id,"Запись устарела").await};
        self.ack(id,"").await?;
        self.request("editMessageText",json!({"chat_id":chat,"message_id":mid,"text":text,"parse_mode":"HTML","reply_markup":{"inline_keyboard":[]}})).await?;
        Ok(())
    }
    pub async fn finish_prompt(
        &self,
        id: &str,
        owner: i64,
        message: i64,
        text: &str,
    ) -> Result<()> {
        let ack = self
            .request(
                "answerCallbackQuery",
                json!({"callback_query_id":id,"text":text,"show_alert":true}),
            )
            .await;
        self.request(
            "deleteMessage",
            json!({"chat_id":owner,"message_id":message}),
        )
        .await?;
        ack?;
        Ok(())
    }
    pub async fn rich(&self, id: &str, html: &str) -> Result<()> {
        let result = json!({"type":"article","id":"ratko-rich","title":"Ratko","input_message_content":{"rich_message":{"html":html}}});
        self.request(
            "answerInlineQuery",
            json!({"inline_query_id":id,"is_personal":true,"cache_time":0,"results":[result]}),
        )
        .await?;
        Ok(())
    }
    pub(super) async fn inline(&self, id: &str, title: &str, page: Page) -> Result<()> {
        let (text, entities) = formatted(&page.text);
        let mut result = json!({"type":"article","id":"ratko","title":title,"input_message_content":{"message_text":text,"entities":entities}});
        if !page.rows.is_empty() {
            result["reply_markup"] = markup(&page)?
        }
        self.request(
            "answerInlineQuery",
            json!({"inline_query_id":id,"is_personal":true,"cache_time":0,"results":[result]}),
        )
        .await?;
        Ok(())
    }
    pub async fn ack(&self, id: &str, text: &str) -> Result<()> {
        self.answer_click(id, text, false).await
    }
    pub async fn answer_click(&self, id: &str, text: &str, alert: bool) -> Result<()> {
        self.request(
            "answerCallbackQuery",
            json!({"callback_query_id":id,"text":text,"show_alert":alert}),
        )
        .await?;
        Ok(())
    }
    pub(super) async fn edit(&self, message: &str, page: Page) -> Result<()> {
        let (text, entities) = formatted(&page.text);
        self.request("editMessageText",json!({"inline_message_id":message,"text":text,"entities":entities,"reply_markup":markup(&page)?})).await?;
        Ok(())
    }
}
fn formatted(html: &str) -> (String, Vec<Value>) {
    use grammers_client::tl::enums::MessageEntity as E;
    let (text, entities) = crate::rich::parse(html);
    let result = entities
        .into_iter()
        .filter_map(|e| {
            let mut data = json!({"offset":e.offset(),"length":e.length()});
            data["type"] = json!(match e {
                E::Bold(_) => "bold",
                E::Italic(_) => "italic",
                E::Underline(_) => "underline",
                E::Strike(_) => "strikethrough",
                E::Spoiler(_) => "spoiler",
                E::Code(_) => "code",
                E::Pre(pre) => {
                    if !pre.language.is_empty() {
                        data["language"] = json!(pre.language);
                    }
                    "pre"
                }
                E::Blockquote(q) =>
                    if q.collapsed {
                        "expandable_blockquote"
                    } else {
                        "blockquote"
                    },
                E::TextUrl(link) => {
                    data["url"] = json!(link.url);
                    "text_link"
                }
                E::CustomEmoji(icon) => {
                    data["url"] = json!(format!("tg://emoji?id={}", icon.document_id));
                    "text_link"
                }
                _ => return None,
            });
            Some(data)
        })
        .collect();
    (text, result)
}
fn markup(page: &Page) -> Result<Value> {
    let mut rows = vec![];
    for row in &page.rows {
        let mut keys = vec![];
        for key in row {
            let KeyboardInlineButton::Button(button) = &key.raw;
            let mut field = json!({"text":button.text});
            match &button.r#type {
                InlineButtonType::Callback(c) => {
                    let data = std::str::from_utf8(&c.data)?;
                    field["callback_data"] = json!(data);
                    match data {
                        "cfg:settings-restart"
                        | "cfg:update"
                        | "cfg:confirm:restart"
                        | "cfg:confirm:restart-safe"
                        | "cfg:confirm:update"
                        | "cfg:confirm:rollback"
                        | "cfg:confirm:cleardb"
                        | "cfg:confirm:clearmodules"
                        | "cfg:confirm:api_fw_protection"
                        | "cfg:confirm:ubstop" => field["style"] = json!("primary"),
                        d if d.starts_with("cfg:save:") => field["style"] = json!("primary"),
                        "cfg:close"
                            if keys.first().is_some_and(|k: &Value| {
                                k["callback_data"]
                                    .as_str()
                                    .is_some_and(|s| s.starts_with("cfg:confirm:"))
                            }) =>
                        {
                            field["style"] = json!("danger")
                        }
                        "cfg:close"
                            if rows.iter().any(|row: &Value| {
                                row[0]["callback_data"] == "cfg:settings-restart"
                            }) =>
                        {
                            field["style"] = json!("danger")
                        }
                        _ => {}
                    }
                }
                InlineButtonType::SwitchInline(s) => {
                    field["switch_inline_query_current_chat"] = json!(s.query)
                }
                InlineButtonType::Url(u) => field["url"] = json!(u.url),
                _ => return Err("Неизвестный тип кнопки".into()),
            }
            keys.push(field);
        }
        rows.push(Value::Array(keys));
    }
    Ok(json!({"inline_keyboard":rows}))
}
#[test]
fn restart_forms_keep_secure_mode_and_localization() {
    let mut settings: crate::commands::Settings =
        serde_json::from_str(r#"{"prefix":".","aliases":{},"blocked":[]}"#).unwrap();
    for path in ["restart", "restart-safe"] {
        let page = super::page(&settings, path);
        assert_eq!(page.text.contains("безопасной"), path == "restart-safe");
        let form = markup(&page).unwrap();
        let row = &form["inline_keyboard"][0];
        assert_eq!(row[0]["callback_data"], format!("cfg:confirm:{path}"));
        assert_eq!(row[0]["style"], "primary");
        assert_eq!(row[1]["style"], "danger");
        assert_eq!(row[1]["callback_data"], "cfg:close");
    }
    settings.ui.languages = vec!["en".into()];
    assert!(super::page(&settings, "restart").text.contains("restart"));
}
#[test]
fn category_buttons() {
    let settings = serde_json::from_str(r#"{"prefix":".","aliases":{},"blocked":[]}"#).unwrap();
    let root = markup(&super::page(&settings, "root")).unwrap();
    assert_eq!(root["inline_keyboard"][0][0]["callback_data"], "cfg:core");
    let option = markup(&super::page(&settings, "Tester.ping_emoji")).unwrap();
    assert_eq!(
        option["inline_keyboard"][0][0]["switch_inline_query_current_chat"],
        "set Tester.ping_emoji "
    );
}
