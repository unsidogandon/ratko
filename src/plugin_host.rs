//! Sandboxed Host ABI v2 bridge for Ratko WASM plugins.
use crate::rich;
mod crypto;
mod genai;
mod imaging;
mod media;
mod ocr;
mod sqlite;
mod tl_catalog;
mod tl_decode;
mod tl_extra;
mod tl_read;
pub(crate) fn update_json(update: &tl::enums::Update) -> Result<Value, String> {
    use tl::Serializable;
    tl_decode::decode(&update.to_bytes(), "Update")
}
use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use grammers_client::{
    Client,
    media::Media,
    message::{InputMessage, Message},
    peer::Peer,
    tl,
};
use grammers_session::types::PeerRef;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    net::ToSocketAddrs,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
pub(crate) use tl_catalog::check as check_tl;
pub(crate) use tl_catalog::count as catalog_count;

const MAX_HTTP_BODY: usize = 4 * 1024 * 1024;
const MAX_MEDIA_BYTES: usize = 20 * 1024 * 1024;
const MAX_DB_BYTES: usize = 2 * 1024 * 1024;
pub(crate) static STARTED: std::sync::LazyLock<std::time::Instant> =
    std::sync::LazyLock::new(std::time::Instant::now);

#[derive(Clone)]
pub struct ReplyInfo {
    pub id: i32,
    pub text: String,
    pub sender_id: i64,
    pub has_media: bool,
    pub is_doc: bool,
    pub file_name: String,
    pub file_size: usize,
    pub file_id: i64,
    pub msg: Message,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum HostMode {
    Manifest,
    Offline,
    Live,
}

#[derive(Default)]
pub struct InlineOutput {
    pub form: Option<Value>,
    pub answer: Option<(String, bool)>,
    pub state: Option<Value>,
    pub close: bool,
}

static ACCOUNT: std::sync::RwLock<Option<(i64, Value, Option<i64>)>> = std::sync::RwLock::new(None);
static COMPANION: std::sync::RwLock<Option<(i64, crate::modules::LogApi)>> =
    std::sync::RwLock::new(None);
pub(crate) fn set_companion(owner: i64, api: Option<crate::modules::LogApi>) {
    *COMPANION.write().unwrap() = api.map(|api| (owner, api));
}

pub(crate) fn set_account(id: i64, name: &str, username: &str, premium: bool, bot: Option<i64>) {
    *ACCOUNT.write().unwrap() = Some((
        id,
        json!({"id":id,"name":name,"username":username,"premium":premium,"bot":false}),
        bot,
    ));
}

pub struct HostState {
    pub event_state: Option<Value>,
    pub callback: Option<Value>,
    pub inline: InlineOutput,
    pub(crate) pending_rpc: Option<(String, String)>,
    pub(crate) mode: HostMode,
    pub handle: Option<tokio::runtime::Handle>,
    pub client: Option<Client>,
    pub msg: Option<Message>,
    pub peer: Option<PeerRef>,
    pub reply: Option<ReplyInfo>,
    pub plugin_id: String,
    pub plugin_name: String,
    pub db_dir: PathBuf,
    pub(crate) preview_db: serde_json::Map<String, Value>,
    pub(crate) asset_requested: bool,
    pub cmd: String,
    pub args: String,
    pub me_id: i64,
    pub lang: String,
    pub links: bool,
    pub options: BTreeMap<String, String>,
    pub dirty_options: BTreeMap<String, String>,
    pub loop_updates: BTreeMap<String, bool>,
    pub answered: bool,
    pub last_msg_id: Option<i32>,
    pub last_text: String,
    pub pending_pager: Option<(Vec<String>, String, String, String)>,
    pub(crate) open_config: bool,
    pub temp_dir: Option<tempfile::TempDir>,
    pub files: BTreeMap<String, (PathBuf, String)>,
    pub(crate) images: imaging::ImageStore,
    pub(crate) sqlite: sqlite::SqliteStore,
    pub slept_ms: u64,
    pub limits: wasmi::StoreLimits,
}

impl HostState {
    pub fn empty(limits: wasmi::StoreLimits) -> Self {
        Self {
            callback: None,
            event_state: None,
            inline: InlineOutput::default(),
            pending_rpc: None,
            mode: HostMode::Offline,
            handle: None,
            client: None,
            msg: None,
            peer: None,
            reply: None,
            plugin_id: String::new(),
            plugin_name: String::new(),
            db_dir: PathBuf::new(),
            preview_db: Default::default(),
            asset_requested: false,
            cmd: String::new(),
            args: String::new(),
            me_id: 0,
            lang: "ru".into(),
            links: false,
            options: BTreeMap::new(),
            dirty_options: BTreeMap::new(),
            loop_updates: BTreeMap::new(),
            answered: false,
            last_msg_id: None,
            last_text: String::new(),
            pending_pager: None,
            open_config: false,
            temp_dir: None,
            files: BTreeMap::new(),
            images: imaging::ImageStore::default(),
            sqlite: sqlite::SqliteStore::default(),
            slept_ms: 0,
            limits,
        }
    }

    // ABI v2 retries the same request after a short read. Preserve the result
    // per invocation so retries never repeat a side effect.
    pub(crate) fn rpc_response(&mut self, request: String, capacity: usize) -> Result<String, i32> {
        let response = match self.pending_rpc.take() {
            Some((previous, response)) if previous == request => response,
            _ => self.dispatch(&request),
        };
        let len = response.len();
        if len > 4 * 1024 * 1024 {
            return Err(-1);
        }
        if len > capacity {
            self.pending_rpc = Some((request, response));
            return Err(-(len as i32));
        }
        Ok(response)
    }

    pub fn dispatch(&mut self, req_json: &str) -> String {
        let req: Value = match serde_json::from_str(req_json) {
            Ok(v) => v,
            Err(e) => return json!({"error": format!("Invalid JSON: {e}")}).to_string(),
        };
        let op = req["op"].as_str().unwrap_or("");
        if op == "module_log" && self.mode != HostMode::Manifest {
            if self.mode == HostMode::Live {
                let text = req["text"].as_str().unwrap_or("");
                let line: String = text.chars().filter(|c| !c.is_control()).take(512).collect();
                eprintln!("[{}] {}", self.plugin_id, crate::runtime::redact_log(&line));
            }
            return "{\"ok\":true}".into();
        }
        if self.mode == HostMode::Offline && self.me_id != 0 && op == "cfg_set" {
            return self.op_cfg_set(&req).to_string();
        }
        if self.mode == HostMode::Offline && self.me_id != 0 && op == "sleep" {
            let ms = req["ms"].as_u64().unwrap_or(0);
            if ms > 30_000 || ms + self.slept_ms > 60_000 {
                return json!({"error":"Preview sleep limit exceeded"}).to_string();
            }
            self.slept_ms += ms;
            return "{\"ok\":true}".into();
        }
        if self.mode == HostMode::Offline && self.me_id != 0 && matches!(op, "db_get" | "db_set") {
            // Preview data is scoped to a single execution, never the user's module DB.
            let key = format!(
                "{}:{}",
                req["ns"].as_str().unwrap_or("_"),
                req["key"].as_str().unwrap_or("")
            );
            if op == "db_get" {
                return json!({"found":self.preview_db.contains_key(&key),"value":self.preview_db.get(&key)}).to_string();
            }
            let mut next = self.preview_db.clone();
            next.insert(key, req["value"].clone());
            if serde_json::to_vec(&next).map_or(true, |v| v.len() > MAX_DB_BYTES) {
                return json!({"error":"Preview DB limit exceeded"}).to_string();
            }
            self.preview_db = next;
            return "{\"ok\":true}".into();
        }
        if op == "lookup" && self.mode != HostMode::Manifest {
            let name = req["name"].as_str().unwrap_or("").to_ascii_lowercase();
            let key = name.strip_suffix("mod").unwrap_or(&name);
            return crate::modules::MODULES
                .iter()
                .find(|(id, _)| *id == key)
                .map_or_else(
                    || "null".into(),
                    |(id, commands)| {
                        json!({"name":id,"commands":commands,"fully_loaded":true}).to_string()
                    },
                );
        }
        if op == "event_state" && self.mode != HostMode::Manifest {
            if req_json.len() > 256 * 1024 || !req["state"].is_object() {
                return json!({"error":"Состояние обработчиков превышает 256 КиБ или повреждено"})
                    .to_string();
            }
            self.event_state = Some(req["state"].clone());
            return "{\"ok\":true}".into();
        }
        if op == "get_entity"
            && let Some(cb) = &self.callback
        {
            let user = &cb["from_user"];
            if user["id"].is_i64() && req["entity"] == user["id"] {
                return user.to_string();
            }
        }
        if self.mode != HostMode::Manifest
            && matches!(op, "inline_form" | "inline_answer" | "inline_close")
        {
            return match self.inline_event(op, &req) {
                Ok(v) => v.to_string(),
                Err(e) => json!({"error":e}).to_string(),
            };
        }
        if self.mode == HostMode::Offline && matches!(op, "answer" | "reply" | "edit") {
            self.last_text = req["text"].as_str().unwrap_or_default().to_owned();
            self.answered = true;
            return json!({"ok":true, "msg_id":1}).to_string();
        }
        // Check before entering any handler, including DNS and filesystem setup.
        if self.mode != HostMode::Live
            && !matches!(
                op,
                "ctx"
                    | "lang"
                    | "cfg_get"
                    | "regex"
                    | "random"
                    | "time"
                    | "hash"
                    | "feed_parse"
                    | "graphemes"
                    | "distinct_emoji"
                    | "loop_control"
                    | "crypto"
            )
            && !(self.mode == HostMode::Offline && self.me_id != 0 && op == "get_me")
            && !(self.mode == HostMode::Offline
                && op == "sqlite"
                && (req["action"] != "connect"
                    || req["path"].is_null()
                    || req["path"]
                        .as_str()
                        .is_some_and(|s| s.is_empty() || s == ":memory:")))
            && !(self.mode == HostMode::Offline
                && op == "image"
                && req["token"].is_null()
                && req["save_token"] != true)
        {
            return json!({"error": "Host operation requires live mode"}).to_string();
        }
        let res = match op {
            "ctx" => Ok(self.op_ctx()),
            "lang" => Ok(json!(self.lang)),
            "get_me" => Ok(json!({"id": self.me_id, "user": self.account_info().0})),
            "get_reply_message" => Ok(self.op_get_reply()),
            "bot_username" | "bot_notice" => self.op_companion(&req),
            "asset_channel" | "content_channel" => self.op_asset_channel(&req),
            "db_get" => self.op_db_get(&req),
            "db_set" => self.op_db_set(&req),
            "cfg_get" => Ok(self.op_cfg_get(&req)),
            "cfg_set" => Ok(self.op_cfg_set(&req)),
            "open_config" => {
                if self.callback.is_some()
                    || self.cmd.starts_with("__")
                    || !self.msg.as_ref().is_some_and(Message::outgoing)
                {
                    Err("Настройки доступны из исходящей команды".into())
                } else {
                    self.open_config = true;
                    Ok(json!({"ok":true}))
                }
            }
            "answer" => self.op_answer(&req),
            "answer_file" => self.op_send_file(&req),
            "reply" => self.op_reply(&req),
            "edit" => self.op_edit(&req),
            "send_message" => self.op_send_message(&req),
            "delete" => self.op_delete(&req),
            "delete_messages" => self.op_delete_messages(&req),
            "iter_messages" => self.op_iter_messages(&req),
            "get_messages" => {
                if req
                    .get("reply_to")
                    .and_then(Value::as_i64)
                    .is_some_and(|v| v > 0)
                {
                    self.op_get_replies(&req)
                } else {
                    self.op_iter_messages(&req)
                }
            }
            "get_replies" => self.op_get_replies(&req),
            "resolve" | "get_entity" => self.op_resolve(&req),
            "iter_dialogs" => self.op_iter_dialogs(&req),
            "get_participants" => self.op_get_participants(&req),
            "get_profile_photos" => self.op_get_profile_photos(&req),
            "download_profile_photo" => self.op_download_profile_photo(&req),
            "click" => self.op_click(&req),
            "conv_open" => self.op_conv_open(&req),
            "conv_send" => self.op_conv_send(&req),
            "conv_recv" => self.op_conv_recv(&req),
            "loop_control" => {
                if let Some(name) = req["name"]
                    .as_str()
                    .filter(|s| !s.is_empty() && s.len() <= 64)
                {
                    let active = req["active"].as_bool().unwrap_or(false);
                    self.loop_updates.insert(name.to_owned(), active);
                }
                Ok(json!({"ok": true}))
            }
            "telegram_request" => self.telegram_request(&req),
            "media_run" => serde_json::from_value::<Vec<String>>(req["args"].clone())
                .map_err(|e| e.to_string())
                .and_then(|args| media::run(self, &args)),
            "media_which" => Ok(
                json!({"available":req["tool"].as_str().is_some_and(|t|matches!(t,"ffmpeg"|"ffprobe") && crate::native_deps::command(t).is_some())}),
            ),
            "download_media" => self.op_download_media(&req),
            "read_file" => self.op_read_file(&req),
            "write_file" => self.op_write_file(&req),
            "file_exists" => Ok(json!({
                "exists": req["path"].as_str().is_some_and(|p| self.files.contains_key(p))
            })),
            "remove_file" => Ok(self.op_remove_file(&req)),
            "send_file" => self.op_send_file(&req),
            "http" => self.op_http(&req),
            "feed_parse" => parse_feed(req["xml"].as_str().unwrap_or("")),
            "graphemes" | "distinct_emoji" => {
                use unicode_segmentation::UnicodeSegmentation;
                let text = req["text"].as_str().unwrap_or_default();
                if text.len() > 256 * 1024 {
                    Err("Grapheme input too large".into())
                } else {
                    if op == "distinct_emoji" {
                        static EMOJI: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(
                            || {
                                regex::Regex::new(r"\p{Extended_Pictographic}|\p{Regional_Indicator}{2}|[0-9#*]\u{fe0f}?\u{20e3}").unwrap()
                            },
                        );
                        let mut seen = std::collections::HashSet::new();
                        Ok(json!(
                            text.graphemes(true)
                                .filter(|s| EMOJI.is_match(s) && seen.insert(*s))
                                .collect::<Vec<_>>()
                        ))
                    } else {
                        Ok(json!(text.graphemes(true).collect::<Vec<_>>()))
                    }
                }
            }
            "regex" => self.op_regex(&req),
            "sleep" => self.op_sleep(&req),
            "random" => self.op_random(req["signed"] == true),
            "time" => Ok(json!({
                "now": SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs_f64()
            })),
            "inline_pages" => self.op_inline_pages(&req),
            "mktemp" | "mkstemp" => self.op_mktemp(&req),
            "hash" => self.op_hash(&req),
            "crypto" => crypto::dispatch(&req),
            "genai" => genai::dispatch(&req),
            "image" => {
                imaging::dispatch(&mut self.images, &mut self.files, &mut self.temp_dir, &req)
            }
            "ocr" => ocr::dispatch(&self.files, &mut self.temp_dir, &req),
            "sqlite" => {
                if let Some(handle) = self.handle.as_ref() {
                    sqlite::dispatch(
                        &mut self.sqlite,
                        handle,
                        &self.db_dir,
                        &self.plugin_id,
                        &req,
                    )
                } else {
                    std::thread::scope(|s| {
                        s.spawn(|| {
                            let rt = tokio::runtime::Builder::new_current_thread()
                                .enable_all()
                                .build()
                                .map_err(|e| e.to_string())?;
                            sqlite::dispatch(
                                &mut self.sqlite,
                                rt.handle(),
                                &self.db_dir,
                                &self.plugin_id,
                                &req,
                            )
                        })
                        .join()
                        .unwrap_or_else(|_| Err("SQLite worker panicked".into()))
                    })
                }
            }
            _ => Err(format!("Unsupported host op: {op}")),
        };
        match res {
            Ok(v) => v.to_string(),
            Err(e) => json!({"error": e}).to_string(),
        }
    }

