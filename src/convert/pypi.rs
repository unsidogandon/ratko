//! Safe pure-Python (`*-none-any.whl`) auto-loader from PyPI without Python or `pip`.

use rustpython_parser::{Mode, Parse, Tok, ast, lexer};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{HashSet, VecDeque},
    fmt::Write as _,
    fs,
    io::{Cursor, Read},
    path::{Component, Path, PathBuf},
    sync::Mutex,
    time::{Duration, SystemTime},
};
use zip::ZipArchive;

const MAX_DETECTED_PACKAGES: usize = 12;
const MAX_TOTAL_PACKAGES: usize = 16;
const MAX_BFS_DEPTH: u8 = 2;
const HTTP_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_REDIRECTS: u32 = 2;
const MAX_JSON_BYTES: usize = 2 * 1024 * 1024;
const MAX_WHEEL_BYTES: usize = 10 * 1024 * 1024;
const MAX_WHEEL_FILES: usize = 512;
const MAX_WHEEL_UNPACKED_BYTES: usize = 16 * 1024 * 1024;
const MAX_ZIP_ENTRIES: usize = 8192;
const UNAVAILABLE_TTL: Duration = Duration::from_secs(24 * 60 * 60);
const PYPI_JSON_PREFIX: &str = "https://pypi.org/pypi/";
const WHEEL_URL_PREFIX: &str = "https://files.pythonhosted.org/";
const USER_AGENT: &str = "ratko-pypi/0.4";

const STDLIB_MODULES: &[&str] = &[
    "os",
    "sys",
    "re",
    "json",
    "html",
    "math",
    "time",
    "datetime",
    "random",
    "asyncio",
    "logging",
    "io",
    "typing",
    "collections",
    "itertools",
    "functools",
    "contextlib",
    "textwrap",
    "uuid",
    "pathlib",
    "dataclasses",
    "copy",
    "traceback",
    "inspect",
    "base64",
    "hashlib",
    "hmac",
    "shlex",
    "string",
    "enum",
    "tempfile",
    "urllib",
    "http",
    "email",
    "csv",
    "zipfile",
    "tarfile",
    "gzip",
    "bz2",
    "lzma",
    "ipaddress",
    "threading",
    "secrets",
    "abc",
    "struct",
    "codecs",
    "unicodedata",
    "decimal",
    "fractions",
    "statistics",
    "operator",
    "heapq",
    "bisect",
    "array",
    "queue",
    "socket",
    "ssl",
    "select",
    "signal",
    "errno",
    "ctypes",
    "platform",
    "locale",
    "calendar",
    "pprint",
    "warnings",
    "weakref",
    "gc",
    "atexit",
    "builtins",
    "__future__",
    "subprocess",
    "shutil",
    "sqlite3",
    "contextvars",
    "importlib",
    "types",
    "numbers",
    "glob",
    "fnmatch",
    "difflib",
    "argparse",
    "configparser",
    "mimetypes",
    "xml",
    "zlib",
    "binascii",
    "venv",
    "unittest",
    "doctest",
];

const USERBOT_MODULES: &[&str] = &[
    "loader",
    "utils",
    "hikka",
    "heroku",
    "ratko",
    "telethon",
    "herokutl",
    "hikkatl",
    "ataraxiatl",
];

const BUILTIN_ADAPTERS: &[&str] = &[
    "grapheme",
    "feedparser",
    "aiosqlite",
    "cloudscraper",
    "cachetools",
    "aiohttp",
    "requests",
    "httpx",
    "pil",
    "pillow",
    "google",
    "google-genai",
    "google-generativeai",
    "genai",
    "aiohttp-socks",
    "aiohttp-proxy",
    "cryptography",
    "urlextract",
    "pytesseract",
    "numpy",
    "ffmpeg",
    "ffmpeg-python",
    "python-ffmpeg",
    "imageio-ffmpeg",
    "aiofiles",
    "typing-extensions",
];

const NATIVE_C_PACKAGES: &[&str] = &[
    "cv2",
    "opencv-python",
    "opencv-python-headless",
    "pytgcalls",
    "py-tgcalls",
    "yt-dlp",
    "yt_dlp",
    "rapidocr-onnxruntime",
    "py7zr",
    "rarfile",
    "asyncpg",
    "torch",
    "tensorflow",
    "scipy",
    "lxml",
    "cryptg",
    "uvloop",
    "tgcrypto",
];

