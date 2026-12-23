//! Sandboxed REST adapter for Google Gemini API (`google.genai` and `google.generativeai`).
//!
//! Strictly pins all outbound requests to `https://generativelanguage.googleapis.com`,
//! passes the API key exclusively in the `x-goog-api-key` header, and scrubs secrets
//! from every error message.

use base64::{
    Engine as _,
    engine::general_purpose::{
        STANDARD as B64_STANDARD, STANDARD_PAD_INDIFFERENT as B64_STANDARD_DECODE,
        URL_SAFE_PAD_INDIFFERENT as B64_URL_DECODE,
    },
};
use serde_json::{Map, Value, json};
use std::time::Duration;

const API_ORIGIN: &str = "https://generativelanguage.googleapis.com";
const API_BASE: &str = "https://generativelanguage.googleapis.com/v1beta";
const LIST_MODELS_URL: &str =
    "https://generativelanguage.googleapis.com/v1beta/models?pageSize=100";

const MAX_MODEL_LEN: usize = 96;
const MAX_API_KEY_LEN: usize = 256;
const MAX_PROXY_LEN: usize = 2048;
const MIN_TIMEOUT_SECS: u64 = 5;
const MAX_TIMEOUT_SECS: u64 = 120;
const DEFAULT_TIMEOUT_SECS: u64 = 60;
const MAX_RESPONSE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_INLINE_BYTES: usize = 16 * 1024 * 1024;
const MAX_B64_LEN: usize = (MAX_INLINE_BYTES / 3 + 1) * 4 + 16;
const MAX_ERROR_MSG_CHARS: usize = 512;

pub(super) fn dispatch(req: &Value) -> Result<Value, String> {
    let action = req["action"].as_str().ok_or("Missing genai action")?;
    match action {
        "generate_content" => op_generate_content(req),
        "generate_images" => op_generate_images(req),
        "list_models" => op_list_models(req),
        _ => Err(format!("Unsupported genai action: {action}")),
    }
}

fn op_generate_content(req: &Value) -> Result<Value, String> {
    let raw_model = req
        .get("model")
        .and_then(Value::as_str)
        .ok_or("Missing model")?;
    let url = build_model_url(raw_model, "generateContent")?;
    let body = build_generate_content_body(req)?;
    let raw = execute_request(req, &url, HttpMethod::Post(&body))?;
    Ok(parse_generate_content_response(&raw))
}

fn op_generate_images(req: &Value) -> Result<Value, String> {
    let raw_model = req
        .get("model")
        .and_then(Value::as_str)
        .ok_or("Missing model")?;
    let url = build_model_url(raw_model, "predict")?;
    let (body, default_mime) = build_generate_images_body(req)?;
    let raw = execute_request(req, &url, HttpMethod::Post(&body))?;
    Ok(parse_generate_images_response(
        &raw,
        default_mime.as_deref(),
    ))
}

fn op_list_models(req: &Value) -> Result<Value, String> {
    let raw = execute_request(req, LIST_MODELS_URL, HttpMethod::Get)?;
    Ok(parse_list_models_response(&raw))
}

enum HttpMethod<'a> {
    Get,
    Post(&'a Value),
}

fn execute_request(req: &Value, url: &str, method: HttpMethod<'_>) -> Result<Value, String> {
    if !url.starts_with(API_ORIGIN) || !url[API_ORIGIN.len()..].starts_with('/') {
        return Err("Blocked disallowed Gemini API URL".into());
    }
    let api_key = parse_api_key(req)?;
    let timeout_secs = parse_timeout_secs(req);
    let (proxy_obj, proxy_raw) = match parse_proxy(req)? {
        Some((p, raw)) => (Some(p), Some(raw)),
        None => (None, None),
    };
    let agent = build_agent(timeout_secs, proxy_obj);

    let mut response = match method {
        HttpMethod::Get => agent
            .get(url)
            .header("x-goog-api-key", api_key)
            .header("Accept", "application/json")
            .call()
            .map_err(|e| {
                format!(
                    "Gemini API request failed: {}",
                    scrub_secrets(&e.to_string(), api_key, proxy_raw.as_deref())
                )
            })?,
        HttpMethod::Post(payload) => {
            let body_bytes = serde_json::to_vec(payload)
                .map_err(|e| format!("Failed to serialize Gemini request: {e}"))?;
            agent
                .post(url)
                .header("x-goog-api-key", api_key)
                .header("Content-Type", "application/json")
                .header("Accept", "application/json")
                .send(body_bytes.as_slice())
                .map_err(|e| {
                    format!(
                        "Gemini API request failed: {}",
                        scrub_secrets(&e.to_string(), api_key, proxy_raw.as_deref())
                    )
                })?
        }
    };

    let status = response.status().as_u16();
    let bytes = response
        .body_mut()
        .with_config()
        .limit(MAX_RESPONSE_BYTES)
        .read_to_vec()
        .map_err(|e| {
            format!(
                "Gemini API response read failed: {}",
                scrub_secrets(&e.to_string(), api_key, proxy_raw.as_deref())
            )
        })?;

    if status >= 400 || !(200..300).contains(&status) {
        return Err(format_http_error(
            status,
            &bytes,
            api_key,
            proxy_raw.as_deref(),
        ));
    }

    serde_json::from_slice::<Value>(&bytes).map_err(|e| {
        format!(
            "Gemini API invalid JSON response: {}",
            scrub_secrets(&e.to_string(), api_key, proxy_raw.as_deref())
        )
    })
}

fn build_agent(timeout_secs: u64, proxy: Option<ureq::Proxy>) -> ureq::Agent {
    let mut builder = ureq::Agent::config_builder()
        .https_only(true)
        .http_status_as_error(false)
        .max_redirects(0)
        .timeout_global(Some(Duration::from_secs(timeout_secs)));
    if let Some(p) = proxy {
        builder = builder.proxy(Some(p));
    }
    builder.build().into()
}

fn parse_api_key(req: &Value) -> Result<&str, String> {
    let raw = req
        .get("api_key")
        .and_then(Value::as_str)
        .ok_or("Missing api_key")?;
    if raw.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err("Invalid api_key".into());
    }
    let key = raw.trim();
    if key.is_empty() {
        return Err("Missing api_key".into());
    }
    if key.len() > MAX_API_KEY_LEN || !key.bytes().all(|b| (0x21..=0x7e).contains(&b)) {
        return Err("Invalid api_key".into());
    }
    Ok(key)
}

