use super::*;
use crate::plugins::{MAX_BYTES, Plugins};
use crate::rich::{escape, render};
use grammers_session::types::PeerId;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs,
    io::{Cursor, Read, Write},
    path::Path,
};
use zip::{ZipArchive, ZipWriter, write::SimpleFileOptions};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const MAX_ARCHIVE: usize = 70 * 1024 * 1024;
const MAX_DB: usize = 2 * 1024 * 1024;
const MAX_PLUGIN_DB: usize = 2 * 1024 * 1024;
const MAX_PLUGIN_DBS: usize = 64;

fn valid_plugin_db_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

fn collect_plugin_dbs(db_dir: &Path) -> BTreeMap<String, Value> {
    let Ok(entries) = fs::read_dir(db_dir) else {
        return BTreeMap::new();
    };
    let mut candidates = Vec::new();
    for entry in entries.flatten() {
        if !entry.file_type().is_ok_and(|t| t.is_file()) {
            continue;
        }
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let Some(id) = name
            .strip_suffix(".json")
            .filter(|id| valid_plugin_db_id(id))
        else {
            continue;
        };
        candidates.push((id.to_owned(), entry.path()));
    }
    candidates.sort_by(|a, b| a.0.cmp(&b.0));
    let mut out = BTreeMap::new();
    for (id, path) in candidates {
        if out.len() >= MAX_PLUGIN_DBS {
            break;
        }
        let Ok(file) = fs::File::open(&path) else {
            continue;
        };
        let Ok(bytes) = bounded(file, MAX_PLUGIN_DB) else {
            continue;
        };
        let Ok(val) = serde_json::from_slice::<Value>(&bytes) else {
            continue;
        };
        out.insert(id, val);
    }
    out
}

fn encode_db_backup(s: &Settings, plugin_dbs: &BTreeMap<String, Value>) -> Result<Vec<u8>> {
    let base = serde_json::to_vec_pretty(s)?;
    if base.len() > MAX_DB {
        return Err("Слишком большая база".into());
    }
    if plugin_dbs.is_empty() {
        return Ok(base);
    }
    let mut root = serde_json::to_value(s)?;
    let obj = root.as_object_mut().ok_or("Некорректная база")?;
    let mut dbs = serde_json::Map::new();
    for (id, val) in plugin_dbs.iter().take(MAX_PLUGIN_DBS) {
        if valid_plugin_db_id(id) {
            dbs.insert(id.clone(), val.clone());
        }
    }
    if !dbs.is_empty() {
        obj.insert("plugin_dbs".into(), Value::Object(dbs));
    }
    let bytes = serde_json::to_vec_pretty(&root)?;
    if bytes.len() > MAX_ARCHIVE {
        return Err("Слишком большая база".into());
    }
    Ok(bytes)
}

fn pack_all_entries(
    db: Vec<u8>,
    mods: Vec<u8>,
    plugin_dbs: &BTreeMap<String, Value>,
) -> Result<Vec<u8>> {
    let mut entries = vec![("db.json".into(), db), ("mods.zip".into(), mods)];
    for (id, val) in plugin_dbs.iter().take(MAX_PLUGIN_DBS) {
        if !valid_plugin_db_id(id) {
            continue;
        }
        let raw = serde_json::to_vec(val)?;
        if raw.len() > MAX_PLUGIN_DB {
            return Err("Превышен размер базы модуля".into());
        }
        entries.push((format!("plugin_dbs/{id}.json"), raw));
    }
    archive(entries)
}

fn pack_all_from_disk(s: &Settings, modules_dir: &Path, db_dir: &Path) -> Result<(Vec<u8>, usize)> {
    let db = serde_json::to_vec_pretty(s)?;
    if db.len() > MAX_DB {
        return Err("Слишком большая база".into());
    }
    let mut wasm_candidates = Vec::new();
    if let Ok(entries) = fs::read_dir(modules_dir) {
        for entry in entries.flatten() {
            if !entry.file_type().is_ok_and(|t| t.is_file()) {
                continue;
            }
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            let Some(id) = name
                .strip_suffix(".wasm")
                .filter(|id| valid_plugin_db_id(id))
            else {
                continue;
            };
            wasm_candidates.push((id.to_owned(), entry.path()));
        }
    }
    wasm_candidates.sort_by(|a, b| a.0.cmp(&b.0));
    let mut files = vec![("db_mods.json".into(), b"{}".to_vec())];
    let mut count = 0usize;
    for (id, path) in wasm_candidates {
        if count >= MAX_PLUGIN_DBS {
            break;
        }
        let Ok(file) = fs::File::open(&path) else {
            continue;
        };
        let Ok(bytes) = bounded(file, MAX_BYTES) else {
            continue;
        };
        if !bytes.starts_with(b"\0asm") {
            continue;
        }
        files.push((format!("{id}.wasm"), bytes));
        count += 1;
    }
    let mods = archive(files)?;
    let plugin_dbs = collect_plugin_dbs(db_dir);
    Ok((pack_all_entries(db, mods, &plugin_dbs)?, count))
}