    fn inline_event(&mut self, op: &str, req: &Value) -> Result<Value, String> {
        let callback = self.callback.as_ref();
        if op != "inline_form" && callback.is_none() {
            return Err("Нет активного нажатия кнопки".into());
        }
        if req.to_string().len() > 256 * 1024 {
            return Err("Слишком большое состояние inline-формы".into());
        }
        match op {
            "inline_form" => {
                let uid = if let Some(uid) = callback.and_then(|c| c["uid"].as_str()) {
                    uid.to_owned()
                } else {
                    let mut bytes = [0u8; 16];
                    getrandom::fill(&mut bytes).map_err(|_| "Не удалось создать ID формы")?;
                    format!("{:032x}", u128::from_le_bytes(bytes))
                };
                let mut form = req.clone();
                form["uid"] = json!(uid);
                self.last_text = req["text"].as_str().unwrap_or_default().to_owned();
                self.inline.form = Some(form);
                self.inline.close = false;
                self.answered = true;
                return Ok(json!({"ok":true, "uid":uid}));
            }
            "inline_answer" => {
                let text = req["text"]
                    .as_str()
                    .unwrap_or_default()
                    .chars()
                    .take(200)
                    .collect();
                self.inline.answer = Some((text, req["show_alert"].as_bool().unwrap_or(false)));
                self.inline.state = req.get("state").cloned();
            }
            "inline_close" => self.inline.close = true,
            _ => return Err("Неизвестная операция формы".into()),
        }
        self.answered = true;
        Ok(json!({"ok":true}))
    }

    fn mime(msg: &Message) -> Option<String> {
        match msg.media()? {
            Media::Document(d) => d.mime_type().map(str::to_owned),
            Media::Photo(_) => Some("image/jpeg".into()),
            _ => None,
        }
    }
    fn reply_header(m: &Message) -> Option<Value> {
        let tl::enums::MessageReplyHeader::Header(h) = m.reply_header()? else {
            return None;
        };
        Some(
            json!({"reply_to_msg_id":h.reply_to_msg_id,"reply_to_top_id":h.reply_to_top_id,"forum_topic":h.forum_topic}),
        )
    }
    fn account_info(&self) -> (Value, Option<i64>) {
        if self.mode == HostMode::Live
            && let Some((id, user, bot)) = ACCOUNT.read().unwrap().as_ref()
            && *id == self.me_id
        {
            return (user.clone(), *bot);
        }
        (json!({"id":self.me_id,"premium":false,"bot":false}), None)
    }
    fn entity(p: &Peer) -> Value {
        match p {
            Peer::User(u) => {
                json!({"id":u.id().bare_id(),"first_name":u.first_name(),"last_name":u.last_name(),"name":u.full_name(),"username":u.username(),"bot":u.is_bot()})
            }
            _ => json!({"id":p.id().bare_id(),"title":p.name(),"username":p.username()}),
        }
    }
    fn op_ctx(&self) -> Value {
        let (chat_id, msg_id, sender_id, out, is_private, text, reply_to_id, has_photo, has_media) =
            if let Some(m) = &self.msg {
                let chat = m.peer_id().bot_api_dialog_id().unwrap_or(0);
                let sender = m
                    .sender_id()
                    .and_then(|p| p.bot_api_dialog_id())
                    .unwrap_or(0);
                (
                    chat,
                    m.id(),
                    sender,
                    m.outgoing(),
                    chat > 0,
                    m.text().to_owned(),
                    m.reply_to_message_id().unwrap_or(0),
                    m.photo().is_some(),
                    m.media().is_some(),
                )
            } else {
                (0, 0, 0, true, true, self.args.clone(), 0, false, false)
            };
        let reply = if let Some(r) = &self.reply {
            json!({
                "id": r.id,
                "text": r.text,
                "sender_id": r.sender_id,
                "reply_to":Self::reply_header(&r.msg),
                "has_media": r.has_media,
                "mime_type":Self::mime(&r.msg),
                "has_photo":r.msg.photo().is_some(),
                "animated":matches!(r.msg.media(),Some(Media::Document(d)) if d.is_animated()),
                "is_doc": r.is_doc,
                "file_name": r.file_name,
                "file_size": r.file_size,
                "file_id": r.file_id,
            })
        } else {
            Value::Null
        };
        json!({
            "cmd": self.cmd,
            "callback": self.callback,
            "event_state":self.event_state,
            "forwarded":self.msg.as_ref().is_some_and(|m|m.forward_header().is_some()),
            "sender":self.msg.as_ref().and_then(Message::sender).map(Self::entity),
            "chat":self.msg.as_ref().and_then(Message::peer).map(Self::entity),
            "is_group":self.msg.as_ref().and_then(Message::peer).is_some_and(|p|matches!(p,Peer::Group(_))),
            "grouped_id":self.msg.as_ref().and_then(Message::grouped_id),
            "args": self.args,
            "text": text,
            "entities":self.msg.as_ref().map(message_entities).unwrap_or_default(),
            "mentioned":self.msg.as_ref().is_some_and(Message::mentioned),
            "silent":self.msg.as_ref().is_some_and(Message::silent),
            "chat_id": chat_id,
            "msg_id": msg_id,
            "sender_id": sender_id,
            "me_id": self.me_id,
            "uptime":STARTED.elapsed().as_secs(),
            "me": self.account_info().0,
            "bot_id": self.account_info().1,
            "out": out,
            "is_private": is_private,
            "reply_to_id": reply_to_id,
            "reply_to":self.msg.as_ref().and_then(Self::reply_header),
            "has_photo": has_photo,
            "has_media": has_media,
            "mime_type":self.msg.as_ref().and_then(Self::mime),
            "animated":matches!(self.msg.as_ref().and_then(Message::media),Some(Media::Document(d)) if d.is_animated()),
            "reply": reply,
            "lang": self.lang,
            "options": self.options,
        })
    }

    fn db_path(&self) -> Result<PathBuf, String> {
        if self.plugin_id.is_empty()
            || !self
                .plugin_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            return Err("Некорректный ID модуля".into());
        }
        fs::create_dir_all(&self.db_dir).map_err(|e| e.to_string())?;
        Ok(self.db_dir.join(format!("{}.json", self.plugin_id)))
    }