fn parse_timeout_secs(req: &Value) -> u64 {
    let Some(val) = req.get("timeout") else {
        return DEFAULT_TIMEOUT_SECS;
    };
    if val.is_null() {
        return DEFAULT_TIMEOUT_SECS;
    }
    if let Some(u) = val.as_u64() {
        return u.clamp(MIN_TIMEOUT_SECS, MAX_TIMEOUT_SECS);
    }
    if let Some(i) = val.as_i64() {
        return if i <= 0 {
            MIN_TIMEOUT_SECS
        } else {
            (i as u64).clamp(MIN_TIMEOUT_SECS, MAX_TIMEOUT_SECS)
        };
    }
    if let Some(f) = val.as_f64() {
        if !f.is_finite() {
            return DEFAULT_TIMEOUT_SECS;
        }
        if f <= MIN_TIMEOUT_SECS as f64 {
            return MIN_TIMEOUT_SECS;
        }
        if f >= MAX_TIMEOUT_SECS as f64 {
            return MAX_TIMEOUT_SECS;
        }
        return (f.ceil() as u64).clamp(MIN_TIMEOUT_SECS, MAX_TIMEOUT_SECS);
    }
    DEFAULT_TIMEOUT_SECS
}

fn validate_proxy_url(raw: &str) -> Result<(), String> {
    if raw.len() > MAX_PROXY_LEN {
        return Err("Invalid proxy URL: exceeds maximum length".into());
    }
    if raw.bytes().any(|b| b <= 0x20 || b == 0x7f)
        || raw.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err("Invalid proxy URL: whitespace or control characters are not allowed".into());
    }
    let rest = raw
        .get(..7)
        .filter(|p| p.eq_ignore_ascii_case("http://"))
        .map(|_| &raw[7..])
        .or_else(|| {
            raw.get(..8)
                .filter(|p| p.eq_ignore_ascii_case("https://"))
                .map(|_| &raw[8..])
        })
        .ok_or("Invalid proxy URL: only http:// and https:// schemes are allowed")?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = authority.rsplit('@').next().unwrap_or(authority);
    if host_port.is_empty() || host_port.starts_with(':') {
        return Err("Invalid proxy URL: missing host".into());
    }
    Ok(())
}

fn parse_proxy(req: &Value) -> Result<Option<(ureq::Proxy, String)>, String> {
    let Some(val) = req.get("proxy") else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    let raw = val.as_str().ok_or("Invalid proxy: expected string")?;
    if raw.is_empty() {
        return Ok(None);
    }
    validate_proxy_url(raw)?;
    let proxy = ureq::Proxy::new(raw).map_err(|_| "Invalid proxy URL".to_string())?;
    Ok(Some((proxy, raw.to_owned())))
}

fn normalize_model(raw: &str) -> Result<String, String> {
    let model = raw.strip_prefix("models/").unwrap_or(raw);
    if model.is_empty() || model.len() > MAX_MODEL_LEN {
        return Err("Invalid model name: must be 1..=96 characters".into());
    }
    if model == "."
        || model == ".."
        || model.starts_with('.')
        || model.contains("..")
        || !model
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err("Invalid model name".into());
    }
    Ok(model.to_owned())
}

fn build_model_url(raw_model: &str, method: &str) -> Result<String, String> {
    let model = normalize_model(raw_model)?;
    Ok(format!("{API_BASE}/models/{model}:{method}"))
}

fn scrub_secrets(text: &str, api_key: &str, proxy: Option<&str>) -> String {
    let mut out = if api_key.is_empty() {
        text.to_owned()
    } else {
        text.replace(api_key, "[REDACTED]")
    };
    if let Some(p) = proxy
        && !p.is_empty()
    {
        out = out.replace(p, "[REDACTED_PROXY]");
    }
    out
}

fn format_http_error(status: u16, body: &[u8], api_key: &str, proxy: Option<&str>) -> String {
    let extracted = serde_json::from_slice::<Value>(body)
        .ok()
        .and_then(|v| {
            v.get("error")
                .and_then(|err| {
                    err.get("message")
                        .and_then(Value::as_str)
                        .or_else(|| err.as_str())
                })
                .map(str::to_owned)
        })
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| {
            if (300..400).contains(&status) {
                return "unexpected redirect".to_owned();
            }
            match std::str::from_utf8(body) {
                Ok(text) => {
                    let compact: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
                    if compact.is_empty() {
                        "empty error response".to_owned()
                    } else {
                        compact
                    }
                }
                Err(_) => "non-UTF-8 error response".to_owned(),
            }
        });

    let scrubbed = scrub_secrets(&extracted, api_key, proxy);
    let msg: String = scrubbed.chars().take(MAX_ERROR_MSG_CHARS).collect();
    format!("Gemini API HTTP {status}: {msg}")
}

fn validate_mime_type(mime: &str) -> Result<(), String> {
    if mime.is_empty()
        || mime.len() > 128
        || !mime.contains('/')
        || mime.starts_with('/')
        || mime.ends_with('/')
        || !mime
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/+.-_".contains(&b))
    {
        return Err("Invalid mime_type".into());
    }
    Ok(())
}

fn normalize_base64(raw: &str) -> Result<String, String> {
    let cleaned: String = raw.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    if cleaned.is_empty() {
        return Err("Empty inline_data payload".into());
    }
    if cleaned.len() > MAX_B64_LEN {
        return Err("inline_data payload exceeds maximum size".into());
    }
    let decoded = B64_STANDARD_DECODE
        .decode(&cleaned)
        .or_else(|_| B64_URL_DECODE.decode(&cleaned))
        .map_err(|_| "Invalid base64 in inline_data".to_string())?;
    if decoded.len() > MAX_INLINE_BYTES {
        return Err("inline_data payload exceeds maximum size".into());
    }
    Ok(B64_STANDARD.encode(&decoded))
}