fn map_import_name(lower: &str) -> Option<&'static str> {
    match lower {
        "bs4" => Some("beautifulsoup4"),
        "yaml" => Some("pyyaml"),
        "dateutil" => Some("python-dateutil"),
        "dotenv" => Some("python-dotenv"),
        "jwt" => Some("pyjwt"),
        "slugify" => Some("python-slugify"),
        "docx" => Some("python-docx"),
        "pptx" => Some("python-pptx"),
        "telegram" => Some("python-telegram-bot"),
        "socks" => Some("pysocks"),
        "dns" => Some("dnspython"),
        "openssl" => Some("pyopenssl"),
        "serial" => Some("pyserial"),
        "markdown" => Some("markdown"),
        "fitz" => Some("pymupdf"),
        _ => None,
    }
}

fn normalize_name(raw: &str) -> String {
    raw.trim().to_ascii_lowercase().replace('_', "-")
}

fn is_valid_pkg_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.len() > 64 {
        return false;
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-'))
    {
        return false;
    }
    let first = bytes[0];
    let last = bytes[bytes.len() - 1];
    (first.is_ascii_lowercase() || first.is_ascii_digit())
        && (last.is_ascii_lowercase() || last.is_ascii_digit())
        && !name.contains("..")
}

fn is_excluded_single(name: &str) -> bool {
    STDLIB_MODULES.contains(&name)
        || USERBOT_MODULES.contains(&name)
        || BUILTIN_ADAPTERS.contains(&name)
        || NATIVE_C_PACKAGES.contains(&name)
}

fn is_excluded(raw_lower: &str, normalized: &str) -> bool {
    is_excluded_single(raw_lower) || is_excluded_single(normalized)
}

fn strip_brackets(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut depth = 0usize;
    for ch in s.chars() {
        match ch {
            '[' => depth += 1,
            ']' => depth = depth.saturating_sub(1),
            _ if depth == 0 => out.push(ch),
            _ => {}
        }
    }
    out
}

fn is_version_op_char(c: char) -> bool {
    matches!(c, '=' | '<' | '>' | '~' | '!')
}

fn record_detected_package(raw: &str, out: &mut Vec<String>) {
    if out.len() >= MAX_DETECTED_PACKAGES {
        return;
    }
    let raw_lower = raw.trim().to_ascii_lowercase();
    let norm = normalize_name(raw);
    if raw_lower.is_empty() || is_excluded(&raw_lower, &norm) {
        return;
    }
    let mapped = map_import_name(&raw_lower).unwrap_or(&norm);
    if !is_valid_pkg_name(mapped) || is_excluded(mapped, mapped) {
        return;
    }
    if !out.iter().any(|existing| existing == mapped) {
        out.push(mapped.to_owned());
    }
}

