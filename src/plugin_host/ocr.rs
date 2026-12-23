//! Sandboxed Tesseract OCR host adapter.

use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const MAX_INPUT_BYTES: usize = 16 * 1024 * 1024;
const MAX_B64_LEN: usize = MAX_INPUT_BYTES.div_ceil(3) * 4;
const MAX_OUTPUT_BYTES: usize = 256 * 1024;
const MAX_LANG_LEN: usize = 32;
const MAX_CONFIG_LEN: usize = 4096;
const MAX_PSM: u8 = 13;
const MAX_OEM: u8 = 3;
const OCR_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_ERR_CHARS: usize = 512;

pub(super) fn dispatch(
    files: &BTreeMap<String, (PathBuf, String)>,
    temp_dir: &mut Option<tempfile::TempDir>,
    req: &Value,
) -> Result<Value, String> {
    let action = req["action"].as_str().ok_or("Missing OCR action")?;
    match action {
        "image_to_string" => op_image_to_string(files, temp_dir, req),
        "get_languages" => op_get_languages(),
        _ => Err(format!("Unsupported OCR action: {action}")),
    }
}

#[derive(Debug, PartialEq, Eq)]
struct OcrOptions {
    lang: Option<String>,
    psm: Option<u8>,
    oem: Option<u8>,
}

fn io_error(e: std::io::Error) -> String {
    e.to_string()
}

fn ensure_temp_dir(temp_dir: &mut Option<tempfile::TempDir>) -> Result<&Path, String> {
    if temp_dir.is_none() {
        *temp_dir = Some(tempfile::tempdir().map_err(io_error)?);
    }
    Ok(temp_dir.as_ref().unwrap().path())
}

fn truncate_err(s: &str, max_chars: usize) -> String {
    let trimmed = s.trim();
    if trimmed.chars().count() <= max_chars {
        trimmed.to_owned()
    } else {
        let mut out: String = trimmed.chars().take(max_chars).collect();
        out.push_str("...");
        out
    }
}

fn validate_lang(lang: &str) -> Result<&str, String> {
    if lang.is_empty()
        || lang.len() > MAX_LANG_LEN
        || lang.starts_with('-')
        || !lang
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'+')
        || lang.split('+').any(str::is_empty)
    {
        return Err("Invalid OCR language".into());
    }
    Ok(lang)
}

fn parse_bounded_u8(v: Option<&Value>, max: u8, name: &str) -> Result<Option<u8>, String> {
    match v {
        None | Some(Value::Null) => Ok(None),
        Some(val) => {
            let n = val
                .as_i64()
                .ok_or_else(|| format!("Invalid {name}: expected integer 0..={max}"))?;
            if n < 0 || n > i64::from(max) {
                return Err(format!("{name} out of range: expected 0..={max}"));
            }
            Ok(Some(n as u8))
        }
    }
}

fn parse_ascii_u8_bounded(s: &str, max: u8) -> Option<u8> {
    if s.is_empty() || s.len() > 2 || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n: u8 = s.parse().ok()?;
    (n <= max).then_some(n)
}

fn parse_safe_config(config: &str) -> (Option<u8>, Option<u8>) {
    let mut psm = None;
    let mut oem = None;
    let mut tokens = config.split_ascii_whitespace().peekable();
    while let Some(tok) = tokens.next() {
        if tok == "--psm" {
            if let Some(&next) = tokens.peek()
                && let Some(val) = parse_ascii_u8_bounded(next, MAX_PSM)
            {
                psm = Some(val);
                tokens.next();
            }
        } else if let Some(raw) = tok.strip_prefix("--psm=") {
            if let Some(val) = parse_ascii_u8_bounded(raw, MAX_PSM) {
                psm = Some(val);
            }
        } else if tok == "--oem" {
            if let Some(&next) = tokens.peek()
                && let Some(val) = parse_ascii_u8_bounded(next, MAX_OEM)
            {
                oem = Some(val);
                tokens.next();
            }
        } else if let Some(raw) = tok.strip_prefix("--oem=") {
            if let Some(val) = parse_ascii_u8_bounded(raw, MAX_OEM) {
                oem = Some(val);
            }
        }
    }
    (psm, oem)
}