fn normalize_inline_data_obj(obj: &Map<String, Value>) -> Result<Value, String> {
    let mime_type = get_opt_field(obj, "mimeType", "mime_type")
        .and_then(Value::as_str)
        .ok_or("Missing mime_type in inline_data")?;
    validate_mime_type(mime_type)?;
    let raw_data = get_opt_field(obj, "data", "data_b64")
        .and_then(Value::as_str)
        .ok_or("Missing data_b64 in inline_data")?;
    let data = normalize_base64(raw_data)?;
    Ok(json!({
        "inlineData": {
            "mimeType": mime_type,
            "data": data,
        }
    }))
}

fn normalize_part(val: &Value) -> Result<Value, String> {
    if let Some(text) = val.as_str() {
        return Ok(json!({"text": text}));
    }
    let Some(obj) = val.as_object() else {
        return Err("Invalid content part: expected string or object".into());
    };
    if let Some(text_val) = obj.get("text").filter(|v| !v.is_null()) {
        let text = text_val
            .as_str()
            .ok_or("Invalid text part: expected string")?;
        return Ok(json!({"text": text}));
    }
    if let Some(inline_val) = get_opt_field(obj, "inlineData", "inline_data") {
        let inline_obj = inline_val
            .as_object()
            .ok_or("Invalid inline_data: expected object")?;
        return normalize_inline_data_obj(inline_obj);
    }
    if get_opt_field(obj, "mimeType", "mime_type").is_some() {
        return normalize_inline_data_obj(obj);
    }
    Err("Unsupported content part".into())
}

fn normalize_content_item(val: &Value) -> Result<Value, String> {
    if let Some(text) = val.as_str() {
        return Ok(json!({
            "role": "user",
            "parts": [{"text": text}],
        }));
    }
    let Some(obj) = val.as_object() else {
        return Err("Invalid content item: expected string or object".into());
    };
    if let Some(parts_val) = obj.get("parts").filter(|v| !v.is_null()) {
        let role = match obj.get("role") {
            None | Some(Value::Null) => "user",
            Some(v) => {
                let r = v.as_str().ok_or("Invalid content role: expected string")?;
                if !matches!(r, "user" | "model") {
                    return Err(format!("Unsupported content role: {r}"));
                }
                r
            }
        };
        let parts_arr = parts_val
            .as_array()
            .ok_or("Invalid content parts: expected array")?;
        if parts_arr.is_empty() {
            return Err("Content parts must not be empty".into());
        }
        let mut parts = Vec::with_capacity(parts_arr.len());
        for p in parts_arr {
            parts.push(normalize_part(p)?);
        }
        return Ok(json!({
            "role": role,
            "parts": parts,
        }));
    }
    // Also allow a standalone part object directly inside `contents` (e.g. inline image).
    let part = normalize_part(val)?;
    Ok(json!({
        "role": "user",
        "parts": [part],
    }))
}

fn normalize_contents(val: &Value) -> Result<Vec<Value>, String> {
    if let Some(text) = val.as_str() {
        return Ok(vec![json!({
            "role": "user",
            "parts": [{"text": text}],
        })]);
    }
    let items = val
        .as_array()
        .ok_or("Missing or invalid contents: expected array")?;
    if items.is_empty() {
        return Err("contents must not be empty".into());
    }
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        out.push(normalize_content_item(item)?);
    }
    Ok(out)
}

fn normalize_system_instruction(val: &Value) -> Result<Option<Value>, String> {
    if val.is_null() {
        return Ok(None);
    }
    if let Some(text) = val.as_str() {
        if text.is_empty() {
            return Ok(None);
        }
        return Ok(Some(json!({
            "parts": [{"text": text}],
        })));
    }
    if let Some(arr) = val.as_array() {
        if arr.is_empty() {
            return Ok(None);
        }
        let mut parts = Vec::with_capacity(arr.len());
        for p in arr {
            parts.push(normalize_part(p)?);
        }
        return Ok(Some(json!({"parts": parts})));
    }
    if let Some(obj) = val.as_object() {
        if let Some(parts_val) = obj.get("parts").filter(|v| !v.is_null()) {
            let parts_arr = parts_val
                .as_array()
                .ok_or("Invalid system_instruction.parts: expected array")?;
            if parts_arr.is_empty() {
                return Ok(None);
            }
            let mut parts = Vec::with_capacity(parts_arr.len());
            for p in parts_arr {
                parts.push(normalize_part(p)?);
            }
            return Ok(Some(json!({"parts": parts})));
        }
        let part = normalize_part(val)?;
        return Ok(Some(json!({"parts": [part]})));
    }
    Err("Invalid system_instruction: expected string or object".into())
}

fn snake_to_camel(s: &str) -> String {
    if !s.contains('_') {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len());
    let mut capitalize = false;
    for ch in s.chars() {
        if ch == '_' {
            if !out.is_empty() {
                capitalize = true;
            }
        } else if capitalize {
            out.push(ch.to_ascii_uppercase());
            capitalize = false;
        } else {
            out.push(ch);
        }
    }
    out
}

fn camel_to_snake(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 4);
    for (i, ch) in s.chars().enumerate() {
        if ch.is_ascii_uppercase() {
            if i > 0 && !out.ends_with('_') {
                out.push('_');
            }
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push(ch);
        }
    }
    out
}

fn normalize_camel_value(val: &Value) -> Value {
    match val {
        Value::Object(map) => {
            let mut out = Map::new();
            for (k, v) in map {
                if v.is_null() {
                    continue;
                }
                out.insert(snake_to_camel(k), normalize_camel_value(v));
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(normalize_camel_value).collect()),
        other => other.clone(),
    }
}

fn normalize_snake_value(val: &Value) -> Value {
    match val {
        Value::Object(map) => {
            let mut out = Map::new();
            for (k, v) in map {
                out.insert(camel_to_snake(k), normalize_snake_value(v));
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(normalize_snake_value).collect()),
        other => other.clone(),
    }
}

fn get_opt_field<'a>(obj: &'a Map<String, Value>, camel: &str, snake: &str) -> Option<&'a Value> {
    obj.get(camel)
        .filter(|v| !v.is_null())
        .or_else(|| obj.get(snake).filter(|v| !v.is_null()))
}