pub(super) fn detect_packages(src: &str) -> Vec<String> {
    let src = src.trim_start_matches('\u{feff}');
    let mut out = Vec::new();

    // Collect string literal spans so `# requires:` inside multiline strings is ignored.
    let mut strings = Vec::new();
    for (tok, span) in lexer::lex(src, Mode::Module).flatten() {
        if matches!(tok, Tok::String { .. }) {
            strings.push(span);
        }
    }

    let mut start = 0usize;
    for line in src.split_inclusive('\n') {
        let offset = start;
        start += line.len();
        let Some((key, values)) = line
            .trim_start()
            .strip_prefix('#')
            .and_then(|s| s.split_once(':'))
        else {
            continue;
        };
        if !key.trim().eq_ignore_ascii_case("requires") {
            continue;
        }
        let idx = strings.partition_point(|span| span.end().to_usize() <= offset);
        if strings
            .get(idx)
            .is_some_and(|span| span.start().to_usize() <= offset)
        {
            continue;
        }
        let clean = values.split('#').next().unwrap_or("");
        let clean = clean.split(';').next().unwrap_or("");
        let clean = strip_brackets(clean);
        let mut skip_next_version = false;
        for raw_tok in clean.split(|c: char| c.is_whitespace() || c == ',') {
            let tok = raw_tok.trim().trim_matches(|c| c == '"' || c == '\'');
            if tok.is_empty() {
                continue;
            }
            if skip_next_version {
                skip_next_version = false;
                if !tok.starts_with(is_version_op_char) {
                    continue;
                }
            }
            if tok.starts_with(is_version_op_char) {
                if tok.chars().all(is_version_op_char) {
                    skip_next_version = true;
                }
                continue;
            }
            let (name_part, rest) = match tok.find(is_version_op_char) {
                Some(pos) => (&tok[..pos], &tok[pos..]),
                None => (tok, ""),
            };
            if !rest.is_empty() && rest.chars().all(is_version_op_char) {
                skip_next_version = true;
            }
            if !name_part.bytes().any(|b| b.is_ascii_alphabetic()) {
                continue;
            }
            record_detected_package(name_part, &mut out);
            if out.len() >= MAX_DETECTED_PACKAGES {
                return out;
            }
        }
    }

    if let Ok(suite) = ast::Suite::parse(src, "<module>") {
        for stmt in &suite {
            match stmt {
                ast::Stmt::Import(imp) => {
                    for alias in &imp.names {
                        let root = alias.name.as_str().split('.').next().unwrap_or("");
                        record_detected_package(root, &mut out);
                        if out.len() >= MAX_DETECTED_PACKAGES {
                            return out;
                        }
                    }
                }
                ast::Stmt::ImportFrom(imp) => {
                    if imp.level.is_some_and(|l| l.to_u32() > 0) {
                        continue;
                    }
                    let Some(module) = imp.module.as_deref() else {
                        continue;
                    };
                    let root = module.split('.').next().unwrap_or("");
                    record_detected_package(root, &mut out);
                    if out.len() >= MAX_DETECTED_PACKAGES {
                        return out;
                    }
                }
                _ => {}
            }
        }
    }

    out
}

pub(super) async fn ensure(cache_dir: &Path, packages: &[String]) -> Vec<String> {
    if packages.is_empty() {
        return Vec::new();
    }
    let cache_dir = cache_dir.to_path_buf();
    let packages = packages.to_vec();
    tokio::task::spawn_blocking(move || {
        static LOCK: Mutex<()> = Mutex::new(());
        let _guard = match LOCK.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        ensure_blocking(&cache_dir, &packages)
    })
    .await
    .unwrap_or_else(|e| {
        eprintln!("pypi: worker join error: {e}");
        Vec::new()
    })
}

fn create_private_dir(path: &Path) -> std::io::Result<()> {
    let mut dirs = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        dirs.mode(0o700);
    }
    dirs.recursive(true).create(path)
}

fn build_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .https_only(true)
        .max_redirects(MAX_REDIRECTS)
        .timeout_global(Some(HTTP_TIMEOUT))
        .build()
        .into()
}

fn is_recently_unavailable(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    let Ok(modified) = meta.modified() else {
        return false;
    };
    match SystemTime::now().duration_since(modified) {
        Ok(age) => age < UNAVAILABLE_TTL,
        Err(_) => true,
    }
}

fn mark_unavailable(path: &Path, reason: &str) {
    if let Err(err) = fs::write(path, format!("{reason}\n")) {
        eprintln!(
            "pypi: failed to write unavailable marker {}: {err}",
            path.display()
        );
    }
}

enum FetchError {
    NotFound,
    Other(String),
}

fn fetch_pypi_json(agent: &ureq::Agent, pkg: &str) -> Result<Value, FetchError> {
    let url = format!("{PYPI_JSON_PREFIX}{pkg}/json");
    let mut resp = agent
        .get(&url)
        .header("User-Agent", USER_AGENT)
        .header("Accept", "application/json")
        .call()
        .map_err(|e| match e {
            ureq::Error::StatusCode(404 | 410) => FetchError::NotFound,
            other => FetchError::Other(other.to_string()),
        })?;
    let bytes = resp
        .body_mut()
        .with_config()
        .limit(MAX_JSON_BYTES as u64)
        .read_to_vec()
        .map_err(|e| FetchError::Other(e.to_string()))?;
    serde_json::from_slice(&bytes).map_err(|e| FetchError::Other(format!("invalid json: {e}")))
}

fn download_wheel(agent: &ureq::Agent, url: &str) -> Result<Vec<u8>, String> {
    if !url.starts_with(WHEEL_URL_PREFIX) || url.bytes().any(|b| b <= 0x20 || b == 0x7f) {
        return Err("disallowed wheel URL".into());
    }
    let mut resp = agent
        .get(url)
        .header("User-Agent", USER_AGENT)
        .call()
        .map_err(|e| e.to_string())?;
    resp.body_mut()
        .with_config()
        .limit(MAX_WHEEL_BYTES as u64)
        .read_to_vec()
        .map_err(|e| e.to_string())
}

