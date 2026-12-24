//! Python AST → Rust → WASM. The compatibility SDK is shared by generated sources.
mod bundle;
mod compact;
mod deps;
mod pypi;
mod transpile;
pub(crate) use transpile::tl_api::forum_signature;
pub(crate) use transpile::tl_schema::counts as schema_counts;

use std::{fs, path::Path, process::Stdio, time::Duration};
type Result<T> = std::result::Result<T, String>;
const LIMIT: usize = 2 * 1024 * 1024;

#[cfg(test)]
fn generate(src: &str) -> Result<String> {
    generate_with_pylibs(src, None)
}

fn generate_with_pylibs(src: &str, pylibs: Option<&Path>) -> Result<String> {
    if src.len() > LIMIT {
        return Err("Лимит исходника — 2 МиБ".into());
    }
    compact::generate(src).map_or_else(
        || match pylibs {
            Some(dir) => transpile::transpile_with(src, |s| bundle::resolve_suite(s, dir)),
            None => transpile::transpile(src),
        },
        Ok,
    )
}

pub fn worker() -> Result<()> {
    let src = fs::read_to_string("input.py").map_err(|_| "Нужен исходник UTF-8")?;
    let pylibs = std::env::var_os("RATKO_PYLIBS").map(std::path::PathBuf::from);
    if std::env::args().nth(2).as_deref() == Some("--prepare-libraries") {
        let root = pylibs
            .as_deref()
            .ok_or("Укажи RATKO_PYLIBS для кэша библиотек")?;
        return bundle::prepare_libraries(&src, root);
    }
    match generate_with_pylibs(src.trim_start_matches('\u{feff}'), pylibs.as_deref()) {
        Ok(code) => {
            let packages = deps::packages(&src);
            fs::write(
                "packages.txt",
                packages.into_iter().collect::<Vec<_>>().join("\n"),
            )
            .map_err(|e| e.to_string())?;
            write_module(Path::new("."), &code)
        }
        Err(error) => fs::write("reason.txt", error),
    }
    .map_err(|e| e.to_string())
}

fn write_module(dir: &Path, code: &str) -> std::io::Result<()> {
    if uses_compat(code.as_bytes()) {
        fs::write(dir.join("ratko_compat.rs"), transpile::sdk())?;
        let disabled = transpile::unused_features(code);
        fs::write(dir.join("features.txt"), disabled.join("\n"))?;
    }
    fs::write(dir.join("module.rs"), code)
}

pub fn uses_compat(source: &[u8]) -> bool {
    source.splitn(3, |&b| b == b'\n').nth(1) == Some(transpile::SDK_IMPORT.trim_end().as_bytes())
}

pub fn standalone(source: Vec<u8>) -> Result<Vec<u8>> {
    if !uses_compat(&source) {
        return Ok(source);
    }
    let text = String::from_utf8(source).map_err(|e| e.to_string())?;
    Ok(text
        .replacen(transpile::SDK_IMPORT, &transpile::sdk(), 1)
        .into_bytes())
}

async fn process(
    dir: &Path,
    program: &Path,
    args: &[&str],
    timeout_s: u64,
    pylibs: Option<&Path>,
) -> Result<()> {
    let mut cmd = tokio::process::Command::new(program);
    cmd.current_dir(dir)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(p) = pylibs {
        cmd.env("RATKO_PYLIBS", p);
    }
    let output = tokio::time::timeout(Duration::from_secs(timeout_s), cmd.output())
        .await
        .map_err(|_| "Превышено время конвертации")?
        .map_err(|e| e.to_string())?;
    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr);
        let first = err
            .lines()
            .find(|l| l.contains("error"))
            .unwrap_or_else(|| err.trim())
            .chars()
            .take(220)
            .collect::<String>();
        if first.is_empty() {
            return Err(
                "Ошибка разбора или сборки. Проверь rustc и цель wasm32-unknown-unknown".into(),
            );
        }
        return Err(format!("Ошибка сборки Rust: {first}"));
    }
    Ok(())
}

pub fn sdk_source() -> Vec<u8> {
    transpile::sdk().into_bytes()
}

pub async fn convert(bytes: &[u8], native_only: bool) -> Result<(Vec<u8>, Vec<u8>)> {
    if bytes.len() > LIMIT {
        return Err("Лимит исходника — 2 МиБ".into());
    }
    let pylibs = std::env::current_dir()
        .map(|d| d.join(".ratko/pylibs"))
        .unwrap_or_else(|_| Path::new(".ratko/pylibs").to_path_buf());
    if !native_only && let Ok(text) = std::str::from_utf8(bytes) {
        if text.contains("import_lib") {
            let root = pylibs.clone();
            let source = text.to_owned();
            tokio::task::spawn_blocking(move || bundle::prepare_libraries(&source, &root))
                .await
                .map_err(|e| e.to_string())??;
        }
        let needed = pypi::detect_packages(text);
        if !needed.is_empty() {
            let installed = pypi::ensure(&pylibs, &needed).await;
            if !installed.is_empty() {
                println!("PyPI pure-Python: {}", installed.join(", "));
            }
        }
    }
    let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
    let path = dir.path();
    fs::write(path.join("input.py"), bytes).map_err(|e| e.to_string())?;
    process(
        path,
        &std::env::current_exe().map_err(|e| e.to_string())?,
        &["--convert-worker"],
        45,
        Some(&pylibs),
    )
    .await?;
    if let Ok(reason) = fs::read_to_string(path.join("reason.txt")) {
        return Err(reason);
    }
    if native_only && path.join("ratko_compat.rs").exists() {
        return Err(
            "Для этого кода пока нужен слой совместимости. В режиме --native модуль не установлен."
                .into(),
        );
    }
    let packages = fs::read_to_string(path.join("packages.txt")).map_err(|e| e.to_string())?;
    let result = compile(path).await?;
    if !packages.is_empty() {
        crate::native_deps::ensure(&packages.lines().map(String::from).collect::<Vec<_>>()).await?;
    }
    Ok(result)
}