fn parse_integer_value(val: &Value, field: &str) -> Result<Value, String> {
    if val.is_i64() || val.is_u64() {
        return Ok(val.clone());
    }
    if let Some(f) = val.as_f64()
        && f.is_finite()
        && f.fract() == 0.0
        && f >= i64::MIN as f64
        && f <= i64::MAX as f64
    {
        return Ok(json!(f as i64));
    }
    Err(format!("Invalid {field}: expected integer"))
}

fn parse_string_array(val: &Value, field: &str) -> Result<Value, String> {
    let arr = val
        .as_array()
        .ok_or_else(|| format!("Invalid {field}: expected array of strings"))?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let s = item
            .as_str()
            .ok_or_else(|| format!("Invalid {field}: expected array of strings"))?;
        out.push(Value::String(s.to_owned()));
    }
    Ok(Value::Array(out))
}

fn build_generation_config(cfg: &Map<String, Value>) -> Result<Map<String, Value>, String> {
    let mut out = Map::new();

    for (camel, snake) in [
        ("temperature", "temperature"),
        ("topP", "top_p"),
        ("presencePenalty", "presence_penalty"),
        ("frequencyPenalty", "frequency_penalty"),
    ] {
        if let Some(v) = get_opt_field(cfg, camel, snake) {
            if !v.is_number() {
                return Err(format!("Invalid {snake}: expected number"));
            }
            out.insert(camel.to_owned(), v.clone());
        }
    }

    for (camel, snake) in [
        ("topK", "top_k"),
        ("maxOutputTokens", "max_output_tokens"),
        ("candidateCount", "candidate_count"),
        ("seed", "seed"),
    ] {
        if let Some(v) = get_opt_field(cfg, camel, snake) {
            out.insert(camel.to_owned(), parse_integer_value(v, snake)?);
        }
    }

    for (camel, snake) in [
        ("stopSequences", "stop_sequences"),
        ("responseModalities", "response_modalities"),
    ] {
        if let Some(v) = get_opt_field(cfg, camel, snake) {
            out.insert(camel.to_owned(), parse_string_array(v, snake)?);
        }
    }

    if let Some(v) = get_opt_field(cfg, "responseMimeType", "response_mime_type") {
        let s = v
            .as_str()
            .ok_or("Invalid response_mime_type: expected string")?;
        out.insert("responseMimeType".to_owned(), Value::String(s.to_owned()));
    }

    for (camel, snake) in [
        ("thinkingConfig", "thinking_config"),
        ("imageConfig", "image_config"),
    ] {
        if let Some(v) = get_opt_field(cfg, camel, snake) {
            if !v.is_object() {
                return Err(format!("Invalid {snake}: expected object"));
            }
            let normalized = normalize_camel_value(v);
            if normalized.as_object().is_some_and(|m| !m.is_empty()) {
                out.insert(camel.to_owned(), normalized);
            }
        }
    }

    if let Some(v) = get_opt_field(cfg, "responseSchema", "response_schema") {
        if !v.is_object() {
            return Err("Invalid response_schema: expected object".into());
        }
        out.insert("responseSchema".to_owned(), v.clone());
    }

    Ok(out)
}

fn normalize_safety_settings(val: &Value) -> Result<Option<Vec<Value>>, String> {
    if val.is_null() {
        return Ok(None);
    }
    let arr = val
        .as_array()
        .ok_or("Invalid safety_settings: expected array")?;
    if arr.is_empty() {
        return Ok(None);
    }
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let obj = item
            .as_object()
            .ok_or("Invalid safety_settings entry: expected object")?;
        let category = obj
            .get("category")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or("Missing category in safety_settings entry")?;
        let threshold = obj
            .get("threshold")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or("Missing threshold in safety_settings entry")?;
        let mut entry = Map::new();
        entry.insert("category".to_owned(), Value::String(category.to_owned()));
        entry.insert("threshold".to_owned(), Value::String(threshold.to_owned()));
        if let Some(method) = obj
            .get("method")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            entry.insert("method".to_owned(), Value::String(method.to_owned()));
        }
        out.push(Value::Object(entry));
    }
    Ok(Some(out))
}

fn normalize_tools(val: &Value) -> Result<Option<Vec<Value>>, String> {
    if val.is_null() {
        return Ok(None);
    }
    let arr = val.as_array().ok_or("Invalid tools: expected array")?;
    if arr.is_empty() {
        return Ok(None);
    }
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let obj = item
            .as_object()
            .ok_or("Invalid tools entry: expected object")?;
        let mut mapped = Map::new();
        for (k, v) in obj {
            if v.is_null() {
                continue;
            }
            let key = match k.as_str() {
                "google_search" => "googleSearch",
                "google_search_retrieval" => "googleSearchRetrieval",
                "code_execution" => "codeExecution",
                "url_context" => "urlContext",
                "function_declarations" => "functionDeclarations",
                "google_maps" => "googleMaps",
                other => other,
            };
            mapped.insert(key.to_owned(), v.clone());
        }
        if !mapped.is_empty() {
            out.push(Value::Object(mapped));
        }
    }
    if out.is_empty() {
        Ok(None)
    } else {
        Ok(Some(out))
    }
}