fn archive(files: Vec<(String, Vec<u8>)>) -> Result<Vec<u8>> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    for (name, bytes) in files {
        zip.start_file(name, SimpleFileOptions::default())?;
        zip.write_all(&bytes)?;
    }
    Ok(zip.finish()?.into_inner())
}

fn pack(kind: &str, s: &Settings, plugins: &Plugins) -> Result<Vec<u8>> {
    let db_dir = plugins.db_dir();
    if kind == "db" {
        let plugin_dbs = collect_plugin_dbs(&db_dir);
        return encode_db_backup(s, &plugin_dbs);
    }
    let mut files = vec![("db_mods.json".into(), b"{}".to_vec())];
    for id in plugins.items.keys() {
        files.push((format!("{id}.wasm"), plugins.export(id)?));
    }
    let mods = archive(files)?;
    if kind == "mods" {
        return Ok(mods);
    }
    let db = serde_json::to_vec_pretty(s)?;
    if db.len() > MAX_DB {
        return Err("Слишком большая база".into());
    }
    let plugin_dbs = collect_plugin_dbs(&db_dir);
    pack_all_entries(db, mods, &plugin_dbs)
}

fn bounded(input: impl Read, max: usize) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    input.take((max + 1) as u64).read_to_end(&mut bytes)?;
    if bytes.len() > max {
        return Err("Превышен размер файла".into());
    }
    Ok(bytes)
}
fn database(bytes: &[u8]) -> Result<Settings> {
    if bytes.len() > MAX_DB {
        return Err("Слишком большая база".into());
    }
    let s: Settings = serde_json::from_slice(bytes)?;
    if !s.valid_prefixes() || s.aliases.keys().any(|k| known(k)) {
        return Err("Некорректная база".into());
    }
    Ok(s)
}
fn parse_db_backup(bytes: &[u8]) -> Result<(Settings, BTreeMap<String, Vec<u8>>)> {
    if bytes.len() > MAX_ARCHIVE {
        return Err("Слишком большая база".into());
    }
    let mut root: Value = serde_json::from_slice(bytes)?;
    let obj = root.as_object_mut().ok_or("Некорректная база")?;
    let raw_dbs = obj.remove("plugin_dbs");
    if raw_dbs.is_none() && bytes.len() > MAX_DB {
        return Err("Слишком большая база".into());
    }
    let settings_bytes = serde_json::to_vec(&root)?;
    let s = database(&settings_bytes)?;
    let mut plugin_dbs = BTreeMap::new();
    if let Some(dbs_val) = raw_dbs
        && !dbs_val.is_null()
    {
        let map = dbs_val.as_object().ok_or("Некорректные базы модулей")?;
        if map.len() > MAX_PLUGIN_DBS {
            return Err("Слишком много баз данных модулей".into());
        }
        for (id, val) in map {
            if !valid_plugin_db_id(id) {
                return Err("Недопустимое имя базы модуля".into());
            }
            let encoded = serde_json::to_vec(val)?;
            if encoded.len() > MAX_PLUGIN_DB {
                return Err("Превышен размер базы модуля".into());
            }
            plugin_dbs.insert(id.clone(), encoded);
        }
    }
    Ok((s, plugin_dbs))
}
fn write_plugin_dbs(db_dir: &Path, dbs: &BTreeMap<String, Vec<u8>>) -> Result<()> {
    if dbs.is_empty() {
        return Ok(());
    }
    if dbs.len() > MAX_PLUGIN_DBS {
        return Err("Слишком много баз данных модулей".into());
    }
    for (id, raw) in dbs {
        if !valid_plugin_db_id(id) {
            return Err("Недопустимое имя базы модуля".into());
        }
        if raw.len() > MAX_PLUGIN_DB {
            return Err("Превышен размер базы модуля".into());
        }
    }
    fs::create_dir_all(db_dir)?;
    let mut staged = Vec::with_capacity(dbs.len());
    for (id, raw) in dbs {
        let target = db_dir.join(format!("{id}.json"));
        let tmp = db_dir.join(format!("{id}.json.tmp"));
        if let Err(e) = fs::write(&tmp, raw) {
            for (prev_tmp, _) in &staged {
                let _ = fs::remove_file(prev_tmp);
            }
            return Err(e.into());
        }
        staged.push((tmp, target));
    }
    for (tmp, target) in staged {
        fs::rename(tmp, target)?;
    }
    Ok(())
}
fn extract_all_backup(bytes: &[u8]) -> Result<(Settings, Vec<u8>, BTreeMap<String, Vec<u8>>)> {
    let mut z = ZipArchive::new(Cursor::new(bytes))?;
    let mut db_bytes = None;
    let mut mods_bytes = None;
    let mut zip_dbs: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    for i in 0..z.len() {
        let entry = z.by_index(i)?;
        let name = entry.name().to_owned();
        if name == "db.json" || (name == "settings.json" && db_bytes.is_none()) {
            db_bytes = Some(bounded(entry, MAX_ARCHIVE)?);
        } else if name == "mods.zip" {
            mods_bytes = Some(bounded(entry, MAX_ARCHIVE)?);
        } else if let Some(rest) = name.strip_prefix("plugin_dbs/") {
            if rest.is_empty() {
                continue;
            }
            let Some(id) = rest
                .strip_suffix(".json")
                .filter(|id| valid_plugin_db_id(id))
            else {
                return Err("Недопустимый файл базы модуля в архиве".into());
            };
            if zip_dbs.len() >= MAX_PLUGIN_DBS && !zip_dbs.contains_key(id) {
                return Err("Слишком много баз данных модулей".into());
            }
            let raw = bounded(entry, MAX_PLUGIN_DB)?;
            let val: Value = serde_json::from_slice(&raw)?;
            let normalized = serde_json::to_vec(&val)?;
            if normalized.len() > MAX_PLUGIN_DB {
                return Err("Превышен размер базы модуля".into());
            }
            zip_dbs.insert(id.to_owned(), normalized);
        }
    }
    let (next, mut plugin_dbs) = parse_db_backup(&db_bytes.ok_or("Нет db.json")?)?;
    for (id, raw) in zip_dbs {
        if !plugin_dbs.contains_key(&id) && plugin_dbs.len() >= MAX_PLUGIN_DBS {
            return Err("Слишком много баз данных модулей".into());
        }
        plugin_dbs.insert(id, raw);
    }
    let mods_bytes = mods_bytes.ok_or("Нет mods.zip")?;
    Ok((next, mods_bytes, plugin_dbs))
}
fn restore(kind: &str, bytes: &[u8], settings: &mut Settings, plugins: &mut Plugins) -> Result<()> {
    if kind == "db" {
        let (next, plugin_dbs) = parse_db_backup(bytes)?;
        settings.replace(next)?;
        write_plugin_dbs(&plugins.db_dir(), &plugin_dbs)?;
        return Ok(());
    }
    let mut next = None;
    let mut plugin_dbs = BTreeMap::new();
    let inner;
    let mods = if kind == "all" {
        let (parsed_settings, mods_bytes, parsed_dbs) = extract_all_backup(bytes)?;
        next = Some(parsed_settings);
        plugin_dbs = parsed_dbs;
        inner = mods_bytes;
        inner.as_slice()
    } else {
        bytes
    };
    let mut zip = ZipArchive::new(Cursor::new(mods))?;
    if zip.len() > 65 {
        return Err("Слишком много модулей".into());
    }
    let mut files = Vec::new();
    let mut index = false;
    for i in 0..zip.len() {
        let entry = zip.by_index(i)?;
        if entry.name() == "db_mods.json" {
            index = true;
            continue;
        }
        if !entry.name().ends_with(".wasm") {
            return Err("Неподдерживаемый файл в архиве".into());
        }
        files.push(bounded(entry, MAX_BYTES)?);
    }
    if !index {
        return Err("Нет db_mods.json".into());
    }
    plugins.replace_all(files, settings, next)?;
    if kind == "all" {
        write_plugin_dbs(&plugins.db_dir(), &plugin_dbs)?;
    }
    Ok(())
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
fn utc_timestamp(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = rem / 3_600;
    let min = (rem % 3_600) / 60;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!("{year:04}{m:02}{d:02}-{hour:02}{min:02}")
}
fn upload_filename(kind: &str, ts: u64) -> String {
    let stamp = utc_timestamp(ts);
    match kind {
        "db" => format!("ratko-db-{stamp}.json"),
        "mods" => format!("ratko-mods-{stamp}.zip"),
        _ => format!("ratko-backup-{stamp}.zip"),
    }
}
fn caption(s: &Settings, kind: &str, count: usize) -> String {
    let prefix = escape(&s.prefix.to_string());
    let template = match kind {
        "mods" => s
            .label(
                "heroku_backup.modules_backup",
                "Modules ({}) <code>{}restoremods</code>",
            )
            .replacen("{}", &count.to_string(), 1)
            .replacen("{}", "{prefix}", 1),
        "db" => s
            .label(
                "heroku_backup.backup_caption",
                "<code>{prefix}restoredb</code>",
            )
            .to_owned(),
        _ => s
            .label(
                "heroku_backup.backupall_info",
                "<code>{prefix}restoreall</code>",
            )
            .to_owned(),
    };
    template
        .replace("<pre><code class=\"language-heroku\">", "<code>")
        .replace("</code></pre>", "</code>")
        .replace(&format!("restore{kind}"), &format!("restore{kind} confirm"))
        .replace("{prefix}", &prefix)
}
async fn save(
    client: &Client,
    local_name: &str,
    upload_name: &str,
    caption: String,
    bytes: Vec<u8>,
) -> Result<Option<String>> {
    let path = format!(".ratko/{local_name}");
    let tmp = format!("{path}.tmp");
    fs::write(&tmp, &bytes)?;
    fs::rename(tmp, path)?;
    let file = client
        .upload_stream(&mut bytes.as_slice(), bytes.len(), upload_name.into())
        .await?;
    let mut target = crate::forum::backup(client).await;
    let sent = match client
        .send_message(
            target
                .map(|t| t.0)
                .unwrap_or_else(|| PeerId::self_user().to_ambient_ref()),
            render(&caption)
                .document(file.clone())
                .reply_to(target.map(|t| t.1)),
        )
        .await
    {
        Ok(m) => m,
        Err(e) if target.is_some() && e.to_string().contains("TOPIC_DELETED") => {
            crate::forum::invalidate_backup();
            target = crate::forum::backup(client).await;
            client
                .send_message(
                    target
                        .map(|t| t.0)
                        .unwrap_or_else(|| PeerId::self_user().to_ambient_ref()),
                    render(&caption)
                        .document(file)
                        .reply_to(target.map(|t| t.1)),
                )
                .await?
        }
        Err(e) => return Err(e.into()),
    };
    Ok(target.map(|(p, thread)| {
        format!(
            "https://t.me/c/{}/{thread}/{}",
            p.id.bare_id().unwrap(),
            sent.id()
        )
    }))
}
pub async fn scheduled_backup(client: &Client, s: &mut Settings) -> Result<()> {
    if s.backup_hours == 0
        || s.disabled.contains("backup")
        || now().saturating_sub(s.last_backup) < u64::from(s.backup_hours) * 3600
    {
        return Ok(());
    }
    let mut next = s.clone();
    next.last_backup = now();
    let (bytes, count) = pack_all_from_disk(
        &next,
        Path::new(".ratko/modules"),
        Path::new(".ratko/plugin_db"),
    )?;
    let remote_name = upload_filename("all", next.last_backup);
    save(
        client,
        "backup.zip",
        &remote_name,
        caption(&next, "all", count),
        bytes,
    )
    .await?;
    s.replace(next)?;
    Ok(())
}
pub(super) fn set_period(s: &mut Settings, hours: u8) -> Result<()> {
    let mut next = s.clone();
    next.backup_hours = hours;
    next.last_backup = now();
    next.backup_prompt = None;
    s.replace(next)?;
    Ok(())
}
pub async fn run(ctx: Context<'_>) -> Reply {
    if ctx.cmd == "set_backup_period" {
        let Some(hours @ 0..=199) = ctx
            .args
            .parse::<u8>()
            .ok()
            .filter(|_| ctx.args.bytes().all(|b| b.is_ascii_digit()))
        else {
            return Ok(ctx
                .settings
                .label(
                    "heroku_backup.invalid_args",
                    "🚫 Укажи интервал в часах от 0 до 199",
                )
                .into());
        };
        set_period(ctx.settings, hours)?;
        let key = if hours == 0 {
            "heroku_backup.never"
        } else {
            "heroku_backup.saved"
        };
        let text = ctx
            .settings
            .label(key, "✅ OK")
            .replace("{prefix}", &escape(&ctx.settings.prefix.to_string()));
        return Ok(format!("<b>{text}</b>"));
    }
    let kind = ctx
        .cmd
        .strip_prefix("backup")
        .or_else(|| ctx.cmd.strip_prefix("restore"))
        .unwrap();
    let local_name = match kind {
        "db" => "settings.backup.json",
        "mods" => "mods.zip",
        _ => "backup.zip",
    };
    let path = format!(".ratko/{local_name}");
    let plugins = &mut ctx.runtime.plugins;
    if ctx.cmd.starts_with("backup") {
        let bytes = pack(kind, ctx.settings, plugins)?;
        let remote_name = upload_filename(kind, now());
        let link = save(
            ctx.client,
            local_name,
            &remote_name,
            caption(ctx.settings, kind, plugins.items.len()),
            bytes,
        )
        .await?;
        return Ok(match link {
            Some(url) => format!("✅ Резервная копия отправлена в <a href=\"{url}\">Backups</a>"),
            None => "✅ Резервная копия отправлена в Избранное".into(),
        });
    }
    if ctx.args != "confirm" {
        return Ok(format!(
            "Для замены данных: {}{} confirm в ответ на копию или без ответа для локальной копии",
            ctx.settings.prefix, ctx.cmd
        ));
    }
    let bytes = if let Some(reply) = ctx.msg.get_reply().await? {
        if !reply
            .media()
            .and_then(|m| m.size())
            .is_some_and(|n| n <= MAX_ARCHIVE)
        {
            return Ok(ctx
                .settings
                .label(
                    "heroku_backup.reply_to_file",
                    "🚫 Нужен файл резервной копии",
                )
                .into());
        }
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("restore");
        if !reply.download_media(&path).await? {
            return Err("Файл недоступен".into());
        }
        bounded(fs::File::open(path)?, MAX_ARCHIVE)?
    } else {
        bounded(fs::File::open(path)?, MAX_ARCHIVE)?
    };
    restore(kind, &bytes, ctx.settings, plugins)?;
    Ok(format!(
        "✅ Данные восстановлены. Префикс: {}",
        ctx.settings.prefix
    ))
}

#[test]
fn modules_restore_is_transactional() {
    let dir = tempfile::tempdir().unwrap();
    let mut plugins = Plugins::open(&dir.path().join("modules")).unwrap();
    let mut s: Settings =
        serde_json::from_str(r#"{"prefix":".","aliases":{},"blocked":[]}"#).unwrap();
    plugins
        .install(include_bytes!("../../plugins/hello.wasm"), &s.aliases)
        .unwrap();
    let bytes = pack("mods", &s, &plugins).unwrap();
    plugins.remove("hello").unwrap();
    restore("mods", &bytes, &mut s, &mut plugins).unwrap();
    assert!(s.external.contains("hello"));
    assert_eq!(s.defaults["Hello.greeting"], "Привет");
    s.options
        .insert("Hello.greeting".into(), "Здравствуй".into());
    assert_eq!(
        plugins.items["hello"]
            .call("hello", "Маша", &s.options)
            .unwrap(),
        "Здравствуй, Маша!"
    );
    let invalid = archive(vec![
        ("db_mods.json".into(), vec![]),
        ("oops.wasm".into(), vec![1]),
    ])
    .unwrap();
    assert!(restore("mods", &invalid, &mut s, &mut plugins).is_err());
    assert!(plugins.find("hello").is_some());
}

#[test]
fn plugin_dbs_backup_and_restore() {
    let dir = tempfile::tempdir().unwrap();
    let mut plugins = Plugins::open(&dir.path().join("modules")).unwrap();
    let s: Settings = serde_json::from_str(r#"{"prefix":".","aliases":{},"blocked":[]}"#).unwrap();
    plugins
        .install(include_bytes!("../../plugins/hello.wasm"), &s.aliases)
        .unwrap();
    let db_dir = plugins.db_dir();
    fs::create_dir_all(&db_dir).unwrap();
    fs::write(db_dir.join("hello.json"), r#"{"ns:count":42}"#).unwrap();
    fs::write(db_dir.join("BadName.json"), r#"{"ignored":true}"#).unwrap();
    fs::write(db_dir.join("bad-name.json"), r#"{"ignored":true}"#).unwrap();
    fs::write(db_dir.join("hello.json.tmp"), r#"{"ignored":true}"#).unwrap();

    // backupdb includes only valid [a-z0-9_]+.json under "plugin_dbs"
    let db_bytes = pack("db", &s, &plugins).unwrap();
    let db_json: Value = serde_json::from_slice(&db_bytes).unwrap();
    let p_dbs = db_json["plugin_dbs"].as_object().unwrap();
    assert_eq!(p_dbs.len(), 1);
    assert_eq!(p_dbs["hello"]["ns:count"], 42);

    // Legacy backup without plugin_dbs still parses cleanly
    let legacy_bytes = serde_json::to_vec(&s).unwrap();
    let (legacy_s, legacy_dbs) = parse_db_backup(&legacy_bytes).unwrap();
    assert_eq!(legacy_s.prefix, ".");
    assert!(legacy_dbs.is_empty());

    // Parse & atomically restore plugin_dbs from db backup
    fs::write(db_dir.join("hello.json"), r#"{"ns:count":0}"#).unwrap();
    let (_, parsed_dbs) = parse_db_backup(&db_bytes).unwrap();
    write_plugin_dbs(&db_dir, &parsed_dbs).unwrap();
    let restored: Value =
        serde_json::from_slice(&fs::read(db_dir.join("hello.json")).unwrap()).unwrap();
    assert_eq!(restored["ns:count"], 42);

    // backupall stores plugin_dbs/<id>.json in zip and restores it
    let all_bytes = pack("all", &s, &plugins).unwrap();
    let (_, _, all_dbs) = extract_all_backup(&all_bytes).unwrap();
    assert!(all_dbs.contains_key("hello"));
    fs::remove_file(db_dir.join("hello.json")).unwrap();
    write_plugin_dbs(&db_dir, &all_dbs).unwrap();
    let restored_all: Value =
        serde_json::from_slice(&fs::read(db_dir.join("hello.json")).unwrap()).unwrap();
    assert_eq!(restored_all["ns:count"], 42);

    // pack_all_from_disk works identically (used by scheduled_backup)
    let (disk_zip, mod_count) =
        pack_all_from_disk(&s, &dir.path().join("modules"), &db_dir).unwrap();
    assert_eq!(mod_count, 1);
    let (_, _, disk_dbs) = extract_all_backup(&disk_zip).unwrap();
    assert!(disk_dbs.contains_key("hello"));

    // Invalid plugin DB IDs are rejected in both JSON and ZIP
    let bad_json = br#"{"prefix":".","aliases":{},"blocked":[],"plugin_dbs":{"../evil":{}}}"#;
    assert!(parse_db_backup(bad_json).is_err());
    let bad_zip = archive(vec![
        ("db.json".into(), legacy_bytes),
        (
            "mods.zip".into(),
            archive(vec![("db_mods.json".into(), b"{}".to_vec())]).unwrap(),
        ),
        ("plugin_dbs/../evil.json".into(), b"{}".to_vec()),
    ])
    .unwrap();
    assert!(extract_all_backup(&bad_zip).is_err());

    // UTC timestamp formatting
    assert_eq!(utc_timestamp(0), "19700101-0000");
    assert_eq!(utc_timestamp(1_709_251_140), "20240229-2359");
    assert_eq!(upload_filename("db", 0), "ratko-db-19700101-0000.json");
    assert_eq!(upload_filename("mods", 0), "ratko-mods-19700101-0000.zip");
    assert_eq!(upload_filename("all", 0), "ratko-backup-19700101-0000.zip");
}
