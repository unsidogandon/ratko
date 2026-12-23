//! Sandboxed SQLite host adapter backed by `libsql` (`core` feature).

use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use libsql::{
    AuthAction, AuthContext, Authorization, Builder, Connection, Database, Statement,
    params::Params,
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

const MAX_OPEN_CONNS: usize = 4;
const MAX_DB_NAME_LEN: usize = 32;
const MAX_PLUGIN_ID_LEN: usize = 64;
const MAX_DB_FILE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_RESULT_ROWS: usize = 10_000;
const MAX_JSON_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
const MAX_EXECUTEMANY_ITEMS: usize = 2_000;
const MAX_BLOB_B64_LEN: usize = (MAX_DB_FILE_BYTES as usize / 3 + 1) * 4 + 16;

struct OpenConnection {
    _db: Database,
    conn: Connection,
    file_path: Option<PathBuf>,
}

impl Drop for OpenConnection {
    fn drop(&mut self) {
        let _ = self.conn.authorizer(None);
    }
}

#[derive(Default)]
pub(crate) struct SqliteStore {
    conns: BTreeMap<usize, OpenConnection>,
    next_id: usize,
}

impl SqliteStore {
    fn ensure_capacity(&self) -> Result<(), String> {
        if self.conns.len() >= MAX_OPEN_CONNS {
            return Err(format!(
                "SQLite connection limit reached: at most {MAX_OPEN_CONNS} open connections allowed"
            ));
        }
        Ok(())
    }

    fn insert(&mut self, entry: OpenConnection) -> Result<usize, String> {
        self.ensure_capacity()?;
        self.next_id = self
            .next_id
            .checked_add(1)
            .ok_or_else(|| "SQLite connection handle counter overflow".to_string())?;
        let id = self.next_id;
        self.conns.insert(id, entry);
        Ok(id)
    }

    fn get(&self, id: usize) -> Result<&OpenConnection, String> {
        self.conns
            .get(&id)
            .ok_or_else(|| format!("Unknown SQLite connection id: {id}"))
    }
}

pub(super) fn dispatch(
    store: &mut SqliteStore,
    handle: &tokio::runtime::Handle,
    db_dir: &Path,
    plugin_id: &str,
    req: &Value,
) -> Result<Value, String> {
    let action = req["action"].as_str().ok_or("Missing sqlite action")?;
    match action {
        "connect" => op_connect(store, handle, db_dir, plugin_id, req),
        "execute" => op_execute(store, handle, req),
        "executemany" => op_executemany(store, handle, req),
        "executescript" => op_executescript(store, handle, req),
        "commit" => op_commit(store, handle, req),
        "rollback" => op_rollback(store, handle, req),
        "close" => op_close(store, req),
        _ => Err(format!("Unsupported sqlite action: {action}")),
    }
}

fn req_id(req: &Value, key: &str) -> Result<usize, String> {
    let val = req
        .get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("Missing or invalid {key}"))?;
    usize::try_from(val).map_err(|_| format!("Invalid {key}"))
}

fn validate_plugin_id(plugin_id: &str) -> Result<(), String> {
    if plugin_id.is_empty()
        || plugin_id.len() > MAX_PLUGIN_ID_LEN
        || !plugin_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err("Invalid plugin_id for SQLite storage".into());
    }
    Ok(())
}

fn strip_db_ext(name: &str) -> &str {
    let bytes = name.as_bytes();
    for ext in [
        b".sqlite3".as_slice(),
        b".sqlite".as_slice(),
        b".db".as_slice(),
    ] {
        if bytes.len() > ext.len() && bytes[bytes.len() - ext.len()..].eq_ignore_ascii_case(ext) {
            return &name[..bytes.len() - ext.len()];
        }
    }
    name
}

fn normalize_db_name(raw: &str) -> String {
    let base = raw
        .rsplit(['/', '\\'])
        .find(|seg| !seg.is_empty())
        .unwrap_or("");
    let stem = strip_db_ext(base);
    let cleaned: String = stem
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .take(MAX_DB_NAME_LEN)
        .collect();
    if cleaned.is_empty() {
        "default".to_owned()
    } else {
        cleaned
    }
}

fn resolve_db_path(
    db_dir: &Path,
    plugin_id: &str,
    raw_path: &str,
) -> Result<Option<PathBuf>, String> {
    if raw_path.bytes().any(|b| b == 0) {
        return Err("Invalid SQLite path: contains NUL byte".into());
    }
    let trimmed = raw_path.trim();
    if trimmed.is_empty() || trimmed == ":memory:" {
        return Ok(None);
    }
    validate_plugin_id(plugin_id)?;
    if db_dir.as_os_str().is_empty() {
        return Err("SQLite database directory is not configured".into());
    }
    let name = normalize_db_name(trimmed);
    let filename = format!("{plugin_id}__{name}.sqlite");
    let path = db_dir.join(&filename);
    if path.parent() != Some(db_dir) {
        return Err("Resolved SQLite path escaped database directory".into());
    }
    Ok(Some(path))
}

fn companion_path(path: &Path, suffix: &str) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

fn inspect_file_len(path: &Path) -> Result<u64, String> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if !meta.file_type().is_file() {
                return Err("SQLite database path must be a regular file".into());
            }
            Ok(meta.len())
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(0),
        Err(e) => Err(format!("Failed to inspect SQLite database file: {e}")),
    }
}

fn check_db_file_size(path: &Path) -> Result<(), String> {
    let main_len = inspect_file_len(path)?;
    let wal_len = inspect_file_len(&companion_path(path, "-wal"))?;
    let total = main_len.saturating_add(wal_len);
    if total > MAX_DB_FILE_BYTES {
        return Err(format!(
            "SQLite database size ({total} bytes) exceeds 16 MiB limit ({MAX_DB_FILE_BYTES} bytes)"
        ));
    }
    Ok(())
}

fn sqlite_authorizer(ctx: &AuthContext<'_>) -> Authorization {
    match ctx.action {
        AuthAction::Attach { .. } | AuthAction::Detach { .. } => Authorization::Deny,
        AuthAction::Function { function_name }
            if function_name.eq_ignore_ascii_case("load_extension") =>
        {
            Authorization::Deny
        }
        AuthAction::Pragma {
            pragma_name,
            pragma_value,
        } => {
            if pragma_name.eq_ignore_ascii_case("temp_store_directory")
                || pragma_name.eq_ignore_ascii_case("data_store_directory")
            {
                return Authorization::Deny;
            }
            if pragma_value.is_some()
                && (pragma_name.eq_ignore_ascii_case("max_page_count")
                    || pragma_name.eq_ignore_ascii_case("page_size")
                    || pragma_name.eq_ignore_ascii_case("writable_schema"))
            {
                return Authorization::Deny;
            }
            Authorization::Allow
        }
        _ => Authorization::Allow,
    }
}