async fn compile(path: &Path) -> Result<(Vec<u8>, Vec<u8>)> {
    let rs_size = fs::metadata(path.join("module.rs"))
        .map(|m| m.len())
        .unwrap_or(0);
    let lto = if rs_size > 256 * 1024 {
        "lto=thin"
    } else {
        "lto=fat"
    };
    let mut owned_args: Vec<String> = vec![
        "--edition".into(),
        "2024".into(),
        "--crate-type".into(),
        "cdylib".into(),
        "--target".into(),
        "wasm32-unknown-unknown".into(),
        "-C".into(),
        "opt-level=z".into(),
        "-C".into(),
        lto.into(),
        "-C".into(),
        "codegen-units=1".into(),
        "-C".into(),
        "strip=symbols".into(),
        "-C".into(),
        "panic=abort".into(),
        "--remap-path-prefix".into(),
        format!("{}=", path.display()),
        "--remap-path-prefix".into(),
        "/root=/r".into(),
    ];
    if let Ok(feats) = fs::read_to_string(path.join("features.txt")) {
        for flag in feats.lines().map(str::trim).filter(|s| !s.is_empty()) {
            owned_args.push("--cfg".into());
            owned_args.push(flag.to_owned());
        }
    }
    owned_args.push("module.rs".into());
    owned_args.push("-o".into());
    owned_args.push("module.wasm".into());
    let arg_refs: Vec<&str> = owned_args.iter().map(String::as_str).collect();
    process(path, Path::new("rustc"), &arg_refs, 300, None).await?;
    let read = |name: &str| fs::read(path.join(name)).map_err(|e| e.to_string());
    Ok((read("module.wasm")?, read("module.rs")?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    type Dict = BTreeMap<String, String>;

    const SAMPLE: &str = r#"
from .. import loader, utils
@loader.tds
class WelcomeMod(loader.Module):
    strings = {"name": "Welcome", "hi": "Привет, {}!"}
    @loader.command()
    async def welcome(self, message):
        """Приветствие"""
        who = utils.get_args_raw(message).strip() or "мир"
        await utils.answer(message, self.strings("hi").format(who))
    async def shoutcmd(self, m):
        args = utils.get_args_raw(m)
        if not args:
            return await utils.answer(m, "Нет текста")
        await m.edit(f"Ответ: {args.upper()}")
"#;

    #[test]
    fn module_diagnostics() {
        assert!(generate("# empty").unwrap_err().contains("пуст"));
        assert!(
            generate("class Other(BasePlugin): pass")
                .unwrap_err()
                .contains("Other(BasePlugin)")
        );
        assert!(
            generate("print(1)")
                .unwrap_err()
                .contains("верхнего уровня")
        );
    }

    #[test]
    fn unsupported_code_rejects_whole_plugin() {
        let with_cv2 = format!("import cv2\n{SAMPLE}");
        assert!(generate(&with_cv2).unwrap_err().contains("Строка"));
        assert!(generate(&SAMPLE.replace("args.upper()", "unknown(args)")).is_err());
        assert!(generate("print('no')").is_err());
    }

    #[tokio::test]
    #[ignore = "requires rustc with wasm32-unknown-unknown"]
    async fn pil_urlextract_optional_import_and_loop() {
        let src = r#"
import io
from PIL import Image, ImageDraw
from urlextract import URLExtract
from .. import loader, utils

try:
    import py7zr
    HAS_7Z = True
except ImportError:
    HAS_7Z = False

class MediaSuite(loader.Module):
    strings = {"name": "MediaSuite"}

    @loader.loop(interval=15, autostart=True)
    async def tick_job(self):
        await utils.answer(self.make_msg(), "tick")

    async def imgdemo123cmd(self, message):
        base = Image.new("RGBA", (16, 16), (10, 20, 30, 255))
        mask = Image.new("L", (16, 16), 0)
        ImageDraw.Draw(mask).ellipse((0, 0, 15, 15), fill=255)
        fg = Image.new("RGBA", (16, 16), (200, 100, 50, 255))
        out = Image.composite(fg, base, mask).resize((8, 8), Image.LANCZOS)
        buf = io.BytesIO()
        out.save(buf, format="PNG")
        reopened = Image.open(buf)
        urls = URLExtract().find_urls("visit https://example.org/a and example.com")
        local_ok = "reopened" in locals() and "missing_var" not in locals()
        await utils.answer(
            message,
            f"{reopened.size[0]}x{reopened.size[1]}:{len(buf.getvalue())>20}:{len(urls)}:{HAS_7Z}:{local_ok}",
        )
"#;
        let dir = tempfile::tempdir().unwrap();
        write_module(dir.path(), &generate(src).unwrap()).unwrap();
        let (bytes, _) = compile(dir.path()).await.unwrap();
        let mut plugins = crate::plugins::Plugins::open(&dir.path().join("installed")).unwrap();
        let id = plugins.install(&bytes, &Dict::new()).unwrap();
        let p = &plugins.items[&id];
        assert_eq!(p.info.loops.len(), 1);
        assert_eq!(p.info.loops[0].name, "tick_job");
        assert_eq!(p.info.loops[0].interval, 15);
        assert!(p.info.loops[0].autostart);
        let reply = p.call("imgdemo123", "", &Dict::new()).unwrap();
        assert_eq!(reply, "8x8:True:2:False:True");
    }

    #[tokio::test]
    #[ignore = "requires rustc with wasm32-unknown-unknown"]
    async fn crypto_sqlite_numpy_genai_roundtrip() {
        let src = r#"
import sqlite3
import numpy as np
from cryptography.fernet import Fernet
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey, Ed25519PublicKey
from cryptography.hazmat.primitives.serialization import Encoding, NoEncryption, PrivateFormat, PublicFormat
from cryptography.exceptions import InvalidSignature
from google import genai
from google.genai import types as gtypes
from aiohttp_socks import ProxyConnector
from .. import loader, utils

class DepsSuite(loader.Module):
    strings = {"name": "DepsSuite"}

    async def depdemo123cmd(self, message):
        key = Fernet.generate_key()
        f = Fernet(key)
        tok = f.encrypt(b"secret-payload")
        plain = f.decrypt(tok).decode("utf-8")

        sk = Ed25519PrivateKey.generate()
        pub_raw = sk.public_key().public_bytes(Encoding.Raw, PublicFormat.Raw)
        sig = sk.sign(b"hello")
        pk = Ed25519PublicKey.from_public_bytes(pub_raw)
        pk.verify(sig, b"hello")
        bad_caught = False
        try:
            pk.verify(sig, b"tampered")
        except InvalidSignature:
            bad_caught = True

        conn = sqlite3.connect(":memory:")
        conn.row_factory = sqlite3.Row
        conn.execute("CREATE TABLE items (id INTEGER PRIMARY KEY, name TEXT)")
        conn.execute("INSERT INTO items (name) VALUES (?)", ("ratko",))
        row = conn.execute("SELECT id, name FROM items WHERE name = :n", {"n": "ratko"}).fetchone()
        db_val = f"{row['id']}:{row['name']}"
        conn.close()

        arr = np.array([2, 4, 6, 8])
        avg = int(np.mean(arr))
        part = gtypes.Part.from_text(text="hi")
        pc = ProxyConnector.from_url("http://1.2.3.4:8080")
        await utils.answer(message, f"{plain}|{bad_caught}|{db_val}|{avg}|{part.text}|{pc.url}")
"#;
        let dir = tempfile::tempdir().unwrap();
        write_module(dir.path(), &generate(src).unwrap()).unwrap();
        let (bytes, _) = compile(dir.path()).await.unwrap();
        let mut plugins = crate::plugins::Plugins::open(&dir.path().join("installed")).unwrap();
        let id = plugins.install(&bytes, &Dict::new()).unwrap();
        let reply = plugins.items[&id]
            .call("depdemo123", "", &Dict::new())
            .unwrap();
        assert_eq!(
            reply,
            "secret-payload|True|1:ratko|5|hi|http://1.2.3.4:8080"
        );
    }

    #[tokio::test]
    #[ignore = "requires rustc with wasm32-unknown-unknown"]
    async fn pypi_bundle_multifile_roundtrip() {
        let pylibs = tempfile::tempdir().unwrap();
        let pkg = pylibs.path().join("mylib");
        fs::create_dir_all(&pkg).unwrap();
        fs::write(
            pkg.join("helper.py"),
            "FACTOR = 3\ndef scale(n):\n    return n * FACTOR\n",
        )
        .unwrap();
        fs::write(
            pkg.join("__init__.py"),
            "from .helper import scale\nclass Box:\n    def __init__(self, v):\n        self.v = scale(v)\n    def label(self):\n        return f'box:{self.v}'\ndef combine(a, b):\n    return scale(a) + b\n",
        )
        .unwrap();
        let src = r#"
import mylib
from mylib import Box
from .. import loader, utils

FACTOR = 99

class BundleDemo(loader.Module):
    strings = {"name": "BundleDemo"}

    async def bundledemo123cmd(self, message):
        b = Box(4)
        total = mylib.combine(5, 2)
        await utils.answer(message, f"{b.label()}|{total}|{FACTOR}")
"#;
        let dir = tempfile::tempdir().unwrap();
        let code = generate_with_pylibs(src, Some(pylibs.path())).unwrap();
        write_module(dir.path(), &code).unwrap();
        let (bytes, _) = compile(dir.path()).await.unwrap();
        let mut plugins = crate::plugins::Plugins::open(&dir.path().join("installed")).unwrap();
        let id = plugins.install(&bytes, &Dict::new()).unwrap();
        let reply = plugins.items[&id]
            .call("bundledemo123", "", &Dict::new())
            .unwrap();
        assert_eq!(reply, "box:12|17|99");
    }

    #[tokio::test]
    #[ignore = "requires rustc with wasm32-unknown-unknown"]
    async fn builtin_classmethods_locks_and_local_class() {
        let src = r#"
import asyncio
import threading
import re
from .. import loader, utils

class ExtrasDemo(loader.Module):
    strings = {"name": "ExtrasDemo"}

    def __init__(self):
        self.sem = asyncio.Semaphore(2)
        self.lock = threading.Lock()
        self.pat = re.compile(r"(?<![A-Za-z0-9_])sk-[A-Za-z0-9]{4}(?![A-Za-z0-9_])")

    async def extras123cmd(self, message):
        class LocalBox:
            def __init__(self, x):
                self.x = x
            def dbl(self):
                return self.x * 2
        uniq = list(dict.fromkeys(["a", "b", "a", "c"]))
        tr = "abc".translate(str.maketrans("ab", "XY"))
        hx = int.from_bytes(bytes.fromhex("0102"), "big")
        async with self.sem:
            with self.lock:
                found = bool(self.pat.search("key sk-1234 ok"))
        await utils.answer(message, f"{''.join(uniq)}|{tr}|{hx}|{LocalBox(7).dbl()}|{found}")
"#;
        let dir = tempfile::tempdir().unwrap();
        write_module(dir.path(), &generate(src).unwrap()).unwrap();
        let (bytes, _) = compile(dir.path()).await.unwrap();
        let mut plugins = crate::plugins::Plugins::open(&dir.path().join("installed")).unwrap();
        let id = plugins.install(&bytes, &Dict::new()).unwrap();
        let reply = plugins.items[&id]
            .call("extras123", "", &Dict::new())
            .unwrap();
        assert_eq!(reply, "abc|XYc|258|14|True");
    }

    #[tokio::test]
    #[ignore = "requires rustc with wasm32-unknown-unknown"]
    async fn handlers_registry_and_db_roundtrip() {
        let src = r#"
from .. import loader, utils
from ..pointers import PointerDict
from datetime import datetime, timedelta
import feedparser
import grapheme
import emoji
distinct = getattr(emoji, "distinct_emoji_list", None)
import uuid
import logging
class Storage:
    def __init__(self, read, write):
        self.read = read
        self.write = write
    def test(self):
        self.write("count", 42)
        return self.read("count", 0)
class Sample(loader.Module):
    strings = {"name":"Sample"}
    async def client_ready(self, client, db):
        self.config = loader.ModuleConfig("value", 7, "Value")
        self.storage = Storage(self.get, self.set)
        setattr(self, "items", PointerDict(db, module="sample", key="items", default={}))
    async def sanitycmd(self, message):
        self.items["key"] = "value"
        copy = PointerDict(self.db, module="sample", key="items", default={})
        dt = datetime(2024,2,29) + timedelta(days=1)
        diff = abs(datetime(2024,2,27) - dt)
        rss = feedparser.parse("<rss><channel><item><title>a &amp; b</title></item></channel></rss>")
        name = self.lookup("Loader").name
        await utils.answer(message, f"{self.storage.test()}|{copy['key']}|{dt.month}|{diff.days}|{rss.entries[0].title}|{name}|{self.config['value']}")
    async def gallerycmd(self,message):
        await self.inline.gallery(message,["https://example.org/a","https://example.org/b"],caption=["start",grapheme.slice("🇷🇺abc",0,1)])
    async def compatcmd(self,message):
        if distinct("a👩‍💻1👩‍💻🇷🇺") != ["👩‍💻","🇷🇺"]:
            raise ValueError("emoji segmentation")
        await self.invoke("fconfig", "Sample value 12")
        handler = logging.StreamHandler()
        handler.setFormatter(logging.Formatter("%(message)s"))
        log = logging.getLogger("demo")
        log.addHandler(handler)
        key = uuid.uuid4()
        try:
            int("no")
        except ValueError as exc:
            msg = exc.args[0]
        await utils.answer(message, f"{len(key.hex)}|{len(str(key))}|{self.config['value']}|{'Straße'.casefold()}|{len(msg)>0}")
    async def cfgmenucmd(self,message):
        await self.allmodules.commands["config"](message)
    async def numbercmd(self,message):
        args = utils.get_args(message)
        n = int(args[0])
        await utils.answer(message,str(n+1))
    async def caughtcmd(self,message):
        try:
            n = int(utils.get_args_raw(message))
        except ValueError:
            await utils.answer(message,"custom")
    async def brokencmd(self,message):
        data = []
        await utils.answer(message,data[0])
"#;
        let dir = tempfile::tempdir().unwrap();
        write_module(dir.path(), &generate(src).unwrap()).unwrap();
        let (bytes, _) = compile(dir.path()).await.unwrap();
        let mut plugins = crate::plugins::Plugins::open(&dir.path().join("installed")).unwrap();
        let id = plugins.install(&bytes, &Dict::new()).unwrap();
        let (reply, _) = plugins.items[&id]
            .preview("sanity", "", &Dict::new(), None, 1)
            .unwrap();
        assert_eq!(reply, "42|value|3|3|a & b|loader|7");
        let (reply, _) = plugins.items[&id]
            .preview("compat", "", &Dict::new(), None, 1)
            .unwrap();
        assert_eq!(reply, "32|36|12|strasse|True");
        let preview = |cmd: &str, args: &str| {
            plugins.items[&id]
                .preview(cmd, args, &Dict::new(), None, 1)
                .map(|v| v.0)
        };
        assert!(preview("number", "").unwrap().contains("Недостаточно"));
        assert!(preview("number", "abc").unwrap().contains("целое число"));
        assert_eq!(preview("number", "41").unwrap(), "42");
        assert_eq!(preview("caught", "abc").unwrap(), "custom");
        assert!(
            preview("broken", "")
                .unwrap_err()
                .to_string()
                .contains("IndexError")
        );
        let err = plugins.items[&id]
            .preview("cfgmenu", "", &Dict::new(), None, 1)
            .err()
            .unwrap();
        assert!(err.to_string().contains("requires live mode"), "{err}");
        let (_, inline) = plugins.items[&id]
            .preview("gallery", "", &Dict::new(), None, 1)
            .unwrap();
        let summary =
            crate::modules::verify_buttons(&plugins.items[&id], inline.form.unwrap(), &[0, 0, 1])
                .unwrap();
        assert!(
            summary.contains("🇷🇺") && summary.contains("start") && summary.contains("closed"),
            "{summary}"
        );
    }

    #[tokio::test]
    #[ignore = "requires rustc with wasm32-unknown-unknown"]
    async fn ordered_config_and_async_sqlite_roundtrip() {
        let src = r#"
from .. import loader, utils
import aiosqlite
class Demo(loader.Module):
    icons = {"ok":"yes"}
    strings = {"name":"Demo","title":"Result: " + icons["ok"]}
    title = strings["title"]
    def __init__(self):
        self.original = {"limit":4}
        self.config = loader.ModuleConfig("options",self.original.copy(),"Limits")
    async def sqlcheckcmd(self, message):
        async with aiosqlite.connect(":memory:") as db:
            await db.execute("CREATE TABLE scores (n INTEGER)")
            await db.execute("INSERT INTO scores VALUES (?)", (self.config["options"]["limit"],))
            await db.commit()
            rows = await db.execute_fetchall("SELECT n FROM scores")
            await utils.answer(message, f"{self.title}:{rows[0][0]}")
"#;
        let dir = tempfile::tempdir().unwrap();
        write_module(dir.path(), &generate(src).unwrap()).unwrap();
        let (bytes, _) = compile(dir.path()).await.unwrap();
        let mut plugins = crate::plugins::Plugins::open(&dir.path().join("installed")).unwrap();
        let id = plugins.install(&bytes, &Dict::new()).unwrap();
        assert_eq!(
            plugins.items[&id]
                .call("sqlcheck", "", &Dict::new())
                .unwrap(),
            "Result: yes:4"
        );
    }

    #[tokio::test]
    #[ignore = "requires rustc with wasm32-unknown-unknown"]
    async fn library_lifecycle_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let url = "https://raw.githubusercontent.com/example/libs/main/calc.py";
        let key = format!("{}.py", bundle::library_name(url).unwrap());
        fs::write(
            dir.path().join(key),
            r#"
from .. import loader
class MathLib(loader.Library):
    async def init(self):
        self.offset = 7
    def compute(self, x):
        return x + self.offset
"#,
        )
        .unwrap();
        let src = r#"
from .. import loader, utils
class Example(loader.Module):
    strings={"name":"Example"}
    async def client_ready(self):
        self.lib = await self.import_lib("https://raw.githubusercontent.com/example/libs/main/calc.py", suspend_on_error=True)
    async def mathcmd(self,message):
        await utils.answer(message, str(self.lib.compute(35)))
"#;
        bundle::prepare_libraries(src, dir.path()).unwrap();
        let code = generate_with_pylibs(src, Some(dir.path())).unwrap();
        write_module(dir.path(), &code).unwrap();
        let (bytes, _) = compile(dir.path()).await.unwrap();
        let mut plugins = crate::plugins::Plugins::open(&dir.path().join("installed")).unwrap();
        let id = plugins.install(&bytes, &Dict::new()).unwrap();
        assert_eq!(
            plugins.items[&id].call("math", "", &Dict::new()).unwrap(),
            "42"
        );
    }

    #[tokio::test]
    #[ignore = "requires rustc with wasm32-unknown-unknown"]
    async fn handler_initialization_roundtrip() {
        let src = r#"
from .. import loader, utils
from dataclasses import dataclass, field
import aiohttp
@dataclass
class Row:
    values: list = field(default_factory=list)
    title: str = field(default="OK")
class Sample(loader.Module):
    strings = {"name":"Sample"}
    config = loader.ModuleConfig(loader.ConfigValue("mode", "local", "Mode"))
    async def samplecmd(self, message):
        a = Row()
        b = Row()
        a.values.append(3)
        connector = aiohttp.TCPConnector(limit=2)
        await connector.close()
        await utils.answer(message, f"{a.title}|{len(a.values)}|{len(b.values)}|{self.config['mode']}|{connector.closed}|{self.client.hikka_me.premium}")
"#;
        let dir = tempfile::tempdir().unwrap();
        write_module(dir.path(), &generate(src).unwrap()).unwrap();
        let (bytes, _) = compile(dir.path()).await.unwrap();
        let mut plugins = crate::plugins::Plugins::open(&dir.path().join("installed")).unwrap();
        let id = plugins.install(&bytes, &Dict::new()).unwrap();
        assert_eq!(
            plugins.items[&id].call("sample", "", &Dict::new()).unwrap(),
            "OK|1|0|local|True|False"
        );
    }

    #[tokio::test]
    #[ignore = "requires rustc with wasm32-unknown-unknown"]
    async fn properties_cache_and_helpers_roundtrip() {
        let src = r#"
from .. import loader, utils
from cachetools import TTLCache

def label(module):
    return module.strings("key")

class Demo(loader.Module):
    strings = {"name":"Demo","key":"hello"}
    def __init__(self,*args,**kwargs):
        super().__init__(*args,**kwargs)
        self.cache = TTLCache(maxsize=2, ttl=60)
    @property
    def value(self):
        return self._value
    @value.setter
    def value(self, v):
        self._value = v + 1
    def calc(self):
        return 0
    def calc(self):
        return 5
    async def democmd(self,message):
        self.value = self.calc()
        self.cache["a"] = self.value
        self.cache["b"] = 2
        self.cache["c"] = 3
        expired = TTLCache(2, 0)
        expired["a"] = 4
        await utils.answer(message, f"{self.__class__.__name__}|{label(self)}|{self.value}|{self.cache.get('a', 0)}|{self.cache['b']}|{len(expired)}|{type(3).__name__}")
"#;
        let dir = tempfile::tempdir().unwrap();
        write_module(dir.path(), &generate(src).unwrap()).unwrap();
        let (bytes, _) = compile(dir.path()).await.unwrap();
        let mut plugins = crate::plugins::Plugins::open(&dir.path().join("installed")).unwrap();
        let id = plugins.install(&bytes, &Dict::new()).unwrap();
        assert_eq!(
            plugins.items[&id].call("demo", "", &Dict::new()).unwrap(),
            "Demo|hello|6|0|2|0|int"
        );
    }

    #[tokio::test]
    #[ignore = "requires rustc with wasm32-unknown-unknown"]
    async fn locale_mutations_roundtrip() {
        let src = r#"
from .. import loader, utils
class Labels(loader.Module):
    strings: dict = dict(name="Labels", old="discard")
    strings = {"name":"Labels", "fallback":"base"}
    strings_ru = strings.copy()
    strings_ru["title"] = "first"
    strings_ru.update(title="second", status=str(42))
    strings_ru |= {"status":"готово"}
    strings_ru.update(**{"more":"ещё"})
    strings_ru = {**strings_ru, **{"a":"A"}} | {"b":"B"}
    async def labelscmd(self, message):
        await utils.answer(message, "|".join([self.strings(k) for k in ["title","status","more","a","b","fallback","old"]]))
"#;
        let dir = tempfile::tempdir().unwrap();
        write_module(dir.path(), &generate(src).unwrap()).unwrap();
        let (bytes, _) = compile(dir.path()).await.unwrap();
        let mut plugins = crate::plugins::Plugins::open(&dir.path().join("installed")).unwrap();
        let id = plugins.install(&bytes, &Dict::new()).unwrap();
        assert_eq!(
            plugins.items[&id].call("labels", "", &Dict::new()).unwrap(),
            "second|готово|ещё|A|B|base|old"
        );
    }

    #[tokio::test]
    #[ignore = "requires rustc with wasm32-unknown-unknown"]
    async fn stdlib_ext_roundtrip() {
        let src = r#"
import time
import datetime
import uuid
import secrets
import copy
import os
import re
import shlex
import textwrap
import functools
import asyncio
import csv
from pathlib import Path
from urllib.parse import urlparse, urlsplit, urlunsplit
from .. import loader, utils

def add2(a, b):
    return a + b

class StdlibSuite(loader.Module):
    strings = {"name": "StdlibSuite"}

    async def stdlib123cmd(self, message):
        ns = time.time_ns()
        dt = datetime.datetime.fromisoformat("2026-12-23T15:30:00")
        dt2 = dt + datetime.timedelta(hours=2)
        fmt = dt2.strftime("%Y-%m-%d %H:%M")
        u = str(uuid.uuid4())
        tok = secrets.token_hex(4)
        cp = copy.deepcopy({"k": [1, 2]})
        os.environ.setdefault("DEMO_KEY", "ok")
        env_v = os.environ.get("DEMO_KEY")
        up = urlparse("https://example.org:8443/a/b?x=1")
        us = urlunsplit(urlsplit("rtsp://user:pass@1.2.3.4:554/stream"))
        p = str(Path("/tmp") / "sub" / "file.txt")
        q = shlex.quote("a b")
        dd = textwrap.dedent("  hi\n  there").replace("\n", ",")
        fn = functools.partial(add2, 10)
        r1 = await utils.run_sync(fn, 5)
        r2 = await asyncio.to_thread(add2, 3, 4)
        fm = bool(re.fullmatch(r"\d+", "1234")) and not bool(re.fullmatch(r"\d+", "12a"))
        fi = [m.group(0) for m in re.finditer(r"\d+", "a1b22c333")]
        rows = list(csv.reader(["a,b", "1,2"]))
        await utils.answer(
            message,
            f"{ns > 0}|{fmt}|{len(u)}|{len(tok)}|{cp['k'][1]}|{env_v}|{up.hostname}:{up.port}|{us}|{p}|{q}|{dd}|{r1}|{r2}|{fm}|{len(fi)}|{rows[1][1]}",
        )
"#;
        let dir = tempfile::tempdir().unwrap();
        write_module(dir.path(), &generate(src).unwrap()).unwrap();
        let (bytes, _) = compile(dir.path()).await.unwrap();
        let mut plugins = crate::plugins::Plugins::open(&dir.path().join("installed")).unwrap();
        let id = plugins.install(&bytes, &Dict::new()).unwrap();
        let reply = plugins.items[&id]
            .call("stdlib123", "", &Dict::new())
            .unwrap();
        assert_eq!(
            reply,
            "True|2026-12-23 17:30|36|8|2|ok|example.org:8443|rtsp://user:pass@1.2.3.4:554/stream|/tmp/sub/file.txt|'a b'|hi,there|15|7|True|3|2"
        );
    }

    #[tokio::test]
    #[ignore = "requires rustc with wasm32-unknown-unknown"]
    async fn compact_typed_collections_and_locale() {
        let src = r#"
from .. import loader, utils
import random
class Words(loader.Module):
    strings = {"name":"Words", "empty":"No words"}
    strings_ru = {"empty":"Нет слов"}
    @loader.command()
    async def wordlabels(self, message):
        raw = utils.get_args_raw(message)
        if not raw:
            await message.edit(self.strings["empty"])
            return
        words = raw.split(" ")
        labels = {"red":"красный","blue":"синий","red":"алый"}
        result = []
        for word in words:
            if word in labels:
                result.append(labels[word])
            else:
                result.append(word)
        await utils.answer(message, " ".join(result))
    async def colorcmd(self, m):
        await m.edit(random.choice(["red", "blue"]))
"#;
        let code = compact::generate(src).unwrap();
        let dir = tempfile::tempdir().unwrap();
        write_module(dir.path(), &code).unwrap();
        let (bytes, _) = compile(dir.path()).await.unwrap();
        let mut plugins = crate::plugins::Plugins::open(&dir.path().join("installed")).unwrap();
        let id = plugins.install(&bytes, &Dict::new()).unwrap();
        let plugin = &plugins.items[&id];
        assert_eq!(
            plugin
                .call("wordlabels", "red  ? blue", &Dict::new())
                .unwrap(),
            "алый  ? синий"
        );
        assert_eq!(
            plugin.call("wordlabels", "", &Dict::new()).unwrap(),
            "Нет слов"
        );
        assert!(matches!(
            plugin.call("color", "", &Dict::new()).unwrap().as_str(),
            "red" | "blue"
        ));
    }

    #[tokio::test]
    #[ignore = "requires rustc with wasm32-unknown-unknown"]
    async fn telegram_event_dispatch() {
        let src = r#"
from .. import loader, utils
from telethon import events
from hikkatl.tl.functions.messages import GetHistoryRequest
from herokutl.tl.types import InputMessageID
from herokutl.tl.types import UpdateDeleteMessages
class Sample(loader.Module):
    strings = {"name":"EventsDemo"}
    def __init__(self):
        super().__init__()
    async def client_ready(self,client,db):
        from herokutl import events as ev
        self.count = 0
        client.add_event_handler(self.got, ev.NewMessage(outgoing=True, pattern="^ok"))
        client.add_event_handler(self.gone, ev.MessageDeleted())
    async def got(self,event):
        self.count += 1
        await utils.answer(event.message, f"seen {self.count}: {event.raw_text}")
    @client.on(events.MessageEdited(outgoing=True))
    async def changed(self,event):
        await utils.answer(event.message, "edited " + event.message.text)
    async def gone(self,event):
        await utils.answer(event, str(event.deleted_id))
    @client.on(events.Raw(types=UpdateDeleteMessages))
    async def raw(self,event):
        await utils.answer(event, str(event.messages[0]))
    @client.on(events.MessageRead(inbox=True))
    async def read(self,event):
        await utils.answer(event, str(event.max_id))
    async def checktlcmd(self,message):
        q = GetHistoryRequest(peer="me",offset_id=0,offset_date=None,add_offset=0,limit=2,max_id=0,min_id=0,hash=0)
        i = InputMessageID(42)
        await utils.answer(message,f"{q.limit}:{i.id}")
"#;
        let dir = tempfile::tempdir().unwrap();
        write_module(dir.path(), &generate(src).unwrap()).unwrap();
        let (bytes, _) = compile(dir.path()).await.unwrap();
        let mut plugins = crate::plugins::Plugins::open(&dir.path().join("installed")).unwrap();
        let id = plugins.install(&bytes, &Dict::new()).unwrap();
        let p = &plugins.items[&id];
        assert_eq!(p.info.events.len(), 5);
        let mut state = None;
        for (cmd, args, expected) in [
            ("__event_new", "skip", ""),
            ("__event_new", "ok", "seen 1: ok"),
            ("__event_edit", "abc", "edited abc"),
            ("__event_new", "ok again", "seen 2: ok again"),
            (
                "__event_delete",
                r#"{"deleted_ids":[73,81],"chat_id":null}"#,
                "73",
            ),
            ("__event_read", r#"{"inbox":false,"max_id":24}"#, ""),
            ("__event_read", r#"{"inbox":true,"max_id":24}"#, "24"),
            (
                "__event_raw",
                r#"{"_type":"UpdateDeleteMessages","messages":[14]}"#,
                "14",
            ),
            ("checktl", "", "2:42"),
        ] {
            assert_eq!(
                p.test_event(cmd, args, &mut state).unwrap(),
                expected,
                "{cmd}"
            );
        }
    }

    #[tokio::test]
    #[ignore = "requires rustc with wasm32-unknown-unknown"]
    async fn dependency_aliases_and_isolation() {
        let src = r#"
from .. import loader, utils
from herokutl.tl.functions.users import GetFullUserRequest as Full
from herokutl.tl.functions.messages import CreateForumTopicRequest as Topic
from herokutl.tl.functions.messages import EditForumTopicRequest as Edit
from telethon.tl.functions.channels import GetForumTopicsByIDRequest as Topics
from hikkatl.tl.functions.messages import GetForumTopicsRequest as Search
from datetime import datetime
from telethon.tl.types import InputUserSelf as Me
import subprocess as sp
class Adapter(loader.Module):
    strings = {"name":"Adapter"}
    async def who123cmd(self, message):
        await self.client(Full(Me()))
    async def topic123cmd(self, message):
        request = Topic(peer=message.chat_id, title="Demo")
        if request.title == "Demo" and isinstance(request.random_id, int):
            await self.client(request)
    async def media123cmd(self, message):
        sp.run(["ffmpeg", "-i", "token", "out.mp4"], check=True)
    async def edit123cmd(self, message):
        req = Edit(peer=message.chat_id, topic_id=42, closed=False, icon_emoji_id=0)
        if req.topic_id == 42 and not req.closed and req.icon_emoji_id == 0:
            await self.client(req)
    async def topics123cmd(self, message):
        await self.client(Topics(channel=message.chat_id,topics=[1,2]))
    async def search123cmd(self,message):
        req = Search(channel=message.chat_id,offset_date=datetime.fromtimestamp(1234.5),q="test")
        if req.offset_date == 1234 and req.q == "test":
            await self.client(req)
"#;
        assert!(
            generate(&src.replace("GetFullUserRequest", "UnknownRequest"))
                .unwrap_err()
                .contains("users.UnknownRequest")
        );
        assert!(generate(&src.replace("\"ffmpeg\"", "\"bash\"")).is_err());
        let dir = tempfile::tempdir().unwrap();
        write_module(dir.path(), &generate(src).unwrap()).unwrap();
        let (bytes, _) = compile(dir.path()).await.unwrap();
        let mut plugins = crate::plugins::Plugins::open(&dir.path().join("installed")).unwrap();
        let id = plugins.install(&bytes, &Dict::new()).unwrap();
        for cmd in [
            "who123",
            "media123",
            "topic123",
            "edit123",
            "topics123",
            "search123",
        ] {
            let err = plugins.items[&id]
                .call(cmd, "", &Dict::new())
                .unwrap_err()
                .to_string();
            assert!(err.contains("requires live mode"), "{cmd}: {err}");
        }
    }

    #[tokio::test]
    #[ignore = "requires rustc with wasm32-unknown-unknown"]
    async fn inline_form_roundtrip() {
        let src = r#"
from .. import loader, utils
class Panel(loader.Module):
    strings = {"name":"Panel"}
    async def paneldemo123cmd(self, message):
        self.count = 5
        await self.inline.form(text="Panel", message=message, reply_markup=[
            [{"text":"Plus", "callback":self.bump, "args":(2,), "kwargs":{"extra":3}}],
            [{"text":"Site", "url":"https://example.org"}, {"text":"Close", "action":"close"}]
        ])
    async def bump(self, call, step, *, extra):
        self.count += step + extra
        if call.form["uid"] in self.inline._units:
            await call.edit(f"Total {self.count} by {call.from_user.id}", reply_markup=call.form["buttons"])
"#;
        let dir = tempfile::tempdir().unwrap();
        write_module(dir.path(), &generate(src).unwrap()).unwrap();
        let (bytes, _) = compile(dir.path()).await.unwrap();
        let mut plugins = crate::plugins::Plugins::open(&dir.path().join("installed")).unwrap();
        let id = plugins.install(&bytes, &Dict::new()).unwrap();
        let plugin = &plugins.items[&id];
        let (_, inline) = plugin
            .preview("paneldemo123", "", &Dict::new(), None, 1)
            .unwrap();
        let form = inline.form.unwrap();
        let summary = crate::modules::verify_buttons(plugin, form, &[0, 0, 1]).unwrap();
        assert_eq!(
            summary,
            r#"rows=2 buttons=3 edit="Total 10 by 1" rows=2 edit="Total 15 by 1" rows=2 closed"#
        );
    }

    #[tokio::test]
    #[ignore = "requires rustc with wasm32-unknown-unknown"]
    async fn compat_export_builds_both_ways() {
        let src = format!(
            "{SAMPLE}{}",
            r#"
    async def streamcmd(self, m):
        for i in range(1000000000):
            if i == 2:
                break
        numbers = [x for x in range(7, 0, -3)]
        if any(x == 1 for x in range(1000000000)):
            await m.edit(f"{i}:{numbers[0]}:{numbers[1]}:{numbers[2]}")
    async def failcmd(self, m):
        await m.edit("before error")
        impossible = range(1, 4, 0)
    async def checkedcmd(self, m):
        try:
            pairs = list(zip([1], [2, 3], strict=True))
        except ValueError:
            await m.edit("caught")
    def combine(self, x, y="!", *, prefix):
        return prefix + x + y
    async def bindcmd(self, m):
        try:
            self.combine("a", x="b", prefix="test")
        except TypeError:
            await m.edit(self.combine("ok", prefix="result:"))
"#
        );
        let code = transpile::transpile(&src).unwrap();
        assert!(uses_compat(code.as_bytes()));
        for bundled in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            if bundled {
                fs::write(
                    dir.path().join("module.rs"),
                    standalone(code.clone().into_bytes()).unwrap(),
                )
                .unwrap();
            } else {
                write_module(dir.path(), &code).unwrap();
            }
            let (bytes, _) = compile(dir.path()).await.unwrap();
            let mut plugins = crate::plugins::Plugins::open(&dir.path().join("installed")).unwrap();
            let id = plugins.install(&bytes, &Dict::new()).unwrap();
            let call = |cmd: &str| plugins.items[&id].call(cmd, "", &Dict::new());
            assert_eq!(call("stream").unwrap(), "2:7:4:1");
            assert_eq!(call("checked").unwrap(), "caught");
            assert_eq!(call("bind").unwrap(), "result:ok!");
            let failure = call("fail").unwrap_err().to_string();
            let line = src
                .lines()
                .position(|l| l.contains("impossible ="))
                .unwrap()
                + 1;
            assert!(
                failure.contains(&format!("failcmd, строка {line}: ValueError")),
                "{failure}"
            );
            assert_eq!(
                plugins.items[&id]
                    .call("shout", "hello", &Dict::new())
                    .unwrap(),
                "Ответ: HELLO"
            );
        }
    }

    #[tokio::test]
    #[ignore = "requires rustc with wasm32-unknown-unknown"]
    async fn source_to_live_wasm() {
        let dir = tempfile::tempdir().unwrap();
        let aliased = SAMPLE
            .replace("@loader.tds", "Base = loader.Module\n@loader.tds")
            .replace("WelcomeMod(loader.Module)", "WelcomeMod(Base)");
        let code = generate(&aliased).unwrap();
        assert!(!code.contains("py_rt") && !uses_compat(code.as_bytes()));
        assert!(code.len() < 4096);
        write_module(dir.path(), &code).unwrap();
        let (bytes, rs) = compile(dir.path()).await.unwrap();
        assert!(bytes.len() < 48 * 1024);
        let mut plugins = crate::plugins::Plugins::open(&dir.path().join("installed")).unwrap();
        let id = plugins.install(&bytes, &Dict::new()).unwrap();
        plugins.save_source(&id, &rs).unwrap();
        assert_eq!(plugins.source(&id).unwrap(), rs);
        let plugin = &plugins.items[&id];
        for (cmd, args, want) in [
            ("welcome", "", "Привет, мир!"),
            ("welcome", "  Саша ", "Привет, Саша!"),
            ("shout", "", "Нет текста"),
            ("shout", "abc я", "Ответ: ABC Я"),
        ] {
            assert_eq!(plugin.call(cmd, args, &Dict::new()).unwrap(), want);
        }
        plugins.install(&bytes, &Dict::new()).unwrap();
        assert!(plugins.source(&id).is_err());
    }
}