    fn load_db(&self) -> Result<serde_json::Map<String, Value>, String> {
        let path = self.db_path()?;
        match fs::read(&path) {
            Ok(bytes) => {
                let v: Value = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({}));
                Ok(v.as_object().cloned().unwrap_or_default())
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Default::default()),
            Err(e) => Err(e.to_string()),
        }
    }

    fn op_db_get(&self, req: &Value) -> Result<Value, String> {
        let ns = req["ns"].as_str().unwrap_or("_");
        let key = req["key"].as_str().ok_or("Missing db key")?;
        let full = format!("{ns}:{key}");
        let map = self.load_db()?;
        let found = map.contains_key(&full);
        let val = map
            .get(&full)
            .cloned()
            .unwrap_or_else(|| req["default"].clone());
        Ok(json!({"found": found, "value": val}))
    }

    fn op_db_set(&self, req: &Value) -> Result<Value, String> {
        let ns = req["ns"].as_str().unwrap_or("_");
        let key = req["key"].as_str().ok_or("Missing db key")?;
        let full = format!("{ns}:{key}");
        let mut map = self.load_db()?;
        map.insert(full, req["value"].clone());
        let bytes = serde_json::to_vec(&Value::Object(map)).map_err(|e| e.to_string())?;
        if bytes.len() > MAX_DB_BYTES {
            return Err("Лимит базы данных модуля (2 МиБ)".into());
        }
        let path = self.db_path()?;
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, bytes).map_err(|e| e.to_string())?;
        fs::rename(tmp, path).map_err(|e| e.to_string())?;
        Ok(json!({"ok": true}))
    }

    fn op_get_reply(&self) -> Value {
        if let Some(r) = &self.reply {
            let chat_id = self
                .msg
                .as_ref()
                .and_then(|m| m.peer_id().bot_api_dialog_id())
                .unwrap_or(0);
            json!({
                "message": {
                    "id": r.id,
                    "chat_id": chat_id,
                    "text": r.text,
                    "raw_text": r.text,
                    "sender_id": r.sender_id,
                    "out": r.sender_id == self.me_id,
                    "has_media": r.has_media,
                    "mime_type":Self::mime(&r.msg),
                    "has_photo":r.msg.photo().is_some(),
                    "animated":matches!(r.msg.media(),Some(Media::Document(d)) if d.is_animated()),
                    "is_doc": r.is_doc,
                    "file_name": r.file_name,
                    "file_size": r.file_size,
                    "file_id": r.file_id,
                }
            })
        } else {
            json!({"message": Value::Null})
        }
    }

    fn op_companion(&self, req: &Value) -> Result<Value, String> {
        let api = COMPANION
            .read()
            .map_err(|_| "Inline-бот недоступен")?
            .as_ref()
            .filter(|(owner, _)| *owner == self.me_id)
            .map(|(_, api)| api.clone())
            .ok_or("Inline-бот не подключён")?;
        if req["op"] == "bot_username" {
            return Ok(json!(api.username.as_ref()));
        }
        if self.callback.is_some()
            || !self.msg.as_ref().is_some_and(Message::outgoing)
            || self.cmd.starts_with("__")
            || req["chat_id"].as_i64() != Some(self.me_id)
        {
            return Err("Уведомление доступно только владельцу из исходящей команды".into());
        }
        let text = req["text"]
            .as_str()
            .filter(|s| !s.is_empty() && s.encode_utf16().count() <= 4096)
            .ok_or("Недопустимый текст уведомления")?;
        self.handle
            .as_ref()
            .ok_or("Нет runtime")?
            .block_on(api.module_notice(self.me_id, text))
    }

    fn op_cfg_get(&self, req: &Value) -> Value {
        let key = req["key"].as_str().unwrap_or("");
        match self.options.get(key) {
            Some(v) => json!({"found": true, "value": v}),
            None => json!({"found": false}),
        }
    }

    fn op_cfg_set(&mut self, req: &Value) -> Value {
        let key = req["key"].as_str().unwrap_or("").to_owned();
        let val = match &req["value"] {
            Value::String(s) => s.clone(),
            Value::Bool(b) => b.to_string(),
            Value::Number(n) => n.to_string(),
            Value::Null => String::new(),
            other => other.to_string(),
        };
        if !key.is_empty() && !val.contains(['\0', '\n']) && val.len() <= 512 {
            self.options.insert(key.clone(), val.clone());
            self.dirty_options
                .insert(format!("{}.{key}", self.plugin_name), val);
        }
        json!({"ok": true})
    }

    fn require_tg(&self) -> Result<(tokio::runtime::Handle, Client, PeerRef), String> {
        let handle = self
            .handle
            .clone()
            .ok_or_else(|| "Async runtime недоступен".to_string())?;
        let client = self
            .client
            .clone()
            .ok_or_else(|| "Telegram недоступен".to_string())?;
        let peer = self.peer.ok_or_else(|| "Чат недоступен".to_string())?;
        Ok((handle, client, peer))
    }

    fn op_asset_channel(&mut self, req: &Value) -> Result<Value, String> {
        if self.callback.is_some() {
            return Err("Каналы недоступны из callback".into());
        }
        let (handle, client, _) = self.require_tg()?;
        if req["op"] == "content_channel" {
            let (p, _) = handle
                .block_on(crate::forum::assets(&client))
                .ok_or("Assets недоступен")?;
            return Ok(json!({"id":p.id.bot_api_dialog_id()}));
        }
        let can_create = self.msg.as_ref().is_some_and(Message::outgoing)
            && !self.cmd.starts_with("__")
            && !self.asset_requested;
        self.asset_requested = true;
        handle.block_on(crate::forum::module_channel(&client, req, can_create))
    }

    fn op_answer(&mut self, req: &Value) -> Result<Value, String> {
        let text = req["text"].as_str().unwrap_or("").to_owned();
        self.last_text = text.clone();
        if self.mode == HostMode::Offline {
            self.answered = true;
            return Ok(json!({"ok": true, "msg_id": 1}));
        }
        let (handle, client, peer) = self.require_tg()?;
        let links = self.links;
        let input = rich::render_for(&text, links);
        let msg = self.msg.clone();
        let target_id = self
            .last_msg_id
            .or_else(|| msg.as_ref().filter(|m| m.outgoing()).map(Message::id));
        let res_id = handle.block_on(async move {
            if let Some(id) = target_id {
                if client.edit_message(peer, id, input).await.is_ok() {
                    return Ok::<i32, String>(id);
                }
            }
            let sent = client
                .send_message(
                    peer,
                    rich::render_for(&text, links).reply_to(msg.as_ref().map(Message::id)),
                )
                .await
                .map_err(|e| e.to_string())?;
            Ok(sent.id())
        })?;
        self.answered = true;
        self.last_msg_id = Some(res_id);
        Ok(json!({"ok": true, "msg_id": res_id}))
    }

    fn op_reply(&mut self, req: &Value) -> Result<Value, String> {
        let text = req["text"].as_str().unwrap_or("");
        self.last_text = text.to_owned();
        if self.client.is_none() {
            self.answered = true;
            return Ok(json!({"ok": true, "msg_id": 1}));
        }
        let (handle, client, peer) = self.require_tg()?;
        let reply_id = req["msg_id"]
            .as_i64()
            .map(|v| v as i32)
            .or_else(|| self.msg.as_ref().map(Message::id));
        let input = rich::render_for(text, self.links).reply_to(reply_id);
        let sent_id = handle.block_on(async move {
            let sent = client
                .send_message(peer, input)
                .await
                .map_err(|e| e.to_string())?;
            Ok::<i32, String>(sent.id())
        })?;
        self.answered = true;
        Ok(json!({"ok": true, "msg_id": sent_id}))
    }

    fn op_edit(&mut self, req: &Value) -> Result<Value, String> {
        let text = req["text"].as_str().unwrap_or("");
        self.last_text = text.to_owned();
        if self.client.is_none() {
            self.answered = true;
            return Ok(json!({"ok": true, "msg_id": 1}));
        }
        let (handle, client, peer) = self.require_tg()?;
        let msg_id = req["msg_id"]
            .as_i64()
            .map(|v| v as i32)
            .or(self.last_msg_id)
            .or_else(|| self.msg.as_ref().map(Message::id))
            .ok_or("Нет ID сообщения")?;
        let input = rich::render_for(text, self.links);
        handle.block_on(async move {
            client
                .edit_message(peer, msg_id, input)
                .await
                .map_err(|e| e.to_string())
        })?;
        self.answered = true;
        self.last_msg_id = Some(msg_id);
        Ok(json!({"ok": true, "msg_id": msg_id}))
    }

    fn reply_target(&self, req: &Value, peer: PeerRef) -> Result<(PeerRef, Option<i32>), String> {
        let Some(value) = req.get("reply_to").filter(|v| !v.is_null()) else {
            return Ok((peer, None));
        };
        let id = value
            .as_i64()
            .and_then(|n| i32::try_from(n).ok())
            .filter(|&n| n > 0)
            .ok_or("Некорректный reply_to")?;
        let entity = &req["entity"];
        let target = entity.as_i64().or_else(|| entity.as_str()?.parse().ok());
        if entity.is_null()
            || target.is_some()
                && (target == peer.id.bot_api_dialog_id() || target == peer.id.bare_id())
        {
            return Ok((peer, Some(id)));
        }
        if !self.msg.as_ref().is_some_and(Message::outgoing) || self.callback.is_some() {
            return Err("Отправка в другой форум доступна из исходящей команды".into());
        }
        let (handle, client, _) = self.require_tg()?;
        Ok((
            handle.block_on(crate::forum::resolve(&client, peer, entity, "send"))?,
            Some(id),
        ))
    }
    fn op_send_message(&mut self, req: &Value) -> Result<Value, String> {
        let text = req["text"].as_str().unwrap_or("");
        if ["file", "file_token", "bytes_b64"]
            .iter()
            .any(|&k| !req[k].is_null())
        {
            let mut file = req.clone();
            file["caption"] = json!(text);
            return self.op_send_file(&file);
        }
        let (handle, client, peer) = self.require_tg()?;
        let (peer, reply_to) = self.reply_target(req, peer)?;
        let input = rich::render_for(text, self.links).reply_to(reply_to);
        let sent_id = handle.block_on(async move {
            let sent = client
                .send_message(peer, input)
                .await
                .map_err(|e| e.to_string())?;
            Ok::<i32, String>(sent.id())
        })?;
        Ok(json!({"ok": true, "msg_id": sent_id}))
    }

    fn op_delete(&mut self, req: &Value) -> Result<Value, String> {
        let (handle, client, peer) = self.require_tg()?;
        let msg_id = req["msg_id"]
            .as_i64()
            .map(|v| v as i32)
            .or_else(|| self.msg.as_ref().map(Message::id))
            .ok_or("Нет ID сообщения")?;
        handle.block_on(async move {
            client
                .delete_messages(peer, &[msg_id])
                .await
                .map_err(|e| e.to_string())
        })?;
        if self.last_msg_id == Some(msg_id) {
            self.last_msg_id = None;
        }
        Ok(json!({"ok": true}))
    }

    fn op_delete_messages(&mut self, req: &Value) -> Result<Value, String> {
        let (handle, client, peer) = self.require_tg()?;
        let ids: Vec<i32> = req["ids"]
            .as_array()
            .ok_or("Ожидается список ids")?
            .iter()
            .filter_map(|v| v.as_i64().map(|n| n as i32))
            .take(2000)
            .collect();
        handle.block_on(async move {
            for chunk in ids.chunks(100) {
                client
                    .delete_messages(peer, chunk)
                    .await
                    .map_err(|e| e.to_string())?;
            }
            Ok::<(), String>(())
        })?;
        Ok(json!({"ok": true}))
    }

    fn op_iter_messages(&self, req: &Value) -> Result<Value, String> {
        let (handle, client, peer) = self.require_tg()?;
        let min_id = req["min_id"].as_i64().unwrap_or(0) as i32;
        let from_me = req["from_me"].as_bool().unwrap_or(false)
            || req["from_user"]
                .as_str()
                .is_some_and(|u| u.eq_ignore_ascii_case("me"))
            || req["from_user"].as_i64() == Some(self.me_id);
        let search = req["search"].as_str().unwrap_or("").to_owned();
        let limit = (req["limit"].as_u64().unwrap_or(200) as usize).min(500);
        let me_id = self.me_id;
        let items = handle.block_on(async move {
            let mut out = Vec::new();
            if !search.is_empty() || from_me {
                let mut iter = client.search_messages(peer).limit(limit);
                if !search.is_empty() {
                    iter = iter.query(&search);
                }
                if from_me {
                    iter = iter.sent_by_self();
                }
                while let Some(m) = iter.next().await.map_err(|e| e.to_string())? {
                    if min_id > 0 && m.id() <= min_id {
                        break;
                    }
                    if from_me && !m.outgoing() {
                        continue;
                    }
                    out.push(message_to_json(&m, me_id));
                }
            } else {
                let mut iter = client.iter_messages(peer).limit(limit);
                while let Some(m) = iter.next().await.map_err(|e| e.to_string())? {
                    if min_id > 0 && m.id() <= min_id {
                        break;
                    }
                    out.push(message_to_json(&m, me_id));
                }
            }
            Ok::<Vec<Value>, String>(out)
        })?;
        Ok(json!({"messages": items}))
    }

    fn op_get_replies(&self, req: &Value) -> Result<Value, String> {
        let (handle, client, peer) = self.require_tg()?;
        let msg_id = req["reply_to"].as_i64().ok_or("Missing reply_to")? as i32;
        let limit = (req["limit"].as_i64().unwrap_or(20) as i32).clamp(1, 50);
        let items = handle.block_on(async move {
            let res = client
                .invoke(&tl::functions::messages::GetReplies {
                    peer: peer.into(),
                    msg_id,
                    offset_id: 0,
                    offset_date: 0,
                    add_offset: 0,
                    limit,
                    max_id: 0,
                    min_id: 0,
                    hash: 0,
                })
                .await
                .map_err(|e| e.to_string())?;
            let raw_msgs = match res {
                tl::enums::messages::Messages::Messages(m) => m.messages,
                tl::enums::messages::Messages::Slice(m) => m.messages,
                tl::enums::messages::Messages::ChannelMessages(m) => m.messages,
                tl::enums::messages::Messages::NotModified(_) => vec![],
            };
            let mut out = Vec::new();
            for raw in raw_msgs {
                if let tl::enums::Message::Message(m) = raw {
                    let sender = m
                        .from_id
                        .as_ref()
                        .map(|p| match p {
                            tl::enums::Peer::User(u) => u.user_id,
                            tl::enums::Peer::Chat(c) => -c.chat_id,
                            tl::enums::Peer::Channel(c) => -1_000_000_000_000 - c.channel_id,
                        })
                        .unwrap_or(0);
                    out.push(json!({
                        "id": m.id,
                        "text": m.message,
                        "sender_id": sender,
                        "out": m.out,
                        "replies": 0,
                        "is_action": false,
                    }));
                }
            }
            Ok::<Vec<Value>, String>(out)
        })?;
        Ok(json!({"messages": items}))
    }

    fn telegram_request(&self, req: &Value) -> Result<Value, String> {
        let method = req["method"].as_str().ok_or("Missing Telegram method")?;
        let params = &req["params"];
        let (handle, client, peer) = self.require_tg()?;
        match method {
            method if crate::convert::forum_signature(method).is_some()=>{
                if !self.msg.as_ref().is_some_and(|m|m.outgoing()) || self.callback.is_some(){
                    return Err("Управление форумом доступно из исходящей команды".into())
                }
                handle.block_on(crate::forum::request(&client,peer,method,params))
            }
            "payments.SaveStarGiftRequest" => {
                if !self.msg.as_ref().is_some_and(|m|m.outgoing()) || self.callback.is_some(){
                    return Err("Доступно только из исходящей команды".into());
                }
                let gift=&params["stargift"];
                if gift["_type"]!="InputSavedStarGiftUser"{return Err("Expected InputSavedStarGiftUser".into())}
                let msg_id=gift["msg_id"].as_i64().and_then(|v|i32::try_from(v).ok()).filter(|v|*v>0).ok_or("Invalid msg_id")?;
                let unsave=match params.get("unsave"){None=>false,Some(v)=>v.as_bool().ok_or("Invalid unsave")?};
                handle.block_on(client.invoke(&tl::functions::payments::SaveStarGift{
                    unsave,stargift:tl::enums::InputSavedStarGift::User(tl::types::InputSavedStarGiftUser{msg_id})
                })).map(Value::Bool).map_err(|e|e.to_string())
            }
            "users.GetFullUserRequest" => handle.block_on(async {
                let value=&params["id"];
                let value=value.get("id").unwrap_or(value);
                let id=if matches!(value.as_str(),Some("me"|"self")) || value.as_i64()==Some(self.me_id){
                    tl::enums::InputUser::UserSelf
                }else{
                    let input:tl::enums::InputPeer=if let Some(name)=value.as_str(){
                        client.resolve_username(name.trim_start_matches('@')).await.map_err(|e|e.to_string())?.ok_or("Unknown user")?.to_ref().await.map_err(|e|e.to_string())?.ok_or("Missing peer")?.into()
                    }else if value.as_i64()==peer.id.bare_id(){peer.into()}else{return Err("Нужны username, me или ID текущего собеседника".into())};
                    let tl::enums::InputPeer::User(u)=input else{return Err("Expected user".into())};
                    tl::enums::InputUser::User(tl::types::InputUser{user_id:u.user_id,access_hash:u.access_hash})
                };
                let tl::enums::users::UserFull::Full(result)=client.invoke(&tl::functions::users::GetFullUser{id}).await.map_err(|e|e.to_string())?;
                let tl::enums::UserFull::Full(u)=result.full_user;
                let users=result.users.into_iter().filter_map(|v|match v{
                    tl::enums::User::User(v)=>Some(json!({"_type":"User","id":v.id,"first_name":v.first_name,"last_name":v.last_name,"username":v.username,"premium":v.premium,"bot":v.bot})),
                    _=>None
                }).collect::<Vec<_>>();
                Ok(json!({"_type":"UserFull","users":users,"full_user":{"_type":"UserFull","id":u.id,"about":u.about,"blocked":u.blocked,"common_chats_count":u.common_chats_count,"personal_channel_id":u.personal_channel_id}}))
            }),
            "messages.GetHistoryRequest"|"messages.GetMessagesRequest"|"channels.GetMessagesRequest"|
            "channels.GetFullChannelRequest"|"messages.GetFullChatRequest"|"messages.GetDiscussionMessageRequest"|
            "help.GetConfigRequest"|"help.GetNearestDcRequest"|"users.GetUsersRequest"|"contacts.ResolveUsernameRequest"=>tl_extra::invoke(self,method,params),
            "payments.GetSavedStarGiftsRequest"|"payments.GetUniqueStarGiftRequest"|
            "help.GetPeerProfileColorsRequest"|"messages.GetCustomEmojiDocumentsRequest"=>tl_read::invoke(self,method,params),
            _=>tl_catalog::invoke(self,method,params)
        }
    }

    fn resolve_target_peer(
        &self,
        handle: &tokio::runtime::Handle,
        client: &Client,
        fallback: PeerRef,
        entity: &Value,
    ) -> Result<PeerRef, String> {
        let v = entity
            .get("id")
            .or_else(|| entity.get("user_id"))
            .or_else(|| entity.get("channel_id"))
            .or_else(|| entity.get("chat_id"))
            .unwrap_or(entity);
        if v.is_null() || v.as_str().is_some_and(|s| s.trim().is_empty()) {
            return Ok(fallback);
        }
        if matches!(v.as_str(), Some("me" | "self")) {
            return Ok(grammers_session::types::PeerId::self_user().to_ambient_ref());
        }
        if let Some(id) = v.as_i64().or_else(|| v.as_str()?.trim().parse().ok()) {
            if id == self.me_id && self.me_id != 0 {
                return Ok(grammers_session::types::PeerId::self_user().to_ambient_ref());
            }
            if fallback.id.bot_api_dialog_id() == Some(id) || fallback.id.bare_id() == Some(id) {
                return Ok(fallback);
            }
            if let Some(r) = &self.reply
                && r.sender_id == id
                && let Some(sender) = r.msg.sender()
            {
                let sender = sender.clone();
                if let Ok(Some(pr)) = handle.block_on(sender.to_ref()) {
                    return Ok(pr);
                }
            }
            let client = client.clone();
            return handle.block_on(async move {
                let mut dialogs = client.iter_dialogs();
                let mut seen = 0usize;
                while let Some(d) = dialogs.next().await.map_err(|e| e.to_string())? {
                    let pr = d.peer_ref();
                    if pr.id.bot_api_dialog_id() == Some(id) || pr.id.bare_id() == Some(id) {
                        return Ok(pr);
                    }
                    seen += 1;
                    if seen >= 200 {
                        break;
                    }
                }
                Err("Сущность не найдена в последних диалогах".into())
            });
        }
        let username = v
            .as_str()
            .ok_or("Некорректная сущность")?
            .trim()
            .trim_start_matches('@')
            .to_owned();
        let client = client.clone();
        handle.block_on(async move {
            let peer = client
                .resolve_username(&username)
                .await
                .map_err(|e| e.to_string())?
                .ok_or("Сущность не найдена")?;
            peer.to_ref()
                .await
                .map_err(|e| e.to_string())?
                .ok_or_else(|| "Сущность недоступна".into())
        })
    }

    fn op_iter_dialogs(&self, req: &Value) -> Result<Value, String> {
        if !self.msg.as_ref().is_some_and(Message::outgoing) || self.callback.is_some() {
            return Err("iter_dialogs доступен только из исходящей команды".into());
        }
        let (handle, client, _) = self.require_tg()?;
        let limit = req["limit"].as_u64().unwrap_or(100).clamp(1, 200) as usize;
        let dialogs = handle.block_on(async move {
            let mut it = client.iter_dialogs();
            let mut out = Vec::new();
            while let Some(d) = it.next().await.map_err(|e| e.to_string())? {
                let peer = d.peer();
                let (is_user, is_group, is_channel) = match peer {
                    Peer::User(_) => (true, false, false),
                    Peer::Group(_) | Peer::Community(_) => (false, true, false),
                    Peer::Channel(_) => (false, false, true),
                };
                out.push(json!({
                    "id": d.peer_id().bot_api_dialog_id().unwrap_or(0),
                    "name": peer.name().unwrap_or(""),
                    "username": peer.username().unwrap_or(""),
                    "is_user": is_user,
                    "is_group": is_group,
                    "is_channel": is_channel,
                }));
                if out.len() >= limit {
                    break;
                }
            }
            Ok::<Vec<Value>, String>(out)
        })?;
        Ok(json!({"dialogs": dialogs}))
    }

    fn op_get_participants(&self, req: &Value) -> Result<Value, String> {
        if !self.msg.as_ref().is_some_and(Message::outgoing) || self.callback.is_some() {
            return Err("get_participants доступен только из исходящей команды".into());
        }
        let (handle, client, peer) = self.require_tg()?;
        let target = self.resolve_target_peer(&handle, &client, peer, &req["entity"])?;
        let limit = req["limit"].as_u64().unwrap_or(100).clamp(1, 200) as usize;
        let users = handle.block_on(async move {
            let mut it = client.iter_participants(target);
            let mut out = Vec::new();
            while let Some(p) = it.next().await.map_err(|e| e.to_string())? {
                let u = p.user;
                out.push(json!({
                    "id": u.id().bare_id().unwrap_or(0),
                    "first_name": u.first_name().unwrap_or(""),
                    "last_name": u.last_name().unwrap_or(""),
                    "name": u.full_name(),
                    "username": u.username().unwrap_or(""),
                    "bot": u.is_bot(),
                }));
                if out.len() >= limit {
                    break;
                }
            }
            Ok::<Vec<Value>, String>(out)
        })?;
        Ok(json!({"users": users}))
    }

    fn op_get_profile_photos(&self, req: &Value) -> Result<Value, String> {
        let (handle, client, peer) = self.require_tg()?;
        let target = self.resolve_target_peer(&handle, &client, peer, &req["entity"])?;
        let limit = req["limit"].as_u64().unwrap_or(20).clamp(1, 50) as usize;
        let ent_id = target.id.bot_api_dialog_id().unwrap_or(0);
        let photos = handle.block_on(async move {
            let mut it = client.iter_profile_photos(target);
            let mut out = Vec::new();
            let mut idx = 0usize;
            while let Some(photo) = it.next().await.map_err(|e| e.to_string())? {
                out.push(json!({
                    "id": photo.id(),
                    "entity": ent_id,
                    "index": idx,
                }));
                idx += 1;
                if out.len() >= limit {
                    break;
                }
            }
            Ok::<Vec<Value>, String>(out)
        })?;
        Ok(json!({"photos": photos}))
    }

    fn op_download_profile_photo(&mut self, req: &Value) -> Result<Value, String> {
        let (handle, client, peer) = self.require_tg()?;
        let target = self.resolve_target_peer(&handle, &client, peer, &req["entity"])?;
        let as_bytes = req["as_bytes"].as_bool().unwrap_or(false);
        let dir = self.ensure_temp_dir()?.to_path_buf();
        let idx = self.files.len();
        let path = dir.join(format!("avatar_{idx}.jpg"));
        let path_dl = path.clone();
        let downloaded = handle.block_on(async move {
            let mut it = client.iter_profile_photos(target);
            let Some(photo) = it.next().await.map_err(|e| e.to_string())? else {
                return Ok::<bool, String>(false);
            };
            client
                .download_media(&photo, &path_dl)
                .await
                .map_err(|e| e.to_string())?;
            Ok(true)
        })?;
        if !downloaded {
            return Ok(json!({"missing": true}));
        }
        if as_bytes {
            let bytes = fs::read(&path).map_err(|e| e.to_string())?;
            let _ = fs::remove_file(&path);
            if bytes.len() > MAX_MEDIA_BYTES {
                return Err("Файл больше 20 МиБ".into());
            }
            return Ok(json!({"bytes_b64": B64.encode(&bytes)}));
        }
        let token = format!("@tmp_{idx}");
        let name = format!("avatar_{idx}.jpg");
        self.files.insert(token.clone(), (path, name.clone()));
        Ok(json!({"token": token, "path": token, "name": name}))
    }

    fn op_click(&self, req: &Value) -> Result<Value, String> {
        if !self.msg.as_ref().is_some_and(Message::outgoing) || self.callback.is_some() {
            return Err("message.click доступен только из исходящей команды".into());
        }
        let (handle, client, peer) = self.require_tg()?;
        let msg_id = req["msg_id"]
            .as_i64()
            .and_then(|n| i32::try_from(n).ok())
            .filter(|&n| n > 0)
            .or_else(|| self.reply.as_ref().map(|r| r.id))
            .or_else(|| self.msg.as_ref().map(Message::id))
            .ok_or("Нет msg_id для click")?;
        let data = if let Some(b64) = req["data_b64"].as_str() {
            Some(B64.decode(b64).map_err(|e| e.to_string())?)
        } else if let Some(s) = req["data"].as_str() {
            Some(s.as_bytes().to_vec())
        } else {
            let target_text = req["text"].as_str().map(str::to_owned);
            let want_row = req["row"].as_u64().map(|n| n as usize);
            let want_col = req["col"].as_u64().map(|n| n as usize);
            let client_fetch = client.clone();
            handle
                .block_on(async move {
                    let msgs = client_fetch
                        .get_messages_by_id(peer, &[msg_id])
                        .await
                        .map_err(|e| e.to_string())?;
                    let Some(Some(m)) = msgs.first() else {
                        return Err::<Vec<u8>, String>("Сообщение не найдено".into());
                    };
                    let Some(tl::enums::ReplyMarkup::ReplyInlineMarkup(markup)) = m.reply_markup()
                    else {
                        return Err("У сообщения нет inline-кнопок".into());
                    };
                    let mut found: Option<Vec<u8>> = None;
                    let mut flat_idx = 0usize;
                    for (r_idx, tl::enums::KeyboardInlineButtonRow::Row(row)) in
                        markup.rows.into_iter().enumerate()
                    {
                        for (c_idx, tl::enums::KeyboardInlineButton::Button(btn)) in
                            row.buttons.into_iter().enumerate()
                        {
                            if let tl::enums::InlineButtonType::Callback(cb) = btn.r#type {
                                let matched = if let Some(ref t) = target_text {
                                    btn.text == *t
                                } else if let (Some(r), Some(c)) = (want_row, want_col) {
                                    r_idx == r && c_idx == c
                                } else if let Some(i) = want_row {
                                    flat_idx == i
                                } else {
                                    flat_idx == 0
                                };
                                if matched {
                                    found = Some(cb.data);
                                    break;
                                }
                                flat_idx += 1;
                            }
                        }
                        if found.is_some() {
                            break;
                        }
                    }
                    found.ok_or_else(|| "Подходящая callback-кнопка не найдена".into())
                })?
                .into()
        };
        let answer = handle.block_on(async move {
            let tl::enums::messages::BotCallbackAnswer::Answer(ans) = client
                .invoke(&tl::functions::messages::GetBotCallbackAnswer {
                    game: false,
                    peer: peer.into(),
                    msg_id,
                    data,
                    password: None,
                })
                .await
                .map_err(|e| e.to_string())?;
            Ok::<_, String>(json!({
                "message": ans.message,
                "alert": ans.alert,
                "url": ans.url,
            }))
        })?;
        Ok(answer)
    }

    fn op_conv_open(&self, req: &Value) -> Result<Value, String> {
        if !self.msg.as_ref().is_some_and(Message::outgoing) || self.callback.is_some() {
            return Err("conversation доступен только из исходящей команды".into());
        }
        let (handle, client, peer) = self.require_tg()?;
        let target = self.resolve_target_peer(&handle, &client, peer, &req["entity"])?;
        let entity_id = target.id.bot_api_dialog_id().unwrap_or(0);
        let last_id = handle.block_on(async move {
            let mut it = client.iter_messages(target).limit(1);
            Ok::<i32, String>(
                it.next()
                    .await
                    .map_err(|e| e.to_string())?
                    .map(|m| m.id())
                    .unwrap_or(0),
            )
        })?;
        Ok(json!({"entity": entity_id, "last_id": last_id}))
    }

    fn op_conv_send(&mut self, req: &Value) -> Result<Value, String> {
        if !self.msg.as_ref().is_some_and(Message::outgoing) || self.callback.is_some() {
            return Err("conversation доступен только из исходящей команды".into());
        }
        let (handle, client, peer) = self.require_tg()?;
        let target = self.resolve_target_peer(&handle, &client, peer, &req["entity"])?;
        let text = req["text"].as_str().unwrap_or("").to_owned();
        let links = self.links;
        let token = req["token"]
            .as_str()
            .or_else(|| req["file_token"].as_str())
            .or_else(|| req["file"].as_str());
        let file_bytes = if let Some(tok) = token {
            let (path, name) = self.files.get(tok).ok_or("FileNotFoundError")?;
            let bytes = fs::read(path).map_err(|e| e.to_string())?;
            if bytes.len() > MAX_MEDIA_BYTES {
                return Err("Файл больше 20 МиБ".into());
            }
            Some((bytes, name.clone()))
        } else if let Some(b64) = req["bytes_b64"].as_str() {
            let bytes = B64.decode(b64).map_err(|e| e.to_string())?;
            if bytes.len() > MAX_MEDIA_BYTES {
                return Err("Файл больше 20 МиБ".into());
            }
            let name = req["filename"].as_str().unwrap_or("file.bin").to_owned();
            Some((bytes, name))
        } else {
            None
        };
        let sent_id = handle.block_on(async move {
            let msg = if let Some((bytes, name)) = file_bytes {
                let uploaded = client
                    .upload_stream(&mut bytes.as_slice(), bytes.len(), name)
                    .await
                    .map_err(|e| e.to_string())?;
                if text.is_empty() {
                    InputMessage::new().document(uploaded)
                } else {
                    rich::render_for(&text, links).document(uploaded)
                }
            } else {
                rich::render_for(&text, links)
            };
            let sent = client
                .send_message(target, msg)
                .await
                .map_err(|e| e.to_string())?;
            Ok::<i32, String>(sent.id())
        })?;
        Ok(
            json!({"ok": true, "id": sent_id, "msg_id": sent_id, "chat_id": target.id.bot_api_dialog_id().unwrap_or(0)}),
        )
    }

    fn op_conv_recv(&mut self, req: &Value) -> Result<Value, String> {
        if !self.msg.as_ref().is_some_and(Message::outgoing) || self.callback.is_some() {
            return Err("conversation доступен только из исходящей команды".into());
        }
        let (handle, client, peer) = self.require_tg()?;
        let target = self.resolve_target_peer(&handle, &client, peer, &req["entity"])?;
        let min_id = req["min_id"].as_i64().unwrap_or(0) as i32;
        let timeout_ms =
            ((req["timeout"].as_f64().unwrap_or(12.0).clamp(1.0, 20.0)) * 1000.0) as u64;
        if self.slept_ms + timeout_ms > 60_000 {
            return Err("Превышен лимит ожидания команды (60с)".into());
        }
        let me_id = self.me_id;
        let start = std::time::Instant::now();
        let found = handle.block_on(async move {
            let deadline = Duration::from_millis(timeout_ms);
            loop {
                let mut it = client.iter_messages(target).limit(5);
                let mut newest: Option<Message> = None;
                while let Some(m) = it.next().await.map_err(|e| e.to_string())? {
                    if m.id() <= min_id {
                        break;
                    }
                    if !m.outgoing() {
                        newest = Some(m);
                    }
                }
                if let Some(m) = newest {
                    return Ok::<Value, String>(message_to_json(&m, me_id));
                }
                if start.elapsed() >= deadline {
                    return Err("TimeoutError: ответ не получен вовремя".into());
                }
                tokio::time::sleep(Duration::from_millis(600)).await;
            }
        });
        self.slept_ms += start.elapsed().as_millis() as u64;
        found
    }

    fn op_resolve(&self, req: &Value) -> Result<Value, String> {
        let (handle, client, _) = self.require_tg()?;
        let query = req["query"]
            .as_str()
            .or_else(|| req["entity"].as_str())
            .map(str::to_owned)
            .or_else(|| {
                req["entity"]
                    .as_i64()
                    .or_else(|| req["query"].as_i64())
                    .map(|id| id.to_string())
            })
            .unwrap_or_default();
        let query = query.trim().to_owned();
        if query.is_empty() {
            return Err("Пустой запрос".into());
        }
        if let Ok(id) = query.parse::<i64>() {
            return Ok(
                json!({"id": id, "name": id.to_string(), "username": "", "is_user": id > 0}),
            );
        }
        let username = query.trim_start_matches('@').to_owned();
        handle.block_on(async move {
            let Some(peer) = client
                .resolve_username(&username)
                .await
                .map_err(|e| e.to_string())?
            else {
                return Err("Пользователь не найден".into());
            };
            let id = peer.id().bot_api_dialog_id().unwrap_or(0);
            let (name, is_user) = match &peer {
                Peer::User(u) => (u.full_name(), true),
                _ => (peer.name().unwrap_or(&username).to_owned(), false),
            };
            Ok(json!({"id": id, "name": name, "username": username, "is_user": is_user}))
        })
    }

    fn ensure_temp_dir(&mut self) -> Result<&Path, String> {
        if self.temp_dir.is_none() {
            self.temp_dir = Some(tempfile::tempdir().map_err(|e| e.to_string())?);
        }
        Ok(self.temp_dir.as_ref().unwrap().path())
    }

    fn op_mktemp(&mut self, req: &Value) -> Result<Value, String> {
        let suffix = req["suffix"].as_str().unwrap_or("");
        let clean: String = suffix
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '.')
            .take(16)
            .collect();
        let idx = self.files.len();
        let token = format!("@tmp_{idx}");
        let name = format!("f{idx}{clean}");
        let dir = self.ensure_temp_dir()?.to_path_buf();
        let path = dir.join(&name);
        fs::write(&path, []).map_err(|e| e.to_string())?;
        self.files.insert(token.clone(), (path, name.clone()));
        Ok(json!({"token": token, "path": token, "name": name}))
    }

    fn op_write_file(&mut self, req: &Value) -> Result<Value, String> {
        let token = req["token"].as_str().ok_or("Missing token")?;
        let (path, _) = self.files.get(token).ok_or("FileNotFoundError")?.clone();
        let bytes = if let Some(b64) = req["bytes_b64"].as_str() {
            B64.decode(b64).map_err(|e| e.to_string())?
        } else {
            req["text"].as_str().unwrap_or("").as_bytes().to_vec()
        };
        if bytes.len() > MAX_MEDIA_BYTES {
            return Err("Файл больше 20 МиБ".into());
        }
        fs::write(&path, &bytes).map_err(|e| e.to_string())?;
        Ok(json!({"ok": true, "size": bytes.len()}))
    }

    fn op_remove_file(&mut self, req: &Value) -> Value {
        if let Some(tok) = req["path"].as_str().or_else(|| req["token"].as_str()) {
            if let Some((path, _)) = self.files.remove(tok) {
                let _ = fs::remove_file(path);
            }
        }
        json!({"ok": true})
    }

    fn op_download_media(&mut self, req: &Value) -> Result<Value, String> {
        let target = req["target"].as_str().unwrap_or("reply");
        let as_bytes = req["as_bytes"].as_bool().unwrap_or(false);
        let msg = if matches!(target, "msg" | "message") {
            self.msg.clone().ok_or("Нет сообщения")?
        } else {
            self.reply
                .as_ref()
                .map(|r| r.msg.clone())
                .ok_or("Нет ответа на сообщение")?
        };
        let Some(media) = msg.media() else {
            return Err("Нет медиа".into());
        };
        if media.size().is_some_and(|s| s > MAX_MEDIA_BYTES) {
            return Err("Файл больше 20 МиБ".into());
        }
        let (name, is_doc) = match &media {
            Media::Document(d) => (
                d.name()
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("file_{}", d.id())),
                true,
            ),
            Media::Photo(p) => (format!("photo_{}.jpg", p.id()), false),
            Media::Sticker(s) => (
                s.document
                    .name()
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("sticker_{}", s.document.id())),
                true,
            ),
            _ => (format!("file_{}", msg.id()), false),
        };
        let dir = self.ensure_temp_dir()?.to_path_buf();
        let idx = self.files.len();
        let token = format!("@tmp_{idx}");
        let path = dir.join(format!("dl_{idx}"));
        let dl_path = path.clone();
        let handle = self
            .handle
            .clone()
            .ok_or_else(|| "Async runtime недоступен".to_string())?;
        let ok = handle.block_on(async move {
            msg.download_media(&dl_path)
                .await
                .map_err(|e| e.to_string())
        })?;
        if !ok {
            return Err("Не удалось скачать медиа".into());
        }
        let meta_size = fs::metadata(&path).map(|m| m.len() as usize).unwrap_or(0);
        if meta_size > MAX_MEDIA_BYTES {
            let _ = fs::remove_file(&path);
            return Err("Файл больше 20 МиБ".into());
        }
        self.files
            .insert(token.clone(), (path.clone(), name.clone()));
        let mut resp = json!({
            "token": token,
            "name": name,
            "size": meta_size,
            "is_doc": is_doc,
        });
        if as_bytes && meta_size <= MAX_HTTP_BODY {
            if let Ok(bytes) = fs::read(&path) {
                resp["bytes_b64"] = json!(B64.encode(bytes));
            }
        }
        Ok(resp)
    }

    fn op_read_file(&self, req: &Value) -> Result<Value, String> {
        let token = req["token"].as_str().ok_or("Missing token")?;
        let Some((path, name)) = self.files.get(token) else {
            return Err("FileNotFoundError".into());
        };
        let max_bytes =
            (req["max_bytes"].as_u64().unwrap_or(MAX_HTTP_BODY as u64) as usize).min(MAX_HTTP_BODY);
        let mut bytes = fs::read(path).map_err(|e| e.to_string())?;
        let truncated = bytes.len() > max_bytes;
        if truncated {
            bytes.truncate(max_bytes);
        }
        Ok(json!({
            "name": name,
            "bytes_b64": B64.encode(bytes),
            "truncated": truncated,
        }))
    }

    fn op_send_file(&mut self, req: &Value) -> Result<Value, String> {
        let (handle, client, peer) = self.require_tg()?;
        let (peer, reply_to) = self.reply_target(req, peer)?;
        let caption = req["caption"].as_str().unwrap_or("");
        let token = req["token"]
            .as_str()
            .or_else(|| req["file_token"].as_str())
            .or_else(|| req["file"].as_str());
        let filename = req["filename"]
            .as_str()
            .or_else(|| {
                token
                    .and_then(|t| self.files.get(t))
                    .map(|(_, name)| name.as_str())
            })
            .unwrap_or("file.bin")
            .to_owned();
        let bytes = if let Some(tok) = token {
            let (path, _) = self.files.get(tok).ok_or("FileNotFoundError")?;
            fs::read(path).map_err(|e| e.to_string())?
        } else if let Some(b64) = req["bytes_b64"].as_str() {
            B64.decode(b64).map_err(|e| e.to_string())?
        } else {
            return Err("Нет данных файла".into());
        };
        if bytes.len() > MAX_MEDIA_BYTES {
            return Err("Файл больше 20 МиБ".into());
        }
        let links = self.links;
        let caption_owned = caption.to_owned();
        let sent_id = handle.block_on(async move {
            let uploaded = client
                .upload_stream(&mut bytes.as_slice(), bytes.len(), filename)
                .await
                .map_err(|e| e.to_string())?;
            let msg = if caption_owned.is_empty() {
                InputMessage::new().document(uploaded)
            } else {
                rich::render_for(&caption_owned, links).document(uploaded)
            };
            let sent = client
                .send_message(peer, msg.reply_to(reply_to))
                .await
                .map_err(|e| e.to_string())?;
            Ok::<i32, String>(sent.id())
        })?;
        self.answered = true;
        Ok(json!({"ok": true, "msg_id": sent_id}))
    }

    fn op_http(&mut self, req: &Value) -> Result<Value, String> {
        let method = req["method"].as_str().unwrap_or("GET").to_uppercase();
        let url = req["url"].as_str().ok_or("Missing URL")?;
        validate_public_url(url)?;
        let timeout_s = req["timeout_s"]
            .as_u64()
            .or_else(|| req["timeout"].as_f64().map(|v| v.ceil() as u64))
            .unwrap_or(20)
            .clamp(1, 30);
        let mut cfg = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(timeout_s)));
        if let Some(proxy_url) = req["proxy"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if !proxy_url.starts_with("http://") && !proxy_url.starts_with("https://") {
                return Err("Поддерживаются только HTTP/HTTPS прокси".into());
            }
            let proxy =
                ureq::Proxy::new(proxy_url).map_err(|e| format!("Некорректный прокси: {e}"))?;
            cfg = cfg.proxy(Some(proxy));
        }
        let agent: ureq::Agent = cfg.build().into();

        let mut response = if matches!(method.as_str(), "POST" | "PUT" | "PATCH") {
            let mut builder = match method.as_str() {
                "PUT" => agent.put(url),
                "PATCH" => agent.patch(url),
                _ => agent.post(url),
            };
            if let Some(hdrs) = req["headers"].as_object() {
                for (k, v) in hdrs {
                    if let Some(vs) = v.as_str() {
                        builder = builder.header(k.as_str(), vs);
                    }
                }
            }
            if let Some(parts) = req["multipart"].as_array() {
                let boundary = "----RatkoRustBoundary7MA4YWxkTrZu0gW";
                let mut payload = Vec::<u8>::new();
                for part in parts {
                    let field = part["name"].as_str().unwrap_or("file");
                    payload.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
                    if part["is_file"].as_bool().unwrap_or(false)
                        || part
                            .get("filename")
                            .and_then(Value::as_str)
                            .is_some_and(|s| !s.is_empty())
                        || part.get("token").and_then(Value::as_str).is_some()
                        || part.get("bytes_b64").and_then(Value::as_str).is_some()
                    {
                        let fname = part["filename"].as_str().unwrap_or("file.bin");
                        let ctype = part["content_type"]
                            .as_str()
                            .unwrap_or("application/octet-stream");
                        let file_bytes = if let Some(tok) = part["token"].as_str() {
                            let (p, _) = self.files.get(tok).ok_or("FileNotFoundError")?;
                            fs::read(p).map_err(|e| e.to_string())?
                        } else if let Some(b64) = part["bytes_b64"].as_str() {
                            B64.decode(b64).map_err(|e| e.to_string())?
                        } else {
                            part["value"].as_str().unwrap_or("").as_bytes().to_vec()
                        };
                        payload.extend_from_slice(
                            format!(
                                "Content-Disposition: form-data; name=\"{field}\"; filename=\"{fname}\"\r\nContent-Type: {ctype}\r\n\r\n"
                            )
                            .as_bytes(),
                        );
                        payload.extend_from_slice(&file_bytes);
                        payload.extend_from_slice(b"\r\n");
                    } else {
                        let val = part["value"].as_str().unwrap_or("");
                        payload.extend_from_slice(
                            format!(
                                "Content-Disposition: form-data; name=\"{field}\"\r\n\r\n{val}\r\n"
                            )
                            .as_bytes(),
                        );
                    }
                }
                payload.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
                builder
                    .header(
                        "Content-Type",
                        format!("multipart/form-data; boundary={boundary}"),
                    )
                    .send(&payload)
                    .map_err(|e| e.to_string())?
            } else if let Some(b64) = req["body_b64"].as_str() {
                let bytes = B64.decode(b64).map_err(|e| e.to_string())?;
                builder.send(&bytes).map_err(|e| e.to_string())?
            } else {
                let body = req["body"].as_str().unwrap_or("");
                builder.send(body).map_err(|e| e.to_string())?
            }
        } else {
            let mut builder = match method.as_str() {
                "GET" => agent.get(url),
                "HEAD" => agent.head(url),
                "DELETE" => agent.delete(url),
                _ => return Err("Unsupported HTTP method".into()),
            };
            if let Some(hdrs) = req["headers"].as_object() {
                for (k, v) in hdrs {
                    if let Some(vs) = v.as_str() {
                        builder = builder.header(k.as_str(), vs);
                    }
                }
            }
            if let Some(params) = req["params"].as_object() {
                for (k, v) in params {
                    if let Some(vs) = v.as_str() {
                        builder = builder.query(k.as_str(), vs);
                    }
                }
            }
            builder.call().map_err(|e| e.to_string())?
        };
        let status = response.status().as_u16();
        let mut resp_headers = serde_json::Map::new();
        for (name, value) in response.headers().iter().take(64) {
            let key = name.as_str().to_ascii_lowercase();
            if key == "set-cookie" {
                continue;
            }
            if let Ok(val) = value.to_str() {
                resp_headers.insert(key, Value::String(val.to_owned()));
            }
        }
        let bytes = response
            .body_mut()
            .with_config()
            .limit(MAX_HTTP_BODY as u64)
            .read_to_vec()
            .map_err(|e| e.to_string())?;
        if req["save_token"].as_bool().unwrap_or(false) {
            let dir = self.ensure_temp_dir()?.to_path_buf();
            let idx = self.files.len();
            let token = format!("@tmp_{idx}");
            let path = dir.join(format!("http_{idx}"));
            fs::write(&path, &bytes).map_err(|e| e.to_string())?;
            self.files.insert(token.clone(), (path, "download".into()));
            return Ok(
                json!({"status": status, "token": token, "size": bytes.len(), "text": "", "headers": resp_headers}),
            );
        }
        match std::str::from_utf8(&bytes) {
            Ok(text) => Ok(json!({"status": status, "text": text, "headers": resp_headers})),
            Err(_) => Ok(
                json!({"status": status, "text": "", "bytes_b64": B64.encode(&bytes), "headers": resp_headers}),
            ),
        }
    }

    fn op_regex(&self, req: &Value) -> Result<Value, String> {
        use std::collections::VecDeque;
        use std::sync::{LazyLock, Mutex};
        static REGEX_CACHE: LazyLock<Mutex<VecDeque<((String, i64), regex::Regex)>>> =
            LazyLock::new(|| Mutex::new(VecDeque::with_capacity(256)));

        let mode = req["action"]
            .as_str()
            .or_else(|| req["mode"].as_str())
            .unwrap_or("search");
        let pattern = req["pattern"].as_str().ok_or("Missing pattern")?;
        let text = req["text"].as_str().unwrap_or("");
        let mut flags = req["flags"].as_i64().unwrap_or(0) & (2 | 8 | 16);
        if req["ignore_case"].as_bool().unwrap_or(false) {
            flags |= 2;
        }
        let cached = {
            let mut cache = REGEX_CACHE.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(pos) = cache
                .iter()
                .position(|((p, f), _)| *f == flags && p == pattern)
            {
                let item = cache.remove(pos).unwrap();
                let re = item.1.clone();
                cache.push_back(item);
                Some(re)
            } else {
                None
            }
        };
        let re = match cached {
            Some(re) => re,
            None => {
                let mut builder = regex::RegexBuilder::new(pattern);
                builder.size_limit(1 << 20);
                if (flags & 2) != 0 {
                    builder.case_insensitive(true);
                }
                if (flags & 8) != 0 {
                    builder.multi_line(true);
                }
                if (flags & 16) != 0 {
                    builder.dot_matches_new_line(true);
                }
                let built = match builder.build() {
                    Ok(re) => re,
                    Err(err) if err.to_string().contains("look-around") => {
                        let relaxed = relax_lookaround(pattern);
                        let mut b2 = regex::RegexBuilder::new(&relaxed);
                        b2.size_limit(1 << 20);
                        if (flags & 2) != 0 {
                            b2.case_insensitive(true);
                        }
                        if (flags & 8) != 0 {
                            b2.multi_line(true);
                        }
                        if (flags & 16) != 0 {
                            b2.dot_matches_new_line(true);
                        }
                        b2.build().map_err(|e| e.to_string())?
                    }
                    Err(err) => return Err(err.to_string()),
                };
                let mut cache = REGEX_CACHE.lock().unwrap_or_else(|e| e.into_inner());
                if cache.len() >= 512 {
                    cache.pop_front();
                }
                cache.push_back(((pattern.to_owned(), flags), built.clone()));
                built
            }
        };
        let pack_match = |caps: regex::Captures<'_>| -> Value {
            let groups: Vec<Value> = caps
                .iter()
                .map(|m| {
                    m.map(|x| Value::String(x.as_str().to_owned()))
                        .unwrap_or(Value::Null)
                })
                .collect();
            let (start, end) = caps
                .get(0)
                .map(|m| {
                    let s = text[..m.start()].chars().count();
                    let e = s + m.as_str().chars().count();
                    (s, e)
                })
                .unwrap_or((0, 0));
            let mut gdict = serde_json::Map::new();
            for name in re.capture_names().flatten() {
                let v = caps
                    .name(name)
                    .map(|m| Value::String(m.as_str().to_owned()))
                    .unwrap_or(Value::Null);
                gdict.insert(name.to_owned(), v);
            }
            if gdict.is_empty() {
                json!({"matched": true, "groups": groups, "start": start, "end": end})
            } else {
                json!({"matched": true, "groups": groups, "groupdict": gdict, "start": start, "end": end})
            }
        };
        match mode {
            "sub" => {
                let repl = req["repl"].as_str().unwrap_or("");
                let count = req["count"].as_i64().unwrap_or(0);
                let out = if count > 0 {
                    re.replacen(text, count as usize, repl).into_owned()
                } else {
                    re.replace_all(text, repl).into_owned()
                };
                Ok(json!({"text": out, "result": out}))
            }
            "split" => {
                let maxsplit = req["maxsplit"].as_i64().unwrap_or(0);
                let parts: Vec<&str> = if maxsplit > 0 {
                    re.splitn(text, maxsplit as usize + 1).collect()
                } else {
                    re.split(text).collect()
                };
                Ok(json!({"items": parts}))
            }
            "fullmatch" => {
                if let Some(caps) = re.captures(text) {
                    if caps
                        .get(0)
                        .is_some_and(|m| m.start() == 0 && m.end() == text.len())
                    {
                        return Ok(pack_match(caps));
                    }
                }
                Ok(json!({"matched": false}))
            }
            "finditer" => {
                let mut found = Vec::new();
                for caps in re.captures_iter(text).take(500) {
                    found.push(pack_match(caps));
                }
                Ok(json!({"items": found}))
            }
            "match" => {
                if let Some(caps) = re.captures(text) {
                    if caps.get(0).is_some_and(|m| m.start() == 0) {
                        return Ok(pack_match(caps));
                    }
                }
                Ok(json!({"matched": false}))
            }
            "search" => {
                if let Some(caps) = re.captures(text) {
                    Ok(pack_match(caps))
                } else {
                    Ok(json!({"matched": false}))
                }
            }
            "findall" => {
                let mut found = Vec::new();
                for caps in re.captures_iter(text).take(500) {
                    if caps.len() <= 1 {
                        found.push(json!(caps.get(0).map(|m| m.as_str()).unwrap_or("")));
                    } else if caps.len() == 2 {
                        found.push(json!(caps.get(1).map(|m| m.as_str()).unwrap_or("")));
                    } else {
                        let row: Vec<&str> = caps
                            .iter()
                            .skip(1)
                            .map(|m| m.map(|x| x.as_str()).unwrap_or(""))
                            .collect();
                        found.push(json!(row));
                    }
                }
                Ok(json!({"items": found}))
            }
            _ => Err("Unknown regex mode".into()),
        }
    }

    fn op_sleep(&mut self, req: &Value) -> Result<Value, String> {
        let ms = req["ms"].as_u64().unwrap_or(0).min(30_000);
        if self.slept_ms + ms > 60_000 {
            return Err("Превышен лимит ожидания команды (60с)".into());
        }
        self.slept_ms += ms;
        if let Some(handle) = &self.handle {
            handle.block_on(tokio::time::sleep(Duration::from_millis(ms)));
        } else {
            std::thread::sleep(Duration::from_millis(ms));
        }
        Ok(json!({"ok": true}))
    }

    fn op_random(&self, signed: bool) -> Result<Value, String> {
        let mut buf = [0u8; 8];
        getrandom::fill(&mut buf).map_err(|_| "RNG error")?;
        Ok(if signed {
            json!({"i64":i64::from_le_bytes(buf)})
        } else {
            json!({"u64":u64::from_le_bytes(buf)})
        })
    }

    fn op_hash(&self, req: &Value) -> Result<Value, String> {
        let bytes = if let Some(tok) = req["token"].as_str() {
            let (path, _) = self.files.get(tok).ok_or("FileNotFoundError")?;
            fs::read(path).map_err(|e| e.to_string())?
        } else if let Some(b64) = req["bytes_b64"].as_str() {
            B64.decode(b64).map_err(|e| e.to_string())?
        } else {
            req["text"].as_str().unwrap_or("").as_bytes().to_vec()
        };
        let alg = req["alg"].as_str().unwrap_or("sha256").to_ascii_lowercase();
        let raw: Vec<u8> = if let Some(key_b64) = req["hmac_key_b64"].as_str() {
            let key_bytes = B64.decode(key_b64).map_err(|e| e.to_string())?;
            let halg = match alg.as_str() {
                "sha1" => ring::hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY,
                "sha384" => ring::hmac::HMAC_SHA384,
                "sha512" => ring::hmac::HMAC_SHA512,
                _ => ring::hmac::HMAC_SHA256,
            };
            let key = ring::hmac::Key::new(halg, &key_bytes);
            ring::hmac::sign(&key, &bytes).as_ref().to_vec()
        } else {
            match alg.as_str() {
                "md5" => md5_digest(&bytes).to_vec(),
                "sha1" => ring::digest::digest(&ring::digest::SHA1_FOR_LEGACY_USE_ONLY, &bytes)
                    .as_ref()
                    .to_vec(),
                "sha384" => ring::digest::digest(&ring::digest::SHA384, &bytes)
                    .as_ref()
                    .to_vec(),
                "sha512" => ring::digest::digest(&ring::digest::SHA512, &bytes)
                    .as_ref()
                    .to_vec(),
                _ => ring::digest::digest(&ring::digest::SHA256, &bytes)
                    .as_ref()
                    .to_vec(),
            }
        };
        let hex: String = raw.iter().map(|b| format!("{b:02x}")).collect();
        Ok(json!({"hex": hex, "bytes_b64": B64.encode(&raw)}))
    }

    fn op_inline_pages(&mut self, req: &Value) -> Result<Value, String> {
        let pages: Vec<String> = req["pages"]
            .as_array()
            .ok_or("Missing pages")?
            .iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .take(100)
            .collect();
        if pages.is_empty() {
            return Err("Empty pages".into());
        }
        let prev = req["prev"].as_str().unwrap_or("⬅ Назад").to_owned();
        let next = req["next"].as_str().unwrap_or("Вперёд ➡").to_owned();
        let close = req["close"].as_str().unwrap_or("✖ Закрыть").to_owned();
        self.pending_pager = Some((pages, prev, next, close));
        self.answered = true;
        Ok(json!({"ok": true}))
    }
}