fn build_generate_content_body(req: &Value) -> Result<Value, String> {
    let contents_val = req.get("contents").ok_or("Missing contents")?;
    let contents = normalize_contents(contents_val)?;

    let mut body = Map::new();
    body.insert("contents".to_owned(), Value::Array(contents));

    let cfg_obj = req
        .get("generation_config")
        .filter(|v| !v.is_null())
        .or_else(|| req.get("generationConfig").filter(|v| !v.is_null()))
        .or_else(|| req.get("config").filter(|v| !v.is_null()));

    let cfg_map = match cfg_obj {
        None => None,
        Some(v) => Some(
            v.as_object()
                .ok_or("Invalid generation_config/config: expected object")?,
        ),
    };

    let sys_val = req
        .get("system_instruction")
        .filter(|v| !v.is_null())
        .or_else(|| req.get("systemInstruction").filter(|v| !v.is_null()))
        .or_else(|| {
            cfg_map.and_then(|m| get_opt_field(m, "systemInstruction", "system_instruction"))
        });
    if let Some(sv) = sys_val
        && let Some(sys) = normalize_system_instruction(sv)?
    {
        body.insert("systemInstruction".to_owned(), sys);
    }

    if let Some(m) = cfg_map {
        let gen_cfg = build_generation_config(m)?;
        if !gen_cfg.is_empty() {
            body.insert("generationConfig".to_owned(), Value::Object(gen_cfg));
        }
    }

    let safety_val = req
        .get("safety_settings")
        .filter(|v| !v.is_null())
        .or_else(|| req.get("safetySettings").filter(|v| !v.is_null()))
        .or_else(|| cfg_map.and_then(|m| get_opt_field(m, "safetySettings", "safety_settings")));
    if let Some(sv) = safety_val
        && let Some(safety) = normalize_safety_settings(sv)?
    {
        body.insert("safetySettings".to_owned(), Value::Array(safety));
    }

    let tools_val = req
        .get("tools")
        .filter(|v| !v.is_null())
        .or_else(|| cfg_map.and_then(|m| m.get("tools").filter(|v| !v.is_null())));
    if let Some(tv) = tools_val
        && let Some(tools) = normalize_tools(tv)?
    {
        body.insert("tools".to_owned(), Value::Array(tools));
    }

    Ok(Value::Object(body))
}

fn parse_generate_content_response(raw: &Value) -> Value {
    let mut first_text = String::new();
    let mut candidates_out = Vec::new();

    if let Some(candidates) = raw.get("candidates").and_then(Value::as_array) {
        for (idx, cand) in candidates.iter().enumerate() {
            let finish_reason = cand
                .get("finishReason")
                .or_else(|| cand.get("finish_reason"))
                .and_then(Value::as_str)
                .map(|s| Value::String(s.to_owned()))
                .unwrap_or(Value::Null);

            let content = cand.get("content");
            let role = content
                .and_then(|c| c.get("role"))
                .and_then(Value::as_str)
                .unwrap_or("model");

            let mut parts_out = Vec::new();
            if let Some(parts) = content
                .and_then(|c| c.get("parts"))
                .and_then(Value::as_array)
            {
                for part in parts {
                    if let Some(text) = part.get("text").and_then(Value::as_str) {
                        let is_thought = part.get("thought").and_then(Value::as_bool) == Some(true);
                        if idx == 0 && !is_thought {
                            first_text.push_str(text);
                        }
                        if is_thought {
                            parts_out.push(json!({"text": text, "thought": true}));
                        } else {
                            parts_out.push(json!({"text": text}));
                        }
                    } else if let Some(inline) = part
                        .get("inlineData")
                        .or_else(|| part.get("inline_data"))
                        .and_then(Value::as_object)
                    {
                        let mime_type = inline
                            .get("mimeType")
                            .or_else(|| inline.get("mime_type"))
                            .and_then(Value::as_str)
                            .unwrap_or("application/octet-stream");
                        let data_b64 = inline
                            .get("data")
                            .or_else(|| inline.get("data_b64"))
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        parts_out.push(json!({
                            "inline_data": {
                                "mime_type": mime_type,
                                "data_b64": data_b64,
                            }
                        }));
                    }
                }
            }

            candidates_out.push(json!({
                "finish_reason": finish_reason,
                "content": {
                    "role": role,
                    "parts": parts_out,
                },
            }));
        }
    }

    let usage_metadata = raw
        .get("usageMetadata")
        .or_else(|| raw.get("usage_metadata"))
        .filter(|v| !v.is_null())
        .map(normalize_snake_value)
        .unwrap_or(Value::Null);

    json!({
        "text": first_text,
        "candidates": candidates_out,
        "usage_metadata": usage_metadata,
    })
}

fn build_generate_images_body(req: &Value) -> Result<(Value, Option<String>), String> {
    let prompt = req
        .get("prompt")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or("Missing or empty prompt")?;

    let mut params = Map::new();
    let mut requested_mime = None;

    let cfg_val = req
        .get("config")
        .filter(|v| !v.is_null())
        .or_else(|| req.get("parameters").filter(|v| !v.is_null()));

    if let Some(cv) = cfg_val {
        let cfg = cv
            .as_object()
            .ok_or("Invalid generate_images config: expected object")?;

        if let Some(n_val) = get_opt_field(cfg, "numberOfImages", "number_of_images")
            .or_else(|| get_opt_field(cfg, "sampleCount", "sample_count"))
        {
            let parsed = parse_integer_value(n_val, "number_of_images")?;
            let count = parsed
                .as_i64()
                .ok_or("Invalid number_of_images: expected positive integer")?;
            if count < 1 {
                return Err("Invalid number_of_images: must be >= 1".into());
            }
            params.insert("sampleCount".to_owned(), json!(count));
        }

        if let Some(v) = get_opt_field(cfg, "aspectRatio", "aspect_ratio") {
            let s = v
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .ok_or("Invalid aspect_ratio: expected non-empty string")?;
            params.insert("aspectRatio".to_owned(), Value::String(s.to_owned()));
        }

        let mut output_options = Map::new();
        if let Some(opts_val) = get_opt_field(cfg, "outputOptions", "output_options") {
            let opts = opts_val
                .as_object()
                .ok_or("Invalid output_options: expected object")?;
            if let Some(mt) = get_opt_field(opts, "mimeType", "mime_type") {
                let s = mt
                    .as_str()
                    .ok_or("Invalid output_options.mime_type: expected string")?;
                validate_mime_type(s)?;
                requested_mime = Some(s.to_owned());
                output_options.insert("mimeType".to_owned(), Value::String(s.to_owned()));
            }
            if let Some(cq) = get_opt_field(opts, "compressionQuality", "compression_quality") {
                output_options.insert(
                    "compressionQuality".to_owned(),
                    parse_integer_value(cq, "compression_quality")?,
                );
            }
        }
        if let Some(v) = get_opt_field(cfg, "outputMimeType", "output_mime_type") {
            let s = v
                .as_str()
                .ok_or("Invalid output_mime_type: expected string")?;
            validate_mime_type(s)?;
            requested_mime = Some(s.to_owned());
            output_options.insert("mimeType".to_owned(), Value::String(s.to_owned()));
        }
        if let Some(v) = get_opt_field(
            cfg,
            "outputCompressionQuality",
            "output_compression_quality",
        ) {
            output_options.insert(
                "compressionQuality".to_owned(),
                parse_integer_value(v, "output_compression_quality")?,
            );
        }
        if !output_options.is_empty() {
            params.insert("outputOptions".to_owned(), Value::Object(output_options));
        }

        if let Some(v) = get_opt_field(cfg, "personGeneration", "person_generation") {
            let s = v
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .ok_or("Invalid person_generation: expected non-empty string")?;
            params.insert("personGeneration".to_owned(), Value::String(s.to_owned()));
        }

        if let Some(v) = get_opt_field(cfg, "negativePrompt", "negative_prompt") {
            let s = v
                .as_str()
                .ok_or("Invalid negative_prompt: expected string")?;
            if !s.is_empty() {
                params.insert("negativePrompt".to_owned(), Value::String(s.to_owned()));
            }
        }

        if let Some(v) = get_opt_field(cfg, "imageSize", "image_size") {
            let s = v
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .ok_or("Invalid image_size: expected non-empty string")?;
            params.insert("imageSize".to_owned(), Value::String(s.to_owned()));
        }

        if let Some(v) = get_opt_field(cfg, "seed", "seed") {
            params.insert("seed".to_owned(), parse_integer_value(v, "seed")?);
        }

        for (camel, snake) in [
            ("enhancePrompt", "enhance_prompt"),
            ("addWatermark", "add_watermark"),
        ] {
            if let Some(v) = get_opt_field(cfg, camel, snake) {
                let b = v
                    .as_bool()
                    .ok_or_else(|| format!("Invalid {snake}: expected boolean"))?;
                params.insert(camel.to_owned(), Value::Bool(b));
            }
        }

        if let Some(v) = get_opt_field(cfg, "language", "language") {
            let s = v
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .ok_or("Invalid language: expected non-empty string")?;
            params.insert("language".to_owned(), Value::String(s.to_owned()));
        }

        if let Some(v) = get_opt_field(cfg, "safetyFilterLevel", "safety_filter_level")
            .or_else(|| get_opt_field(cfg, "safetySetting", "safety_setting"))
        {
            let s = v
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .ok_or("Invalid safety_filter_level: expected non-empty string")?;
            params.insert("safetySetting".to_owned(), Value::String(s.to_owned()));
        }
    }

    let body = json!({
        "instances": [{"prompt": prompt}],
        "parameters": params,
    });
    Ok((body, requested_mime))
}