fn peek_next_non_ws_comment(bytes: &[u8], mut i: usize) -> Option<u8> {
    let len = bytes.len();
    while i < len {
        if bytes[i].is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if bytes[i] == b'-' && i + 1 < len && bytes[i + 1] == b'-' {
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if bytes[i] == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(len);
            continue;
        }
        return Some(bytes[i]);
    }
    None
}

/// Validates SQL against forbidden directives outside string literals and comments.
/// Returns `Ok(true)` if the SQL contains at least one non-comment token, or `Ok(false)`
/// if it is empty / whitespace / comments only.
fn validate_sql(sql: &str) -> Result<bool, String> {
    if sql.bytes().any(|b| b == 0) {
        return Err("SQL must not contain NUL bytes".into());
    }
    let bytes = sql.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut has_tokens = false;
    let mut at_stmt_start = true;
    let mut in_vacuum_stmt = false;
    let mut prev_word: Option<String> = None;

    while i < len {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        // Line comment: -- ... \n
        if b == b'-' && i + 1 < len && bytes[i + 1] == b'-' {
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        // Block comment: /* ... */
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(len);
            continue;
        }
        // Single-quoted string literal: '...' (with '' escape)
        if b == b'\'' {
            has_tokens = true;
            at_stmt_start = false;
            prev_word = None;
            i += 1;
            while i < len {
                if bytes[i] == b'\'' {
                    if i + 1 < len && bytes[i + 1] == b'\'' {
                        i += 2;
                    } else {
                        i += 1;
                        break;
                    }
                } else {
                    i += 1;
                }
            }
            continue;
        }
        // Double-quoted or backtick-quoted identifier
        if b == b'"' || b == b'`' {
            let quote = b;
            has_tokens = true;
            at_stmt_start = false;
            prev_word = None;
            i += 1;
            let mut ident = Vec::new();
            while i < len {
                if bytes[i] == quote {
                    if i + 1 < len && bytes[i + 1] == quote {
                        ident.push(quote);
                        i += 2;
                    } else {
                        i += 1;
                        break;
                    }
                } else {
                    ident.push(bytes[i]);
                    i += 1;
                }
            }
            if ident.eq_ignore_ascii_case(b"load_extension")
                && peek_next_non_ws_comment(bytes, i) == Some(b'(')
            {
                return Err("Forbidden SQL directive: LOAD_EXTENSION is not allowed".into());
            }
            continue;
        }
        // Bracket-quoted identifier: [...]
        if b == b'[' {
            has_tokens = true;
            at_stmt_start = false;
            prev_word = None;
            i += 1;
            let start = i;
            while i < len && bytes[i] != b']' {
                i += 1;
            }
            let ident = &bytes[start..i];
            if i < len && bytes[i] == b']' {
                i += 1;
            }
            if ident.eq_ignore_ascii_case(b"load_extension")
                && peek_next_non_ws_comment(bytes, i) == Some(b'(')
            {
                return Err("Forbidden SQL directive: LOAD_EXTENSION is not allowed".into());
            }
            continue;
        }
        // Statement separator
        if b == b';' {
            has_tokens = true;
            at_stmt_start = true;
            in_vacuum_stmt = false;
            prev_word = None;
            i += 1;
            continue;
        }
        // Bare keyword / identifier
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let word = &sql[start..i];
            // Blob literal prefix: X'...' or x'...'
            if (word == "x" || word == "X") && i < len && bytes[i] == b'\'' {
                has_tokens = true;
                at_stmt_start = false;
                prev_word = None;
                continue;
            }
            has_tokens = true;
            let lower = word.to_ascii_lowercase();
            if lower == "load_extension" {
                return Err("Forbidden SQL directive: LOAD_EXTENSION is not allowed".into());
            }
            if at_stmt_start && lower == "attach" {
                return Err("Forbidden SQL directive: ATTACH DATABASE is not allowed".into());
            }
            if at_stmt_start && lower == "detach" {
                return Err("Forbidden SQL directive: DETACH DATABASE is not allowed".into());
            }
            if prev_word.as_deref() == Some("attach") && lower == "database" {
                return Err("Forbidden SQL directive: ATTACH DATABASE is not allowed".into());
            }
            if in_vacuum_stmt && lower == "into" {
                return Err("Forbidden SQL directive: VACUUM INTO is not allowed".into());
            }
            if at_stmt_start && lower == "vacuum" {
                in_vacuum_stmt = true;
            }
            let keep_start = at_stmt_start
                && (lower == "explain"
                    || (lower == "query" && prev_word.as_deref() == Some("explain"))
                    || (lower == "plan" && prev_word.as_deref() == Some("query")));
            at_stmt_start = keep_start;
            prev_word = Some(lower);
            continue;
        }
        has_tokens = true;
        at_stmt_start = false;
        prev_word = None;
        i += 1;
    }

    Ok(has_tokens)
}

fn json_to_libsql_value(val: &Value) -> Result<libsql::Value, String> {
    match val {
        Value::Null => Ok(libsql::Value::Null),
        Value::Bool(b) => Ok(libsql::Value::Integer(if *b { 1 } else { 0 })),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Ok(libsql::Value::Integer(i))
            } else if let Some(u) = n.as_u64() {
                let i = i64::try_from(u)
                    .map_err(|_| "Integer parameter exceeds signed 64-bit range".to_string())?;
                Ok(libsql::Value::Integer(i))
            } else if let Some(f) = n.as_f64() {
                if !f.is_finite() {
                    return Err("Non-finite float parameter".into());
                }
                Ok(libsql::Value::Real(f))
            } else {
                Err("Unsupported numeric parameter".into())
            }
        }
        Value::String(s) => Ok(libsql::Value::Text(s.clone())),
        Value::Object(obj) => {
            if obj.len() == 1
                && let Some(Value::String(b64)) = obj.get("_bytes_b64")
            {
                if b64.len() > MAX_BLOB_B64_LEN {
                    return Err("Blob parameter exceeds 16 MiB limit".into());
                }
                let bytes = B64
                    .decode(b64)
                    .map_err(|e| format!("Invalid base64 in _bytes_b64: {e}"))?;
                if bytes.len() as u64 > MAX_DB_FILE_BYTES {
                    return Err("Blob parameter exceeds 16 MiB limit".into());
                }
                Ok(libsql::Value::Blob(bytes))
            } else {
                Err(
                    "Unsupported object parameter (expected {\"_bytes_b64\": \"...\"} for blob)"
                        .into(),
                )
            }
        }
        Value::Array(_) => Err("Unsupported array parameter value".into()),
    }
}