fn relax_lookaround(pattern: &str) -> String {
    let bytes = pattern.as_bytes();
    let mut out = String::with_capacity(pattern.len());
    let mut i = 0usize;
    let mut in_class = false;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            let end = pattern[i + 1..]
                .chars()
                .next()
                .map(|c| i + 1 + c.len_utf8())
                .unwrap_or(bytes.len());
            out.push_str(&pattern[i..end]);
            i = end;
            continue;
        }
        if bytes[i] == b'[' && !in_class {
            in_class = true;
            out.push('[');
            i += 1;
            continue;
        }
        if bytes[i] == b']' && in_class {
            in_class = false;
            out.push(']');
            i += 1;
            continue;
        }
        if !in_class && bytes[i] == b'(' && i + 2 < bytes.len() && bytes[i + 1] == b'?' {
            let is_look = matches!(bytes[i + 2], b'=' | b'!')
                || (bytes[i + 2] == b'<'
                    && i + 3 < bytes.len()
                    && matches!(bytes[i + 3], b'=' | b'!'));
            if is_look {
                let mut depth = 1usize;
                let mut j = i + 2;
                let mut cls = false;
                while j < bytes.len() && depth > 0 {
                    if bytes[j] == b'\\' && j + 1 < bytes.len() {
                        j += 2;
                        continue;
                    }
                    if bytes[j] == b'[' && !cls {
                        cls = true;
                    } else if bytes[j] == b']' && cls {
                        cls = false;
                    } else if !cls && bytes[j] == b'(' {
                        depth += 1;
                    } else if !cls && bytes[j] == b')' {
                        depth -= 1;
                    }
                    j += 1;
                }
                i = j;
                continue;
            }
        }
        let ch = pattern[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn md5_digest(input: &[u8]) -> [u8; 16] {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5,
        9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10,
        15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613,
        0xfd469501, 0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193,
        0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d,
        0x02441453, 0xd8a1e681, 0xe7d3fbc8, 0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
        0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a, 0xfffa3942, 0x8771f681, 0x6d9d6122,
        0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70, 0x289b7ec6, 0xeaa127fa,
        0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665, 0xf4292244,
        0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb,
        0xeb86d391,
    ];
    let mut msg = input.to_vec();
    let bit_len = (input.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_le_bytes());
    let (mut a0, mut b0, mut c0, mut d0) =
        (0x67452301u32, 0xefcdab89u32, 0x98badcfeu32, 0x10325476u32);
    for chunk in msg.chunks_exact(64) {
        let mut m = [0u32; 16];
        for (i, w) in m.iter_mut().enumerate() {
            *w = u32::from_le_bytes(chunk[i * 4..i * 4 + 4].try_into().unwrap());
        }
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | (!b & d), i),
                16..=31 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let f = f.wrapping_add(a).wrapping_add(K[i]).wrapping_add(m[g]);
            a = d;
            d = c;
            c = b;
            b = b.wrapping_add(f.rotate_left(S[i]));
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }
    let mut out = [0u8; 16];
    out[0..4].copy_from_slice(&a0.to_le_bytes());
    out[4..8].copy_from_slice(&b0.to_le_bytes());
    out[8..12].copy_from_slice(&c0.to_le_bytes());
    out[12..16].copy_from_slice(&d0.to_le_bytes());
    out
}

