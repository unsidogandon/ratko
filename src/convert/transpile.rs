//! General Python -> Rust AST transpiler targeting `sdk/py_rt.rs` (Ratko ABI v2).
use rustpython_parser::{
    Parse,
    ast::{self, Constant as C, Expr as E, Ranged, Stmt as S},
};
use std::collections::{BTreeMap, BTreeSet};

const MAX_SRC_BYTES: usize = 2 * 1024 * 1024;
const MAX_OUT_BYTES: usize = 8 * 1024 * 1024;
const MAX_DEPTH: usize = 64;

const BLOCKED_IMPORTS: &[&str] = &[
    "cv2",
    "asyncpg",
    "pytgcalls",
    "py_tgcalls",
    "yt_dlp",
    "rapidocr_onnxruntime",
    "py7zr",
    "rarfile",
];

const BLOCKED_ATTR_CALLS: &[&str] = &["create_subprocess_shell", "register_bot_update_handler"];

const BLOCKED_BARE_CALLS: &[&str] = &[
    "subprocess",
    "create_subprocess_shell",
    "eval",
    "exec",
    "compile",
    "__import__",
    "register_bot_update_handler",
];

const KNOWN_BUILTINS: &[&str] = &[
    "abs",
    "all",
    "any",
    "ascii",
    "bin",
    "bool",
    "bytearray",
    "bytes",
    "callable",
    "chr",
    "complex",
    "delattr",
    "dict",
    "dir",
    "divmod",
    "enumerate",
    "filter",
    "float",
    "format",
    "frozenset",
    "getattr",
    "hasattr",
    "hash",
    "hex",
    "id",
    "int",
    "isinstance",
    "issubclass",
    "iter",
    "len",
    "list",
    "map",
    "max",
    "min",
    "next",
    "object",
    "oct",
    "open",
    "ord",
    "pow",
    "print",
    "range",
    "repr",
    "reversed",
    "round",
    "set",
    "setattr",
    "slice",
    "sorted",
    "str",
    "sum",
    "super",
    "tuple",
    "type",
    "vars",
    "zip",
    // Standard Python exceptions & common Telegram types
    "BaseException",
    "Exception",
    "ArithmeticError",
    "AssertionError",
    "AttributeError",
    "EOFError",
    "FileExistsError",
    "FileNotFoundError",
    "ImportError",
    "IndexError",
    "IOError",
    "KeyError",
    "LookupError",
    "MemoryError",
    "ModuleNotFoundError",
    "NameError",
    "NotImplementedError",
    "OSError",
    "OverflowError",
    "PermissionError",
    "RuntimeError",
    "StopIteration",
    "SyntaxError",
    "TimeoutError",
    "TypeError",
    "UnicodeDecodeError",
    "UnicodeEncodeError",
    "UnicodeError",
    "ValueError",
    "ZeroDivisionError",
    "PeerUser",
    "PeerChat",
    "PeerChannel",
    "Message",
    "User",
    "Chat",
    "Channel",
];

const KNOWN_STDLIB_ROOTS: &[&str] = &[
    "utils",
    "loader",
    "re",
    "json",
    "html",
    "asyncio",
    "threading",
    "aiohttp",
    "requests",
    "random",
    "time",
    "datetime",
    "math",
    "os",
    "tempfile",
    "aiofiles",
    "base64",
    "hashlib",
    "hmac",
    "urllib",
    "io",
    "string",
    "logging",
    "enum",
    "sys",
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
    "telethon",
    "herokutl",
    "hikkatl",
    "PIL",
    "urlextract",
    "google",
    "genai",
    "aiohttp_socks",
    "aiohttp_proxy",
    "sqlite3",
    "cryptography",
    "pytesseract",
    "numpy",
    "secrets",
    "csv",
    "shlex",
    "platform",
    "mimetypes",
    "decimal",
    "zipfile",
    "gzip",
    "ipaddress",
    "warnings",
    "gc",
];

const MUTATING_METHODS: &[&str] = &[
    "append",
    "extend",
    "insert",
    "pop",
    "popitem",
    "remove",
    "discard",
    "clear",
    "sort",
    "reverse",
    "update",
    "setdefault",
    "add",
    "add_field",
    "setFormatter",
    "addHandler",
    "setLevel",
    "write",
    "writelines",
    "seek",
    "truncate",
];

#[path = "../../sdk/tl.rs"]
pub(crate) mod tl_api;
#[path = "../tl_schema.rs"]
pub(crate) mod tl_schema;

pub(super) const SDK_IMPORT: &str = "include!(\"ratko_compat.rs\");\n";

pub(super) fn unused_features(code: &str) -> Vec<&'static str> {
    let mut off = Vec::new();
    let has_inline = code.contains("\"__callback\"") || code.contains("\"inline\"");
    if !has_inline {
        off.push("rt_no_inline");
    }
    let has_events = code.contains("\"__event_")
        || code.contains("register_event")
        || code.contains("event_builder")
        || code.contains("add_event_handler")
        || code.contains("remove_event_handler")
        || code.contains("list_event_handlers");
    if !has_events {
        off.push("rt_no_events");
    }
    let has_tl = code.contains("herokutl.")
        || code.contains("telethon.")
        || code.contains("hikkatl.")
        || has_events;
    if !has_tl {
        off.push("rt_no_tl");
    }
    let has_http = code.contains("aiohttp.")
        || code.contains("cloudscraper.")
        || code.contains("aiohttp_socks.")
        || code.contains("aiohttp_proxy.")
        || code.contains("requests.")
        || code.contains("httpx.")
        || code.contains("urllib.request");
    if !has_http {
        off.push("rt_no_http");
    }
    let has_media = code.contains("subprocess.")
        || code.contains("create_subprocess")
        || code.contains("shutil.which")
        || code.contains("imageio_ffmpeg");
    if !has_media {
        off.push("rt_no_media");
    }
    let has_pil = code.contains("PIL.");
    if !has_pil {
        off.push("rt_no_pil");
    }
    let has_regex = code.contains("\"re.") || code.contains("urlextract.") || has_events;
    if !has_regex {
        off.push("rt_no_regex");
    }
    let has_files = code.contains("\"open\"")
        || code.contains("aiofiles.")
        || code.contains("tempfile.")
        || code.contains("os.path.")
        || code.contains("os.remove")
        || code.contains("os.makedirs")
        || code.contains("os.listdir")
        || code.contains("pathlib.")
        || code.contains("download_media")
        || code.contains("download_profile_photo")
        || code.contains("send_file")
        || code.contains("io.BytesIO")
        || code.contains("io.StringIO")
        || code.contains("shutil.rmtree")
        || has_pil;
    if !has_files {
        off.push("rt_no_files");
    }
    if !code.contains("json.dumps") {
        off.push("rt_no_json_dumps");
    }
    if !code.contains("\"math.") {
        off.push("rt_no_math");
    }
    if !code.contains("\"client\"")
        && !code.contains("\"_client\"")
        && !code.contains("\"Client\"")
        && !has_events
    {
        off.push("rt_no_client");
    }
    if !code.contains("\"db\"")
        && !code.contains("\"_db\"")
        && !code.contains("\"DB\"")
        && !code.contains("rt.db_get")
        && !code.contains("rt.db_set")
    {
        off.push("rt_no_db");
    }
    if !code.contains("hashlib.")
        && !code.contains("hmac.")
        && !code.contains("base64.")
        && !code.contains("cryptography.")
    {
        off.push("rt_no_crypto");
    }
    if !code.contains("\"sort\"") && !code.contains("\"sorted\"") && !code.contains("json.dumps") {
        off.push("rt_no_sort");
    }
    if !code.contains("urllib.") {
        off.push("rt_no_urllib");
    }
    if !code.contains("shlex.") {
        off.push("rt_no_shlex");
    }
    if !code.contains("html.unescape") {
        off.push("rt_no_html");
    }
    if !code.contains("google.") && !code.contains("genai.") {
        off.push("rt_no_genai");
    }
    if !code.contains("sqlite3.") && !code.contains("aiosqlite.") {
        off.push("rt_no_sqlite");
    }
    if !code.contains("pytesseract.") {
        off.push("rt_no_ocr");
    }
    if !code.contains("numpy.") {
        off.push("rt_no_numpy");
    }
    off
}

pub(super) fn sdk() -> String {
    let runtime = include_str!("../../sdk/py_rt.rs");
    let tl = include_str!("../../sdk/tl.rs");
    let stdlib_ext = include_str!("../../sdk/stdlib_ext.rs");
    format!(
        "mod py_rt {{\n{runtime}\n}}\nmod tl_api {{\n{tl}\n}}\nuse py_rt::{{Val, PyErr, PyRes, Rt}};\n{stdlib_ext}\n{RUNTIME_HELPERS}\n"
    )
}

pub fn transpile(src: &str) -> Result<String, String> {
    transpile_with(src, |suite| suite)
}

fn lift_local_classes_in_body(
    body: &mut Vec<S>,
    lifted: &mut Vec<S>,
    seq: &mut usize,
    in_fn: bool,
) {
    for stmt in body.iter_mut() {
        match stmt {
            S::FunctionDef(f) => {
                lift_local_classes_in_body(&mut f.body, lifted, seq, true);
            }
            S::AsyncFunctionDef(f) => {
                lift_local_classes_in_body(&mut f.body, lifted, seq, true);
            }
            S::ClassDef(c) if in_fn => {
                lift_local_classes_in_body(&mut c.body, lifted, seq, false);
                if c.body
                    .iter()
                    .all(|s| matches!(s, S::Pass(_)) || doc_str(s).is_some())
                {
                    continue;
                }
                let orig_name = c.name.as_str().to_owned();
                let new_name = format!("__lcls_{}_{orig_name}", *seq);
                *seq += 1;
                let mut hoisted = c.clone();
                hoisted.name = ast::Identifier::new(new_name.clone());
                lifted.push(S::ClassDef(hoisted));
                *stmt = S::Assign(ast::StmtAssign {
                    range: c.range,
                    targets: vec![E::Name(ast::ExprName {
                        range: c.range,
                        id: ast::Identifier::new(orig_name),
                        ctx: ast::ExprContext::Store,
                    })],
                    value: Box::new(E::Name(ast::ExprName {
                        range: c.range,
                        id: ast::Identifier::new(new_name),
                        ctx: ast::ExprContext::Load,
                    })),
                    type_comment: None,
                });
            }
            S::ClassDef(c) => {
                lift_local_classes_in_body(&mut c.body, lifted, seq, false);
            }
            S::If(i) => {
                lift_local_classes_in_body(&mut i.body, lifted, seq, in_fn);
                lift_local_classes_in_body(&mut i.orelse, lifted, seq, in_fn);
            }
            S::For(f) => {
                lift_local_classes_in_body(&mut f.body, lifted, seq, in_fn);
                lift_local_classes_in_body(&mut f.orelse, lifted, seq, in_fn);
            }
            S::AsyncFor(f) => {
                lift_local_classes_in_body(&mut f.body, lifted, seq, in_fn);
                lift_local_classes_in_body(&mut f.orelse, lifted, seq, in_fn);
            }
            S::While(w) => {
                lift_local_classes_in_body(&mut w.body, lifted, seq, in_fn);
                lift_local_classes_in_body(&mut w.orelse, lifted, seq, in_fn);
            }
            S::With(w) => {
                lift_local_classes_in_body(&mut w.body, lifted, seq, in_fn);
            }
            S::AsyncWith(w) => {
                lift_local_classes_in_body(&mut w.body, lifted, seq, in_fn);
            }
            S::Try(t) => {
                lift_local_classes_in_body(&mut t.body, lifted, seq, in_fn);
                lift_local_classes_in_body(&mut t.orelse, lifted, seq, in_fn);
                lift_local_classes_in_body(&mut t.finalbody, lifted, seq, in_fn);
                for ast::ExceptHandler::ExceptHandler(h) in &mut t.handlers {
                    lift_local_classes_in_body(&mut h.body, lifted, seq, in_fn);
                }
            }
            S::TryStar(t) => {
                lift_local_classes_in_body(&mut t.body, lifted, seq, in_fn);
                lift_local_classes_in_body(&mut t.orelse, lifted, seq, in_fn);
                lift_local_classes_in_body(&mut t.finalbody, lifted, seq, in_fn);
                for ast::ExceptHandler::ExceptHandler(h) in &mut t.handlers {
                    lift_local_classes_in_body(&mut h.body, lifted, seq, in_fn);
                }
            }
            S::Match(m) => {
                for case in &mut m.cases {
                    lift_local_classes_in_body(&mut case.body, lifted, seq, in_fn);
                }
            }
            _ => {}
        }
    }
}

pub fn transpile_with(
    src: &str,
    transform: impl FnOnce(Vec<S>) -> Vec<S>,
) -> Result<String, String> {
    let src = src.trim_start_matches('\u{feff}');
    if src.len() > MAX_SRC_BYTES {
        return Err("Лимит исходника — 2 МиБ".into());
    }

    let (effective_src, suite) = parse_with_tab_fallback(src)?;
    let mut suite = transform(suite);
    let mut lifted = Vec::new();
    let mut seq = 0usize;
    lift_local_classes_in_body(&mut suite, &mut lifted, &mut seq, false);
    if !lifted.is_empty() {
        suite.extend(lifted);
    }
    let channel = extract_meta_developer(&effective_src);

    // Collect top-level import aliases first, while checking blocked imports.
    let mut top_imports = BTreeMap::<String, String>::new();
    validate_suite(&effective_src, &suite, &mut top_imports)?;

    // Pass 1: inspect top-level items: globals, constants, functions, helper classes, module class.
    let mut const_strs = BTreeMap::<String, String>::new();
    let mut top_globals = BTreeSet::<String>::new();
    let mut top_fns = BTreeSet::<String>::new();
    let mut logger_names = BTreeSet::<String>::from(["logging".to_owned()]);
    let mut top_assigns: Vec<&S> = Vec::new();
    let mut top_fn_defs: Vec<FnRef<'_>> = Vec::new();
    let mut helper_class_defs: Vec<&ast::StmtClassDef> = Vec::new();
    let mut module_class: Option<&ast::StmtClassDef> = None;
    let mut base_names = top_imports.clone();

    for stmt in &suite {
        if is_type_checking_if(stmt) || is_main_guard_if(stmt) || doc_str(stmt).is_some() {
            continue;
        }
        match stmt {
            S::Import(_) | S::ImportFrom(_) | S::Pass(_) | S::TypeAlias(_) => {}
            S::FunctionDef(f) => {
                top_fns.insert(f.name.as_str().to_owned());
                top_fn_defs.push(FnRef::Sync(f));
            }
            S::AsyncFunctionDef(f) => {
                top_fns.insert(f.name.as_str().to_owned());
                top_fn_defs.push(FnRef::Async(f));
            }
            S::ClassDef(c) => {
                if is_loader_module_class(c, &base_names) {
                    if module_class.is_some() {
                        return Err(at(
                            &effective_src,
                            c,
                            "допускается только один класс loader.Module",
                        ));
                    }
                    module_class = Some(c);
                } else {
                    helper_class_defs.push(c);
                }
            }
            S::Assign(a) => {
                if a.targets.len() == 1
                    && let Some(name) = ident(&a.targets[0])
                {
                    if let Some(path) = resolve_canonical_path(&a.value, &base_names)
                        && (path == "loader.Module" || path.ends_with(".loader.Module"))
                    {
                        base_names.insert(name.to_owned(), path);
                        continue;
                    }
                    base_names.remove(name);
                    if is_logger_call(&a.value, &top_imports) {
                        logger_names.insert(name.to_owned());
                        top_globals.insert(name.to_owned());
                        top_assigns.push(stmt);
                        continue;
                    }
                    if let Some(s) = eval_const_str(&a.value, &const_strs) {
                        const_strs.insert(name.to_owned(), s);
                    }
                    top_globals.insert(name.to_owned());
                } else {
                    for t in &a.targets {
                        collect_target_names(t, &mut top_globals);
                    }
                }
                top_assigns.push(stmt);
            }
            S::AnnAssign(a) => {
                if let Some(val) = &a.value {
                    if let Some(name) = ident(&a.target) {
                        if is_logger_call(val, &top_imports) {
                            logger_names.insert(name.to_owned());
                        } else if let Some(s) = eval_const_str(val, &const_strs) {
                            const_strs.insert(name.to_owned(), s);
                        }
                        top_globals.insert(name.to_owned());
                    } else {
                        collect_target_names(&a.target, &mut top_globals);
                    }
                    top_assigns.push(stmt);
                }
            }
            S::Try(t) => {
                // Allow top-level try: import ... except ImportError: ...
                if is_safe_top_level_try(t) {
                    collect_try_import_aliases(t, &mut top_imports);
                    for s in &t.body {
                        if let S::Assign(a) = s {
                            for target in &a.targets {
                                collect_target_names(target, &mut top_globals);
                            }
                        }
                    }
                    top_assigns.push(stmt);
                } else {
                    top_assigns.push(stmt);
                }
            }
            S::If(i) => {
                for s in i.body.iter().chain(&i.orelse) {
                    if let S::Assign(a) = s {
                        for target in &a.targets {
                            collect_target_names(target, &mut top_globals);
                        }
                    }
                }
                top_assigns.push(stmt);
            }
            _ => {
                // Only allow non-import/non-def top-level statements if a loader.Module exists
                // (checked right below; bare scripts like `print('no')` fail with "Нет класса loader.Module").
                top_assigns.push(stmt);
            }
        }
    }

    let mod_cls = module_class.ok_or_else(|| {
        if let Some(c) = helper_class_defs.first() {
            let bases = c.bases.iter().filter_map(dotted_chain)
                .map(|parts| parts.join(".")).collect::<Vec<_>>().join(", ");
            at(&effective_src, *c, &format!(
                "Не найден модуль Ratko. Первый класс: {}({bases}). Нужен класс вида class MyMod(loader.Module):", c.name
            ))
        } else if suite.is_empty() {
            "Файл пуст или содержит только комментарии. Ответь .lm на исходный файл .py.".into()
        } else {
            "В файле нет классов верхнего уровня. Нужен .py с классом вида class MyMod(loader.Module):".into()
        }
    })?;

    // Analyze helper classes (regular classes, subclasses, @dataclass, enum.Enum/IntEnum/StrEnum).
    let mut helper_classes = Vec::<HelperClassInfo<'_>>::new();
    let mut helper_class_names = BTreeSet::<String>::new();
    for c in &helper_class_defs {
        let info = analyze_helper_class(&effective_src, c, &top_imports)?;
        helper_class_names.insert(info.name.clone());
        helper_classes.push(info);
    }

    // Analyze loader.Module class.
    let mod_info = analyze_module_class(&effective_src, mod_cls, &top_imports, &const_strs)?;

    // Validate manifest metadata according to src/plugins.rs constraints.
    let display_name = sanitize_display_name(&mod_info.raw_name, mod_cls.name.as_str())
        .ok_or_else(|| "Недопустимое имя модуля".to_owned())?;
    if mod_info.commands.len() > 24 {
        return Err("Нужно от 1 до 24 команд модуля".into());
    }

    let mut manifest_commands = BTreeMap::<String, String>::new();
    for cmd in &mod_info.commands {
        if !is_identifier(&cmd.name) || cmd.name != cmd.name.to_lowercase() {
            return Err(format!("Некорректное имя команды `{}`", cmd.name));
        }
        manifest_commands.insert(cmd.name.clone(), truncate_utf8(&cmd.doc, 256));
    }

    let mut manifest_options = BTreeMap::<String, String>::new();
    for opt in &mod_info.config_values {
        if manifest_options.len() >= 32 {
            break;
        }
        if is_identifier(&opt.key) && opt.key.len() + display_name.len() <= 56 {
            manifest_options.insert(opt.key.clone(), opt.manifest_default.clone());
        }
    }

    let mut manifest_obj = serde_json::Map::new();
    manifest_obj.insert("abi".into(), serde_json::json!(2));
    manifest_obj.insert("html".into(), serde_json::json!(true));
    manifest_obj.insert("name".into(), serde_json::json!(display_name));
    manifest_obj.insert("commands".into(), serde_json::json!(manifest_commands));
    manifest_obj.insert("options".into(), serde_json::json!(manifest_options));
    if let Some(mode) = &mod_info.watch_mode {
        manifest_obj.insert("watch_mode".into(), serde_json::json!(mode));
    }
    if let Some(ch) = &channel {
        manifest_obj.insert("channel".into(), serde_json::json!(ch));
    }

    // Build shared compilation context.
    let mut ctx = TranspileCtx {
        event_kinds: BTreeSet::new(),
        schema_paths: BTreeSet::new(),
        ref_builtins: BTreeSet::new(),
        src: &effective_src,
        newlines: effective_src.match_indices('\n').map(|(i, _)| i).collect(),
        module_name: display_name.clone(),
        module_class_name: mod_cls.name.as_str().to_owned(),
        config_constants: const_strs.clone(),
        imports: top_imports,
        top_globals,
        top_fns,
        logger_names,
        class_methods: mod_info.method_names.clone(),
        class_properties: mod_info.property_names.clone(),
        class_setters: mod_info
            .methods
            .iter()
            .filter(|m| m.setter)
            .map(|m| m.fn_ref.name().to_owned())
            .collect(),
        helper_class_names,
        helper_classes_meta: helper_classes
            .iter()
            .map(|h| {
                (
                    h.name.clone(),
                    HelperClassMeta {
                        bases: h.bases.clone(),
                        methods: h.methods.iter().map(|m| m.name.clone()).collect(),
                        static_methods: h.static_methods.iter().map(|m| m.name.clone()).collect(),
                        class_methods: h.class_methods.iter().map(|m| m.name.clone()).collect(),
                        properties: h.properties.iter().map(|m| m.name.clone()).collect(),
                    },
                )
            })
            .collect(),
        nested_fns: Vec::new(),
    };

    // Emit init_globals(rt).
    let init_globals_rs = emit_init_globals(&mut ctx, &top_assigns, &helper_classes)?;

    // Emit top-level functions: pyfn_<name>.
    let mut top_fns_rs = String::new();
    for f in &top_fn_defs {
        top_fns_rs.push_str(&emit_function(
            &mut ctx,
            &rust_ident("pyfn_", f.name()),
            f,
            SelfMode::None,
            None,
        )?);
    }

    // Emit helper classes (constructors, methods, staticmethods, classmethods, properties).
    let mut helper_classes_rs = String::new();
    for hc in &helper_classes {
        helper_classes_rs.push_str(&emit_helper_class(&mut ctx, hc)?);
    }

    // Emit loader.Module class methods: pym_<name>.
    let mut mod_methods_rs = String::new();
    for m in &mod_info.methods {
        let mode = if m.is_static {
            SelfMode::None
        } else {
            SelfMode::Module
        };
        mod_methods_rs.push_str(&emit_function(
            &mut ctx,
            &rust_ident(if m.setter { "pyset_" } else { "pym_" }, m.fn_ref.name()),
            &m.fn_ref,
            mode,
            None,
        )?);
    }

    // Emit py_main(rt).
    let uses_inline = mod_methods_rs.contains("\"inline\"")
        || top_fns_rs.contains("\"inline\"")
        || helper_classes_rs.contains("\"inline\"")
        || ctx
            .nested_fns
            .iter()
            .any(|nf| nf.code.contains("\"inline\""));
    let py_main_rs = emit_py_main(&mut ctx, &mod_info, uses_inline)?;
    if mod_info.commands.is_empty()
        && mod_info.watchers.is_empty()
        && mod_info.loops.is_empty()
        && ctx.event_kinds.is_empty()
    {
        return Err("Нужно от 1 до 24 команд модуля или обработчик событий".into());
    }
    if !ctx.event_kinds.is_empty() {
        manifest_obj.insert("events".into(), serde_json::json!(ctx.event_kinds));
    }
    if !mod_info.loops.is_empty() {
        let loops_json: Vec<serde_json::Value> = mod_info
            .loops
            .iter()
            .take(8)
            .map(|l| {
                serde_json::json!({
                    "name": l.name,
                    "interval": l.interval,
                    "autostart": l.autostart,
                })
            })
            .collect();
        manifest_obj.insert("loops".into(), serde_json::Value::Array(loops_json));
    }
    let manifest_json = serde_json::Value::Object(manifest_obj).to_string();

    // Emit lifted nested functions / lambdas accumulated during all emissions.
    let mut nested_rs = String::new();
    for nf in &ctx.nested_fns {
        nested_rs.push_str(&nf.code);
    }

    // Emit dispatchers (__py_call_val, __py_call_method, __py_getattr, py_isinstance, py_iter).
    let dispatch_rs = emit_dispatchers(&ctx, &helper_classes);

    let mut out = String::with_capacity(16384);
    out.push_str("#![allow(unused_variables, unused_mut, unused_assignments, unused_parens, dead_code, non_snake_case, unreachable_code, unexpected_cfgs)]\n");
    out.push_str(SDK_IMPORT);
    out.push_str(&format!("const MANIFEST: &str = {manifest_json:?};\n\n"));
    out.push_str(
        "fn __schema(method:&str)->Option<(&'static [&'static str],usize)>{match method{\n",
    );
    for method in &ctx.schema_paths {
        if let Some((fields, required)) = tl_schema::signature(method) {
            out.push_str(&format!("{method:?}=>Some((&{fields:?},{required})),\n"));
        }
    }
    out.push_str("_=>None}}\n");
    out.push('\n');
    out.push_str(&dispatch_rs);
    out.push('\n');
    out.push_str(&init_globals_rs);
    out.push('\n');
    out.push_str(&top_fns_rs);
    out.push('\n');
    out.push_str(&helper_classes_rs);
    out.push('\n');
    out.push_str(&mod_methods_rs);
    out.push('\n');
    out.push_str(&nested_rs);
    out.push('\n');
    out.push_str(&py_main_rs);

    if out.len() > MAX_OUT_BYTES {
        return Err("Слишком большой сгенерированный модуль".into());
    }
    Ok(out)
}

fn parse_with_tab_fallback(src: &str) -> Result<(String, Vec<S>), String> {
    match ast::Suite::parse(src, "module.py") {
        Ok(suite) => Ok((src.to_owned(), suite)),
        Err(err) => {
            let msg = err.to_string();
            let low = msg.to_ascii_lowercase();
            if low.contains("tab") || low.contains("indent") {
                let norm = normalize_leading_tabs(src);
                let suite = ast::Suite::parse(&norm, "module.py")
                    .map_err(|e| format!("Ошибка синтаксиса: {e}"))?;
                Ok((norm, suite))
            } else {
                Err(format!("Ошибка синтаксиса: {msg}"))
            }
        }
    }
}

fn normalize_leading_tabs(src: &str) -> String {
    let mut out = String::with_capacity(src.len() + 64);
    for line in src.split_inclusive('\n') {
        let bytes = line.as_bytes();
        let mut i = 0;
        while i < bytes.len() && (bytes[i] == b' ' || bytes[i] == b'\t') {
            if bytes[i] == b'\t' {
                out.push_str("    ");
            } else {
                out.push(' ');
            }
            i += 1;
        }
        out.push_str(&line[i..]);
    }
    out
}

pub(super) fn extract_meta_developer(src: &str) -> Option<String> {
    for line in src.lines().take(80) {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix('#') else {
            continue;
        };
        let rest = rest.trim();
        let low = rest.to_ascii_lowercase();
        let prefix = if low.starts_with("meta developer:") {
            "meta developer:"
        } else if low.starts_with("meta developer :") {
            "meta developer :"
        } else {
            continue;
        };
        let after = rest[prefix.len()..].trim();
        let token = after.split_whitespace().next()?.trim_start_matches('@');
        if is_identifier(token) {
            return Some(token.to_owned());
        }
    }
    None
}

fn at(src: &str, node: &impl Ranged, reason: &str) -> String {
    let offset = usize::from(node.start()).min(src.len());
    let line = src.as_bytes()[..offset]
        .iter()
        .filter(|b| **b == b'\n')
        .count()
        + 1;
    format!("Строка {line}: {reason}")
}

fn is_identifier(s: &str) -> bool {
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

fn sanitize_id(name: &str) -> String {
    let mut out = String::new();
    for b in name.bytes() {
        if b.is_ascii_alphanumeric() {
            out.push((b as char).to_ascii_lowercase());
        } else if !out.ends_with('_') && !out.is_empty() {
            out.push('_');
        }
    }
    out.trim_end_matches('_').chars().take(32).collect()
}

pub(super) fn sanitize_display_name(raw: &str, fallback_cls: &str) -> Option<String> {
    let clean = |s: &str| -> String {
        s.chars()
            .filter(|c| !c.is_control() && !matches!(c, '/' | '\\' | '.'))
            .take(32)
            .collect::<String>()
            .trim()
            .to_owned()
    };
    let cand = clean(raw);
    if valid_display_name(&cand) && is_identifier(&sanitize_id(&cand)) {
        return Some(cand);
    }
    let fb = fallback_cls
        .strip_suffix("Mod")
        .or_else(|| fallback_cls.strip_suffix("Module"))
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback_cls);
    let fb = clean(fb);
    if valid_display_name(&fb) && is_identifier(&sanitize_id(&fb)) {
        return Some(fb);
    }
    None
}

fn truncate_utf8(s: &str, max_bytes: usize) -> String {
    let cleaned = s
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .replace('\0', "");
    if cleaned.len() <= max_bytes {
        return cleaned;
    }
    let mut end = max_bytes;
    while end > 0 && !cleaned.is_char_boundary(end) {
        end -= 1;
    }
    cleaned[..end].trim_end().to_owned()
}

fn rust_ident(prefix: &str, name: &str) -> String {
    let mut out = String::with_capacity(prefix.len() + name.len() + 4);
    out.push_str(prefix);
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            out.push(ch);
        } else {
            out.push_str(&format!("_u{:x}_", ch as u32));
        }
    }
    out
}

fn ident(e: &E) -> Option<&str> {
    if let E::Name(n) = e {
        Some(n.id.as_str())
    } else {
        None
    }
}

fn str_lit(e: &E) -> Option<&str> {
    if let E::Constant(c) = e
        && let C::Str(s) = &c.value
    {
        Some(s.as_str())
    } else {
        None
    }
}

fn doc_str(s: &S) -> Option<&str> {
    if let S::Expr(v) = s {
        str_lit(&v.value)
    } else {
        None
    }
}

fn attr_eq(e: &E, base: &str, field: &str) -> bool {
    matches!(e, E::Attribute(a) if ident(&a.value) == Some(base) && a.attr.as_str() == field)
}

fn dotted_chain(e: &E) -> Option<Vec<&str>> {
    let mut parts = Vec::new();
    let mut cur = e;
    loop {
        match cur {
            E::Name(n) => {
                parts.push(n.id.as_str());
                parts.reverse();
                return Some(parts);
            }
            E::Attribute(a) => {
                parts.push(a.attr.as_str());
                cur = &a.value;
            }
            _ => return None,
        }
    }
}

fn is_type_checking_if(s: &S) -> bool {
    let S::If(i) = s else { return false };
    matches!(&*i.test, E::Name(n) if n.id.as_str() == "TYPE_CHECKING")
        || matches!(&*i.test, E::Attribute(a) if a.attr.as_str() == "TYPE_CHECKING")
}

fn is_main_guard_if(s: &S) -> bool {
    let S::If(i) = s else { return false };
    let E::Compare(c) = &*i.test else {
        return false;
    };
    ident(&c.left) == Some("__name__")
        && c.ops.as_slice() == [ast::CmpOp::Eq]
        && c.comparators.first().and_then(str_lit) == Some("__main__")
}

fn is_logger_call(e: &E, imports: &BTreeMap<String, String>) -> bool {
    let E::Call(c) = e else { return false };
    resolve_canonical_path(&c.func, imports).as_deref() == Some("logging.getLogger")
}

fn is_safe_top_level_try(t: &ast::StmtTry) -> bool {
    t.body.iter().all(|s| {
        matches!(
            s,
            S::Import(_) | S::ImportFrom(_) | S::Assign(_) | S::Pass(_)
        )
    })
}

fn collect_try_import_aliases(t: &ast::StmtTry, imports: &mut BTreeMap<String, String>) {
    for s in t.body.iter().chain(&t.orelse).chain(&t.finalbody) {
        record_import_aliases(s, imports);
    }
    for h in &t.handlers {
        let ast::ExceptHandler::ExceptHandler(eh) = h;
        for s in &eh.body {
            record_import_aliases(s, imports);
        }
    }
}

fn match_blocked_import(name: &str) -> Option<&'static str> {
    BLOCKED_IMPORTS
        .iter()
        .copied()
        .find(|b| name == *b || name.starts_with(&format!("{b}.")))
}

fn validate_tl(src: &str, node: &impl Ranged, path: &str, called: bool) -> Result<(), String> {
    if let Some(method) = tl_api::request(path) {
        if !called && !method.contains('.') && method != "*" && !method.ends_with("Request") {
            return Ok(());
        }
        if tl_api::signature(method).is_none() && tl_schema::signature(method).is_none() {
            return Err(at(
                src,
                node,
                &format!("Telegram API: пока не поддерживается `{method}`"),
            ));
        }
    }
    Ok(())
}

fn record_import_aliases(stmt: &S, imports: &mut BTreeMap<String, String>) {
    match stmt {
        S::Import(imp) => {
            for a in &imp.names {
                let full = a.name.as_str();
                if let Some(asname) = &a.asname {
                    imports.insert(asname.as_str().to_owned(), full.to_owned());
                } else {
                    let root = full.split('.').next().unwrap_or(full);
                    imports.insert(root.to_owned(), root.to_owned());
                }
            }
        }
        S::ImportFrom(imp) => {
            let mod_name = imp.module.as_deref().unwrap_or("");
            let is_rel = imp.level.is_some_and(|l| l.to_u32() > 0);
            for a in &imp.names {
                if a.name.as_str() == "*" {
                    continue;
                }
                let local = a.asname.as_deref().unwrap_or(a.name.as_str());
                let canonical = if is_rel && mod_name.is_empty() {
                    a.name.as_str().to_owned()
                } else if mod_name.is_empty() {
                    a.name.as_str().to_owned()
                } else if matches!(mod_name, "hikka" | "heroku" | "friendly-telegram") {
                    a.name.as_str().to_owned()
                } else if let Some(rest) = mod_name
                    .strip_prefix("hikka.")
                    .or_else(|| mod_name.strip_prefix("heroku."))
                {
                    format!("{rest}.{}", a.name.as_str())
                } else {
                    format!("{mod_name}.{}", a.name.as_str())
                };
                imports.insert(local.to_owned(), canonical);
            }
        }
        _ => {}
    }
}

fn resolve_canonical_path(e: &E, imports: &BTreeMap<String, String>) -> Option<String> {
    let parts = dotted_chain(e)?;
    let first = parts[0];
    if let Some(mapped) = imports.get(first) {
        if parts.len() == 1 {
            return Some(mapped.clone());
        }
        return Some(format!("{mapped}.{}", parts[1..].join(".")));
    }
    if KNOWN_STDLIB_ROOTS.contains(&first) {
        return Some(parts.join("."));
    }
    None
}

fn catches_import_error(handlers: &[ast::ExceptHandler]) -> bool {
    for h in handlers {
        let ast::ExceptHandler::ExceptHandler(eh) = h;
        let Some(ty) = &eh.type_ else {
            return true;
        };
        let mut names = Vec::new();
        extract_exc_type_names(ty, &mut names);
        if names.iter().any(|n| {
            matches!(
                n.as_str(),
                "ImportError" | "ModuleNotFoundError" | "Exception" | "BaseException"
            )
        }) {
            return true;
        }
    }
    false
}

fn find_blocked_import_in_stmt(stmt: &S) -> Option<&'static str> {
    match stmt {
        S::Import(imp) => imp
            .names
            .iter()
            .find_map(|a| match_blocked_import(a.name.as_str())),
        S::ImportFrom(imp) => {
            let module = imp.module.as_deref().unwrap_or("");
            if !module.is_empty()
                && let Some(b) = match_blocked_import(module)
            {
                return Some(b);
            }
            imp.names.iter().find_map(|a| {
                let full = if module.is_empty() {
                    a.name.as_str().to_owned()
                } else {
                    format!("{module}.{}", a.name.as_str())
                };
                match_blocked_import(&full)
            })
        }
        _ => None,
    }
}

fn validate_suite(
    src: &str,
    suite: &[S],
    imports: &mut BTreeMap<String, String>,
) -> Result<(), String> {
    // First record top-level imports & check blocked imports.
    for s in suite {
        if is_type_checking_if(s) {
            continue;
        }
        validate_stmt(src, s, imports, true, false)?;
    }
    Ok(())
}

fn validate_stmt(
    src: &str,
    stmt: &S,
    imports: &mut BTreeMap<String, String>,
    record_top_imports: bool,
    allow_optional_import: bool,
) -> Result<(), String> {
    if is_type_checking_if(stmt) {
        return Ok(());
    }
    match stmt {
        S::Import(imp) => {
            for a in &imp.names {
                validate_tl(src, a, a.name.as_str(), false)?;
                if let Some(b) = match_blocked_import(a.name.as_str()) {
                    if !allow_optional_import {
                        return Err(at(
                            src,
                            stmt,
                            &format!("неподдерживаемая зависимость `{b}`"),
                        ));
                    }
                }
            }
            if record_top_imports {
                record_import_aliases(stmt, imports);
            }
        }
        S::ImportFrom(imp) => {
            let module = imp.module.as_deref().unwrap_or("");
            if !module.is_empty()
                && let Some(b) = match_blocked_import(module)
            {
                if !allow_optional_import {
                    return Err(at(
                        src,
                        stmt,
                        &format!("неподдерживаемая зависимость `{b}`"),
                    ));
                }
            }
            for a in &imp.names {
                let full = if module.is_empty() {
                    a.name.as_str().to_owned()
                } else {
                    format!("{module}.{}", a.name.as_str())
                };
                validate_tl(src, a, &full, false)?;
                if let Some(b) = match_blocked_import(&full) {
                    if !allow_optional_import {
                        return Err(at(
                            src,
                            stmt,
                            &format!("неподдерживаемая зависимость `{b}`"),
                        ));
                    }
                }
            }
            if record_top_imports {
                record_import_aliases(stmt, imports);
            }
        }
        S::FunctionDef(f) => {
            validate_fn_parts(src, &f.decorator_list, &f.args, &f.body, imports)?;
        }
        S::AsyncFunctionDef(f) => {
            validate_fn_parts(src, &f.decorator_list, &f.args, &f.body, imports)?;
        }
        S::ClassDef(c) => {
            for d in &c.decorator_list {
                validate_expr(src, d, imports)?;
            }
            for b in &c.bases {
                validate_expr(src, b, imports)?;
            }
            for s in &c.body {
                validate_stmt(src, s, imports, false, false)?;
            }
        }
        S::Return(r) => {
            if let Some(v) = &r.value {
                validate_expr(src, v, imports)?;
            }
        }
        S::Delete(d) => {
            for t in &d.targets {
                validate_expr(src, t, imports)?;
            }
        }
        S::Assign(a) => {
            for t in &a.targets {
                validate_expr(src, t, imports)?;
            }
            validate_expr(src, &a.value, imports)?;
        }
        S::AnnAssign(a) => {
            validate_expr(src, &a.target, imports)?;
            if let Some(v) = &a.value {
                validate_expr(src, v, imports)?;
            }
        }
        S::AugAssign(a) => {
            validate_expr(src, &a.target, imports)?;
            validate_expr(src, &a.value, imports)?;
        }
        S::For(f) => {
            validate_expr(src, &f.target, imports)?;
            validate_expr(src, &f.iter, imports)?;
            for s in f.body.iter().chain(&f.orelse) {
                validate_stmt(src, s, imports, false, allow_optional_import)?;
            }
        }
        S::AsyncFor(f) => {
            validate_expr(src, &f.target, imports)?;
            validate_expr(src, &f.iter, imports)?;
            for s in f.body.iter().chain(&f.orelse) {
                validate_stmt(src, s, imports, false, allow_optional_import)?;
            }
        }
        S::While(w) => {
            validate_expr(src, &w.test, imports)?;
            for s in w.body.iter().chain(&w.orelse) {
                validate_stmt(src, s, imports, false, allow_optional_import)?;
            }
        }
        S::If(i) => {
            validate_expr(src, &i.test, imports)?;
            for s in i.body.iter().chain(&i.orelse) {
                validate_stmt(src, s, imports, false, allow_optional_import)?;
            }
        }
        S::With(w) => {
            for item in &w.items {
                validate_expr(src, &item.context_expr, imports)?;
                if let Some(v) = &item.optional_vars {
                    validate_expr(src, v, imports)?;
                }
            }
            for s in &w.body {
                validate_stmt(src, s, imports, false, allow_optional_import)?;
            }
        }
        S::AsyncWith(w) => {
            for item in &w.items {
                validate_expr(src, &item.context_expr, imports)?;
                if let Some(v) = &item.optional_vars {
                    validate_expr(src, v, imports)?;
                }
            }
            for s in &w.body {
                validate_stmt(src, s, imports, false, allow_optional_import)?;
            }
        }
        S::Match(m) => {
            validate_expr(src, &m.subject, imports)?;
            for c in &m.cases {
                if let Some(g) = &c.guard {
                    validate_expr(src, g, imports)?;
                }
                for s in &c.body {
                    validate_stmt(src, s, imports, false, allow_optional_import)?;
                }
            }
        }
        S::Raise(r) => {
            if let Some(e) = &r.exc {
                validate_expr(src, e, imports)?;
            }
            if let Some(c) = &r.cause {
                validate_expr(src, c, imports)?;
            }
        }
        S::Try(t) => {
            let opt = allow_optional_import || catches_import_error(&t.handlers);
            for s in &t.body {
                validate_stmt(src, s, imports, false, opt)?;
            }
            for s in t.orelse.iter().chain(&t.finalbody) {
                validate_stmt(src, s, imports, false, allow_optional_import)?;
            }
            for h in &t.handlers {
                let ast::ExceptHandler::ExceptHandler(eh) = h;
                if let Some(ty) = &eh.type_ {
                    validate_expr(src, ty, imports)?;
                }
                for s in &eh.body {
                    validate_stmt(src, s, imports, false, allow_optional_import)?;
                }
            }
        }
        S::TryStar(t) => {
            let opt = allow_optional_import || catches_import_error(&t.handlers);
            for s in &t.body {
                validate_stmt(src, s, imports, false, opt)?;
            }
            for s in t.orelse.iter().chain(&t.finalbody) {
                validate_stmt(src, s, imports, false, allow_optional_import)?;
            }
            for h in &t.handlers {
                let ast::ExceptHandler::ExceptHandler(eh) = h;
                if let Some(ty) = &eh.type_ {
                    validate_expr(src, ty, imports)?;
                }
                for s in &eh.body {
                    validate_stmt(src, s, imports, false, allow_optional_import)?;
                }
            }
        }
        S::Assert(a) => {
            validate_expr(src, &a.test, imports)?;
            if let Some(m) = &a.msg {
                validate_expr(src, m, imports)?;
            }
        }
        S::Expr(e) => validate_expr(src, &e.value, imports)?,
        S::Global(_)
        | S::Nonlocal(_)
        | S::Pass(_)
        | S::Break(_)
        | S::Continue(_)
        | S::TypeAlias(_) => {}
    }
    Ok(())
}

fn validate_fn_parts(
    src: &str,
    decorators: &[E],
    args: &ast::Arguments,
    body: &[S],
    imports: &BTreeMap<String, String>,
) -> Result<(), String> {
    let mut local_imports = imports.clone();
    for d in decorators {
        validate_expr(src, d, &local_imports)?;
    }
    for a in args
        .posonlyargs
        .iter()
        .chain(&args.args)
        .chain(&args.kwonlyargs)
    {
        if let Some(def) = &a.default {
            validate_expr(src, def, &local_imports)?;
        }
    }
    for s in body {
        validate_stmt(src, s, &mut local_imports, true, false)?;
    }
    Ok(())
}

fn validate_expr(src: &str, expr: &E, imports: &BTreeMap<String, String>) -> Result<(), String> {
    match expr {
        E::Call(c) => {
            check_blocked_call(src, c, imports)?;
            validate_expr(src, &c.func, imports)?;
            for a in &c.args {
                validate_expr(src, a, imports)?;
            }
            for k in &c.keywords {
                validate_expr(src, &k.value, imports)?;
            }
        }
        E::BoolOp(b) => {
            for v in &b.values {
                validate_expr(src, v, imports)?;
            }
        }
        E::NamedExpr(n) => {
            validate_expr(src, &n.target, imports)?;
            validate_expr(src, &n.value, imports)?;
        }
        E::BinOp(b) => {
            validate_expr(src, &b.left, imports)?;
            validate_expr(src, &b.right, imports)?;
        }
        E::UnaryOp(u) => validate_expr(src, &u.operand, imports)?,
        E::Lambda(l) => {
            for a in l
                .args
                .posonlyargs
                .iter()
                .chain(&l.args.args)
                .chain(&l.args.kwonlyargs)
            {
                if let Some(def) = &a.default {
                    validate_expr(src, def, imports)?;
                }
            }
            validate_expr(src, &l.body, imports)?;
        }
        E::IfExp(i) => {
            validate_expr(src, &i.test, imports)?;
            validate_expr(src, &i.body, imports)?;
            validate_expr(src, &i.orelse, imports)?;
        }
        E::Dict(d) => {
            for k in d.keys.iter().flatten() {
                validate_expr(src, k, imports)?;
            }
            for v in &d.values {
                validate_expr(src, v, imports)?;
            }
        }
        E::Set(s) => {
            for e in &s.elts {
                validate_expr(src, e, imports)?;
            }
        }
        E::ListComp(lc) => {
            validate_expr(src, &lc.elt, imports)?;
            validate_comps(src, &lc.generators, imports)?;
        }
        E::SetComp(sc) => {
            validate_expr(src, &sc.elt, imports)?;
            validate_comps(src, &sc.generators, imports)?;
        }
        E::GeneratorExp(ge) => {
            validate_expr(src, &ge.elt, imports)?;
            validate_comps(src, &ge.generators, imports)?;
        }
        E::DictComp(dc) => {
            validate_expr(src, &dc.key, imports)?;
            validate_expr(src, &dc.value, imports)?;
            validate_comps(src, &dc.generators, imports)?;
        }
        E::Await(a) => validate_expr(src, &a.value, imports)?,
        E::Yield(y) => {
            if let Some(v) = &y.value {
                validate_expr(src, v, imports)?;
            }
        }
        E::YieldFrom(y) => validate_expr(src, &y.value, imports)?,
        E::Compare(c) => {
            validate_expr(src, &c.left, imports)?;
            for x in &c.comparators {
                validate_expr(src, x, imports)?;
            }
        }
        E::FormattedValue(fv) => {
            validate_expr(src, &fv.value, imports)?;
            if let Some(fs) = &fv.format_spec {
                validate_expr(src, fs, imports)?;
            }
        }
        E::JoinedStr(js) => {
            for v in &js.values {
                validate_expr(src, v, imports)?;
            }
        }
        E::Attribute(a) => validate_expr(src, &a.value, imports)?,
        E::Subscript(s) => {
            validate_expr(src, &s.value, imports)?;
            validate_expr(src, &s.slice, imports)?;
        }
        E::Starred(s) => validate_expr(src, &s.value, imports)?,
        E::List(l) => {
            for e in &l.elts {
                validate_expr(src, e, imports)?;
            }
        }
        E::Tuple(t) => {
            for e in &t.elts {
                validate_expr(src, e, imports)?;
            }
        }
        E::Slice(sl) => {
            if let Some(l) = &sl.lower {
                validate_expr(src, l, imports)?;
            }
            if let Some(u) = &sl.upper {
                validate_expr(src, u, imports)?;
            }
            if let Some(st) = &sl.step {
                validate_expr(src, st, imports)?;
            }
        }
        E::Constant(_) | E::Name(_) => {}
    }
    Ok(())
}

fn validate_comps(
    src: &str,
    gens: &[ast::Comprehension],
    imports: &BTreeMap<String, String>,
) -> Result<(), String> {
    for g in gens {
        validate_expr(src, &g.target, imports)?;
        validate_expr(src, &g.iter, imports)?;
        for cond in &g.ifs {
            validate_expr(src, cond, imports)?;
        }
    }
    Ok(())
}

fn check_blocked_call(
    src: &str,
    call: &ast::ExprCall,
    imports: &BTreeMap<String, String>,
) -> Result<(), String> {
    if let Some(canon) = resolve_canonical_path(&call.func, imports) {
        validate_tl(src, call, &canon, true)?;
        if matches!(
            canon.as_str(),
            "subprocess.run"
                | "subprocess.check_call"
                | "subprocess.check_output"
                | "asyncio.create_subprocess_exec"
        ) {
            let executable = match call.args.first() {
                Some(E::List(l)) => l.elts.first(),
                Some(E::Tuple(t)) => t.elts.first(),
                Some(E::Starred(_)) => None,
                first => first,
            };
            if executable
                .and_then(str_lit)
                .is_some_and(|s| !matches!(s, "ffmpeg" | "ffprobe"))
                || call.keywords.iter().any(|k| {
                    k.arg.as_deref() == Some("shell")
                        && !matches!(&k.value,E::Constant(v) if v.value==C::Bool(false))
                })
            {
                return Err(at(
                    src,
                    call,
                    "разрешены только ffmpeg и ffprobe с массивом аргументов без shell",
                ));
            }
            return Ok(());
        }
        if canon.starts_with("shutil.")
            && !matches!(canon.as_str(), "shutil.which" | "shutil.rmtree")
        {
            return Err(at(
                src,
                call,
                &format!("неподдерживаемая операция `{canon}`"),
            ));
        }
        if canon == "subprocess"
            || canon.starts_with("subprocess.")
            || matches!(
                canon.as_str(),
                "os.system"
                    | "os.popen"
                    | "asyncio.create_subprocess_exec"
                    | "asyncio.create_subprocess_shell"
                    | "builtins.eval"
                    | "builtins.exec"
                    | "builtins.compile"
                    | "builtins.__import__"
            )
        {
            return Err(at(
                src,
                call,
                &format!("вызов `{canon}` не поддерживается в песочнице WASM"),
            ));
        }
    }
    match &*call.func {
        E::Name(n) => {
            let name = n.id.as_str();
            // Allow `from re import compile; compile(...)`.
            if name == "compile" && imports.get("compile").map(String::as_str) == Some("re.compile")
            {
                return Ok(());
            }
            if BLOCKED_BARE_CALLS.contains(&name) {
                return Err(at(
                    src,
                    call,
                    &format!("вызов `{name}` не поддерживается в песочнице WASM"),
                ));
            }
        }
        E::Attribute(a) => {
            let attr = a.attr.as_str();
            if ident(&a.value) == Some("subprocess") {
                return Err(at(
                    src,
                    call,
                    &format!("вызов `subprocess.{attr}` не поддерживается в песочнице WASM"),
                ));
            }
            if ident(&a.value) == Some("os") && matches!(attr, "system" | "popen") {
                return Err(at(
                    src,
                    call,
                    &format!("вызов `os.{attr}` не поддерживается в песочнице WASM"),
                ));
            }
            if BLOCKED_ATTR_CALLS.contains(&attr) {
                return Err(at(
                    src,
                    call,
                    &format!("вызов `{attr}` не поддерживается в WASM-модулях"),
                ));
            }
        }
        _ => {}
    }
    Ok(())
}

// ============================================================================
// Constant Evaluation & Class / Module Analysis
// ============================================================================

fn eval_const_str(e: &E, env: &BTreeMap<String, String>) -> Option<String> {
    match e {
        E::Constant(c) => match &c.value {
            C::Str(s) => Some(s.clone()),
            C::Int(i) => Some(i.to_string()),
            C::Float(f) => Some(f.to_string()),
            C::Bool(b) => Some(if *b { "True".into() } else { "False".into() }),
            C::None => Some("None".into()),
            _ => None,
        },
        E::Name(n) => env.get(n.id.as_str()).cloned(),
        E::BinOp(b) => match b.op {
            ast::Operator::Add => {
                let l = eval_const_str(&b.left, env)?;
                let r = eval_const_str(&b.right, env)?;
                Some(format!("{l}{r}"))
            }
            ast::Operator::Mult => {
                if let (Some(s), Some(n)) = (eval_const_str(&b.left, env), eval_const_int(&b.right))
                {
                    return Some(s.repeat(n.clamp(0, 1024) as usize));
                }
                if let (Some(n), Some(s)) = (eval_const_int(&b.left), eval_const_str(&b.right, env))
                {
                    return Some(s.repeat(n.clamp(0, 1024) as usize));
                }
                None
            }
            _ => None,
        },
        E::JoinedStr(js) => {
            let mut out = String::new();
            for v in &js.values {
                match v {
                    E::Constant(c) => {
                        if let C::Str(s) = &c.value {
                            out.push_str(s);
                        } else {
                            return None;
                        }
                    }
                    E::FormattedValue(fv) if fv.format_spec.is_none() => {
                        out.push_str(&eval_const_str(&fv.value, env)?);
                    }
                    _ => return None,
                }
            }
            Some(out)
        }
        E::Call(c)
            if c.keywords.is_empty()
                && c.args.len() == 1
                && matches!(&*c.func, E::Attribute(a) if a.attr.as_str() == "join") =>
        {
            let E::Attribute(a) = &*c.func else {
                unreachable!()
            };
            let sep = eval_const_str(&a.value, env)?;
            let elts = match &c.args[0] {
                E::List(l) => &l.elts,
                E::Tuple(t) => &t.elts,
                _ => return None,
            };
            let mut parts = Vec::with_capacity(elts.len());
            for item in elts {
                parts.push(eval_const_str(item, env)?);
            }
            Some(parts.join(&sep))
        }
        _ => None,
    }
}

fn eval_const_int(e: &E) -> Option<i64> {
    match e {
        E::Constant(c) => match &c.value {
            C::Int(i) => i.to_string().parse::<i64>().ok(),
            C::Bool(b) => Some(i64::from(*b)),
            _ => None,
        },
        E::UnaryOp(u) if u.op == ast::UnaryOp::USub => eval_const_int(&u.operand).map(|n| -n),
        E::UnaryOp(u) if u.op == ast::UnaryOp::UAdd => eval_const_int(&u.operand),
        _ => None,
    }
}

fn eval_const_bool(e: &E) -> Option<bool> {
    match e {
        E::Constant(c) => match &c.value {
            C::Bool(b) => Some(*b),
            C::Int(i) => Some(i.to_string() != "0"),
            C::None => Some(false),
            C::Str(s) => Some(!s.is_empty()),
            _ => None,
        },
        _ => None,
    }
}

fn eval_manifest_default(e: &E, env: &BTreeMap<String, String>) -> String {
    let raw = match e {
        E::Constant(c) => match &c.value {
            C::None => String::new(),
            C::Bool(b) => if *b { "true" } else { "false" }.into(),
            C::Int(i) => i.to_string(),
            C::Float(f) => format!("{f}"),
            C::Str(s) => s.clone(),
            _ => String::new(),
        },
        E::UnaryOp(u) if u.op == ast::UnaryOp::USub => {
            eval_const_int(e).map(|n| n.to_string()).unwrap_or_default()
        }
        E::List(l) => {
            let items: Vec<serde_json::Value> =
                l.elts.iter().map(|x| const_to_json(x, env)).collect();
            serde_json::Value::Array(items).to_string()
        }
        E::Tuple(t) => {
            let items: Vec<serde_json::Value> =
                t.elts.iter().map(|x| const_to_json(x, env)).collect();
            serde_json::Value::Array(items).to_string()
        }
        E::Dict(d) => {
            let mut map = serde_json::Map::new();
            for (k, v) in d.keys.iter().zip(&d.values) {
                if let Some(ke) = k
                    && let Some(ks) = eval_const_str(ke, env)
                {
                    map.insert(ks, const_to_json(v, env));
                }
            }
            serde_json::Value::Object(map).to_string()
        }
        _ => eval_const_str(e, env).unwrap_or_default(),
    };
    truncate_utf8(&raw.replace(['\r', '\n', '\0'], " "), 512)
}

fn const_to_json(e: &E, env: &BTreeMap<String, String>) -> serde_json::Value {
    match e {
        E::Constant(c) => match &c.value {
            C::None => serde_json::Value::Null,
            C::Bool(b) => serde_json::json!(*b),
            C::Int(i) => i
                .to_string()
                .parse::<i64>()
                .map(|n| serde_json::json!(n))
                .unwrap_or_else(|_| serde_json::json!(i.to_string())),
            C::Float(f) => serde_json::json!(*f),
            C::Str(s) => serde_json::json!(s),
            _ => serde_json::Value::Null,
        },
        E::List(l) => {
            serde_json::Value::Array(l.elts.iter().map(|x| const_to_json(x, env)).collect())
        }
        E::Tuple(t) => {
            serde_json::Value::Array(t.elts.iter().map(|x| const_to_json(x, env)).collect())
        }
        _ => eval_const_str(e, env)
            .map(|s| serde_json::json!(s))
            .unwrap_or(serde_json::Value::Null),
    }
}

#[derive(Clone, Copy)]
enum FnRef<'a> {
    Sync(&'a ast::StmtFunctionDef),
    Async(&'a ast::StmtAsyncFunctionDef),
}

impl<'a> FnRef<'a> {
    fn name(&self) -> &'a str {
        match self {
            FnRef::Sync(f) => f.name.as_str(),
            FnRef::Async(f) => f.name.as_str(),
        }
    }
    fn args(&self) -> &'a ast::Arguments {
        match self {
            FnRef::Sync(f) => &f.args,
            FnRef::Async(f) => &f.args,
        }
    }
    fn body(&self) -> &'a [S] {
        match self {
            FnRef::Sync(f) => &f.body,
            FnRef::Async(f) => &f.body,
        }
    }
    fn decorators(&self) -> &'a [E] {
        match self {
            FnRef::Sync(f) => &f.decorator_list,
            FnRef::Async(f) => &f.decorator_list,
        }
    }
}

impl Ranged for FnRef<'_> {
    fn range(&self) -> ast::text_size::TextRange {
        match self {
            FnRef::Sync(f) => f.range(),
            FnRef::Async(f) => f.range(),
        }
    }
}

struct CmdEntry {
    name: String,
    method: String,
    doc: String,
}

struct WatcherEntry {
    method: String,
    mode: String,
    only_pm: bool,
    only_groups: bool,
    only_media: bool,
    no_media: bool,
    startswith: Option<String>,
    contains: Option<String>,
}

fn uses_self_default(expr: &E) -> bool {
    match expr {
        E::Name(n) => n.id.as_str() == "self",
        E::Attribute(a) => uses_self_default(&a.value),
        E::Call(c) => {
            uses_self_default(&c.func)
                || c.args.iter().any(uses_self_default)
                || c.keywords.iter().any(|k| uses_self_default(&k.value))
        }
        E::Subscript(s) => uses_self_default(&s.value) || uses_self_default(&s.slice),
        E::BinOp(b) => uses_self_default(&b.left) || uses_self_default(&b.right),
        E::List(l) => l.elts.iter().any(uses_self_default),
        E::Dict(d) => d.values.iter().any(uses_self_default),
        _ => false,
    }
}

struct ConfigEntry<'a> {
    key: String,
    default_expr: &'a E,
    manifest_default: String,
}

struct ModMethod<'a> {
    fn_ref: FnRef<'a>,
    is_static: bool,
    setter: bool,
}

struct LoopEntry {
    name: String,
    interval: u64,
    autostart: bool,
}

struct ModuleClassInfo<'a> {
    raw_name: String,
    strings_static: Vec<(String, String)>,
    strings_ru_static: Vec<(String, String)>,
    strings_dynamic: Vec<(String, &'a E)>,
    strings_ru_dynamic: Vec<(String, &'a E)>,
    config_values: Vec<ConfigEntry<'a>>,
    class_attrs: Vec<(String, &'a E)>,
    methods: Vec<ModMethod<'a>>,
    method_names: BTreeSet<String>,
    property_names: BTreeSet<String>,
    has_init: bool,
    client_ready_params: Option<usize>,
    commands: Vec<CmdEntry>,
    watchers: Vec<WatcherEntry>,
    watch_mode: Option<String>,
    loops: Vec<LoopEntry>,
}

struct HelperMethod<'a> {
    name: String,
    fn_ref: FnRef<'a>,
}

struct DataclassField<'a> {
    name: String,
    default: Option<&'a E>,
}

struct HelperClassInfo<'a> {
    name: String,
    bases: Vec<String>,
    is_enum: bool,
    is_val_enum: bool,
    is_dataclass: bool,
    class_attrs: Vec<(String, &'a E)>,
    dataclass_fields: Vec<DataclassField<'a>>,
    methods: Vec<HelperMethod<'a>>,
    static_methods: Vec<HelperMethod<'a>>,
    class_methods: Vec<HelperMethod<'a>>,
    properties: Vec<HelperMethod<'a>>,
}

struct HelperClassMeta {
    bases: Vec<String>,
    methods: BTreeSet<String>,
    static_methods: BTreeSet<String>,
    class_methods: BTreeSet<String>,
    properties: BTreeSet<String>,
}

fn is_loader_module_class(c: &ast::StmtClassDef, imports: &BTreeMap<String, String>) -> bool {
    c.bases.iter().any(|b| {
        if let Some(canon) = resolve_canonical_path(b, imports) {
            if canon == "loader.Module" || canon.ends_with(".loader.Module") || canon == "Module" {
                return true;
            }
        }
        match b {
            E::Name(n) => n.id.as_str() == "Module",
            E::Attribute(a) => a.attr.as_str() == "Module",
            _ => false,
        }
    })
}

fn analyze_helper_class<'a>(
    src: &str,
    c: &'a ast::StmtClassDef,
    imports: &BTreeMap<String, String>,
) -> Result<HelperClassInfo<'a>, String> {
    let mut is_enum = false;
    let mut is_val_enum = false;
    let mut bases = Vec::new();
    for b in &c.bases {
        let cname = resolve_canonical_path(b, imports)
            .or_else(|| dotted_chain(b).map(|p| p.join(".")))
            .unwrap_or_default();
        let short = cname.rsplit('.').next().unwrap_or(&cname);
        match short {
            "Enum" | "Flag" => is_enum = true,
            "IntEnum" | "StrEnum" | "IntFlag" => {
                is_enum = true;
                is_val_enum = true;
            }
            "object" | "ABC" | "Generic" | "Protocol" | "" => {}
            other => bases.push(other.to_owned()),
        }
    }
    let is_dataclass = c.decorator_list.iter().any(|d| {
        let target = match d {
            E::Call(call) => &*call.func,
            other => other,
        };
        let path = resolve_canonical_path(target, imports)
            .or_else(|| dotted_chain(target).map(|p| p.join(".")))
            .unwrap_or_default();
        path == "dataclass" || path.ends_with(".dataclass")
    });

    let mut class_attrs = Vec::new();
    let mut dataclass_fields = Vec::new();
    let mut methods = Vec::new();
    let mut static_methods = Vec::new();
    let mut class_methods = Vec::new();
    let mut properties = Vec::new();

    for stmt in &c.body {
        if doc_str(stmt).is_some() || matches!(stmt, S::Pass(_)) {
            continue;
        }
        match stmt {
            S::Assign(a) => {
                if a.targets.len() == 1
                    && let Some(name) = ident(&a.targets[0])
                {
                    class_attrs.push((name.to_owned(), &*a.value));
                }
            }
            S::AnnAssign(a) => {
                if let Some(name) = ident(&a.target) {
                    if is_dataclass {
                        dataclass_fields.push(DataclassField {
                            name: name.to_owned(),
                            default: a.value.as_deref(),
                        });
                    }
                    if let Some(v) = &a.value {
                        class_attrs.push((name.to_owned(), &**v));
                    }
                }
            }
            S::FunctionDef(f) => classify_helper_method(
                FnRef::Sync(f),
                &mut methods,
                &mut static_methods,
                &mut class_methods,
                &mut properties,
            ),
            S::AsyncFunctionDef(f) => classify_helper_method(
                FnRef::Async(f),
                &mut methods,
                &mut static_methods,
                &mut class_methods,
                &mut properties,
            ),
            S::ClassDef(inner) => {
                return Err(at(
                    src,
                    inner,
                    "вложенные классы внутри вспомогательного класса не поддерживаются",
                ));
            }
            _ => {}
        }
    }

    Ok(HelperClassInfo {
        name: c.name.as_str().to_owned(),
        bases,
        is_enum,
        is_val_enum,
        is_dataclass,
        class_attrs,
        dataclass_fields,
        methods,
        static_methods,
        class_methods,
        properties,
    })
}

fn classify_helper_method<'a>(
    f: FnRef<'a>,
    methods: &mut Vec<HelperMethod<'a>>,
    static_methods: &mut Vec<HelperMethod<'a>>,
    class_methods: &mut Vec<HelperMethod<'a>>,
    properties: &mut Vec<HelperMethod<'a>>,
) {
    let mut is_static = false;
    let mut is_cls = false;
    let mut is_prop = false;
    for d in f.decorators() {
        match ident(d) {
            Some("staticmethod") => is_static = true,
            Some("classmethod") => is_cls = true,
            Some("property") => is_prop = true,
            _ => {}
        }
    }
    let hm = HelperMethod {
        name: f.name().to_owned(),
        fn_ref: f,
    };
    if is_static {
        static_methods.push(hm);
    } else if is_cls {
        class_methods.push(hm);
    } else if is_prop {
        properties.push(hm);
    } else {
        methods.push(hm);
    }
}

fn analyze_module_class<'a>(
    src: &str,
    c: &'a ast::StmtClassDef,
    imports: &BTreeMap<String, String>,
    const_strs: &BTreeMap<String, String>,
) -> Result<ModuleClassInfo<'a>, String> {
    let mut class_attrs = Vec::<(String, &'a E)>::new();
    let mut config_values = Vec::<ConfigEntry<'a>>::new();
    let mut methods = Vec::<ModMethod<'a>>::new();
    let mut method_names = BTreeSet::<String>::new();
    let mut property_names = BTreeSet::<String>::new();
    let mut has_init = false;
    let mut client_ready_params: Option<usize> = None;
    let mut commands = Vec::<CmdEntry>::new();
    let mut seen_cmds = BTreeSet::<String>::new();
    let mut watchers = Vec::<WatcherEntry>::new();
    let mut loops = Vec::<LoopEntry>::new();

    // Apply mutations in source order before separating literals from runtime expressions.
    let mut tables = BTreeMap::<String, Labels>::new();
    for stmt in &c.body {
        let (target, value, merge) = match stmt {
            S::Assign(a) if a.targets.len() == 1 => (&a.targets[0], &*a.value, false),
            S::AnnAssign(a) if a.value.is_some() => {
                (&*a.target, a.value.as_deref().unwrap(), false)
            }
            S::AugAssign(a) if a.op == ast::Operator::BitOr => (&*a.target, &*a.value, true),
            S::Expr(e) => {
                if let E::Call(call) = &*e.value
                    && let E::Attribute(attr) = &*call.func
                    && attr.attr.as_str() == "update"
                    && let Some(name) = ident(&attr.value)
                    && tables.contains_key(name)
                {
                    let mut changes = Labels::new();
                    collect_label_args(call, const_strs, &tables, &mut changes);
                    tables.get_mut(name).unwrap().extend(changes);
                }
                continue;
            }
            _ => continue,
        };
        if let E::Subscript(sub) = target
            && let Some(table) = ident(&sub.value).and_then(|n| tables.get_mut(n))
            && let Some(key) = eval_const_str(&sub.slice, const_strs)
        {
            table.insert(key, value);
        } else if let Some(name) = ident(target)
            && (name == "strings" || name.starts_with("strings_") || matches!(value, E::Dict(_)))
        {
            let mut changes = Labels::new();
            collect_labels(value, const_strs, &tables, &mut changes);
            if merge {
                tables.entry(name.to_owned()).or_default().extend(changes);
            } else {
                tables.insert(name.to_owned(), changes);
            }
        }
    }
    let mut base = tables.remove("strings_en").unwrap_or_default();
    base.extend(tables.remove("strings").unwrap_or_default());
    let (strings_static, strings_dynamic) = split_labels(base, const_strs);
    let (strings_ru_static, strings_ru_dynamic) =
        split_labels(tables.remove("strings_ru").unwrap_or_default(), const_strs);
    // Sub-pass B: class attrs, __init__ config extraction, methods, commands, watchers.
    let method_key = |stmt: &S| {
        let (name, decorators) = match stmt {
            S::FunctionDef(f) => (&f.name, &f.decorator_list),
            S::AsyncFunctionDef(f) => (&f.name, &f.decorator_list),
            _ => return None,
        };
        Some((name.to_string(), decorators.iter().any(|d| matches!(d, E::Attribute(a) if a.attr.as_str()=="setter" && ident(&a.value)==Some(name.as_str())))))
    };
    let last: BTreeMap<_, _> = c
        .body
        .iter()
        .enumerate()
        .filter_map(|(i, s)| method_key(s).map(|k| (k, i)))
        .collect();
    for (i, stmt) in c.body.iter().enumerate() {
        if let S::Assign(a) = stmt
            && a.targets.len() == 1
            && ident(&a.targets[0]) == Some("config")
            && let E::Call(call) = &*a.value
            && resolve_canonical_path(&call.func, imports)
                .is_some_and(|p| p.rsplit('.').next() == Some("ModuleConfig"))
        {
            extract_config_args(call, imports, const_strs, &mut config_values);
            continue;
        }
        if let Some(key) = method_key(stmt) {
            if last[&key] != i {
                continue;
            }
            if key.1 {
                let fn_ref = match stmt {
                    S::FunctionDef(f) => FnRef::Sync(f),
                    S::AsyncFunctionDef(f) => FnRef::Async(f),
                    _ => unreachable!(),
                };
                methods.push(ModMethod {
                    fn_ref,
                    is_static: false,
                    setter: true,
                });
                continue;
            }
        }
        if doc_str(stmt).is_some() || matches!(stmt, S::Pass(_)) {
            continue;
        }
        match stmt {
            S::Assign(a) => {
                if a.targets.len() == 1
                    && let Some(name) = ident(&a.targets[0])
                {
                    if name == "strings" || name.starts_with("strings_") {
                        continue;
                    }
                    class_attrs.push((name.to_owned(), &*a.value));
                }
            }
            S::AnnAssign(a) => {
                if let Some(name) = ident(&a.target)
                    && let Some(val) = &a.value
                {
                    if name == "strings" || name.starts_with("strings_") {
                        continue;
                    }
                    class_attrs.push((name.to_owned(), &**val));
                }
            }
            S::FunctionDef(f) => {
                process_module_method(
                    src,
                    FnRef::Sync(f),
                    imports,
                    const_strs,
                    &mut methods,
                    &mut method_names,
                    &mut property_names,
                    &mut has_init,
                    &mut client_ready_params,
                    &mut config_values,
                    &mut commands,
                    &mut seen_cmds,
                    &mut watchers,
                    &mut loops,
                )?;
            }
            S::AsyncFunctionDef(f) => {
                process_module_method(
                    src,
                    FnRef::Async(f),
                    imports,
                    const_strs,
                    &mut methods,
                    &mut method_names,
                    &mut property_names,
                    &mut has_init,
                    &mut client_ready_params,
                    &mut config_values,
                    &mut commands,
                    &mut seen_cmds,
                    &mut watchers,
                    &mut loops,
                )?;
            }
            S::ClassDef(inner) => {
                return Err(at(
                    src,
                    inner,
                    "вложенные классы внутри loader.Module не поддерживаются",
                ));
            }
            _ => {}
        }
    }

    let watch_mode = if watchers.is_empty() {
        None
    } else {
        let mut has_in = false;
        let mut has_out = false;
        let mut has_all = false;
        for w in &watchers {
            match w.mode.as_str() {
                "in" => has_in = true,
                "out" => has_out = true,
                _ => has_all = true,
            }
        }
        Some(if has_all || (has_in && has_out) {
            "all".into()
        } else if has_in {
            "in".into()
        } else if has_out {
            "out".into()
        } else {
            "all".into()
        })
    };

    let raw_name = strings_static
        .iter()
        .find(|(k, _)| k == "name")
        .map(|(_, v)| v.clone())
        .or_else(|| {
            strings_ru_static
                .iter()
                .find(|(k, _)| k == "name")
                .map(|(_, v)| v.clone())
        })
        .unwrap_or_else(|| {
            c.name
                .as_str()
                .strip_suffix("Mod")
                .or_else(|| c.name.as_str().strip_suffix("Module"))
                .filter(|s| !s.is_empty())
                .unwrap_or(c.name.as_str())
                .to_owned()
        });

    Ok(ModuleClassInfo {
        raw_name,
        strings_static,
        strings_ru_static,
        strings_dynamic,
        strings_ru_dynamic,
        config_values,
        class_attrs,
        methods,
        method_names,
        property_names,
        has_init,
        client_ready_params,
        commands,
        watchers,
        watch_mode,
        loops,
    })
}

type Labels<'a> = BTreeMap<String, &'a E>;

fn collect_label_args<'a>(
    call: &'a ast::ExprCall,
    constants: &BTreeMap<String, String>,
    tables: &BTreeMap<String, Labels<'a>>,
    out: &mut Labels<'a>,
) {
    for arg in &call.args {
        collect_labels(arg, constants, tables, out);
    }
    for kw in &call.keywords {
        if let Some(key) = &kw.arg {
            out.insert(key.to_string(), &kw.value);
        } else {
            collect_labels(&kw.value, constants, tables, out);
        }
    }
}

fn collect_labels<'a>(
    expr: &'a E,
    constants: &BTreeMap<String, String>,
    tables: &BTreeMap<String, Labels<'a>>,
    out: &mut Labels<'a>,
) {
    match expr {
        E::Name(n) => {
            if let Some(table) = tables.get(n.id.as_str()) {
                out.extend(table.clone());
            }
        }
        E::Dict(d) => {
            for (key, value) in d.keys.iter().zip(&d.values) {
                if let Some(key) = key {
                    if let Some(k) = eval_const_str(key, constants) {
                        out.insert(k, value);
                    }
                } else {
                    collect_labels(value, constants, tables, out);
                }
            }
        }
        E::BinOp(b) if b.op == ast::Operator::BitOr => {
            collect_labels(&b.left, constants, tables, out);
            collect_labels(&b.right, constants, tables, out);
        }
        E::Call(call) if ident(&call.func) == Some("dict") => {
            collect_label_args(call, constants, tables, out)
        }
        E::Call(call) => {
            if let E::Attribute(a) = &*call.func
                && a.attr.as_str() == "copy"
            {
                collect_labels(&a.value, constants, tables, out);
            }
        }
        _ => {}
    }
}

fn split_labels<'a>(
    labels: Labels<'a>,
    constants: &BTreeMap<String, String>,
) -> (Vec<(String, String)>, Vec<(String, &'a E)>) {
    let mut literals = Vec::new();
    let mut dynamic = Vec::new();
    for (key, value) in labels {
        if let Some(text) = eval_const_str(value, constants) {
            literals.push((key, text));
        } else {
            dynamic.push((key, value));
        }
    }
    (literals, dynamic)
}

#[allow(clippy::too_many_arguments)]
fn process_module_method<'a>(
    src: &str,
    f: FnRef<'a>,
    imports: &BTreeMap<String, String>,
    const_strs: &BTreeMap<String, String>,
    methods: &mut Vec<ModMethod<'a>>,
    method_names: &mut BTreeSet<String>,
    property_names: &mut BTreeSet<String>,
    has_init: &mut bool,
    client_ready_params: &mut Option<usize>,
    config_values: &mut Vec<ConfigEntry<'a>>,
    commands: &mut Vec<CmdEntry>,
    seen_cmds: &mut BTreeSet<String>,
    watchers: &mut Vec<WatcherEntry>,
    loops: &mut Vec<LoopEntry>,
) -> Result<(), String> {
    let fname = f.name();
    let mut is_static = false;
    let mut is_prop = false;
    let mut cmd_deco: Option<&ast::ExprCall> = None;
    let mut bare_cmd_deco = false;
    let mut watcher_deco: Option<Option<&ast::ExprCall>> = None;
    let mut loop_deco: Option<Option<&ast::ExprCall>> = None;

    for d in f.decorators() {
        match d {
            E::Name(n) if n.id.as_str() == "staticmethod" => is_static = true,
            E::Name(n) if n.id.as_str() == "property" => is_prop = true,
            E::Call(c) => {
                let path = resolve_canonical_path(&c.func, imports)
                    .or_else(|| dotted_chain(&c.func).map(|p| p.join(".")))
                    .unwrap_or_default();
                let short = path.rsplit('.').next().unwrap_or(&path);
                if short == "command" {
                    cmd_deco = Some(c);
                } else if short == "watcher" {
                    watcher_deco = Some(Some(c));
                } else if short == "loop" {
                    loop_deco = Some(Some(c));
                }
            }
            other => {
                let path = resolve_canonical_path(other, imports)
                    .or_else(|| dotted_chain(other).map(|p| p.join(".")))
                    .unwrap_or_default();
                let short = path.rsplit('.').next().unwrap_or(&path);
                if short == "command" {
                    bare_cmd_deco = true;
                } else if short == "watcher" {
                    watcher_deco = Some(None);
                } else if short == "loop" {
                    loop_deco = Some(None);
                }
            }
        }
    }

    if fname == "__init__" {
        *has_init = true;
        extract_config_from_init(f.body(), imports, const_strs, config_values);
    } else if fname == "client_ready" {
        extract_config_from_init(f.body(), imports, const_strs, config_values);
        let total = f.args().posonlyargs.len() + f.args().args.len();
        *client_ready_params = Some(total.saturating_sub(if is_static { 0 } else { 1 }));
    }

    if is_prop {
        property_names.insert(fname.to_owned());
    }
    method_names.insert(fname.to_owned());
    methods.push(ModMethod {
        fn_ref: f,
        is_static,
        setter: false,
    });

    // Command detection
    let is_cmd = cmd_deco.is_some()
        || bare_cmd_deco
        || (!fname.starts_with('_') && fname.len() > 3 && fname.ends_with("cmd"));
    if is_cmd {
        let base_cmd = if fname.len() > 3 && fname.ends_with("cmd") {
            &fname[..fname.len() - 3]
        } else {
            fname
        }
        .to_lowercase();

        let mut ru_doc: Option<String> = None;
        let mut en_doc: Option<String> = None;
        let mut aliases: Vec<String> = Vec::new();

        if let Some(call) = cmd_deco {
            if let Some(first) = call.args.first()
                && let Some(s) = eval_const_str(first, const_strs)
            {
                en_doc = Some(s);
            }
            for kw in &call.keywords {
                match kw.arg.as_deref() {
                    Some("ru_doc") => {
                        ru_doc = eval_const_str(&kw.value, const_strs);
                    }
                    Some("en_doc") => {
                        en_doc = eval_const_str(&kw.value, const_strs);
                    }
                    Some("alias") | Some("aliases") => {
                        extract_aliases(&kw.value, const_strs, &mut aliases);
                    }
                    _ => {}
                }
            }
        }
        let body_doc = f.body().first().and_then(doc_str).map(str::to_owned);
        let desc = ru_doc.or(body_doc).or(en_doc).unwrap_or_default();

        if !is_identifier(&base_cmd) {
            return Err(at(
                src,
                &f,
                &format!("недопустимое имя команды `{base_cmd}`"),
            ));
        }
        if !seen_cmds.insert(base_cmd.clone()) {
            return Err(at(
                src,
                &f,
                &format!("повторяющееся имя команды `{base_cmd}`"),
            ));
        }
        commands.push(CmdEntry {
            name: base_cmd,
            method: fname.to_owned(),
            doc: desc.clone(),
        });
        for al in aliases {
            let al = al.to_lowercase();
            if is_identifier(&al) && seen_cmds.insert(al.clone()) {
                commands.push(CmdEntry {
                    name: al,
                    method: fname.to_owned(),
                    doc: desc.clone(),
                });
            }
        }
    }

    // Watcher detection
    if watcher_deco.is_some() || fname == "watcher" {
        let mut has_in = false;
        let mut has_out = false;
        let mut only_pm = false;
        let mut only_groups = false;
        let mut only_media = false;
        let mut no_media = false;
        let mut startswith = None;
        let mut contains = None;

        if let Some(Some(call)) = watcher_deco {
            for arg in &call.args {
                if let Some(tag) = eval_const_str(arg, const_strs) {
                    match tag.as_str() {
                        "in" => has_in = true,
                        "out" => has_out = true,
                        "only_pm" => only_pm = true,
                        "only_groups" => only_groups = true,
                        "only_media" => only_media = true,
                        "no_media" => no_media = true,
                        _ => {}
                    }
                }
            }
            for kw in &call.keywords {
                match kw.arg.as_deref() {
                    Some("in_") | Some("in") if eval_const_bool(&kw.value) == Some(true) => {
                        has_in = true;
                    }
                    Some("out") if eval_const_bool(&kw.value) == Some(true) => has_out = true,
                    Some("only_pm") if eval_const_bool(&kw.value) == Some(true) => only_pm = true,
                    Some("only_groups") if eval_const_bool(&kw.value) == Some(true) => {
                        only_groups = true;
                    }
                    Some("only_media") if eval_const_bool(&kw.value) == Some(true) => {
                        only_media = true;
                    }
                    Some("no_media") if eval_const_bool(&kw.value) == Some(true) => {
                        no_media = true;
                    }
                    Some("startswith") => {
                        startswith = eval_const_str(&kw.value, const_strs);
                    }
                    Some("contains") => {
                        contains = eval_const_str(&kw.value, const_strs);
                    }
                    _ => {}
                }
            }
        }
        let mode = if has_in && !has_out {
            "in".into()
        } else if has_out && !has_in {
            "out".into()
        } else {
            "all".into()
        };
        watchers.push(WatcherEntry {
            method: fname.to_owned(),
            mode,
            only_pm,
            only_groups,
            only_media,
            no_media,
            startswith,
            contains,
        });
    }

    if let Some(opt_call) = loop_deco {
        let mut interval = 10u64;
        let mut autostart = false;
        let eval_secs = |e: &E| -> Option<u64> {
            match e {
                E::Constant(c) => match &c.value {
                    C::Int(i) => i
                        .to_string()
                        .parse::<i64>()
                        .ok()
                        .map(|n| n.clamp(5, 86400) as u64),
                    C::Float(f) if f.is_finite() => Some(f.clamp(5.0, 86400.0) as u64),
                    _ => None,
                },
                _ => None,
            }
        };
        if let Some(call) = opt_call {
            if let Some(arg0) = call.args.first().and_then(eval_secs) {
                interval = arg0;
            }
            if let Some(arg1) = call.args.get(1).and_then(eval_const_bool) {
                autostart = arg1;
            }
            for kw in &call.keywords {
                match kw.arg.as_deref() {
                    Some("interval") => {
                        if let Some(v) = eval_secs(&kw.value) {
                            interval = v;
                        }
                    }
                    Some("autostart") => {
                        if let Some(v) = eval_const_bool(&kw.value) {
                            autostart = v;
                        }
                    }
                    _ => {}
                }
            }
        }
        if is_identifier(&fname.to_lowercase()) && loops.len() < 8 {
            loops.push(LoopEntry {
                name: fname.to_owned(),
                interval: interval.clamp(5, 86400),
                autostart,
            });
        }
    }

    Ok(())
}

fn extract_aliases(e: &E, const_strs: &BTreeMap<String, String>, out: &mut Vec<String>) {
    if let Some(s) = eval_const_str(e, const_strs) {
        out.push(s);
        return;
    }
    let elts = match e {
        E::List(l) => &l.elts,
        E::Tuple(t) => &t.elts,
        E::Set(s) => &s.elts,
        _ => return,
    };
    for item in elts {
        if let Some(s) = eval_const_str(item, const_strs) {
            out.push(s);
        }
    }
}

fn is_module_config_assign<'a>(
    stmt: &'a S,
    imports: &BTreeMap<String, String>,
) -> Option<&'a ast::ExprCall> {
    let S::Assign(a) = stmt else { return None };
    if a.targets.len() != 1
        || !matches!(&a.targets[0], E::Attribute(attr) if ident(&attr.value)==Some("self"))
    {
        return None;
    }
    let E::Call(call) = &*a.value else {
        return None;
    };
    let path = resolve_canonical_path(&call.func, imports)
        .or_else(|| dotted_chain(&call.func).map(|p| p.join(".")))
        .unwrap_or_default();
    let short = path.rsplit('.').next().unwrap_or(&path);
    (short == "ModuleConfig").then_some(call)
}

fn extract_config_from_init<'a>(
    body: &'a [S],
    imports: &BTreeMap<String, String>,
    const_strs: &BTreeMap<String, String>,
    out: &mut Vec<ConfigEntry<'a>>,
) {
    for stmt in body {
        let Some(call) = is_module_config_assign(stmt, imports) else {
            continue;
        };
        extract_config_args(call, imports, const_strs, out);
    }
}

fn extract_config_args<'a>(
    call: &'a ast::ExprCall,
    imports: &BTreeMap<String, String>,
    const_strs: &BTreeMap<String, String>,
    out: &mut Vec<ConfigEntry<'a>>,
) {
    let mut idx = 0usize;
    while idx < call.args.len() {
        let arg = &call.args[idx];
        if let E::Call(cv) = arg {
            let path = resolve_canonical_path(&cv.func, imports)
                .or_else(|| dotted_chain(&cv.func).map(|p| p.join(".")))
                .unwrap_or_default();
            let short = path.rsplit('.').next().unwrap_or(&path);
            if short == "ConfigValue" {
                let key_expr = cv.args.first().or_else(|| {
                    cv.keywords
                        .iter()
                        .find(|k| k.arg.as_deref() == Some("option"))
                        .map(|k| &k.value)
                });
                let def_expr = cv.args.get(1).or_else(|| {
                    cv.keywords
                        .iter()
                        .find(|k| k.arg.as_deref() == Some("default"))
                        .map(|k| &k.value)
                });
                if let (Some(ke), Some(de)) = (key_expr, def_expr)
                    && let Some(key) = eval_const_str(ke, const_strs)
                {
                    out.push(ConfigEntry {
                        key,
                        default_expr: de,
                        manifest_default: eval_manifest_default(de, const_strs),
                    });
                }
                idx += 1;
                continue;
            }
        }
        // Legacy FTG/Hikka triple form: ModuleConfig("KEY", default, doc, ...)
        if idx + 1 < call.args.len()
            && let Some(key) = eval_const_str(arg, const_strs)
        {
            let de = &call.args[idx + 1];
            out.push(ConfigEntry {
                key,
                default_expr: de,
                manifest_default: eval_manifest_default(de, const_strs),
            });
            idx += 3;
            continue;
        }
        idx += 1;
    }
}

fn collect_target_names(target: &E, out: &mut BTreeSet<String>) {
    match target {
        E::Name(n) => {
            if n.id.as_str() != "_" {
                out.insert(n.id.as_str().to_owned());
            }
        }
        E::Tuple(t) => {
            for e in &t.elts {
                collect_target_names(e, out);
            }
        }
        E::List(l) => {
            for e in &l.elts {
                collect_target_names(e, out);
            }
        }
        E::Starred(s) => collect_target_names(&s.value, out),
        _ => {}
    }
}

// ============================================================================
// Transpiler Codegen Context & Top-Level Emitters
// ============================================================================

struct NestedFn {
    id: usize,
    code: String,
}

struct TranspileCtx<'a> {
    event_kinds: BTreeSet<String>,
    schema_paths: BTreeSet<String>,
    ref_builtins: BTreeSet<String>,
    src: &'a str,
    newlines: Vec<usize>,
    module_name: String,
    module_class_name: String,
    config_constants: BTreeMap<String, String>,
    imports: BTreeMap<String, String>,
    top_globals: BTreeSet<String>,
    top_fns: BTreeSet<String>,
    logger_names: BTreeSet<String>,
    class_methods: BTreeSet<String>,
    class_properties: BTreeSet<String>,
    class_setters: BTreeSet<String>,
    helper_class_names: BTreeSet<String>,
    helper_classes_meta: BTreeMap<String, HelperClassMeta>,
    nested_fns: Vec<NestedFn>,
}

impl TranspileCtx<'_> {
    fn mro(&self, cls: &str) -> Vec<String> {
        let mut order = Vec::new();
        let mut stack = vec![cls.to_owned()];
        while let Some(cur) = stack.pop() {
            if order.contains(&cur) {
                continue;
            }
            order.push(cur.clone());
            if let Some(meta) = self.helper_classes_meta.get(&cur) {
                for b in meta.bases.iter().rev() {
                    stack.push(b.clone());
                }
            }
        }
        order
    }
}

#[derive(Clone)]
enum SelfMode {
    None,
    Module,
    Instance {
        class_name: String,
        self_param: String,
    },
    ClassMethod {
        cls_param: String,
    },
}

#[derive(Clone)]
struct LoopFrame {
    prev_try_since_loop: usize,
    break_flag: Option<String>,
}

#[derive(Clone)]
struct NestedDefInfo {
    id: usize,
    captures: Vec<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum GenMode {
    None,
    List,
    ContextManager,
}

fn expr_has_yield(e: &E) -> bool {
    match e {
        E::Yield(_) | E::YieldFrom(_) => true,
        E::BoolOp(b) => b.values.iter().any(expr_has_yield),
        E::NamedExpr(n) => expr_has_yield(&n.value),
        E::BinOp(b) => expr_has_yield(&b.left) || expr_has_yield(&b.right),
        E::UnaryOp(u) => expr_has_yield(&u.operand),
        E::IfExp(i) => {
            expr_has_yield(&i.test) || expr_has_yield(&i.body) || expr_has_yield(&i.orelse)
        }
        E::Dict(d) => {
            d.keys.iter().flatten().any(expr_has_yield) || d.values.iter().any(expr_has_yield)
        }
        E::Set(s) => s.elts.iter().any(expr_has_yield),
        E::List(l) => l.elts.iter().any(expr_has_yield),
        E::Tuple(t) => t.elts.iter().any(expr_has_yield),
        E::Await(a) => expr_has_yield(&a.value),
        E::Compare(c) => expr_has_yield(&c.left) || c.comparators.iter().any(expr_has_yield),
        E::Call(c) => {
            expr_has_yield(&c.func)
                || c.args.iter().any(expr_has_yield)
                || c.keywords.iter().any(|k| expr_has_yield(&k.value))
        }
        E::Attribute(a) => expr_has_yield(&a.value),
        E::Subscript(s) => expr_has_yield(&s.value) || expr_has_yield(&s.slice),
        E::Starred(s) => expr_has_yield(&s.value),
        _ => false,
    }
}

fn body_has_yield(body: &[S]) -> bool {
    for s in body {
        let hit = match s {
            S::FunctionDef(_) | S::AsyncFunctionDef(_) | S::ClassDef(_) => false,
            S::Expr(e) => expr_has_yield(&e.value),
            S::Assign(a) => expr_has_yield(&a.value),
            S::AnnAssign(a) => a.value.as_deref().is_some_and(expr_has_yield),
            S::AugAssign(a) => expr_has_yield(&a.value),
            S::Return(r) => r.value.as_deref().is_some_and(expr_has_yield),
            S::If(i) => {
                expr_has_yield(&i.test) || body_has_yield(&i.body) || body_has_yield(&i.orelse)
            }
            S::For(f) => body_has_yield(&f.body) || body_has_yield(&f.orelse),
            S::AsyncFor(f) => body_has_yield(&f.body) || body_has_yield(&f.orelse),
            S::While(w) => body_has_yield(&w.body) || body_has_yield(&w.orelse),
            S::With(w) => body_has_yield(&w.body),
            S::AsyncWith(w) => body_has_yield(&w.body),
            S::Try(t) => {
                body_has_yield(&t.body)
                    || body_has_yield(&t.orelse)
                    || body_has_yield(&t.finalbody)
                    || t.handlers
                        .iter()
                        .any(|ast::ExceptHandler::ExceptHandler(h)| body_has_yield(&h.body))
            }
            S::TryStar(t) => {
                body_has_yield(&t.body)
                    || body_has_yield(&t.orelse)
                    || body_has_yield(&t.finalbody)
                    || t.handlers
                        .iter()
                        .any(|ast::ExceptHandler::ExceptHandler(h)| body_has_yield(&h.body))
            }
            S::Match(m) => m.cases.iter().any(|c| body_has_yield(&c.body)),
            _ => false,
        };
        if hit {
            return true;
        }
    }
    false
}

struct FnEmitter<'a, 'b> {
    input_vars: BTreeSet<String>,
    reply_vars: BTreeSet<String>,
    ctx: &'b mut TranspileCtx<'a>,
    self_mode: SelfMode,
    imports: BTreeMap<String, String>,
    locals: BTreeSet<String>,
    globals_decl: BTreeSet<String>,
    nonlocals_decl: BTreeSet<String>,
    outer_captures: BTreeSet<String>,
    nested_defs: BTreeMap<String, NestedDefInfo>,
    is_top_init: bool,
    class_bindings: BTreeSet<String>,
    trace_lines: bool,
    skip_module_config: bool,
    gen_mode: GenMode,
    try_depth: usize,
    try_depth_since_loop: usize,
    loop_stack: Vec<LoopFrame>,
    temp_seq: usize,
    current_exc_var: Option<String>,
}

impl<'a, 'b> FnEmitter<'a, 'b> {
    fn new(ctx: &'b mut TranspileCtx<'a>, self_mode: SelfMode) -> Self {
        let imports = ctx.imports.clone();
        Self {
            input_vars: Default::default(),
            reply_vars: Default::default(),
            ctx,
            self_mode,
            imports,
            locals: BTreeSet::new(),
            globals_decl: BTreeSet::new(),
            nonlocals_decl: BTreeSet::new(),
            outer_captures: BTreeSet::new(),
            nested_defs: BTreeMap::new(),
            is_top_init: false,
            class_bindings: BTreeSet::new(),
            trace_lines: false,
            skip_module_config: false,
            gen_mode: GenMode::None,
            try_depth: 0,
            try_depth_since_loop: 0,
            loop_stack: Vec::new(),
            temp_seq: 0,
            current_exc_var: None,
        }
    }

    fn fresh(&mut self, prefix: &str) -> String {
        self.temp_seq += 1;
        format!("__{prefix}_{}", self.temp_seq)
    }

    fn is_local_var(&self, name: &str) -> bool {
        !self.globals_decl.contains(name)
            && (self.locals.contains(name) || self.outer_captures.contains(name))
    }

    fn is_self_ident(&self, name: &str) -> bool {
        match &self.self_mode {
            SelfMode::Module => name == "self",
            SelfMode::Instance { self_param, .. } => name == self_param,
            _ => false,
        }
    }

    fn emit_return_ctrl(&self, val_expr: &str) -> String {
        let ret = match self.gen_mode {
            GenMode::None => val_expr.to_owned(),
            GenMode::List => "Val::List(__yielded)".to_owned(),
            GenMode::ContextManager => {
                "Val::obj(\"ContextManager\", vec![(\"value\", __yielded.into_iter().next().unwrap_or(Val::None))])".to_owned()
            }
        };
        if self.try_depth > 0 {
            format!("return Ok(Ctrl::Return({ret}));\n")
        } else {
            format!("return Ok({ret});\n")
        }
    }

    fn emit_break_ctrl(&self, node: &impl Ranged) -> Result<String, String> {
        if self.loop_stack.is_empty() {
            return Err(at(self.ctx.src, node, "`break` вне цикла"));
        }
        if self.try_depth_since_loop > 0 {
            Ok("return Ok(Ctrl::Break);\n".into())
        } else if let Some(flag) = self.loop_stack.last().and_then(|f| f.break_flag.as_ref()) {
            Ok(format!("{flag} = true; break;\n"))
        } else {
            Ok("break;\n".into())
        }
    }

    fn emit_continue_ctrl(&self, node: &impl Ranged) -> Result<String, String> {
        if self.loop_stack.is_empty() {
            return Err(at(self.ctx.src, node, "`continue` вне цикла"));
        }
        if self.try_depth_since_loop > 0 {
            Ok("return Ok(Ctrl::Continue);\n".into())
        } else {
            Ok("continue;\n".into())
        }
    }
}

fn emit_init_globals(
    ctx: &mut TranspileCtx<'_>,
    top_assigns: &[&S],
    helper_classes: &[HelperClassInfo<'_>],
) -> Result<String, String> {
    let mut body = String::new();
    // Initialize helper class objects & enum members into globals first.
    for hc in helper_classes {
        let cls_global = format!("__clsattr_{}", hc.name);
        body.push_str(&format!(
            "    rt.set_global({:?}, Val::Str({:?}.to_owned()));\n",
            hc.name,
            format!("__cls:{}", hc.name)
        ));
        body.push_str(&format!(
            "    {{\n        let mut __cls_obj = Val::obj({:?}, vec![]);\n",
            format!("__clsattr:{}", hc.name)
        ));
        if hc.is_enum {
            body.push_str("        let mut __enum_members: Vec<Val> = Vec::new();\n");
            body.push_str("        let mut __auto_idx: i64 = 0;\n");
        }
        let mut em = FnEmitter::new(ctx, SelfMode::None);
        em.is_top_init = true;
        for (attr_name, expr) in &hc.class_attrs {
            let expr = if hc.is_dataclass
                && let Some(field) = dataclass_field(expr, &em.imports)
            {
                let Some(value) = field
                    .keywords
                    .iter()
                    .find(|k| k.arg.as_deref() == Some("default"))
                else {
                    continue;
                };
                &value.value
            } else {
                *expr
            };
            let val_code = if hc.is_enum && is_enum_auto_call(expr, &em.imports) {
                "{ __auto_idx += 1; Val::Int(__auto_idx) }".to_owned()
            } else {
                em.emit_expr(expr, 0)?
            };
            if hc.is_enum {
                let mut fields = format!(
                    "vec![(\"name\", Val::Str({attr_name:?}.to_owned())), (\"value\", __ev)"
                );
                if hc.is_val_enum {
                    fields.push_str(", (\"__val_enum__\", Val::Bool(true))");
                }
                fields.push(']');
                body.push_str(&format!(
                    "        {{\n            let __ev = {val_code};\n            let __member = Val::obj({:?}, {fields});\n            __cls_obj.set_attr({attr_name:?}, __member.clone());\n            __enum_members.push(__member);\n        }}\n",
                    hc.name
                ));
            } else {
                body.push_str(&format!(
                    "        {{\n            let __av = {val_code};\n            __cls_obj.set_attr({attr_name:?}, __av);\n        }}\n"
                ));
            }
        }
        if hc.is_enum {
            body.push_str(
                "        __cls_obj.set_attr(\"__members__\", Val::List(__enum_members));\n",
            );
        }
        body.push_str(&format!(
            "        rt.set_global({cls_global:?}, __cls_obj);\n    }}\n"
        ));
    }

    // Emit top-level assignments & statements.
    let mut em = FnEmitter::new(ctx, SelfMode::None);
    em.is_top_init = true;
    // Mark all top_globals as globals_decl so top-level assigns write to rt.set_global!
    em.globals_decl = em.ctx.top_globals.clone();
    for stmt in top_assigns {
        body.push_str(&em.emit_stmt(stmt, 0)?);
    }

    Ok(format!(
        "fn init_globals(rt: &mut Rt) -> PyRes<()> {{\n{body}    Ok(())\n}}\n"
    ))
}

fn dataclass_field<'a>(
    expr: &'a E,
    imports: &BTreeMap<String, String>,
) -> Option<&'a ast::ExprCall> {
    let E::Call(call) = expr else { return None };
    (resolve_canonical_path(&call.func, imports).as_deref() == Some("dataclasses.field"))
        .then_some(call)
}

fn is_enum_auto_call(e: &E, imports: &BTreeMap<String, String>) -> bool {
    let E::Call(c) = e else { return false };
    let path = resolve_canonical_path(&c.func, imports)
        .or_else(|| dotted_chain(&c.func).map(|p| p.join(".")))
        .unwrap_or_default();
    path == "auto" || path == "enum.auto"
}

fn emit_helper_class(
    ctx: &mut TranspileCtx<'_>,
    hc: &HelperClassInfo<'_>,
) -> Result<String, String> {
    let mut out = String::new();
    let cls = &hc.name;

    // Emit instance methods
    for m in &hc.methods {
        let fn_name = rust_ident(&format!("pyc_{cls}_"), &m.name);
        let self_param = m
            .fn_ref
            .args()
            .posonlyargs
            .first()
            .or_else(|| m.fn_ref.args().args.first())
            .map(|a| a.def.arg.as_str().to_owned())
            .unwrap_or_else(|| "self".to_owned());
        out.push_str(&emit_function(
            ctx,
            &fn_name,
            &m.fn_ref,
            SelfMode::Instance {
                class_name: cls.clone(),
                self_param,
            },
            None,
        )?);
    }

    // Emit @property getters
    for p in &hc.properties {
        let fn_name = rust_ident(&format!("pyc_{cls}_"), &p.name);
        let self_param = p
            .fn_ref
            .args()
            .posonlyargs
            .first()
            .or_else(|| p.fn_ref.args().args.first())
            .map(|a| a.def.arg.as_str().to_owned())
            .unwrap_or_else(|| "self".to_owned());
        out.push_str(&emit_function(
            ctx,
            &fn_name,
            &p.fn_ref,
            SelfMode::Instance {
                class_name: cls.clone(),
                self_param,
            },
            None,
        )?);
    }

    // Emit @staticmethod
    for sm in &hc.static_methods {
        let fn_name = rust_ident(&format!("pycs_{cls}_"), &sm.name);
        out.push_str(&emit_function(
            ctx,
            &fn_name,
            &sm.fn_ref,
            SelfMode::None,
            None,
        )?);
    }

    // Emit @classmethod
    for cm in &hc.class_methods {
        let fn_name = rust_ident(&format!("pycm_{cls}_"), &cm.name);
        let cls_param = cm
            .fn_ref
            .args()
            .posonlyargs
            .first()
            .or_else(|| cm.fn_ref.args().args.first())
            .map(|a| a.def.arg.as_str().to_owned())
            .unwrap_or_else(|| "cls".to_owned());
        out.push_str(&emit_function(
            ctx,
            &fn_name,
            &cm.fn_ref,
            SelfMode::ClassMethod { cls_param },
            None,
        )?);
    }

    // Emit constructor: pynew_<Class>
    let ctor_name = rust_ident("pynew_", cls);
    if hc.is_enum {
        let cls_global = format!("__clsattr_{cls}");
        out.push_str(&format!(
            "fn {ctor_name}(rt: &mut Rt, pos: Vec<Val>, kw: Vec<(String, Val)>) -> PyRes<Val> {{\n\
             \x20   let __target = pos.into_iter().next().ok_or_else(|| PyErr::new(\"TypeError\", \"{cls}() missing value\"))?;\n\
             \x20   let __cls = rt.get_global({cls_global:?});\n\
             \x20   if let Ok(Val::List(__members)) = __cls.get_attr(\"__members__\") {{\n\
             \x20       for __m in __members {{\n\
             \x20           if let Ok(__mv) = __m.get_attr(\"value\") {{\n\
             \x20               if __mv.py_eq(&__target) || __m.py_eq(&__target) {{\n\
             \x20                   return Ok(__m);\n\
             \x20               }}\n\
             \x20           }}\n\
             \x20       }}\n\
             \x20   }}\n\
             \x20   Err(PyErr::new(\"ValueError\", format!(\"{{}} is not a valid {cls}\", __target.to_str())))\n\
             }}\n"
        ));
    } else {
        // Find __init__ in MRO
        let init_owner = ctx.mro(cls).into_iter().find(|c_name| {
            ctx.helper_classes_meta
                .get(c_name)
                .is_some_and(|m| m.methods.contains("__init__"))
        });
        let mut ctor_body = format!("    let mut __inst = Val::obj({cls:?}, vec![]);\n");
        if let Some(owner) = init_owner {
            let init_fn = rust_ident(&format!("pyc_{owner}_"), "__init__");
            ctor_body.push_str(&format!("    {init_fn}(rt, &mut __inst, pos, kw)?;\n"));
        } else if hc.is_dataclass && !hc.dataclass_fields.is_empty() {
            ctor_body.push_str("    let mut __pos_iter = pos.into_iter();\n");
            ctor_body.push_str("    let mut __kw_vec = kw;\n");
            let mut em = FnEmitter::new(ctx, SelfMode::None);
            for field in &hc.dataclass_fields {
                let fname = &field.name;
                let default_rs = if let Some(def) = field.default {
                    if let Some(call) = dataclass_field(def, &em.imports) {
                        if let Some(factory) = call
                            .keywords
                            .iter()
                            .find(|k| k.arg.as_deref() == Some("default_factory"))
                        {
                            let value = em.emit_expr(&factory.value, 0)?;
                            format!(
                                "{{ let factory = {value}; __py_call_val(rt,factory,vec![],vec![])? }}"
                            )
                        } else if let Some(value) = call
                            .keywords
                            .iter()
                            .find(|k| k.arg.as_deref() == Some("default"))
                        {
                            em.emit_expr(&value.value, 0)?
                        } else {
                            format!(
                                "Err(PyErr::new(\"TypeError\", {:?}))?",
                                format!("missing required field: {fname}")
                            )
                        }
                    } else {
                        em.emit_expr(def, 0)?
                    }
                } else {
                    "Val::None".to_owned()
                };
                ctor_body.push_str(&format!(
                    "    {{\n\
                     \x20       let __fv = if let Some(__v) = __pos_iter.next() {{\n\
                     \x20           __v\n\
                     \x20       }} else if let Some(__i) = __kw_vec.iter().position(|(k, _)| k == {fname:?}) {{\n\
                     \x20           __kw_vec.remove(__i).1\n\
                     \x20       }} else {{\n\
                     \x20           {default_rs}\n\
                     \x20       }};\n\
                     \x20       __inst.set_attr({fname:?}, __fv);\n\
                     \x20   }}\n"
                ));
            }
        }
        ctor_body.push_str("    Ok(__inst)\n");
        out.push_str(&format!(
            "fn {ctor_name}(rt: &mut Rt, pos: Vec<Val>, kw: Vec<(String, Val)>) -> PyRes<Val> {{\n{ctor_body}}}\n"
        ));
    }

    Ok(out)
}

fn event_decorator<'a>(d: &'a E, imports: &BTreeMap<String, String>) -> Option<(&'a E, bool)> {
    let E::Call(c) = d else { return None };
    let register = resolve_canonical_path(&c.func, imports)
        .is_some_and(|name| tl_api::path(&name) == Some("events.register"));
    if !register && !matches!(&*c.func,E::Attribute(a) if a.attr.as_str()=="on") {
        return None;
    }
    Some((
        c.args.first().or_else(|| {
            c.keywords
                .iter()
                .find(|k| k.arg.as_deref() == Some("event"))
                .map(|k| &k.value)
        })?,
        register,
    ))
}

fn emit_py_main(
    ctx: &mut TranspileCtx<'_>,
    info: &ModuleClassInfo<'_>,
    uses_inline: bool,
) -> Result<String, String> {
    let mut body = String::new();
    body.push_str("    init_globals(rt)?;\n");

    // Populate rt.strings and rt.strings_ru (Vec<(String, String)> in sdk/py_rt.rs!)
    for (k, v) in &info.strings_static {
        body.push_str(&format!(
            "    rt.strings.push(({k:?}.to_owned(), {v:?}.to_owned()));\n"
        ));
    }
    for (k, v) in &info.strings_ru_static {
        body.push_str(&format!(
            "    rt.strings_ru.push(({k:?}.to_owned(), {v:?}.to_owned()));\n"
        ));
    }

    // A class expression may refer to an earlier class attribute, including
    // string templates assembled from class-local dictionaries.
    {
        let mut em = FnEmitter::new(ctx, SelfMode::Module);
        em.is_top_init = true;
        let mut bindings = Vec::new();
        for (target, fields) in [
            ("", &info.class_attrs),
            ("strings", &info.strings_dynamic),
            ("strings_ru", &info.strings_ru_dynamic),
        ] {
            bindings.extend(fields.iter().map(|(k, e)| (target, k, *e)));
        }
        bindings.sort_by_key(|(_, _, e)| e.start());
        for (target, k, expr) in bindings {
            let code = em.emit_expr(expr, 0)?;
            if target.is_empty() {
                body.push_str(&format!(
                    "    {{ let __v = {code}; rt.set_self({k:?}, __v); }}\n"
                ));
                em.class_bindings.insert(k.clone());
            } else {
                body.push_str(&format!("    {{ let __v = {code}; rt.{target}.push(({k:?}.to_owned(), __v.to_str())); }}\n"));
            }
        }
    }

    // Populate rt.config_defaults (Vec<(String, Val)>)
    if !info.config_values.is_empty() {
        let mut em = FnEmitter::new(ctx, SelfMode::Module);
        for cfg in &info.config_values {
            if uses_self_default(cfg.default_expr) {
                continue;
            }
            let val_rs = em.emit_expr(cfg.default_expr, 0)?;
            body.push_str(&format!(
                "    {{ let __cv = {val_rs}; rt.config_defaults.push(({:?}.to_owned(), __cv)); }}\n",
                cfg.key
            ));
        }
    }

    // Pre-populate standard self attributes
    if ctx.src.contains("commands")
        || ctx.src.contains("allmodules")
        || ctx.src.contains("import_lib")
    {
        let entries = info
            .commands
            .iter()
            .map(|cmd| {
                format!(
                    "({:?}.to_owned(),Val::Str({:?}.into()))",
                    cmd.name,
                    format!("__pym:{}", cmd.method)
                )
            })
            .collect::<Vec<_>>()
            .join(",");
        body.push_str(&format!(
            "    rt.set_self(\"commands\", Val::Dict(vec![{entries}]));\n"
        ));
    }
    body.push_str(&format!(
        "    rt.set_self(\"name\", Val::Str({:?}.to_owned()));\n",
        ctx.module_name
    ));

    // Register @loader.loop handles on self so self.<loop>.start()/stop()/status work
    for lp in &info.loops {
        body.push_str(&format!(
            "    rt.set_self({:?}, Val::obj(\"LoopHandle\", vec![(\"name\", Val::Str({:?}.to_owned())), (\"status\", Val::Bool({}))]));\n",
            lp.name, lp.name, lp.autostart
        ));
    }

    // A callback resumes a snapshot taken after module initialization.
    if uses_inline {
        body.push_str(
            "    if rt.cmd == \"__callback\" {\n\
             \x20       let (callback, pos, kw) = rt.inline_callback()?;\n\
             \x20       __py_call_val(rt, callback, pos, kw)?;\n\
             \x20       return Ok(());\n\
             \x20   }\n",
        );
    }

    let mut decorators = String::new();
    for m in &info.methods {
        for d in m.fn_ref.decorators() {
            if let Some((event, register)) = event_decorator(d, &ctx.imports) {
                let expr = FnEmitter::new(ctx, SelfMode::Module).emit_expr(event, 0)?;
                let cb = format!("__pym:{}", m.fn_ref.name());
                if register {
                    decorators.push_str(&format!(
                        "    {{let event={expr};rt.set_self(\"__event_deco:{cb}\",event);}}\n"
                    ));
                } else {
                    decorators.push_str(&format!("    {{let event={expr};rt.register_event(Val::Str({cb:?}.into()),event,false)?;}}\n"));
                }
            }
        }
    }
    let events = !ctx.event_kinds.is_empty();
    if events {
        body.push_str("    if !rt.restore_events(){\n");
        body.push_str(&decorators);
    }
    // Call __init__ if present
    if info.has_init {
        let init_fn = rust_ident("pym_", "__init__");
        body.push_str(&format!("    {init_fn}(rt, vec![], vec![])?;\n"));
    }

    // Call client_ready if present
    if let Some(n_params) = info.client_ready_params {
        let cr_fn = rust_ident("pym_", "client_ready");
        let args_rs = match n_params {
            0 => "vec![]",
            1 => "vec![Val::obj(\"Client\", vec![])]",
            _ => "vec![Val::obj(\"Client\", vec![]), Val::obj(\"DB\", vec![])]",
        };
        body.push_str(&format!("    {cr_fn}(rt, {args_rs}, vec![])?;\n"));
    }

    if events {
        body.push_str("    }\n");
    }
    body.push_str("    let __msg = rt.make_message();\n");
    body.push_str("    let __cmd = rt.cmd.clone();\n");
    body.push_str("    match __cmd.as_str() {\n");
    if events {
        body.push_str(r#"        "__event_new"|"__event_edit"|"__event_delete"|"__event_read"|"__event_user"|"__event_action"|"__event_raw"=>{
            for (cb,event,filter) in rt.event_calls(&__msg)?{
                let event=py_tl_object(event);
                if !matches!(filter,Val::None) && !__py_call_val(rt,filter,vec![event.clone()],vec![])?.truthy(){continue}
                if let Err(e)=__py_call_val(rt,cb,vec![event],vec![]){
                    if e.kind.ends_with("StopPropagation"){break}
                    return Err(e);
                }
            }
        }
"#);
    }

    if !info.watchers.is_empty() {
        body.push_str("        \"__watch\" => {\n");
        for w in &info.watchers {
            let wfn = rust_ident("pym_", &w.method);
            let mut guards = Vec::<String>::new();
            if w.only_pm {
                guards.push(
                    "__msg.get_attr(\"is_private\").map(|v| v.truthy()).unwrap_or(false)".into(),
                );
            }
            if w.only_groups {
                guards.push(
                    "!__msg.get_attr(\"is_private\").map(|v| v.truthy()).unwrap_or(false)".into(),
                );
            }
            if w.only_media {
                guards
                    .push("__msg.get_attr(\"media\").map(|v| v.truthy()).unwrap_or(false)".into());
            }
            if w.no_media {
                guards
                    .push("!__msg.get_attr(\"media\").map(|v| v.truthy()).unwrap_or(false)".into());
            }
            if let Some(sw) = &w.startswith {
                guards.push(format!(
                    "__msg.get_attr(\"raw_text\").map(|v| v.to_str().starts_with({sw:?})).unwrap_or(false)"
                ));
            }
            if let Some(ct) = &w.contains {
                guards.push(format!(
                    "__msg.get_attr(\"raw_text\").map(|v| v.to_str().contains({ct:?})).unwrap_or(false)"
                ));
            }
            if guards.is_empty() {
                body.push_str(&format!(
                    "            {wfn}(rt, vec![__msg.clone()], vec![])?;\n"
                ));
            } else {
                body.push_str(&format!(
                    "            if {} {{\n                {wfn}(rt, vec![__msg.clone()], vec![])?;\n            }}\n",
                    guards.join(" && ")
                ));
            }
        }
        body.push_str("        }\n");
    }

    for lp in &info.loops {
        let lfn = rust_ident("pym_", &lp.name);
        let cmd_key = format!("__loop:{}", lp.name);
        body.push_str(&format!(
            "        {cmd_key:?} => {{\n            {lfn}(rt, vec![], vec![])?;\n        }}\n",
        ));
    }

    for cmd in &info.commands {
        let mfn = rust_ident("pym_", &cmd.method);
        body.push_str(&format!(
            "        {:?} => {{\n            if let Err(e)={mfn}(rt, vec![__msg], vec![]) {{ if let Some(hint)=e.input_hint {{ rt.final_output=hint.into(); }} else {{return Err(e);}} }}\n        }}\n",
            cmd.name
        ));
    }

    body.push_str("        _ => {}\n");
    body.push_str("    }\n");
    if events {
        body.push_str("    rt.save_events()?;\n");
    }
    body.push_str("    Ok(())\n");

    Ok(format!(
        "pub fn py_main(rt: &mut Rt) -> PyRes<()> {{\n{body}}}\n"
    ))
}

fn emit_dispatchers(ctx: &TranspileCtx<'_>, helper_classes: &[HelperClassInfo<'_>]) -> String {
    let mut out = String::new();

    // 1. __py_call_val
    out.push_str(
        "fn __py_call_val(rt: &mut Rt, mut f: Val, pos: Vec<Val>, kw: Vec<(String, Val)>) -> PyRes<Val> {\n",
    );
    out.push_str("    if matches!(&f,Val::Obj(k,_) if k==\"ConfigCommand\") { rt.rpc(Val::Dict(vec![(\"op\".into(),Val::Str(\"open_config\".into()))]))?; return Ok(Val::None); }\n");
    out.push_str("    if matches!(&f,Val::Obj(k,_) if k==\"ModuleBinding\") { let key=pos.first().ok_or_else(||PyErr::new(\"TypeError\",\"missing key\"))?.to_str(); let ns=rt.get_self(\"name\").to_str(); let val=pos.get(1).cloned().unwrap_or(Val::None); if f.get_attr(\"name\")?.to_str()==\"get\" {return rt.db_get(&ns,&key,val)} rt.db_set(&ns,&key,val)?; return Ok(Val::None); }\n");
    out.push_str(
        "    if let Val::Obj(ref k, _) = f {\n\
         \x20       if k == \"Partial\" {\n\
         \x20           let func = f.get_attr(\"func\")?;\n\
         \x20           let mut all_pos = match f.dict_get(\"args\") { Some(Val::List(v)) => v.clone(), _ => Vec::new() };\n\
         \x20           all_pos.extend(pos);\n\
         \x20           let mut all_kw = match f.dict_get(\"kw\") { Some(Val::Dict(v)) => v.clone(), _ => Vec::new() };\n\
         \x20           all_kw.extend(kw);\n\
         \x20           return __py_call_val(rt, func, all_pos, all_kw);\n\
         \x20       }\n\
         \x20       if k == \"IdentityDecorator\" {\n\
         \x20           return Ok(pos.into_iter().next().unwrap_or(Val::None));\n\
         \x20       }\n\
         \x20   }\n",
    );
    out.push_str("    #[cfg(not(rt_no_tl))]\n    if matches!(&f, Val::Obj(k, _) if k == \"Client\") { return py_tl_invoke(rt, pos, kw); }\n");
    // Support helper class __call__
    let callable_classes: Vec<(String, String)> = helper_classes
        .iter()
        .filter_map(|hc| {
            ctx.mro(&hc.name)
                .into_iter()
                .find(|owner| {
                    ctx.helper_classes_meta
                        .get(owner)
                        .is_some_and(|m| m.methods.contains("__call__"))
                })
                .map(|owner| {
                    (
                        hc.name.clone(),
                        rust_ident(&format!("pyc_{owner}_"), "__call__"),
                    )
                })
        })
        .collect();
    if !callable_classes.is_empty() {
        out.push_str("    if let Val::Obj(ref kind, _) = f {\n        match kind.as_str() {\n");
        for (cls, call_fn) in &callable_classes {
            out.push_str(&format!(
                "            {cls:?} => return {call_fn}(rt, &mut f, pos, kw),\n"
            ));
        }
        out.push_str("            _ => {}\n        }\n    }\n");
    }
    out.push_str("    if let Val::Str(ref s) = f {\n");
    out.push_str("        #[cfg(not(rt_no_inline))]\n        if s==\"__ratko_gallery\" {return py_gallery(rt,pos.first().cloned(),pos.get(1).map(Val::to_int).transpose()?.unwrap_or(1));}\n");
    if !ctx.nested_fns.is_empty() {
        out.push_str("        if let Some(rest) = s.strip_prefix(\"__fn:\") {\n            return match rest {\n");
        for nf in &ctx.nested_fns {
            out.push_str(&format!(
                "                {:?} => __nested_{}(rt, pos, kw),\n",
                nf.id.to_string(),
                nf.id
            ));
        }
        out.push_str(
            "                _ => Err(PyErr::new(\"TypeError\", format!(\"unknown function: {s}\"))),\n            };\n        }\n",
        );
    }
    if !ctx.top_fns.is_empty() {
        out.push_str("        if let Some(rest) = s.strip_prefix(\"__pyfn:\") {\n            return match rest {\n");
        for name in &ctx.top_fns {
            let rfn = rust_ident("pyfn_", name);
            out.push_str(&format!(
                "                {name:?} => {rfn}(rt, pos, kw),\n"
            ));
        }
        out.push_str(
            "                _ => Err(PyErr::new(\"TypeError\", format!(\"unknown function: {s}\"))),\n            };\n        }\n",
        );
    }
    if !ctx.class_methods.is_empty() {
        out.push_str("        if let Some(rest) = s.strip_prefix(\"__pym:\") {\n            return match rest {\n");
        for name in &ctx.class_methods {
            let rfn = rust_ident("pym_", name);
            out.push_str(&format!(
                "                {name:?} => {rfn}(rt, pos, kw),\n"
            ));
        }
        out.push_str(
            "                _ => Err(PyErr::new(\"TypeError\", format!(\"unknown method: {s}\"))),\n            };\n        }\n",
        );
    }
    if !helper_classes.is_empty() {
        out.push_str("        if let Some(rest) = s.strip_prefix(\"__cls:\") {\n            return match rest {\n");
        for hc in helper_classes {
            let ctor = rust_ident("pynew_", &hc.name);
            out.push_str(&format!(
                "                {:?} => {ctor}(rt, pos, kw),\n",
                hc.name
            ));
        }
        out.push_str(
            "                _ => Err(PyErr::new(\"TypeError\", format!(\"unknown class: {s}\"))),\n            };\n        }\n",
        );
        out.push_str("        if let Some(rest) = s.strip_prefix(\"__pycs:\") {\n            return match rest {\n");
        for hc in helper_classes {
            for sm in &hc.static_methods {
                let key = format!("{}.{}", hc.name, sm.name);
                let rfn = rust_ident(&format!("pycs_{}_", hc.name), &sm.name);
                out.push_str(&format!("                {key:?} => {rfn}(rt, pos, kw),\n"));
            }
            for cm in &hc.class_methods {
                let key = format!("{}.{}", hc.name, cm.name);
                let rfn = rust_ident(&format!("pycm_{}_", hc.name), &cm.name);
                out.push_str(&format!(
                    "                {key:?} => {rfn}(rt, Val::Str({:?}.to_owned()), pos, kw),\n",
                    format!("__cls:{}", hc.name)
                ));
            }
        }
        out.push_str(
            "                _ => Err(PyErr::new(\"TypeError\", format!(\"unknown class method: {s}\"))),\n            };\n        }\n",
        );
    }
    if !ctx.ref_builtins.is_empty() {
        out.push_str("        let __bname = s.strip_prefix(\"__builtin:\").unwrap_or(s);\n        match __bname {\n");
        for bname in &ctx.ref_builtins {
            out.push_str(&format!(
                "            {bname:?} => return py_call_builtin_ext(rt, {bname:?}, pos, kw),\n"
            ));
        }
        out.push_str("            _ => {}\n        }\n");
    }
    out.push_str(
        "    }\n\
         \x20   Err(PyErr::new(\"TypeError\", format!(\"object is not callable: {}\", f.to_str())))\n\
         }\n\n",
    );

    // 2. __py_call_method
    out.push_str(
        "fn __py_call_method(rt: &mut Rt, recv: &mut Val, name: &str, pos: Vec<Val>, kw: Vec<(String, Val)>) -> PyRes<Val> {\n",
    );
    out.push_str(r#"
    #[cfg(not(rt_no_inline))]
    if name=="gallery" && matches!(recv, Val::Obj(k,_) if k=="Inline") {
        let source=kw.iter().find(|(k,_)|k=="next_handler").map(|(_,v)|v).or_else(||pos.get(1)).ok_or_else(||PyErr::new("TypeError","gallery requires next_handler"))?;
        let caption=kw.iter().find(|(k,_)|k=="caption").map(|(_,v)|v).or_else(||pos.get(2));
        rt.set_self("__gallery_source",source.clone());
        rt.set_self("__gallery_caption",caption.cloned().unwrap_or(Val::None));
        rt.set_self("__gallery_history",Val::List(vec![]));
        return py_gallery(rt,None,0);
    }
"#);
    out.push_str("    if name == \"run_in_executor\" && matches!(recv, Val::Obj(k, _) if k == \"EventLoop\") { if pos.len() < 2 { return Err(PyErr::new(\"TypeError\", \"run_in_executor expects (executor, func, *args)\")); } let func = pos[1].clone(); return __py_call_val(rt, func, pos[2..].to_vec(), kw); }\n");
    out.push_str("    if matches!(recv, Val::Obj(k, _) if k == \"Self\") {\n        match name {\n        \"strings\" => return Ok(rt.get_string(&pos.first().map(Val::to_str).unwrap_or_default())),\n");
    for method in &ctx.class_methods {
        let func = rust_ident("pym_", method);
        out.push_str(&format!(
            "        {method:?} => return {func}(rt,pos,kw),\n"
        ));
    }
    out.push_str("        _ => {}\n        }\n    }\n");
    out.push_str("    #[cfg(not(rt_no_tl))]\n    if name == \"client\" && matches!(recv, Val::Obj(k, _) if k == \"Message\") { return py_tl_invoke(rt, pos, kw); }\n");
    if !helper_classes.is_empty() {
        out.push_str("    if let Val::Obj(ref kind, _) = *recv {\n        let __kind = kind.clone();\n        match (__kind.as_str(), name) {\n");
        for hc in helper_classes {
            let mro = ctx.mro(&hc.name);
            let mut emitted = BTreeSet::new();
            for owner in &mro {
                if let Some(meta) = ctx.helper_classes_meta.get(owner) {
                    for m in &meta.methods {
                        if emitted.insert(m.clone()) {
                            let rfn = rust_ident(&format!("pyc_{owner}_"), m);
                            out.push_str(&format!(
                                "            ({:?}, {m:?}) => return {rfn}(rt, recv, pos, kw),\n",
                                hc.name
                            ));
                        }
                    }
                    for sm in &meta.static_methods {
                        if emitted.insert(sm.clone()) {
                            let rfn = rust_ident(&format!("pycs_{owner}_"), sm);
                            out.push_str(&format!(
                                "            ({:?}, {sm:?}) => return {rfn}(rt, pos, kw),\n",
                                hc.name
                            ));
                        }
                    }
                    for cm in &meta.class_methods {
                        if emitted.insert(cm.clone()) {
                            let rfn = rust_ident(&format!("pycm_{owner}_"), cm);
                            out.push_str(&format!(
                                "            ({:?}, {cm:?}) => return {rfn}(rt, Val::Str({:?}.to_owned()), pos, kw),\n",
                                hc.name,
                                format!("__cls:{}", hc.name)
                            ));
                        }
                    }
                }
            }
        }
        out.push_str("            _ => {}\n        }\n");
        out.push_str(
            "        if let Ok(fv) = recv.get_attr(name) {\n\
             \x20           if matches!(&fv, Val::Str(_)) {\n\
             \x20               return __py_call_val(rt, fv, pos, kw);\n\
             \x20           }\n\
             \x20       }\n\
             \x20   }\n",
        );
        out.push_str("    if let Val::Str(ref s) = *recv {\n        if let Some(cls) = s.strip_prefix(\"__cls:\") {\n            match (cls, name) {\n");
        for hc in helper_classes {
            let mro = ctx.mro(&hc.name);
            let mut emitted = BTreeSet::new();
            for owner in &mro {
                if let Some(meta) = ctx.helper_classes_meta.get(owner) {
                    for sm in &meta.static_methods {
                        if emitted.insert(sm.clone()) {
                            let rfn = rust_ident(&format!("pycs_{owner}_"), sm);
                            out.push_str(&format!(
                                "                ({:?}, {sm:?}) => return {rfn}(rt, pos, kw),\n",
                                hc.name
                            ));
                        }
                    }
                    for cm in &meta.class_methods {
                        if emitted.insert(cm.clone()) {
                            let rfn = rust_ident(&format!("pycm_{owner}_"), cm);
                            out.push_str(&format!(
                                "                ({:?}, {cm:?}) => return {rfn}(rt, Val::Str({:?}.to_owned()), pos, kw),\n",
                                hc.name,
                                format!("__cls:{}", hc.name)
                            ));
                        }
                    }
                }
            }
        }
        out.push_str("                _ => {}\n            }\n        }\n    }\n");
    }
    out.push_str("    if let Val::Obj(_,_) = recv && let Some(f) = recv.dict_get(name).cloned() && (matches!(&f,Val::Obj(k,_) if k==\"ModuleBinding\" || k==\"Partial\") || matches!(&f,Val::Str(s) if s.starts_with(\"__pym:\") || s.starts_with(\"__pyfn:\") || s.starts_with(\"__fn:\"))) {return __py_call_val(rt,f,pos,kw);}\n");
    out.push_str("    if name==\"lookup\" && matches!(recv,Val::Obj(_, _)) {return rt.lookup_module(pos.first().map(Val::to_str).unwrap_or_default());}\n");
    out.push_str("    call_stdlib_or_method(rt, recv, name, pos, kw)\n}\n\n");

    // 3. __py_getattr
    out.push_str("fn __py_getattr(rt: &mut Rt, v: &Val, name: &str) -> PyRes<Val> {\n");
    out.push_str("    if matches!(v,Val::Obj(k,_) if (k==\"Inline\" && name==\"bot_username\") || (k==\"InlineBot\" && name==\"username\")) {return rt.rpc(Val::Dict(vec![(\"op\".into(),Val::Str(\"bot_username\".into()))]));}\n");
    out.push_str("    if let Val::Obj(kind,_) = v { if name==\"__class__\" {return Ok(Val::obj(\"type\",vec![(\"__name__\",Val::Str(kind.clone()))]));} if kind==\"Client\" && matches!(name,\"tg_id\"|\"_tg_id\") {return Ok(rt.get_self(\"_tg_id\"));} }\n");
    out.push_str("    if name == \"hikka_me\" && matches!(v,Val::Obj(k,_) if k==\"Client\") {return Ok(rt.get_self(\"_me\"));}\n");
    out.push_str(
        "    if matches!(v, Val::Obj(k, _) if k == \"Self\") { return Ok(rt.get_self(name)); }\n",
    );
    if !helper_classes.is_empty() {
        out.push_str("    if let Val::Str(ref s) = *v {\n        if let Some(cls) = s.strip_prefix(\"__cls:\") {\n            let __attr_key = format!(\"__clsattr_{cls}\");\n            let __cls_obj = rt.get_global(&__attr_key);\n            if let Ok(val) = __cls_obj.get_attr(name) {\n                return Ok(val);\n            }\n            match (cls, name) {\n");
        for hc in helper_classes {
            for sm in &hc.static_methods {
                out.push_str(&format!(
                    "                ({:?}, {:?}) => return Ok(Val::Str({:?}.to_owned())),\n",
                    hc.name,
                    sm.name,
                    format!("__pycs:{}.{}", hc.name, sm.name)
                ));
            }
            for cm in &hc.class_methods {
                out.push_str(&format!(
                    "                ({:?}, {:?}) => return Ok(Val::Str({:?}.to_owned())),\n",
                    hc.name,
                    cm.name,
                    format!("__pycs:{}.{}", hc.name, cm.name)
                ));
            }
        }
        out.push_str("                _ => {}\n            }\n        }\n    }\n");

        // @property dispatch & class attribute fallback on instances
        out.push_str(
            "    if let Val::Obj(ref kind, _) = *v {\n        match (kind.as_str(), name) {\n",
        );
        for hc in helper_classes {
            let mro = ctx.mro(&hc.name);
            let mut emitted = BTreeSet::new();
            for owner in &mro {
                if let Some(meta) = ctx.helper_classes_meta.get(owner) {
                    for p in &meta.properties {
                        if emitted.insert(p.clone()) {
                            let rfn = rust_ident(&format!("pyc_{owner}_"), p);
                            out.push_str(&format!(
                                "            ({:?}, {p:?}) => {{ let mut __tmp = v.clone(); return {rfn}(rt, &mut __tmp, vec![], vec![]); }}\n",
                                hc.name
                            ));
                        }
                    }
                }
            }
        }
        out.push_str("            _ => {}\n        }\n");
        out.push_str(
            "        if let Ok(val) = v.get_attr(name) {\n            return Ok(val);\n        }\n",
        );
        out.push_str("        match kind.as_str() {\n");
        for hc in helper_classes {
            let mro = ctx.mro(&hc.name);
            out.push_str(&format!("            {:?} => {{\n", hc.name));
            for owner in &mro {
                let key = format!("__clsattr_{owner}");
                out.push_str(&format!(
                    "                if let Ok(val) = rt.get_global({key:?}).get_attr(name) {{ return Ok(val); }}\n"
                ));
            }
            out.push_str("            }\n");
        }
        out.push_str("            _ => {}\n        }\n    }\n");
    }
    out.push_str("    v.get_attr(name)\n}\n\n");

    // 4. __py_isinstance (supports helper class inheritance MRO!)
    out.push_str("fn __py_isinstance(rt: &mut Rt, obj: Val, cls: Val) -> PyRes<Val> {\n");
    out.push_str("    if let Val::List(ref types) = cls {\n        for t in types {\n            if __py_isinstance(rt, obj.clone(), t.clone())?.truthy() {\n                return Ok(Val::Bool(true));\n            }\n        }\n        return Ok(Val::Bool(false));\n    }\n");
    if !helper_classes.is_empty() {
        out.push_str("    let __target = cls.to_str();\n    let __target = __target.strip_prefix(\"__cls:\").unwrap_or(&__target);\n");
        out.push_str("    if let Val::Obj(ref kind, _) = obj {\n        let __matched = match kind.as_str() {\n");
        for hc in helper_classes {
            let mro = ctx.mro(&hc.name);
            let mut pats: Vec<String> = mro.iter().map(|c| format!("{c:?}")).collect();
            if hc.is_enum {
                pats.push("\"Enum\"".into());
            }
            if hc.is_val_enum {
                pats.push("\"IntEnum\"".into());
                pats.push("\"StrEnum\"".into());
            }
            out.push_str(&format!(
                "            {:?} => matches!(__target, {}),\n",
                hc.name,
                pats.join(" | ")
            ));
        }
        out.push_str("            _ => false,\n        };\n        if __matched { return Ok(Val::Bool(true)); }\n    }\n");
    }
    out.push_str("    let __cls_clean = match cls {\n        Val::Str(s) => Val::Str(s.strip_prefix(\"__cls:\").unwrap_or(&s).to_owned()),\n        other => other,\n    };\n    rt.call_builtin(\"isinstance\", vec![obj, __cls_clean], vec![])\n}\n\n");

    // 5. __py_iter (supports iterating Enum classes & custom __iter__!)
    out.push_str("fn __py_iter(rt: &mut Rt, v: Val) -> PyRes<Vec<Val>> {\n");
    if !helper_classes.is_empty() {
        out.push_str(
            "    if let Val::Str(ref s) = v {\n\
             \x20       if let Some(cls) = s.strip_prefix(\"__cls:\") {\n\
             \x20           let __key = format!(\"__clsattr_{cls}\");\n\
             \x20           if let Ok(Val::List(members)) = rt.get_global(&__key).get_attr(\"__members__\") {\n\
             \x20               return Ok(members);\n\
             \x20           }\n\
             \x20       }\n\
             \x20   }\n",
        );
        // Custom __iter__ support
        let iter_classes: Vec<(String, String)> = helper_classes
            .iter()
            .filter_map(|hc| {
                ctx.mro(&hc.name)
                    .into_iter()
                    .find(|owner| {
                        ctx.helper_classes_meta
                            .get(owner)
                            .is_some_and(|m| m.methods.contains("__iter__"))
                    })
                    .map(|owner| {
                        (
                            hc.name.clone(),
                            rust_ident(&format!("pyc_{owner}_"), "__iter__"),
                        )
                    })
            })
            .collect();
        if !iter_classes.is_empty() {
            out.push_str("    if let Val::Obj(ref kind, _) = v {\n        let __k = kind.clone();\n        match __k.as_str() {\n");
            for (cls, ifn) in &iter_classes {
                out.push_str(&format!(
                    "            {cls:?} => {{ let mut __tmp = v; return {ifn}(rt, &mut __tmp, vec![], vec![])?.to_iter(); }}\n"
                ));
            }
            out.push_str("            _ => {}\n        }\n    }\n");
        }
    }
    out.push_str("    match v { Val::List(items) => Ok(items), other => other.to_iter() }\n}\n\n");

    // 6. __py_getitem (supports Enum["NAME"] and custom __getitem__!)
    out.push_str("fn __py_getitem(rt: &mut Rt, v: &Val, k: &Val) -> PyRes<Val> {\n");
    if !helper_classes.is_empty() {
        out.push_str(
            "    if let Val::Str(ref s) = *v {\n\
             \x20       if let Some(cls) = s.strip_prefix(\"__cls:\") {\n\
             \x20           let __key = format!(\"__clsattr_{cls}\");\n\
             \x20           if let Ok(member) = rt.get_global(&__key).get_attr(&k.to_str()) {\n\
             \x20               return Ok(member);\n\
             \x20           }\n\
             \x20           return Err(PyErr::new(\"KeyError\", k.to_str()));\n\
             \x20       }\n\
             \x20   }\n",
        );
        let getitem_classes: Vec<(String, String)> = helper_classes
            .iter()
            .filter_map(|hc| {
                ctx.mro(&hc.name)
                    .into_iter()
                    .find(|owner| {
                        ctx.helper_classes_meta
                            .get(owner)
                            .is_some_and(|m| m.methods.contains("__getitem__"))
                    })
                    .map(|owner| {
                        (
                            hc.name.clone(),
                            rust_ident(&format!("pyc_{owner}_"), "__getitem__"),
                        )
                    })
            })
            .collect();
        if !getitem_classes.is_empty() {
            out.push_str(
                "    if let Val::Obj(ref kind, _) = *v {\n        match kind.as_str() {\n",
            );
            for (cls, gfn) in &getitem_classes {
                out.push_str(&format!(
                    "            {cls:?} => {{ let mut __tmp = v.clone(); return {gfn}(rt, &mut __tmp, vec![k.clone()], vec![]); }}\n"
                ));
            }
            out.push_str("            _ => {}\n        }\n    }\n");
        }
    }
    out.push_str("    v.get_item(k)\n}\n\n");

    // 7. __py_eq (handles IntEnum/StrEnum value equality + custom __eq__)
    out.push_str("fn __py_eq(rt: &mut Rt, a: &Val, b: &Val) -> PyRes<bool> {\n");
    out.push_str("    if a.py_eq(b) { return Ok(true); }\n");
    if helper_classes.iter().any(|h| h.is_val_enum) {
        out.push_str(
            "    if a.get_attr(\"__val_enum__\").is_ok() {\n\
             \x20       if let Ok(av) = a.get_attr(\"value\") {\n\
             \x20           if av.py_eq(b) { return Ok(true); }\n\
             \x20       }\n\
             \x20   }\n\
             \x20   if b.get_attr(\"__val_enum__\").is_ok() {\n\
             \x20       if let Ok(bv) = b.get_attr(\"value\") {\n\
             \x20           if a.py_eq(&bv) { return Ok(true); }\n\
             \x20       }\n\
             \x20   }\n",
        );
    }
    let eq_classes: Vec<(String, String)> = helper_classes
        .iter()
        .filter_map(|hc| {
            ctx.mro(&hc.name)
                .into_iter()
                .find(|owner| {
                    ctx.helper_classes_meta
                        .get(owner)
                        .is_some_and(|m| m.methods.contains("__eq__"))
                })
                .map(|owner| {
                    (
                        hc.name.clone(),
                        rust_ident(&format!("pyc_{owner}_"), "__eq__"),
                    )
                })
        })
        .collect();
    if !eq_classes.is_empty() {
        out.push_str("    if let Val::Obj(ref kind, _) = *a {\n        match kind.as_str() {\n");
        for (cls, efn) in &eq_classes {
            out.push_str(&format!(
                "            {cls:?} => {{ let mut __tmp = a.clone(); return Ok({efn}(rt, &mut __tmp, vec![b.clone()], vec![])?.truthy()); }}\n"
            ));
        }
        out.push_str("            _ => {}\n        }\n    }\n");
    }
    out.push_str("    Ok(false)\n}\n\n");

    // 8. __py_str_val (calls custom __str__ if defined!)
    out.push_str("fn __py_str_val(rt: &mut Rt, v: &Val) -> PyRes<String> {\n");
    let str_classes: Vec<(String, String)> = helper_classes
        .iter()
        .filter_map(|hc| {
            ctx.mro(&hc.name)
                .into_iter()
                .find(|owner| {
                    ctx.helper_classes_meta
                        .get(owner)
                        .is_some_and(|m| m.methods.contains("__str__"))
                })
                .map(|owner| {
                    (
                        hc.name.clone(),
                        rust_ident(&format!("pyc_{owner}_"), "__str__"),
                    )
                })
        })
        .collect();
    if !str_classes.is_empty() {
        out.push_str("    if let Val::Obj(ref kind, _) = *v {\n        match kind.as_str() {\n");
        for (cls, sfn) in &str_classes {
            out.push_str(&format!(
                "            {cls:?} => {{ let mut __tmp = v.clone(); return Ok({sfn}(rt, &mut __tmp, vec![], vec![])?.to_str()); }}\n"
            ));
        }
        out.push_str("            _ => {}\n        }\n    }\n");
    }
    out.push_str("    Ok(v.to_str())\n}\n");

    out
}

// ============================================================================
// Function & Statement Emission
// ============================================================================

struct NestedCaptureSpec<'a> {
    nested_id: usize,
    captures: &'a [String],
    self_fn_name: Option<&'a str>,
}

fn emit_function(
    ctx: &mut TranspileCtx<'_>,
    rust_fn_name: &str,
    f: &FnRef<'_>,
    self_mode: SelfMode,
    capture_spec: Option<NestedCaptureSpec<'_>>,
) -> Result<String, String> {
    let mut em = FnEmitter::new(ctx, self_mode.clone());
    em.trace_lines = true;
    if matches!(self_mode, SelfMode::Module) && matches!(f.name(), "__init__" | "client_ready") {
        em.skip_module_config = true;
    }
    if body_has_yield(f.body()) {
        let is_ctx_mgr = f.decorators().iter().any(|d| {
            let target = match d {
                E::Call(c) => &*c.func,
                other => other,
            };
            let path = resolve_canonical_path(target, &em.imports)
                .or_else(|| dotted_chain(target).map(|p| p.join(".")))
                .unwrap_or_default();
            matches!(
                path.rsplit('.').next().unwrap_or(""),
                "contextmanager" | "asynccontextmanager"
            )
        });
        em.gen_mode = if is_ctx_mgr {
            GenMode::ContextManager
        } else {
            GenMode::List
        };
    }

    // Collect local vars, global decls, nonlocal decls across the entire function body.
    collect_fn_scope(
        f.body(),
        &mut em.locals,
        &mut em.globals_decl,
        &mut em.nonlocals_decl,
    );

    // Determine which parameters to bind (skip first param for top-level Module/Instance/ClassMethod, never for nested fns/lambdas!).
    let skip_first = capture_spec.is_none()
        && matches!(
            self_mode,
            SelfMode::Module | SelfMode::Instance { .. } | SelfMode::ClassMethod { .. }
        );
    let args = f.args();
    let mut pos_params: Vec<&ast::ArgWithDefault> =
        args.posonlyargs.iter().chain(&args.args).collect();
    if skip_first && !pos_params.is_empty() {
        pos_params.remove(0);
    }

    let mut bound_params = BTreeSet::<String>::new();
    for p in &pos_params {
        let pname = p.def.arg.as_str().to_owned();
        em.locals.insert(pname.clone());
        bound_params.insert(pname);
    }
    if let Some(va) = &args.vararg {
        let pname = va.arg.as_str().to_owned();
        em.locals.insert(pname.clone());
        bound_params.insert(pname);
    }
    for p in &args.kwonlyargs {
        let pname = p.def.arg.as_str().to_owned();
        em.locals.insert(pname.clone());
        bound_params.insert(pname);
    }
    if let Some(ka) = &args.kwarg {
        let pname = ka.arg.as_str().to_owned();
        em.locals.insert(pname.clone());
        bound_params.insert(pname);
    }

    // Remove globals_decl from locals
    for g in &em.globals_decl {
        em.locals.remove(g);
    }

    // Handle captured variables for nested functions / lambdas
    let mut prelude = String::new();
    if let Some(spec) = &capture_spec {
        for cap in spec.captures {
            if !bound_params.contains(cap) && !em.globals_decl.contains(cap) {
                em.outer_captures.insert(cap.clone());
                let vname = rust_ident("v_", cap);
                let gkey = format!("__cap_{}_{cap}", spec.nested_id);
                prelude.push_str(&format!(
                    "    let mut {vname}: Val = rt.get_global({gkey:?});\n"
                ));
            }
        }
        if let Some(sfn) = spec.self_fn_name
            && !bound_params.contains(sfn)
            && !em.outer_captures.contains(sfn)
        {
            em.locals.insert(sfn.to_owned());
            bound_params.insert(sfn.to_owned());
            let vname = rust_ident("v_", sfn);
            prelude.push_str(&format!(
                "    let mut {vname}: Val = Val::Str({:?}.to_owned());\n",
                format!("__fn:{}", spec.nested_id)
            ));
        }
    }

    // Bind cls param for @classmethod
    if let SelfMode::ClassMethod { cls_param, .. } = &self_mode {
        let vname = rust_ident("v_", cls_param);
        em.locals.insert(cls_param.clone());
        bound_params.insert(cls_param.clone());
        prelude.push_str(&format!("    let mut {vname}: Val = __cls_val;\n"));
    }

    // Bind positional, vararg, kwonly, kwarg parameters.
    let positional_only = args
        .posonlyargs
        .len()
        .saturating_sub(usize::from(skip_first));
    let parameters = pos_params.iter().copied().chain(args.kwonlyargs.iter());
    let names = parameters
        .clone()
        .map(|p| p.def.arg.as_str())
        .collect::<Vec<_>>();
    prelude.push_str(&format!(
        "    let mut __args = py_rt::bind_args({:?}, pos, kw, &{names:?}, {positional_only}, {}, {}, {})?;\n",
        f.name(), pos_params.len(), args.vararg.is_some(), args.kwarg.is_some()
    ));
    for (index, p) in parameters.enumerate() {
        let pname = p.def.arg.as_str();
        let vname = rust_ident("v_", pname);
        let binding = if let Some(def) = &p.default {
            let default = em.emit_expr(def, 0)?;
            format!("match __args.values[{index}].take() {{ Some(v) => v, None => {default} }}")
        } else {
            format!("__args.required({index}, {pname:?})?")
        };
        prelude.push_str(&format!("    let mut {vname}: Val = {binding};\n"));
    }
    if let Some(va) = &args.vararg {
        let vname = rust_ident("v_", va.arg.as_str());
        prelude.push_str(&format!(
            "    let mut {vname}: Val = Val::List(__args.extra);\n"
        ));
    }
    if let Some(ka) = &args.kwarg {
        let vname = rust_ident("v_", ka.arg.as_str());
        prelude.push_str(&format!(
            "    let mut {vname}: Val = Val::Dict(__args.keywords);\n"
        ));
    }

    // Pre-declare remaining function-scoped local variables.
    let locals_snapshot: Vec<String> = em.locals.iter().cloned().collect();
    for name in &locals_snapshot {
        if !bound_params.contains(name)
            && !em.outer_captures.contains(name)
            && !em.is_self_ident(name)
        {
            let vname = rust_ident("v_", name);
            prelude.push_str(&format!("    let mut {vname}: Val = Val::None;\n"));
        }
    }

    if em.gen_mode != GenMode::None {
        prelude.push_str("    let mut __yielded: Vec<Val> = Vec::new();\n");
    }

    // Emit function body statements.
    let mut body_rs = String::new();
    for (idx, stmt) in f.body().iter().enumerate() {
        if idx == 0 && doc_str(stmt).is_some() {
            continue;
        }
        body_rs.push_str(&em.emit_stmt(stmt, 0)?);
    }

    // Write back any nonlocal captured variables before implicit return (rare but clean).
    let sig = match &self_mode {
        SelfMode::Instance { .. } => format!(
            "fn {rust_fn_name}(rt: &mut Rt, __self: &mut Val, pos: Vec<Val>, kw: Vec<(String, Val)>) -> PyRes<Val>"
        ),
        SelfMode::ClassMethod { .. } => format!(
            "fn {rust_fn_name}(rt: &mut Rt, __cls_val: Val, pos: Vec<Val>, kw: Vec<(String, Val)>) -> PyRes<Val>"
        ),
        _ => format!(
            "fn {rust_fn_name}(rt: &mut Rt, pos: Vec<Val>, kw: Vec<(String, Val)>) -> PyRes<Val>"
        ),
    };
    let tail_ret = match em.gen_mode {
        GenMode::None => "Ok(Val::None)",
        GenMode::List => "Ok(Val::List(__yielded))",
        GenMode::ContextManager => {
            "Ok(Val::obj(\"ContextManager\", vec![(\"value\", __yielded.into_iter().next().unwrap_or(Val::None))]))"
        }
    };

    Ok(format!(
        "{sig} {{\n    let mut __line = 0;\n    (|| -> PyRes<Val> {{\n{prelude}{body_rs}    {tail_ret}\n    }})().map_err(|e| e.locate({:?}, __line))\n}}\n",
        f.name()
    ))
}

fn collect_fn_scope(
    body: &[S],
    locals: &mut BTreeSet<String>,
    globals_decl: &mut BTreeSet<String>,
    nonlocals_decl: &mut BTreeSet<String>,
) {
    for stmt in body {
        if is_type_checking_if(stmt) {
            continue;
        }
        match stmt {
            S::Assign(a) => {
                for t in &a.targets {
                    collect_target_names(t, locals);
                }
                collect_walrus_names(&a.value, locals);
            }
            S::AnnAssign(a) => {
                if a.value.is_some() {
                    collect_target_names(&a.target, locals);
                }
                if let Some(v) = &a.value {
                    collect_walrus_names(v, locals);
                }
            }
            S::AugAssign(a) => {
                collect_target_names(&a.target, locals);
                collect_walrus_names(&a.value, locals);
            }
            S::For(f) => {
                collect_target_names(&f.target, locals);
                collect_walrus_names(&f.iter, locals);
                collect_fn_scope(&f.body, locals, globals_decl, nonlocals_decl);
                collect_fn_scope(&f.orelse, locals, globals_decl, nonlocals_decl);
            }
            S::AsyncFor(f) => {
                collect_target_names(&f.target, locals);
                collect_walrus_names(&f.iter, locals);
                collect_fn_scope(&f.body, locals, globals_decl, nonlocals_decl);
                collect_fn_scope(&f.orelse, locals, globals_decl, nonlocals_decl);
            }
            S::While(w) => {
                collect_walrus_names(&w.test, locals);
                collect_fn_scope(&w.body, locals, globals_decl, nonlocals_decl);
                collect_fn_scope(&w.orelse, locals, globals_decl, nonlocals_decl);
            }
            S::If(i) => {
                collect_walrus_names(&i.test, locals);
                collect_fn_scope(&i.body, locals, globals_decl, nonlocals_decl);
                collect_fn_scope(&i.orelse, locals, globals_decl, nonlocals_decl);
            }
            S::With(w) => {
                for item in &w.items {
                    collect_walrus_names(&item.context_expr, locals);
                    if let Some(v) = &item.optional_vars {
                        collect_target_names(v, locals);
                    }
                }
                collect_fn_scope(&w.body, locals, globals_decl, nonlocals_decl);
            }
            S::AsyncWith(w) => {
                for item in &w.items {
                    collect_walrus_names(&item.context_expr, locals);
                    if let Some(v) = &item.optional_vars {
                        collect_target_names(v, locals);
                    }
                }
                collect_fn_scope(&w.body, locals, globals_decl, nonlocals_decl);
            }
            S::Try(t) => {
                collect_fn_scope(&t.body, locals, globals_decl, nonlocals_decl);
                for h in &t.handlers {
                    let ast::ExceptHandler::ExceptHandler(eh) = h;
                    if let Some(name) = &eh.name {
                        locals.insert(name.as_str().to_owned());
                    }
                    collect_fn_scope(&eh.body, locals, globals_decl, nonlocals_decl);
                }
                collect_fn_scope(&t.orelse, locals, globals_decl, nonlocals_decl);
                collect_fn_scope(&t.finalbody, locals, globals_decl, nonlocals_decl);
            }
            S::TryStar(t) => {
                collect_fn_scope(&t.body, locals, globals_decl, nonlocals_decl);
                for h in &t.handlers {
                    let ast::ExceptHandler::ExceptHandler(eh) = h;
                    if let Some(name) = &eh.name {
                        locals.insert(name.as_str().to_owned());
                    }
                    collect_fn_scope(&eh.body, locals, globals_decl, nonlocals_decl);
                }
                collect_fn_scope(&t.orelse, locals, globals_decl, nonlocals_decl);
                collect_fn_scope(&t.finalbody, locals, globals_decl, nonlocals_decl);
            }
            S::Match(m) => {
                collect_walrus_names(&m.subject, locals);
                for c in &m.cases {
                    collect_pattern_names(&c.pattern, locals);
                    if let Some(g) = &c.guard {
                        collect_walrus_names(g, locals);
                    }
                    collect_fn_scope(&c.body, locals, globals_decl, nonlocals_decl);
                }
            }
            S::FunctionDef(f) => {
                locals.insert(f.name.as_str().to_owned());
            }
            S::AsyncFunctionDef(f) => {
                locals.insert(f.name.as_str().to_owned());
            }
            S::ClassDef(c) => {
                locals.insert(c.name.as_str().to_owned());
            }
            S::Global(g) => {
                for n in &g.names {
                    globals_decl.insert(n.as_str().to_owned());
                }
            }
            S::Nonlocal(nl) => {
                for n in &nl.names {
                    nonlocals_decl.insert(n.as_str().to_owned());
                }
            }
            S::Return(r) => {
                if let Some(v) = &r.value {
                    collect_walrus_names(v, locals);
                }
            }
            S::Expr(e) => collect_walrus_names(&e.value, locals),
            S::Assert(a) => {
                collect_walrus_names(&a.test, locals);
                if let Some(m) = &a.msg {
                    collect_walrus_names(m, locals);
                }
            }
            S::Raise(r) => {
                if let Some(e) = &r.exc {
                    collect_walrus_names(e, locals);
                }
            }
            _ => {}
        }
    }
}

fn collect_pattern_names(pat: &ast::Pattern, out: &mut BTreeSet<String>) {
    match pat {
        ast::Pattern::MatchAs(p) => {
            if let Some(n) = &p.name {
                out.insert(n.as_str().to_owned());
            }
            if let Some(inner) = &p.pattern {
                collect_pattern_names(inner, out);
            }
        }
        ast::Pattern::MatchOr(p) => {
            for sub in &p.patterns {
                collect_pattern_names(sub, out);
            }
        }
        ast::Pattern::MatchSequence(p) => {
            for sub in &p.patterns {
                collect_pattern_names(sub, out);
            }
        }
        ast::Pattern::MatchStar(p) => {
            if let Some(n) = &p.name {
                out.insert(n.as_str().to_owned());
            }
        }
        _ => {}
    }
}

fn collect_walrus_names(e: &E, out: &mut BTreeSet<String>) {
    match e {
        E::NamedExpr(n) => {
            collect_target_names(&n.target, out);
            collect_walrus_names(&n.value, out);
        }
        E::BoolOp(b) => b.values.iter().for_each(|v| collect_walrus_names(v, out)),
        E::BinOp(b) => {
            collect_walrus_names(&b.left, out);
            collect_walrus_names(&b.right, out);
        }
        E::UnaryOp(u) => collect_walrus_names(&u.operand, out),
        E::IfExp(i) => {
            collect_walrus_names(&i.test, out);
            collect_walrus_names(&i.body, out);
            collect_walrus_names(&i.orelse, out);
        }
        E::Call(c) => {
            collect_walrus_names(&c.func, out);
            c.args.iter().for_each(|a| collect_walrus_names(a, out));
            c.keywords
                .iter()
                .for_each(|k| collect_walrus_names(&k.value, out));
        }
        E::Compare(c) => {
            collect_walrus_names(&c.left, out);
            c.comparators
                .iter()
                .for_each(|x| collect_walrus_names(x, out));
        }
        E::Await(a) => collect_walrus_names(&a.value, out),
        E::Attribute(a) => collect_walrus_names(&a.value, out),
        E::Subscript(s) => {
            collect_walrus_names(&s.value, out);
            collect_walrus_names(&s.slice, out);
        }
        E::List(l) => l.elts.iter().for_each(|x| collect_walrus_names(x, out)),
        E::Tuple(t) => t.elts.iter().for_each(|x| collect_walrus_names(x, out)),
        E::Set(s) => s.elts.iter().for_each(|x| collect_walrus_names(x, out)),
        E::Dict(d) => {
            d.keys
                .iter()
                .flatten()
                .for_each(|k| collect_walrus_names(k, out));
            d.values.iter().for_each(|v| collect_walrus_names(v, out));
        }
        E::ListComp(lc) => {
            collect_walrus_names(&lc.elt, out);
            for g in &lc.generators {
                collect_walrus_names(&g.iter, out);
                g.ifs.iter().for_each(|c| collect_walrus_names(c, out));
            }
        }
        E::SetComp(sc) => {
            collect_walrus_names(&sc.elt, out);
            for g in &sc.generators {
                collect_walrus_names(&g.iter, out);
                g.ifs.iter().for_each(|c| collect_walrus_names(c, out));
            }
        }
        E::GeneratorExp(ge) => {
            collect_walrus_names(&ge.elt, out);
            for g in &ge.generators {
                collect_walrus_names(&g.iter, out);
                g.ifs.iter().for_each(|c| collect_walrus_names(c, out));
            }
        }
        E::DictComp(dc) => {
            collect_walrus_names(&dc.key, out);
            collect_walrus_names(&dc.value, out);
            for g in &dc.generators {
                collect_walrus_names(&g.iter, out);
                g.ifs.iter().for_each(|c| collect_walrus_names(c, out));
            }
        }
        E::JoinedStr(js) => js.values.iter().for_each(|v| collect_walrus_names(v, out)),
        E::FormattedValue(fv) => collect_walrus_names(&fv.value, out),
        _ => {}
    }
}

fn collect_free_names_in_stmts(body: &[S], refs: &mut BTreeSet<String>) {
    for stmt in body {
        match stmt {
            S::Return(r) => {
                if let Some(v) = &r.value {
                    collect_free_names_in_expr(v, refs);
                }
            }
            S::Assign(a) => {
                for t in &a.targets {
                    collect_free_names_in_expr(t, refs);
                }
                collect_free_names_in_expr(&a.value, refs);
            }
            S::AnnAssign(a) => {
                collect_free_names_in_expr(&a.target, refs);
                if let Some(v) = &a.value {
                    collect_free_names_in_expr(v, refs);
                }
            }
            S::AugAssign(a) => {
                collect_free_names_in_expr(&a.target, refs);
                collect_free_names_in_expr(&a.value, refs);
            }
            S::Delete(d) => d
                .targets
                .iter()
                .for_each(|t| collect_free_names_in_expr(t, refs)),
            S::For(f) => {
                collect_free_names_in_expr(&f.iter, refs);
                collect_free_names_in_stmts(&f.body, refs);
                collect_free_names_in_stmts(&f.orelse, refs);
            }
            S::AsyncFor(f) => {
                collect_free_names_in_expr(&f.iter, refs);
                collect_free_names_in_stmts(&f.body, refs);
                collect_free_names_in_stmts(&f.orelse, refs);
            }
            S::While(w) => {
                collect_free_names_in_expr(&w.test, refs);
                collect_free_names_in_stmts(&w.body, refs);
                collect_free_names_in_stmts(&w.orelse, refs);
            }
            S::If(i) => {
                collect_free_names_in_expr(&i.test, refs);
                collect_free_names_in_stmts(&i.body, refs);
                collect_free_names_in_stmts(&i.orelse, refs);
            }
            S::With(w) => {
                for item in &w.items {
                    collect_free_names_in_expr(&item.context_expr, refs);
                }
                collect_free_names_in_stmts(&w.body, refs);
            }
            S::AsyncWith(w) => {
                for item in &w.items {
                    collect_free_names_in_expr(&item.context_expr, refs);
                }
                collect_free_names_in_stmts(&w.body, refs);
            }
            S::Try(t) => {
                collect_free_names_in_stmts(&t.body, refs);
                for h in &t.handlers {
                    let ast::ExceptHandler::ExceptHandler(eh) = h;
                    collect_free_names_in_stmts(&eh.body, refs);
                }
                collect_free_names_in_stmts(&t.orelse, refs);
                collect_free_names_in_stmts(&t.finalbody, refs);
            }
            S::TryStar(t) => {
                collect_free_names_in_stmts(&t.body, refs);
                for h in &t.handlers {
                    let ast::ExceptHandler::ExceptHandler(eh) = h;
                    collect_free_names_in_stmts(&eh.body, refs);
                }
                collect_free_names_in_stmts(&t.orelse, refs);
                collect_free_names_in_stmts(&t.finalbody, refs);
            }
            S::Raise(r) => {
                if let Some(e) = &r.exc {
                    collect_free_names_in_expr(e, refs);
                }
            }
            S::Assert(a) => {
                collect_free_names_in_expr(&a.test, refs);
                if let Some(m) = &a.msg {
                    collect_free_names_in_expr(m, refs);
                }
            }
            S::Expr(e) => collect_free_names_in_expr(&e.value, refs),
            S::FunctionDef(f) => collect_free_names_in_stmts(&f.body, refs),
            S::AsyncFunctionDef(f) => collect_free_names_in_stmts(&f.body, refs),
            S::Match(m) => {
                collect_free_names_in_expr(&m.subject, refs);
                for c in &m.cases {
                    if let Some(g) = &c.guard {
                        collect_free_names_in_expr(g, refs);
                    }
                    collect_free_names_in_stmts(&c.body, refs);
                }
            }
            _ => {}
        }
    }
}

fn collect_free_names_in_expr(e: &E, refs: &mut BTreeSet<String>) {
    match e {
        E::Name(n) => {
            refs.insert(n.id.as_str().to_owned());
        }
        E::BoolOp(b) => b
            .values
            .iter()
            .for_each(|v| collect_free_names_in_expr(v, refs)),
        E::NamedExpr(n) => {
            collect_free_names_in_expr(&n.value, refs);
        }
        E::BinOp(b) => {
            collect_free_names_in_expr(&b.left, refs);
            collect_free_names_in_expr(&b.right, refs);
        }
        E::UnaryOp(u) => collect_free_names_in_expr(&u.operand, refs),
        E::Lambda(l) => collect_free_names_in_expr(&l.body, refs),
        E::IfExp(i) => {
            collect_free_names_in_expr(&i.test, refs);
            collect_free_names_in_expr(&i.body, refs);
            collect_free_names_in_expr(&i.orelse, refs);
        }
        E::Dict(d) => {
            d.keys
                .iter()
                .flatten()
                .for_each(|k| collect_free_names_in_expr(k, refs));
            d.values
                .iter()
                .for_each(|v| collect_free_names_in_expr(v, refs));
        }
        E::Set(s) => s
            .elts
            .iter()
            .for_each(|x| collect_free_names_in_expr(x, refs)),
        E::List(l) => l
            .elts
            .iter()
            .for_each(|x| collect_free_names_in_expr(x, refs)),
        E::Tuple(t) => t
            .elts
            .iter()
            .for_each(|x| collect_free_names_in_expr(x, refs)),
        E::ListComp(lc) => {
            collect_free_names_in_expr(&lc.elt, refs);
            for g in &lc.generators {
                collect_free_names_in_expr(&g.iter, refs);
                g.ifs
                    .iter()
                    .for_each(|c| collect_free_names_in_expr(c, refs));
            }
        }
        E::SetComp(sc) => {
            collect_free_names_in_expr(&sc.elt, refs);
            for g in &sc.generators {
                collect_free_names_in_expr(&g.iter, refs);
                g.ifs
                    .iter()
                    .for_each(|c| collect_free_names_in_expr(c, refs));
            }
        }
        E::GeneratorExp(ge) => {
            collect_free_names_in_expr(&ge.elt, refs);
            for g in &ge.generators {
                collect_free_names_in_expr(&g.iter, refs);
                g.ifs
                    .iter()
                    .for_each(|c| collect_free_names_in_expr(c, refs));
            }
        }
        E::DictComp(dc) => {
            collect_free_names_in_expr(&dc.key, refs);
            collect_free_names_in_expr(&dc.value, refs);
            for g in &dc.generators {
                collect_free_names_in_expr(&g.iter, refs);
                g.ifs
                    .iter()
                    .for_each(|c| collect_free_names_in_expr(c, refs));
            }
        }
        E::Await(a) => collect_free_names_in_expr(&a.value, refs),
        E::Compare(c) => {
            collect_free_names_in_expr(&c.left, refs);
            c.comparators
                .iter()
                .for_each(|x| collect_free_names_in_expr(x, refs));
        }
        E::Call(c) => {
            collect_free_names_in_expr(&c.func, refs);
            c.args
                .iter()
                .for_each(|a| collect_free_names_in_expr(a, refs));
            c.keywords
                .iter()
                .for_each(|k| collect_free_names_in_expr(&k.value, refs));
        }
        E::FormattedValue(fv) => {
            collect_free_names_in_expr(&fv.value, refs);
            if let Some(fs) = &fv.format_spec {
                collect_free_names_in_expr(fs, refs);
            }
        }
        E::JoinedStr(js) => js
            .values
            .iter()
            .for_each(|v| collect_free_names_in_expr(v, refs)),
        E::Attribute(a) => collect_free_names_in_expr(&a.value, refs),
        E::Subscript(s) => {
            collect_free_names_in_expr(&s.value, refs);
            collect_free_names_in_expr(&s.slice, refs);
        }
        E::Starred(s) => collect_free_names_in_expr(&s.value, refs),
        E::Slice(sl) => {
            if let Some(l) = &sl.lower {
                collect_free_names_in_expr(l, refs);
            }
            if let Some(u) = &sl.upper {
                collect_free_names_in_expr(u, refs);
            }
            if let Some(st) = &sl.step {
                collect_free_names_in_expr(st, refs);
            }
        }
        _ => {}
    }
}

impl<'a, 'b> FnEmitter<'a, 'b> {
    fn emit_stmt(&mut self, stmt: &S, depth: usize) -> Result<String, String> {
        let code = self.emit_stmt_inner(stmt, depth)?;
        if !self.trace_lines || code.is_empty() {
            return Ok(code);
        }
        let offset = usize::from(stmt.start());
        let line = self.ctx.newlines.partition_point(|&i| i < offset) + 1;
        Ok(format!("    __line = {line};\n{code}"))
    }

    fn emit_stmt_inner(&mut self, stmt: &S, depth: usize) -> Result<String, String> {
        if depth > MAX_DEPTH {
            return Err(at(self.ctx.src, stmt, "слишком глубокая вложенность кода"));
        }
        if is_type_checking_if(stmt) {
            return Ok(String::new());
        }
        if self.skip_module_config
            && let Some(call) = is_module_config_assign(stmt, &self.imports)
        {
            let mut entries = Vec::new();
            let mut setup = String::new();
            extract_config_args(
                call,
                &self.imports,
                &self.ctx.config_constants,
                &mut entries,
            );
            for cfg in entries {
                if uses_self_default(cfg.default_expr) {
                    let value = self.emit_expr(cfg.default_expr, depth + 1)?;
                    setup.push_str(&format!(
                        "    {{ let v={value}; rt.config_defaults.push(({:?}.to_owned(),v)); }}\n",
                        cfg.key
                    ));
                }
            }
            if let S::Assign(a) = stmt
                && let E::Attribute(attr) = &a.targets[0]
                && attr.attr.as_str() != "config"
            {
                setup.push_str(&format!(
                    "    rt.set_self({:?}, rt.get_self(\"config\"));\n",
                    attr.attr.as_str()
                ));
            }
            return Ok(setup);
        }
        match stmt {
            S::Pass(_) | S::Global(_) | S::Nonlocal(_) | S::TypeAlias(_) => Ok(String::new()),
            S::Import(_) | S::ImportFrom(_) => {
                record_import_aliases(stmt, &mut self.imports);
                if let Some(blocked) = find_blocked_import_in_stmt(stmt) {
                    return Ok(format!(
                        "    return Err(PyErr::new(\"ImportError\", \"No module named '{blocked}'\"));\n"
                    ));
                }
                Ok(String::new())
            }
            S::Expr(e) => {
                if str_lit(&e.value).is_some() {
                    return Ok(String::new());
                }
                let code = self.emit_expr(&e.value, depth + 1)?;
                Ok(format!("    let _ = {code};\n"))
            }
            S::Return(r) => {
                let val = if let Some(v) = &r.value {
                    self.emit_expr(v, depth + 1)?
                } else {
                    "Val::None".to_owned()
                };
                Ok(format!("    {}", self.emit_return_ctrl(&val)))
            }
            S::Break(_) => Ok(format!("    {}", self.emit_break_ctrl(stmt)?)),
            S::Continue(_) => Ok(format!("    {}", self.emit_continue_ctrl(stmt)?)),
            S::Assign(a) => {
                let rhs_var = self.fresh("rhs");
                let rhs_code = self.emit_expr(&a.value, depth + 1)?;
                let mut out = format!("    let {rhs_var} = {rhs_code};\n");
                for (idx, target) in a.targets.iter().enumerate() {
                    if let Some(key) = ident(target) {
                        let input = self.command_input(&a.value);
                        self.input_vars.remove(key);
                        self.reply_vars.remove(key);
                        if input {
                            self.input_vars.insert(key.to_owned());
                        }
                        if matches!(a.value.as_ref(),E::Await(w) if matches!(w.value.as_ref(),E::Call(c) if matches!(c.func.as_ref(),E::Attribute(attr) if attr.attr.as_str()=="get_reply_message")))
                        {
                            self.reply_vars.insert(key.to_owned());
                        }
                    }
                    let src_val = if idx + 1 == a.targets.len() {
                        rhs_var.clone()
                    } else {
                        format!("{rhs_var}.clone()")
                    };
                    out.push_str(&self.emit_assign_target(target, &src_val, depth + 1)?);
                }
                Ok(out)
            }
            S::AnnAssign(a) => {
                let Some(val) = &a.value else {
                    return Ok(String::new());
                };
                let rhs_var = self.fresh("rhs");
                let rhs_code = self.emit_expr(val, depth + 1)?;
                let assign = self.emit_assign_target(&a.target, &rhs_var, depth + 1)?;
                Ok(format!("    let {rhs_var} = {rhs_code};\n{assign}"))
            }
            S::AugAssign(a) => self.emit_aug_assign(a, depth + 1),
            S::Delete(d) => {
                let mut out = String::new();
                for t in &d.targets {
                    out.push_str(&self.emit_delete_target(t, depth + 1)?);
                }
                Ok(out)
            }
            S::If(i) => {
                let cond = self.emit_expr(&i.test, depth + 1)?;
                let mut then_rs = String::new();
                for s in &i.body {
                    then_rs.push_str(&self.emit_stmt(s, depth + 1)?);
                }
                if i.orelse.is_empty() {
                    Ok(format!("    if ({cond}).truthy() {{\n{then_rs}    }}\n"))
                } else {
                    let mut else_rs = String::new();
                    for s in &i.orelse {
                        else_rs.push_str(&self.emit_stmt(s, depth + 1)?);
                    }
                    Ok(format!(
                        "    if ({cond}).truthy() {{\n{then_rs}    }} else {{\n{else_rs}    }}\n"
                    ))
                }
            }
            S::For(f) => self.emit_for(&f.target, &f.iter, &f.body, &f.orelse, depth + 1),
            S::AsyncFor(f) => self.emit_for(&f.target, &f.iter, &f.body, &f.orelse, depth + 1),
            S::While(w) => self.emit_while(&w.test, &w.body, &w.orelse, depth + 1),
            S::With(w) => self.emit_with(&w.items, &w.body, depth + 1),
            S::AsyncWith(w) => self.emit_with(&w.items, &w.body, depth + 1),
            S::Try(t) => self.emit_try(&t.body, &t.handlers, &t.orelse, &t.finalbody, depth + 1),
            S::TryStar(t) => {
                self.emit_try(&t.body, &t.handlers, &t.orelse, &t.finalbody, depth + 1)
            }
            S::Raise(r) => self.emit_raise(r, depth + 1),
            S::Assert(a) => {
                let cond = self.emit_expr(&a.test, depth + 1)?;
                let msg = if let Some(m) = &a.msg {
                    format!("({}).to_str()", self.emit_expr(m, depth + 1)?)
                } else {
                    "String::new()".to_owned()
                };
                Ok(format!(
                    "    if !({cond}).truthy() {{ return Err(PyErr::new(\"AssertionError\", {msg})); }}\n"
                ))
            }
            S::Match(m) => self.emit_match(m, depth + 1),
            S::FunctionDef(f) => self.emit_nested_fn(FnRef::Sync(f)),
            S::AsyncFunctionDef(f) => self.emit_nested_fn(FnRef::Async(f)),
            S::ClassDef(c) => {
                if c.body
                    .iter()
                    .all(|s| matches!(s, S::Pass(_)) || doc_str(s).is_some())
                {
                    let cname = c.name.as_str();
                    let val_expr = if let Some(first_base) = c.bases.first() {
                        self.emit_expr(first_base, depth + 1)
                            .unwrap_or_else(|_| format!("Val::Str({cname:?}.to_owned())"))
                    } else {
                        format!("Val::Str({cname:?}.to_owned())")
                    };
                    if self.is_top_init {
                        return Ok(format!("    rt.set_global({cname:?}, {val_expr});\n"));
                    }
                    if self.is_local_var(cname) {
                        let vname = rust_ident("v_", cname);
                        return Ok(format!("    {vname} = {val_expr};\n"));
                    }
                    return Ok(String::new());
                }
                Err(at(
                    self.ctx.src,
                    c,
                    "классы внутри функций не поддерживаются",
                ))
            }
        }
    }

    fn emit_nested_fn(&mut self, f: FnRef<'_>) -> Result<String, String> {
        let nested_id = self.ctx.nested_fns.len();
        // Reserve slot immediately so nested functions inside this nested function get distinct ids!
        self.ctx.nested_fns.push(NestedFn {
            id: nested_id,
            code: String::new(),
        });

        // Compute outer locals referenced inside f
        let mut refs = BTreeSet::new();
        collect_free_names_in_stmts(f.body(), &mut refs);
        let mut inner_locals = BTreeSet::new();
        let mut inner_globals = BTreeSet::new();
        let mut inner_nonlocals = BTreeSet::new();
        collect_fn_scope(
            f.body(),
            &mut inner_locals,
            &mut inner_globals,
            &mut inner_nonlocals,
        );
        let mut inner_params = BTreeSet::new();
        for a in f
            .args()
            .posonlyargs
            .iter()
            .chain(&f.args().args)
            .chain(&f.args().kwonlyargs)
        {
            inner_params.insert(a.def.arg.as_str().to_owned());
        }
        if let Some(va) = &f.args().vararg {
            inner_params.insert(va.arg.as_str().to_owned());
        }
        if let Some(ka) = &f.args().kwarg {
            inner_params.insert(ka.arg.as_str().to_owned());
        }

        let mut captures = Vec::new();
        let mut capture_instance_self: Option<String> = None;
        for name in refs {
            if inner_params.contains(&name) || inner_globals.contains(&name) {
                continue;
            }
            if inner_locals.contains(&name) && !inner_nonlocals.contains(&name) {
                continue;
            }
            if name == f.name() {
                continue;
            }
            if let SelfMode::Instance { self_param, .. } = &self.self_mode
                && name == *self_param
            {
                capture_instance_self = Some(name.clone());
                captures.push(name);
                continue;
            }
            if self.is_local_var(&name) && !self.is_self_ident(&name) {
                captures.push(name);
            }
        }

        let nested_fn_name = format!("__nested_{nested_id}");
        let nested_self_mode = match &self.self_mode {
            SelfMode::Module => SelfMode::Module,
            _ => SelfMode::None,
        };
        let code = emit_function(
            self.ctx,
            &nested_fn_name,
            &f,
            nested_self_mode,
            Some(NestedCaptureSpec {
                nested_id,
                captures: &captures,
                self_fn_name: Some(f.name()),
            }),
        )?;
        self.ctx.nested_fns[nested_id].code = code;

        self.nested_defs.insert(
            f.name().to_owned(),
            NestedDefInfo {
                id: nested_id,
                captures: captures.clone(),
            },
        );

        let mut out = String::new();
        for cap in &captures {
            let gkey = format!("__cap_{nested_id}_{cap}");
            if capture_instance_self.as_deref() == Some(cap.as_str()) {
                out.push_str(&format!("    rt.set_global({gkey:?}, __self.clone());\n"));
            } else {
                let vcap = rust_ident("v_", cap);
                out.push_str(&format!("    rt.set_global({gkey:?}, {vcap}.clone());\n"));
            }
        }
        let vfn = rust_ident("v_", f.name());
        out.push_str(&format!(
            "    {vfn} = Val::Str({:?}.to_owned());\n",
            format!("__fn:{nested_id}")
        ));
        for d in f.decorators() {
            if let Some((event, register)) = event_decorator(d, &self.imports) {
                let expr = self.emit_expr(event, 0)?;
                if register {
                    out.push_str(&format!("    {{let event={expr};rt.set_self(\"__event_deco:__fn:{nested_id}\",event);}}\n"));
                } else {
                    out.push_str(&format!(
                        "    {{let event={expr};rt.register_event({vfn}.clone(),event,false)?;}}\n"
                    ));
                }
            }
        }
        Ok(out)
    }

    fn emit_loop_iter(&mut self, expr: &E, depth: usize) -> Result<String, String> {
        if let E::Call(call) = expr
            && ident(&call.func) == Some("range")
            && !self.is_local_var("range")
            && !self.imports.contains_key("range")
            && !self.ctx.top_fns.contains("range")
            && !self.ctx.top_globals.contains("range")
            && !self.ctx.helper_class_names.contains("range")
        {
            let (setup, pos, kw) = self.emit_call_args(&call.args, &call.keywords, depth)?;
            return Ok(format!("{{ {setup}py_rt::range_iter(&{pos}, &{kw})? }}"));
        }
        let value = self.emit_expr(expr, depth)?;
        Ok(format!(
            "{{ let source = {value}; __py_iter(rt, source)? }}"
        ))
    }

    fn emit_for(
        &mut self,
        target: &E,
        iter_expr: &E,
        body: &[S],
        orelse: &[S],
        depth: usize,
    ) -> Result<String, String> {
        let iter_code = self.emit_loop_iter(iter_expr, depth)?;
        let iter_var = self.fresh("iter");
        let item_var = self.fresh("item");
        let break_flag = if orelse.is_empty() {
            None
        } else {
            Some(self.fresh("broke"))
        };
        let mut out = String::new();
        if let Some(flag) = &break_flag {
            out.push_str(&format!("    let mut {flag} = false;\n"));
        }
        out.push_str(&format!("    let {iter_var} = {iter_code};\n"));

        self.loop_stack.push(LoopFrame {
            prev_try_since_loop: self.try_depth_since_loop,
            break_flag: break_flag.clone(),
        });
        self.try_depth_since_loop = 0;

        let assign_rs = self.emit_assign_target(target, &item_var, depth)?;
        let mut body_rs = String::new();
        for s in body {
            body_rs.push_str(&self.emit_stmt(s, depth)?);
        }

        let frame = self.loop_stack.pop().unwrap();
        self.try_depth_since_loop = frame.prev_try_since_loop;

        out.push_str(&format!(
            "    for {item_var} in {iter_var} {{\n{assign_rs}{body_rs}    }}\n"
        ));
        if let Some(flag) = break_flag {
            let mut else_rs = String::new();
            for s in orelse {
                else_rs.push_str(&self.emit_stmt(s, depth)?);
            }
            out.push_str(&format!("    if !{flag} {{\n{else_rs}    }}\n"));
        }
        Ok(out)
    }

    fn emit_while(
        &mut self,
        test: &E,
        body: &[S],
        orelse: &[S],
        depth: usize,
    ) -> Result<String, String> {
        let cond = self.emit_expr(test, depth)?;
        let break_flag = if orelse.is_empty() {
            None
        } else {
            Some(self.fresh("broke"))
        };
        let mut out = String::new();
        if let Some(flag) = &break_flag {
            out.push_str(&format!("    let mut {flag} = false;\n"));
        }

        self.loop_stack.push(LoopFrame {
            prev_try_since_loop: self.try_depth_since_loop,
            break_flag: break_flag.clone(),
        });
        self.try_depth_since_loop = 0;

        let mut body_rs = String::new();
        for s in body {
            body_rs.push_str(&self.emit_stmt(s, depth)?);
        }

        let frame = self.loop_stack.pop().unwrap();
        self.try_depth_since_loop = frame.prev_try_since_loop;

        out.push_str(&format!(
            "    while ({cond}).truthy() {{\n{body_rs}    }}\n"
        ));
        if let Some(flag) = break_flag {
            let mut else_rs = String::new();
            for s in orelse {
                else_rs.push_str(&self.emit_stmt(s, depth)?);
            }
            out.push_str(&format!("    if !{flag} {{\n{else_rs}    }}\n"));
        }
        Ok(out)
    }

    fn emit_with(
        &mut self,
        items: &[ast::WithItem],
        body: &[S],
        depth: usize,
    ) -> Result<String, String> {
        // Check for contextlib.suppress(...)
        if items.len() == 1
            && items[0].optional_vars.is_none()
            && let E::Call(c) = &items[0].context_expr
        {
            let path = resolve_canonical_path(&c.func, &self.imports)
                .or_else(|| dotted_chain(&c.func).map(|p| p.join(".")))
                .unwrap_or_default();
            if path == "suppress" || path == "contextlib.suppress" {
                let mut names = Vec::new();
                for a in &c.args {
                    extract_exc_type_names(a, &mut names);
                }
                if names.is_empty() {
                    names.push("Exception".into());
                }
                let try_var = self.fresh("sup");
                self.try_depth += 1;
                self.try_depth_since_loop += 1;
                let mut inner = String::new();
                for s in body {
                    inner.push_str(&self.emit_stmt(s, depth)?);
                }
                self.try_depth -= 1;
                self.try_depth_since_loop -= 1;
                let prop = self.emit_ctrl_dispatch(&try_var, Some(&names));
                return Ok(format!(
                    "    let {try_var}: PyRes<Ctrl> = (|| -> PyRes<Ctrl> {{\n{inner}        Ok(Ctrl::Next)\n    }})();\n{prop}"
                ));
            }
        }

        let mut out = String::new();
        let mut ctx_vars = Vec::new();
        for item in items {
            let expr_rs = self.emit_expr(&item.context_expr, depth)?;
            let cvar = self.fresh("ctx");
            let evar = self.fresh("entered");
            out.push_str(&format!(
                "    let mut {cvar} = {expr_rs};\n    let {evar} = __py_call_method(rt, &mut {cvar}, \"__enter__\", vec![], vec![]).unwrap_or_else(|_| {cvar}.clone());\n"
            ));
            if let Some(var) = &item.optional_vars {
                out.push_str(&self.emit_assign_target(var, &evar, depth)?);
            }
            ctx_vars.push(cvar);
        }
        for s in body {
            out.push_str(&self.emit_stmt(s, depth)?);
        }
        for cvar in ctx_vars.into_iter().rev() {
            out.push_str(&format!(
                "    let _ = __py_call_method(rt, &mut {cvar}, \"__exit__\", vec![Val::None, Val::None, Val::None], vec![]);\n"
            ));
        }
        Ok(out)
    }

    fn emit_try(
        &mut self,
        body: &[S],
        handlers: &[ast::ExceptHandler],
        orelse: &[S],
        finalbody: &[S],
        depth: usize,
    ) -> Result<String, String> {
        let try_var = self.fresh("try");
        let has_finally = !finalbody.is_empty();

        // Emit `try:` body inside closure returning PyRes<Ctrl>
        self.try_depth += 1;
        self.try_depth_since_loop += 1;
        let mut try_body_rs = String::new();
        for s in body {
            try_body_rs.push_str(&self.emit_stmt(s, depth)?);
        }
        self.try_depth -= 1;
        self.try_depth_since_loop -= 1;

        let mut out = format!(
            "    let {try_var}: PyRes<Ctrl> = (|| -> PyRes<Ctrl> {{\n{try_body_rs}        Ok(Ctrl::Next)\n    }})();\n"
        );

        if has_finally {
            let ctrl_var = self.fresh("ctrl");
            let err_var = self.fresh("err");
            // Run except/orelse inside a closure too so `finally:` ALWAYS executes even on return/break/continue/raise inside except!
            self.try_depth += 1;
            self.try_depth_since_loop += 1;
            let handlers_rs = self.emit_except_chain(handlers, &err_var, depth)?;
            let mut orelse_rs = String::new();
            for s in orelse {
                orelse_rs.push_str(&self.emit_stmt(s, depth)?);
            }
            self.try_depth -= 1;
            self.try_depth_since_loop -= 1;

            out.push_str(&format!(
                "    let {ctrl_var}: PyRes<Ctrl> = match {try_var} {{\n\
                 \x20       Ok(Ctrl::Next) => (|| -> PyRes<Ctrl> {{\n{orelse_rs}            Ok(Ctrl::Next)\n        }})(),\n\
                 \x20       Ok(__c) => Ok(__c),\n\
                 \x20       Err({err_var}) => (|| -> PyRes<Ctrl> {{\n{handlers_rs}        }})(),\n\
                 \x20   }};\n"
            ));
            // Emit finally body in outer context
            for s in finalbody {
                out.push_str(&self.emit_stmt(s, depth)?);
            }
            // Propagate saved ctrl result
            out.push_str(&self.emit_ctrl_dispatch(&ctrl_var, None));
        } else {
            let err_var = self.fresh("err");
            let handlers_rs = self.emit_except_chain_direct(handlers, &err_var, depth)?;
            let mut orelse_rs = String::new();
            for s in orelse {
                orelse_rs.push_str(&self.emit_stmt(s, depth)?);
            }
            let ret_arm = if self.try_depth > 0 {
                "Ok(Ctrl::Return(__v)) => return Ok(Ctrl::Return(__v)),"
            } else if self.is_top_init {
                "Ok(Ctrl::Return(_)) => return Ok(()),"
            } else {
                "Ok(Ctrl::Return(__v)) => return Ok(__v),"
            };
            let brk_arm = self.ctrl_break_arm();
            let cont_arm = self.ctrl_continue_arm();
            out.push_str(&format!(
                "    match {try_var} {{\n\
                 \x20       Ok(Ctrl::Next) => {{\n{orelse_rs}        }}\n\
                 \x20       {ret_arm}\n\
                 \x20       {brk_arm}\n\
                 \x20       {cont_arm}\n\
                 \x20       Err({err_var}) => {{\n{handlers_rs}        }}\n\
                 \x20   }}\n"
            ));
        }
        Ok(out)
    }

    fn ctrl_break_arm(&self) -> String {
        if self.try_depth_since_loop > 0 {
            "Ok(Ctrl::Break) => return Ok(Ctrl::Break),".into()
        } else if self.loop_stack.is_empty() {
            "Ok(Ctrl::Break) => unreachable!(),".into()
        } else if let Some(flag) = self.loop_stack.last().and_then(|f| f.break_flag.as_ref()) {
            format!("Ok(Ctrl::Break) => {{ {flag} = true; break; }}")
        } else {
            "Ok(Ctrl::Break) => break,".into()
        }
    }

    fn ctrl_continue_arm(&self) -> String {
        if self.try_depth_since_loop > 0 {
            "Ok(Ctrl::Continue) => return Ok(Ctrl::Continue),".into()
        } else if self.loop_stack.is_empty() {
            "Ok(Ctrl::Continue) => unreachable!(),".into()
        } else {
            "Ok(Ctrl::Continue) => continue,".into()
        }
    }

    fn emit_ctrl_dispatch(&self, var: &str, suppress_names: Option<&[String]>) -> String {
        let ret_arm = if self.try_depth > 0 {
            "Ok(Ctrl::Return(__v)) => return Ok(Ctrl::Return(__v)),"
        } else if self.is_top_init {
            "Ok(Ctrl::Return(_)) => return Ok(()),"
        } else {
            "Ok(Ctrl::Return(__v)) => return Ok(__v),"
        };
        let brk_arm = self.ctrl_break_arm();
        let cont_arm = self.ctrl_continue_arm();
        let err_arm = if let Some(names) = suppress_names {
            let list: Vec<String> = names.iter().map(|n| format!("{n:?}")).collect();
            format!(
                "Err(__e) => {{ if !py_err_matches(&__e, &[{}]) {{ return Err(__e); }} }}",
                list.join(", ")
            )
        } else {
            "Err(__e) => return Err(__e),".into()
        };
        format!(
            "    match {var} {{\n\
             \x20       Ok(Ctrl::Next) => {{}}\n\
             \x20       {ret_arm}\n\
             \x20       {brk_arm}\n\
             \x20       {cont_arm}\n\
             \x20       {err_arm}\n\
             \x20   }}\n"
        )
    }

    fn emit_except_chain(
        &mut self,
        handlers: &[ast::ExceptHandler],
        err_var: &str,
        depth: usize,
    ) -> Result<String, String> {
        if handlers.is_empty() {
            return Ok(format!("            return Err({err_var});\n"));
        }
        let mut out = String::new();
        let prev_exc = self.current_exc_var.replace(err_var.to_owned());
        for (idx, h) in handlers.iter().enumerate() {
            let ast::ExceptHandler::ExceptHandler(eh) = h;
            let cond = if let Some(ty) = &eh.type_ {
                let mut names = Vec::new();
                extract_exc_type_names(ty, &mut names);
                if names.is_empty() {
                    "true".to_owned()
                } else {
                    let list: Vec<String> = names.iter().map(|n| format!("{n:?}")).collect();
                    format!("py_err_matches(&{err_var}, &[{}])", list.join(", "))
                }
            } else {
                "true".to_owned()
            };
            let kw = if idx == 0 { "if" } else { "else if" };
            out.push_str(&format!("            {kw} {cond} {{\n"));
            if let Some(name) = &eh.name {
                let vname = rust_ident("v_", name.as_str());
                out.push_str(&format!(
                    "                {vname} = py_err_val(&{err_var});\n"
                ));
            }
            for s in &eh.body {
                out.push_str(&self.emit_stmt(s, depth)?);
            }
            out.push_str("                Ok(Ctrl::Next)\n            }\n");
        }
        self.current_exc_var = prev_exc;
        out.push_str(&format!("            else {{ Err({err_var}) }}\n"));
        Ok(out)
    }

    fn emit_except_chain_direct(
        &mut self,
        handlers: &[ast::ExceptHandler],
        err_var: &str,
        depth: usize,
    ) -> Result<String, String> {
        if handlers.is_empty() {
            return Ok(format!("            return Err({err_var});\n"));
        }
        let mut out = String::new();
        let prev_exc = self.current_exc_var.replace(err_var.to_owned());
        for (idx, h) in handlers.iter().enumerate() {
            let ast::ExceptHandler::ExceptHandler(eh) = h;
            let cond = if let Some(ty) = &eh.type_ {
                let mut names = Vec::new();
                extract_exc_type_names(ty, &mut names);
                if names.is_empty() {
                    "true".to_owned()
                } else {
                    let list: Vec<String> = names.iter().map(|n| format!("{n:?}")).collect();
                    format!("py_err_matches(&{err_var}, &[{}])", list.join(", "))
                }
            } else {
                "true".to_owned()
            };
            let kw = if idx == 0 { "if" } else { "else if" };
            out.push_str(&format!("            {kw} {cond} {{\n"));
            if let Some(name) = &eh.name {
                let vname = rust_ident("v_", name.as_str());
                out.push_str(&format!(
                    "                {vname} = py_err_val(&{err_var});\n"
                ));
            }
            for s in &eh.body {
                out.push_str(&self.emit_stmt(s, depth)?);
            }
            out.push_str("            }\n");
        }
        self.current_exc_var = prev_exc;
        out.push_str(&format!("            else {{ return Err({err_var}); }}\n"));
        Ok(out)
    }

    fn emit_raise(&mut self, r: &ast::StmtRaise, depth: usize) -> Result<String, String> {
        let Some(exc) = &r.exc else {
            if let Some(ev) = &self.current_exc_var {
                return Ok(format!("    return Err({ev}.clone());\n"));
            }
            return Ok("    return Err(PyErr::new(\"RuntimeError\", \"re-raise\"));\n".into());
        };
        match exc.as_ref() {
            E::Call(c) => {
                let kind = dotted_chain(&c.func)
                    .and_then(|p| p.last().copied())
                    .unwrap_or("Exception");
                let msg = if let Some(first) = c.args.first() {
                    format!("({}).to_str()", self.emit_expr(first, depth)?)
                } else {
                    "String::new()".to_owned()
                };
                Ok(format!("    return Err(PyErr::new({kind:?}, {msg}));\n"))
            }
            E::Name(n) if !self.is_local_var(n.id.as_str()) => Ok(format!(
                "    return Err(PyErr::new({:?}, String::new()));\n",
                n.id.as_str()
            )),
            other => {
                let v = self.emit_expr(other, depth)?;
                Ok(format!(
                    "    return Err(PyErr::new(\"Exception\", ({v}).to_str()));\n"
                ))
            }
        }
    }

    fn emit_match(&mut self, m: &ast::StmtMatch, depth: usize) -> Result<String, String> {
        let subj = self.fresh("subj");
        let subj_code = self.emit_expr(&m.subject, depth)?;
        let mut out = format!("    let {subj} = {subj_code};\n");
        for (idx, case) in m.cases.iter().enumerate() {
            let (cond, binds) = self.emit_pattern(&case.pattern, &subj, depth)?;
            let full_cond = if let Some(g) = &case.guard {
                let gcode = self.emit_expr(g, depth)?;
                format!("({cond}) && ({{ {binds} ({gcode}).truthy() }})")
            } else {
                cond
            };
            let kw = if idx == 0 { "if" } else { "else if" };
            let mut body_rs = String::new();
            for s in &case.body {
                body_rs.push_str(&self.emit_stmt(s, depth)?);
            }
            out.push_str(&format!(
                "    {kw} {full_cond} {{\n{binds}{body_rs}    }}\n"
            ));
        }
        Ok(out)
    }

    fn emit_pattern(
        &mut self,
        pat: &ast::Pattern,
        subj: &str,
        depth: usize,
    ) -> Result<(String, String), String> {
        match pat {
            ast::Pattern::MatchValue(p) => {
                let v = self.emit_expr(&p.value, depth)?;
                let mv = self.fresh("mv");
                Ok((
                    format!("{{ let {mv} = {v}; __py_eq(rt, &{subj}, &{mv})? }}"),
                    String::new(),
                ))
            }
            ast::Pattern::MatchSingleton(p) => {
                let c = emit_constant(&p.value, self.ctx.src, p)?;
                Ok((format!("py_is(&{subj}, &({c}))"), String::new()))
            }
            ast::Pattern::MatchAs(p) => {
                let bind = if let Some(n) = &p.name {
                    format!(
                        "        {} = {subj}.clone();\n",
                        rust_ident("v_", n.as_str())
                    )
                } else {
                    String::new()
                };
                if let Some(inner) = &p.pattern {
                    let (c, mut b) = self.emit_pattern(inner, subj, depth)?;
                    b.push_str(&bind);
                    Ok((c, b))
                } else {
                    Ok(("true".into(), bind))
                }
            }
            ast::Pattern::MatchOr(p) => {
                let mut conds = Vec::new();
                for sub in &p.patterns {
                    let (c, _) = self.emit_pattern(sub, subj, depth)?;
                    conds.push(format!("({c})"));
                }
                Ok((conds.join(" || "), String::new()))
            }
            _ => Err(at(
                self.ctx.src,
                &ast::StmtPass {
                    range: ast::text_size::TextRange::default(),
                },
                "сложный шаблон match/case не поддерживается",
            )),
        }
    }

    fn emit_assign_target(
        &mut self,
        target: &E,
        rhs: &str,
        depth: usize,
    ) -> Result<String, String> {
        match target {
            E::Name(n) => {
                let name = n.id.as_str();
                if name == "_" {
                    Ok(format!("    let _ = {rhs};\n"))
                } else if self.is_top_init || self.globals_decl.contains(name) {
                    Ok(format!("    rt.set_global({name:?}, {rhs});\n"))
                } else {
                    let vname = rust_ident("v_", name);
                    Ok(format!("    {vname} = {rhs};\n"))
                }
            }
            E::Tuple(t) => self.emit_unpack_target(&t.elts, rhs, depth),
            E::List(l) => self.emit_unpack_target(&l.elts, rhs, depth),
            E::Attribute(a) => {
                let attr = a.attr.as_str();
                if let Some(base) = ident(&a.value) {
                    if self.is_self_ident(base) {
                        return match &self.self_mode {
                            SelfMode::Module if self.ctx.class_setters.contains(attr) => {
                                let setter = rust_ident("pyset_", attr);
                                Ok(format!(
                                    "    {{ let value = {rhs}; {setter}(rt, vec![value], vec![])?; }}\n"
                                ))
                            }
                            SelfMode::Module => Ok(format!("    rt.set_self({attr:?}, {rhs});\n")),
                            SelfMode::Instance { .. } => {
                                Ok(format!("    __self.set_attr({attr:?}, {rhs});\n"))
                            }
                            _ => Ok(format!("    rt.set_self({attr:?}, {rhs});\n")),
                        };
                    }
                    if self.is_local_var(base) {
                        let vbase = rust_ident("v_", base);
                        return Ok(format!("    {vbase}.set_attr({attr:?}, {rhs});\n"));
                    }
                }
                let base_var = self.fresh("base");
                let load = self.emit_expr(&a.value, depth)?;
                let mut out = format!(
                    "    let mut {base_var} = {load};\n    {base_var}.set_attr({attr:?}, {rhs});\n"
                );
                out.push_str(&self.emit_writeback(&a.value, &base_var, depth)?);
                Ok(out)
            }
            E::Subscript(s) => {
                if matches!(self.self_mode, SelfMode::Module) && attr_eq(&s.value, "self", "config")
                {
                    let k = self.emit_expr(&s.slice, depth)?;
                    let kvar = self.fresh("k");
                    return Ok(format!(
                        "    let {kvar} = ({k}).to_str();\n    rt.set_config(&{kvar}, {rhs})?;\n"
                    ));
                }
                if let E::Slice(sl) = s.slice.as_ref() {
                    let lo = match &sl.lower {
                        Some(e) => format!("Some({})", self.emit_expr(e, depth)?),
                        None => "None".to_owned(),
                    };
                    let hi = match &sl.upper {
                        Some(e) => format!("Some({})", self.emit_expr(e, depth)?),
                        None => "None".to_owned(),
                    };
                    let st = match &sl.step {
                        Some(e) => format!("Some({})", self.emit_expr(e, depth)?),
                        None => "None".to_owned(),
                    };
                    let items = self.fresh("sl_items");
                    if let Some(base) = ident(&s.value)
                        && self.is_local_var(base)
                        && !self.is_self_ident(base)
                    {
                        let vbase = rust_ident("v_", base);
                        return Ok(format!(
                            "    let {items} = __py_iter(rt, {rhs})?;\n    py_set_slice(&mut {vbase}, {lo}, {hi}, {st}, {items})?;\n"
                        ));
                    }
                    let base_var = self.fresh("cont");
                    let load = self.emit_expr(&s.value, depth)?;
                    let mut out = format!(
                        "    let {items} = __py_iter(rt, {rhs})?;\n    let mut {base_var} = {load};\n    py_set_slice(&mut {base_var}, {lo}, {hi}, {st}, {items})?;\n"
                    );
                    out.push_str(&self.emit_writeback(&s.value, &base_var, depth)?);
                    return Ok(out);
                }
                let k = self.emit_expr(&s.slice, depth)?;
                let kvar = self.fresh("k");
                if let Some(base) = ident(&s.value)
                    && self.is_local_var(base)
                    && !self.is_self_ident(base)
                {
                    let vbase = rust_ident("v_", base);
                    return Ok(format!(
                        "    let {kvar} = {k};\n    rt.mutate_item(&mut {vbase},{kvar},Some({rhs}))?;\n"
                    ));
                }
                let base_var = self.fresh("cont");
                let load = self.emit_expr(&s.value, depth)?;
                let mut out = format!(
                    "    let {kvar} = {k};\n    let mut {base_var} = {load};\n    rt.mutate_item(&mut {base_var},{kvar},Some({rhs}))?;\n"
                );
                out.push_str(&self.emit_writeback(&s.value, &base_var, depth)?);
                Ok(out)
            }
            _ => Err(at(
                self.ctx.src,
                target,
                "неподдерживаемая цель присваивания",
            )),
        }
    }

    fn emit_unpack_target(
        &mut self,
        elts: &[E],
        rhs: &str,
        depth: usize,
    ) -> Result<String, String> {
        let seq_var = self.fresh("seq");
        let src_var = self.fresh("usrc");
        let star_pos = elts.iter().position(|e| matches!(e, E::Starred(_)));
        let mut out =
            format!("    let {src_var} = {rhs};\n    let {seq_var} = __py_iter(rt, {src_var})?;\n");
        if let Some(sp) = star_pos {
            let before = sp;
            let after = elts.len() - 1 - sp;
            let min_len = before + after;
            let end_var = self.fresh("end");
            out.push_str(&format!(
                "    if {seq_var}.len() < {min_len} {{ return Err(PyErr::new(\"ValueError\", \"not enough values to unpack\")); }}\n\
                 \x20   let {end_var} = {seq_var}.len() - {after};\n"
            ));
            for (i, t) in elts[..before].iter().enumerate() {
                let item = format!("{seq_var}[{i}].clone()");
                out.push_str(&self.emit_assign_target(t, &item, depth)?);
            }
            if let E::Starred(st) = &elts[sp] {
                let mid = format!("Val::List({seq_var}[{before}..{end_var}].to_vec())");
                out.push_str(&self.emit_assign_target(&st.value, &mid, depth)?);
            }
            for (j, t) in elts[sp + 1..].iter().enumerate() {
                let item = format!("{seq_var}[{end_var} + {j}].clone()");
                out.push_str(&self.emit_assign_target(t, &item, depth)?);
            }
        } else {
            let n = elts.len();
            let it_var = self.fresh("it");
            out.push_str(&format!(
                "    if {seq_var}.len() != {n} {{ return Err(PyErr::new(\"ValueError\", format!(\"cannot unpack {{}} values into {n}\", {seq_var}.len()))); }}\n\
                 \x20   let mut {it_var} = {seq_var}.into_iter();\n"
            ));
            for t in elts {
                let item = format!("{it_var}.next().unwrap()");
                out.push_str(&self.emit_assign_target(t, &item, depth)?);
            }
        }
        Ok(out)
    }

    fn emit_writeback(&mut self, place: &E, val_var: &str, depth: usize) -> Result<String, String> {
        match place {
            E::Name(n) => {
                let name = n.id.as_str();
                if self.is_self_ident(name) {
                    if matches!(self.self_mode, SelfMode::Instance { .. }) {
                        Ok(format!("    *__self = {val_var};\n"))
                    } else {
                        Ok(String::new())
                    }
                } else if self.is_top_init || self.globals_decl.contains(name) {
                    Ok(format!("    rt.set_global({name:?}, {val_var});\n"))
                } else if self.is_local_var(name) {
                    let vname = rust_ident("v_", name);
                    Ok(format!("    {vname} = {val_var};\n"))
                } else if self.ctx.top_globals.contains(name) {
                    Ok(format!("    rt.set_global({name:?}, {val_var});\n"))
                } else {
                    Ok(String::new())
                }
            }
            E::Subscript(s) if matches!(s.slice.as_ref(), E::Slice(_)) => Ok(String::new()),
            E::Attribute(_) | E::Subscript(_) => self.emit_assign_target(place, val_var, depth),
            _ => Ok(String::new()),
        }
    }

    fn emit_aug_assign(&mut self, a: &ast::StmtAugAssign, depth: usize) -> Result<String, String> {
        let rvar = self.fresh("aug_r");
        let rcode = self.emit_expr(&a.value, depth)?;
        let lvar = self.fresh("aug_l");
        let res_var = self.fresh("aug_res");

        // Evaluate key once for subscript target
        if let E::Subscript(s) = a.target.as_ref() {
            let kvar = self.fresh("k");
            let kcode = self.emit_expr(&s.slice, depth)?;
            let cvar = self.fresh("cont");
            let cload = self.emit_expr(&s.value, depth)?;
            let op_rs = emit_binop_expr(a.op, &lvar, &rvar, self.ctx.src, a)?;
            let mut out = format!(
                "    let {kvar} = {kcode};\n\
                 \x20   let {rvar} = {rcode};\n\
                 \x20   let mut {cvar} = {cload};\n\
                 \x20   let {lvar} = __py_getitem(rt, &{cvar}, &{kvar})?;\n\
                 \x20   let {res_var} = {op_rs};\n\
                 \x20   rt.mutate_item(&mut {cvar},{kvar},Some({res_var}))?;\n"
            );
            out.push_str(&self.emit_writeback(&s.value, &cvar, depth)?);
            return Ok(out);
        }

        let lcode = self.emit_expr(&a.target, depth)?;
        let op_rs = emit_binop_expr(a.op, &lvar, &rvar, self.ctx.src, a)?;
        let assign = self.emit_assign_target(&a.target, &res_var, depth)?;
        Ok(format!(
            "    let {lvar} = {lcode};\n    let {rvar} = {rcode};\n    let {res_var} = {op_rs};\n{assign}"
        ))
    }

    fn emit_delete_target(&mut self, target: &E, depth: usize) -> Result<String, String> {
        match target {
            E::Subscript(s) => {
                if let E::Slice(sl) = s.slice.as_ref() {
                    let lo = match &sl.lower {
                        Some(e) => format!("Some({})", self.emit_expr(e, depth)?),
                        None => "None".to_owned(),
                    };
                    let hi = match &sl.upper {
                        Some(e) => format!("Some({})", self.emit_expr(e, depth)?),
                        None => "None".to_owned(),
                    };
                    let st = match &sl.step {
                        Some(e) => format!("Some({})", self.emit_expr(e, depth)?),
                        None => "None".to_owned(),
                    };
                    if let Some(base) = ident(&s.value)
                        && self.is_local_var(base)
                        && !self.is_self_ident(base)
                    {
                        let vbase = rust_ident("v_", base);
                        return Ok(format!(
                            "    py_set_slice(&mut {vbase}, {lo}, {hi}, {st}, Vec::new())?;\n"
                        ));
                    }
                    let cvar = self.fresh("cont");
                    let cload = self.emit_expr(&s.value, depth)?;
                    let mut out = format!(
                        "    let mut {cvar} = {cload};\n    py_set_slice(&mut {cvar}, {lo}, {hi}, {st}, Vec::new())?;\n"
                    );
                    out.push_str(&self.emit_writeback(&s.value, &cvar, depth)?);
                    return Ok(out);
                }
                let kvar = self.fresh("k");
                let kcode = self.emit_expr(&s.slice, depth)?;
                if let Some(base) = ident(&s.value)
                    && self.is_local_var(base)
                    && !self.is_self_ident(base)
                {
                    let vbase = rust_ident("v_", base);
                    return Ok(format!(
                        "    let {kvar} = {kcode};\n    rt.mutate_item(&mut {vbase},{kvar},None)?;\n"
                    ));
                }
                let cvar = self.fresh("cont");
                let cload = self.emit_expr(&s.value, depth)?;
                let mut out = format!(
                    "    let {kvar} = {kcode};\n    let mut {cvar} = {cload};\n    rt.mutate_item(&mut {cvar},{kvar},None)?;\n"
                );
                out.push_str(&self.emit_writeback(&s.value, &cvar, depth)?);
                Ok(out)
            }
            E::Name(n) => {
                let name = n.id.as_str();
                if self.is_local_var(name) {
                    Ok(format!("    {} = Val::None;\n", rust_ident("v_", name)))
                } else {
                    Ok(format!("    rt.set_global({name:?}, Val::None);\n"))
                }
            }
            E::Attribute(a) if ident(&a.value).is_some_and(|b| self.is_self_ident(b)) => {
                match &self.self_mode {
                    SelfMode::Module => Ok(format!(
                        "    rt.set_self({:?}, Val::None);\n",
                        a.attr.as_str()
                    )),
                    SelfMode::Instance { .. } => Ok(format!(
                        "    __self.set_attr({:?}, Val::None);\n",
                        a.attr.as_str()
                    )),
                    _ => Ok(String::new()),
                }
            }
            _ => Ok(String::new()),
        }
    }
}

fn extract_exc_type_names(e: &E, out: &mut Vec<String>) {
    match e {
        E::Name(n) => out.push(n.id.as_str().to_owned()),
        E::Attribute(a) => out.push(a.attr.as_str().to_owned()),
        E::Tuple(t) => {
            for x in &t.elts {
                extract_exc_type_names(x, out);
            }
        }
        E::List(l) => {
            for x in &l.elts {
                extract_exc_type_names(x, out);
            }
        }
        _ => {}
    }
}

// ============================================================================
// Expression Emission
// ============================================================================

fn emit_constant(c: &C, src: &str, node: &impl Ranged) -> Result<String, String> {
    match c {
        C::None | C::Ellipsis => Ok("Val::None".into()),
        C::Bool(b) => Ok(format!("Val::Bool({b})")),
        C::Int(i) => {
            let s = i.to_string();
            if let Ok(n) = s.parse::<i64>() {
                Ok(format!("Val::Int({n}_i64)"))
            } else if let Ok(f) = s.parse::<f64>() {
                Ok(format!("Val::Float({})", format_f64_lit(f)))
            } else {
                Err(at(src, node, "слишком большое целое число"))
            }
        }
        C::Float(f) => Ok(format!("Val::Float({})", format_f64_lit(*f))),
        C::Str(s) => Ok(format!("Val::Str({s:?}.to_owned())")),
        C::Bytes(b) => Ok(format!("Val::Bytes(vec!{b:?})")),
        C::Tuple(elts) => {
            let mut items = Vec::with_capacity(elts.len());
            for item in elts {
                items.push(emit_constant(item, src, node)?);
            }
            Ok(format!("Val::List(vec![{}])", items.join(", ")))
        }
        C::Complex { .. } => Err(at(src, node, "комплексные числа не поддерживаются")),
    }
}

fn format_f64_lit(f: f64) -> String {
    if f.is_nan() {
        "f64::NAN".into()
    } else if f.is_infinite() {
        if f.is_sign_negative() {
            "f64::NEG_INFINITY".into()
        } else {
            "f64::INFINITY".into()
        }
    } else {
        let s = format!("{f:?}");
        if s.contains('.') || s.contains('e') || s.contains('E') {
            format!("{s}_f64")
        } else {
            format!("{s}.0_f64")
        }
    }
}

fn emit_binop_expr(
    op: ast::Operator,
    l: &str,
    r: &str,
    src: &str,
    node: &impl Ranged,
) -> Result<String, String> {
    match op {
        ast::Operator::Add => Ok(format!("{l}.py_add(&{r})?")),
        ast::Operator::Sub => Ok(format!("{l}.py_sub(&{r})?")),
        ast::Operator::Mult => Ok(format!("{l}.py_mul(&{r})?")),
        ast::Operator::Div => Ok(format!("{l}.py_div(&{r})?")),
        ast::Operator::FloorDiv => Ok(format!("{l}.py_floordiv(&{r})?")),
        ast::Operator::Mod => Ok(format!("{l}.py_rem(&{r})?")),
        ast::Operator::Pow => Ok(format!("py_pow(&{l}, &{r})?")),
        ast::Operator::BitOr => Ok(format!("py_bitor(&{l}, &{r})?")),
        ast::Operator::BitAnd => Ok(format!("py_bitand(&{l}, &{r})?")),
        ast::Operator::BitXor => Ok(format!("py_bitxor(&{l}, &{r})?")),
        ast::Operator::LShift => Ok(format!("py_lshift(&{l}, &{r})?")),
        ast::Operator::RShift => Ok(format!("py_rshift(&{l}, &{r})?")),
        ast::Operator::MatMult => Err(at(src, node, "оператор `@` не поддерживается")),
    }
}

fn stdlib_constant_expr(path: &str) -> Option<String> {
    match path {
        "aiogram.__version__" => Some("Val::Str(\"3.0.0-compat\".into())".into()),
        "logging.DEBUG" => Some("Val::Int(10)".into()),
        "logging.INFO" => Some("Val::Int(20)".into()),
        "logging.WARNING" | "logging.WARN" => Some("Val::Int(30)".into()),
        "logging.ERROR" => Some("Val::Int(40)".into()),
        "logging.CRITICAL" | "logging.FATAL" => Some("Val::Int(50)".into()),
        "re.IGNORECASE" | "re.I" => Some("Val::Int(2)".into()),
        "subprocess.PIPE" | "asyncio.subprocess.PIPE" => Some("Val::Int(-1)".into()),
        "subprocess.STDOUT" | "asyncio.subprocess.STDOUT" => Some("Val::Int(-2)".into()),
        "subprocess.DEVNULL" | "asyncio.subprocess.DEVNULL" => Some("Val::Int(-3)".into()),
        "re.MULTILINE" | "re.M" => Some("Val::Int(8)".into()),
        "re.DOTALL" | "re.S" => Some("Val::Int(16)".into()),
        "re.UNICODE" | "re.U" => Some("Val::Int(32)".into()),
        "re.VERBOSE" | "re.X" => Some("Val::Int(64)".into()),
        "re.ASCII" | "re.A" => Some("Val::Int(256)".into()),
        "math.pi" => Some("Val::Float(std::f64::consts::PI)".into()),
        "math.e" => Some("Val::Float(std::f64::consts::E)".into()),
        "math.tau" => Some("Val::Float(std::f64::consts::TAU)".into()),
        "math.inf" => Some("Val::Float(f64::INFINITY)".into()),
        "math.nan" => Some("Val::Float(f64::NAN)".into()),
        "string.ascii_lowercase" => {
            Some("Val::Str(\"abcdefghijklmnopqrstuvwxyz\".to_owned())".into())
        }
        "string.ascii_uppercase" => {
            Some("Val::Str(\"ABCDEFGHIJKLMNOPQRSTUVWXYZ\".to_owned())".into())
        }
        "string.ascii_letters" => Some(
            "Val::Str(\"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ\".to_owned())".into(),
        ),
        "string.digits" => Some("Val::Str(\"0123456789\".to_owned())".into()),
        "string.hexdigits" => Some("Val::Str(\"0123456789abcdefABCDEF\".to_owned())".into()),
        "string.octdigits" => Some("Val::Str(\"01234567\".to_owned())".into()),
        "string.punctuation" => Some(format!(
            "Val::Str({:?}.to_owned())",
            "!\"#$%&'()*+,-./:;<=>?@[\\]^_`{|}~"
        )),
        "string.whitespace" => Some("Val::Str(\" \\t\\n\\r\\x0b\\x0c\".to_owned())".into()),
        "os.sep" => Some("Val::Str(\"/\".to_owned())".into()),
        "os.linesep" => Some("Val::Str(\"\\n\".to_owned())".into()),
        "sys.maxsize" => Some("Val::Int(i64::MAX)".into()),
        "sys.platform" => Some("Val::Str(\"linux\".to_owned())".into()),
        "sys.version_info" => {
            Some("Val::List(vec![Val::Int(3), Val::Int(11), Val::Int(0)])".into())
        }
        "datetime.timezone.utc" => {
            Some("Val::obj(\"TimeZone\", vec![(\"offset\", Val::Float(0.0))])".into())
        }
        "PIL.Image.NEAREST" | "PIL.Image.Resampling.NEAREST" => Some("Val::Int(0)".into()),
        "PIL.Image.LANCZOS" | "PIL.Image.ANTIALIAS" | "PIL.Image.Resampling.LANCZOS" => {
            Some("Val::Int(1)".into())
        }
        "PIL.Image.BILINEAR" | "PIL.Image.Resampling.BILINEAR" => Some("Val::Int(2)".into()),
        "PIL.Image.BICUBIC" | "PIL.Image.Resampling.BICUBIC" => Some("Val::Int(3)".into()),
        "PIL.Image.FLIP_LEFT_RIGHT" | "PIL.Image.Transpose.FLIP_LEFT_RIGHT" => {
            Some("Val::Int(0)".into())
        }
        "PIL.Image.FLIP_TOP_BOTTOM" | "PIL.Image.Transpose.FLIP_TOP_BOTTOM" => {
            Some("Val::Int(1)".into())
        }
        "PIL.Image.ROTATE_90" | "PIL.Image.Transpose.ROTATE_90" => Some("Val::Int(2)".into()),
        "PIL.Image.ROTATE_180" | "PIL.Image.Transpose.ROTATE_180" => Some("Val::Int(3)".into()),
        "PIL.Image.ROTATE_270" | "PIL.Image.Transpose.ROTATE_270" => Some("Val::Int(4)".into()),
        "sqlite3.Row" | "aiosqlite.Row" => Some("Val::Str(\"sqlite3.Row\".to_owned())".into()),
        "cryptography.hazmat.primitives.serialization.Encoding.Raw" => {
            Some("Val::Str(\"Raw\".to_owned())".into())
        }
        "cryptography.hazmat.primitives.serialization.Encoding.PEM" => {
            Some("Val::Str(\"PEM\".to_owned())".into())
        }
        "cryptography.hazmat.primitives.serialization.Encoding.DER" => {
            Some("Val::Str(\"DER\".to_owned())".into())
        }
        "cryptography.hazmat.primitives.serialization.PrivateFormat.Raw" => {
            Some("Val::Str(\"Raw\".to_owned())".into())
        }
        "cryptography.hazmat.primitives.serialization.PrivateFormat.PKCS8" => {
            Some("Val::Str(\"PKCS8\".to_owned())".into())
        }
        "cryptography.hazmat.primitives.serialization.PublicFormat.Raw" => {
            Some("Val::Str(\"Raw\".to_owned())".into())
        }
        "cryptography.hazmat.primitives.serialization.PublicFormat.SubjectPublicKeyInfo" => {
            Some("Val::Str(\"SubjectPublicKeyInfo\".to_owned())".into())
        }
        "google.genai.types.HarmCategory.HARM_CATEGORY_HARASSMENT"
        | "google.generativeai.types.HarmCategory.HARM_CATEGORY_HARASSMENT" => {
            Some("Val::Str(\"HARM_CATEGORY_HARASSMENT\".to_owned())".into())
        }
        "google.genai.types.HarmCategory.HARM_CATEGORY_HATE_SPEECH"
        | "google.generativeai.types.HarmCategory.HARM_CATEGORY_HATE_SPEECH" => {
            Some("Val::Str(\"HARM_CATEGORY_HATE_SPEECH\".to_owned())".into())
        }
        "google.genai.types.HarmCategory.HARM_CATEGORY_SEXUALLY_EXPLICIT"
        | "google.generativeai.types.HarmCategory.HARM_CATEGORY_SEXUALLY_EXPLICIT" => {
            Some("Val::Str(\"HARM_CATEGORY_SEXUALLY_EXPLICIT\".to_owned())".into())
        }
        "google.genai.types.HarmCategory.HARM_CATEGORY_DANGEROUS_CONTENT"
        | "google.generativeai.types.HarmCategory.HARM_CATEGORY_DANGEROUS_CONTENT" => {
            Some("Val::Str(\"HARM_CATEGORY_DANGEROUS_CONTENT\".to_owned())".into())
        }
        "google.genai.types.HarmBlockThreshold.BLOCK_NONE"
        | "google.generativeai.types.HarmBlockThreshold.BLOCK_NONE" => {
            Some("Val::Str(\"BLOCK_NONE\".to_owned())".into())
        }
        "google.genai.types.HarmBlockThreshold.BLOCK_ONLY_HIGH"
        | "google.generativeai.types.HarmBlockThreshold.BLOCK_ONLY_HIGH" => {
            Some("Val::Str(\"BLOCK_ONLY_HIGH\".to_owned())".into())
        }
        "google.genai.types.HarmBlockThreshold.BLOCK_MEDIUM_AND_ABOVE"
        | "google.generativeai.types.HarmBlockThreshold.BLOCK_MEDIUM_AND_ABOVE" => {
            Some("Val::Str(\"BLOCK_MEDIUM_AND_ABOVE\".to_owned())".into())
        }
        "google.genai.types.HarmBlockThreshold.BLOCK_LOW_AND_ABOVE"
        | "google.generativeai.types.HarmBlockThreshold.BLOCK_LOW_AND_ABOVE" => {
            Some("Val::Str(\"BLOCK_LOW_AND_ABOVE\".to_owned())".into())
        }
        "numpy.pi" => Some("Val::Float(std::f64::consts::PI)".into()),
        "numpy.e" => Some("Val::Float(std::f64::consts::E)".into()),
        "numpy.inf" => Some("Val::Float(f64::INFINITY)".into()),
        "numpy.nan" => Some("Val::Float(f64::NAN)".into()),
        "numpy.float64" | "numpy.float32" | "numpy.float_" => {
            Some("Val::Str(\"float\".to_owned())".into())
        }
        "numpy.int64" | "numpy.int32" | "numpy.int16" | "numpy.uint8" | "numpy.int_" => {
            Some("Val::Str(\"int\".to_owned())".into())
        }
        _ => None,
    }
}

fn is_known_type_short(s: &str) -> bool {
    matches!(
        s,
        "PeerUser"
            | "PeerChat"
            | "PeerChannel"
            | "Message"
            | "User"
            | "Chat"
            | "Channel"
            | "Exception"
            | "BaseException"
            | "ValueError"
            | "TypeError"
            | "KeyError"
            | "IndexError"
            | "AttributeError"
            | "RuntimeError"
            | "OSError"
            | "IOError"
            | "InvalidSignature"
            | "InvalidToken"
            | "FileNotFoundError"
            | "UnicodeDecodeError"
            | "UnicodeEncodeError"
            | "ZeroDivisionError"
            | "TimeoutError"
            | "ClientError"
            | "RequestException"
            | "JSONDecodeError"
            | "Enum"
            | "IntEnum"
            | "StrEnum"
    )
}

impl<'a, 'b> FnEmitter<'a, 'b> {
    fn resolve_module_path(&self, e: &E) -> Option<String> {
        let parts = dotted_chain(e)?;
        let first = parts[0];
        if self.is_local_var(first) || self.is_self_ident(first) {
            return None;
        }
        if self.ctx.helper_class_names.contains(first)
            || self.ctx.top_globals.contains(first)
            || self.ctx.top_fns.contains(first)
        {
            return None;
        }
        resolve_canonical_path(e, &self.imports)
    }

    fn emit_expr(&mut self, expr: &E, depth: usize) -> Result<String, String> {
        let target = if let E::Call(c) = expr {
            c.func.as_ref()
        } else {
            expr
        };
        if matches!(target, E::Name(_) | E::Attribute(_))
            && let Some(canon) = self.resolve_module_path(target)
            && let Some(path) = tl_api::path(&canon)
        {
            if let Some(event) = path.strip_prefix("events.") {
                if matches!(
                    event,
                    "NewMessage"
                        | "MessageEdited"
                        | "MessageDeleted"
                        | "MessageRead"
                        | "UserUpdate"
                        | "ChatAction"
                        | "Raw"
                ) {
                    self.ctx.event_kinds.insert(event.to_owned());
                } else if matches!(expr, E::Call(_))
                    && !matches!(event, "register" | "StopPropagation")
                {
                    return Err(at(
                        self.ctx.src,
                        expr,
                        &format!("Нет адаптера события `{event}`"),
                    ));
                }
            } else if path.starts_with("functions.") || path.starts_with("types.") {
                let method = tl_api::request(&canon).unwrap_or(path);
                if tl_api::signature(method).is_none() && tl_schema::signature(method).is_some() {
                    self.ctx.schema_paths.insert(method.to_owned());
                }
            }
        }
        if depth > MAX_DEPTH {
            return Err(at(
                self.ctx.src,
                expr,
                "слишком глубокая вложенность выражения",
            ));
        }
        match expr {
            E::Constant(c) => emit_constant(&c.value, self.ctx.src, c),
            E::Await(a) => self.emit_expr(&a.value, depth + 1),
            E::Name(n) => self.emit_name(n.id.as_str()),
            E::Attribute(a) => self.emit_attr(a, depth + 1),
            E::Subscript(s) => self.emit_subscript(s, depth + 1),
            E::Call(c) => self.emit_call(c, depth + 1),
            E::BinOp(b) => {
                let l = self.fresh("l");
                let r = self.fresh("r");
                let lc = self.emit_expr(&b.left, depth + 1)?;
                let rc = self.emit_expr(&b.right, depth + 1)?;
                let op = emit_binop_expr(b.op, &l, &r, self.ctx.src, b)?;
                Ok(format!("{{ let {l} = {lc}; let {r} = {rc}; {op} }}"))
            }
            E::UnaryOp(u) => {
                let operand = self.emit_expr(&u.operand, depth + 1)?;
                match u.op {
                    ast::UnaryOp::Not => Ok(format!("Val::Bool(!({operand}).truthy())")),
                    ast::UnaryOp::USub => Ok(format!("({operand}).py_neg()?")),
                    ast::UnaryOp::UAdd => Ok(format!("py_pos({operand})?")),
                    ast::UnaryOp::Invert => Ok(format!("Val::Int(!({operand}).to_int()?)")),
                }
            }
            E::BoolOp(b) => self.emit_boolop(b, depth + 1),
            E::Compare(c) => self.emit_compare(c, depth + 1),
            E::IfExp(i) => {
                let test = self.emit_expr(&i.test, depth + 1)?;
                let body = self.emit_expr(&i.body, depth + 1)?;
                let orelse = self.emit_expr(&i.orelse, depth + 1)?;
                Ok(format!(
                    "if ({test}).truthy() {{ {body} }} else {{ {orelse} }}"
                ))
            }
            E::NamedExpr(n) => {
                let w = self.fresh("w");
                let val = self.emit_expr(&n.value, depth + 1)?;
                let assign =
                    self.emit_assign_target(&n.target, &format!("{w}.clone()"), depth + 1)?;
                Ok(format!("{{ let {w} = {val}; {assign} {w} }}"))
            }
            E::List(l) => self.emit_seq(&l.elts, false, depth + 1),
            E::Tuple(t) => self.emit_seq(&t.elts, false, depth + 1),
            E::Set(s) => self.emit_seq(&s.elts, true, depth + 1),
            E::Dict(d) => self.emit_dict(d, depth + 1),
            E::JoinedStr(js) => self.emit_joined_str(js, depth + 1),
            E::FormattedValue(fv) => self.emit_formatted_value(fv, depth + 1),
            E::ListComp(lc) => self.emit_comp(CompKind::List(&lc.elt), &lc.generators, depth + 1),
            E::SetComp(sc) => self.emit_comp(CompKind::Set(&sc.elt), &sc.generators, depth + 1),
            E::GeneratorExp(ge) => {
                self.emit_comp(CompKind::List(&ge.elt), &ge.generators, depth + 1)
            }
            E::DictComp(dc) => self.emit_comp(
                CompKind::Dict(&dc.key, &dc.value),
                &dc.generators,
                depth + 1,
            ),
            E::Lambda(l) => self.emit_lambda(l),
            E::Yield(y) => {
                if self.gen_mode == GenMode::None {
                    return Err(at(
                        self.ctx.src,
                        expr,
                        "генераторы `yield` не поддерживаются",
                    ));
                }
                let val = if let Some(v) = &y.value {
                    self.emit_expr(v, depth + 1)?
                } else {
                    "Val::None".to_owned()
                };
                Ok(format!(
                    "{{ let __yv = {val}; __yielded.push(__yv); Val::None }}"
                ))
            }
            E::YieldFrom(yf) => {
                if self.gen_mode == GenMode::None {
                    return Err(at(
                        self.ctx.src,
                        expr,
                        "генераторы `yield` не поддерживаются",
                    ));
                }
                let val = self.emit_expr(&yf.value, depth + 1)?;
                Ok(format!(
                    "{{ for __yv in __py_iter(rt, {val})? {{ __yielded.push(__yv); }} Val::None }}"
                ))
            }
            E::Starred(_) => Err(at(self.ctx.src, expr, "недопустимое использование `*`")),
            E::Slice(_) => Err(at(self.ctx.src, expr, "недопустимое использование среза")),
        }
    }

    fn emit_name(&mut self, name: &str) -> Result<String, String> {
        if self.class_bindings.contains(name) && !self.is_local_var(name) {
            return Ok(format!("rt.get_self({name:?})"));
        }
        if self.is_top_init && matches!(self.self_mode, SelfMode::Module) && name == "strings" {
            return Ok("rt.get_self(\"strings\")".into());
        }
        match name {
            "True" => return Ok("Val::Bool(true)".into()),
            "False" => return Ok("Val::Bool(false)".into()),
            "None" => return Ok("Val::None".into()),
            "__name__" => return Ok(format!("Val::Str({:?}.to_owned())", self.ctx.module_name)),
            _ => {}
        }
        if self.is_self_ident(name) {
            return match &self.self_mode {
                SelfMode::Instance { .. } => Ok("__self.clone()".into()),
                SelfMode::Module => Ok("Val::obj(\"Self\", vec![])".into()),
                _ => Ok("Val::None".into()),
            };
        }
        if self.globals_decl.contains(name) {
            return Ok(format!("rt.get_global({name:?})"));
        }
        if self.is_local_var(name) {
            return Ok(format!("{}.clone()", rust_ident("v_", name)));
        }
        if self.ctx.helper_class_names.contains(name) {
            return Ok(format!(
                "Val::Str({:?}.to_owned())",
                format!("__cls:{name}")
            ));
        }
        if self.ctx.top_globals.contains(name) {
            return Ok(format!("rt.get_global({name:?})"));
        }
        if self.ctx.top_fns.contains(name) {
            return Ok(format!(
                "Val::Str({:?}.to_owned())",
                format!("__pyfn:{name}")
            ));
        }
        if let Some(canon) = self.imports.get(name).cloned() {
            if canon == "emoji" {
                self.ctx
                    .ref_builtins
                    .insert("emoji.distinct_emoji_list".into());
                return Ok(r#"Val::obj("Module",vec![("distinct_emoji_list",Val::Str("__builtin:emoji.distinct_emoji_list".into()))])"#.into());
            }
            if let Some(c) = stdlib_constant_expr(&canon) {
                return Ok(c);
            }
            let short = canon.rsplit('.').next().unwrap_or(canon.as_str());
            if is_known_type_short(short) {
                self.ctx.ref_builtins.insert(short.to_owned());
                return Ok(format!("Val::Str({short:?}.to_owned())"));
            }
            self.ctx.ref_builtins.insert(canon.clone());
            return Ok(format!(
                "Val::Str({:?}.to_owned())",
                format!("__builtin:{canon}")
            ));
        }
        if KNOWN_BUILTINS.contains(&name) {
            self.ctx.ref_builtins.insert(name.to_owned());
            return Ok(format!("Val::Str({name:?}.to_owned())"));
        }
        if matches!(self.self_mode, SelfMode::Module) && matches!(name, "client" | "db") {
            return Ok(format!("rt.get_self({name:?})"));
        }
        if KNOWN_STDLIB_ROOTS.contains(&name) {
            return Ok(format!("Val::obj({:?}, vec![])", format!("mod:{name}")));
        }
        Ok(format!("rt.get_global({name:?})"))
    }

    fn emit_attr(&mut self, a: &ast::ExprAttribute, depth: usize) -> Result<String, String> {
        let attr = a.attr.as_str();
        if attr == "__name__"
            && let E::Call(c) = &*a.value
            && ident(&c.func) == Some("type")
            && c.args.len() == 1
        {
            return self.emit_expr(&a.value, depth + 1);
        }
        // self.<attr>
        if let Some(base) = ident(&a.value) {
            if self.is_self_ident(base) {
                return match &self.self_mode {
                    SelfMode::Module => {
                        if attr == "__class__" {
                            Ok(format!(
                                "Val::obj(\"type\", vec![(\"__name__\", Val::Str({:?}.to_owned()))])",
                                self.ctx.module_class_name
                            ))
                        } else if matches!(attr, "get" | "set")
                            && !self.ctx.class_methods.contains(attr)
                        {
                            Ok(format!(
                                "Val::obj(\"ModuleBinding\",vec![(\"name\",Val::Str({attr:?}.into()))])"
                            ))
                        } else if self.ctx.class_properties.contains(attr) {
                            let rfn = rust_ident("pym_", attr);
                            Ok(format!("{rfn}(rt, vec![], vec![])?"))
                        } else if self.ctx.class_methods.contains(attr) {
                            Ok(format!(
                                "Val::Str({:?}.to_owned())",
                                format!("__pym:{attr}")
                            ))
                        } else {
                            Ok(format!("rt.get_self({attr:?})"))
                        }
                    }
                    SelfMode::Instance { .. } => Ok(format!("__py_getattr(rt, __self, {attr:?})?")),
                    _ => Ok(format!("rt.get_self({attr:?})")),
                };
            }
            if base == self.ctx.module_class_name {
                if self.ctx.class_methods.contains(attr) {
                    return Ok(format!(
                        "Val::Str({:?}.to_owned())",
                        format!("__pym:{attr}")
                    ));
                }
                return Ok(format!("rt.get_self({attr:?})"));
            }
        }
        // Known module constant or dotted stdlib attribute
        if let Some(canon) = self.resolve_module_path(&E::Attribute(a.clone())) {
            if let Some(c) = stdlib_constant_expr(&canon) {
                return Ok(c);
            }
            let short = canon.rsplit('.').next().unwrap_or(&canon);
            if is_known_type_short(short) {
                self.ctx.ref_builtins.insert(short.to_owned());
                return Ok(format!("Val::Str({short:?}.to_owned())"));
            }
            self.ctx.ref_builtins.insert(canon.clone());
            return Ok(format!(
                "Val::Str({:?}.to_owned())",
                format!("__builtin:{canon}")
            ));
        }
        let v = self.fresh("obj");
        let base_rs = self.emit_expr(&a.value, depth)?;
        if ident(&a.value).is_some_and(|n| self.reply_vars.contains(n)) {
            return Ok(format!(
                r#"{{let {v}={base_rs}; __py_getattr(rt,&{v},{attr:?}).map_err(|e|if matches!({v},Val::None){{e.input("AttributeError","Отправьте команду в ответ на сообщение.")}}else{{e}})?}}"#
            ));
        }
        Ok(format!(
            "{{ let {v} = {base_rs}; __py_getattr(rt, &{v}, {attr:?})? }}"
        ))
    }

    fn emit_subscript(&mut self, s: &ast::ExprSubscript, depth: usize) -> Result<String, String> {
        if matches!(self.self_mode, SelfMode::Module) {
            if attr_eq(&s.value, "self", "strings") {
                let k = self.emit_expr(&s.slice, depth)?;
                let kv = self.fresh("k");
                return Ok(format!(
                    "{{ let {kv} = ({k}).to_str(); rt.get_string(&{kv}) }}"
                ));
            }
            if attr_eq(&s.value, "self", "config") {
                let k = self.emit_expr(&s.slice, depth)?;
                let kv = self.fresh("k");
                return Ok(format!(
                    "{{ let {kv} = ({k}).to_str(); rt.get_config(&{kv}) }}"
                ));
            }
        }
        let v = self.fresh("v");
        let base_rs = self.emit_expr(&s.value, depth)?;
        if let E::Slice(sl) = s.slice.as_ref() {
            let lo = match &sl.lower {
                Some(e) => format!("Some({})", self.emit_expr(e, depth)?),
                None => "None".into(),
            };
            let hi = match &sl.upper {
                Some(e) => format!("Some({})", self.emit_expr(e, depth)?),
                None => "None".into(),
            };
            let st = match &sl.step {
                Some(e) => format!("Some({})", self.emit_expr(e, depth)?),
                None => "None".into(),
            };
            let lvar = self.fresh("lo");
            let hvar = self.fresh("hi");
            let svar = self.fresh("st");
            return Ok(format!(
                "{{ let {v} = {base_rs}; let {lvar} = {lo}; let {hvar} = {hi}; let {svar} = {st}; py_slice(&{v}, {lvar}, {hvar}, {svar})? }}"
            ));
        }
        let kv = self.fresh("k");
        let k_rs = self.emit_expr(&s.slice, depth)?;
        if self.command_input(&s.value) {
            return Ok(format!(
                r#"{{let {v}={base_rs};let {kv}={k_rs};__py_getitem(rt,&{v},&{kv}).map_err(|e|e.input("IndexError","Недостаточно аргументов. Проверьте формат команды в .help."))?}}"#
            ));
        }
        Ok(format!(
            "{{ let {v} = {base_rs}; let {kv} = {k_rs}; __py_getitem(rt, &{v}, &{kv})? }}"
        ))
    }

    fn emit_call_args(
        &mut self,
        args: &[E],
        keywords: &[ast::Keyword],
        depth: usize,
    ) -> Result<(String, String, String), String> {
        let pos_var = self.fresh("pos");
        let kw_var = self.fresh("kw");
        let mut setup = String::new();
        let has_star = args.iter().any(|a| matches!(a, E::Starred(_)));
        if args.is_empty() {
            setup.push_str(&format!("let {pos_var}: Vec<Val> = Vec::new(); "));
        } else if !has_star {
            let mut items = Vec::with_capacity(args.len());
            for a in args {
                items.push(self.emit_expr(a, depth)?);
            }
            setup.push_str(&format!(
                "let {pos_var}: Vec<Val> = vec![{}]; ",
                items.join(", ")
            ));
        } else {
            setup.push_str(&format!("let mut {pos_var}: Vec<Val> = Vec::new(); "));
            for a in args {
                if let E::Starred(st) = a {
                    let sv = self.emit_expr(&st.value, depth)?;
                    let tv = self.fresh("st");
                    setup.push_str(&format!("let {tv} = {sv}; let __st_items = __py_iter(rt, {tv})?; {pos_var}.extend(__st_items); "));
                } else {
                    let av = self.emit_expr(a, depth)?;
                    setup.push_str(&format!("{pos_var}.push({av}); "));
                }
            }
        }
        let has_dstar = keywords.iter().any(|k| k.arg.is_none());
        if keywords.is_empty() {
            setup.push_str(&format!("let {kw_var}: Vec<(String, Val)> = Vec::new(); "));
        } else if !has_dstar {
            let mut items = Vec::with_capacity(keywords.len());
            for k in keywords {
                let kname = k.arg.as_deref().unwrap_or("");
                let kv = self.emit_expr(&k.value, depth)?;
                items.push(format!("({kname:?}.to_owned(), {kv})"));
            }
            setup.push_str(&format!(
                "let {kw_var}: Vec<(String, Val)> = vec![{}]; ",
                items.join(", ")
            ));
        } else {
            setup.push_str(&format!(
                "let mut {kw_var}: Vec<(String, Val)> = Vec::new(); "
            ));
            for k in keywords {
                if let Some(kname) = k.arg.as_deref() {
                    let kv = self.emit_expr(&k.value, depth)?;
                    setup.push_str(&format!("{kw_var}.push(({kname:?}.to_owned(), {kv})); "));
                } else {
                    let dv = self.fresh("dkw");
                    let de = self.emit_expr(&k.value, depth)?;
                    setup.push_str(&format!(
                        "let {dv} = {de}; for __dk in {dv}.to_iter()? {{ let __dv = {dv}.get_item(&__dk)?; {kw_var}.push((__dk.to_str(), __dv)); }} "
                    ));
                }
            }
        }
        Ok((setup, pos_var, kw_var))
    }

    fn command_input(&self, e: &E) -> bool {
        match e {
            E::Name(n) => self.input_vars.contains(n.id.as_str()),
            E::Subscript(s) => self.command_input(&s.value),
            E::Call(c) => {
                matches!(
                    self.resolve_module_path(&c.func).as_deref(),
                    Some("utils.get_args" | "utils.get_args_raw" | "utils.get_args_html")
                ) || matches!(c.func.as_ref(),E::Attribute(a) if matches!(a.attr.as_str(),"strip"|"split"|"rsplit"|"lower"|"upper") && self.command_input(&a.value))
            }
            _ => false,
        }
    }

    fn emit_call(&mut self, c: &ast::ExprCall, depth: usize) -> Result<String, String> {
        if ident(&c.func) == Some("int")
            && !self.is_local_var("int")
            && !self.ctx.top_fns.contains("int")
            && !self.imports.contains_key("int")
            && c.args.len() == 1
            && c.keywords.is_empty()
            && self.command_input(&c.args[0])
        {
            let arg = self.emit_expr(&c.args[0], depth + 1)?;
            return Ok(format!(
                r#"{{let value={arg};rt.call_builtin("int",vec![value],vec![]).map_err(|e|e.input("ValueError","Нужно указать целое число. Проверьте формат команды в .help."))?}}"#
            ));
        }
        if self
            .resolve_module_path(&c.func)
            .is_some_and(|p| matches!(p.as_str(), "loader.LibraryConfig" | "loader.ModuleConfig"))
        {
            let mut entries = Vec::new();
            extract_config_args(c, &self.imports, &self.ctx.config_constants, &mut entries);
            let mut values = Vec::new();
            for entry in entries {
                let val = self.emit_expr(entry.default_expr, depth + 1)?;
                values.push(format!("({:?}.to_owned(),{val})", entry.key));
            }
            return Ok(format!("Val::Dict(vec![{}])", values.join(",")));
        }
        // 1. Logger no-op: logger.info(...) / logging.warning(...)
        if let E::Attribute(a) = c.func.as_ref()
            && let Some(base) = ident(&a.value)
            && self.ctx.logger_names.contains(base)
            && !self.is_local_var(base)
            && matches!(
                a.attr.as_str(),
                "debug" | "info" | "warning" | "warn" | "error" | "exception" | "critical" | "log"
            )
        {
            return Ok("Val::None".into());
        }

        // 2. Short-circuiting any(genexp) / all(genexp) / next(genexp, default?)
        if let Some(bname) = ident(&c.func)
            && !self.is_local_var(bname)
            && c.keywords.is_empty()
        {
            if matches!(bname, "any" | "all")
                && c.args.len() == 1
                && let E::GeneratorExp(ge) = &c.args[0]
            {
                return self.emit_short_circuit_gen(bname == "any", &ge.elt, &ge.generators, depth);
            }
            if bname == "next"
                && (1..=2).contains(&c.args.len())
                && let E::GeneratorExp(ge) = &c.args[0]
            {
                let def = c.args.get(1);
                return self.emit_next_gen(&ge.elt, &ge.generators, def, depth);
            }
        }

        // The loader base and config have already been initialized by py_main.
        if self.skip_module_config
            && let E::Attribute(a) = c.func.as_ref()
            && a.attr.as_str() == "__init__"
            && let E::Call(sc) = a.value.as_ref()
            && ident(&sc.func) == Some("super")
            && sc.args.is_empty()
            && sc.keywords.is_empty()
        {
            let (setup, _, _) = self.emit_call_args(&c.args, &c.keywords, depth)?;
            return Ok(format!("{{ {setup} Val::None }}"));
        }
        // 3. super().method(...) inside helper class instance method!
        if let E::Attribute(a) = c.func.as_ref()
            && let E::Call(sc) = a.value.as_ref()
            && ident(&sc.func) == Some("super")
            && let SelfMode::Instance { class_name, .. } = self.self_mode.clone()
        {
            let mname = a.attr.as_str();
            let mro = self.ctx.mro(&class_name);
            let (setup, pos_var, kw_var) = self.emit_call_args(&c.args, &c.keywords, depth)?;
            for parent in mro.into_iter().skip(1) {
                if let Some(meta) = self.ctx.helper_classes_meta.get(&parent) {
                    if meta.methods.contains(mname) {
                        let rfn = rust_ident(&format!("pyc_{parent}_"), mname);
                        return Ok(format!(
                            "{{ {setup}{rfn}(rt, __self, {pos_var}, {kw_var})? }}"
                        ));
                    }
                    if meta.static_methods.contains(mname) {
                        let rfn = rust_ident(&format!("pycs_{parent}_"), mname);
                        return Ok(format!("{{ {setup}{rfn}(rt, {pos_var}, {kw_var})? }}"));
                    }
                }
            }
            return Ok("Val::None".into());
        }

        // 4. Module-class `self` special calls
        if matches!(self.self_mode, SelfMode::Module) {
            if let E::Attribute(a) = c.func.as_ref() {
                // self.strings.get(k, def?) / self.config.get(k, def?) / self.db.get/set / self._db.get/set
                if attr_eq(&a.value, "self", "strings") && a.attr.as_str() == "get" {
                    let (setup, pos_var, _kw_var) =
                        self.emit_call_args(&c.args, &c.keywords, depth)?;
                    return Ok(format!(
                        "{{ {setup}let __k = {pos_var}.first().map(Val::to_str).unwrap_or_default(); \
                         let __def = {pos_var}.get(1).cloned().unwrap_or(Val::None); \
                         if rt.strings.iter().any(|(sk, _)| sk == &__k) || (rt.lang == \"ru\" && rt.strings_ru.iter().any(|(sk, _)| sk == &__k)) {{ rt.get_string(&__k) }} else {{ __def }} }}"
                    ));
                }
                if attr_eq(&a.value, "self", "config") && a.attr.as_str() == "get" {
                    let (setup, pos_var, _kw_var) =
                        self.emit_call_args(&c.args, &c.keywords, depth)?;
                    return Ok(format!(
                        "{{ {setup}let __k = {pos_var}.first().map(Val::to_str).unwrap_or_default(); \
                         let __def = {pos_var}.get(1).cloned().unwrap_or(Val::None); \
                         let __v = rt.get_config(&__k); if matches!(__v, Val::None) {{ __def }} else {{ __v }} }}"
                    ));
                }
                if (attr_eq(&a.value, "self", "db") || attr_eq(&a.value, "self", "_db"))
                    && a.attr.as_str() == "get"
                {
                    let (setup, pos_var, _kw_var) =
                        self.emit_call_args(&c.args, &c.keywords, depth)?;
                    return Ok(format!(
                        "{{ {setup}let __ns = {pos_var}.first().map(Val::to_str).unwrap_or_default(); \
                         let __k = {pos_var}.get(1).map(Val::to_str).unwrap_or_default(); \
                         let __def = {pos_var}.get(2).cloned().unwrap_or(Val::None); \
                         rt.db_get(&__ns, &__k, __def)? }}"
                    ));
                }
                if (attr_eq(&a.value, "self", "db") || attr_eq(&a.value, "self", "_db"))
                    && a.attr.as_str() == "set"
                {
                    let (setup, pos_var, _kw_var) =
                        self.emit_call_args(&c.args, &c.keywords, depth)?;
                    return Ok(format!(
                        "{{ {setup}let __ns = {pos_var}.first().map(Val::to_str).unwrap_or_default(); \
                         let __k = {pos_var}.get(1).map(Val::to_str).unwrap_or_default(); \
                         let __v = {pos_var}.get(2).cloned().unwrap_or(Val::None); \
                         rt.db_set(&__ns, &__k, __v)?; Val::None }}"
                    ));
                }
                if ident(&a.value) == Some("self") {
                    let mname = a.attr.as_str();
                    if mname == "strings" {
                        let (setup, pos_var, _kw_var) =
                            self.emit_call_args(&c.args, &c.keywords, depth)?;
                        return Ok(format!(
                            "{{ {setup}let __k = {pos_var}.first().map(Val::to_str).unwrap_or_default(); rt.get_string(&__k) }}"
                        ));
                    }
                    if matches!(mname, "get" | "pointer") && !self.ctx.class_methods.contains(mname)
                    {
                        let mod_name = self.ctx.module_name.clone();
                        let (setup, pos_var, _kw_var) =
                            self.emit_call_args(&c.args, &c.keywords, depth)?;
                        return Ok(format!(
                            "{{ {setup}let __k = {pos_var}.first().map(Val::to_str).unwrap_or_default(); \
                             let __def = {pos_var}.get(1).cloned().unwrap_or(Val::None); \
                             rt.db_get({mod_name:?}, &__k, __def)? }}"
                        ));
                    }
                    if mname == "set" && !self.ctx.class_methods.contains(mname) {
                        let mod_name = self.ctx.module_name.clone();
                        let (setup, pos_var, _kw_var) =
                            self.emit_call_args(&c.args, &c.keywords, depth)?;
                        return Ok(format!(
                            "{{ {setup}let __k = {pos_var}.first().map(Val::to_str).unwrap_or_default(); \
                             let __v = {pos_var}.get(1).cloned().unwrap_or(Val::None); \
                             rt.db_set({mod_name:?}, &__k, __v)?; Val::None }}"
                        ));
                    }
                    if mname == "get_prefix" && !self.ctx.class_methods.contains(mname) {
                        return Ok("Val::Str(\".\".to_owned())".into());
                    }
                    if self.ctx.class_methods.contains(mname) {
                        let rfn = rust_ident("pym_", mname);
                        let (setup, pos_var, kw_var) =
                            self.emit_call_args(&c.args, &c.keywords, depth)?;
                        return Ok(format!("{{ {setup}{rfn}(rt, {pos_var}, {kw_var})? }}"));
                    }
                    if mname == "invoke" {
                        let (setup, pos, kw) = self.emit_call_args(&c.args, &c.keywords, depth)?;
                        return Ok(format!("{{ {setup} py_invoke_config(rt,{pos},{kw})? }}"));
                    }
                    if mname == "animate" {
                        let (setup, pos, kw) = self.emit_call_args(&c.args, &c.keywords, depth)?;
                        return Ok(format!(
                            "{{ {setup} rt.call_builtin(\"utils.animate\",{pos},{kw})? }}"
                        ));
                    }
                    if mname == "lookup" {
                        let (setup, pos_var, _) =
                            self.emit_call_args(&c.args, &c.keywords, depth)?;
                        return Ok(format!(
                            "{{ {setup} rt.lookup_module({pos_var}.first().map(Val::to_str).unwrap_or_default())? }}"
                        ));
                    }
                    if mname == "import_lib" {
                        let (setup, pos_var, kw_var) =
                            self.emit_call_args(&c.args, &c.keywords, depth)?;
                        return Ok(format!(
                            "{{ {setup} let f = rt.get_self(\"import_lib\"); if matches!(f,Val::None) {{ Err(PyErr::new(\"ImportError\", \"self.import_lib: external loader library unavailable\"))? }} else {{ __py_call_val(rt,f,{pos_var},{kw_var})? }} }}"
                        ));
                    }
                    let (setup, pos_var, kw_var) =
                        self.emit_call_args(&c.args, &c.keywords, depth)?;
                    return Ok(format!(
                        "{{ {setup}let __f = rt.get_self({mname:?}); __py_call_val(rt, __f, {pos_var}, {kw_var})? }}"
                    ));
                }
            }
        }

        // 5. Module-class static call `ModuleClass.method(...)`
        if let E::Attribute(a) = c.func.as_ref()
            && ident(&a.value) == Some(self.ctx.module_class_name.as_str())
            && self.ctx.class_methods.contains(a.attr.as_str())
        {
            let rfn = rust_ident("pym_", a.attr.as_str());
            let (setup, pos_var, kw_var) = self.emit_call_args(&c.args, &c.keywords, depth)?;
            return Ok(format!("{{ {setup}{rfn}(rt, {pos_var}, {kw_var})? }}"));
        }

        // 6. Dotted stdlib / Hikka module call (e.g. utils.answer, re.sub, aiohttp.ClientSession, os.path.exists)
        if let Some(canon) = self.resolve_module_path(&c.func) {
            let (setup, pos_var, kw_var) = self.emit_call_args(&c.args, &c.keywords, depth)?;
            return Ok(format!(
                "{{ {setup}py_call_builtin_ext(rt, {canon:?}, {pos_var}, {kw_var})? }}"
            ));
        }

        // 7. Bare function / builtin / class / local callable call `foo(...)`
        if let Some(name) = ident(&c.func) {
            // Local variable (including nested functions / lambdas / callbacks!)
            if self.is_local_var(name) && !self.is_self_ident(name) {
                let mut refresh = String::new();
                if let Some(ndef) = self.nested_defs.get(name).cloned() {
                    for cap in &ndef.captures {
                        let gkey = format!("__cap_{}_{cap}", ndef.id);
                        if self.is_self_ident(cap)
                            && matches!(self.self_mode, SelfMode::Instance { .. })
                        {
                            refresh.push_str(&format!("rt.set_global({gkey:?}, __self.clone()); "));
                        } else {
                            let vcap = rust_ident("v_", cap);
                            refresh.push_str(&format!("rt.set_global({gkey:?}, {vcap}.clone()); "));
                        }
                    }
                }
                let vfn = rust_ident("v_", name);
                let (setup, pos_var, kw_var) = self.emit_call_args(&c.args, &c.keywords, depth)?;
                return Ok(format!(
                    "{{ {setup}{refresh}__py_call_val(rt, {vfn}.clone(), {pos_var}, {kw_var})? }}"
                ));
            }
            // Helper class constructor `Foo(...)`
            if self.ctx.helper_class_names.contains(name) {
                let ctor = rust_ident("pynew_", name);
                let (setup, pos_var, kw_var) = self.emit_call_args(&c.args, &c.keywords, depth)?;
                return Ok(format!("{{ {setup}{ctor}(rt, {pos_var}, {kw_var})? }}"));
            }
            // Top-level helper function `pyfn_foo(...)`
            if self.ctx.top_fns.contains(name) {
                let rfn = rust_ident("pyfn_", name);
                let (setup, pos_var, kw_var) = self.emit_call_args(&c.args, &c.keywords, depth)?;
                return Ok(format!("{{ {setup}{rfn}(rt, {pos_var}, {kw_var})? }}"));
            }
            // Imported alias `from html import escape; escape(...)`
            if let Some(canon) = self.imports.get(name).cloned() {
                let (setup, pos_var, kw_var) = self.emit_call_args(&c.args, &c.keywords, depth)?;
                return Ok(format!(
                    "{{ {setup}py_call_builtin_ext(rt, {canon:?}, {pos_var}, {kw_var})? }}"
                ));
            }
            // Special higher-order / custom builtins
            if name == "isinstance" {
                let (setup, pos_var, _kw_var) = self.emit_call_args(&c.args, &c.keywords, depth)?;
                return Ok(format!(
                    "{{ {setup}let __o = {pos_var}.first().cloned().unwrap_or(Val::None); \
                     let __t = {pos_var}.get(1).cloned().unwrap_or(Val::None); \
                     __py_isinstance(rt, __o, __t)? }}"
                ));
            }
            if name == "str" && c.args.len() == 1 && c.keywords.is_empty() {
                let a = self.emit_expr(&c.args[0], depth)?;
                return Ok(format!(
                    "{{ let __sv = {a}; Val::Str(__py_str_val(rt, &__sv)?) }}"
                ));
            }
            if name == "map" && c.args.len() == 2 && c.keywords.is_empty() {
                let (setup, pos_var, _kw_var) = self.emit_call_args(&c.args, &c.keywords, depth)?;
                return Ok(format!("{{ {setup}py_map(rt, {pos_var})? }}"));
            }
            if name == "filter" && c.args.len() == 2 && c.keywords.is_empty() {
                let (setup, pos_var, _kw_var) = self.emit_call_args(&c.args, &c.keywords, depth)?;
                return Ok(format!("{{ {setup}py_filter(rt, {pos_var})? }}"));
            }
            if name == "sorted" && c.keywords.iter().any(|k| k.arg.as_deref() == Some("key")) {
                let (setup, pos_var, kw_var) = self.emit_call_args(&c.args, &c.keywords, depth)?;
                return Ok(format!(
                    "{{ {setup}py_sorted_key(rt, {pos_var}, {kw_var})? }}"
                ));
            }
            if matches!(name, "min" | "max")
                && c.keywords.iter().any(|k| k.arg.as_deref() == Some("key"))
            {
                let is_max = name == "max";
                let (setup, pos_var, kw_var) = self.emit_call_args(&c.args, &c.keywords, depth)?;
                return Ok(format!(
                    "{{ {setup}py_minmax_key(rt, {pos_var}, {kw_var}, {is_max})? }}"
                ));
            }
            if name == "setattr"
                && let [target, key, value] = c.args.as_slice()
                && c.keywords.is_empty()
            {
                let key_rs = self.emit_expr(key, depth + 1)?;
                let value_rs = self.emit_expr(value, depth + 1)?;
                let args = format!("let __key=({key_rs}).to_str(); let __value={value_rs};");
                if ident(target).is_some_and(|n| self.is_self_ident(n)) {
                    match self.self_mode {
                        SelfMode::Module => {
                            return Ok(format!(
                                "{{ {args} rt.set_self(&__key,__value); Val::None }}"
                            ));
                        }
                        SelfMode::Instance { .. } => {
                            return Ok(format!(
                                "{{ {args} __self.set_attr(&__key,__value); Val::None }}"
                            ));
                        }
                        _ => {}
                    }
                }
                let obj = self.fresh("setattr");
                let load = self.emit_expr(target, depth + 1)?;
                let wb = self.emit_writeback(target, &obj, depth + 1)?;
                return Ok(format!(
                    "{{ let mut {obj}={load}; {args} {obj}.set_attr(&__key,__value); {wb} Val::None }}"
                ));
            }
            if matches!(name, "getattr" | "hasattr")
                && c.args.first().and_then(ident) == Some("self")
                && matches!(self.self_mode, SelfMode::Module)
            {
                let (setup, pos_var, _kw_var) = self.emit_call_args(&c.args, &c.keywords, depth)?;
                if name == "hasattr" {
                    return Ok(format!(
                        "{{ {setup}let __a = {pos_var}.get(1).map(Val::to_str).unwrap_or_default(); Val::Bool(!matches!(rt.get_self(&__a), Val::None)) }}"
                    ));
                }
                return Ok(format!(
                    "{{ {setup}let __a = {pos_var}.get(1).map(Val::to_str).unwrap_or_default(); \
                     let __v = rt.get_self(&__a); if matches!(__v, Val::None) {{ {pos_var}.get(2).cloned().unwrap_or(Val::None) }} else {{ __v }} }}"
                ));
            }
            if name == "locals" && c.args.is_empty() && c.keywords.is_empty() {
                let mut items = String::from("{ let mut __loc = Vec::new(); ");
                for local in &self.locals {
                    if self.globals_decl.contains(local) {
                        continue;
                    }
                    let v = rust_ident("v_", local);
                    items.push_str(&format!(
                        "if !matches!({v}, Val::None) {{ __loc.push(({local:?}.to_owned(), {v}.clone())); }} "
                    ));
                }
                items.push_str("Val::Dict(__loc) }");
                return Ok(items);
            }
            if name == "globals" && c.args.is_empty() && c.keywords.is_empty() {
                return Ok("Val::Dict(rt.globals.clone())".into());
            }
            if name == "vars" && c.keywords.is_empty() {
                if c.args.is_empty() {
                    let mut items = String::from("{ let mut __loc = Vec::new(); ");
                    for local in &self.locals {
                        if self.globals_decl.contains(local) {
                            continue;
                        }
                        let v = rust_ident("v_", local);
                        items.push_str(&format!(
                            "if !matches!({v}, Val::None) {{ __loc.push(({local:?}.to_owned(), {v}.clone())); }} "
                        ));
                    }
                    items.push_str("Val::Dict(__loc) }");
                    return Ok(items);
                }
                if c.args.len() == 1 {
                    let obj = self.emit_expr(&c.args[0], depth)?;
                    return Ok(format!("Val::Dict(({obj}).fields().to_vec())"));
                }
            }
            if KNOWN_BUILTINS.contains(&name) {
                let (setup, pos_var, kw_var) = self.emit_call_args(&c.args, &c.keywords, depth)?;
                return Ok(format!(
                    "{{ {setup}py_call_builtin_ext(rt, {name:?}, {pos_var}, {kw_var})? }}"
                ));
            }
            if self.ctx.top_globals.contains(name) {
                let (setup, pos_var, kw_var) = self.emit_call_args(&c.args, &c.keywords, depth)?;
                return Ok(format!(
                    "{{ {setup}let __f = rt.get_global({name:?}); __py_call_val(rt, __f, {pos_var}, {kw_var})? }}"
                ));
            }
            return Err(at(
                self.ctx.src,
                c,
                &format!("неизвестная функция `{name}`"),
            ));
        }

        // 8. Method call `recv.method(...)`
        if let E::Attribute(a) = c.func.as_ref() {
            let mname = a.attr.as_str();
            let (setup, pos_var, kw_var) = self.emit_call_args(&c.args, &c.keywords, depth)?;

            // Builtin type classmethods: dict.fromkeys, str.maketrans, bytes.fromhex, int.from_bytes, float.fromhex
            if let Some(base) = ident(&a.value)
                && !self.is_local_var(base)
                && !self.ctx.top_globals.contains(base)
                && matches!(
                    (base, mname),
                    ("dict" | "OrderedDict", "fromkeys")
                        | ("str", "maketrans")
                        | ("bytes" | "bytearray", "fromhex")
                        | ("int", "from_bytes")
                        | ("float", "fromhex")
                )
            {
                let full = format!("{base}.{mname}");
                return Ok(format!(
                    "{{ {setup}py_call_builtin_ext(rt, {full:?}, {pos_var}, {kw_var})? }}"
                ));
            }

            // Special: list.sort(key=...)
            if mname == "sort" && c.keywords.iter().any(|k| k.arg.as_deref() == Some("key")) {
                if let Some(base) = ident(&a.value)
                    && self.is_local_var(base)
                    && !self.is_self_ident(base)
                {
                    let vbase = rust_ident("v_", base);
                    return Ok(format!(
                        "{{ {setup}let __sorted = py_sorted_key(rt, vec![{vbase}.clone()], {kw_var})?; {vbase} = __sorted; Val::None }}"
                    ));
                }
            }

            // Receiver is `self` in helper class instance method -> mutate `__self` directly!
            if let Some(base) = ident(&a.value)
                && self.is_self_ident(base)
                && matches!(self.self_mode, SelfMode::Instance { .. })
            {
                return Ok(format!(
                    "{{ {setup}__py_call_method(rt, __self, {mname:?}, {pos_var}, {kw_var})? }}"
                ));
            }

            // Receiver is local variable -> pass `&mut v_<base>` directly (supports mutating methods in place!)
            if let Some(base) = ident(&a.value)
                && self.is_local_var(base)
                && !self.is_self_ident(base)
            {
                let vbase = rust_ident("v_", base);
                return Ok(format!(
                    "{{ {setup}__py_call_method(rt, &mut {vbase}, {mname:?}, {pos_var}, {kw_var})? }}"
                ));
            }

            // General receiver expression (write back on mutating methods if place is assignable!)
            let rvar = self.fresh("recv");
            let res_var = self.fresh("mres");
            let recv_rs = self.emit_expr(&a.value, depth)?;
            let mutating =
                MUTATING_METHODS.contains(&mname) || self.is_helper_class_place(&a.value);
            let skip_wb = matches!(self.self_mode, SelfMode::Module)
                && matches!(
                    &*a.value,
                    E::Attribute(pa)
                        if ident(&pa.value) == Some("self")
                            && matches!(
                                pa.attr.as_str(),
                                "client" | "_client" | "db" | "_db" | "inline" | "strings" | "config"
                            )
                );
            if mutating
                && !skip_wb
                && matches!(&*a.value, E::Name(_) | E::Attribute(_) | E::Subscript(_))
            {
                let wb = self.emit_writeback(&a.value, &rvar, depth)?;
                if !wb.is_empty() {
                    return Ok(format!(
                        "{{ let mut {rvar} = {recv_rs}; {setup}let {res_var} = __py_call_method(rt, &mut {rvar}, {mname:?}, {pos_var}, {kw_var})?; {wb} {res_var} }}"
                    ));
                }
            }
            return Ok(format!(
                "{{ let mut {rvar} = {recv_rs}; {setup}__py_call_method(rt, &mut {rvar}, {mname:?}, {pos_var}, {kw_var})? }}"
            ));
        }

        // 9. Arbitrary callable expression `(expr)(...)`
        let fvar = self.fresh("fn");
        let fn_rs = self.emit_expr(&c.func, depth)?;
        let (setup, pos_var, kw_var) = self.emit_call_args(&c.args, &c.keywords, depth)?;
        Ok(format!(
            "{{ let {fvar} = {fn_rs}; {setup}__py_call_val(rt, {fvar}, {pos_var}, {kw_var})? }}"
        ))
    }

    fn is_helper_class_place(&self, _e: &E) -> bool {
        !self.ctx.helper_class_names.is_empty()
    }

    fn emit_boolop(&mut self, b: &ast::ExprBoolOp, depth: usize) -> Result<String, String> {
        let mut iter = b.values.iter().rev();
        let last = iter
            .next()
            .ok_or_else(|| at(self.ctx.src, b, "пустое логическое выражение"))?;
        let mut acc = self.emit_expr(last, depth)?;
        let is_or = b.op == ast::BoolOp::Or;
        for expr in iter {
            let v = self.fresh("b");
            let code = self.emit_expr(expr, depth)?;
            acc = if is_or {
                format!("{{ let {v} = {code}; if {v}.truthy() {{ {v} }} else {{ {acc} }} }}")
            } else {
                format!("{{ let {v} = {code}; if !{v}.truthy() {{ {v} }} else {{ {acc} }} }}")
            };
        }
        Ok(acc)
    }

    fn emit_compare(&mut self, c: &ast::ExprCompare, depth: usize) -> Result<String, String> {
        let emit_cmp_op = |op: ast::CmpOp, l: &str, r: &str| -> String {
            match op {
                ast::CmpOp::Eq => format!("__py_eq(rt, &{l}, &{r})?"),
                ast::CmpOp::NotEq => format!("!__py_eq(rt, &{l}, &{r})?"),
                ast::CmpOp::Lt => format!("{l}.py_cmp(&{r})?.is_lt()"),
                ast::CmpOp::LtE => format!("{l}.py_cmp(&{r})?.is_le()"),
                ast::CmpOp::Gt => format!("{l}.py_cmp(&{r})?.is_gt()"),
                ast::CmpOp::GtE => format!("{l}.py_cmp(&{r})?.is_ge()"),
                ast::CmpOp::In => format!("{r}.py_contains(&{l})"),
                ast::CmpOp::NotIn => format!("!{r}.py_contains(&{l})"),
                ast::CmpOp::Is => format!("py_is(&{l}, &{r})"),
                ast::CmpOp::IsNot => format!("!py_is(&{l}, &{r})"),
            }
        };
        if c.ops.len() == 1 && c.comparators.len() == 1 {
            let lv = self.fresh("cl");
            let rv = self.fresh("cr");
            let lc = self.emit_expr(&c.left, depth)?;
            let rc = self.emit_expr(&c.comparators[0], depth)?;
            let cmp = emit_cmp_op(c.ops[0], &lv, &rv);
            return Ok(format!(
                "Val::Bool({{ let {lv} = {lc}; let {rv} = {rc}; {cmp} }})"
            ));
        }
        let ok = self.fresh("ok");
        let prev = self.fresh("prev");
        let lc = self.emit_expr(&c.left, depth)?;
        let mut out = format!("Val::Bool({{ let mut {ok} = true; let mut {prev} = {lc}; ");
        for (op, comp) in c.ops.iter().zip(&c.comparators) {
            let next = self.fresh("next");
            let rc = self.emit_expr(comp, depth)?;
            let cmp = emit_cmp_op(*op, &prev, &next);
            out.push_str(&format!(
                "if {ok} {{ let {next} = {rc}; {ok} = {cmp}; {prev} = {next}; }} "
            ));
        }
        out.push_str(&format!("{ok} }})"));
        Ok(out)
    }

    fn emit_seq(&mut self, elts: &[E], dedup: bool, depth: usize) -> Result<String, String> {
        let has_star = elts.iter().any(|e| matches!(e, E::Starred(_)));
        if !has_star && !dedup {
            let mut items = Vec::with_capacity(elts.len());
            for e in elts {
                items.push(self.emit_expr(e, depth)?);
            }
            return Ok(format!("Val::List(vec![{}])", items.join(", ")));
        }
        let acc = self.fresh("seq");
        let mut out = format!("{{ let mut {acc}: Vec<Val> = Vec::new(); ");
        for e in elts {
            if let E::Starred(st) = e {
                let sv = self.emit_expr(&st.value, depth)?;
                let tv = self.fresh("st");
                if dedup {
                    out.push_str(&format!(
                        "let {tv} = {sv}; for __x in __py_iter(rt, {tv})? {{ if !{acc}.iter().any(|e| e.py_eq(&__x)) {{ {acc}.push(__x); }} }} "
                    ));
                } else {
                    out.push_str(&format!("let {tv} = {sv}; let __st_items = __py_iter(rt, {tv})?; {acc}.extend(__st_items); "));
                }
            } else {
                let ev = self.emit_expr(e, depth)?;
                if dedup {
                    out.push_str(&format!(
                        "let __x = {ev}; if !{acc}.iter().any(|e| e.py_eq(&__x)) {{ {acc}.push(__x); }} "
                    ));
                } else {
                    out.push_str(&format!("{acc}.push({ev}); "));
                }
            }
        }
        out.push_str(&format!("Val::List({acc}) }}"));
        Ok(out)
    }

    fn emit_dict(&mut self, d: &ast::ExprDict, depth: usize) -> Result<String, String> {
        let has_unpack = d.keys.iter().any(Option::is_none);
        if !has_unpack {
            let mut pairs = Vec::with_capacity(d.keys.len());
            for (k_opt, v) in d.keys.iter().zip(&d.values) {
                let k = self.emit_expr(k_opt.as_ref().unwrap(), depth)?;
                let vc = self.emit_expr(v, depth)?;
                pairs.push(format!("({k}, {vc})"));
            }
            return Ok(format!("Val::dict(vec![{}])", pairs.join(", ")));
        }
        let acc = self.fresh("pairs");
        let mut out = format!("{{ let mut {acc}: Vec<(Val, Val)> = Vec::new(); ");
        for (k_opt, v) in d.keys.iter().zip(&d.values) {
            if let Some(ke) = k_opt {
                let kc = self.emit_expr(ke, depth)?;
                let vc = self.emit_expr(v, depth)?;
                out.push_str(&format!("{acc}.push(({kc}, {vc})); "));
            } else {
                let uv = self.fresh("unpack");
                let vc = self.emit_expr(v, depth)?;
                out.push_str(&format!(
                    "let {uv} = {vc}; for __uk in {uv}.to_iter()? {{ let __uv = {uv}.get_item(&__uk)?; {acc}.push((__uk, __uv)); }} "
                ));
            }
        }
        out.push_str(&format!("Val::dict({acc}) }}"));
        Ok(out)
    }

    fn emit_joined_str(&mut self, js: &ast::ExprJoinedStr, depth: usize) -> Result<String, String> {
        let s = self.fresh("fs");
        let mut out = format!("Val::Str({{ let mut {s} = String::new(); ");
        for part in &js.values {
            match part {
                E::Constant(c) if matches!(&c.value, C::Str(_)) => {
                    if let C::Str(lit) = &c.value {
                        out.push_str(&format!("{s}.push_str({lit:?}); "));
                    }
                }
                E::FormattedValue(fv) => {
                    let piece = self.emit_formatted_piece(fv, depth)?;
                    out.push_str(&format!("{s}.push_str(&({piece})); "));
                }
                other => {
                    let ev = self.emit_expr(other, depth)?;
                    out.push_str(&format!("{s}.push_str(&({ev}).to_str()); "));
                }
            }
        }
        out.push_str(&format!("{s} }})"));
        Ok(out)
    }

    fn emit_formatted_value(
        &mut self,
        fv: &ast::ExprFormattedValue,
        depth: usize,
    ) -> Result<String, String> {
        let piece = self.emit_formatted_piece(fv, depth)?;
        Ok(format!("Val::Str({piece})"))
    }

    fn emit_formatted_piece(
        &mut self,
        fv: &ast::ExprFormattedValue,
        depth: usize,
    ) -> Result<String, String> {
        let vv = self.fresh("fv");
        let val_rs = self.emit_expr(&fv.value, depth)?;
        let conv_rs = match fv.conversion {
            ast::ConversionFlag::Repr | ast::ConversionFlag::Ascii => {
                let rv = self.fresh("rv");
                format!(
                    "let {rv} = {val_rs}; let {vv} = py_call_builtin_ext(rt, \"repr\", vec![{rv}], vec![])?; "
                )
            }
            ast::ConversionFlag::None | ast::ConversionFlag::Str => {
                format!("let {vv} = {val_rs}; ")
            }
        };
        if let Some(spec_expr) = &fv.format_spec {
            let sv = self.fresh("spec");
            let spec_rs = self.emit_expr(spec_expr, depth)?;
            Ok(format!(
                "{{ {conv_rs}let {sv} = ({spec_rs}).to_str(); Val::format_str(&format!(\"{{{{:{{}}}}}}\", {sv}), &[{vv}], &[]) }}"
            ))
        } else {
            Ok(format!("{{ {conv_rs}__py_str_val(rt, &{vv})? }}"))
        }
    }

    fn emit_comp(
        &mut self,
        kind: CompKind<'_>,
        gens: &[ast::Comprehension],
        depth: usize,
    ) -> Result<String, String> {
        let acc = self.fresh("comp");
        let saved_locals = self.locals.clone();
        let body = self.emit_comp_loops(gens, 0, &acc, kind, depth)?;
        self.locals = saved_locals;
        match kind {
            CompKind::List(_) | CompKind::Set(_) => Ok(format!(
                "{{ let mut {acc}: Vec<Val> = Vec::new(); {body} Val::List({acc}) }}"
            )),
            CompKind::Dict(_, _) => Ok(format!(
                "{{ let mut {acc}: Vec<(Val, Val)> = Vec::new(); {body} Val::dict({acc}) }}"
            )),
        }
    }

    fn emit_comp_loops(
        &mut self,
        gens: &[ast::Comprehension],
        idx: usize,
        acc: &str,
        kind: CompKind<'_>,
        depth: usize,
    ) -> Result<String, String> {
        if idx >= gens.len() {
            return match kind {
                CompKind::List(elt) => {
                    let e = self.emit_expr(elt, depth)?;
                    Ok(format!("{acc}.push({e}); "))
                }
                CompKind::Set(elt) => {
                    let e = self.emit_expr(elt, depth)?;
                    let sv = self.fresh("se");
                    Ok(format!(
                        "let {sv} = {e}; if !{acc}.iter().any(|x| x.py_eq(&{sv})) {{ {acc}.push({sv}); }} "
                    ))
                }
                CompKind::Dict(k, v) => {
                    let kc = self.emit_expr(k, depth)?;
                    let vc = self.emit_expr(v, depth)?;
                    Ok(format!("{acc}.push(({kc}, {vc})); "))
                }
            };
        }
        let g = &gens[idx];
        let iter_rs = self.emit_loop_iter(&g.iter, depth)?;
        let src_var = self.fresh("csrc");
        let item_var = self.fresh("ci");
        let mut target_names = BTreeSet::new();
        collect_target_names(&g.target, &mut target_names);
        let mut decls = String::new();
        for name in &target_names {
            self.locals.insert(name.clone());
            decls.push_str(&format!(
                "let mut {}: Val = Val::None; ",
                rust_ident("v_", name)
            ));
        }
        let unpack = self.emit_assign_target(&g.target, &item_var, depth)?;
        let mut inner = self.emit_comp_loops(gens, idx + 1, acc, kind, depth)?;
        for cond in g.ifs.iter().rev() {
            let c_rs = self.emit_expr(cond, depth)?;
            inner = format!("if ({c_rs}).truthy() {{ {inner} }} ");
        }
        Ok(format!(
            "let {src_var} = {iter_rs}; for {item_var} in {src_var} {{ {decls}{unpack}{inner} }} "
        ))
    }

    fn emit_short_circuit_gen(
        &mut self,
        is_any: bool,
        elt: &E,
        gens: &[ast::Comprehension],
        depth: usize,
    ) -> Result<String, String> {
        let res = self.fresh("sc");
        let lbl = self.fresh("lbl").replace("__", "'");
        let init = !is_any;
        let saved_locals = self.locals.clone();
        let body = self.emit_sc_loops(gens, 0, elt, is_any, &res, &lbl, depth)?;
        self.locals = saved_locals;
        Ok(format!(
            "Val::Bool({{ let mut {res} = {init}; {lbl}: loop {{ {body} break; }} {res} }})"
        ))
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_sc_loops(
        &mut self,
        gens: &[ast::Comprehension],
        idx: usize,
        elt: &E,
        is_any: bool,
        res: &str,
        lbl: &str,
        depth: usize,
    ) -> Result<String, String> {
        if idx >= gens.len() {
            let e = self.emit_expr(elt, depth)?;
            return Ok(if is_any {
                format!("if ({e}).truthy() {{ {res} = true; break {lbl}; }} ")
            } else {
                format!("if !({e}).truthy() {{ {res} = false; break {lbl}; }} ")
            });
        }
        let g = &gens[idx];
        let iter_rs = self.emit_loop_iter(&g.iter, depth)?;
        let src_var = self.fresh("gsrc");
        let item_var = self.fresh("gi");
        let mut target_names = BTreeSet::new();
        collect_target_names(&g.target, &mut target_names);
        let mut decls = String::new();
        for name in &target_names {
            self.locals.insert(name.clone());
            decls.push_str(&format!(
                "let mut {}: Val = Val::None; ",
                rust_ident("v_", name)
            ));
        }
        let unpack = self.emit_assign_target(&g.target, &item_var, depth)?;
        let mut inner = self.emit_sc_loops(gens, idx + 1, elt, is_any, res, lbl, depth)?;
        for cond in g.ifs.iter().rev() {
            let c_rs = self.emit_expr(cond, depth)?;
            inner = format!("if ({c_rs}).truthy() {{ {inner} }} ");
        }
        Ok(format!(
            "let {src_var} = {iter_rs}; for {item_var} in {src_var} {{ {decls}{unpack}{inner} }} "
        ))
    }

    fn emit_next_gen(
        &mut self,
        elt: &E,
        gens: &[ast::Comprehension],
        default: Option<&E>,
        depth: usize,
    ) -> Result<String, String> {
        let res = self.fresh("nxt");
        let lbl = self.fresh("nlbl").replace("__", "'");
        let saved_locals = self.locals.clone();
        let body = self.emit_next_loops(gens, 0, elt, &res, &lbl, depth)?;
        self.locals = saved_locals;
        let fallback = if let Some(d) = default {
            self.emit_expr(d, depth)?
        } else {
            "return Err(PyErr::new(\"StopIteration\", \"\"))".into()
        };
        Ok(format!(
            "{{ let mut {res}: Option<Val> = None; {lbl}: loop {{ {body} break; }} match {res} {{ Some(__v) => __v, None => {fallback} }} }}"
        ))
    }

    fn emit_next_loops(
        &mut self,
        gens: &[ast::Comprehension],
        idx: usize,
        elt: &E,
        res: &str,
        lbl: &str,
        depth: usize,
    ) -> Result<String, String> {
        if idx >= gens.len() {
            let e = self.emit_expr(elt, depth)?;
            return Ok(format!("{res} = Some({e}); break {lbl}; "));
        }
        let g = &gens[idx];
        let iter_rs = self.emit_loop_iter(&g.iter, depth)?;
        let src_var = self.fresh("nsrc");
        let item_var = self.fresh("ni");
        let mut target_names = BTreeSet::new();
        collect_target_names(&g.target, &mut target_names);
        let mut decls = String::new();
        for name in &target_names {
            self.locals.insert(name.clone());
            decls.push_str(&format!(
                "let mut {}: Val = Val::None; ",
                rust_ident("v_", name)
            ));
        }
        let unpack = self.emit_assign_target(&g.target, &item_var, depth)?;
        let mut inner = self.emit_next_loops(gens, idx + 1, elt, res, lbl, depth)?;
        for cond in g.ifs.iter().rev() {
            let c_rs = self.emit_expr(cond, depth)?;
            inner = format!("if ({c_rs}).truthy() {{ {inner} }} ");
        }
        Ok(format!(
            "let {src_var} = {iter_rs}; for {item_var} in {src_var} {{ {decls}{unpack}{inner} }} "
        ))
    }

    fn emit_lambda(&mut self, l: &ast::ExprLambda) -> Result<String, String> {
        let nested_id = self.ctx.nested_fns.len();
        self.ctx.nested_fns.push(NestedFn {
            id: nested_id,
            code: String::new(),
        });

        let mut refs = BTreeSet::new();
        collect_free_names_in_expr(&l.body, &mut refs);
        let mut params = BTreeSet::new();
        for a in l
            .args
            .posonlyargs
            .iter()
            .chain(&l.args.args)
            .chain(&l.args.kwonlyargs)
        {
            params.insert(a.def.arg.as_str().to_owned());
        }
        if let Some(va) = &l.args.vararg {
            params.insert(va.arg.as_str().to_owned());
        }
        if let Some(ka) = &l.args.kwarg {
            params.insert(ka.arg.as_str().to_owned());
        }

        let mut captures = Vec::new();
        let mut capture_instance_self: Option<String> = None;
        for name in refs {
            if params.contains(&name) {
                continue;
            }
            if let SelfMode::Instance { self_param, .. } = &self.self_mode
                && name == *self_param
            {
                capture_instance_self = Some(name.clone());
                captures.push(name);
                continue;
            }
            if self.is_local_var(&name) && !self.is_self_ident(&name) {
                captures.push(name);
            }
        }

        // Synthesize a temporary StmtFunctionDef returning l.body
        let ret_stmt = S::Return(ast::StmtReturn {
            range: l.range,
            value: Some(l.body.clone()),
        });
        let synth = ast::StmtFunctionDef {
            range: l.range,
            name: ast::Identifier::new(format!("__lambda_{nested_id}")),
            args: l.args.clone(),
            body: vec![ret_stmt],
            decorator_list: vec![],
            returns: None,
            type_comment: None,
            type_params: vec![],
        };
        let nested_fn_name = format!("__nested_{nested_id}");
        let nested_self_mode = match &self.self_mode {
            SelfMode::Module => SelfMode::Module,
            _ => SelfMode::None,
        };
        let code = emit_function(
            self.ctx,
            &nested_fn_name,
            &FnRef::Sync(&synth),
            nested_self_mode,
            Some(NestedCaptureSpec {
                nested_id,
                captures: &captures,
                self_fn_name: None,
            }),
        )?;
        self.ctx.nested_fns[nested_id].code = code;

        if captures.is_empty() {
            return Ok(format!(
                "Val::Str({:?}.to_owned())",
                format!("__fn:{nested_id}")
            ));
        }
        let mut out = String::from("{ ");
        for cap in &captures {
            let gkey = format!("__cap_{nested_id}_{cap}");
            if capture_instance_self.as_deref() == Some(cap.as_str()) {
                out.push_str(&format!("rt.set_global({gkey:?}, __self.clone()); "));
            } else {
                let vcap = rust_ident("v_", cap);
                out.push_str(&format!("rt.set_global({gkey:?}, {vcap}.clone()); "));
            }
        }
        out.push_str(&format!(
            "Val::Str({:?}.to_owned()) }}",
            format!("__fn:{nested_id}")
        ));
        Ok(out)
    }
}

#[derive(Clone, Copy)]
enum CompKind<'a> {
    List(&'a E),
    Set(&'a E),
    Dict(&'a E, &'a E),
}

// ============================================================================
// Compact Runtime Adapter Helpers Emitted into Generated Module
// ============================================================================

const RUNTIME_HELPERS: &str = r#"enum Ctrl {
    Next,
    Break,
    Continue,
    Return(Val),
}

fn py_invoke_config(rt:&mut Rt,pos:Vec<Val>,kw:Vec<(String,Val)>)->PyRes<Val>{
    let command=pos.first().or_else(||kw.iter().find(|(k,_)|k=="command").map(|(_,v)|v)).map(Val::to_str).unwrap_or_default();
    let args=pos.get(1).or_else(||kw.iter().find(|(k,_)|k=="args").map(|(_,v)|v)).map(Val::to_str).unwrap_or_default();
    let name=rt.get_self("name").to_str();
    let own=|s:&str| s.trim().trim_end_matches("Mod").eq_ignore_ascii_case(name.trim().trim_end_matches("Mod"));
    match command.trim_start_matches('.') {
        "config"|"cfg" if args.trim().is_empty()||own(&args)=>{
            rt.rpc(Val::Dict(vec![("op".into(),Val::Str("open_config".into()))]))?;
            Ok(Val::None)
        }
        "fconfig"|"fcfg"=>{
            let (target,rest)=args.split_once(char::is_whitespace).ok_or_else(||PyErr::new("ValueError","missing option"))?;
            let (key,value)=rest.trim_start().split_once(char::is_whitespace).ok_or_else(||PyErr::new("ValueError","missing value"))?;
            if !own(target)||!rt.config_defaults.iter().any(|(k,_)|k==key){return Err(PyErr::new("PermissionError","unknown local option"));}
            rt.set_config(key,Val::Str(value.trim().to_owned()))?;
            Ok(Val::None)
        }
        _=>Err(PyErr::new("NotImplementedError","only local config commands are supported by invoke")),
    }
}

fn py_err_val(e: &PyErr) -> Val {
    let args=if e.msg.is_empty(){vec![]}else{vec![Val::Str(e.msg.clone())]};
    Val::obj(&e.kind,vec![("args",Val::List(args)),("__error_text",Val::Str(e.msg.clone()))])
}

fn py_err_matches(e: &PyErr, names: &[&str]) -> bool {
    for &name in names {
        if matches!(name, "Exception" | "BaseException") {
            return true;
        }
        if e.kind == name {
            return true;
        }
        match name {
            "OSError" | "IOError" => {
                if matches!(e.kind.as_str(), "FileNotFoundError" | "PermissionError" | "OSError" | "IOError") {
                    return true;
                }
            }
            "LookupError" => {
                if matches!(e.kind.as_str(), "KeyError" | "IndexError") {
                    return true;
                }
            }
            "ValueError" => {
                if matches!(e.kind.as_str(), "UnicodeDecodeError" | "UnicodeEncodeError" | "UnicodeError" | "JSONDecodeError") {
                    return true;
                }
            }
            "ArithmeticError" => {
                if matches!(e.kind.as_str(), "ZeroDivisionError" | "OverflowError") {
                    return true;
                }
            }
            "TimeoutError" if e.kind == "RuntimeError" => {
                let lower = e.msg.to_ascii_lowercase();
                if lower.contains("timeout") || lower.contains("timed out") {
                    return true;
                }
            }
            "ClientError" | "RequestException" if e.kind == "RuntimeError" => {
                let s = &e.msg;
                if s.contains("ClientError") || s.contains("RequestException") || s.contains("http") || s.contains("HTTP") {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

fn py_opt_int(v: Option<Val>) -> PyRes<Option<i64>> {
    match v {
        None | Some(Val::None) => Ok(None),
        Some(other) => Ok(Some(other.to_int()?)),
    }
}

fn py_slice(v: &Val, a: Option<Val>, b: Option<Val>, c: Option<Val>) -> PyRes<Val> {
    v.slice(py_opt_int(a)?, py_opt_int(b)?, py_opt_int(c)?)
}

fn py_set_slice(v: &mut Val, a: Option<Val>, b: Option<Val>, c: Option<Val>, items: Vec<Val>) -> PyRes<()> {
    v.set_slice(py_opt_int(a)?, py_opt_int(b)?, py_opt_int(c)?, items)
}

fn py_is(a: &Val, b: &Val) -> bool {
    match (a, b) {
        (Val::None, Val::None) => true,
        (Val::None, _) | (_, Val::None) => false,
        (Val::Bool(x), Val::Bool(y)) => x == y,
        (Val::Bool(_), _) | (_, Val::Bool(_)) => false,
        _ => a.py_eq(b),
    }
}

fn py_pos(v: Val) -> PyRes<Val> {
    match v {
        Val::Bool(b) => Ok(Val::Int(if b { 1 } else { 0 })),
        Val::Int(_) | Val::Float(_) => Ok(v),
        _ => Err(PyErr::new("TypeError", "bad operand type for unary +")),
    }
}

fn py_pow(a: &Val, b: &Val) -> PyRes<Val> {
    match (a, b) {
        (Val::Int(x), Val::Int(y)) if *y >= 0 => {
            if let Ok(exp) = u32::try_from(*y) {
                if let Some(res) = x.checked_pow(exp) {
                    return Ok(Val::Int(res));
                }
            }
            match *x {
                0 | 1 => Ok(Val::Int(*x)),
                -1 => Ok(Val::Int(if *y % 2 == 0 { 1 } else { -1 })),
                _ => Err(PyErr::new("OverflowError", "integer power out of range")),
            }
        }
        _ => {
            let (x, y) = (a.to_float()?, b.to_float()?);
            if x == 0.0 && y < 0.0 {
                return Err(PyErr::new("ZeroDivisionError", "zero cannot be raised to a negative power"));
            }
            Ok(Val::Float(x.powf(y)))
        }
    }
}

fn py_bitor(a: &Val, b: &Val) -> PyRes<Val> {
    if matches!(a, Val::Int(_) | Val::Bool(_)) && matches!(b, Val::Int(_) | Val::Bool(_)) {
        return Ok(Val::Int(a.to_int()? | b.to_int()?));
    }
    let mut pairs = Vec::new();
    for k in a.to_iter()? {
        let v = a.get_item(&k)?;
        pairs.push((k, v));
    }
    for k in b.to_iter()? {
        let v = b.get_item(&k)?;
        pairs.push((k, v));
    }
    Ok(Val::dict(pairs))
}

fn py_bitand(a: &Val, b: &Val) -> PyRes<Val> {
    Ok(Val::Int(a.to_int()? & b.to_int()?))
}

fn py_bitxor(a: &Val, b: &Val) -> PyRes<Val> {
    Ok(Val::Int(a.to_int()? ^ b.to_int()?))
}

fn py_lshift(a: &Val, b: &Val) -> PyRes<Val> {
    let shift = b.to_int()?;
    if shift < 0 {
        return Err(PyErr::new("ValueError", "negative shift count"));
    }
    let n = a.to_int()?;
    if n == 0 { return Ok(Val::Int(0)); }
    if shift >= 64 || ((n << shift) >> shift) != n {
        return Err(PyErr::new("OverflowError", "left shift out of range"));
    }
    Ok(Val::Int(n << shift))
}

fn py_rshift(a: &Val, b: &Val) -> PyRes<Val> {
    let shift = b.to_int()?;
    if shift < 0 {
        return Err(PyErr::new("ValueError", "negative shift count"));
    }
    Ok(Val::Int(a.to_int()? >> shift.min(63)))
}

fn py_map(rt: &mut Rt, pos: Vec<Val>) -> PyRes<Val> {
    let mut it = pos.into_iter();
    let func = it.next().ok_or_else(|| PyErr::new("TypeError", "map() missing func"))?;
    let seq = it.next().ok_or_else(|| PyErr::new("TypeError", "map() missing iterable"))?;
    let mut out = Vec::new();
    for item in __py_iter(rt, seq)? {
        out.push(__py_call_val(rt, func.clone(), vec![item], vec![])?);
    }
    Ok(Val::List(out))
}

fn py_filter(rt: &mut Rt, pos: Vec<Val>) -> PyRes<Val> {
    let mut it = pos.into_iter();
    let func = it.next().ok_or_else(|| PyErr::new("TypeError", "filter() missing func"))?;
    let seq = it.next().ok_or_else(|| PyErr::new("TypeError", "filter() missing iterable"))?;
    let mut out = Vec::new();
    for item in __py_iter(rt, seq)? {
        let keep = if matches!(func, Val::None) {
            item.truthy()
        } else {
            __py_call_val(rt, func.clone(), vec![item.clone()], vec![])?.truthy()
        };
        if keep {
            out.push(item);
        }
    }
    Ok(Val::List(out))
}

fn py_sorted_key(rt: &mut Rt, pos: Vec<Val>, kw: Vec<(String, Val)>) -> PyRes<Val> {
    let seq = pos.into_iter().next().ok_or_else(|| PyErr::new("TypeError", "sorted() missing iterable"))?;
    let key_fn = kw.iter().rev().find(|(k, _)| k == "key").map(|(_, v)| v.clone());
    let reverse = kw.iter().rev().find(|(k, _)| k == "reverse").is_some_and(|(_, v)| v.truthy());
    let items = __py_iter(rt, seq)?;
    let mut keyed = Vec::with_capacity(items.len());
    for item in items {
        let k = match &key_fn {
            Some(f) if !matches!(f, Val::None) => __py_call_val(rt, f.clone(), vec![item.clone()], vec![])?,
            _ => item.clone(),
        };
        keyed.push((k, item));
    }
    let mut error = None;
    keyed.sort_by(|a, b| match a.0.py_cmp(&b.0) {
        Ok(ord) if reverse => ord.reverse(),
        Ok(ord) => ord,
        Err(e) => { error = Some(e); std::cmp::Ordering::Equal }
    });
    if let Some(e) = error { return Err(e); }
    Ok(Val::List(keyed.into_iter().map(|(_, v)| v).collect()))
}

fn py_minmax_key(rt: &mut Rt, pos: Vec<Val>, kw: Vec<(String, Val)>, is_max: bool) -> PyRes<Val> {
    let items = if pos.len() == 1 {
        __py_iter(rt, pos.into_iter().next().unwrap())?
    } else {
        pos
    };
    let default = kw.iter().rev().find(|(k, _)| k == "default").map(|(_, v)| v.clone());
    let key_fn = kw.iter().rev().find(|(k, _)| k == "key").map(|(_, v)| v.clone());
    if items.is_empty() {
        if let Some(d) = default {
            return Ok(d);
        }
        return Err(PyErr::new("ValueError", "empty sequence"));
    }
    let mut iter = items.into_iter();
    let mut best_val = iter.next().unwrap();
    let mut best_key = match &key_fn {
        Some(f) if !matches!(f, Val::None) => __py_call_val(rt, f.clone(), vec![best_val.clone()], vec![])?,
        _ => best_val.clone(),
    };
    for item in iter {
        let k = match &key_fn {
            Some(f) if !matches!(f, Val::None) => __py_call_val(rt, f.clone(), vec![item.clone()], vec![])?,
            _ => item.clone(),
        };
        let ord = k.py_cmp(&best_key)?;
        if (is_max && ord.is_gt()) || (!is_max && ord.is_lt()) {
            best_key = k;
            best_val = item;
        }
    }
    Ok(best_val)
}

#[cfg(not(rt_no_inline))]
fn py_gallery(rt:&mut Rt,call:Option<Val>,step:i64)->PyRes<Val>{
    let source=rt.get_self("__gallery_source");
    let mut urls=match rt.get_self("__gallery_history"){Val::List(v)=>v,_=>vec![]};
    let mut index=if call.is_none(){0}else{(rt.get_self("__gallery_index").to_int()?+step.clamp(-1,1)).max(0) as usize};
    let fixed=matches!(source,Val::List(_));
    if fixed {
        urls=source.to_iter()?;
    } else if index>=urls.len() {
        let next=__py_call_val(rt,source,vec![],vec![])?;
        match next {Val::List(v)=>urls.extend(v),Val::Str(s)=>urls.push(Val::Str(s)),_=>{}}
        if urls.len()>32 {let drop=urls.len()-32;urls.drain(..drop);index=index.saturating_sub(drop);}
        rt.set_self("__gallery_history",Val::List(urls.clone()));
    }
    let url=urls.get(index).ok_or_else(||PyErr::new("IndexError","no gallery item"))?.to_str();
    if !(url.starts_with("https://")||url.starts_with("http://")) || url.len()>2048 {return Err(PyErr::new("ValueError","invalid gallery URL"));}
    rt.set_self("__gallery_index",Val::Int(index as i64));
    let caption=match rt.get_self("__gallery_caption") {
        Val::Str(s) if s.starts_with("__")=>__py_call_val(rt,Val::Str(s),vec![],vec![])?.to_str(),
        Val::List(v)=>v.get(index).map(Val::to_str).unwrap_or_default(),
        Val::None=>String::new(),
        v=>v.to_str(),
    };
    let button=|label:&str,delta:i64|Val::Dict(vec![("text".into(),Val::Str(label.into())),("callback".into(),Val::Str("__ratko_gallery".into())),("args".into(),Val::List(vec![Val::Int(delta)]))]);
    let mut row=vec![];
    if index>0{row.push(button("◀", -1));}
    row.push(Val::Dict(vec![("text".into(),Val::Str("🔗".into())),("url".into(),Val::Str(url.clone()))]));
    if !fixed||index+1<urls.len(){row.push(button("▶",1));}
    row.push(Val::Dict(vec![("text".into(),Val::Str("✖".into())),("action".into(),Val::Str("close".into()))]));
    let escaped=url.replace('&',"&amp;").replace('"',"&quot;").replace('<',"&lt;").replace('>',"&gt;");
    let text=Val::Str(format!("{caption}\n<a href=\"{escaped}\">📷 {}</a>",index+1));
    let kw=vec![("reply_markup".into(),Val::List(row))];
    match call {
        Some(mut c)=>rt.call_method(&mut c,"edit",vec![text],kw),
        None=>rt.call_method(&mut rt.get_self("inline"),"form",vec![text],kw)
    }
}

fn py_tl_object(value: Val) -> Val {
    match value {
        Val::List(items) => Val::List(items.into_iter().map(py_tl_object).collect()),
        Val::Dict(mut fields) => {
            let kind = fields.iter().position(|(k,_)| k == "_type").map(|i| fields.remove(i).1.to_str());
            let fields:Vec<_> = fields.into_iter().map(|(k,v)| (k,py_tl_object(v))).collect();
            match kind { Some(k) => Val::Obj(k, fields.into()), None => Val::Dict(fields) }
        }
        other => other,
    }
}

fn py_tl_invoke(rt: &mut Rt, pos: Vec<Val>, kw: Vec<(String, Val)>) -> PyRes<Val> {
    let [Val::Obj(kind, fields)] = pos.as_slice() else {
        return Err(PyErr::new("TypeError", "client() expects one Telegram request"));
    };
    if kind != "TlRequest" || !kw.is_empty() {
        return Err(PyErr::new("TypeError", "invalid Telegram request"));
    }
    rt.rpc(Val::Dict(fields.as_ref().clone())).map(py_tl_object)
}

fn py_call_builtin_ext(rt: &mut Rt, name: &str, pos: Vec<Val>, kw: Vec<(String, Val)>) -> PyRes<Val> {
    if name=="feedparser.parse" {
        let input=pos.first().ok_or_else(||PyErr::new("TypeError","missing feed"))?;
        let mut xml=match input { Val::Bytes(bytes)=>String::from_utf8_lossy(bytes).into_owned(),v=>v.to_str() };
        if xml.starts_with("https://") || xml.starts_with("http://") {
            let result=rt.rpc(Val::Dict(vec![("op".into(),Val::Str("http".into())),("url".into(),Val::Str(xml))]))?;
            xml=result.get_attr("text")?.to_str();
        }
        return rt.rpc(Val::Dict(vec![("op".into(),Val::Str("feed_parse".into())),("xml".into(),Val::Str(xml))])).map(py_tl_object);
    }
    #[cfg(any(not(rt_no_tl), not(rt_no_events)))]
    if let Some(path) = tl_api::path(name) {
        #[cfg(not(rt_no_events))]
        if let Some(event) = path.strip_prefix("events.") {
            return rt.event_builder(event, pos, kw);
        }
        #[cfg(not(rt_no_tl))]
        {
            let method = tl_api::request(name).unwrap_or(path);
            if let Some((fields, required)) = tl_api::signature(method).or_else(|| __schema(method)) {
                let mut kw = kw;
                if tl_api::forum_signature(method).is_some() {
                    for (k, _) in &mut kw {
                        if matches!(k.as_str(), "peer" | "channel") {
                            *k = fields[0].to_owned();
                        }
                    }
                }
                let mut args = py_rt::bind_args("Telegram", pos, kw, fields, 0, fields.len(), false, false)?;
                let mut params = Vec::new();
                for (i, &key) in fields.iter().enumerate() {
                    let Some(mut v) = args.values[i].take() else {
                        if i < required { return Err(PyErr::new("TypeError", format!("{method} missing '{key}'"))); }
                        continue;
                    };
                    if matches!(key, "peer" | "id") && matches!(&v, Val::Obj(k, _) if k == "InputPeerSelf" || k == "InputUserSelf") {
                        v = Val::Str("me".into());
                    }
                    if key == "offset_date" {
                        if let Some(ts) = v.dict_get("timestamp") { v = ts.clone(); }
                        if let Val::Float(ts) = v { v = Val::Int(ts as i64); }
                    }
                    if let Val::Bytes(bytes) = v {
                        v = Val::Str(String::from_utf8(bytes).map_err(|_| PyErr::new("ValueError", "invalid UTF-8 parameter"))?);
                    }
                    params.push((key.to_owned(), v));
                }
                if let Some(kind) = method.strip_prefix("types.") {
                    let kind = kind.rsplit('.').next().unwrap_or(kind);
                    params.push(("_type".into(), Val::Str(kind.to_owned())));
                    return Ok(Val::Obj(kind.to_owned(), params.into()));
                }
                if fields.contains(&"random_id") && !params.iter().any(|(k, v)| k == "random_id" && !matches!(v, Val::None)) {
                    params.retain(|(k, _)| k != "random_id");
                    let random = rt.rpc(Val::Dict(vec![("op".into(), Val::Str("random".into())), ("signed".into(), Val::Bool(true))]))?;
                    params.push(("random_id".into(), random.get_attr("i64")?));
                }
                let mut request = vec![
                    ("op".into(), Val::Str("telegram_request".into())),
                    ("method".into(), Val::Str(method.into())),
                    ("params".into(), Val::Dict(params.clone())),
                ];
                request.extend(params);
                return Ok(Val::Obj("TlRequest".into(), request.into()));
            }
        }
    }
    match name {
        "utils.run_sync" | "asyncio.to_thread" => {
            let mut it = pos.into_iter();
            let func = it.next().ok_or_else(|| PyErr::new("TypeError", format!("{name}() missing func")))?;
            __py_call_val(rt, func, it.collect(), kw)
        }
        "functools.partial" => {
            let mut it = pos.into_iter();
            let func = it.next().ok_or_else(|| PyErr::new("TypeError", "partial() missing func"))?;
            Ok(Val::obj("Partial", vec![("func", func), ("args", Val::List(it.collect())), ("kw", Val::Dict(kw))]))
        }
        "contextlib.suppress" => Ok(Val::obj("ContextManager", vec![("value", Val::None)])),
        "zip" => {
            if kw.iter().any(|(key, _)| key != "strict") {
                return Err(PyErr::new("TypeError", "unexpected keyword argument to zip()"));
            }
            if pos.is_empty() {
                return Ok(Val::List(Vec::new()));
            }
            let mut seqs = Vec::with_capacity(pos.len());
            for p in pos {
                seqs.push(__py_iter(rt, p)?);
            }
            let min_len = seqs.iter().map(Vec::len).min().unwrap_or(0);
            if kw.iter().any(|(_, value)| value.truthy()) && seqs.iter().any(|s| s.len() != min_len) {
                return Err(PyErr::new("ValueError", "zip() arguments have different lengths"));
            }
            let mut seqs: Vec<_> = seqs.into_iter().map(Vec::into_iter).collect();
            let mut out = Vec::with_capacity(min_len);
            for _ in 0..min_len {
                out.push(Val::List(seqs.iter_mut().map(|s| s.next().unwrap()).collect()));
            }
            Ok(Val::List(out))
        }
        "chr" => {
            let n = pos.first().ok_or_else(|| PyErr::new("TypeError", "chr() missing arg"))?.to_int()?;
            let c = u32::try_from(n).ok().and_then(char::from_u32)
                .ok_or_else(|| PyErr::new("ValueError", "chr() arg not in range"))?;
            Ok(Val::Str(c.to_string()))
        }
        "ord" => {
            let s = pos.first().ok_or_else(|| PyErr::new("TypeError", "ord() missing arg"))?.to_str();
            let mut chars = s.chars();
            let c = chars.next().ok_or_else(|| PyErr::new("TypeError", "ord() expected char"))?;
            if chars.next().is_some() {
                return Err(PyErr::new("TypeError", "ord() expected single character"));
            }
            Ok(Val::Int(c as i64))
        }
        "repr" | "ascii" => {
            let v = pos.first().cloned().unwrap_or(Val::None);
            Ok(Val::Str(match v {
                Val::Str(s) => format!("{s:?}"),
                other => other.to_str(),
            }))
        }
        "print" => Ok(Val::None),
        "iter" => {
            let v = pos.into_iter().next().ok_or_else(|| PyErr::new("TypeError", "iter() missing arg"))?;
            Ok(Val::List(__py_iter(rt, v)?))
        }
        "bytearray" => rt.call_builtin("bytes", pos, kw),
        "hex" => {
            let n = pos.first().ok_or_else(|| PyErr::new("TypeError", "hex() missing arg"))?.to_int()?;
            Ok(Val::Str(if n < 0 { format!("-0x{:x}", n.unsigned_abs()) } else { format!("0x{n:x}") }))
        }
        "oct" => {
            let n = pos.first().ok_or_else(|| PyErr::new("TypeError", "oct() missing arg"))?.to_int()?;
            Ok(Val::Str(if n < 0 { format!("-0o{:o}", n.unsigned_abs()) } else { format!("0o{n:o}") }))
        }
        "bin" => {
            let n = pos.first().ok_or_else(|| PyErr::new("TypeError", "bin() missing arg"))?.to_int()?;
            Ok(Val::Str(if n < 0 { format!("-0b{:b}", n.unsigned_abs()) } else { format!("0b{n:b}") }))
        }
        "pow" => {
            let a = pos.first().ok_or_else(|| PyErr::new("TypeError", "pow() missing args"))?;
            let b = pos.get(1).ok_or_else(|| PyErr::new("TypeError", "pow() missing args"))?;
            let r = py_pow(a, b)?;
            if let Some(m) = pos.get(2) {
                r.py_rem(m)
            } else {
                Ok(r)
            }
        }
        "divmod" => {
            let a = pos.first().ok_or_else(|| PyErr::new("TypeError", "divmod() missing args"))?;
            let b = pos.get(1).ok_or_else(|| PyErr::new("TypeError", "divmod() missing args"))?;
            Ok(Val::List(vec![a.py_floordiv(b)?, a.py_rem(b)?]))
        }
        "type" => {
            let v = pos.first().unwrap_or(&Val::None);
            let t = match v {
                Val::None => "NoneType",
                Val::Bool(_) => "bool",
                Val::Int(_) => "int",
                Val::Float(_) => "float",
                Val::Str(_) => "str",
                Val::Bytes(_) => "bytes",
                Val::List(_) => "list",
                Val::Dict(_) => "dict",
                Val::Obj(k, _) => k.as_str(),
            };
            Ok(Val::Str(t.to_owned()))
        }
        "callable" => {
            let ok = match pos.first() {
                Some(Val::Str(s)) => {
                    s.starts_with("__fn:") || s.starts_with("__pyfn:") || s.starts_with("__pym:")
                        || s.starts_with("__cls:") || s.starts_with("__builtin:") || s.starts_with("__pycs:")
                }
                _ => false,
            };
            Ok(Val::Bool(ok))
        }
        "format" => {
            let v = pos.first().cloned().unwrap_or(Val::None);
            let spec = pos.get(1).map(Val::to_str).unwrap_or_default();
            Ok(Val::Str(Val::format_str(&format!("{{:{spec}}}"), &[v], &[])))
        }
        "time.sleep" => rt.call_builtin("asyncio.sleep", pos, kw),
        "utils.get_args_html" => rt.call_builtin("utils.get_args_raw", pos, kw),
        "utils.get_chat_id" => {
            let m = pos.first().ok_or_else(|| PyErr::new("TypeError", "get_chat_id() missing message"))?;
            m.get_attr("chat_id")
        }
        "utils.chunks" => {
            let seq = pos.first().cloned().unwrap_or(Val::List(vec![]));
            let n = (pos.get(1).and_then(|v| v.to_int().ok()).unwrap_or(1)).max(1) as usize;
            let mut out = Vec::new();
            match seq {
                Val::Str(s) => {
                    let chars: Vec<char> = s.chars().collect();
                    for ch in chars.chunks(n) {
                        out.push(Val::Str(ch.iter().collect()));
                    }
                }
                other => {
                    let items = __py_iter(rt, other)?;
                    for ch in items.chunks(n) {
                        out.push(Val::List(ch.to_vec()));
                    }
                }
            }
            Ok(Val::List(out))
        }
        #[cfg(not(rt_no_html))]
        "html.unescape" => {
            let s = pos.first().map(Val::to_str).unwrap_or_default();
            Ok(Val::Str(
                s.replace("&lt;", "<")
                    .replace("&gt;", ">")
                    .replace("&quot;", "\"")
                    .replace("&#x27;", "'")
                    .replace("&#39;", "'")
                    .replace("&amp;", "&"),
            ))
        }
        "os.path.dirname" => {
            let p = pos.first().map(Val::to_str).unwrap_or_default();
            let dir = p.rsplit_once(['/', '\\']).map(|(d, _)| d).unwrap_or("");
            Ok(Val::Str(dir.to_owned()))
        }
        #[cfg(not(rt_no_math))]
        "math.floor" => Ok(Val::Int(pos.first().ok_or_else(|| PyErr::new("TypeError", "math.floor"))?.to_float()?.floor() as i64)),
        #[cfg(not(rt_no_math))]
        "math.ceil" => Ok(Val::Int(pos.first().ok_or_else(|| PyErr::new("TypeError", "math.ceil"))?.to_float()?.ceil() as i64)),
        #[cfg(not(rt_no_math))]
        "math.sqrt" => Ok(Val::Float(pos.first().ok_or_else(|| PyErr::new("TypeError", "math.sqrt"))?.to_float()?.sqrt())),
        #[cfg(not(rt_no_math))]
        "math.hypot" => {
            let mut sum = 0.0f64;
            for v in pos { let x = v.to_float()?; sum += x * x; }
            Ok(Val::Float(sum.sqrt()))
        }
        #[cfg(not(rt_no_math))]
        "math.sin" => Ok(Val::Float(pos.first().ok_or_else(|| PyErr::new("TypeError", "math.sin"))?.to_float()?.sin())),
        #[cfg(not(rt_no_math))]
        "math.cos" => Ok(Val::Float(pos.first().ok_or_else(|| PyErr::new("TypeError", "math.cos"))?.to_float()?.cos())),
        #[cfg(not(rt_no_math))]
        "math.atan2" => {
            let y = pos.first().ok_or_else(|| PyErr::new("TypeError", "math.atan2"))?.to_float()?;
            let x = pos.get(1).ok_or_else(|| PyErr::new("TypeError", "math.atan2"))?.to_float()?;
            Ok(Val::Float(y.atan2(x)))
        }
        #[cfg(not(rt_no_math))]
        "math.fabs" => Ok(Val::Float(pos.first().ok_or_else(|| PyErr::new("TypeError", "math.fabs"))?.to_float()?.abs())),
        #[cfg(not(rt_no_math))]
        "math.trunc" => Ok(Val::Int(pos.first().ok_or_else(|| PyErr::new("TypeError", "math.trunc"))?.to_float()?.trunc() as i64)),
        #[cfg(not(rt_no_math))]
        "math.isnan" => Ok(Val::Bool(pos.first().ok_or_else(|| PyErr::new("TypeError", "math.isnan"))?.to_float()?.is_nan())),
        #[cfg(not(rt_no_math))]
        "math.isinf" => Ok(Val::Bool(pos.first().ok_or_else(|| PyErr::new("TypeError", "math.isinf"))?.to_float()?.is_infinite())),
        #[cfg(not(rt_no_math))]
        "math.log" => {
            let x = pos.first().ok_or_else(|| PyErr::new("TypeError", "math.log"))?.to_float()?;
            let res = if let Some(b) = pos.get(1) { x.log(b.to_float()?) } else { x.ln() };
            Ok(Val::Float(res))
        }
        #[cfg(not(rt_no_math))]
        "math.log10" => Ok(Val::Float(pos.first().ok_or_else(|| PyErr::new("TypeError", "math.log10"))?.to_float()?.log10())),
        #[cfg(not(rt_no_math))]
        "math.log2" => Ok(Val::Float(pos.first().ok_or_else(|| PyErr::new("TypeError", "math.log2"))?.to_float()?.log2())),
        #[cfg(not(rt_no_math))]
        "math.pow" => {
            let x = pos.first().ok_or_else(|| PyErr::new("TypeError", "math.pow"))?.to_float()?;
            let y = pos.get(1).ok_or_else(|| PyErr::new("TypeError", "math.pow"))?.to_float()?;
            Ok(Val::Float(x.powf(y)))
        }
        "random.randrange" => {
            let (start, stop, step) = match pos.len() {
                1 => (0, pos[0].to_int()?, 1),
                2 => (pos[0].to_int()?, pos[1].to_int()?, 1),
                3 => (pos[0].to_int()?, pos[1].to_int()?, pos[2].to_int()?),
                _ => return Err(PyErr::new("TypeError", "randrange expects 1..3 args")),
            };
            if step == 0 { return Err(PyErr::new("ValueError", "zero step")); }
            let count = if step > 0 { (stop - start + step - 1) / step } else { (start - stop - step - 1) / (-step) };
            if count <= 0 { return Err(PyErr::new("ValueError", "empty range")); }
            let idx = rt.call_builtin("random.randint", vec![Val::Int(0), Val::Int(count - 1)], vec![])?.to_int()?;
            Ok(Val::Int(start + idx * step))
        }
        "random.uniform" => {
            let a = pos.first().ok_or_else(|| PyErr::new("TypeError", "uniform"))?.to_float()?;
            let b = pos.get(1).ok_or_else(|| PyErr::new("TypeError", "uniform"))?.to_float()?;
            let r = rt.call_builtin("random.random", vec![], vec![])?.to_float()?;
            Ok(Val::Float(a + (b - a) * r))
        }
        "random.sample" => {
            let mut items = __py_iter(rt, pos.first().cloned().unwrap_or(Val::List(vec![])))?;
            let k = pos.get(1).and_then(|v| v.to_int().ok()).unwrap_or(0) as usize;
            if k > items.len() { return Err(PyErr::new("ValueError", "sample larger than population")); }
            let mut out = Vec::with_capacity(k);
            for _ in 0..k {
                let idx = rt.call_builtin("random.randint", vec![Val::Int(0), Val::Int((items.len() - 1) as i64)], vec![])?.to_int()? as usize;
                out.push(items.swap_remove(idx));
            }
            Ok(Val::List(out))
        }
        #[cfg(not(rt_no_urllib))]
        "urllib.parse.quote" | "urllib.parse.quote_plus" => {
            let plus = name.ends_with("_plus");
            let s = pos.first().map(Val::to_str).unwrap_or_default();
            let safe = kw.iter().rev().find(|(k, _)| k == "safe").map(|(_, v)| v.to_str())
                .or_else(|| pos.get(1).map(Val::to_str))
                .unwrap_or_else(|| if plus { String::new() } else { "/".into() });
            let mut out = String::with_capacity(s.len());
            for b in s.bytes() {
                if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') || safe.as_bytes().contains(&b) {
                    out.push(b as char);
                } else if plus && b == b' ' {
                    out.push('+');
                } else {
                    out.push_str(&format!("%{b:02X}"));
                }
            }
            Ok(Val::Str(out))
        }
        #[cfg(not(rt_no_urllib))]
        "urllib.parse.unquote" | "urllib.parse.unquote_plus" => {
            let plus = name.ends_with("_plus");
            let s = pos.first().map(Val::to_str).unwrap_or_default();
            let bytes = s.as_bytes();
            let mut out = Vec::with_capacity(bytes.len());
            let mut i = 0;
            while i < bytes.len() {
                if bytes[i] == b'%' && i + 2 < bytes.len() {
                    if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                        if let Ok(val) = u8::from_str_radix(hex, 16) {
                            out.push(val);
                            i += 3;
                            continue;
                        }
                    }
                }
                if plus && bytes[i] == b'+' {
                    out.push(b' ');
                } else {
                    out.push(bytes[i]);
                }
                i += 1;
            }
            Ok(Val::Str(String::from_utf8_lossy(&out).into_owned()))
        }
        #[cfg(not(rt_no_urllib))]
        "urllib.parse.urlencode" => {
            let d = pos.first().cloned().unwrap_or(Val::Dict(vec![]));
            let mut parts = Vec::new();
            for k in d.to_iter()? {
                let v = d.get_item(&k)?;
                let ek = py_call_builtin_ext(rt, "urllib.parse.quote_plus", vec![k], vec![])?.to_str();
                let ev = py_call_builtin_ext(rt, "urllib.parse.quote_plus", vec![v], vec![])?.to_str();
                parts.push(format!("{ek}={ev}"));
            }
            Ok(Val::Str(parts.join("&")))
        }
        "io.BytesIO" => {
            let data = match pos.first() {
                Some(Val::Bytes(b)) => b.clone(),
                Some(Val::Str(s)) => s.as_bytes().to_vec(),
                _ => Vec::new(),
            };
            Ok(rt.new_mem_file(data, true))
        }
        "io.StringIO" => {
            let data = pos.first().map(Val::to_str).unwrap_or_default();
            Ok(rt.new_mem_file(data.into_bytes(), false))
        }
        "Exception" | "BaseException" | "ValueError" | "TypeError" | "KeyError" | "IndexError"
        | "AttributeError" | "RuntimeError" | "OSError" | "IOError" | "FileNotFoundError"
        | "UnicodeDecodeError" | "TimeoutError" | "AssertionError" | "NotImplementedError" => {
            Ok(Val::Str(pos.first().map(Val::to_str).unwrap_or_default()))
        }
        _ => call_stdlib_or_builtin(rt, name, pos, kw),
    }
}
"#;
