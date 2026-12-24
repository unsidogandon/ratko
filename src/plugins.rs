use crate::plugin_host::{HostMode, HostState, ReplyInfo};
use grammers_client::{Client, message::Message};
use grammers_session::types::PeerRef;
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};
use wasmi::{Caller, Config, Engine, Linker, Module, Store, StoreLimitsBuilder};

pub const MAX_BYTES: usize = 16 * 1024 * 1024;
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Clone, Deserialize)]
pub struct LoopSpec {
    pub name: String,
    #[serde(default = "default_loop_interval")]
    pub interval: u64,
    #[serde(default)]
    pub autostart: bool,
}

fn default_loop_interval() -> u64 {
    10
}

#[derive(Deserialize)]
pub struct Manifest {
    #[serde(default)]
    pub abi: u8,
    #[serde(default)]
    pub html: bool,
    #[serde(default)]
    pub game: Option<String>,
    #[serde(default)]
    pub watch_prefix: Option<String>,
    #[serde(default)]
    pub watch_mode: Option<String>,
    #[serde(default)]
    pub events: Vec<String>,
    #[serde(default)]
    pub loops: Vec<LoopSpec>,
    #[serde(default)]
    pub channel: Option<String>,
    #[serde(default)]
    pub options: BTreeMap<String, String>,
    pub name: String,
    pub commands: BTreeMap<String, String>,
}

pub struct Plugin {
    pub info: Manifest,
    pub generation: std::sync::Arc<()>,
    event_state: std::sync::Mutex<Option<serde_json::Value>>,
    loop_state: std::sync::Mutex<BTreeMap<String, (bool, Option<std::time::Instant>)>>,
    code: Module,
}

pub struct RunOutput {
    pub open_config: bool,
    pub inline: crate::plugin_host::InlineOutput,
    pub text: String,
    pub answered: bool,
    pub dirty_options: BTreeMap<String, String>,
    pub pager: Option<(Vec<String>, String, String, String)>,
}

fn build_linker(engine: &Engine) -> Result<Linker<HostState>> {
    let mut linker = Linker::<HostState>::new(engine);
    linker.func_wrap(
        "ratko",
        "host_call",
        |mut caller: Caller<'_, HostState>,
         req_ptr: i32,
         req_len: i32,
         out_ptr: i32,
         out_cap: i32|
         -> i32 {
            if req_ptr < 0 || req_len < 0 || req_len > 4 * 1024 * 1024 || out_ptr < 0 || out_cap < 0
            {
                return -1;
            }
            let Some(memory) = caller.get_export("memory").and_then(|e| e.into_memory()) else {
                return -1;
            };
            let mut req_buf = vec![0u8; req_len as usize];
            if memory
                .read(&caller, req_ptr as usize, &mut req_buf)
                .is_err()
            {
                return -1;
            }
            let Ok(req_str) = String::from_utf8(req_buf) else {
                return -1;
            };
            let resp = match caller.data_mut().rpc_response(req_str, out_cap as usize) {
                Ok(text) => text,
                Err(status) => return status,
            };
            let bytes = resp.as_bytes();
            if memory.write(&mut caller, out_ptr as usize, bytes).is_err() {
                return -1;
            }
            bytes.len() as i32
        },
    )?;
    Ok(linker)
}