fn message_entities(m: &Message) -> Vec<Value> {
    use tl::Serializable;
    m.fmt_entities()
        .into_iter()
        .flatten()
        .filter_map(|e| tl_decode::decode(&e.to_bytes(), "MessageEntity").ok())
        .collect()
}

fn parse_feed(xml: &str) -> Result<Value, String> {
    if xml.len() > MAX_HTTP_BODY {
        return Err("Feed too large".into());
    }
    let doc = roxmltree::Document::parse_with_options(
        xml,
        roxmltree::ParsingOptions {
            nodes_limit: 80000,
            allow_dtd: false,
            ..Default::default()
        },
    )
    .map_err(|e| e.to_string())?;
    let mut entries = Vec::new();
    for node in doc
        .descendants()
        .filter(|n| n.is_element() && matches!(n.tag_name().name(), "entry" | "item"))
        .take(200)
    {
        let text = |tags: &[&str]| {
            node.children()
                .find(|child| child.is_element() && tags.contains(&child.tag_name().name()))
                .and_then(|child| child.text())
                .unwrap_or("")
                .trim()
        };
        let mut link = text(&["link"]);
        let mut enclosures = Vec::new();
        for child in node.children().filter(|c| c.is_element()) {
            match child.tag_name().name() {
                "enclosure" | "link"
                    if child.has_tag_name("enclosure")
                        || child.attribute("rel") == Some("enclosure") =>
                {
                    if let Some(url) = child.attribute("url").or_else(|| child.attribute("href")) {
                        enclosures.push(json!({"_type":"FeedEnclosure","href":url,"type":child.attribute("type"),"length":child.attribute("length")}));
                    }
                }
                "link" if child.attribute("rel").unwrap_or("alternate") == "alternate" => {
                    link = child.attribute("href").unwrap_or(link)
                }
                _ => {}
            }
        }
        let description = text(&["description", "summary", "content"]);
        entries.push(json!({"_type":"FeedEntry","title":text(&["title"]),"link":link,"description":description,"summary":description,"published":text(&["published","pubDate","updated"]),"id":text(&["id","guid"]),"enclosures":enclosures}));
    }
    Ok(json!({"_type":"Feed","entries":entries,"bozo":false}))
}