fn parse_options(req: &Value) -> Result<OcrOptions, String> {
    let lang = match req.get("lang") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let s = v.as_str().ok_or("Invalid OCR language: expected string")?;
            Some(validate_lang(s)?.to_owned())
        }
    };

    let explicit_psm = parse_bounded_u8(req.get("psm"), MAX_PSM, "psm")?;
    let explicit_oem = parse_bounded_u8(req.get("oem"), MAX_OEM, "oem")?;

    let (cfg_psm, cfg_oem) = match req.get("config") {
        None | Some(Value::Null) => (None, None),
        Some(v) => {
            let s = v.as_str().ok_or("Invalid OCR config: expected string")?;
            if s.len() > MAX_CONFIG_LEN {
                return Err("OCR config exceeds maximum length".into());
            }
            parse_safe_config(s)
        }
    };

    Ok(OcrOptions {
        lang,
        psm: explicit_psm.or(cfg_psm),
        oem: explicit_oem.or(cfg_oem),
    })
}

fn load_input_bytes(
    files: &BTreeMap<String, (PathBuf, String)>,
    req: &Value,
) -> Result<Vec<u8>, String> {
    let bytes = match (req.get("bytes_b64"), req.get("token")) {
        (Some(v), _) if !v.is_null() => {
            let b64 = v
                .as_str()
                .ok_or("Invalid bytes_b64: expected base64 string")?;
            if b64.len() > MAX_B64_LEN {
                return Err("OCR input exceeds 16 MiB limit".into());
            }
            let decoded = B64
                .decode(b64)
                .map_err(|e| format!("Invalid base64: {e}"))?;
            if decoded.len() > MAX_INPUT_BYTES {
                return Err("OCR input exceeds 16 MiB limit".into());
            }
            decoded
        }
        (_, Some(v)) if !v.is_null() => {
            let tok = v.as_str().ok_or("Invalid token: expected string")?;
            let (path, _) = files.get(tok).ok_or("FileNotFoundError")?;
            let meta = path.symlink_metadata().map_err(io_error)?;
            if !meta.is_file() {
                return Err("Invalid OCR input file".into());
            }
            if meta.len() > MAX_INPUT_BYTES as u64 {
                return Err("OCR input exceeds 16 MiB limit".into());
            }
            let file = File::open(path).map_err(io_error)?;
            let fmeta = file.metadata().map_err(io_error)?;
            if !fmeta.is_file() {
                return Err("Invalid OCR input file".into());
            }
            let mut buf = Vec::with_capacity((meta.len() as usize).min(MAX_INPUT_BYTES));
            file.take(MAX_INPUT_BYTES as u64 + 1)
                .read_to_end(&mut buf)
                .map_err(io_error)?;
            if buf.len() > MAX_INPUT_BYTES {
                return Err("OCR input exceeds 16 MiB limit".into());
            }
            buf
        }
        _ => return Err("Missing bytes_b64 or token".into()),
    };
    if bytes.is_empty() {
        return Err("Empty OCR input".into());
    }
    Ok(bytes)
}

// Reject non-image inputs so Tesseract never interprets the file as a batch list of host paths.
fn detect_image_extension(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]) {
        return Some("png");
    }
    if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        return Some("jpg");
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("webp");
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some("gif");
    }
    if bytes.starts_with(&[b'I', b'I', 0x2a, 0x00]) || bytes.starts_with(&[b'M', b'M', 0x00, 0x2a])
    {
        return Some("tif");
    }
    if bytes.len() >= 26
        && bytes.starts_with(b"BM")
        && bytes[6..10] == [0, 0, 0, 0]
        && matches!(
            u32::from_le_bytes([bytes[14], bytes[15], bytes[16], bytes[17]]),
            12 | 40 | 52 | 56 | 64 | 108 | 124
        )
    {
        return Some("bmp");
    }
    if bytes.starts_with(&[
        0x00, 0x00, 0x00, 0x0c, b'j', b'P', b' ', b' ', 0x0d, 0x0a, 0x87, 0x0a,
    ]) {
        return Some("jp2");
    }
    None
}

fn build_tesseract_args(input_name: &str, opts: &OcrOptions) -> Vec<String> {
    let mut args = vec![input_name.to_owned(), "stdout".to_owned()];
    if let Some(lang) = &opts.lang {
        args.push("-l".to_owned());
        args.push(lang.clone());
    }
    if let Some(psm) = opts.psm {
        args.push("--psm".to_owned());
        args.push(psm.to_string());
    }
    if let Some(oem) = opts.oem {
        args.push("--oem".to_owned());
        args.push(oem.to_string());
    }
    args
}