fn execute_with(
    code: &Module,
    input: &str,
    state: HostState,
    abi: u8,
) -> Result<(String, HostState)> {
    let max_in = if abi >= 2 { 65536 } else { 16384 };
    if input.len() > max_in {
        return Err("Слишком длинный запрос".into());
    }
    let fuel = if abi < 2 || state.mode == HostMode::Manifest {
        3_000_000
    } else if state.mode == HostMode::Offline {
        250_000_000
    } else {
        2_000_000_000
    };
    let mut store = Store::new(code.engine(), state);
    store.limiter(|s| &mut s.limits);
    store.set_fuel(fuel)?;
    let linker = build_linker(code.engine())?;
    let instance = linker
        .instantiate(&mut store, code)?
        .ensure_no_start(&mut store)?;
    let memory = instance
        .get_memory(&store, "memory")
        .ok_or("Нет экспортированной памяти")?;
    let ptr = instance
        .get_typed_func::<(), i32>(&store, "ratko_buffer")?
        .call(&mut store, ())? as usize;
    memory.write(&mut store, ptr, input.as_bytes())?;
    let len = instance
        .get_typed_func::<i32, i32>(&store, "ratko_run")?
        .call(&mut store, input.len() as i32)?;
    if abi == 2 && !input.is_empty() && (-65537..=-2).contains(&len) {
        let mut bytes = vec![0; (-len - 1) as usize];
        memory.read(&store, ptr, &mut bytes)?;
        let detail = String::from_utf8(bytes)?;
        return Err(format!(
            "Ошибка модуля: {}",
            detail.chars().take(512).collect::<String>()
        )
        .into());
    }
    if len == 0 && abi >= 2 {
        let data = store.into_data();
        let out = if data.mode == HostMode::Offline {
            data.last_text.clone()
        } else {
            String::new()
        };
        return Ok((out, data));
    }
    let max_out = if abi >= 2 { 65536 } else { 16384 };
    if !(1..=max_out).contains(&len) {
        return Err("Недопустимый размер ответа".into());
    }
    let mut bytes = vec![0; len as usize];
    memory.read(&store, ptr, &mut bytes)?;
    let text = String::from_utf8(bytes)?;
    if input.is_empty() {
        return Ok((text, store.into_data()));
    }
    if text.trim().is_empty() || text.encode_utf16().count() > 4096 {
        return Err("Некорректный ответ модуля".into());
    }
    Ok((text, store.into_data()))
}

fn make_limits(abi: u8) -> wasmi::StoreLimits {
    StoreLimitsBuilder::new()
        .memory_size(if abi >= 2 {
            64 * 1024 * 1024
        } else {
            8 * 1024 * 1024
        })
        .memories(1)
        .tables(1)
        .table_elements(8192)
        .build()
}

fn execute_manifest(code: &Module) -> Result<String> {
    let mut state = HostState::empty(make_limits(2));
    state.mode = HostMode::Manifest;
    Ok(execute_with(code, "", state, 2)?.0)
}