struct WheelInfo {
    filename: String,
    url: String,
    sha256: String,
}

fn select_pure_python_wheel(meta: &Value) -> Option<WheelInfo> {
    let urls = meta.get("urls")?.as_array()?;
    let mut fallback: Option<WheelInfo> = None;
    for item in urls {
        if item.get("yanked").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        if item.get("packagetype").and_then(Value::as_str) != Some("bdist_wheel") {
            continue;
        }
        let Some(filename) = item.get("filename").and_then(Value::as_str) else {
            continue;
        };
        if !filename.ends_with("-none-any.whl") {
            continue;
        }
        let Some(url) = item.get("url").and_then(Value::as_str) else {
            continue;
        };
        if !url.starts_with(WHEEL_URL_PREFIX) || url.bytes().any(|b| b <= 0x20 || b == 0x7f) {
            continue;
        }
        let Some(size) = item.get("size").and_then(Value::as_u64) else {
            continue;
        };
        if size == 0 || size > MAX_WHEEL_BYTES as u64 {
            continue;
        }
        let Some(sha256) = item
            .get("digests")
            .and_then(|d| d.get("sha256"))
            .and_then(Value::as_str)
        else {
            continue;
        };
        if sha256.len() != 64 || !sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        let candidate = WheelInfo {
            filename: filename.to_owned(),
            url: url.to_owned(),
            sha256: sha256.to_owned(),
        };
        if filename.ends_with("-py3-none-any.whl") || filename.ends_with(".py3-none-any.whl") {
            return Some(candidate);
        }
        if fallback.is_none() {
            fallback = Some(candidate);
        }
    }
    fallback
}

fn verify_sha256(bytes: &[u8], expected_hex: &str) -> bool {
    if expected_hex.len() != 64 || !expected_hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return false;
    }
    let digest = Sha256::digest(bytes);
    let mut actual = String::with_capacity(64);
    for b in digest.iter() {
        let _ = write!(&mut actual, "{b:02x}");
    }
    actual.eq_ignore_ascii_case(expected_hex)
}

fn safe_wheel_py_path(raw_name: &str) -> Option<PathBuf> {
    if raw_name.is_empty()
        || !raw_name.ends_with(".py")
        || raw_name.starts_with('/')
        || raw_name.starts_with('\\')
        || raw_name.contains("..")
        || raw_name.contains('\\')
        || raw_name.contains('\0')
    {
        return None;
    }
    let mut path = PathBuf::new();
    let mut segments = raw_name.split('/').peekable();
    while let Some(seg) = segments.next() {
        let is_last = segments.peek().is_none();
        if seg.is_empty() || seg == "." || seg == ".." || seg.starts_with('.') {
            return None;
        }
        if seg.ends_with(".dist-info") || seg.ends_with(".data") {
            return None;
        }
        if !is_last && (seg == "tests" || seg.starts_with("test_")) {
            return None;
        }
        if is_last && seg.starts_with("test_") {
            return None;
        }
        path.push(seg);
    }
    if path.as_os_str().is_empty() || !path.components().all(|c| matches!(c, Component::Normal(_)))
    {
        return None;
    }
    Some(path)
}

fn check_no_symlink_components(base: &Path, rel: &Path) -> Result<(), String> {
    let mut cur = base.to_path_buf();
    for comp in rel.components() {
        cur.push(comp);
        if let Ok(meta) = fs::symlink_metadata(&cur)
            && meta.file_type().is_symlink()
        {
            return Err(format!("refusing symlink in cache path: {}", cur.display()));
        }
    }
    Ok(())
}