/// Converts a `libsql::Value` into JSON and returns a strict lower bound on its serialized byte length.
fn libsql_to_json_value(val: libsql::Value) -> (Value, usize) {
    match val {
        libsql::Value::Null => (Value::Null, 4),
        libsql::Value::Integer(i) => (json!(i), 1),
        libsql::Value::Real(f) => {
            let v = serde_json::Number::from_f64(f)
                .map(Value::Number)
                .unwrap_or(Value::Null);
            (v, 1)
        }
        libsql::Value::Text(s) => {
            let min_len = s.len().saturating_add(2);
            (Value::String(s), min_len)
        }
        libsql::Value::Blob(b) => {
            let b64 = B64.encode(&b);
            let exact_len = b64.len().saturating_add(17);
            (json!({ "_bytes_b64": b64 }), exact_len)
        }
    }
}

fn build_params_for_stmt(stmt: &Statement, raw_params: Option<&Value>) -> Result<Params, String> {
    let param_count = stmt.parameter_count();
    match raw_params {
        None | Some(Value::Null) => {
            if param_count > 0 {
                return Err(format!(
                    "Incorrect number of parameters: expected {param_count}, got 0"
                ));
            }
            Ok(Params::None)
        }
        Some(Value::Array(arr)) => {
            if arr.len() != param_count {
                return Err(format!(
                    "Incorrect number of positional parameters: expected {param_count}, got {}",
                    arr.len()
                ));
            }
            if arr.is_empty() {
                return Ok(Params::None);
            }
            let mut vals = Vec::with_capacity(arr.len());
            for item in arr {
                vals.push(json_to_libsql_value(item)?);
            }
            Ok(Params::Positional(vals))
        }
        Some(Value::Object(map)) => {
            if param_count == 0 {
                return Ok(Params::None);
            }
            let mut named = Vec::with_capacity(param_count);
            for idx in 1..=param_count {
                let Some(pname) = stmt.parameter_name(idx as i32) else {
                    return Err(
                        "Cannot bind positional '?' parameter using named parameter object".into(),
                    );
                };
                if pname.starts_with('?') {
                    return Err(format!(
                        "Cannot bind positional parameter '{pname}' using named parameter object"
                    ));
                }
                let val = map
                    .get(pname)
                    .or_else(|| {
                        pname
                            .strip_prefix([':', '@', '$'])
                            .and_then(|bare| map.get(bare))
                    })
                    .ok_or_else(|| format!("Missing named parameter: {pname}"))?;
                named.push((pname.to_owned(), json_to_libsql_value(val)?));
            }
            Ok(Params::Named(named))
        }
        Some(_) => Err("Invalid params: expected JSON array, object, or null".into()),
    }
}

struct JsonSizeLimitWriter {
    written: usize,
    limit: usize,
}