fn identifier(s: &str) -> bool {
    (1..=32).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn valid_display_name(s: &str) -> bool {
    let len = s.chars().count();
    (1..=32).contains(&len)
        && !s
            .chars()
            .any(|c| c.is_control() || matches!(c, '/' | '\\' | '.'))
        && s.bytes().any(|b| b.is_ascii_alphanumeric())
}

pub fn sanitize_id(name: &str) -> String {
    let mut out = String::new();
    for b in name.bytes() {
        if b.is_ascii_alphanumeric() {
            out.push((b as char).to_ascii_lowercase());
        } else if !out.ends_with('_') && !out.is_empty() {
            out.push('_');
        }
    }
    let trimmed = out.trim_end_matches('_');
    trimmed.chars().take(32).collect()
}

impl Plugin {
    fn compile(bytes: &[u8]) -> Result<Self> {
        if bytes.len() > MAX_BYTES {
            return Err("Модуль больше 16 МиБ".into());
        }
        let mut config = Config::default();
        config.consume_fuel(true);
        let code = Module::new(&Engine::new(&config), bytes)?;
        let raw_manifest = execute_manifest(&code)?;
        let info: Manifest = serde_json::from_str(&raw_manifest)?;
        let id = sanitize_id(&info.name);
        if info.abi > 2 {
            return Err(format!("Неподдерживаемая версия ABI: {}", info.abi).into());
        }
        if !valid_display_name(&info.name)
            || !identifier(&id)
            || info
                .watch_prefix
                .as_ref()
                .is_some_and(|p| p.trim().len() < 2 || p.len() > 64 || p.contains('\n'))
            || info
                .watch_mode
                .as_ref()
                .is_some_and(|m| !matches!(m.as_str(), "in" | "out" | "all"))
            || info.channel.as_ref().is_some_and(|s| !identifier(s))
            || info.events.len() > 7
            || info.events.iter().any(|kind| {
                !matches!(
                    kind.as_str(),
                    "NewMessage"
                        | "MessageEdited"
                        | "MessageDeleted"
                        | "MessageRead"
                        | "UserUpdate"
                        | "ChatAction"
                        | "Raw"
                )
            })
            || info.loops.len() > 8
            || info
                .loops
                .iter()
                .any(|l| !identifier(&l.name.to_lowercase()) || !(5..=86400).contains(&l.interval))
            || (info.commands.is_empty()
                && (info.abi != 2
                    || info.watch_mode.is_none()
                        && info.events.is_empty()
                        && info.loops.is_empty()))
            || info.commands.len() > 24
            || info.options.len() > 32
            || info.options.iter().any(|(k, v)| {
                !identifier(k)
                    || k.len() + info.name.len() > 56
                    || v.len() > 512
                    || v.contains(['\0', '\n'])
            })
            || info
                .commands
                .iter()
                .any(|(c, d)| !identifier(c) || *c != c.to_lowercase() || d.len() > 256)
        {
            return Err("Проверь название, команды и описания модуля".into());
        }
        let mut loops = BTreeMap::new();
        for l in &info.loops {
            loops.insert(l.name.clone(), (l.autostart, None));
        }
        Ok(Self {
            info,
            code,
            generation: std::sync::Arc::new(()),
            event_state: Default::default(),
            loop_state: std::sync::Mutex::new(loops),
        })
    }

    pub fn due_loops(&self) -> Vec<String> {
        if self.info.loops.is_empty() {
            return Vec::new();
        }
        let now = std::time::Instant::now();
        let Ok(mut state) = self.loop_state.lock() else {
            return Vec::new();
        };
        let mut due = Vec::new();
        for spec in &self.info.loops {
            let entry = state
                .entry(spec.name.clone())
                .or_insert((spec.autostart, None));
            if !entry.0 {
                continue;
            }
            let ready = entry
                .1
                .is_none_or(|t| now.duration_since(t).as_secs() >= spec.interval);
            if ready {
                entry.1 = Some(now);
                due.push(spec.name.clone());
            }
        }
        due
    }

    #[cfg(test)]
    pub(crate) fn test_event(
        &self,
        cmd: &str,
        args: &str,
        snapshot: &mut Option<serde_json::Value>,
    ) -> Result<String> {
        let mut state = HostState::empty(make_limits(self.info.abi));
        state.cmd = cmd.into();
        state.args = args.into();
        state.event_state = snapshot.take();
        let (text, state) =
            execute_with(&self.code, &format!("{cmd}\n{args}"), state, self.info.abi)?;
        *snapshot = state.event_state;
        Ok(text)
    }
    pub fn has_watcher(&self) -> bool {
        self.info.watch_prefix.is_some()
            || self.info.watch_mode.is_some()
            || !self.info.events.is_empty()
    }

    pub fn call(
        &self,
        cmd: &str,
        args: &str,
        options: &BTreeMap<String, String>,
    ) -> Result<String> {
        Ok(self.preview(cmd, args, options, None, 0)?.0)
    }

    pub(crate) fn preview(
        &self,
        cmd: &str,
        args: &str,
        options: &BTreeMap<String, String>,
        callback: Option<serde_json::Value>,
        me_id: i64,
    ) -> Result<(String, crate::plugin_host::InlineOutput)> {
        let mut opts = BTreeMap::new();
        let mut header = cmd.to_owned();
        for (key, default) in &self.info.options {
            let v = options
                .get(&format!("{}.{key}", self.info.name))
                .unwrap_or(default);
            if v.contains(['\n', '\0']) {
                return Err("Недопустимый параметр".into());
            }
            opts.insert(key.clone(), v.clone());
            header.push_str(&format!("\0{key}={v}"));
        }
        let mut state = HostState::empty(make_limits(self.info.abi));
        state.callback = callback;
        state.me_id = me_id;
        state.cmd = cmd.to_owned();
        state.args = args.to_owned();
        state.options = opts;
        state.plugin_id = sanitize_id(&self.info.name);
        state.plugin_name = self.info.name.clone();
        let (text, state) = execute_with(
            &self.code,
            &format!("{header}\n{args}"),
            state,
            self.info.abi,
        )?;
        Ok((text, state.inline))
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn call_live(
        &self,
        plugin_id: &str,
        db_dir: PathBuf,
        client: Client,
        msg: impl Into<Option<Message>>,
        peer: impl Into<Option<PeerRef>>,
        reply: Option<ReplyInfo>,
        cmd: &str,
        args: &str,
        me_id: i64,
        lang: &str,
        links: bool,
        all_options: &BTreeMap<String, String>,
        callback: Option<serde_json::Value>,
    ) -> Result<RunOutput> {
        if (cmd == "__callback") != callback.is_some() {
            return Err("Нет контекста inline-кнопки".into());
        }
        let mut opts = BTreeMap::new();
        let mut header = cmd.to_owned();
        for (key, default) in &self.info.options {
            let v = all_options
                .get(&format!("{}.{key}", self.info.name))
                .unwrap_or(default);
            if v.contains(['\n', '\0']) {
                return Err("Недопустимый параметр".into());
            }
            opts.insert(key.clone(), v.clone());
            header.push_str(&format!("\0{key}={v}"));
        }
        let code = self.code.clone();
        let abi = self.info.abi;
        let input = format!("{header}\n{args}");
        let state = HostState {
            event_state: if callback.is_none() && !self.info.events.is_empty() {
                self.event_state.lock().unwrap().clone()
            } else {
                None
            },
            inline: Default::default(),
            pending_rpc: None,
            mode: if callback.as_ref().is_some_and(|c| c["public"] == true) {
                HostMode::Offline
            } else {
                HostMode::Live
            },
            callback,
            handle: Some(tokio::runtime::Handle::current()),
            client: Some(client),
            msg: msg.into(),
            peer: peer.into(),
            reply,
            plugin_id: plugin_id.to_owned(),
            plugin_name: self.info.name.clone(),
            db_dir,
            cmd: cmd.to_owned(),
            preview_db: Default::default(),
            asset_requested: false,
            args: args.to_owned(),
            me_id,
            lang: lang.to_owned(),
            links,
            options: opts,
            dirty_options: BTreeMap::new(),
            loop_updates: BTreeMap::new(),
            answered: false,
            last_msg_id: None,
            last_text: String::new(),
            pending_pager: None,
            open_config: false,
            temp_dir: None,
            files: BTreeMap::new(),
            images: Default::default(),
            sqlite: Default::default(),
            slept_ms: 0,
            limits: make_limits(abi),
        };
        let (text, final_state) = tokio::task::spawn_blocking(move || {
            execute_with(&code, &input, state, abi).map_err(|e| e.to_string())
        })
        .await?
        .map_err(|e| -> Box<dyn std::error::Error> { e.into() })?;
        if !self.info.events.is_empty() && cmd != "__callback" && final_state.event_state.is_some()
        {
            *self.event_state.lock().unwrap() = final_state.event_state;
        }
        if !final_state.loop_updates.is_empty()
            && let Ok(mut ls) = self.loop_state.lock()
        {
            for (name, active) in final_state.loop_updates {
                if let Some(slot) = ls.get_mut(&name) {
                    slot.0 = active;
                }
            }
        }
        Ok(RunOutput {
            open_config: final_state.open_config,
            inline: final_state.inline,
            text,
            answered: final_state.answered,
            dirty_options: final_state.dirty_options,
            pager: final_state.pending_pager,
        })
    }
}

#[derive(Default)]
pub struct Plugins {
    pub items: BTreeMap<String, Plugin>,
    dir: PathBuf,
}
impl Plugins {
    pub fn db_dir(&self) -> PathBuf {
        self.dir
            .parent()
            .unwrap_or_else(|| Path::new(".ratko"))
            .join("plugin_db")
    }
    pub fn replace_all(
        &mut self,
        files: Vec<Vec<u8>>,
        settings: &mut crate::commands::Settings,
        next: Option<crate::commands::Settings>,
    ) -> Result<()> {
        let staging = tempfile::tempdir_in(self.dir.parent().ok_or("Нет директории модулей")?)?;
        let mut replacement = Self::open(&staging.path().join("new"))?;
        let aliases = &next.as_ref().unwrap_or(settings).aliases;
        for bytes in files {
            let count = replacement.items.len();
            replacement.install(&bytes, aliases)?;
            if replacement.items.len() == count {
                return Err("Повторяющийся модуль".into());
            }
        }
        let previous = staging.path().join("previous");
        fs::rename(&self.dir, &previous)?;
        let result = (|| -> Result<()> {
            fs::rename(&replacement.dir, &self.dir)?;
            if let Some(next) = next {
                settings.replace(next)?;
            }
            Ok(())
        })();
        if let Err(e) = result {
            let keep = staging.keep();
            if self.dir.exists() {
                fs::rename(&self.dir, &replacement.dir)?
            }
            fs::rename(previous, &self.dir)?;
            eprintln!("Копия не восстановлена: {}", keep.display());
            return Err(e);
        }
        self.items = replacement.items;
        self.sync(settings);
        Ok(())
    }
    pub fn open(dir: &Path) -> Result<Self> {
        Self::boot(dir, false)
    }
    pub fn boot(dir: &Path, secure: bool) -> Result<Self> {
        fs::create_dir_all(dir)?;
        let mut plugins = Self {
            items: BTreeMap::new(),
            dir: dir.into(),
        };
        if secure {
            return Ok(plugins);
        }
        for entry in fs::read_dir(dir)? {
            let path = entry?.path();
            if path.extension().is_some_and(|x| x == "wasm") {
                if let Err(e) = plugins.load(&path) {
                    eprintln!("{}: {e}", path.display())
                }
            }
        }
        Ok(plugins)
    }
    fn load(&mut self, path: &Path) -> Result<()> {
        if fs::metadata(path)?.len() > MAX_BYTES as u64 {
            return Err("Превышен размер".into());
        }
        let plugin = Plugin::compile(&fs::read(path)?)?;
        let id = self.validate(&plugin.info)?;
        if path != self.file(&id) {
            return Err("Имя файла должно совпадать с именем модуля в нижнем регистре".into());
        }
        self.items.insert(id, plugin);
        Ok(())
    }
    fn validate(&self, info: &Manifest) -> Result<String> {
        let id = sanitize_id(&info.name);
        if !self.items.contains_key(&id) && self.items.len() >= 32 {
            return Err("Лимит: 32 внешних модуля".into());
        }
        for name in std::iter::once(&id).chain(info.commands.keys()) {
            if crate::modules::reserved(name)
                || self.items.iter().any(|(key, p)| {
                    key != &id && (key == name || p.info.commands.contains_key(name))
                })
            {
                return Err(format!("Имя {name} уже занято").into());
            }
        }
        Ok(id)
    }
    fn file(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.wasm"))
    }
    pub fn install(&mut self, bytes: &[u8], aliases: &BTreeMap<String, String>) -> Result<String> {
        let plugin = Plugin::compile(bytes)?;
        let id = self.validate(&plugin.info)?;
        if plugin.info.commands.keys().any(|c| aliases.contains_key(c)) {
            return Err("Команда совпадает с алиасом".into());
        }
        let file = self.file(&id);
        let tmp = file.with_extension("tmp");
        fs::write(&tmp, bytes)?;
        fs::rename(tmp, &file)?;
        let _ = fs::remove_file(file.with_extension("rs"));
        self.items.insert(id.clone(), plugin);
        Ok(id)
    }
    pub fn source(&self, id: &str) -> Result<Vec<u8>> {
        if !self.items.contains_key(id) {
            return Err("Модуль не загружен".into());
        }
        Ok(fs::read(self.file(id).with_extension("rs"))?)
    }
    pub fn save_source(&self, id: &str, source: &[u8]) -> Result<()> {
        if !self.items.contains_key(id) {
            return Err("Модуль не загружен".into());
        }
        let file = self.file(id).with_extension("rs");
        let tmp = file.with_extension("rs.tmp");
        fs::write(&tmp, source)?;
        fs::rename(tmp, file)?;
        Ok(())
    }
    pub fn find(&self, query: &str) -> Option<(&String, &Plugin)> {
        self.items.iter().find(|(id, p)| {
            id.as_str() == query
                || p.info.name.eq_ignore_ascii_case(query)
                || p.info.commands.contains_key(query)
        })
    }
    pub fn export(&self, id: &str) -> Result<Vec<u8>> {
        if !self.items.contains_key(id) {
            return Err("Модуль не загружен".into());
        }
        Ok(fs::read(self.file(id))?)
    }
    pub fn remove(&mut self, id: &str) -> Result<()> {
        if !self.items.contains_key(id) {
            return Err("Модуль не загружен".into());
        }
        fs::remove_file(self.file(id))?;
        let _ = fs::remove_file(self.file(id).with_extension("rs"));
        self.items.remove(id);
        Ok(())
    }
    pub fn sync(&self, s: &mut crate::commands::Settings) {
        s.external = self.commands();
        s.defaults.clear();
        for p in self.items.values() {
            for (k, v) in &p.info.options {
                s.defaults.insert(format!("{}.{k}", p.info.name), v.clone());
            }
        }
    }
    pub fn commands(&self) -> std::collections::BTreeSet<String> {
        self.items
            .values()
            .flat_map(|p| p.info.commands.keys().cloned())
            .collect()
    }
}

#[test]
fn plugin_lifecycle() {
    let dir = tempfile::tempdir().unwrap();
    let mut plugins = Plugins::open(dir.path()).unwrap();
    let bytes = include_bytes!("../plugins/hello.wasm");
    let aliases = BTreeMap::new();
    let id = plugins.install(bytes, &aliases).unwrap();
    assert_eq!(
        plugins.items[&id].call("hello", "Саша", &aliases).unwrap(),
        "Привет, Саша!"
    );
    assert!(plugins.install(b"broken", &aliases).is_err());
    assert_eq!(plugins.export(&id).unwrap(), bytes);
    let safe = Plugins::boot(dir.path(), true).unwrap();
    assert!(safe.find("hello").is_none());
    assert_eq!(fs::read(safe.file(&id)).unwrap(), bytes);
    let mut plugins = Plugins::open(dir.path()).unwrap();
    assert_eq!(
        plugins
            .find("reverse")
            .unwrap()
            .1
            .call("reverse", "🌍я", &aliases)
            .unwrap(),
        "я🌍"
    );
    assert!(
        plugins
            .validate(&Manifest {
                abi: 0,
                html: false,
                game: None,
                watch_prefix: None,
                watch_mode: None,
                events: vec![],
                loops: vec![],
                channel: None,
                options: BTreeMap::new(),
                name: "Example".into(),
                commands: BTreeMap::from([("ping".into(), "".into())])
            })
            .is_err()
    );
    assert_eq!(sanitize_id("h:Uploader"), "h_uploader");
    assert_eq!(sanitize_id("h:ii"), "h_ii");
    plugins.remove(&id).unwrap();
    assert!(plugins.items.is_empty());
}