#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
fn limits(cmd: &mut Command) {
    use std::os::unix::process::CommandExt;
    #[repr(C)]
    struct Limit {
        soft: u64,
        hard: u64,
    }
    unsafe extern "C" {
        fn getrlimit(resource: i32, limit: *mut Limit) -> i32;
        fn setrlimit(resource: i32, limit: *const Limit) -> i32;
    }
    // Linux RLIMIT_CPU, RLIMIT_FSIZE and RLIMIT_AS. Only async-signal-safe
    // calls are permitted between fork and exec.
    unsafe {
        cmd.pre_exec(|| {
            for (resource, n) in [(0, 25), (1, MAX_INPUT_BYTES as u64 + 1), (9, 1536 << 20)] {
                let mut cur = Limit { soft: n, hard: n };
                let cap = if getrlimit(resource, &mut cur) == 0 {
                    n.min(cur.hard)
                } else {
                    n
                };
                if setrlimit(
                    resource,
                    &Limit {
                        soft: cap,
                        hard: cap,
                    },
                ) != 0
                {
                    return Err(std::io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
}

fn capture(mut pipe: impl Read) -> std::io::Result<String> {
    let mut buf = Vec::new();
    pipe.by_ref()
        .take(MAX_OUTPUT_BYTES as u64)
        .read_to_end(&mut buf)?;
    std::io::copy(&mut pipe, &mut std::io::sink())?;
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

fn execute_with_timeout(
    cmd: &mut Command,
    timeout: Duration,
) -> Result<(i32, String, String), String> {
    #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
    limits(cmd);
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(io_error)?;
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let out = thread::spawn(move || capture(stdout));
    let err = thread::spawn(move || capture(stderr));
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) if start.elapsed() < timeout => thread::sleep(Duration::from_millis(25)),
            result => {
                let _ = child.kill();
                let _ = child.wait();
                break Err(result
                    .err()
                    .map(io_error)
                    .unwrap_or_else(|| "OCR timeout".into()));
            }
        }
    };
    let out_res = out.join();
    let err_res = err.join();
    let status = status?;
    let stdout = out_res
        .map_err(|_| "OCR reader failed")?
        .map_err(io_error)?;
    let stderr = err_res
        .map_err(|_| "OCR reader failed")?
        .map_err(io_error)?;
    Ok((status.code().unwrap_or(-1), stdout, stderr))
}

fn execute(cmd: &mut Command) -> Result<(i32, String, String), String> {
    execute_with_timeout(cmd, OCR_TIMEOUT)
}

fn op_image_to_string(
    files: &BTreeMap<String, (PathBuf, String)>,
    temp_dir: &mut Option<tempfile::TempDir>,
    req: &Value,
) -> Result<Value, String> {
    let opts = parse_options(req)?;
    let bytes = load_input_bytes(files, req)?;
    let ext = detect_image_extension(&bytes).ok_or("Unsupported or unrecognized image format")?;

    let mut cmd = crate::native_deps::command("tesseract").ok_or("Tesseract OCR не установлен")?;

    let dir = ensure_temp_dir(temp_dir)?.to_path_buf();
    let work = tempfile::tempdir_in(&dir).map_err(io_error)?;
    let input_name = format!("input.{ext}");
    let input_path = work.path().join(&input_name);
    {
        let mut file = File::create_new(&input_path).map_err(io_error)?;
        file.write_all(&bytes).map_err(io_error)?;
        file.flush().map_err(io_error)?;
    }

    let args = build_tesseract_args(&input_name, &opts);
    cmd.current_dir(work.path())
        .env("OMP_THREAD_LIMIT", "1")
        .args(&args);

    let (code, stdout, stderr) = execute(&mut cmd)?;
    if code != 0 {
        let detail = truncate_err(&stderr, MAX_ERR_CHARS);
        return Err(if detail.is_empty() {
            format!("Tesseract OCR failed with exit code {code}")
        } else {
            format!("Tesseract OCR failed: {detail}")
        });
    }

    Ok(json!({ "text": stdout }))
}

fn parse_languages(stdout: &str, stderr: &str) -> Vec<String> {
    let source = if !stdout.trim().is_empty() {
        stdout
    } else {
        stderr
    };
    let mut lines = source.lines().map(str::trim).filter(|l| !l.is_empty());
    let mut langs = Vec::new();
    let mut saw_header = false;
    for line in lines.by_ref() {
        if line.starts_with("List of available languages") || line.ends_with(':') {
            saw_header = true;
            break;
        }
        langs.push(line.to_owned());
    }
    if saw_header {
        langs.clear();
        for line in lines {
            langs.push(line.to_owned());
        }
    }
    langs
}

fn op_get_languages() -> Result<Value, String> {
    let mut cmd = crate::native_deps::command("tesseract").ok_or("Tesseract OCR не установлен")?;
    cmd.env("OMP_THREAD_LIMIT", "1").arg("--list-langs");
    let (code, stdout, stderr) = execute(&mut cmd)?;
    if code != 0 {
        let detail = truncate_err(&stderr, MAX_ERR_CHARS);
        return Err(if detail.is_empty() {
            format!("Tesseract --list-langs failed with exit code {code}")
        } else {
            format!("Tesseract --list-langs failed: {detail}")
        });
    }
    let languages = parse_languages(&stdout, &stderr);
    Ok(json!({ "languages": languages }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const MINIMAL_PNG_HEADER: &[u8] = &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0x00];

    #[test]
    fn rejects_lang_injections_and_invalid_values() {
        for valid in [
            "eng",
            "rus+eng",
            "chi_sim+eng",
            "osd",
            "deu_frak",
            "a",
            &"a".repeat(MAX_LANG_LEN),
        ] {
            assert_eq!(validate_lang(valid), Ok(valid), "{valid}");
        }

        let too_long = "a".repeat(MAX_LANG_LEN + 1);
        for invalid in [
            "",
            "-c foo",
            "-l",
            "--psm",
            "-eng",
            "; id",
            "eng; id",
            "eng && id",
            "eng|cat /etc/passwd",
            "$(id)",
            "`id`",
            "../etc/passwd",
            "script/Latin",
            "eng\\rus",
            "eng rus",
            "eng\n-c",
            "eng\0",
            "+",
            "+eng",
            "eng+",
            "eng++rus",
            "рус",
            too_long.as_str(),
        ] {
            assert!(
                validate_lang(invalid).is_err(),
                "should reject: {invalid:?}"
            );
        }

        let files = BTreeMap::new();
        let mut temp = None;
        let sample_b64 = B64.encode(MINIMAL_PNG_HEADER);
        for bad_lang in [json!("-c foo"), json!("; id"), json!(123), json!(["eng"])] {
            let res = dispatch(
                &files,
                &mut temp,
                &json!({
                    "action": "image_to_string",
                    "bytes_b64": sample_b64,
                    "lang": bad_lang,
                }),
            );
            assert!(res.is_err(), "dispatch should reject lang {bad_lang}");
        }
        assert!(temp.is_none());
    }

    #[test]
    fn parses_safe_config_and_ignores_arbitrary_flags() {
        assert_eq!(parse_safe_config(""), (None, None));
        assert_eq!(parse_safe_config("--psm 6"), (Some(6), None));
        assert_eq!(parse_safe_config("--oem 1"), (None, Some(1)));
        assert_eq!(parse_safe_config("--psm 6 --oem 3"), (Some(6), Some(3)));
        assert_eq!(parse_safe_config("--psm=11 --oem=0"), (Some(11), Some(0)));
        assert_eq!(parse_safe_config("--psm 0 --oem 0"), (Some(0), Some(0)));
        assert_eq!(parse_safe_config("--psm 13 --oem 3"), (Some(13), Some(3)));
        assert_eq!(
            parse_safe_config(
                "--psm 6 -c debug_file=/tmp/pwn --tessdata-dir /etc --user-words /etc/passwd; id"
            ),
            (Some(6), None)
        );
        assert_eq!(
            parse_safe_config("-c tessedit_write_images=true --tessdata-dir /tmp hocr pdf"),
            (None, None)
        );
        assert_eq!(parse_safe_config("--psm 14 --oem 4"), (None, None));
        assert_eq!(parse_safe_config("--psm -1 --oem -2"), (None, None));
        assert_eq!(parse_safe_config("--psm 6;id --oem 1;id"), (None, None));
        assert_eq!(parse_safe_config("--psm --oem 2"), (None, Some(2)));
        assert_eq!(parse_safe_config("--psm +6 --oem +1"), (None, None));
        assert_eq!(parse_safe_config("--psm 3 --psm 7"), (Some(7), None));

        // Explicit psm/oem override config, while omitted fields fall back to config.
        let opts = parse_options(&json!({
            "lang": "rus+eng",
            "psm": 7,
            "config": "--psm 6 --oem 1 -c debug_file=/tmp/x"
        }))
        .unwrap();
        assert_eq!(
            opts,
            OcrOptions {
                lang: Some("rus+eng".into()),
                psm: Some(7),
                oem: Some(1),
            }
        );
        assert_eq!(
            build_tesseract_args("input.png", &opts),
            vec![
                "input.png",
                "stdout",
                "-l",
                "rus+eng",
                "--psm",
                "7",
                "--oem",
                "1"
            ]
        );

        // Out-of-range explicit psm/oem and invalid types are rejected.
        for bad_req in [
            json!({"psm": -1}),
            json!({"psm": 14}),
            json!({"psm": "6"}),
            json!({"psm": true}),
            json!({"oem": -1}),
            json!({"oem": 4}),
            json!({"oem": "1"}),
            json!({"config": 42}),
            json!({"config": "x".repeat(MAX_CONFIG_LEN + 1)}),
        ] {
            assert!(
                parse_options(&bad_req).is_err(),
                "should reject options: {bad_req}"
            );
        }
    }

    #[test]
    fn enforces_input_size_limit_and_regular_files() {
        let mut files = BTreeMap::new();
        let mut temp = None;

        // Oversized base64 rejected before decode.
        let huge_b64 = "A".repeat(MAX_B64_LEN + 4);
        assert!(
            dispatch(
                &files,
                &mut temp,
                &json!({"action": "image_to_string", "bytes_b64": huge_b64})
            )
            .is_err()
        );

        // Exact MAX_INPUT_BYTES + 1 byte rejected after decode.
        let mut over = vec![0u8; MAX_INPUT_BYTES + 1];
        over[..MINIMAL_PNG_HEADER.len()].copy_from_slice(MINIMAL_PNG_HEADER);
        let over_b64 = B64.encode(&over);
        assert!(
            load_input_bytes(&files, &json!({"bytes_b64": over_b64})).is_err(),
            "MAX_INPUT_BYTES + 1 must be rejected"
        );

        // Exact MAX_INPUT_BYTES accepted by loader.
        over.pop();
        let exact_b64 = B64.encode(&over);
        let loaded = load_input_bytes(&files, &json!({"bytes_b64": exact_b64})).unwrap();
        assert_eq!(loaded.len(), MAX_INPUT_BYTES);

        // Empty / invalid base64 / missing input rejected.
        assert!(load_input_bytes(&files, &json!({"bytes_b64": ""})).is_err());
        assert!(load_input_bytes(&files, &json!({"bytes_b64": "!!!"})).is_err());
        assert!(load_input_bytes(&files, &json!({})).is_err());
        assert!(load_input_bytes(&files, &json!({"token": "/etc/passwd"})).is_err());

        // Token checks: oversized sparse file, directory, symlink, and valid regular file.
        let dir = tempfile::tempdir().unwrap();

        let big_path = dir.path().join("big.png");
        let big_file = File::create(&big_path).unwrap();
        big_file.set_len(MAX_INPUT_BYTES as u64 + 1).unwrap();
        files.insert("@big".into(), (big_path, "big.png".into()));
        assert!(load_input_bytes(&files, &json!({"token": "@big"})).is_err());

        let sub_dir = dir.path().join("subdir");
        fs::create_dir(&sub_dir).unwrap();
        files.insert("@dir".into(), (sub_dir, "subdir".into()));
        assert!(load_input_bytes(&files, &json!({"token": "@dir"})).is_err());

        let ok_path = dir.path().join("ok.png");
        fs::write(&ok_path, MINIMAL_PNG_HEADER).unwrap();
        files.insert("@ok".into(), (ok_path.clone(), "ok.png".into()));
        assert_eq!(
            load_input_bytes(&files, &json!({"token": "@ok"})).unwrap(),
            MINIMAL_PNG_HEADER
        );

        #[cfg(unix)]
        {
            let link_path = dir.path().join("link.png");
            std::os::unix::fs::symlink(&ok_path, &link_path).unwrap();
            files.insert("@link".into(), (link_path, "link.png".into()));
            assert!(
                load_input_bytes(&files, &json!({"token": "@link"})).is_err(),
                "symlinks must be rejected"
            );
        }

        assert!(temp.is_none());
    }

    #[test]
    fn rejects_non_image_inputs_against_filelist_read() {
        for bad in [
            b"/etc/passwd\n".as_slice(),
            b"/tmp/secret.png\n".as_slice(),
            b"BM/etc/passwd\n".as_slice(),
            b"plain text".as_slice(),
        ] {
            assert_eq!(detect_image_extension(bad), None);
        }

        assert_eq!(detect_image_extension(MINIMAL_PNG_HEADER), Some("png"));
        assert_eq!(
            detect_image_extension(&[0xff, 0xd8, 0xff, 0xe0]),
            Some("jpg")
        );
        assert_eq!(
            detect_image_extension(b"RIFF\x00\x00\x00\x00WEBP"),
            Some("webp")
        );
        assert_eq!(detect_image_extension(b"GIF89a\x01\x00"), Some("gif"));
        assert_eq!(
            detect_image_extension(&[b'I', b'I', 0x2a, 0x00]),
            Some("tif")
        );
        assert_eq!(
            detect_image_extension(&[b'M', b'M', 0x00, 0x2a]),
            Some("tif")
        );

        let mut bmp = [0u8; 26];
        bmp[0..2].copy_from_slice(b"BM");
        bmp[14..18].copy_from_slice(&40u32.to_le_bytes());
        assert_eq!(detect_image_extension(&bmp), Some("bmp"));

        let files = BTreeMap::new();
        let mut temp = None;
        let res = dispatch(
            &files,
            &mut temp,
            &json!({
                "action": "image_to_string",
                "bytes_b64": B64.encode(b"/etc/passwd\n"),
            }),
        );
        assert!(res.is_err());
        assert!(temp.is_none());
    }

    #[test]
    fn parses_tesseract_list_langs_output() {
        assert_eq!(
            parse_languages(
                "List of available languages in \"/usr/share/tesseract-ocr/5/tessdata/\" (3):\neng\nosd\nrus\n",
                ""
            ),
            vec!["eng", "osd", "rus"]
        );
        assert_eq!(
            parse_languages("List of available languages (2):\r\neng\r\nrus\r\n", ""),
            vec!["eng", "rus"]
        );
        assert_eq!(
            parse_languages("List of available languages (0):\n", ""),
            Vec::<String>::new()
        );
        assert_eq!(
            parse_languages("", "List of available languages (2):\neng\nosd\n"),
            vec!["eng", "osd"]
        );
        assert_eq!(
            parse_languages(
                "Warning: something\nList of available languages (1):\neng\n",
                ""
            ),
            vec!["eng"]
        );
    }

    #[test]
    fn capture_enforces_256kib_limit() {
        let oversized = vec![b'x'; MAX_OUTPUT_BYTES + 4096];
        let captured = capture(&oversized[..]).unwrap();
        assert_eq!(captured.len(), MAX_OUTPUT_BYTES);
    }

    #[test]
    fn rejects_missing_or_unknown_action() {
        let files = BTreeMap::new();
        let mut temp = None;
        assert!(dispatch(&files, &mut temp, &json!({})).is_err());
        assert!(dispatch(&files, &mut temp, &json!({"action": "exec"})).is_err());
        assert!(temp.is_none());
    }

    #[cfg(unix)]
    #[test]
    fn execute_timeout_kills_process() {
        let mut cmd = Command::new("sleep");
        cmd.arg("5");
        let start = Instant::now();
        match execute_with_timeout(&mut cmd, Duration::from_millis(100)) {
            Err(msg) if msg == "OCR timeout" => {
                assert!(start.elapsed() < Duration::from_secs(2));
            }
            Err(msg) if msg.contains("No such file") => {}
            other => panic!("unexpected result: {other:?}"),
        }
    }

    #[test]
    fn get_languages_matches_tesseract_availability() {
        let files = BTreeMap::new();
        let mut temp = None;
        let res = dispatch(&files, &mut temp, &json!({"action": "get_languages"}));
        if crate::native_deps::command("tesseract").is_some() {
            let val = res.unwrap();
            assert!(val["languages"].is_array(), "{val}");
        } else {
            assert_eq!(res.unwrap_err(), "Tesseract OCR не установлен");
        }
    }
}