fn message_to_json(m: &Message, me_id: i64) -> Value {
    let sender = m
        .sender_id()
        .and_then(|p| p.bot_api_dialog_id())
        .unwrap_or(if m.outgoing() { me_id } else { 0 });
    json!({
        "id": m.id(),
        "text": m.text(),
        "entities":message_entities(m),
        "mime_type":HostState::mime(m),
        "has_photo":m.photo().is_some(),
        "animated":matches!(m.media(),Some(Media::Document(d)) if d.is_animated()),
        "mentioned":m.mentioned(),
        "silent":m.silent(),
        "sender_id": sender,
        "out": m.outgoing(),
        "replies": m.reply_count().unwrap_or(0),
        "is_action": m.action().is_some(),
    })
}

fn validate_public_url(url: &str) -> Result<(), String> {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .ok_or("Разрешены только HTTP/HTTPS URL")?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = authority.rsplit('@').next().unwrap_or(authority);
    let (host, port) = if host_port.starts_with('[') {
        let end = host_port.find(']').ok_or("Неверный IPv6 URL")?;
        let h = &host_port[1..end];
        let p = host_port[end + 1..]
            .strip_prefix(':')
            .and_then(|s| s.parse::<u16>().ok())
            .unwrap_or(if url.starts_with("https://") { 443 } else { 80 });
        (h, p)
    } else if let Some((h, p)) = host_port.rsplit_once(':') {
        (h, p.parse::<u16>().map_err(|_| "Неверный порт")?)
    } else {
        (
            host_port,
            if url.starts_with("https://") { 443 } else { 80 },
        )
    };
    if host.is_empty() || host.eq_ignore_ascii_case("localhost") {
        return Err("Локальные адреса запрещены".into());
    }
    if let Ok(addrs) = (host, port).to_socket_addrs() {
        for addr in addrs {
            let blocked = match addr.ip() {
                std::net::IpAddr::V4(ip) => {
                    ip.is_loopback()
                        || ip.is_private()
                        || ip.is_link_local()
                        || ip.is_unspecified()
                        || ip.is_multicast()
                }
                std::net::IpAddr::V6(ip) => {
                    ip.is_loopback()
                        || ip.is_unspecified()
                        || ip.is_multicast()
                        || (ip.segments()[0] & 0xfe00) == 0xfc00
                        || (ip.segments()[0] & 0xffc0) == 0xfe80
                }
            };
            if blocked {
                return Err("Приватные и локальные адреса запрещены".into());
            }
        }
    }
    Ok(())
}