fn extract_wheel(wheel_bytes: &[u8], cache_dir: &Path) -> Result<usize, String> {
    let mut archive =
        ZipArchive::new(Cursor::new(wheel_bytes)).map_err(|e| format!("invalid zip: {e}"))?;
    if archive.len() > MAX_ZIP_ENTRIES {
        return Err(format!("too many zip entries: {}", archive.len()));
    }

    let mut staged: Vec<(PathBuf, Vec<u8>)> = Vec::new();
    let mut total_bytes = 0usize;

    for i in 0..archive.len() {
        let entry = archive
            .by_index(i)
            .map_err(|e| format!("zip entry error: {e}"))?;
        if entry.is_dir() || entry.is_symlink() {
            continue;
        }
        let Some(rel_path) = safe_wheel_py_path(entry.name()) else {
            continue;
        };
        if entry.enclosed_name().is_none() {
            continue;
        }
        if staged.len() >= MAX_WHEEL_FILES {
            return Err(format!(
                "wheel exceeds file limit ({MAX_WHEEL_FILES} .py files)"
            ));
        }
        let remaining = MAX_WHEEL_UNPACKED_BYTES.saturating_sub(total_bytes);
        let mut buf = Vec::new();
        entry
            .take((remaining as u64) + 1)
            .read_to_end(&mut buf)
            .map_err(|e| format!("zip read error: {e}"))?;
        if buf.len() > remaining {
            return Err(format!(
                "wheel exceeds unpacked size limit ({MAX_WHEEL_UNPACKED_BYTES} bytes)"
            ));
        }
        total_bytes += buf.len();
        staged.push((rel_path, buf));
    }

    for (rel_path, content) in &staged {
        check_no_symlink_components(cache_dir, rel_path)?;
        let target = cache_dir.join(rel_path);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("mkdir failed: {e}"))?;
        }
        fs::write(&target, content).map_err(|e| format!("write failed: {e}"))?;
    }

    Ok(staged.len())
}

fn parse_requires_dist(requires_dist: &[Value]) -> Vec<String> {
    let mut out = Vec::new();
    for item in requires_dist {
        let Some(raw) = item.as_str() else {
            continue;
        };
        let trimmed = raw.trim();
        if trimmed.is_empty()
            || trimmed.contains(';')
            || trimmed.contains("extra ==")
            || trimmed.contains("extra==")
            || trimmed.contains('@')
        {
            continue;
        }
        let name_part = trimmed
            .split(|c: char| {
                c.is_whitespace() || matches!(c, '[' | '(' | '=' | '<' | '>' | '~' | '!' | ',')
            })
            .next()
            .unwrap_or("");
        let raw_lower = name_part.to_ascii_lowercase();
        let norm = normalize_name(name_part);
        if !is_valid_pkg_name(&norm)
            || is_excluded(&raw_lower, &norm)
            || out.iter().any(|existing| existing == &norm)
        {
            continue;
        }
        out.push(norm);
    }
    out
}