impl Write for JsonSizeLimitWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.written = self.written.saturating_add(buf.len());
        if self.written > self.limit {
            return Err(io::Error::other("JSON response size limit exceeded"));
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn check_json_response_size(val: &Value) -> Result<(), String> {
    let mut writer = JsonSizeLimitWriter {
        written: 0,
        limit: MAX_JSON_RESPONSE_BYTES,
    };
    serde_json::to_writer(&mut writer, val).map_err(|_| {
        format!("SQLite query response exceeds 2 MiB JSON limit ({MAX_JSON_RESPONSE_BYTES} bytes)")
    })
}

async fn configure_page_limit(conn: &Connection) -> Result<(), String> {
    let page_size: u64 = {
        let mut rows = conn
            .query("PRAGMA page_size", ())
            .await
            .map_err(|e| format!("Failed to read SQLite page_size: {e}"))?;
        match rows
            .next()
            .await
            .map_err(|e| format!("Failed to read SQLite page_size: {e}"))?
        {
            Some(row) => match row.get_value(0) {
                Ok(libsql::Value::Integer(n)) if n >= 512 => n as u64,
                _ => 4096,
            },
            None => 4096,
        }
    };
    let max_pages = (MAX_DB_FILE_BYTES / page_size).max(1);
    let mut rows = conn
        .query(&format!("PRAGMA max_page_count = {max_pages}"), ())
        .await
        .map_err(|e| format!("Failed to set SQLite max_page_count: {e}"))?;
    while rows
        .next()
        .await
        .map_err(|e| format!("Failed to set SQLite max_page_count: {e}"))?
        .is_some()
    {}
    Ok(())
}

fn op_connect(
    store: &mut SqliteStore,
    handle: &tokio::runtime::Handle,
    db_dir: &Path,
    plugin_id: &str,
    req: &Value,
) -> Result<Value, String> {
    store.ensure_capacity()?;
    let raw_path = match req.get("path") {
        None | Some(Value::Null) => ":memory:",
        Some(Value::String(s)) => s.as_str(),
        Some(_) => return Err("Invalid path: expected string".into()),
    };
    let file_path = resolve_db_path(db_dir, plugin_id, raw_path)?;
    if let Some(ref path) = file_path {
        fs::create_dir_all(db_dir)
            .map_err(|e| format!("Failed to create SQLite database directory: {e}"))?;
        check_db_file_size(path)?;
    }

    let target = file_path
        .as_deref()
        .unwrap_or_else(|| Path::new(":memory:"))
        .to_path_buf();

    let (db, conn) = handle.block_on(async move {
        let db = Builder::new_local(&target)
            .build()
            .await
            .map_err(|e| format!("Failed to open SQLite database: {e}"))?;
        let conn = db
            .connect()
            .map_err(|e| format!("Failed to connect to SQLite database: {e}"))?;
        conn.load_extension_disable()
            .map_err(|e| format!("Failed to disable SQLite extensions: {e}"))?;
        conn.busy_timeout(Duration::from_secs(5))
            .map_err(|e| format!("Failed to set SQLite busy timeout: {e}"))?;
        configure_page_limit(&conn).await?;
        Ok::<_, String>((db, conn))
    })?;

    conn.authorizer(Some(Arc::new(sqlite_authorizer)))
        .map_err(|e| format!("Failed to install SQLite authorizer: {e}"))?;

    let id = store.insert(OpenConnection {
        _db: db,
        conn,
        file_path,
    })?;
    Ok(json!({ "id": id }))
}

fn op_execute(
    store: &mut SqliteStore,
    handle: &tokio::runtime::Handle,
    req: &Value,
) -> Result<Value, String> {
    let id = req_id(req, "id")?;
    let sql = req["sql"].as_str().ok_or("Missing sql")?;
    let has_tokens = validate_sql(sql)?;
    let entry = store.get(id)?;
    let conn = entry.conn.clone();
    let file_path = entry.file_path.clone();

    if !has_tokens {
        return Ok(json!({
            "columns": [],
            "rows": [],
            "rowcount": 0,
            "lastrowid": conn.last_insert_rowid(),
        }));
    }

    let raw_params = req.get("params");
    let resp = handle.block_on(async {
        let stmt = conn
            .prepare(sql)
            .await
            .map_err(|e| format!("SQLite prepare failed: {e}"))?;
        let params = build_params_for_stmt(&stmt, raw_params)?;
        let before_total = conn.total_changes();

        if stmt.column_count() > 0 {
            let (columns, result_rows) = {
                let mut rows = stmt
                    .query(params)
                    .await
                    .map_err(|e| format!("SQLite query failed: {e}"))?;
                let col_count = usize::try_from(rows.column_count()).unwrap_or(0);
                let mut result_rows: Vec<Value> = Vec::new();
                let mut min_bytes: usize = 32;

                while let Some(row) = rows
                    .next()
                    .await
                    .map_err(|e| format!("SQLite query failed: {e}"))?
                {
                    if result_rows.len() >= MAX_RESULT_ROWS {
                        return Err(format!(
                            "SQLite query result exceeds maximum of {MAX_RESULT_ROWS} rows"
                        ));
                    }
                    let mut out_row = Vec::with_capacity(col_count);
                    min_bytes = min_bytes
                        .saturating_add(2)
                        .saturating_add(col_count.saturating_sub(1));
                    for idx in 0..col_count {
                        let val = row
                            .get_value(idx as i32)
                            .map_err(|e| format!("Failed to read SQLite column {idx}: {e}"))?;
                        let (jval, item_min) = libsql_to_json_value(val);
                        min_bytes = min_bytes.saturating_add(item_min);
                        if min_bytes > MAX_JSON_RESPONSE_BYTES {
                            return Err(format!(
                                "SQLite query response exceeds 2 MiB JSON limit ({MAX_JSON_RESPONSE_BYTES} bytes)"
                            ));
                        }
                        out_row.push(jval);
                    }
                    result_rows.push(Value::Array(out_row));
                }

                let mut columns = Vec::with_capacity(col_count);
                for idx in 0..col_count {
                    columns.push(rows.column_name(idx as i32).unwrap_or("").to_owned());
                }
                (columns, result_rows)
            };

            let after_total = conn.total_changes();
            let rowcount: i64 = if after_total > before_total {
                i64::try_from(conn.changes()).unwrap_or(i64::MAX)
            } else {
                -1
            };
            let lastrowid = conn.last_insert_rowid();
            let resp = json!({
                "columns": columns,
                "rows": result_rows,
                "rowcount": rowcount,
                "lastrowid": lastrowid,
            });
            check_json_response_size(&resp)?;
            Ok(resp)
        } else {
            let changed = stmt
                .execute(params)
                .await
                .map_err(|e| format!("SQLite execute failed: {e}"))?;
            let after_total = conn.total_changes();
            let rowcount = if after_total > before_total {
                changed as u64
            } else {
                0
            };
            let lastrowid = conn.last_insert_rowid();
            Ok(json!({
                "columns": [],
                "rows": [],
                "rowcount": rowcount,
                "lastrowid": lastrowid,
            }))
        }
    })?;

    if let Some(ref path) = file_path {
        check_db_file_size(path)?;
    }
    Ok(resp)
}

fn op_executemany(
    store: &mut SqliteStore,
    handle: &tokio::runtime::Handle,
    req: &Value,
) -> Result<Value, String> {
    let id = req_id(req, "id")?;
    let sql = req["sql"].as_str().ok_or("Missing sql")?;
    let params_list = req
        .get("params_list")
        .and_then(Value::as_array)
        .ok_or("Missing or invalid params_list")?;
    if params_list.len() > MAX_EXECUTEMANY_ITEMS {
        return Err(format!(
            "executemany exceeds maximum of {MAX_EXECUTEMANY_ITEMS} parameter sets"
        ));
    }
    let has_tokens = validate_sql(sql)?;
    let entry = store.get(id)?;
    let conn = entry.conn.clone();
    let file_path = entry.file_path.clone();

    if !has_tokens {
        return Ok(json!({ "rowcount": 0 }));
    }

    let total = handle.block_on(async {
        let stmt = conn
            .prepare(sql)
            .await
            .map_err(|e| format!("SQLite prepare failed: {e}"))?;
        if stmt.column_count() > 0 {
            return Err("executemany does not support statements that return rows".into());
        }
        let mut total: u64 = 0;
        for item in params_list {
            let params = build_params_for_stmt(&stmt, Some(item))?;
            stmt.reset();
            let before_total = conn.total_changes();
            let changed = stmt
                .execute(params)
                .await
                .map_err(|e| format!("SQLite executemany failed: {e}"))?;
            stmt.reset();
            let after_total = conn.total_changes();
            if after_total > before_total {
                total = total.saturating_add(changed as u64);
            }
        }
        Ok::<_, String>(total)
    })?;

    if let Some(ref path) = file_path {
        check_db_file_size(path)?;
    }
    Ok(json!({ "rowcount": total }))
}

fn op_executescript(
    store: &mut SqliteStore,
    handle: &tokio::runtime::Handle,
    req: &Value,
) -> Result<Value, String> {
    let id = req_id(req, "id")?;
    let script = req["script"].as_str().ok_or("Missing script")?;
    let has_tokens = validate_sql(script)?;
    let entry = store.get(id)?;
    let conn = entry.conn.clone();
    let file_path = entry.file_path.clone();

    if has_tokens {
        handle.block_on(async {
            conn.execute_batch(script)
                .await
                .map_err(|e| format!("SQLite executescript failed: {e}"))?;
            Ok::<_, String>(())
        })?;
    }

    if let Some(ref path) = file_path {
        check_db_file_size(path)?;
    }
    Ok(json!({ "ok": true }))
}

fn op_commit(
    store: &mut SqliteStore,
    handle: &tokio::runtime::Handle,
    req: &Value,
) -> Result<Value, String> {
    let id = req_id(req, "id")?;
    let entry = store.get(id)?;
    let conn = entry.conn.clone();
    let file_path = entry.file_path.clone();

    if !conn.is_autocommit() {
        handle.block_on(async {
            if let Err(e) = conn.execute("COMMIT", ()).await {
                let msg = e.to_string();
                if !msg
                    .to_ascii_lowercase()
                    .contains("no transaction is active")
                {
                    return Err(format!("SQLite commit failed: {msg}"));
                }
            }
            Ok::<_, String>(())
        })?;
    }

    if let Some(ref path) = file_path {
        check_db_file_size(path)?;
    }
    Ok(json!({ "ok": true }))
}

fn op_rollback(
    store: &mut SqliteStore,
    handle: &tokio::runtime::Handle,
    req: &Value,
) -> Result<Value, String> {
    let id = req_id(req, "id")?;
    let entry = store.get(id)?;
    let conn = entry.conn.clone();

    if !conn.is_autocommit() {
        handle.block_on(async {
            if let Err(e) = conn.execute("ROLLBACK", ()).await {
                let msg = e.to_string();
                if !msg
                    .to_ascii_lowercase()
                    .contains("no transaction is active")
                {
                    return Err(format!("SQLite rollback failed: {msg}"));
                }
            }
            Ok::<_, String>(())
        })?;
    }

    Ok(json!({ "ok": true }))
}

fn op_close(store: &mut SqliteStore, req: &Value) -> Result<Value, String> {
    let id = req_id(req, "id")?;
    let closed = store.conns.remove(&id).is_some();
    Ok(json!({ "ok": true, "closed": closed }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    }

    fn call(
        store: &mut SqliteStore,
        rt: &tokio::runtime::Runtime,
        db_dir: &Path,
        plugin_id: &str,
        req: Value,
    ) -> Result<Value, String> {
        dispatch(store, rt.handle(), db_dir, plugin_id, &req)
    }

    #[test]
    fn sqlite_store_is_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<SqliteStore>();
    }

    #[test]
    fn create_table_insert_select_positional_and_named() {
        let rt = test_runtime();
        let dir = tempfile::tempdir().unwrap();
        let mut store = SqliteStore::default();

        let id = call(
            &mut store,
            &rt,
            dir.path(),
            "test_mod",
            json!({"action": "connect"}),
        )
        .unwrap()["id"]
            .as_u64()
            .unwrap();

        call(
            &mut store,
            &rt,
            dir.path(),
            "test_mod",
            json!({
                "action": "execute",
                "id": id,
                "sql": "CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT, score REAL, active INTEGER, note TEXT)"
            }),
        )
        .unwrap();

        let ins1 = call(
            &mut store,
            &rt,
            dir.path(),
            "test_mod",
            json!({
                "action": "execute",
                "id": id,
                "sql": "INSERT INTO users (name, score, active, note) VALUES (?, ?, ?, ?)",
                "params": ["Alice", 9.5, true, null]
            }),
        )
        .unwrap();
        assert_eq!(ins1["rowcount"], 1);
        assert_eq!(ins1["lastrowid"], 1);

        // Named parameters with bare keys for :name, @score, $active, :note
        let ins2 = call(
            &mut store,
            &rt,
            dir.path(),
            "test_mod",
            json!({
                "action": "execute",
                "id": id,
                "sql": "INSERT INTO users (name, score, active, note) VALUES (:name, @score, $active, :note)",
                "params": {
                    "name": "Bob",
                    "score": 7.25,
                    "active": false,
                    "note": "hello",
                    "unused": 123
                }
            }),
        )
        .unwrap();
        assert_eq!(ins2["rowcount"], 1);
        assert_eq!(ins2["lastrowid"], 2);

        // Named parameters with explicit prefixes and RETURNING
        let ins3 = call(
            &mut store,
            &rt,
            dir.path(),
            "test_mod",
            json!({
                "action": "execute",
                "id": id,
                "sql": "INSERT INTO users (name, score, active, note) VALUES (:n, @s, $a, :t) RETURNING id, name",
                "params": {":n": "Carol", "@s": 10.0, "$a": true, ":t": "ret"}
            }),
        )
        .unwrap();
        assert_eq!(ins3["columns"], json!(["id", "name"]));
        assert_eq!(ins3["rows"], json!([[3, "Carol"]]));
        assert_eq!(ins3["rowcount"], 1);
        assert_eq!(ins3["lastrowid"], 3);

        // SELECT with positional parameter
        let sel = call(
            &mut store,
            &rt,
            dir.path(),
            "test_mod",
            json!({
                "action": "execute",
                "id": id,
                "sql": "SELECT id, name, score, active, note FROM users WHERE id <= ? ORDER BY id",
                "params": [2]
            }),
        )
        .unwrap();
        assert_eq!(
            sel["columns"],
            json!(["id", "name", "score", "active", "note"])
        );
        assert_eq!(
            sel["rows"],
            json!([[1, "Alice", 9.5, 1, null], [2, "Bob", 7.25, 0, "hello"]])
        );
        assert_eq!(sel["rowcount"], -1);

        // PRAGMA query returning rows
        let pragma = call(
            &mut store,
            &rt,
            dir.path(),
            "test_mod",
            json!({
                "action": "execute",
                "id": id,
                "sql": "PRAGMA table_info(users)"
            }),
        )
        .unwrap();
        assert_eq!(pragma["rows"].as_array().unwrap().len(), 5);

        // Missing named parameter must fail
        assert!(
            call(
                &mut store,
                &rt,
                dir.path(),
                "test_mod",
                json!({
                    "action": "execute",
                    "id": id,
                    "sql": "SELECT * FROM users WHERE name = :missing",
                    "params": {"other": "Alice"}
                }),
            )
            .is_err()
        );

        // Empty / comment-only SQL is a safe no-op
        let noop = call(
            &mut store,
            &rt,
            dir.path(),
            "test_mod",
            json!({
                "action": "execute",
                "id": id,
                "sql": "  -- just a comment\n /* nothing here */ "
            }),
        )
        .unwrap();
        assert_eq!(noop["rowcount"], 0);

        // Wrong positional param count must fail
        assert!(
            call(
                &mut store,
                &rt,
                dir.path(),
                "test_mod",
                json!({
                    "action": "execute",
                    "id": id,
                    "sql": "SELECT * FROM users WHERE id = ? AND name = ?",
                    "params": [1]
                }),
            )
            .is_err()
        );
    }

    #[test]
    fn blob_roundtrip() {
        let rt = test_runtime();
        let dir = tempfile::tempdir().unwrap();
        let mut store = SqliteStore::default();

        let id = call(
            &mut store,
            &rt,
            dir.path(),
            "test_mod",
            json!({"action": "connect", "path": ":memory:"}),
        )
        .unwrap()["id"]
            .as_u64()
            .unwrap();

        call(
            &mut store,
            &rt,
            dir.path(),
            "test_mod",
            json!({
                "action": "execute",
                "id": id,
                "sql": "CREATE TABLE blobs (id INTEGER PRIMARY KEY, data BLOB)"
            }),
        )
        .unwrap();

        let raw_bytes: Vec<u8> = vec![0x00, 0x01, 0xfe, 0xff, 0x42, 0x00, 0x99];
        let encoded = B64.encode(&raw_bytes);

        call(
            &mut store,
            &rt,
            dir.path(),
            "test_mod",
            json!({
                "action": "execute",
                "id": id,
                "sql": "INSERT INTO blobs (data) VALUES (?)",
                "params": [{"_bytes_b64": encoded}]
            }),
        )
        .unwrap();

        // Empty blob
        call(
            &mut store,
            &rt,
            dir.path(),
            "test_mod",
            json!({
                "action": "execute",
                "id": id,
                "sql": "INSERT INTO blobs (data) VALUES (:d)",
                "params": {"d": {"_bytes_b64": ""}}
            }),
        )
        .unwrap();

        let sel = call(
            &mut store,
            &rt,
            dir.path(),
            "test_mod",
            json!({
                "action": "execute",
                "id": id,
                "sql": "SELECT id, data FROM blobs ORDER BY id"
            }),
        )
        .unwrap();
        let rows = sel["rows"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        let decoded = B64
            .decode(rows[0][1]["_bytes_b64"].as_str().unwrap())
            .unwrap();
        assert_eq!(decoded, raw_bytes);
        assert_eq!(rows[1][1]["_bytes_b64"], "");

        // Invalid base64 must error
        assert!(
            call(
                &mut store,
                &rt,
                dir.path(),
                "test_mod",
                json!({
                    "action": "execute",
                    "id": id,
                    "sql": "INSERT INTO blobs (data) VALUES (?)",
                    "params": [{"_bytes_b64": "!!!not-base64!!!"}]
                }),
            )
            .is_err()
        );
    }

    #[test]
    fn executemany_and_limit() {
        let rt = test_runtime();
        let dir = tempfile::tempdir().unwrap();
        let mut store = SqliteStore::default();

        let id = call(
            &mut store,
            &rt,
            dir.path(),
            "test_mod",
            json!({"action": "connect"}),
        )
        .unwrap()["id"]
            .as_u64()
            .unwrap();

        call(
            &mut store,
            &rt,
            dir.path(),
            "test_mod",
            json!({
                "action": "execute",
                "id": id,
                "sql": "CREATE TABLE items (k TEXT, v INTEGER)"
            }),
        )
        .unwrap();

        let res = call(
            &mut store,
            &rt,
            dir.path(),
            "test_mod",
            json!({
                "action": "executemany",
                "id": id,
                "sql": "INSERT INTO items (k, v) VALUES (?, ?)",
                "params_list": [["a", 1], ["b", null], ["c", 3]]
            }),
        )
        .unwrap();
        assert_eq!(res["rowcount"], 3);

        let res_named = call(
            &mut store,
            &rt,
            dir.path(),
            "test_mod",
            json!({
                "action": "executemany",
                "id": id,
                "sql": "INSERT INTO items (k, v) VALUES (:k, :v)",
                "params_list": [{"k": "d", "v": 4}, {"k": "e", "v": 5}]
            }),
        )
        .unwrap();
        assert_eq!(res_named["rowcount"], 2);

        let sel = call(
            &mut store,
            &rt,
            dir.path(),
            "test_mod",
            json!({
                "action": "execute",
                "id": id,
                "sql": "SELECT k, v FROM items ORDER BY rowid"
            }),
        )
        .unwrap();
        assert_eq!(
            sel["rows"],
            json!([["a", 1], ["b", null], ["c", 3], ["d", 4], ["e", 5]])
        );

        // Exceeding 2000 items must fail
        let too_many: Vec<Value> = (0..2001).map(|i| json!([format!("k{i}"), i])).collect();
        assert!(
            call(
                &mut store,
                &rt,
                dir.path(),
                "test_mod",
                json!({
                    "action": "executemany",
                    "id": id,
                    "sql": "INSERT INTO items (k, v) VALUES (?, ?)",
                    "params_list": too_many
                }),
            )
            .is_err()
        );
    }

    #[test]
    fn executescript_commit_and_rollback() {
        let rt = test_runtime();
        let dir = tempfile::tempdir().unwrap();
        let mut store = SqliteStore::default();

        let id = call(
            &mut store,
            &rt,
            dir.path(),
            "test_mod",
            json!({"action": "connect"}),
        )
        .unwrap()["id"]
            .as_u64()
            .unwrap();

        let script_res = call(
            &mut store,
            &rt,
            dir.path(),
            "test_mod",
            json!({
                "action": "executescript",
                "id": id,
                "script": "
                    CREATE TABLE kv (k TEXT PRIMARY KEY, v TEXT);
                    INSERT INTO kv VALUES ('one', '1');
                    INSERT INTO kv VALUES ('two', '2');
                "
            }),
        )
        .unwrap();
        assert_eq!(script_res["ok"], true);

        // Commit/rollback outside transaction must succeed safely
        assert_eq!(
            call(
                &mut store,
                &rt,
                dir.path(),
                "test_mod",
                json!({"action": "commit", "id": id})
            )
            .unwrap()["ok"],
            true
        );
        assert_eq!(
            call(
                &mut store,
                &rt,
                dir.path(),
                "test_mod",
                json!({"action": "rollback", "id": id})
            )
            .unwrap()["ok"],
            true
        );

        // Explicit transaction + rollback
        call(
            &mut store,
            &rt,
            dir.path(),
            "test_mod",
            json!({"action": "execute", "id": id, "sql": "BEGIN"}),
        )
        .unwrap();
        call(
            &mut store,
            &rt,
            dir.path(),
            "test_mod",
            json!({"action": "execute", "id": id, "sql": "INSERT INTO kv VALUES ('three', '3')"}),
        )
        .unwrap();
        call(
            &mut store,
            &rt,
            dir.path(),
            "test_mod",
            json!({"action": "rollback", "id": id}),
        )
        .unwrap();

        // Explicit transaction + commit
        call(
            &mut store,
            &rt,
            dir.path(),
            "test_mod",
            json!({"action": "execute", "id": id, "sql": "BEGIN"}),
        )
        .unwrap();
        call(
            &mut store,
            &rt,
            dir.path(),
            "test_mod",
            json!({"action": "execute", "id": id, "sql": "INSERT INTO kv VALUES ('four', '4')"}),
        )
        .unwrap();
        call(
            &mut store,
            &rt,
            dir.path(),
            "test_mod",
            json!({"action": "commit", "id": id}),
        )
        .unwrap();

        let sel = call(
            &mut store,
            &rt,
            dir.path(),
            "test_mod",
            json!({"action": "execute", "id": id, "sql": "SELECT k FROM kv ORDER BY k"}),
        )
        .unwrap();
        assert_eq!(sel["rows"], json!([["four"], ["one"], ["two"]]));
    }

    #[test]
    fn path_isolation_prevents_traversal() {
        let rt = test_runtime();
        let dir = tempfile::tempdir().unwrap();
        let db_dir = dir.path().join("dbs");
        let mut store = SqliteStore::default();

        for (raw, expected_file) in [
            ("../../etc/passwd", "plug_a__passwd.sqlite"),
            (
                "/home/user/.ratko/account.session",
                "plug_a__accountsession.sqlite",
            ),
            ("..\\..\\secret\\my-db_1.sqlite", "plug_a__my-db_1.sqlite"),
            ("nested/dir/notes.db", "plug_a__notes.sqlite"),
            ("../../../", "plug_a__default.sqlite"),
            (
                "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.sqlite",
                "plug_a__aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.sqlite",
            ),
        ] {
            let resolved = resolve_db_path(&db_dir, "plug_a", raw).unwrap().unwrap();
            assert_eq!(resolved.parent(), Some(db_dir.as_path()), "raw={raw}");
            assert_eq!(
                resolved.file_name().unwrap().to_str().unwrap(),
                expected_file,
                "raw={raw}"
            );
        }

        // Empty and :memory: resolve to None
        assert!(resolve_db_path(&db_dir, "plug_a", "").unwrap().is_none());
        assert!(
            resolve_db_path(&db_dir, "plug_a", ":memory:")
                .unwrap()
                .is_none()
        );

        // Non-ASCII names strip extension safely without UTF-8 boundary panics
        let unicode_resolved = resolve_db_path(&db_dir, "plug_a", "база.db")
            .unwrap()
            .unwrap();
        assert_eq!(
            unicode_resolved.file_name().unwrap().to_str().unwrap(),
            "plug_a__default.sqlite"
        );

        // Invalid plugin_id rejected
        assert!(resolve_db_path(&db_dir, "../evil", "app.db").is_err());
        assert!(resolve_db_path(&db_dir, "", "app.db").is_err());

        // End-to-end connect with traversal path creates file strictly inside db_dir and persists
        let id = call(
            &mut store,
            &rt,
            &db_dir,
            "plug_a",
            json!({"action": "connect", "path": "../../etc/passwd"}),
        )
        .unwrap()["id"]
            .as_u64()
            .unwrap();

        call(
            &mut store,
            &rt,
            &db_dir,
            "plug_a",
            json!({
                "action": "executescript",
                "id": id,
                "script": "CREATE TABLE t (x TEXT); INSERT INTO t VALUES ('safe');"
            }),
        )
        .unwrap();
        call(
            &mut store,
            &rt,
            &db_dir,
            "plug_a",
            json!({"action": "close", "id": id}),
        )
        .unwrap();

        let expected = db_dir.join("plug_a__passwd.sqlite");
        assert!(expected.is_file());

        // Re-open and confirm persistence
        let id2 = call(
            &mut store,
            &rt,
            &db_dir,
            "plug_a",
            json!({"action": "connect", "path": "../../etc/passwd"}),
        )
        .unwrap()["id"]
            .as_u64()
            .unwrap();
        let sel = call(
            &mut store,
            &rt,
            &db_dir,
            "plug_a",
            json!({"action": "execute", "id": id2, "sql": "SELECT x FROM t"}),
        )
        .unwrap();
        assert_eq!(sel["rows"], json!([["safe"]]));
    }

    #[test]
    fn forbids_attach_database_and_load_extension() {
        let rt = test_runtime();
        let dir = tempfile::tempdir().unwrap();
        let mut store = SqliteStore::default();

        let id = call(
            &mut store,
            &rt,
            dir.path(),
            "test_mod",
            json!({"action": "connect"}),
        )
        .unwrap()["id"]
            .as_u64()
            .unwrap();

        for forbidden in [
            "ATTACH DATABASE '/etc/passwd' AS pwn",
            "attach 'other.db' as other",
            "/* comment */ AtTaCh /* x */ DaTaBaSe 'a.db' AS b",
            "EXPLAIN ATTACH 'a.db' AS b",
            "SELECT load_extension('/tmp/evil.so')",
            "SELECT LOAD_EXTENSION('/tmp/evil.so', 'init')",
            "SELECT \"load_extension\"('/tmp/evil.so')",
            "SELECT [load_extension]('/tmp/evil.so')",
            "VACUUM INTO '/tmp/escape.sqlite'",
            "VACUUM main INTO '/tmp/escape.sqlite'",
            "PRAGMA max_page_count = 1000000",
        ] {
            assert!(
                call(
                    &mut store,
                    &rt,
                    dir.path(),
                    "test_mod",
                    json!({"action": "execute", "id": id, "sql": forbidden}),
                )
                .is_err(),
                "Expected error for SQL: {forbidden}"
            );
        }

        // Also blocked inside executescript
        assert!(
            call(
                &mut store,
                &rt,
                dir.path(),
                "test_mod",
                json!({
                    "action": "executescript",
                    "id": id,
                    "script": "CREATE TABLE ok (x INT); ATTACH DATABASE 'x.db' AS x;"
                }),
            )
            .is_err()
        );

        // Forbidden keywords inside string literals and comments must be allowed
        call(
            &mut store,
            &rt,
            dir.path(),
            "test_mod",
            json!({
                "action": "execute",
                "id": id,
                "sql": "CREATE TABLE logs (attach TEXT)"
            }),
        )
        .unwrap();
        call(
            &mut store,
            &rt,
            dir.path(),
            "test_mod",
            json!({
                "action": "execute",
                "id": id,
                "sql": "INSERT INTO logs (attach) VALUES ('it''s ATTACH DATABASE and LOAD_EXTENSION') -- ATTACH DATABASE"
            }),
        )
        .unwrap();
        let sel = call(
            &mut store,
            &rt,
            dir.path(),
            "test_mod",
            json!({
                "action": "execute",
                "id": id,
                "sql": "SELECT attach /* LOAD_EXTENSION('x') */ FROM logs"
            }),
        )
        .unwrap();
        assert_eq!(
            sel["rows"],
            json!([["it's ATTACH DATABASE and LOAD_EXTENSION"]])
        );
    }

    #[test]
    fn enforces_connection_row_json_and_file_size_limits() {
        let rt = test_runtime();
        let dir = tempfile::tempdir().unwrap();
        let mut store = SqliteStore::default();

        // Max 4 open connections
        let mut ids = Vec::new();
        for _ in 0..MAX_OPEN_CONNS {
            let id = call(
                &mut store,
                &rt,
                dir.path(),
                "test_mod",
                json!({"action": "connect"}),
            )
            .unwrap()["id"]
                .as_u64()
                .unwrap();
            ids.push(id);
        }
        assert!(
            call(
                &mut store,
                &rt,
                dir.path(),
                "test_mod",
                json!({"action": "connect"})
            )
            .is_err()
        );

        // Closing frees a slot
        let closed = call(
            &mut store,
            &rt,
            dir.path(),
            "test_mod",
            json!({"action": "close", "id": ids[0]}),
        )
        .unwrap();
        assert_eq!(closed["closed"], true);
        assert!(
            call(
                &mut store,
                &rt,
                dir.path(),
                "test_mod",
                json!({"action": "execute", "id": ids[0], "sql": "SELECT 1"}),
            )
            .is_err()
        );

        let id = call(
            &mut store,
            &rt,
            dir.path(),
            "test_mod",
            json!({"action": "connect"}),
        )
        .unwrap()["id"]
            .as_u64()
            .unwrap();

        // 10_000 rows succeeds, 10_001 rows fails
        let ok_10k = call(
            &mut store,
            &rt,
            dir.path(),
            "test_mod",
            json!({
                "action": "execute",
                "id": id,
                "sql": "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 10000) SELECT x FROM c"
            }),
        )
        .unwrap();
        assert_eq!(ok_10k["rows"].as_array().unwrap().len(), 10_000);

        assert!(
            call(
                &mut store,
                &rt,
                dir.path(),
                "test_mod",
                json!({
                    "action": "execute",
                    "id": id,
                    "sql": "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 10001) SELECT x FROM c"
                }),
            )
            .is_err()
        );

        // Response exceeding 2 MiB JSON fails
        assert!(
            call(
                &mut store,
                &rt,
                dir.path(),
                "test_mod",
                json!({
                    "action": "execute",
                    "id": id,
                    "sql": "SELECT hex(zeroblob(1500000))"
                }),
            )
            .is_err()
        );

        // Connection remains usable after row/JSON limit errors
        let still_ok = call(
            &mut store,
            &rt,
            dir.path(),
            "test_mod",
            json!({"action": "execute", "id": id, "sql": "SELECT 42"}),
        )
        .unwrap();
        assert_eq!(still_ok["rows"], json!([[42]]));

        // Oversized DB file (> 16 MiB) rejected before opening
        call(
            &mut store,
            &rt,
            dir.path(),
            "test_mod",
            json!({"action": "close", "id": id}),
        )
        .unwrap();
        let big_file = dir.path().join("test_mod__oversized.sqlite");
        let f = fs::File::create(&big_file).unwrap();
        f.set_len(MAX_DB_FILE_BYTES + 1).unwrap();
        assert!(
            call(
                &mut store,
                &rt,
                dir.path(),
                "test_mod",
                json!({"action": "connect", "path": "oversized.sqlite"}),
            )
            .is_err()
        );

        // Writing beyond 16 MiB cap fails cleanly
        let grow_id = call(
            &mut store,
            &rt,
            dir.path(),
            "test_mod",
            json!({"action": "connect", "path": "grow.sqlite"}),
        )
        .unwrap()["id"]
            .as_u64()
            .unwrap();
        call(
            &mut store,
            &rt,
            dir.path(),
            "test_mod",
            json!({"action": "execute", "id": grow_id, "sql": "CREATE TABLE big (b BLOB)"}),
        )
        .unwrap();
        assert!(
            call(
                &mut store,
                &rt,
                dir.path(),
                "test_mod",
                json!({
                    "action": "execute",
                    "id": grow_id,
                    "sql": "INSERT INTO big VALUES (zeroblob(18000000))"
                }),
            )
            .is_err()
        );
        let grow_path = dir.path().join("test_mod__grow.sqlite");
        assert!(fs::metadata(&grow_path).unwrap().len() <= MAX_DB_FILE_BYTES);

        #[cfg(unix)]
        {
            call(
                &mut store,
                &rt,
                dir.path(),
                "test_mod",
                json!({"action": "close", "id": grow_id}),
            )
            .unwrap();
            let sym = dir.path().join("test_mod__symlink.sqlite");
            std::os::unix::fs::symlink("/etc/passwd", &sym).unwrap();
            assert!(
                call(
                    &mut store,
                    &rt,
                    dir.path(),
                    "test_mod",
                    json!({"action": "connect", "path": "symlink.sqlite"}),
                )
                .is_err()
            );
        }
    }
}