pub fn make_reply_info(msg: Message) -> ReplyInfo {
    let sender_id = msg
        .sender_id()
        .and_then(|p| p.bot_api_dialog_id())
        .unwrap_or(0);
    let (has_media, is_doc, file_name, file_size, file_id) = match msg.media() {
        Some(Media::Document(d)) => (
            true,
            true,
            d.name().unwrap_or("").to_owned(),
            d.size().unwrap_or(0),
            d.id(),
        ),
        Some(Media::Photo(p)) => (
            true,
            false,
            format!("photo_{}.jpg", p.id()),
            p.size().unwrap_or(0),
            p.id(),
        ),
        Some(Media::Sticker(s)) => (
            true,
            true,
            s.document.name().unwrap_or("").to_owned(),
            s.document.size().unwrap_or(0),
            s.document.id(),
        ),
        Some(_) => (true, false, String::new(), 0, 0),
        None => (false, false, String::new(), 0, 0),
    };
    ReplyInfo {
        id: msg.id(),
        text: msg.text().to_owned(),
        sender_id,
        has_media,
        is_doc,
        file_name,
        file_size,
        file_id,
        msg,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_host(dir: &Path) -> HostState {
        let mut h = HostState::empty(wasmi::StoreLimitsBuilder::new().build());
        h.mode = HostMode::Live;
        h.plugin_id = "test_mod".into();
        h.plugin_name = "TestMod".into();
        h.db_dir = dir.to_path_buf();
        h
    }

    #[test]
    fn short_rpc_reads_do_not_repeat_dispatch() {
        let mut h = HostState::empty(wasmi::StoreLimitsBuilder::new().build());
        let req = r#"{"op":"answer","text":"first"}"#;
        let required = -h.rpc_response(req.into(), 1).unwrap_err();
        h.last_text.clear();
        assert_eq!(h.rpc_response(req.into(), 2).unwrap_err(), -required);
        assert_eq!(
            h.rpc_response(req.into(), required as usize).unwrap().len(),
            required as usize
        );
        assert!(h.last_text.is_empty());
        h.rpc_response(req.into(), 100).unwrap();
        assert_eq!(h.last_text, "first");
    }

    #[test]
    fn restricted_modes_deny_side_effects() {
        let dir = tempfile::tempdir().unwrap();
        for mode in [HostMode::Offline, HostMode::Manifest] {
            let mut h = HostState::empty(wasmi::StoreLimitsBuilder::new().build());
            h.mode = mode;
            h.plugin_id = "test_mod".into();
            h.db_dir = dir.path().join("db");
            for op in [
                "http",
                "get_me",
                "get_reply_message",
                "send_message",
                "delete",
                "delete_messages",
                "iter_messages",
                "get_messages",
                "get_replies",
                "resolve",
                "get_entity",
                "download_media",
                "send_file",
                "answer_file",
                "inline_pages",
                "cfg_set",
                "db_get",
                "db_set",
                "mktemp",
                "mkstemp",
                "write_file",
                "remove_file",
                "read_file",
                "file_exists",
                "sleep",
                "unknown",
            ] {
                let req = json!({"op": op, "ns": "m", "key": "k", "value": "v"});
                let res: Value = serde_json::from_str(&h.dispatch(&req.to_string())).unwrap();
                assert_eq!(res["error"], "Host operation requires live mode", "{op}");
            }
            assert!(!h.db_dir.exists());
            assert!(h.temp_dir.is_none() && h.dirty_options.is_empty());
            for op in ["answer", "edit", "reply"] {
                let res = h.dispatch(&json!({"op":op,"text":"local"}).to_string());
                assert_eq!(res.contains("error"), mode == HostMode::Manifest);
            }
            assert_eq!(
                h.last_text,
                if mode == HostMode::Offline {
                    "local"
                } else {
                    ""
                }
            );
        }
    }

    #[test]
    fn db_roundtrip_and_isolation() {
        let dir = tempfile::tempdir().unwrap();
        let mut h = test_host(dir.path());
        let r: Value = serde_json::from_str(
            &h.dispatch(r#"{"op":"db_get","ns":"m","key":"k","default":[1,2]}"#),
        )
        .unwrap();
        assert_eq!(r["value"], json!([1, 2]));
        h.dispatch(r#"{"op":"db_set","ns":"m","key":"k","value":[3,4]}"#);
        let r2: Value =
            serde_json::from_str(&h.dispatch(r#"{"op":"db_get","ns":"m","key":"k","default":[]}"#))
                .unwrap();
        assert_eq!(r2["value"], json!([3, 4]));
    }

    #[test]
    fn regex_and_sandboxed_files() {
        let dir = tempfile::tempdir().unwrap();
        let mut h = test_host(dir.path());
        let sub: Value = serde_json::from_str(
            &h.dispatch(r#"{"op":"regex","mode":"sub","pattern":"^https?://","repl":"","text":"https://example.com/a"}"#),
        )
        .unwrap();
        assert_eq!(sub["text"], "example.com/a");
        let deny: Value =
            serde_json::from_str(&h.dispatch(r#"{"op":"read_file","token":"/etc/passwd"}"#))
                .unwrap();
        assert_eq!(deny["error"], "FileNotFoundError");
        let tmp: Value =
            serde_json::from_str(&h.dispatch(r#"{"op":"mktemp","suffix":".txt"}"#)).unwrap();
        assert!(tmp["token"].as_str().unwrap().starts_with("@tmp_"));
    }

    #[test]
    fn blocks_private_and_local_urls() {
        assert!(validate_public_url("http://127.0.0.1/x").is_err());
        assert!(validate_public_url("http://localhost:8080/x").is_err());
        assert!(validate_public_url("http://10.0.0.1/x").is_err());
        assert!(validate_public_url("http://169.254.169.254/latest").is_err());
        assert!(validate_public_url("http://[::1]/x").is_err());
        assert!(validate_public_url("file:///etc/passwd").is_err());
        assert!(validate_public_url("https://rdap.org/domain/example.com").is_ok());
    }
}