fn ensure_blocking(cache_dir: &Path, packages: &[String]) -> Vec<String> {
    let installed_dir = cache_dir.join(".installed");
    let unavailable_dir = cache_dir.join(".unavailable");
    if let Err(err) = create_private_dir(cache_dir)
        .and_then(|()| create_private_dir(&installed_dir))
        .and_then(|()| create_private_dir(&unavailable_dir))
    {
        eprintln!(
            "pypi: failed to initialize cache directory {}: {err}",
            cache_dir.display()
        );
        return Vec::new();
    }

    let mut queue: VecDeque<(String, u8)> = VecDeque::new();
    let mut seen: HashSet<String> = HashSet::new();
    for raw in packages {
        let raw_lower = raw.trim().to_ascii_lowercase();
        let norm = normalize_name(raw);
        if !is_valid_pkg_name(&norm) || is_excluded(&raw_lower, &norm) {
            continue;
        }
        if seen.insert(norm.clone()) {
            queue.push_back((norm, 0));
        }
    }

    let mut agent: Option<ureq::Agent> = None;
    let mut fetched = 0usize;
    let mut installed_now = Vec::new();

    while let Some((pkg, depth)) = queue.pop_front() {
        let installed_marker = installed_dir.join(&pkg);
        if installed_marker.is_file() {
            continue;
        }
        let unavailable_marker = unavailable_dir.join(&pkg);
        if is_recently_unavailable(&unavailable_marker) {
            continue;
        }
        if fetched >= MAX_TOTAL_PACKAGES {
            break;
        }
        fetched += 1;

        let client = agent.get_or_insert_with(build_agent);
        let meta = match fetch_pypi_json(client, &pkg) {
            Ok(meta) => meta,
            Err(FetchError::NotFound) => {
                mark_unavailable(&unavailable_marker, "not-found");
                eprintln!("pypi: {pkg}: package not found on PyPI");
                continue;
            }
            Err(FetchError::Other(err)) => {
                eprintln!("pypi: {pkg}: metadata request failed: {err}");
                continue;
            }
        };

        let Some(wheel) = select_pure_python_wheel(&meta) else {
            mark_unavailable(&unavailable_marker, "no-pure-python-wheel");
            eprintln!("pypi: {pkg}: no compatible pure-Python wheel (*-none-any.whl)");
            continue;
        };

        let wheel_bytes = match download_wheel(client, &wheel.url) {
            Ok(bytes) => bytes,
            Err(err) => {
                eprintln!("pypi: {pkg}: failed to download {}: {err}", wheel.filename);
                continue;
            }
        };

        if !verify_sha256(&wheel_bytes, &wheel.sha256) {
            eprintln!("pypi: {pkg}: sha256 mismatch for {}", wheel.filename);
            continue;
        }

        if let Err(err) = extract_wheel(&wheel_bytes, cache_dir) {
            eprintln!("pypi: {pkg}: failed to unpack {}: {err}", wheel.filename);
            continue;
        }

        let _ = fs::remove_file(&unavailable_marker);
        if let Err(err) = fs::write(&installed_marker, format!("{}\n", wheel.filename)) {
            eprintln!("pypi: {pkg}: failed to write installed marker: {err}");
            continue;
        }
        installed_now.push(pkg);

        if depth < MAX_BFS_DEPTH
            && let Some(reqs) = meta
                .get("info")
                .and_then(|info| info.get("requires_dist"))
                .and_then(Value::as_array)
        {
            for dep in parse_requires_dist(reqs) {
                if seen.insert(dep.clone()) {
                    queue.push_back((dep, depth + 1));
                }
            }
        }
    }

    installed_now
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::Write;
    use zip::{ZipWriter, write::SimpleFileOptions};

    fn make_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        for &(name, data) in entries {
            writer
                .start_file(name, SimpleFileOptions::default())
                .unwrap();
            writer.write_all(data).unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    #[test]
    fn detect_packages_requires_and_imports() {
        let src = r#"
'''docstring
# requires: fake-in-docstring>=1.0
'''
# requires: beautifulsoup4>=4.12, python-dateutil[tz, dev]~=2.8, PyYAML == 6.0.1 # comment
# requires: markdown<4.0, ../bad-pkg, -U, git+https://example.com/repo.git
from .. import loader, utils
from .local import helper
import os
import bs4
from dateutil.parser import parse
import colorama
from rich.console import Console

try:
    import optional_inside_try
except ImportError:
    pass

def fn():
    import inside_function
"#;
        assert_eq!(
            detect_packages(src),
            vec![
                "beautifulsoup4",
                "python-dateutil",
                "pyyaml",
                "markdown",
                "colorama",
                "rich",
            ]
        );
    }

    #[test]
    fn detect_packages_maps_common_imports() {
        let part1 = "\
import bs4
import yaml
from dateutil import parser
import dotenv
import jwt
from slugify import slugify
import docx
import pptx
";
        assert_eq!(
            detect_packages(part1),
            vec![
                "beautifulsoup4",
                "pyyaml",
                "python-dateutil",
                "python-dotenv",
                "pyjwt",
                "python-slugify",
                "python-docx",
                "python-pptx",
            ]
        );

        let part2 = "\
import telegram
import socks
from dns import resolver
import OpenSSL
import serial
import markdown
import fitz
";
        assert_eq!(
            detect_packages(part2),
            vec![
                "python-telegram-bot",
                "pysocks",
                "dnspython",
                "pyopenssl",
                "pyserial",
                "markdown",
                "pymupdf",
            ]
        );
    }

    #[test]
    fn detect_packages_filters_stdlib_userbot_builtin_and_native() {
        let src = r#"
# requires: aiohttp requests>=2 httpx Pillow google-genai google-generativeai
# requires: aiohttp-socks aiohttp-proxy cryptography urlextract pytesseract numpy
# requires: ffmpeg-python python-ffmpeg imageio-ffmpeg aiofiles typing-extensions
# requires: opencv-python opencv-python-headless py-tgcalls yt-dlp rapidocr-onnxruntime
# requires: py7zr rarfile asyncpg torch tensorflow scipy lxml cryptg uvloop tgcrypto
from __future__ import annotations
import os, sys, re, json, html, math, time, datetime, random, asyncio
import logging, io, typing, collections, itertools, functools, contextlib
import textwrap, uuid, pathlib, dataclasses, copy, traceback, inspect
import base64, hashlib, hmac, shlex, string, enum, tempfile, urllib, http
import email, csv, zipfile, tarfile, gzip, bz2, lzma, ipaddress, threading
import secrets, abc, struct, codecs, unicodedata, decimal, fractions, statistics
import operator, heapq, bisect, array, queue, socket, ssl, select, signal, errno
import ctypes, platform, locale, calendar, pprint, warnings, weakref, gc, atexit
import builtins, subprocess, shutil, sqlite3, contextvars, importlib, types
import numbers, glob, fnmatch, difflib, argparse, configparser, mimetypes
import xml, zlib, binascii, venv, unittest, doctest
import loader, utils, hikka, heroku, ratko, telethon, herokutl, hikkatl, ataraxiatl
from PIL import Image
import google.genai
import genai
import aiohttp_socks
import aiohttp_proxy
import typing_extensions
import cv2
import pytgcalls
import yt_dlp
"#;
        assert!(detect_packages(src).is_empty());
    }

    #[test]
    fn detect_packages_enforces_limit_and_name_validation() {
        let long_name = "a".repeat(65);
        let mut src = format!("# requires: {long_name} valid..bad .dotstart dash-\n");
        for i in 1..=20 {
            src.push_str(&format!("import pkg{i}\n"));
        }
        let detected = detect_packages(&src);
        assert_eq!(detected.len(), MAX_DETECTED_PACKAGES);
        assert_eq!(detected[0], "pkg1");
        assert_eq!(detected[11], "pkg12");
    }

    #[test]
    fn extract_wheel_rejects_traversal_so_and_metadata() {
        let root = tempfile::tempdir().unwrap();
        let cache = root.path().join("cache");
        fs::create_dir_all(&cache).unwrap();

        let whl = make_zip(&[
            ("mypkg/__init__.py", b"VERSION = '1.0'\n"),
            ("mypkg/core.py", b"def hi(): return 42\n"),
            ("mypkg/testing.py", b"HELPER = True\n"),
            ("../evil.py", b"print('escaped')\n"),
            ("mypkg/../../escape.py", b"print('escaped2')\n"),
            ("/abs/evil.py", b"print('abs')\n"),
            ("mypkg/_native.so", b"\x7fELF"),
            ("mypkg/core.pyc", b"\x00\x00"),
            ("mypkg-1.0.dist-info/METADATA", b"Name: mypkg\n"),
            ("mypkg-1.0.dist-info/evil.py", b"x = 1\n"),
            ("mypkg-1.0.data/scripts/cli.py", b"x = 1\n"),
            ("tests/test_core.py", b"assert True\n"),
            ("test_root.py", b"assert True\n"),
            ("mypkg/tests/helper.py", b"x = 1\n"),
            ("mypkg/test_unit.py", b"x = 1\n"),
            (".installed/spoof.py", b"x = 1\n"),
        ]);

        let count = extract_wheel(&whl, &cache).unwrap();
        assert_eq!(count, 3);
        assert_eq!(
            fs::read_to_string(cache.join("mypkg/__init__.py")).unwrap(),
            "VERSION = '1.0'\n"
        );
        assert_eq!(
            fs::read_to_string(cache.join("mypkg/core.py")).unwrap(),
            "def hi(): return 42\n"
        );
        assert!(cache.join("mypkg/testing.py").is_file());

        assert!(!root.path().join("evil.py").exists());
        assert!(!root.path().join("escape.py").exists());
        assert!(!cache.join("mypkg/_native.so").exists());
        assert!(!cache.join("mypkg/core.pyc").exists());
        assert!(!cache.join("mypkg-1.0.dist-info").exists());
        assert!(!cache.join("mypkg-1.0.data").exists());
        assert!(!cache.join("tests").exists());
        assert!(!cache.join("test_root.py").exists());
        assert!(!cache.join("mypkg/tests").exists());
        assert!(!cache.join("mypkg/test_unit.py").exists());
        assert!(!cache.join(".installed/spoof.py").exists());
    }

    #[test]
    fn extract_wheel_enforces_file_limit() {
        let dir = tempfile::tempdir().unwrap();
        let names: Vec<String> = (0..=MAX_WHEEL_FILES)
            .map(|i| format!("bigpkg/m{i}.py"))
            .collect();
        let entries: Vec<(&str, &[u8])> = names
            .iter()
            .map(|n| (n.as_str(), b"x=1\n".as_slice()))
            .collect();
        let whl = make_zip(&entries);
        assert!(extract_wheel(&whl, dir.path()).is_err());
        assert!(!dir.path().join("bigpkg").exists());
    }

    #[test]
    fn parse_requires_dist_skips_extras_markers_and_excluded() {
        let reqs = json!([
            "soupsieve>1.2",
            "charset-normalizer (<4,>=2)",
            "PyYAML[full]>=6.0",
            "python_dateutil>=2.8",
            "lxml>=4.9; extra == \"lxml\"",
            "pytest>=7.0 ; extra == 'test'",
            "colorama; sys_platform == 'win32'",
            "tomli>=1.1; python_version < '3.11'",
            "requests>=2.31",
            "typing-extensions>=4.0",
            "lxml>=4.9",
            "soupsieve<3.0",
            "direct @ https://example.com/direct.whl"
        ]);
        let parsed = parse_requires_dist(reqs.as_array().unwrap());
        assert_eq!(
            parsed,
            vec![
                "soupsieve",
                "charset-normalizer",
                "pyyaml",
                "python-dateutil"
            ]
        );
    }

    #[test]
    fn select_wheel_and_verify_sha256() {
        let valid_sha = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";
        assert!(verify_sha256(b"hello", valid_sha));
        assert!(verify_sha256(b"hello", &valid_sha.to_uppercase()));
        assert!(!verify_sha256(b"world", valid_sha));
        assert!(!verify_sha256(b"hello", "not-a-sha"));

        let meta = json!({
            "urls": [
                {
                    "filename": "demo-1.0-cp312-cp312-manylinux_x86_64.whl",
                    "packagetype": "bdist_wheel",
                    "url": "https://files.pythonhosted.org/packages/demo-1.0-cp312.whl",
                    "size": 1000,
                    "digests": { "sha256": valid_sha }
                },
                {
                    "filename": "demo-1.0-py3-none-any.whl",
                    "packagetype": "bdist_wheel",
                    "url": "https://evil.example.com/demo-1.0-py3-none-any.whl",
                    "size": 1000,
                    "digests": { "sha256": valid_sha }
                },
                {
                    "filename": "demo-1.0-py3-none-any.whl",
                    "packagetype": "bdist_wheel",
                    "url": "https://files.pythonhosted.org/packages/demo-1.0-py3-none-any.whl",
                    "size": 2048,
                    "digests": { "sha256": valid_sha }
                }
            ]
        });
        let wheel = select_pure_python_wheel(&meta).unwrap();
        assert_eq!(wheel.filename, "demo-1.0-py3-none-any.whl");
        assert!(wheel.url.starts_with(WHEEL_URL_PREFIX));
        assert_eq!(wheel.sha256, valid_sha);

        let c_only = json!({
            "urls": [
                {
                    "filename": "native-1.0-cp312-cp312-manylinux_x86_64.whl",
                    "packagetype": "bdist_wheel",
                    "url": "https://files.pythonhosted.org/packages/native.whl",
                    "size": 1000,
                    "digests": { "sha256": valid_sha }
                }
            ]
        });
        assert!(select_pure_python_wheel(&c_only).is_none());
    }

    #[tokio::test]
    async fn ensure_skips_cached_and_invalid_without_network() {
        let dir = tempfile::tempdir().unwrap();
        let installed = dir.path().join(".installed");
        let unavailable = dir.path().join(".unavailable");
        fs::create_dir_all(&installed).unwrap();
        fs::create_dir_all(&unavailable).unwrap();
        fs::write(
            installed.join("already-ok"),
            b"already_ok-1.0-py3-none-any.whl\n",
        )
        .unwrap();
        fs::write(unavailable.join("c-only-pkg"), b"no-pure-python-wheel\n").unwrap();

        let added = ensure(
            dir.path(),
            &[
                "already-ok".into(),
                "c-only-pkg".into(),
                "../evil".into(),
                "os".into(),
                "requests".into(),
            ],
        )
        .await;
        assert!(added.is_empty());
    }
}