fn parse_generate_images_response(raw: &Value, default_mime: Option<&str>) -> Value {
    let fallback_mime = default_mime.unwrap_or("image/png");
    let mut images = Vec::new();

    if let Some(predictions) = raw.get("predictions").and_then(Value::as_array) {
        for pred in predictions {
            let Some(b64) = pred
                .get("bytesBase64Encoded")
                .or_else(|| pred.get("bytes_base64_encoded"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let mime_type = pred
                .get("mimeType")
                .or_else(|| pred.get("mime_type"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or(fallback_mime);
            images.push(json!({
                "image": {
                    "image_bytes_b64": b64,
                    "mime_type": mime_type,
                }
            }));
        }
    }

    json!({
        "generated_images": images,
    })
}

fn parse_list_models_response(raw: &Value) -> Value {
    let mut models_out = Vec::new();
    if let Some(models) = raw.get("models").and_then(Value::as_array) {
        for m in models {
            let name = m.get("name").and_then(Value::as_str).unwrap_or("");
            let display_name = m
                .get("displayName")
                .or_else(|| m.get("display_name"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let methods: Vec<Value> = m
                .get("supportedGenerationMethods")
                .or_else(|| m.get("supported_generation_methods"))
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(|s| Value::String(s.to_owned()))
                        .collect()
                })
                .unwrap_or_default();
            models_out.push(json!({
                "name": name,
                "display_name": display_name,
                "supported_generation_methods": methods,
            }));
        }
    }
    json!({
        "models": models_out,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_normalization_strips_prefix_and_validates() {
        assert_eq!(
            normalize_model("gemini-2.5-flash").unwrap(),
            "gemini-2.5-flash"
        );
        assert_eq!(
            normalize_model("models/gemini-2.5-flash").unwrap(),
            "gemini-2.5-flash"
        );
        assert_eq!(
            normalize_model("models/imagen-3.0-generate-002").unwrap(),
            "imagen-3.0-generate-002"
        );
        assert_eq!(
            normalize_model("gemini_1.5-pro-002").unwrap(),
            "gemini_1.5-pro-002"
        );
        let max_len = "a".repeat(MAX_MODEL_LEN);
        assert_eq!(
            normalize_model(&format!("models/{max_len}")).unwrap(),
            max_len
        );
        let too_long = "a".repeat(MAX_MODEL_LEN + 1);
        assert!(normalize_model(&too_long).is_err());
        assert!(normalize_model("").is_err());
        assert!(normalize_model("models/").is_err());
    }

    #[test]
    fn model_rejects_path_traversal_and_url_injection() {
        for bad in [
            "..",
            ".",
            "models/..",
            "models/.",
            "../v1/models",
            "models/../secret",
            "models/../../etc/passwd",
            "gemini..flash",
            ".hidden-model",
            "models/models/gemini-2.0-flash",
            "gemini/flash",
            "gemini\\flash",
            "gemini-2.0-flash?key=stolen",
            "gemini-2.0-flash#frag",
            "gemini-2.0-flash:predict",
            "gemini%2F..",
            "gemini 2.0",
            "https://evil.example/v1/models/x",
        ] {
            assert!(
                normalize_model(bad).is_err(),
                "expected model '{bad}' to be rejected"
            );
            assert!(
                build_model_url(bad, "generateContent").is_err(),
                "expected URL for '{bad}' to be rejected"
            );
        }

        let url = build_model_url("models/gemini-2.5-flash", "generateContent").unwrap();
        assert_eq!(
            url,
            "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-flash:generateContent"
        );
    }

    #[test]
    fn build_generate_content_with_strings_inline_data_and_snake_config() {
        let img_b64 = B64_STANDARD.encode(b"\x89PNG\r\n\x1a\nfake");
        let req = json!({
            "action": "generate_content",
            "api_key": "AIzaSyTestKey123",
            "model": "models/gemini-2.5-flash",
            "contents": [
                "First prompt",
                {
                    "role": "user",
                    "parts": [
                        "Look at these images",
                        {"text": "and compare"},
                        {"inline_data": {"mime_type": "image/png", "data_b64": img_b64}},
                        {"inlineData": {"mimeType": "image/jpeg", "data": "AQID"}},
                        {"mime_type": "image/webp", "data_b64": "BAUG"}
                    ]
                },
                {
                    "role": "model",
                    "parts": [{"text": "Got it"}]
                }
            ],
            "system_instruction": "Be concise.",
            "generation_config": {
                "temperature": 0.4,
                "top_p": 0.9,
                "top_k": 32,
                "max_output_tokens": 512,
                "candidate_count": 1,
                "stop_sequences": ["END"],
                "response_mime_type": "application/json",
                "response_modalities": ["TEXT", "IMAGE"],
                "thinking_config": {
                    "thinking_budget": 1024,
                    "include_thoughts": true
                },
                "image_config": {
                    "aspect_ratio": "16:9",
                    "image_size": "2K"
                },
                "ignored_sdk_field": "should-not-pass"
            },
            "safety_settings": [
                {"category": "HARM_CATEGORY_HATE_SPEECH", "threshold": "BLOCK_NONE"}
            ],
            "tools": [
                {"google_search": {}}
            ]
        });

        let body = build_generate_content_body(&req).unwrap();
        assert_eq!(
            body["contents"][0],
            json!({"role": "user", "parts": [{"text": "First prompt"}]})
        );
        assert_eq!(body["contents"][1]["role"], "user");
        assert_eq!(
            body["contents"][1]["parts"][0],
            json!({"text": "Look at these images"})
        );
        assert_eq!(
            body["contents"][1]["parts"][1],
            json!({"text": "and compare"})
        );
        assert_eq!(
            body["contents"][1]["parts"][2],
            json!({"inlineData": {"mimeType": "image/png", "data": img_b64}})
        );
        assert_eq!(
            body["contents"][1]["parts"][3],
            json!({"inlineData": {"mimeType": "image/jpeg", "data": "AQID"}})
        );
        assert_eq!(
            body["contents"][1]["parts"][4],
            json!({"inlineData": {"mimeType": "image/webp", "data": "BAUG"}})
        );
        assert_eq!(
            body["contents"][2],
            json!({"role": "model", "parts": [{"text": "Got it"}]})
        );
        assert_eq!(
            body["systemInstruction"],
            json!({"parts": [{"text": "Be concise."}]})
        );
        assert_eq!(
            body["generationConfig"],
            json!({
                "temperature": 0.4,
                "topP": 0.9,
                "topK": 32,
                "maxOutputTokens": 512,
                "candidateCount": 1,
                "stopSequences": ["END"],
                "responseMimeType": "application/json",
                "responseModalities": ["TEXT", "IMAGE"],
                "thinkingConfig": {
                    "thinkingBudget": 1024,
                    "includeThoughts": true
                },
                "imageConfig": {
                    "aspectRatio": "16:9",
                    "imageSize": "2K"
                }
            })
        );
        assert!(body["generationConfig"].get("ignored_sdk_field").is_none());
        assert_eq!(
            body["safetySettings"],
            json!([{"category": "HARM_CATEGORY_HATE_SPEECH", "threshold": "BLOCK_NONE"}])
        );
        assert_eq!(body["tools"], json!([{"googleSearch": {}}]));
    }

    #[test]
    fn build_generate_content_accepts_config_alias_and_nested_system_instruction() {
        let req = json!({
            "contents": ["hi"],
            "config": {
                "system_instruction": {"parts": [{"text": "Helper"}]},
                "maxOutputTokens": 128,
                "topP": 0.8
            }
        });
        let body = build_generate_content_body(&req).unwrap();
        assert_eq!(
            body["systemInstruction"],
            json!({"parts": [{"text": "Helper"}]})
        );
        assert_eq!(
            body["generationConfig"],
            json!({"maxOutputTokens": 128, "topP": 0.8})
        );
    }

    #[test]
    fn parse_generate_content_response_extracts_text_and_inline_image() {
        let raw = json!({
            "candidates": [
                {
                    "finishReason": "STOP",
                    "content": {
                        "role": "model",
                        "parts": [
                            {"text": "Thinking step...", "thought": true},
                            {"text": "Hello, "},
                            {"text": "world!"},
                            {
                                "inlineData": {
                                    "mimeType": "image/png",
                                    "data": "iVBORw0KGgo="
                                }
                            }
                        ]
                    }
                },
                {
                    "finishReason": "MAX_TOKENS",
                    "content": {
                        "role": "model",
                        "parts": [{"text": "Second candidate"}]
                    }
                }
            ],
            "usageMetadata": {
                "promptTokenCount": 12,
                "candidatesTokenCount": 34,
                "totalTokenCount": 46
            }
        });

        let parsed = parse_generate_content_response(&raw);
        assert_eq!(parsed["text"], "Hello, world!");
        assert_eq!(parsed["candidates"][0]["finish_reason"], "STOP");
        assert_eq!(parsed["candidates"][0]["content"]["role"], "model");
        assert_eq!(
            parsed["candidates"][0]["content"]["parts"][0],
            json!({"text": "Thinking step...", "thought": true})
        );
        assert_eq!(
            parsed["candidates"][0]["content"]["parts"][1],
            json!({"text": "Hello, "})
        );
        assert_eq!(
            parsed["candidates"][0]["content"]["parts"][2],
            json!({"text": "world!"})
        );
        assert_eq!(
            parsed["candidates"][0]["content"]["parts"][3],
            json!({
                "inline_data": {
                    "mime_type": "image/png",
                    "data_b64": "iVBORw0KGgo="
                }
            })
        );
        assert_eq!(parsed["candidates"][1]["finish_reason"], "MAX_TOKENS");
        assert_eq!(
            parsed["usage_metadata"],
            json!({
                "prompt_token_count": 12,
                "candidates_token_count": 34,
                "total_token_count": 46
            })
        );
    }

    #[test]
    fn build_and_parse_generate_images() {
        let req = json!({
            "action": "generate_images",
            "api_key": "AIzaSyTestKey123",
            "model": "imagen-3.0-generate-002",
            "prompt": "A red panda astronaut on Mars",
            "config": {
                "number_of_images": 2,
                "aspect_ratio": "16:9",
                "output_mime_type": "image/jpeg",
                "person_generation": "allow_adult",
                "negative_prompt": "blurry, low quality"
            }
        });
        let (body, default_mime) = build_generate_images_body(&req).unwrap();
        assert_eq!(default_mime.as_deref(), Some("image/jpeg"));
        assert_eq!(
            body,
            json!({
                "instances": [{"prompt": "A red panda astronaut on Mars"}],
                "parameters": {
                    "sampleCount": 2,
                    "aspectRatio": "16:9",
                    "outputOptions": {
                        "mimeType": "image/jpeg"
                    },
                    "personGeneration": "allow_adult",
                    "negativePrompt": "blurry, low quality"
                }
            })
        );

        let raw_resp = json!({
            "predictions": [
                {
                    "bytesBase64Encoded": "AAAA",
                    "mimeType": "image/jpeg"
                },
                {
                    "raiFilteredReason": "SAFETY"
                },
                {
                    "bytesBase64Encoded": "BBBB"
                }
            ]
        });
        let parsed = parse_generate_images_response(&raw_resp, default_mime.as_deref());
        assert_eq!(
            parsed,
            json!({
                "generated_images": [
                    {
                        "image": {
                            "image_bytes_b64": "AAAA",
                            "mime_type": "image/jpeg"
                        }
                    },
                    {
                        "image": {
                            "image_bytes_b64": "BBBB",
                            "mime_type": "image/jpeg"
                        }
                    }
                ]
            })
        );
    }

    #[test]
    fn parse_list_models_maps_fields() {
        let raw = json!({
            "models": [
                {
                    "name": "models/gemini-2.5-flash",
                    "displayName": "Gemini 2.5 Flash",
                    "supportedGenerationMethods": ["generateContent", "countTokens"]
                }
            ]
        });
        let parsed = parse_list_models_response(&raw);
        assert_eq!(
            parsed,
            json!({
                "models": [
                    {
                        "name": "models/gemini-2.5-flash",
                        "display_name": "Gemini 2.5 Flash",
                        "supported_generation_methods": ["generateContent", "countTokens"]
                    }
                ]
            })
        );
    }

    #[test]
    fn http_error_extracts_message_and_scrubs_api_key() {
        let secret = "AIzaSySuperSecretKey999";
        let body = json!({
            "error": {
                "code": 400,
                "message": format!("API key {secret} is not valid."),
                "status": "INVALID_ARGUMENT"
            }
        })
        .to_string();
        let err = format_http_error(400, body.as_bytes(), secret, None);
        assert_eq!(err, "Gemini API HTTP 400: API key [REDACTED] is not valid.");
        assert!(!err.contains(secret));
    }

    #[test]
    fn proxy_validation_enforces_http_https_and_rejects_control_chars() {
        assert!(parse_proxy(&json!({})).unwrap().is_none());
        assert!(parse_proxy(&json!({"proxy": null})).unwrap().is_none());
        assert!(parse_proxy(&json!({"proxy": ""})).unwrap().is_none());
        assert!(
            parse_proxy(&json!({"proxy": "http://127.0.0.1:8080"}))
                .unwrap()
                .is_some()
        );
        assert!(
            parse_proxy(&json!({"proxy": "https://user:pass@proxy.example.com:8443"}))
                .unwrap()
                .is_some()
        );

        for bad in [
            "socks5://127.0.0.1:1080",
            "ftp://proxy.example.com:21",
            "proxy.example.com:8080",
            "http://proxy.example.com:8080\r\nX-Inject: 1",
            "http://proxy example.com:8080",
            " http://proxy.example.com:8080",
            "http://",
            "http://:8080",
            "http://user:pass@",
        ] {
            assert!(
                parse_proxy(&json!({"proxy": bad})).is_err(),
                "expected proxy '{bad}' to be rejected"
            );
        }
    }

    #[test]
    fn part_with_null_text_falls_back_to_inline_data() {
        let req = json!({
            "contents": [
                {
                    "role": "user",
                    "parts": [
                        {"text": null, "inline_data": {"mime_type": "image/png", "data_b64": "AQID"}},
                        {"inline_data": null, "text": "caption"}
                    ]
                }
            ]
        });
        let body = build_generate_content_body(&req).unwrap();
        assert_eq!(
            body["contents"][0]["parts"],
            json!([
                {"inlineData": {"mimeType": "image/png", "data": "AQID"}},
                {"text": "caption"}
            ])
        );
    }

    #[test]
    fn dispatch_rejects_missing_or_unknown_action() {
        assert!(dispatch(&json!({})).is_err());
        assert!(dispatch(&json!({"action": "delete_everything"})).is_err());
    }

    #[test]
    fn timeout_clamps_to_bounds() {
        assert_eq!(parse_timeout_secs(&json!({})), 60);
        assert_eq!(parse_timeout_secs(&json!({"timeout": 1})), 5);
        assert_eq!(parse_timeout_secs(&json!({"timeout": -10})), 5);
        assert_eq!(parse_timeout_secs(&json!({"timeout": 30})), 30);
        assert_eq!(parse_timeout_secs(&json!({"timeout": 30.2})), 31);
        assert_eq!(parse_timeout_secs(&json!({"timeout": 500})), 120);
    }

    #[test]
    fn api_key_validation_rejects_missing_and_header_injection() {
        assert!(parse_api_key(&json!({})).is_err());
        assert!(parse_api_key(&json!({"api_key": "   "})).is_err());
        let bad = "AIzaTest\r\nX-Evil: 1";
        let err = parse_api_key(&json!({"api_key": bad})).unwrap_err();
        assert!(!err.contains("AIzaTest"));
        assert_eq!(
            parse_api_key(&json!({"api_key": " AIzaValid123 "})).unwrap(),
            "AIzaValid123"
        );
    }
}
