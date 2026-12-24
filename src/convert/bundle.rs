//! Multi-file AST bundler for pure-Python libraries stored in `.ratko/pylibs/`.
//!
//! Resolves `import` / `from ... import ...` statements pointing to local pure-Python
//! modules/packages, isolates each module's top-level namespace with `__pylib_{idx}_{name}`,
//! wires synthetic `__PyModObj` module objects and submodule attributes, and rewrites
//! imports in both library modules and the user's main suite.

use rustpython_parser::{
    Parse,
    ast::{self, Expr as E, Stmt as S, text_size::TextRange},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

const MAX_FILES: usize = 24;
const MAX_TOTAL_BYTES: usize = 512 * 1024;
const MAX_DEPTH: usize = 5;
const MOD_OBJ_CLASS: &str = "__PyModObj";

const IGNORED_ROOTS: &[&str] = &[
    "grapheme",
    "feedparser",
    "aiosqlite",
    "cloudscraper",
    "cachetools",
    "loader",
    "utils",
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
    "aiohttp",
    "requests",
    "httpx",
    "PIL",
    "google",
    "genai",
    "cryptography",
    "sqlite3",
    "pytesseract",
    "numpy",
    "urlextract",
    "telethon",
    "herokutl",
    "hikkatl",
    "subprocess",
    "shutil",
    "aiohttp_socks",
    "aiohttp_proxy",
];

#[derive(Debug)]
struct LibraryResolver;

impl ureq::unversioned::resolver::Resolver for LibraryResolver {
    fn resolve(
        &self,
        uri: &ureq::http::Uri,
        config: &ureq::config::Config,
        timeout: ureq::unversioned::transport::NextTimeout,
    ) -> Result<ureq::unversioned::resolver::ResolvedSocketAddrs, ureq::Error> {
        let addresses = ureq::unversioned::resolver::DefaultResolver::default()
            .resolve(uri, config, timeout)?;
        for addr in addresses.iter() {
            let public = match addr.ip().to_canonical() {
                std::net::IpAddr::V4(ip) => {
                    let [a, b, _, _] = ip.octets();
                    a != 0
                        && a < 224
                        && !ip.is_private()
                        && !ip.is_loopback()
                        && !ip.is_link_local()
                        && !ip.is_documentation()
                        && !(a == 100 && (64..128).contains(&b))
                        && !(a == 198 && (18..=19).contains(&b))
                        && !(a == 192 && b == 0)
                }
                std::net::IpAddr::V6(ip) => {
                    let s = ip.segments();
                    s[0] & 0xe000 == 0x2000
                        && s[0] != 0x2002
                        && !(s[0] == 0x2001 && (s[1] == 0xdb8 || s[1] < 0x200))
                }
            };
            if !public {
                return Err(ureq::Error::HostNotFound);
            }
        }
        Ok(addresses)
    }
}

pub(super) fn library_name(url: &str) -> Option<String> {
    use sha2::{Digest, Sha256};
    let (host, path) = url.strip_prefix("https://")?.split_once('/')?;
    if url.len() > 2048
        || !host.contains('.')
        || host.split('.').any(|part| {
            part.is_empty() || !part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
    {
        return None;
    }
    if !path.ends_with(".py")
        || path.split('/').any(|s| {
            s.is_empty()
                || matches!(s, "." | "..")
                || !s
                    .replace("%20", "_")
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        })
    {
        return None;
    }
    let key: String = Sha256::digest(url.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    Some(format!("ratkolib_{key}"))
}

// Only literal, direct assignments. No execution of dependency discovery code.
fn visit_library_calls(body: &mut [S], visit: &mut impl FnMut(&str, &mut ast::ExprCall)) {
    for stmt in body {
        let expr = match stmt {
            S::ClassDef(c) => {
                visit_library_calls(&mut c.body, visit);
                continue;
            }
            S::FunctionDef(f) => {
                visit_library_calls(&mut f.body, visit);
                continue;
            }
            S::AsyncFunctionDef(f) => {
                visit_library_calls(&mut f.body, visit);
                continue;
            }
            S::If(i) => {
                visit_library_calls(&mut i.body, visit);
                visit_library_calls(&mut i.orelse, visit);
                continue;
            }
            S::Try(t) => {
                visit_library_calls(&mut t.body, visit);
                visit_library_calls(&mut t.orelse, visit);
                continue;
            }
            S::Assign(a) => &mut *a.value,
            S::AnnAssign(a) => {
                let Some(v) = a.value.as_deref_mut() else {
                    continue;
                };
                v
            }
            _ => continue,
        };
        let E::Call(call) = (match expr {
            E::Await(a) => &mut *a.value,
            _ => expr,
        }) else {
            continue;
        };
        if let E::Attribute(a) = &*call.func
            && a.attr.as_str() == "import_lib"
            && matches!(&*a.value,E::Name(n) if n.id.as_str()=="self")
            && let [E::Constant(c)] = call.args.as_slice()
            && let ast::Constant::Str(url) = &c.value
            && call.keywords.iter().all(|kw| {
                kw.arg.as_deref() == Some("suspend_on_error") && matches!(kw.value, E::Constant(_))
            })
        {
            visit(&url.clone(), call);
        }
    }
}

pub(super) fn prepare_libraries(src: &str, root: &Path) -> Result<(), String> {
    let Ok(mut suite) = ast::Suite::parse(src.trim_start_matches('\u{feff}'), "input.py") else {
        return Ok(());
    };
    let mut urls = BTreeMap::new();
    visit_library_calls(&mut suite, &mut |url, _| {
        if let Some(name) = library_name(url) {
            urls.insert(name, url.to_owned());
        }
    });
    if urls.len() > 4 {
        return Err("Слишком много внешних библиотек (максимум 4)".into());
    }
    let config = ureq::Agent::config_builder()
        .https_only(true)
        .proxy(None)
        .max_redirects(0)
        .timeout_global(Some(std::time::Duration::from_secs(12)))
        .build();
    let agent = ureq::Agent::with_parts(
        config,
        ureq::unversioned::transport::DefaultConnector::default(),
        LibraryResolver,
    );
    for (name, url) in urls {
        let target = root.join(format!("{name}.py"));
        if target.is_file() {
            continue;
        }
        let mut response = agent
            .get(&url)
            .call()
            .map_err(|e| format!("import_lib: {url}: {e}"))?;
        let data = response
            .body_mut()
            .with_config()
            .limit(MAX_TOTAL_BYTES as u64)
            .read_to_vec()
            .map_err(|e| e.to_string())?;
        let text = std::str::from_utf8(&data).map_err(|e| e.to_string())?;
        let body = ast::Suite::parse(text.trim_start_matches('\u{feff}'), "library.py")
            .map_err(|e| e.to_string())?;
        library_class(&body).ok_or("import_lib: нужен один класс loader.Library")?;
        fs::create_dir_all(root).map_err(|e| e.to_string())?;
        let tmp = tempfile::NamedTempFile::new_in(root).map_err(|e| e.to_string())?;
        fs::write(tmp.path(), data).map_err(|e| e.to_string())?;
        tmp.persist(target).map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn library_class(body: &[S]) -> Option<&ast::StmtClassDef> {
    let mut candidates = body.iter().filter_map(|s| match s {
        S::ClassDef(c)
            if c.bases.iter().any(|b| {
                matches!(b,E::Attribute(a) if a.attr.as_str()=="Library")
                    || matches!(b,E::Name(n) if n.id.as_str()=="Library")
            }) =>
        {
            Some(c)
        }
        _ => None,
    });
    let c = candidates.next()?;
    candidates.next().is_none().then_some(c)
}

pub(super) fn resolve_suite(mut suite: Vec<S>, pylibs_dir: &Path) -> Vec<S> {
    if !pylibs_dir.is_dir() {
        return suite;
    }

    let mut loader = Loader::new(pylibs_dir);
    let mut factories = BTreeMap::new();
    visit_library_calls(&mut suite, &mut |url, call| {
        let Some(name) = library_name(url) else {
            return;
        };
        let Some(idx) = loader.load_module(&[&name], 1) else {
            return;
        };
        let Some(class) = library_class(&loader.modules[idx].body) else {
            return;
        };
        let ctor = mangle(idx, class.name.as_str());
        let init = class.body.iter().any(|s| match s {
            S::FunctionDef(f) => f.name.as_str() == "init",
            S::AsyncFunctionDef(f) => f.name.as_str() == "init",
            _ => false,
        });
        let factory = format!("__ratko_library_{idx}");
        let setup = if init {
            "    await instance.init()\n"
        } else {
            ""
        };
        let code = format!(
            "async def {factory}(owner):\n    instance = {ctor}()\n    instance.client = owner.client\n    instance._client = owner.client\n    instance.db = owner.db\n    instance._db = owner.db\n    instance.inline = owner.inline\n    instance.allmodules = owner.allmodules\n{setup}    return instance\n"
        );
        let Ok(stmts) = ast::Suite::parse(&code, "factory.py") else {
            return;
        };
        factories.insert(idx, stmts);
        call.func = Box::new(make_name(factory, ast::ExprContext::Load));
        call.args = vec![make_name("self", ast::ExprContext::Load)];
        call.keywords.clear();
    });
    loader.scan_stmts(&suite, None, 1);
    if loader.modules.is_empty() {
        return suite;
    }

    loader.collect_all_exports();

    let mut out = Vec::new();
    out.push(make_mod_obj_class());

    // Take bodies out so we can borrow immutable metadata (`BundleView`) while rewriting.
    let bodies: Vec<Vec<S>> = loader
        .modules
        .iter_mut()
        .map(|m| std::mem::take(&mut m.body))
        .collect();

    let view = BundleView {
        modules: &loader.modules,
        name_to_idx: &loader.name_to_idx,
    };
    let empty_shadowed = BTreeSet::new();

    for (idx, mut body) in bodies.into_iter().enumerate() {
        if factories.contains_key(&idx) {
            // Classes inside an imported library are helpers, not additional entry points.
            for stmt in &mut body {
                if let S::ClassDef(c) = stmt {
                    c.bases.retain(|base| !matches!(base,E::Attribute(a) if a.attr.as_str()=="Module" && matches!(&*a.value,E::Name(n) if n.id.as_str()=="loader")));
                }
            }
        }
        let m = &view.modules[idx];
        let lib = LibCtx {
            idx,
            parts: &m.parts,
            is_pkg: m.is_pkg,
            exports: &m.exports,
        };
        out.extend(rewrite_lib_stmts(body, &view, &lib, &empty_shadowed, true));

        // Create module object and attach exported attributes (excluding dunder names).
        let mod_name = mod_var(idx);
        out.push(make_assign_name(&mod_name, make_call_noargs(MOD_OBJ_CLASS)));
        for orig in &m.exports {
            if !orig.starts_with("__") {
                out.push(make_assign_attr(
                    &mod_name,
                    orig,
                    make_name(mangle(idx, orig), ast::ExprContext::Load),
                ));
            }
        }

        // Attach already-initialized direct submodules to this module object.
        let prefix = format!("{}.", m.name);
        let mut children: Vec<(&str, usize)> = Vec::new();
        for sub_idx in 0..idx {
            let sub = &view.modules[sub_idx];
            if let Some(child_seg) = sub.name.strip_prefix(&prefix)
                && !child_seg.contains('.')
            {
                children.push((child_seg, sub_idx));
            }
        }
        children.sort_by_key(|(seg, _)| *seg);
        for (child_seg, sub_idx) in children {
            out.push(make_assign_attr(
                &mod_name,
                child_seg,
                make_name(mod_var(sub_idx), ast::ExprContext::Load),
            ));
        }

        // Propagate upward to already-initialized parent packages (needed because runtime
        // objects have value semantics and parent copies must reflect newly loaded children).
        let mut cur_idx = idx;
        while let Some((parent_name, child_seg)) = view.modules[cur_idx].name.rsplit_once('.') {
            if let Some(&parent_idx) = view.name_to_idx.get(parent_name)
                && parent_idx < idx
            {
                out.push(make_assign_attr(
                    mod_var(parent_idx),
                    child_seg,
                    make_name(mod_var(cur_idx), ast::ExprContext::Load),
                ));
                cur_idx = parent_idx;
            } else {
                break;
            }
        }
    }

    out.extend(factories.into_values().flatten());
    out.extend(rewrite_user_stmts(suite, &view));
    out
}

fn is_valid_segment(seg: &str) -> bool {
    !seg.is_empty() && seg.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn locate_module(pylibs_dir: &Path, parts: &[&str]) -> Option<(PathBuf, bool)> {
    if parts.is_empty() || IGNORED_ROOTS.contains(&parts[0]) {
        return None;
    }
    if !parts.iter().all(|seg| is_valid_segment(seg)) {
        return None;
    }

    let canon_root = pylibs_dir.canonicalize().ok()?;
    let is_contained = |cand: &Path| -> bool {
        cand.is_file()
            && cand
                .canonicalize()
                .is_ok_and(|real| real.starts_with(&canon_root))
    };

    let mut pkg_dir = pylibs_dir.to_path_buf();
    for seg in parts {
        pkg_dir.push(seg);
    }
    let init_py = pkg_dir.join("__init__.py");
    if is_contained(&init_py) {
        return Some((init_py, true));
    }

    let mut mod_py = pylibs_dir.to_path_buf();
    for seg in &parts[..parts.len() - 1] {
        mod_py.push(seg);
    }
    mod_py.push(format!("{}.py", parts[parts.len() - 1]));
    if is_contained(&mod_py) {
        return Some((mod_py, false));
    }

    None
}

// ============================================================================
// Phase 1 & 2: Recursive Loading, Topological Ordering & Export Discovery
// ============================================================================

struct LoadedModule {
    name: String,
    parts: Vec<String>,
    is_pkg: bool,
    body: Vec<S>,
    exports: BTreeSet<String>,
}

struct Loader<'a> {
    pylibs_dir: &'a Path,
    modules: Vec<LoadedModule>,
    name_to_idx: BTreeMap<String, usize>,
    in_progress: BTreeSet<String>,
    failed: BTreeSet<String>,
    files_loaded: usize,
    total_bytes: usize,
}

impl<'a> Loader<'a> {
    fn new(pylibs_dir: &'a Path) -> Self {
        Self {
            pylibs_dir,
            modules: Vec::new(),
            name_to_idx: BTreeMap::new(),
            in_progress: BTreeSet::new(),
            failed: BTreeSet::new(),
            files_loaded: 0,
            total_bytes: 0,
        }
    }

    fn scan_stmts(&mut self, stmts: &[S], ctx: Option<(&[String], bool)>, depth: usize) {
        let in_lib = ctx.is_some();
        for stmt in stmts {
            if is_type_checking_if(stmt) || (in_lib && is_main_guard_if(stmt)) {
                continue;
            }
            match stmt {
                S::Import(imp) => self.scan_import(imp, depth),
                S::ImportFrom(imp) => self.scan_import_from(imp, ctx, depth),
                S::FunctionDef(f) => self.scan_stmts(&f.body, ctx, depth),
                S::AsyncFunctionDef(f) => self.scan_stmts(&f.body, ctx, depth),
                S::ClassDef(c) => self.scan_stmts(&c.body, ctx, depth),
                S::If(i) => {
                    self.scan_stmts(&i.body, ctx, depth);
                    self.scan_stmts(&i.orelse, ctx, depth);
                }
                S::For(f) => {
                    self.scan_stmts(&f.body, ctx, depth);
                    self.scan_stmts(&f.orelse, ctx, depth);
                }
                S::AsyncFor(f) => {
                    self.scan_stmts(&f.body, ctx, depth);
                    self.scan_stmts(&f.orelse, ctx, depth);
                }
                S::While(w) => {
                    self.scan_stmts(&w.body, ctx, depth);
                    self.scan_stmts(&w.orelse, ctx, depth);
                }
                S::With(w) => self.scan_stmts(&w.body, ctx, depth),
                S::AsyncWith(w) => self.scan_stmts(&w.body, ctx, depth),
                S::Try(t) => {
                    self.scan_try(&t.body, &t.handlers, &t.orelse, &t.finalbody, ctx, depth);
                }
                S::TryStar(t) => {
                    self.scan_try(&t.body, &t.handlers, &t.orelse, &t.finalbody, ctx, depth);
                }
                S::Match(m) => {
                    for case in &m.cases {
                        self.scan_stmts(&case.body, ctx, depth);
                    }
                }
                _ => {}
            }
        }
    }

    fn scan_try(
        &mut self,
        body: &[S],
        handlers: &[ast::ExceptHandler],
        orelse: &[S],
        finalbody: &[S],
        ctx: Option<(&[String], bool)>,
        depth: usize,
    ) {
        self.scan_stmts(body, ctx, depth);
        for h in handlers {
            let ast::ExceptHandler::ExceptHandler(eh) = h;
            self.scan_stmts(&eh.body, ctx, depth);
        }
        self.scan_stmts(orelse, ctx, depth);
        self.scan_stmts(finalbody, ctx, depth);
    }

    fn scan_import(&mut self, imp: &ast::StmtImport, depth: usize) {
        for alias in &imp.names {
            let parts: Vec<&str> = alias.name.as_str().split('.').collect();
            if locate_module(self.pylibs_dir, &parts).is_none() {
                continue;
            }
            for prefix_len in 1..parts.len() {
                let prefix = &parts[..prefix_len];
                if locate_module(self.pylibs_dir, prefix).is_some() {
                    self.load_module(prefix, depth);
                }
            }
            if self.load_module(&parts, depth).is_some() && alias.asname.is_none() {
                // For unaliased `import a.b` without `a/__init__.py`, synthesize a
                // lightweight namespace package object so `a.b` attribute access works.
                for prefix_len in 1..parts.len() {
                    self.ensure_namespace_pkg(&parts[..prefix_len]);
                }
            }
        }
    }

    fn scan_import_from(
        &mut self,
        imp: &ast::StmtImportFrom,
        ctx: Option<(&[String], bool)>,
        depth: usize,
    ) {
        let level = imp.level.map(|l| l.to_u32()).unwrap_or(0);
        let Some(base_parts) = resolve_import_from_base(level, imp.module.as_deref(), ctx) else {
            return;
        };
        let base_refs: Vec<&str> = base_parts.iter().map(String::as_str).collect();
        if locate_module(self.pylibs_dir, &base_refs).is_some() {
            for prefix_len in 1..base_refs.len() {
                let prefix = &base_refs[..prefix_len];
                if locate_module(self.pylibs_dir, prefix).is_some() {
                    self.load_module(prefix, depth);
                }
            }
            self.load_module(&base_refs, depth);
        }

        for alias in &imp.names {
            let name = alias.name.as_str();
            if name == "*" {
                continue;
            }
            let mut sub_refs = base_refs.clone();
            sub_refs.push(name);
            if locate_module(self.pylibs_dir, &sub_refs).is_some() {
                self.load_module(&sub_refs, depth);
            }
        }
    }

    fn load_module(&mut self, parts: &[&str], depth: usize) -> Option<usize> {
        if depth > MAX_DEPTH {
            return None;
        }
        let mod_name = parts.join(".");
        if let Some(&idx) = self.name_to_idx.get(&mod_name) {
            return Some(idx);
        }
        if self.in_progress.contains(&mod_name) || self.failed.contains(&mod_name) {
            return None;
        }
        if self.files_loaded >= MAX_FILES {
            return None;
        }

        let (path, is_pkg) = locate_module(self.pylibs_dir, parts)?;
        let meta_len = fs::metadata(&path).ok()?.len();
        let remaining = MAX_TOTAL_BYTES.saturating_sub(self.total_bytes);
        if meta_len > remaining.saturating_add(3) as u64 {
            return None;
        }
        let Ok(src) = fs::read_to_string(&path) else {
            self.failed.insert(mod_name);
            return None;
        };
        let clean_src = src.trim_start_matches('\u{feff}');
        if self.total_bytes + clean_src.len() > MAX_TOTAL_BYTES {
            return None;
        }

        let Ok(body) = ast::Suite::parse(clean_src, "lib.py") else {
            self.failed.insert(mod_name);
            return None;
        };

        self.files_loaded += 1;
        self.total_bytes += clean_src.len();
        self.in_progress.insert(mod_name.clone());

        let owned_parts: Vec<String> = parts.iter().map(|s| (*s).to_owned()).collect();
        self.scan_stmts(&body, Some((&owned_parts, is_pkg)), depth + 1);

        self.in_progress.remove(&mod_name);

        let idx = self.modules.len();
        self.name_to_idx.insert(mod_name.clone(), idx);
        self.modules.push(LoadedModule {
            name: mod_name,
            parts: owned_parts,
            is_pkg,
            body,
            exports: BTreeSet::new(),
        });
        Some(idx)
    }

    fn ensure_namespace_pkg(&mut self, parts: &[&str]) -> Option<usize> {
        if parts.is_empty() || IGNORED_ROOTS.contains(&parts[0]) {
            return None;
        }
        if !parts.iter().all(|seg| is_valid_segment(seg)) {
            return None;
        }
        let mod_name = parts.join(".");
        if let Some(&idx) = self.name_to_idx.get(&mod_name) {
            return Some(idx);
        }
        if self.in_progress.contains(&mod_name) || self.failed.contains(&mod_name) {
            return None;
        }
        let idx = self.modules.len();
        self.name_to_idx.insert(mod_name.clone(), idx);
        self.modules.push(LoadedModule {
            name: mod_name,
            parts: parts.iter().map(|s| (*s).to_owned()).collect(),
            is_pkg: true,
            body: Vec::new(),
            exports: BTreeSet::new(),
        });
        Some(idx)
    }

    fn collect_all_exports(&mut self) {
        let mut star_deps: Vec<Vec<usize>> = vec![Vec::new(); self.modules.len()];
        for i in 0..self.modules.len() {
            let mut exports = BTreeSet::new();
            let mut deps = Vec::new();
            let ctx = (self.modules[i].parts.as_slice(), self.modules[i].is_pkg);
            collect_top_exports(
                &self.modules[i].body,
                ctx,
                &self.name_to_idx,
                &mut exports,
                &mut deps,
            );
            self.modules[i].exports = exports;
            star_deps[i] = deps;
        }

        // Fixed-point propagation for `from .dep import *` re-exports.
        for _ in 0..=self.modules.len() {
            let mut changed = false;
            for i in 0..self.modules.len() {
                if star_deps[i].is_empty() {
                    continue;
                }
                let mut to_add = Vec::new();
                for &dep_idx in &star_deps[i] {
                    for e in &self.modules[dep_idx].exports {
                        if !e.starts_with('_') && !self.modules[i].exports.contains(e) {
                            to_add.push(e.clone());
                        }
                    }
                }
                for e in to_add {
                    if self.modules[i].exports.insert(e) {
                        changed = true;
                    }
                }
            }
            if !changed {
                break;
            }
        }
    }
}

fn resolve_import_from_base(
    level: u32,
    module: Option<&str>,
    ctx: Option<(&[String], bool)>,
) -> Option<Vec<String>> {
    if level == 0 {
        let m = module?;
        if m.is_empty() || m == "__future__" {
            return None;
        }
        return Some(m.split('.').map(str::to_owned).collect());
    }

    let (mod_parts, is_pkg) = ctx?;
    let pkg_parts = if is_pkg {
        mod_parts
    } else {
        &mod_parts[..mod_parts.len().saturating_sub(1)]
    };
    let up = (level - 1) as usize;
    if up >= pkg_parts.len() {
        return None;
    }

    let mut parts = pkg_parts[..pkg_parts.len() - up].to_vec();
    if let Some(m) = module
        && !m.is_empty()
    {
        parts.extend(m.split('.').map(str::to_owned));
    }
    Some(parts)
}

fn is_type_checking_if(stmt: &S) -> bool {
    let S::If(i) = stmt else { return false };
    matches!(&*i.test, E::Name(n) if n.id.as_str() == "TYPE_CHECKING")
        || matches!(&*i.test, E::Attribute(a) if a.attr.as_str() == "TYPE_CHECKING")
}

fn is_main_guard_if(stmt: &S) -> bool {
    let S::If(i) = stmt else { return false };
    let E::Compare(c) = &*i.test else {
        return false;
    };
    matches!(&*c.left, E::Name(n) if n.id.as_str() == "__name__")
        && c.ops.as_slice() == [ast::CmpOp::Eq]
        && matches!(
            c.comparators.first(),
            Some(E::Constant(k)) if matches!(&k.value, ast::Constant::Str(s) if s == "__main__")
        )
}

// ============================================================================
// Export & Local Variable Collection
// ============================================================================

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

fn collect_pattern_names(pat: &ast::Pattern, out: &mut BTreeSet<String>) {
    match pat {
        ast::Pattern::MatchSequence(p) => {
            for sub in &p.patterns {
                collect_pattern_names(sub, out);
            }
        }
        ast::Pattern::MatchMapping(p) => {
            for sub in &p.patterns {
                collect_pattern_names(sub, out);
            }
            if let Some(rest) = &p.rest
                && rest.as_str() != "_"
            {
                out.insert(rest.as_str().to_owned());
            }
        }
        ast::Pattern::MatchClass(p) => {
            for sub in p.patterns.iter().chain(&p.kwd_patterns) {
                collect_pattern_names(sub, out);
            }
        }
        ast::Pattern::MatchStar(p) => {
            if let Some(name) = &p.name
                && name.as_str() != "_"
            {
                out.insert(name.as_str().to_owned());
            }
        }
        ast::Pattern::MatchAs(p) => {
            if let Some(sub) = &p.pattern {
                collect_pattern_names(sub, out);
            }
            if let Some(name) = &p.name
                && name.as_str() != "_"
            {
                out.insert(name.as_str().to_owned());
            }
        }
        ast::Pattern::MatchOr(p) => {
            for sub in &p.patterns {
                collect_pattern_names(sub, out);
            }
        }
        ast::Pattern::MatchValue(_) | ast::Pattern::MatchSingleton(_) => {}
    }
}

fn collect_comp_named_exprs(comps: &[ast::Comprehension], out: &mut BTreeSet<String>) {
    for comp in comps {
        collect_named_exprs(&comp.iter, out);
        for cond in &comp.ifs {
            collect_named_exprs(cond, out);
        }
    }
}

fn collect_named_exprs(expr: &E, out: &mut BTreeSet<String>) {
    match expr {
        E::NamedExpr(n) => {
            collect_target_names(&n.target, out);
            collect_named_exprs(&n.value, out);
        }
        E::Lambda(_) | E::Constant(_) | E::Name(_) => {}
        E::BoolOp(b) => b.values.iter().for_each(|v| collect_named_exprs(v, out)),
        E::BinOp(b) => {
            collect_named_exprs(&b.left, out);
            collect_named_exprs(&b.right, out);
        }
        E::UnaryOp(u) => collect_named_exprs(&u.operand, out),
        E::IfExp(i) => {
            collect_named_exprs(&i.test, out);
            collect_named_exprs(&i.body, out);
            collect_named_exprs(&i.orelse, out);
        }
        E::Dict(d) => {
            d.keys
                .iter()
                .flatten()
                .for_each(|k| collect_named_exprs(k, out));
            d.values.iter().for_each(|v| collect_named_exprs(v, out));
        }
        E::Set(s) => s.elts.iter().for_each(|e| collect_named_exprs(e, out)),
        E::List(l) => l.elts.iter().for_each(|e| collect_named_exprs(e, out)),
        E::Tuple(t) => t.elts.iter().for_each(|e| collect_named_exprs(e, out)),
        E::ListComp(c) => {
            collect_comp_named_exprs(&c.generators, out);
            collect_named_exprs(&c.elt, out);
        }
        E::SetComp(c) => {
            collect_comp_named_exprs(&c.generators, out);
            collect_named_exprs(&c.elt, out);
        }
        E::DictComp(c) => {
            collect_comp_named_exprs(&c.generators, out);
            collect_named_exprs(&c.key, out);
            collect_named_exprs(&c.value, out);
        }
        E::GeneratorExp(c) => {
            collect_comp_named_exprs(&c.generators, out);
            collect_named_exprs(&c.elt, out);
        }
        E::Await(a) => collect_named_exprs(&a.value, out),
        E::Yield(y) => {
            if let Some(v) = &y.value {
                collect_named_exprs(v, out);
            }
        }
        E::YieldFrom(y) => collect_named_exprs(&y.value, out),
        E::Compare(c) => {
            collect_named_exprs(&c.left, out);
            c.comparators
                .iter()
                .for_each(|comp| collect_named_exprs(comp, out));
        }
        E::Call(c) => {
            collect_named_exprs(&c.func, out);
            c.args.iter().for_each(|a| collect_named_exprs(a, out));
            c.keywords
                .iter()
                .for_each(|kw| collect_named_exprs(&kw.value, out));
        }
        E::FormattedValue(f) => {
            collect_named_exprs(&f.value, out);
            if let Some(spec) = &f.format_spec {
                collect_named_exprs(spec, out);
            }
        }
        E::JoinedStr(j) => j.values.iter().for_each(|v| collect_named_exprs(v, out)),
        E::Attribute(a) => collect_named_exprs(&a.value, out),
        E::Subscript(s) => {
            collect_named_exprs(&s.value, out);
            collect_named_exprs(&s.slice, out);
        }
        E::Starred(s) => collect_named_exprs(&s.value, out),
        E::Slice(s) => {
            if let Some(l) = &s.lower {
                collect_named_exprs(l, out);
            }
            if let Some(u) = &s.upper {
                collect_named_exprs(u, out);
            }
            if let Some(st) = &s.step {
                collect_named_exprs(st, out);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_top_try(
    body: &[S],
    handlers: &[ast::ExceptHandler],
    orelse: &[S],
    finalbody: &[S],
    ctx: (&[String], bool),
    name_to_idx: &BTreeMap<String, usize>,
    exports: &mut BTreeSet<String>,
    star_deps: &mut Vec<usize>,
) {
    collect_top_exports(body, ctx, name_to_idx, exports, star_deps);
    for ast::ExceptHandler::ExceptHandler(eh) in handlers {
        if let Some(name) = &eh.name
            && name.as_str() != "_"
        {
            exports.insert(name.as_str().to_owned());
        }
        collect_top_exports(&eh.body, ctx, name_to_idx, exports, star_deps);
    }
    collect_top_exports(orelse, ctx, name_to_idx, exports, star_deps);
    collect_top_exports(finalbody, ctx, name_to_idx, exports, star_deps);
}

fn collect_top_exports(
    stmts: &[S],
    ctx: (&[String], bool),
    name_to_idx: &BTreeMap<String, usize>,
    exports: &mut BTreeSet<String>,
    star_deps: &mut Vec<usize>,
) {
    for stmt in stmts {
        if is_type_checking_if(stmt) || is_main_guard_if(stmt) {
            continue;
        }
        match stmt {
            S::FunctionDef(f) => {
                if f.name.as_str() != "_" {
                    exports.insert(f.name.as_str().to_owned());
                }
            }
            S::AsyncFunctionDef(f) => {
                if f.name.as_str() != "_" {
                    exports.insert(f.name.as_str().to_owned());
                }
            }
            S::ClassDef(c) => {
                if c.name.as_str() != "_" {
                    exports.insert(c.name.as_str().to_owned());
                }
            }
            S::Assign(a) => {
                for t in &a.targets {
                    collect_target_names(t, exports);
                }
                collect_named_exprs(&a.value, exports);
            }
            S::AnnAssign(a) => {
                if let Some(v) = &a.value {
                    collect_target_names(&a.target, exports);
                    collect_named_exprs(v, exports);
                }
            }
            S::AugAssign(a) => {
                collect_target_names(&a.target, exports);
                collect_named_exprs(&a.value, exports);
            }
            S::TypeAlias(ta) => collect_target_names(&ta.name, exports),
            S::For(f) => {
                collect_target_names(&f.target, exports);
                collect_named_exprs(&f.iter, exports);
                collect_top_exports(&f.body, ctx, name_to_idx, exports, star_deps);
                collect_top_exports(&f.orelse, ctx, name_to_idx, exports, star_deps);
            }
            S::AsyncFor(f) => {
                collect_target_names(&f.target, exports);
                collect_named_exprs(&f.iter, exports);
                collect_top_exports(&f.body, ctx, name_to_idx, exports, star_deps);
                collect_top_exports(&f.orelse, ctx, name_to_idx, exports, star_deps);
            }
            S::While(w) => {
                collect_named_exprs(&w.test, exports);
                collect_top_exports(&w.body, ctx, name_to_idx, exports, star_deps);
                collect_top_exports(&w.orelse, ctx, name_to_idx, exports, star_deps);
            }
            S::If(i) => {
                collect_named_exprs(&i.test, exports);
                collect_top_exports(&i.body, ctx, name_to_idx, exports, star_deps);
                collect_top_exports(&i.orelse, ctx, name_to_idx, exports, star_deps);
            }
            S::With(w) => {
                for item in &w.items {
                    collect_named_exprs(&item.context_expr, exports);
                    if let Some(v) = &item.optional_vars {
                        collect_target_names(v, exports);
                    }
                }
                collect_top_exports(&w.body, ctx, name_to_idx, exports, star_deps);
            }
            S::AsyncWith(w) => {
                for item in &w.items {
                    collect_named_exprs(&item.context_expr, exports);
                    if let Some(v) = &item.optional_vars {
                        collect_target_names(v, exports);
                    }
                }
                collect_top_exports(&w.body, ctx, name_to_idx, exports, star_deps);
            }
            S::Try(t) => collect_top_try(
                &t.body,
                &t.handlers,
                &t.orelse,
                &t.finalbody,
                ctx,
                name_to_idx,
                exports,
                star_deps,
            ),
            S::TryStar(t) => collect_top_try(
                &t.body,
                &t.handlers,
                &t.orelse,
                &t.finalbody,
                ctx,
                name_to_idx,
                exports,
                star_deps,
            ),
            S::Match(m) => {
                collect_named_exprs(&m.subject, exports);
                for case in &m.cases {
                    collect_pattern_names(&case.pattern, exports);
                    if let Some(g) = &case.guard {
                        collect_named_exprs(g, exports);
                    }
                    collect_top_exports(&case.body, ctx, name_to_idx, exports, star_deps);
                }
            }
            S::Import(imp) => {
                for alias in &imp.names {
                    let bound = import_bound_name(alias);
                    if bound != "_" {
                        exports.insert(bound.to_owned());
                    }
                }
            }
            S::ImportFrom(imp) => {
                let level = imp.level.map(|l| l.to_u32()).unwrap_or(0);
                if level == 0 && imp.module.as_deref() == Some("__future__") {
                    continue;
                }
                let base_name = resolve_import_from_base(level, imp.module.as_deref(), Some(ctx))
                    .map(|p| p.join("."));
                let base_idx = base_name
                    .as_deref()
                    .and_then(|n| name_to_idx.get(n).copied());

                for alias in &imp.names {
                    let orig = alias.name.as_str();
                    if orig == "*" {
                        if let Some(dep_idx) = base_idx {
                            star_deps.push(dep_idx);
                        }
                        continue;
                    }
                    let is_sub = base_name
                        .as_deref()
                        .is_some_and(|b| name_to_idx.contains_key(&format!("{b}.{orig}")));
                    if level > 0 && base_idx.is_none() && !is_sub {
                        continue;
                    }
                    let bound = alias.asname.as_deref().unwrap_or(orig);
                    if bound != "_" {
                        exports.insert(bound.to_owned());
                    }
                }
            }
            S::Expr(e) => collect_named_exprs(&e.value, exports),
            _ => {}
        }
    }
}

fn import_bound_name(alias: &ast::Alias) -> &str {
    alias.asname.as_deref().unwrap_or_else(|| {
        alias
            .name
            .as_str()
            .split('.')
            .next()
            .unwrap_or(alias.name.as_str())
    })
}

fn collect_arg_names(args: &ast::Arguments, out: &mut BTreeSet<String>) {
    for a in args
        .posonlyargs
        .iter()
        .chain(&args.args)
        .chain(&args.kwonlyargs)
    {
        out.insert(a.def.arg.as_str().to_owned());
    }
    if let Some(v) = &args.vararg {
        out.insert(v.arg.as_str().to_owned());
    }
    if let Some(k) = &args.kwarg {
        out.insert(k.arg.as_str().to_owned());
    }
}

fn collect_direct_globals(stmts: &[S], out: &mut BTreeSet<String>) {
    for stmt in stmts {
        match stmt {
            S::Global(g) => {
                for n in &g.names {
                    out.insert(n.as_str().to_owned());
                }
            }
            S::FunctionDef(_) | S::AsyncFunctionDef(_) | S::ClassDef(_) => {}
            S::If(i) => {
                collect_direct_globals(&i.body, out);
                collect_direct_globals(&i.orelse, out);
            }
            S::For(f) => {
                collect_direct_globals(&f.body, out);
                collect_direct_globals(&f.orelse, out);
            }
            S::AsyncFor(f) => {
                collect_direct_globals(&f.body, out);
                collect_direct_globals(&f.orelse, out);
            }
            S::While(w) => {
                collect_direct_globals(&w.body, out);
                collect_direct_globals(&w.orelse, out);
            }
            S::With(w) => collect_direct_globals(&w.body, out),
            S::AsyncWith(w) => collect_direct_globals(&w.body, out),
            S::Try(t) => {
                collect_direct_globals(&t.body, out);
                for ast::ExceptHandler::ExceptHandler(eh) in &t.handlers {
                    collect_direct_globals(&eh.body, out);
                }
                collect_direct_globals(&t.orelse, out);
                collect_direct_globals(&t.finalbody, out);
            }
            S::TryStar(t) => {
                collect_direct_globals(&t.body, out);
                for ast::ExceptHandler::ExceptHandler(eh) in &t.handlers {
                    collect_direct_globals(&eh.body, out);
                }
                collect_direct_globals(&t.orelse, out);
                collect_direct_globals(&t.finalbody, out);
            }
            S::Match(m) => {
                for case in &m.cases {
                    collect_direct_globals(&case.body, out);
                }
            }
            _ => {}
        }
    }
}

fn collect_fn_scope(
    args: &ast::Arguments,
    body: &[S],
    parent_shadowed: &BTreeSet<String>,
) -> BTreeSet<String> {
    let mut assigned = BTreeSet::new();
    let mut globals = BTreeSet::new();
    let mut nonlocals = BTreeSet::new();
    collect_arg_names(args, &mut assigned);
    collect_fn_body_bindings(body, &mut assigned, &mut globals, &mut nonlocals);

    let mut shadowed = parent_shadowed.clone();
    shadowed.extend(assigned);
    shadowed.extend(nonlocals);
    for g in &globals {
        shadowed.remove(g);
    }
    shadowed
}

fn collect_fn_try(
    body: &[S],
    handlers: &[ast::ExceptHandler],
    orelse: &[S],
    finalbody: &[S],
    assigned: &mut BTreeSet<String>,
    globals: &mut BTreeSet<String>,
    nonlocals: &mut BTreeSet<String>,
) {
    collect_fn_body_bindings(body, assigned, globals, nonlocals);
    for ast::ExceptHandler::ExceptHandler(eh) in handlers {
        if let Some(name) = &eh.name {
            assigned.insert(name.as_str().to_owned());
        }
        collect_fn_body_bindings(&eh.body, assigned, globals, nonlocals);
    }
    collect_fn_body_bindings(orelse, assigned, globals, nonlocals);
    collect_fn_body_bindings(finalbody, assigned, globals, nonlocals);
}

fn collect_fn_body_bindings(
    stmts: &[S],
    assigned: &mut BTreeSet<String>,
    globals: &mut BTreeSet<String>,
    nonlocals: &mut BTreeSet<String>,
) {
    for stmt in stmts {
        match stmt {
            S::FunctionDef(f) => {
                assigned.insert(f.name.as_str().to_owned());
            }
            S::AsyncFunctionDef(f) => {
                assigned.insert(f.name.as_str().to_owned());
            }
            S::ClassDef(c) => {
                assigned.insert(c.name.as_str().to_owned());
            }
            S::Global(g) => {
                for n in &g.names {
                    globals.insert(n.as_str().to_owned());
                }
            }
            S::Nonlocal(nl) => {
                for n in &nl.names {
                    nonlocals.insert(n.as_str().to_owned());
                }
            }
            S::Assign(a) => {
                for t in &a.targets {
                    collect_target_names(t, assigned);
                }
                collect_named_exprs(&a.value, assigned);
            }
            S::AnnAssign(a) => {
                collect_target_names(&a.target, assigned);
                if let Some(v) = &a.value {
                    collect_named_exprs(v, assigned);
                }
            }
            S::AugAssign(a) => {
                collect_target_names(&a.target, assigned);
                collect_named_exprs(&a.value, assigned);
            }
            S::Delete(d) => {
                for t in &d.targets {
                    collect_target_names(t, assigned);
                }
            }
            S::TypeAlias(ta) => collect_target_names(&ta.name, assigned),
            S::For(f) => {
                collect_target_names(&f.target, assigned);
                collect_named_exprs(&f.iter, assigned);
                collect_fn_body_bindings(&f.body, assigned, globals, nonlocals);
                collect_fn_body_bindings(&f.orelse, assigned, globals, nonlocals);
            }
            S::AsyncFor(f) => {
                collect_target_names(&f.target, assigned);
                collect_named_exprs(&f.iter, assigned);
                collect_fn_body_bindings(&f.body, assigned, globals, nonlocals);
                collect_fn_body_bindings(&f.orelse, assigned, globals, nonlocals);
            }
            S::While(w) => {
                collect_named_exprs(&w.test, assigned);
                collect_fn_body_bindings(&w.body, assigned, globals, nonlocals);
                collect_fn_body_bindings(&w.orelse, assigned, globals, nonlocals);
            }
            S::If(i) => {
                collect_named_exprs(&i.test, assigned);
                collect_fn_body_bindings(&i.body, assigned, globals, nonlocals);
                collect_fn_body_bindings(&i.orelse, assigned, globals, nonlocals);
            }
            S::With(w) => {
                for item in &w.items {
                    collect_named_exprs(&item.context_expr, assigned);
                    if let Some(v) = &item.optional_vars {
                        collect_target_names(v, assigned);
                    }
                }
                collect_fn_body_bindings(&w.body, assigned, globals, nonlocals);
            }
            S::AsyncWith(w) => {
                for item in &w.items {
                    collect_named_exprs(&item.context_expr, assigned);
                    if let Some(v) = &item.optional_vars {
                        collect_target_names(v, assigned);
                    }
                }
                collect_fn_body_bindings(&w.body, assigned, globals, nonlocals);
            }
            S::Try(t) => collect_fn_try(
                &t.body,
                &t.handlers,
                &t.orelse,
                &t.finalbody,
                assigned,
                globals,
                nonlocals,
            ),
            S::TryStar(t) => collect_fn_try(
                &t.body,
                &t.handlers,
                &t.orelse,
                &t.finalbody,
                assigned,
                globals,
                nonlocals,
            ),
            S::Match(m) => {
                collect_named_exprs(&m.subject, assigned);
                for case in &m.cases {
                    collect_pattern_names(&case.pattern, assigned);
                    if let Some(g) = &case.guard {
                        collect_named_exprs(g, assigned);
                    }
                    collect_fn_body_bindings(&case.body, assigned, globals, nonlocals);
                }
            }
            S::Import(imp) => {
                for alias in &imp.names {
                    assigned.insert(import_bound_name(alias).to_owned());
                }
            }
            S::ImportFrom(imp) => {
                for alias in &imp.names {
                    let orig = alias.name.as_str();
                    if orig != "*" {
                        assigned.insert(alias.asname.as_deref().unwrap_or(orig).to_owned());
                    }
                }
            }
            S::Return(r) => {
                if let Some(v) = &r.value {
                    collect_named_exprs(v, assigned);
                }
            }
            S::Raise(r) => {
                if let Some(e) = &r.exc {
                    collect_named_exprs(e, assigned);
                }
                if let Some(c) = &r.cause {
                    collect_named_exprs(c, assigned);
                }
            }
            S::Assert(a) => {
                collect_named_exprs(&a.test, assigned);
                if let Some(m) = &a.msg {
                    collect_named_exprs(m, assigned);
                }
            }
            S::Expr(e) => collect_named_exprs(&e.value, assigned),
            S::Pass(_) | S::Break(_) | S::Continue(_) => {}
        }
    }
}

// ============================================================================
// Phase 3 & 4: AST Rewriting (Library Isolation & Import Substitution)
// ============================================================================

struct BundleView<'a> {
    modules: &'a [LoadedModule],
    name_to_idx: &'a BTreeMap<String, usize>,
}

struct LibCtx<'a> {
    idx: usize,
    parts: &'a [String],
    is_pkg: bool,
    exports: &'a BTreeSet<String>,
}

#[derive(Clone, Copy)]
enum ImportTargetMode<'a> {
    /// User suite: never rename target variables or non-pylib imports.
    User,
    /// Library top-level: mangle exported target names and isolate non-pylib aliases.
    LibTop(&'a LibCtx<'a>),
    /// Library function body: mangle only if unshadowed global export; leave non-pylib untouched.
    LibFn(&'a LibCtx<'a>, &'a BTreeSet<String>),
    /// Library class body: mangle only explicit `global` exports; leave non-pylib untouched.
    LibClass(&'a LibCtx<'a>, &'a BTreeSet<String>),
}

impl<'a> ImportTargetMode<'a> {
    fn resolve_ctx(&self) -> Option<(&[String], bool)> {
        match self {
            ImportTargetMode::User => None,
            ImportTargetMode::LibTop(lib)
            | ImportTargetMode::LibFn(lib, _)
            | ImportTargetMode::LibClass(lib, _) => Some((lib.parts, lib.is_pkg)),
        }
    }

    fn bind_name(&self, local: &str) -> String {
        match self {
            ImportTargetMode::User => local.to_owned(),
            ImportTargetMode::LibTop(lib) => {
                if lib.exports.contains(local) {
                    mangle(lib.idx, local)
                } else {
                    local.to_owned()
                }
            }
            ImportTargetMode::LibFn(lib, shadowed) => {
                if !shadowed.contains(local) && lib.exports.contains(local) {
                    mangle(lib.idx, local)
                } else {
                    local.to_owned()
                }
            }
            ImportTargetMode::LibClass(lib, class_globals) => {
                if class_globals.contains(local) && lib.exports.contains(local) {
                    mangle(lib.idx, local)
                } else {
                    local.to_owned()
                }
            }
        }
    }

    fn isolate_non_pylib(&self) -> Option<&'a LibCtx<'a>> {
        match self {
            ImportTargetMode::LibTop(lib) => Some(lib),
            _ => None,
        }
    }
}

fn rewrite_block(stmts: Vec<S>, f: impl FnOnce(Vec<S>) -> Vec<S>) -> Vec<S> {
    let was_non_empty = !stmts.is_empty();
    let mut out = f(stmts);
    if was_non_empty && out.is_empty() {
        out.push(make_pass());
    }
    out
}

fn rewrite_import_stmt(
    imp: ast::StmtImport,
    view: &BundleView<'_>,
    mode: ImportTargetMode<'_>,
) -> Vec<S> {
    let mut out = Vec::new();
    let mut remaining = Vec::new();
    let mut changed = false;

    for mut alias in imp.names {
        let full = alias.name.as_str().to_owned();
        if let Some(asname) = alias.asname.as_deref() {
            if let Some(&target_idx) = view.name_to_idx.get(&full) {
                changed = true;
                let target = mode.bind_name(asname);
                out.push(make_assign_name(
                    target,
                    make_name(mod_var(target_idx), ast::ExprContext::Load),
                ));
            } else {
                if let Some(lib) = mode.isolate_non_pylib()
                    && lib.exports.contains(asname)
                {
                    alias.asname = Some(ast::Identifier::new(mangle(lib.idx, asname)));
                    changed = true;
                }
                remaining.push(alias);
            }
        } else {
            let root = full.split('.').next().unwrap_or(&full);
            if view.name_to_idx.contains_key(&full)
                && let Some(&root_idx) = view.name_to_idx.get(root)
            {
                changed = true;
                let target = mode.bind_name(root);
                out.push(make_assign_name(
                    target,
                    make_name(mod_var(root_idx), ast::ExprContext::Load),
                ));
            } else {
                if let Some(lib) = mode.isolate_non_pylib()
                    && lib.exports.contains(root)
                {
                    // `import a.b` binds `a`, not `a.b`, so isolate as `import a as __pylib_i_a`.
                    alias.name = ast::Identifier::new(root);
                    alias.asname = Some(ast::Identifier::new(mangle(lib.idx, root)));
                    changed = true;
                }
                remaining.push(alias);
            }
        }
    }

    if !changed {
        return vec![S::Import(ast::StmtImport {
            range: imp.range,
            names: remaining,
        })];
    }

    let mut stmts = Vec::new();
    if !remaining.is_empty() {
        stmts.push(S::Import(ast::StmtImport {
            range: imp.range,
            names: remaining,
        }));
    }
    stmts.extend(out);
    stmts
}

fn rewrite_import_from_stmt(
    imp: ast::StmtImportFrom,
    view: &BundleView<'_>,
    mode: ImportTargetMode<'_>,
) -> Vec<S> {
    let level = imp.level.map(|l| l.to_u32()).unwrap_or(0);
    if level == 0 && imp.module.as_deref() == Some("__future__") {
        return vec![S::ImportFrom(imp)];
    }

    let base_name = resolve_import_from_base(level, imp.module.as_deref(), mode.resolve_ctx())
        .map(|p| p.join("."));
    let base_idx = base_name
        .as_deref()
        .and_then(|n| view.name_to_idx.get(n).copied());

    let mut out = Vec::new();
    let mut remaining = Vec::new();
    let mut changed = false;

    for mut alias in imp.names {
        let orig = alias.name.as_str().to_owned();
        if orig == "*" {
            if let Some(dep_idx) = base_idx {
                changed = true;
                for exp in &view.modules[dep_idx].exports {
                    if !exp.starts_with('_') {
                        let target = mode.bind_name(exp);
                        out.push(make_assign_name(
                            target,
                            make_name(mangle(dep_idx, exp), ast::ExprContext::Load),
                        ));
                    }
                }
            } else {
                remaining.push(alias);
            }
            continue;
        }

        let local = alias.asname.as_deref().unwrap_or(&orig).to_owned();
        let sub_idx = base_name
            .as_deref()
            .and_then(|b| view.name_to_idx.get(&format!("{b}.{orig}")).copied());

        if let Some(sub_idx) = sub_idx {
            changed = true;
            let target = mode.bind_name(&local);
            out.push(make_assign_name(
                target,
                make_name(mod_var(sub_idx), ast::ExprContext::Load),
            ));
        } else if let Some(dep_idx) = base_idx {
            changed = true;
            let target = mode.bind_name(&local);
            let rhs = if view.modules[dep_idx].exports.contains(&orig) {
                make_name(mangle(dep_idx, &orig), ast::ExprContext::Load)
            } else {
                make_attr(
                    make_name(mod_var(dep_idx), ast::ExprContext::Load),
                    &orig,
                    ast::ExprContext::Load,
                )
            };
            out.push(make_assign_name(target, rhs));
        } else {
            if level == 0
                && let Some(lib) = mode.isolate_non_pylib()
                && lib.exports.contains(&local)
            {
                alias.asname = Some(ast::Identifier::new(mangle(lib.idx, &local)));
                changed = true;
            }
            remaining.push(alias);
        }
    }

    if !changed {
        return vec![S::ImportFrom(ast::StmtImportFrom {
            range: imp.range,
            module: imp.module,
            names: remaining,
            level: imp.level,
        })];
    }

    let mut stmts = Vec::new();
    if !remaining.is_empty() {
        stmts.push(S::ImportFrom(ast::StmtImportFrom {
            range: imp.range,
            module: imp.module,
            names: remaining,
            level: imp.level,
        }));
    }
    stmts.extend(out);
    stmts
}

// ---------- User Suite Rewriter (preserves all original TextRanges) ----------

fn rewrite_user_try(
    body: &mut Vec<S>,
    handlers: &mut [ast::ExceptHandler],
    orelse: &mut Vec<S>,
    finalbody: &mut Vec<S>,
    view: &BundleView<'_>,
) {
    *body = rewrite_block(std::mem::take(body), |b| rewrite_user_stmts(b, view));
    for ast::ExceptHandler::ExceptHandler(eh) in handlers {
        eh.body = rewrite_block(std::mem::take(&mut eh.body), |b| {
            rewrite_user_stmts(b, view)
        });
    }
    *orelse = rewrite_block(std::mem::take(orelse), |b| rewrite_user_stmts(b, view));
    *finalbody = rewrite_block(std::mem::take(finalbody), |b| rewrite_user_stmts(b, view));
}

fn rewrite_user_stmts(stmts: Vec<S>, view: &BundleView<'_>) -> Vec<S> {
    let mut out = Vec::with_capacity(stmts.len());
    for stmt in stmts {
        if is_type_checking_if(&stmt) {
            out.push(stmt);
            continue;
        }
        match stmt {
            S::Import(imp) => out.extend(rewrite_import_stmt(imp, view, ImportTargetMode::User)),
            S::ImportFrom(imp) => {
                out.extend(rewrite_import_from_stmt(imp, view, ImportTargetMode::User));
            }
            S::FunctionDef(mut f) => {
                f.body = rewrite_block(f.body, |b| rewrite_user_stmts(b, view));
                out.push(S::FunctionDef(f));
            }
            S::AsyncFunctionDef(mut f) => {
                f.body = rewrite_block(f.body, |b| rewrite_user_stmts(b, view));
                out.push(S::AsyncFunctionDef(f));
            }
            S::ClassDef(mut c) => {
                c.body = rewrite_block(c.body, |b| rewrite_user_stmts(b, view));
                out.push(S::ClassDef(c));
            }
            S::If(mut i) => {
                i.body = rewrite_block(i.body, |b| rewrite_user_stmts(b, view));
                i.orelse = rewrite_block(i.orelse, |b| rewrite_user_stmts(b, view));
                out.push(S::If(i));
            }
            S::For(mut f) => {
                f.body = rewrite_block(f.body, |b| rewrite_user_stmts(b, view));
                f.orelse = rewrite_block(f.orelse, |b| rewrite_user_stmts(b, view));
                out.push(S::For(f));
            }
            S::AsyncFor(mut f) => {
                f.body = rewrite_block(f.body, |b| rewrite_user_stmts(b, view));
                f.orelse = rewrite_block(f.orelse, |b| rewrite_user_stmts(b, view));
                out.push(S::AsyncFor(f));
            }
            S::While(mut w) => {
                w.body = rewrite_block(w.body, |b| rewrite_user_stmts(b, view));
                w.orelse = rewrite_block(w.orelse, |b| rewrite_user_stmts(b, view));
                out.push(S::While(w));
            }
            S::With(mut w) => {
                w.body = rewrite_block(w.body, |b| rewrite_user_stmts(b, view));
                out.push(S::With(w));
            }
            S::AsyncWith(mut w) => {
                w.body = rewrite_block(w.body, |b| rewrite_user_stmts(b, view));
                out.push(S::AsyncWith(w));
            }
            S::Try(mut t) => {
                rewrite_user_try(
                    &mut t.body,
                    &mut t.handlers,
                    &mut t.orelse,
                    &mut t.finalbody,
                    view,
                );
                out.push(S::Try(t));
            }
            S::TryStar(mut t) => {
                rewrite_user_try(
                    &mut t.body,
                    &mut t.handlers,
                    &mut t.orelse,
                    &mut t.finalbody,
                    view,
                );
                out.push(S::TryStar(t));
            }
            S::Match(mut m) => {
                for case in &mut m.cases {
                    case.body = rewrite_block(std::mem::take(&mut case.body), |b| {
                        rewrite_user_stmts(b, view)
                    });
                }
                out.push(S::Match(m));
            }
            other => out.push(other),
        }
    }
    out
}

// ---------- Library Module Rewriter ----------

#[allow(clippy::too_many_arguments)]
fn rewrite_lib_try(
    body: &mut Vec<S>,
    handlers: &mut [ast::ExceptHandler],
    orelse: &mut Vec<S>,
    finalbody: &mut Vec<S>,
    view: &BundleView<'_>,
    lib: &LibCtx<'_>,
    shadowed: &BTreeSet<String>,
    is_top: bool,
) {
    *body = rewrite_block(std::mem::take(body), |b| {
        rewrite_lib_stmts(b, view, lib, shadowed, is_top)
    });
    for ast::ExceptHandler::ExceptHandler(eh) in handlers {
        if let Some(ty) = &mut eh.type_ {
            rewrite_expr(ty, lib, shadowed);
        }
        if let Some(name) = &mut eh.name
            && !shadowed.contains(name.as_str())
            && lib.exports.contains(name.as_str())
        {
            *name = ast::Identifier::new(mangle(lib.idx, name.as_str()));
        }
        eh.body = rewrite_block(std::mem::take(&mut eh.body), |b| {
            rewrite_lib_stmts(b, view, lib, shadowed, is_top)
        });
    }
    *orelse = rewrite_block(std::mem::take(orelse), |b| {
        rewrite_lib_stmts(b, view, lib, shadowed, is_top)
    });
    *finalbody = rewrite_block(std::mem::take(finalbody), |b| {
        rewrite_lib_stmts(b, view, lib, shadowed, is_top)
    });
}

fn rewrite_lib_stmts(
    stmts: Vec<S>,
    view: &BundleView<'_>,
    lib: &LibCtx<'_>,
    shadowed: &BTreeSet<String>,
    is_top: bool,
) -> Vec<S> {
    let imp_mode = if is_top {
        ImportTargetMode::LibTop(lib)
    } else {
        ImportTargetMode::LibFn(lib, shadowed)
    };
    let mut out = Vec::with_capacity(stmts.len());

    for stmt in stmts {
        if is_top && (is_type_checking_if(&stmt) || is_main_guard_if(&stmt)) {
            continue;
        }
        match stmt {
            S::Import(imp) => out.extend(rewrite_import_stmt(imp, view, imp_mode)),
            S::ImportFrom(imp) => out.extend(rewrite_import_from_stmt(imp, view, imp_mode)),
            S::FunctionDef(mut f) => {
                if !shadowed.contains(f.name.as_str()) && lib.exports.contains(f.name.as_str()) {
                    f.name = ast::Identifier::new(mangle(lib.idx, f.name.as_str()));
                }
                rewrite_fn_def(
                    &mut f.decorator_list,
                    &mut f.type_params,
                    &mut f.args,
                    &mut f.returns,
                    &mut f.body,
                    view,
                    lib,
                    shadowed,
                    shadowed,
                );
                out.push(S::FunctionDef(f));
            }
            S::AsyncFunctionDef(mut f) => {
                if !shadowed.contains(f.name.as_str()) && lib.exports.contains(f.name.as_str()) {
                    f.name = ast::Identifier::new(mangle(lib.idx, f.name.as_str()));
                }
                rewrite_fn_def(
                    &mut f.decorator_list,
                    &mut f.type_params,
                    &mut f.args,
                    &mut f.returns,
                    &mut f.body,
                    view,
                    lib,
                    shadowed,
                    shadowed,
                );
                out.push(S::AsyncFunctionDef(f));
            }
            S::ClassDef(mut c) => {
                if !shadowed.contains(c.name.as_str()) && lib.exports.contains(c.name.as_str()) {
                    c.name = ast::Identifier::new(mangle(lib.idx, c.name.as_str()));
                }
                rewrite_class_def(&mut c, view, lib, shadowed, shadowed);
                out.push(S::ClassDef(c));
            }
            S::If(mut i) => {
                rewrite_expr(&mut i.test, lib, shadowed);
                i.body = rewrite_block(i.body, |b| {
                    rewrite_lib_stmts(b, view, lib, shadowed, is_top)
                });
                i.orelse = rewrite_block(i.orelse, |b| {
                    rewrite_lib_stmts(b, view, lib, shadowed, is_top)
                });
                out.push(S::If(i));
            }
            S::For(mut f) => {
                rewrite_expr(&mut f.target, lib, shadowed);
                rewrite_expr(&mut f.iter, lib, shadowed);
                f.body = rewrite_block(f.body, |b| {
                    rewrite_lib_stmts(b, view, lib, shadowed, is_top)
                });
                f.orelse = rewrite_block(f.orelse, |b| {
                    rewrite_lib_stmts(b, view, lib, shadowed, is_top)
                });
                out.push(S::For(f));
            }
            S::AsyncFor(mut f) => {
                rewrite_expr(&mut f.target, lib, shadowed);
                rewrite_expr(&mut f.iter, lib, shadowed);
                f.body = rewrite_block(f.body, |b| {
                    rewrite_lib_stmts(b, view, lib, shadowed, is_top)
                });
                f.orelse = rewrite_block(f.orelse, |b| {
                    rewrite_lib_stmts(b, view, lib, shadowed, is_top)
                });
                out.push(S::AsyncFor(f));
            }
            S::While(mut w) => {
                rewrite_expr(&mut w.test, lib, shadowed);
                w.body = rewrite_block(w.body, |b| {
                    rewrite_lib_stmts(b, view, lib, shadowed, is_top)
                });
                w.orelse = rewrite_block(w.orelse, |b| {
                    rewrite_lib_stmts(b, view, lib, shadowed, is_top)
                });
                out.push(S::While(w));
            }
            S::With(mut w) => {
                for item in &mut w.items {
                    rewrite_expr(&mut item.context_expr, lib, shadowed);
                    if let Some(v) = &mut item.optional_vars {
                        rewrite_expr(v, lib, shadowed);
                    }
                }
                w.body = rewrite_block(w.body, |b| {
                    rewrite_lib_stmts(b, view, lib, shadowed, is_top)
                });
                out.push(S::With(w));
            }
            S::AsyncWith(mut w) => {
                for item in &mut w.items {
                    rewrite_expr(&mut item.context_expr, lib, shadowed);
                    if let Some(v) = &mut item.optional_vars {
                        rewrite_expr(v, lib, shadowed);
                    }
                }
                w.body = rewrite_block(w.body, |b| {
                    rewrite_lib_stmts(b, view, lib, shadowed, is_top)
                });
                out.push(S::AsyncWith(w));
            }
            S::Try(mut t) => {
                rewrite_lib_try(
                    &mut t.body,
                    &mut t.handlers,
                    &mut t.orelse,
                    &mut t.finalbody,
                    view,
                    lib,
                    shadowed,
                    is_top,
                );
                out.push(S::Try(t));
            }
            S::TryStar(mut t) => {
                rewrite_lib_try(
                    &mut t.body,
                    &mut t.handlers,
                    &mut t.orelse,
                    &mut t.finalbody,
                    view,
                    lib,
                    shadowed,
                    is_top,
                );
                out.push(S::TryStar(t));
            }
            S::Match(mut m) => {
                rewrite_expr(&mut m.subject, lib, shadowed);
                for case in &mut m.cases {
                    rewrite_pattern(&mut case.pattern, lib, shadowed, true);
                    if let Some(g) = &mut case.guard {
                        rewrite_expr(g, lib, shadowed);
                    }
                    case.body = rewrite_block(std::mem::take(&mut case.body), |b| {
                        rewrite_lib_stmts(b, view, lib, shadowed, is_top)
                    });
                }
                out.push(S::Match(m));
            }
            mut other => {
                rewrite_simple_stmt(&mut other, lib, shadowed);
                out.push(other);
            }
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn rewrite_lib_class_try(
    body: &mut Vec<S>,
    handlers: &mut [ast::ExceptHandler],
    orelse: &mut Vec<S>,
    finalbody: &mut Vec<S>,
    view: &BundleView<'_>,
    lib: &LibCtx<'_>,
    enclosing_shadowed: &BTreeSet<String>,
    class_globals: &BTreeSet<String>,
    class_shadowed: &mut BTreeSet<String>,
) {
    *body = rewrite_block(std::mem::take(body), |b| {
        rewrite_lib_class_stmts(
            b,
            view,
            lib,
            enclosing_shadowed,
            class_globals,
            class_shadowed,
        )
    });
    for ast::ExceptHandler::ExceptHandler(eh) in handlers {
        if let Some(ty) = &mut eh.type_ {
            rewrite_expr(ty, lib, class_shadowed);
        }
        if let Some(name) = &mut eh.name {
            if class_globals.contains(name.as_str()) && lib.exports.contains(name.as_str()) {
                *name = ast::Identifier::new(mangle(lib.idx, name.as_str()));
            } else {
                class_shadowed.insert(name.as_str().to_owned());
            }
        }
        eh.body = rewrite_block(std::mem::take(&mut eh.body), |b| {
            rewrite_lib_class_stmts(
                b,
                view,
                lib,
                enclosing_shadowed,
                class_globals,
                class_shadowed,
            )
        });
    }
    *orelse = rewrite_block(std::mem::take(orelse), |b| {
        rewrite_lib_class_stmts(
            b,
            view,
            lib,
            enclosing_shadowed,
            class_globals,
            class_shadowed,
        )
    });
    *finalbody = rewrite_block(std::mem::take(finalbody), |b| {
        rewrite_lib_class_stmts(
            b,
            view,
            lib,
            enclosing_shadowed,
            class_globals,
            class_shadowed,
        )
    });
}

fn rewrite_lib_class_stmts(
    stmts: Vec<S>,
    view: &BundleView<'_>,
    lib: &LibCtx<'_>,
    enclosing_shadowed: &BTreeSet<String>,
    class_globals: &BTreeSet<String>,
    class_shadowed: &mut BTreeSet<String>,
) -> Vec<S> {
    let mut out = Vec::with_capacity(stmts.len());
    for stmt in stmts {
        match stmt {
            S::Import(imp) => {
                for alias in &imp.names {
                    let bound = import_bound_name(alias);
                    if !class_globals.contains(bound) {
                        class_shadowed.insert(bound.to_owned());
                    }
                }
                out.extend(rewrite_import_stmt(
                    imp,
                    view,
                    ImportTargetMode::LibClass(lib, class_globals),
                ));
            }
            S::ImportFrom(imp) => {
                for alias in &imp.names {
                    let orig = alias.name.as_str();
                    if orig != "*" {
                        let bound = alias.asname.as_deref().unwrap_or(orig);
                        if !class_globals.contains(bound) {
                            class_shadowed.insert(bound.to_owned());
                        }
                    }
                }
                out.extend(rewrite_import_from_stmt(
                    imp,
                    view,
                    ImportTargetMode::LibClass(lib, class_globals),
                ));
            }
            S::FunctionDef(mut f) => {
                // Method name is never renamed; signature sees class scope, body skips class scope.
                rewrite_fn_def(
                    &mut f.decorator_list,
                    &mut f.type_params,
                    &mut f.args,
                    &mut f.returns,
                    &mut f.body,
                    view,
                    lib,
                    class_shadowed,
                    enclosing_shadowed,
                );
                class_shadowed.insert(f.name.as_str().to_owned());
                out.push(S::FunctionDef(f));
            }
            S::AsyncFunctionDef(mut f) => {
                rewrite_fn_def(
                    &mut f.decorator_list,
                    &mut f.type_params,
                    &mut f.args,
                    &mut f.returns,
                    &mut f.body,
                    view,
                    lib,
                    class_shadowed,
                    enclosing_shadowed,
                );
                class_shadowed.insert(f.name.as_str().to_owned());
                out.push(S::AsyncFunctionDef(f));
            }
            S::ClassDef(mut c) => {
                // Nested class name is a class attribute and is never renamed.
                rewrite_class_def(&mut c, view, lib, class_shadowed, enclosing_shadowed);
                class_shadowed.insert(c.name.as_str().to_owned());
                out.push(S::ClassDef(c));
            }
            S::Assign(mut a) => {
                rewrite_expr(&mut a.value, lib, class_shadowed);
                for t in &mut a.targets {
                    rewrite_class_target(t, lib, class_shadowed, class_globals);
                    add_non_global_targets(t, class_globals, class_shadowed);
                }
                out.push(S::Assign(a));
            }
            S::AnnAssign(mut a) => {
                rewrite_expr(&mut a.annotation, lib, class_shadowed);
                if let Some(v) = &mut a.value {
                    rewrite_expr(v, lib, class_shadowed);
                }
                rewrite_class_target(&mut a.target, lib, class_shadowed, class_globals);
                add_non_global_targets(&a.target, class_globals, class_shadowed);
                out.push(S::AnnAssign(a));
            }
            S::AugAssign(mut a) => {
                rewrite_expr(&mut a.value, lib, class_shadowed);
                rewrite_class_target(&mut a.target, lib, class_shadowed, class_globals);
                add_non_global_targets(&a.target, class_globals, class_shadowed);
                out.push(S::AugAssign(a));
            }
            S::If(mut i) => {
                rewrite_expr(&mut i.test, lib, class_shadowed);
                i.body = rewrite_block(i.body, |b| {
                    rewrite_lib_class_stmts(
                        b,
                        view,
                        lib,
                        enclosing_shadowed,
                        class_globals,
                        class_shadowed,
                    )
                });
                i.orelse = rewrite_block(i.orelse, |b| {
                    rewrite_lib_class_stmts(
                        b,
                        view,
                        lib,
                        enclosing_shadowed,
                        class_globals,
                        class_shadowed,
                    )
                });
                out.push(S::If(i));
            }
            S::For(mut f) => {
                rewrite_expr(&mut f.iter, lib, class_shadowed);
                rewrite_class_target(&mut f.target, lib, class_shadowed, class_globals);
                add_non_global_targets(&f.target, class_globals, class_shadowed);
                f.body = rewrite_block(f.body, |b| {
                    rewrite_lib_class_stmts(
                        b,
                        view,
                        lib,
                        enclosing_shadowed,
                        class_globals,
                        class_shadowed,
                    )
                });
                f.orelse = rewrite_block(f.orelse, |b| {
                    rewrite_lib_class_stmts(
                        b,
                        view,
                        lib,
                        enclosing_shadowed,
                        class_globals,
                        class_shadowed,
                    )
                });
                out.push(S::For(f));
            }
            S::AsyncFor(mut f) => {
                rewrite_expr(&mut f.iter, lib, class_shadowed);
                rewrite_class_target(&mut f.target, lib, class_shadowed, class_globals);
                add_non_global_targets(&f.target, class_globals, class_shadowed);
                f.body = rewrite_block(f.body, |b| {
                    rewrite_lib_class_stmts(
                        b,
                        view,
                        lib,
                        enclosing_shadowed,
                        class_globals,
                        class_shadowed,
                    )
                });
                f.orelse = rewrite_block(f.orelse, |b| {
                    rewrite_lib_class_stmts(
                        b,
                        view,
                        lib,
                        enclosing_shadowed,
                        class_globals,
                        class_shadowed,
                    )
                });
                out.push(S::AsyncFor(f));
            }
            S::While(mut w) => {
                rewrite_expr(&mut w.test, lib, class_shadowed);
                w.body = rewrite_block(w.body, |b| {
                    rewrite_lib_class_stmts(
                        b,
                        view,
                        lib,
                        enclosing_shadowed,
                        class_globals,
                        class_shadowed,
                    )
                });
                w.orelse = rewrite_block(w.orelse, |b| {
                    rewrite_lib_class_stmts(
                        b,
                        view,
                        lib,
                        enclosing_shadowed,
                        class_globals,
                        class_shadowed,
                    )
                });
                out.push(S::While(w));
            }
            S::With(mut w) => {
                for item in &mut w.items {
                    rewrite_expr(&mut item.context_expr, lib, class_shadowed);
                    if let Some(v) = &mut item.optional_vars {
                        rewrite_class_target(v, lib, class_shadowed, class_globals);
                        add_non_global_targets(v, class_globals, class_shadowed);
                    }
                }
                w.body = rewrite_block(w.body, |b| {
                    rewrite_lib_class_stmts(
                        b,
                        view,
                        lib,
                        enclosing_shadowed,
                        class_globals,
                        class_shadowed,
                    )
                });
                out.push(S::With(w));
            }
            S::AsyncWith(mut w) => {
                for item in &mut w.items {
                    rewrite_expr(&mut item.context_expr, lib, class_shadowed);
                    if let Some(v) = &mut item.optional_vars {
                        rewrite_class_target(v, lib, class_shadowed, class_globals);
                        add_non_global_targets(v, class_globals, class_shadowed);
                    }
                }
                w.body = rewrite_block(w.body, |b| {
                    rewrite_lib_class_stmts(
                        b,
                        view,
                        lib,
                        enclosing_shadowed,
                        class_globals,
                        class_shadowed,
                    )
                });
                out.push(S::AsyncWith(w));
            }
            S::Try(mut t) => {
                rewrite_lib_class_try(
                    &mut t.body,
                    &mut t.handlers,
                    &mut t.orelse,
                    &mut t.finalbody,
                    view,
                    lib,
                    enclosing_shadowed,
                    class_globals,
                    class_shadowed,
                );
                out.push(S::Try(t));
            }
            S::TryStar(mut t) => {
                rewrite_lib_class_try(
                    &mut t.body,
                    &mut t.handlers,
                    &mut t.orelse,
                    &mut t.finalbody,
                    view,
                    lib,
                    enclosing_shadowed,
                    class_globals,
                    class_shadowed,
                );
                out.push(S::TryStar(t));
            }
            S::Match(mut m) => {
                rewrite_expr(&mut m.subject, lib, class_shadowed);
                for case in &mut m.cases {
                    rewrite_pattern(&mut case.pattern, lib, class_shadowed, false);
                    let mut pat_names = BTreeSet::new();
                    collect_pattern_names(&case.pattern, &mut pat_names);
                    for n in pat_names {
                        if !class_globals.contains(&n) {
                            class_shadowed.insert(n);
                        }
                    }
                    if let Some(g) = &mut case.guard {
                        rewrite_expr(g, lib, class_shadowed);
                    }
                    case.body = rewrite_block(std::mem::take(&mut case.body), |b| {
                        rewrite_lib_class_stmts(
                            b,
                            view,
                            lib,
                            enclosing_shadowed,
                            class_globals,
                            class_shadowed,
                        )
                    });
                }
                out.push(S::Match(m));
            }
            mut other => {
                rewrite_simple_stmt(&mut other, lib, class_shadowed);
                out.push(other);
            }
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn rewrite_fn_def(
    decorator_list: &mut [E],
    type_params: &mut [ast::TypeParam],
    args: &mut ast::Arguments,
    returns: &mut Option<Box<E>>,
    body: &mut Vec<S>,
    view: &BundleView<'_>,
    lib: &LibCtx<'_>,
    sig_shadowed: &BTreeSet<String>,
    body_parent_shadowed: &BTreeSet<String>,
) {
    for dec in decorator_list {
        rewrite_expr(dec, lib, sig_shadowed);
    }
    rewrite_type_params(type_params, lib, sig_shadowed);
    rewrite_args_enclosing(args, lib, sig_shadowed);
    if let Some(ret) = returns {
        rewrite_expr(ret, lib, sig_shadowed);
    }

    let fn_shadowed = collect_fn_scope(args, body, body_parent_shadowed);
    *body = rewrite_block(std::mem::take(body), |b| {
        rewrite_lib_stmts(b, view, lib, &fn_shadowed, false)
    });
}

fn rewrite_class_def(
    c: &mut ast::StmtClassDef,
    view: &BundleView<'_>,
    lib: &LibCtx<'_>,
    header_shadowed: &BTreeSet<String>,
    enclosing_shadowed: &BTreeSet<String>,
) {
    for dec in &mut c.decorator_list {
        rewrite_expr(dec, lib, header_shadowed);
    }
    rewrite_type_params(&mut c.type_params, lib, header_shadowed);
    for base in &mut c.bases {
        rewrite_expr(base, lib, header_shadowed);
    }
    for kw in &mut c.keywords {
        rewrite_expr(&mut kw.value, lib, header_shadowed);
    }
    let mut class_globals = BTreeSet::new();
    collect_direct_globals(&c.body, &mut class_globals);
    let mut class_shadowed = enclosing_shadowed.clone();
    for g in &class_globals {
        class_shadowed.remove(g);
    }
    c.body = rewrite_block(std::mem::take(&mut c.body), |b| {
        rewrite_lib_class_stmts(
            b,
            view,
            lib,
            enclosing_shadowed,
            &class_globals,
            &mut class_shadowed,
        )
    });
}

fn rewrite_simple_stmt(stmt: &mut S, lib: &LibCtx<'_>, shadowed: &BTreeSet<String>) {
    match stmt {
        S::Return(r) => {
            if let Some(v) = &mut r.value {
                rewrite_expr(v, lib, shadowed);
            }
        }
        S::Delete(d) => {
            for t in &mut d.targets {
                rewrite_expr(t, lib, shadowed);
            }
        }
        S::Assign(a) => {
            for t in &mut a.targets {
                rewrite_expr(t, lib, shadowed);
            }
            rewrite_expr(&mut a.value, lib, shadowed);
        }
        S::TypeAlias(ta) => {
            rewrite_expr(&mut ta.name, lib, shadowed);
            rewrite_type_params(&mut ta.type_params, lib, shadowed);
            rewrite_expr(&mut ta.value, lib, shadowed);
        }
        S::AugAssign(a) => {
            rewrite_expr(&mut a.target, lib, shadowed);
            rewrite_expr(&mut a.value, lib, shadowed);
        }
        S::AnnAssign(a) => {
            rewrite_expr(&mut a.target, lib, shadowed);
            rewrite_expr(&mut a.annotation, lib, shadowed);
            if let Some(v) = &mut a.value {
                rewrite_expr(v, lib, shadowed);
            }
        }
        S::Raise(r) => {
            if let Some(exc) = &mut r.exc {
                rewrite_expr(exc, lib, shadowed);
            }
            if let Some(cause) = &mut r.cause {
                rewrite_expr(cause, lib, shadowed);
            }
        }
        S::Assert(a) => {
            rewrite_expr(&mut a.test, lib, shadowed);
            if let Some(msg) = &mut a.msg {
                rewrite_expr(msg, lib, shadowed);
            }
        }
        S::Global(g) => {
            for name in &mut g.names {
                if lib.exports.contains(name.as_str()) {
                    *name = ast::Identifier::new(mangle(lib.idx, name.as_str()));
                }
            }
        }
        S::Expr(e) => rewrite_expr(&mut e.value, lib, shadowed),
        S::Nonlocal(_) | S::Pass(_) | S::Break(_) | S::Continue(_) => {}
        _ => {}
    }
}

fn rewrite_class_target(
    target: &mut E,
    lib: &LibCtx<'_>,
    shadowed: &BTreeSet<String>,
    class_globals: &BTreeSet<String>,
) {
    match target {
        E::Name(n) => {
            if class_globals.contains(n.id.as_str()) && lib.exports.contains(n.id.as_str()) {
                n.id = ast::Identifier::new(mangle(lib.idx, n.id.as_str()));
            }
        }
        E::Tuple(t) => {
            for e in &mut t.elts {
                rewrite_class_target(e, lib, shadowed, class_globals);
            }
        }
        E::List(l) => {
            for e in &mut l.elts {
                rewrite_class_target(e, lib, shadowed, class_globals);
            }
        }
        E::Starred(s) => rewrite_class_target(&mut s.value, lib, shadowed, class_globals),
        other => rewrite_expr(other, lib, shadowed),
    }
}

fn add_non_global_targets(
    target: &E,
    class_globals: &BTreeSet<String>,
    class_shadowed: &mut BTreeSet<String>,
) {
    let mut names = BTreeSet::new();
    collect_target_names(target, &mut names);
    for n in names {
        if !class_globals.contains(&n) {
            class_shadowed.insert(n);
        }
    }
}

fn rewrite_args_enclosing(
    args: &mut ast::Arguments,
    lib: &LibCtx<'_>,
    shadowed: &BTreeSet<String>,
) {
    for a in args
        .posonlyargs
        .iter_mut()
        .chain(&mut args.args)
        .chain(&mut args.kwonlyargs)
    {
        if let Some(ann) = &mut a.def.annotation {
            rewrite_expr(ann, lib, shadowed);
        }
        if let Some(def) = &mut a.default {
            rewrite_expr(def, lib, shadowed);
        }
    }
    if let Some(v) = &mut args.vararg
        && let Some(ann) = &mut v.annotation
    {
        rewrite_expr(ann, lib, shadowed);
    }
    if let Some(k) = &mut args.kwarg
        && let Some(ann) = &mut k.annotation
    {
        rewrite_expr(ann, lib, shadowed);
    }
}

fn rewrite_type_params(
    params: &mut [ast::TypeParam],
    lib: &LibCtx<'_>,
    shadowed: &BTreeSet<String>,
) {
    for p in params {
        if let ast::TypeParam::TypeVar(tv) = p
            && let Some(bound) = &mut tv.bound
        {
            rewrite_expr(bound, lib, shadowed);
        }
    }
}

fn rewrite_pattern(
    pat: &mut ast::Pattern,
    lib: &LibCtx<'_>,
    shadowed: &BTreeSet<String>,
    rename_bindings: bool,
) {
    match pat {
        ast::Pattern::MatchValue(p) => rewrite_expr(&mut p.value, lib, shadowed),
        ast::Pattern::MatchSingleton(_) => {}
        ast::Pattern::MatchSequence(p) => {
            for sub in &mut p.patterns {
                rewrite_pattern(sub, lib, shadowed, rename_bindings);
            }
        }
        ast::Pattern::MatchMapping(p) => {
            for k in &mut p.keys {
                rewrite_expr(k, lib, shadowed);
            }
            for sub in &mut p.patterns {
                rewrite_pattern(sub, lib, shadowed, rename_bindings);
            }
            if rename_bindings
                && let Some(rest) = &mut p.rest
                && !shadowed.contains(rest.as_str())
                && lib.exports.contains(rest.as_str())
            {
                *rest = ast::Identifier::new(mangle(lib.idx, rest.as_str()));
            }
        }
        ast::Pattern::MatchClass(p) => {
            rewrite_expr(&mut p.cls, lib, shadowed);
            for sub in &mut p.patterns {
                rewrite_pattern(sub, lib, shadowed, rename_bindings);
            }
            // Never rename `p.kwd_attrs` (attribute names).
            for sub in &mut p.kwd_patterns {
                rewrite_pattern(sub, lib, shadowed, rename_bindings);
            }
        }
        ast::Pattern::MatchStar(p) => {
            if rename_bindings
                && let Some(name) = &mut p.name
                && !shadowed.contains(name.as_str())
                && lib.exports.contains(name.as_str())
            {
                *name = ast::Identifier::new(mangle(lib.idx, name.as_str()));
            }
        }
        ast::Pattern::MatchAs(p) => {
            if let Some(sub) = &mut p.pattern {
                rewrite_pattern(sub, lib, shadowed, rename_bindings);
            }
            if rename_bindings
                && let Some(name) = &mut p.name
                && !shadowed.contains(name.as_str())
                && lib.exports.contains(name.as_str())
            {
                *name = ast::Identifier::new(mangle(lib.idx, name.as_str()));
            }
        }
        ast::Pattern::MatchOr(p) => {
            for sub in &mut p.patterns {
                rewrite_pattern(sub, lib, shadowed, rename_bindings);
            }
        }
    }
}

fn rewrite_comprehensions(
    comps: &mut [ast::Comprehension],
    lib: &LibCtx<'_>,
    shadowed: &BTreeSet<String>,
) -> BTreeSet<String> {
    let mut comp_shadowed = shadowed.clone();
    for comp in comps {
        rewrite_expr(&mut comp.iter, lib, &comp_shadowed);
        collect_target_names(&comp.target, &mut comp_shadowed);
        rewrite_expr(&mut comp.target, lib, &comp_shadowed);
        for cond in &mut comp.ifs {
            rewrite_expr(cond, lib, &comp_shadowed);
        }
    }
    comp_shadowed
}

fn rewrite_expr(expr: &mut E, lib: &LibCtx<'_>, shadowed: &BTreeSet<String>) {
    match expr {
        E::Name(n) => {
            if !shadowed.contains(n.id.as_str()) && lib.exports.contains(n.id.as_str()) {
                n.id = ast::Identifier::new(mangle(lib.idx, n.id.as_str()));
            }
        }
        E::Attribute(a) => {
            // Rename only `a.value`, never `a.attr`.
            rewrite_expr(&mut a.value, lib, shadowed);
        }
        E::Call(c) => {
            rewrite_expr(&mut c.func, lib, shadowed);
            for arg in &mut c.args {
                rewrite_expr(arg, lib, shadowed);
            }
            // Rename only `kw.value`, never `kw.arg`.
            for kw in &mut c.keywords {
                rewrite_expr(&mut kw.value, lib, shadowed);
            }
        }
        E::BoolOp(b) => {
            for v in &mut b.values {
                rewrite_expr(v, lib, shadowed);
            }
        }
        E::NamedExpr(n) => {
            rewrite_expr(&mut n.target, lib, shadowed);
            rewrite_expr(&mut n.value, lib, shadowed);
        }
        E::BinOp(b) => {
            rewrite_expr(&mut b.left, lib, shadowed);
            rewrite_expr(&mut b.right, lib, shadowed);
        }
        E::UnaryOp(u) => rewrite_expr(&mut u.operand, lib, shadowed),
        E::Lambda(l) => {
            rewrite_args_enclosing(&mut l.args, lib, shadowed);
            let mut lam_shadowed = shadowed.clone();
            collect_arg_names(&l.args, &mut lam_shadowed);
            rewrite_expr(&mut l.body, lib, &lam_shadowed);
        }
        E::IfExp(i) => {
            rewrite_expr(&mut i.test, lib, shadowed);
            rewrite_expr(&mut i.body, lib, shadowed);
            rewrite_expr(&mut i.orelse, lib, shadowed);
        }
        E::Dict(d) => {
            for k in d.keys.iter_mut().flatten() {
                rewrite_expr(k, lib, shadowed);
            }
            for v in &mut d.values {
                rewrite_expr(v, lib, shadowed);
            }
        }
        E::Set(s) => {
            for e in &mut s.elts {
                rewrite_expr(e, lib, shadowed);
            }
        }
        E::List(l) => {
            for e in &mut l.elts {
                rewrite_expr(e, lib, shadowed);
            }
        }
        E::Tuple(t) => {
            for e in &mut t.elts {
                rewrite_expr(e, lib, shadowed);
            }
        }
        E::ListComp(c) => {
            let cs = rewrite_comprehensions(&mut c.generators, lib, shadowed);
            rewrite_expr(&mut c.elt, lib, &cs);
        }
        E::SetComp(c) => {
            let cs = rewrite_comprehensions(&mut c.generators, lib, shadowed);
            rewrite_expr(&mut c.elt, lib, &cs);
        }
        E::DictComp(c) => {
            let cs = rewrite_comprehensions(&mut c.generators, lib, shadowed);
            rewrite_expr(&mut c.key, lib, &cs);
            rewrite_expr(&mut c.value, lib, &cs);
        }
        E::GeneratorExp(c) => {
            let cs = rewrite_comprehensions(&mut c.generators, lib, shadowed);
            rewrite_expr(&mut c.elt, lib, &cs);
        }
        E::Await(a) => rewrite_expr(&mut a.value, lib, shadowed),
        E::Yield(y) => {
            if let Some(v) = &mut y.value {
                rewrite_expr(v, lib, shadowed);
            }
        }
        E::YieldFrom(y) => rewrite_expr(&mut y.value, lib, shadowed),
        E::Compare(c) => {
            rewrite_expr(&mut c.left, lib, shadowed);
            for comp in &mut c.comparators {
                rewrite_expr(comp, lib, shadowed);
            }
        }
        E::FormattedValue(f) => {
            rewrite_expr(&mut f.value, lib, shadowed);
            if let Some(spec) = &mut f.format_spec {
                rewrite_expr(spec, lib, shadowed);
            }
        }
        E::JoinedStr(j) => {
            for v in &mut j.values {
                rewrite_expr(v, lib, shadowed);
            }
        }
        E::Subscript(s) => {
            rewrite_expr(&mut s.value, lib, shadowed);
            rewrite_expr(&mut s.slice, lib, shadowed);
        }
        E::Starred(s) => rewrite_expr(&mut s.value, lib, shadowed),
        E::Slice(s) => {
            if let Some(l) = &mut s.lower {
                rewrite_expr(l, lib, shadowed);
            }
            if let Some(u) = &mut s.upper {
                rewrite_expr(u, lib, shadowed);
            }
            if let Some(st) = &mut s.step {
                rewrite_expr(st, lib, shadowed);
            }
        }
        E::Constant(_) => {}
    }
}

// ============================================================================
// Synthetic AST Node Builders
// ============================================================================

fn mangle(idx: usize, name: &str) -> String {
    format!("__pylib_{idx}_{name}")
}

fn mod_var(idx: usize) -> String {
    format!("__pylib_mod_{idx}")
}

fn make_mod_obj_class() -> S {
    S::ClassDef(ast::StmtClassDef {
        range: TextRange::default(),
        name: ast::Identifier::new(MOD_OBJ_CLASS),
        bases: Vec::new(),
        keywords: Vec::new(),
        body: vec![make_pass()],
        decorator_list: Vec::new(),
        type_params: Vec::new(),
    })
}

fn make_pass() -> S {
    S::Pass(ast::StmtPass {
        range: TextRange::default(),
    })
}

fn make_name(id: impl Into<String>, ctx: ast::ExprContext) -> E {
    E::Name(ast::ExprName {
        range: TextRange::default(),
        id: ast::Identifier::new(id),
        ctx,
    })
}

fn make_attr(value: E, attr: impl Into<String>, ctx: ast::ExprContext) -> E {
    E::Attribute(ast::ExprAttribute {
        range: TextRange::default(),
        value: Box::new(value),
        attr: ast::Identifier::new(attr),
        ctx,
    })
}

fn make_call_noargs(func_name: &str) -> E {
    E::Call(ast::ExprCall {
        range: TextRange::default(),
        func: Box::new(make_name(func_name, ast::ExprContext::Load)),
        args: Vec::new(),
        keywords: Vec::new(),
    })
}

fn make_assign(target: E, value: E) -> S {
    S::Assign(ast::StmtAssign {
        range: TextRange::default(),
        targets: vec![target],
        value: Box::new(value),
        type_comment: None,
    })
}

fn make_assign_name(target: impl Into<String>, value: E) -> S {
    make_assign(make_name(target, ast::ExprContext::Store), value)
}

fn make_assign_attr(obj: impl Into<String>, attr: impl Into<String>, value: E) -> S {
    make_assign(
        make_attr(
            make_name(obj, ast::ExprContext::Load),
            attr,
            ast::ExprContext::Store,
        ),
        value,
    )
}

// ============================================================================
// Unit Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use rustpython_parser::ast::Ranged;
    #[test]
    fn library_source_restrictions() {
        assert!(library_name("https://example.org/lib%20dir/demo.py").is_some());
        for url in [
            "http://example.org/a.py",
            "https://x@y.example/a.py",
            "https://example.org/a/../b.py",
            "https://example.org/%2f.py",
            "https://example.org:443/a.py",
        ] {
            assert!(library_name(url).is_none(), "{url}");
        }
        let root = tempfile::tempdir().unwrap();
        let source = "class Sample:\n    async def client_ready(self):\n        self.lib = await self.import_lib('https://127.0.0.1/test.py')";
        assert!(prepare_libraries(source, root.path()).is_err());
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
    }

    fn parse(src: &str) -> Vec<S> {
        ast::Suite::parse(src, "main.py").expect("valid test python")
    }

    fn write_file(dir: &Path, rel: &str, content: &str) {
        let path = dir.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, content).unwrap();
    }

    fn find_fn<'a>(suite: &'a [S], name: &str) -> Option<&'a ast::StmtFunctionDef> {
        suite.iter().find_map(|s| match s {
            S::FunctionDef(f) if f.name.as_str() == name => Some(f),
            _ => None,
        })
    }

    fn find_class<'a>(suite: &'a [S], name: &str) -> Option<&'a ast::StmtClassDef> {
        suite.iter().find_map(|s| match s {
            S::ClassDef(c) if c.name.as_str() == name => Some(c),
            _ => None,
        })
    }

    fn has_assign_name_to_name(suite: &[S], lhs: &str, rhs: &str) -> bool {
        suite.iter().any(|s| match s {
            S::Assign(a) => {
                matches!(a.targets.as_slice(), [E::Name(n)] if n.id.as_str() == lhs)
                    && matches!(&*a.value, E::Name(r) if r.id.as_str() == rhs)
            }
            _ => false,
        })
    }

    fn has_assign_attr_to_name(suite: &[S], obj: &str, attr: &str, rhs: &str) -> bool {
        suite.iter().any(|s| match s {
            S::Assign(a) => {
                matches!(
                    a.targets.as_slice(),
                    [E::Attribute(at)]
                        if matches!(&*at.value, E::Name(n) if n.id.as_str() == obj)
                            && at.attr.as_str() == attr
                ) && matches!(&*a.value, E::Name(r) if r.id.as_str() == rhs)
            }
            _ => false,
        })
    }

    #[test]
    fn missing_dir_or_no_pylib_imports_returns_unchanged() {
        let main_src = "from .. import loader, utils\nimport os\nx = 1\n";
        let suite = parse(main_src);
        let missing = Path::new("/nonexistent_ratko_pylibs_dir_for_test");
        assert_eq!(resolve_suite(suite.clone(), missing), suite);

        let dir = tempfile::tempdir().unwrap();
        write_file(dir.path(), "unused_lib.py", "def f(): return 1\n");
        assert_eq!(resolve_suite(suite.clone(), dir.path()), suite);
    }

    #[test]
    fn import_module_and_call_attr() {
        let dir = tempfile::tempdir().unwrap();
        write_file(
            dir.path(),
            "mylib.py",
            "BASE = 10\ndef add(a, b):\n    return a + b + BASE\n",
        );

        let main_src = "import mylib\nres = mylib.add(1, 2)\n";
        let orig = parse(main_src);
        let orig_res_range = orig[1].range();

        let bundled = resolve_suite(orig, dir.path());

        assert!(matches!(&bundled[0], S::ClassDef(c) if c.name.as_str() == "__PyModObj"));
        assert_eq!(bundled[0].range(), TextRange::default());

        assert!(has_assign_name_to_name(&bundled, "mylib", "__pylib_mod_0"));
        assert!(has_assign_attr_to_name(
            &bundled,
            "__pylib_mod_0",
            "add",
            "__pylib_0_add"
        ));
        assert!(has_assign_attr_to_name(
            &bundled,
            "__pylib_mod_0",
            "BASE",
            "__pylib_0_BASE"
        ));

        let lib_add = find_fn(&bundled, "__pylib_0_add").expect("mangled add function");
        let S::Return(ret) = &lib_add.body[0] else {
            panic!("expected return stmt");
        };
        let E::BinOp(outer) = ret.value.as_deref().unwrap() else {
            panic!("expected BinOp");
        };
        assert!(matches!(&*outer.right, E::Name(n) if n.id.as_str() == "__pylib_0_BASE"));
        let E::BinOp(inner) = &*outer.left else {
            panic!("expected inner BinOp");
        };
        assert!(matches!(&*inner.left, E::Name(n) if n.id.as_str() == "a"));
        assert!(matches!(&*inner.right, E::Name(n) if n.id.as_str() == "b"));

        let last = bundled.last().unwrap();
        assert_eq!(last.range(), orig_res_range);
        assert!(
            matches!(last, S::Assign(a) if matches!(&*a.value, E::Call(c) if matches!(&*c.func, E::Attribute(at) if at.attr.as_str() == "add")))
        );
    }

    #[test]
    fn from_import_alias_and_class_widget() {
        let dir = tempfile::tempdir().unwrap();
        write_file(
            dir.path(),
            "mylib.py",
            "\
FACTOR = 2

def add(x, y):
    return (x + y) * FACTOR

class Widget:
    scale = FACTOR
    def __init__(self, v):
        self.v = v
    def calc(self):
        return add(self.v, FACTOR)
",
        );

        let main_src = "from mylib import add as f, Widget\nw = Widget(3)\nx = f(1, 2)\n";
        let bundled = resolve_suite(parse(main_src), dir.path());

        assert!(has_assign_name_to_name(&bundled, "f", "__pylib_0_add"));
        assert!(has_assign_name_to_name(
            &bundled,
            "Widget",
            "__pylib_0_Widget"
        ));

        let cls = find_class(&bundled, "__pylib_0_Widget").expect("mangled Widget class");
        assert!(cls.body.iter().any(|s| matches!(
            s,
            S::Assign(a)
                if matches!(a.targets.as_slice(), [E::Name(n)] if n.id.as_str() == "scale")
                    && matches!(&*a.value, E::Name(v) if v.id.as_str() == "__pylib_0_FACTOR")
        )));

        let calc_method = cls
            .body
            .iter()
            .find_map(|s| match s {
                S::FunctionDef(m) if m.name.as_str() == "calc" => Some(m),
                _ => None,
            })
            .expect("unrenamed calc method");
        let S::Return(ret) = &calc_method.body[0] else {
            panic!("expected return");
        };
        let E::Call(call) = ret.value.as_deref().unwrap() else {
            panic!("expected call");
        };
        assert!(matches!(&*call.func, E::Name(n) if n.id.as_str() == "__pylib_0_add"));
        assert!(
            matches!(&call.args[0], E::Attribute(at) if matches!(&*at.value, E::Name(n) if n.id.as_str() == "self") && at.attr.as_str() == "v")
        );
        assert!(matches!(&call.args[1], E::Name(n) if n.id.as_str() == "__pylib_0_FACTOR"));
    }

    #[test]
    fn relative_import_inside_package_and_subpackage() {
        let dir = tempfile::tempdir().unwrap();
        write_file(
            dir.path(),
            "mylib/helper.py",
            "MULT = 3\ndef scale(n):\n    return n * MULT\n",
        );
        write_file(
            dir.path(),
            "mylib/sub/calc.py",
            "from ..helper import scale\ndef triple_plus(x):\n    return scale(x) + 1\n",
        );
        write_file(dir.path(), "mylib/sub/__init__.py", "");
        write_file(
            dir.path(),
            "mylib/__init__.py",
            "from .helper import scale\nfrom .sub.calc import triple_plus\n",
        );

        let main_src = "import mylib\nans = mylib.triple_plus(5)\n";
        let bundled = resolve_suite(parse(main_src), dir.path());

        let pos_helper_fn = bundled
            .iter()
            .position(|s| matches!(s, S::FunctionDef(f) if f.name.as_str() == "__pylib_0_scale"))
            .expect("mylib.helper.scale as idx 0");
        let pos_calc_fn = bundled
            .iter()
            .position(
                |s| matches!(s, S::FunctionDef(f) if f.name.as_str().ends_with("_triple_plus")),
            )
            .expect("mylib.sub.calc.triple_plus");
        assert!(pos_helper_fn < pos_calc_fn);

        assert!(bundled.iter().any(|s| matches!(
            s,
            S::Assign(a)
                if matches!(a.targets.as_slice(), [E::Name(n)] if n.id.as_str() == "mylib")
                    && matches!(&*a.value, E::Name(r) if r.id.as_str().starts_with("__pylib_mod_"))
        )));
        assert!(bundled.iter().any(|s| matches!(
            s,
            S::Assign(a)
                if matches!(
                    a.targets.as_slice(),
                    [E::Attribute(at)] if at.attr.as_str() == "helper"
                ) && matches!(&*a.value, E::Name(r) if r.id.as_str() == "__pylib_mod_0")
        )));
    }

    #[test]
    fn no_name_conflict_between_library_and_main_module() {
        let dir = tempfile::tempdir().unwrap();
        write_file(
            dir.path(),
            "mylib.py",
            "\
import math

COUNTER = 10

def bump(delta):
    global COUNTER
    local_tmp = delta
    COUNTER = COUNTER + local_tmp
    return math.floor(COUNTER)

def helper(x, COUNTER=1):
    return x + COUNTER
",
        );

        let main_src = "\
import mylib

math = 0
COUNTER = 999

def bump(delta):
    global COUNTER
    COUNTER = COUNTER + delta
    return COUNTER

def helper(x):
    return x * 2
";
        let bundled = resolve_suite(parse(main_src), dir.path());

        let lib_bump = find_fn(&bundled, "__pylib_0_bump").expect("lib bump");
        let main_bump = find_fn(&bundled, "bump").expect("main bump");
        assert!(find_fn(&bundled, "__pylib_0_helper").is_some());
        assert!(find_fn(&bundled, "helper").is_some());

        // Library `import math` is isolated as `import math as __pylib_0_math`.
        assert!(bundled.iter().any(|s| matches!(
            s,
            S::Import(imp)
                if imp.names.len() == 1
                    && imp.names[0].name.as_str() == "math"
                    && imp.names[0].asname.as_deref() == Some("__pylib_0_math")
        )));

        assert!(matches!(
            &lib_bump.body[0],
            S::Global(g) if g.names.len() == 1 && g.names[0].as_str() == "__pylib_0_COUNTER"
        ));
        assert!(matches!(
            &main_bump.body[0],
            S::Global(g) if g.names.len() == 1 && g.names[0].as_str() == "COUNTER"
        ));

        let lib_helper = find_fn(&bundled, "__pylib_0_helper").unwrap();
        let S::Return(ret) = &lib_helper.body[0] else {
            panic!("expected return");
        };
        let E::BinOp(bin) = ret.value.as_deref().unwrap() else {
            panic!("expected binop");
        };
        assert!(matches!(&*bin.right, E::Name(n) if n.id.as_str() == "COUNTER"));
    }

    #[test]
    fn blocks_path_traversal_and_stdlib_roots() {
        let dir = tempfile::tempdir().unwrap();
        let pylibs = dir.path().join("pylibs");
        fs::create_dir_all(&pylibs).unwrap();
        write_file(dir.path(), "secret.py", "SECRET = 1\n");
        write_file(&pylibs, "json.py", "FAKE = 1\n");
        write_file(&pylibs, "os.py", "FAKE = 2\n");
        write_file(&pylibs, "loader.py", "FAKE = 3\n");
        write_file(&pylibs, "utils.py", "FAKE = 4\n");

        assert!(locate_module(&pylibs, &[]).is_none());
        assert!(locate_module(&pylibs, &[".."]).is_none());
        assert!(locate_module(&pylibs, &["..", "secret"]).is_none());
        assert!(locate_module(&pylibs, &["../secret"]).is_none());
        assert!(locate_module(&pylibs, &["a/b"]).is_none());
        assert!(locate_module(&pylibs, &["a\\b"]).is_none());
        assert!(locate_module(&pylibs, &[""]).is_none());
        assert!(locate_module(&pylibs, &["bad-name"]).is_none());

        assert!(locate_module(&pylibs, &["json"]).is_none());
        assert!(locate_module(&pylibs, &["os"]).is_none());
        assert!(locate_module(&pylibs, &["loader"]).is_none());
        assert!(locate_module(&pylibs, &["utils"]).is_none());

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(dir.path().join("secret.py"), pylibs.join("escape.py"))
                .unwrap();
            assert!(locate_module(&pylibs, &["escape"]).is_none());
        }

        let main_src = "from .. import loader, utils\nimport json\nimport os\n";
        let orig = parse(main_src);
        assert_eq!(resolve_suite(orig.clone(), &pylibs), orig);
    }

    #[test]
    fn handles_import_cycles_safely() {
        let dir = tempfile::tempdir().unwrap();
        write_file(
            dir.path(),
            "alpha.py",
            "import beta\ndef fa():\n    return beta.fb()\n",
        );
        write_file(
            dir.path(),
            "beta.py",
            "import alpha\ndef fb():\n    return 42\n",
        );

        let main_src = "import alpha\nx = alpha.fa()\n";
        let bundled = resolve_suite(parse(main_src), dir.path());

        assert!(bundled.iter().any(|s| matches!(
            s,
            S::FunctionDef(f) if f.name.as_str().ends_with("_fa")
        )));
        assert!(bundled.iter().any(|s| matches!(
            s,
            S::FunctionDef(f) if f.name.as_str().ends_with("_fb")
        )));
        assert!(bundled.iter().any(|s| matches!(
            s,
            S::Assign(a)
                if matches!(a.targets.as_slice(), [E::Name(n)] if n.id.as_str() == "alpha")
                    && matches!(&*a.value, E::Name(r) if r.id.as_str().starts_with("__pylib_mod_"))
        )));
    }

    #[test]
    fn star_import_and_submodule_imports_and_broken_lib_skip() {
        let dir = tempfile::tempdir().unwrap();
        write_file(
            dir.path(),
            "pkg/__init__.py",
            "PUB = 1\n_PRIV = 2\n__DUNDER = 3\n",
        );
        write_file(dir.path(), "pkg/sub.py", "def ping(k=1):\n    return k\n");
        write_file(dir.path(), "broken.py", "def bad(:\n    pass\n");

        let main_src = "\
from pkg import *
import pkg.sub
import pkg.sub as ps
import broken
res = ps.ping(k=PUB)
";
        let bundled = resolve_suite(parse(main_src), dir.path());

        assert!(has_assign_name_to_name(&bundled, "PUB", "__pylib_0_PUB"));
        assert!(!bundled.iter().any(|s| matches!(
            s,
            S::Assign(a) if matches!(a.targets.as_slice(), [E::Name(n)] if n.id.as_str() == "_PRIV" || n.id.as_str() == "__DUNDER")
        )));
        assert!(has_assign_attr_to_name(
            &bundled,
            "__pylib_mod_0",
            "PUB",
            "__pylib_0_PUB"
        ));
        assert!(has_assign_attr_to_name(
            &bundled,
            "__pylib_mod_0",
            "_PRIV",
            "__pylib_0__PRIV"
        ));
        assert!(!has_assign_attr_to_name(
            &bundled,
            "__pylib_mod_0",
            "__DUNDER",
            "__pylib_0___DUNDER"
        ));
        // Unaliased `import pkg.sub` attaches `sub` to `pkg` and binds `pkg = __pylib_mod_0`.
        assert!(has_assign_attr_to_name(
            &bundled,
            "__pylib_mod_0",
            "sub",
            "__pylib_mod_1"
        ));
        assert!(has_assign_name_to_name(&bundled, "pkg", "__pylib_mod_0"));
        assert!(has_assign_name_to_name(&bundled, "ps", "__pylib_mod_1"));
        assert!(bundled.iter().any(|s| matches!(
            s,
            S::Import(imp) if imp.names.len() == 1 && imp.names[0].name.as_str() == "broken"
        )));
    }

    #[test]
    fn preserves_keyword_arg_attribute_and_comprehension_scoping() {
        let dir = tempfile::tempdir().unwrap();
        write_file(
            dir.path(),
            "kwlib.py",
            "\
val = 7
items = [1, 2, 3]
def f(val=0):
    return val
def run(obj):
    xs = [val + 1 for val in items]
    g = lambda val: val + 1
    return f(val=val) + obj.val
",
        );

        let main_src = "import kwlib\n";
        let bundled = resolve_suite(parse(main_src), dir.path());
        let run_fn = find_fn(&bundled, "__pylib_0_run").expect("mangled run");

        // List comprehension: iter `items` -> `__pylib_0_items`, bound `val` stays `val`.
        let S::Assign(xs_assign) = &run_fn.body[0] else {
            panic!("expected xs assign");
        };
        let E::ListComp(lc) = &*xs_assign.value else {
            panic!("expected listcomp");
        };
        assert!(matches!(&lc.generators[0].iter, E::Name(n) if n.id.as_str() == "__pylib_0_items"));
        let E::BinOp(elt_bin) = &*lc.elt else {
            panic!("expected binop");
        };
        assert!(matches!(&*elt_bin.left, E::Name(n) if n.id.as_str() == "val"));

        // Lambda parameter `val` shadows module global `val`.
        let S::Assign(g_assign) = &run_fn.body[1] else {
            panic!("expected lambda assign");
        };
        let E::Lambda(lam) = &*g_assign.value else {
            panic!("expected lambda");
        };
        let E::BinOp(lam_bin) = &*lam.body else {
            panic!("expected binop");
        };
        assert!(matches!(&*lam_bin.left, E::Name(n) if n.id.as_str() == "val"));

        // Call keyword arg stays `val`, keyword value -> `__pylib_0_val`, attr stays `.val`.
        let S::Return(ret) = &run_fn.body[2] else {
            panic!("expected return");
        };
        let E::BinOp(bin) = ret.value.as_deref().unwrap() else {
            panic!("expected binop");
        };
        let E::Call(call) = &*bin.left else {
            panic!("expected call");
        };
        assert!(matches!(&*call.func, E::Name(n) if n.id.as_str() == "__pylib_0_f"));
        assert_eq!(call.keywords[0].arg.as_deref(), Some("val"));
        assert!(matches!(&call.keywords[0].value, E::Name(n) if n.id.as_str() == "__pylib_0_val"));
        let E::Attribute(attr) = &*bin.right else {
            panic!("expected attr");
        };
        assert!(matches!(&*attr.value, E::Name(n) if n.id.as_str() == "obj"));
        assert_eq!(attr.attr.as_str(), "val");
    }

    #[test]
    fn rewrites_imports_inside_method_body_and_preserves_ranges() {
        let dir = tempfile::tempdir().unwrap();
        write_file(dir.path(), "tiny.py", "def double(x):\n    return x * 2\n");

        let main_src = "\
class Mod:
    async def cmd(self, msg):
        from tiny import double
        return double(21)
";
        let orig = parse(main_src);
        let orig_cls_range = orig[0].range();
        let S::ClassDef(orig_cls) = &orig[0] else {
            panic!("expected class");
        };
        let S::AsyncFunctionDef(orig_fn) = &orig_cls.body[0] else {
            panic!("expected async def");
        };
        let orig_ret_range = orig_fn.body[1].range();

        let bundled = resolve_suite(orig, dir.path());
        let user_cls = find_class(&bundled, "Mod").expect("user class");
        assert_eq!(user_cls.range(), orig_cls_range);
        let S::AsyncFunctionDef(user_fn) = &user_cls.body[0] else {
            panic!("expected async def");
        };
        assert!(has_assign_name_to_name(
            &user_fn.body,
            "double",
            "__pylib_0_double"
        ));
        assert_eq!(user_fn.body[0].range(), TextRange::default());
        assert_eq!(user_fn.body[1].range(), orig_ret_range);
    }

    #[test]
    fn enforces_depth_and_file_count_limits() {
        let dir = tempfile::tempdir().unwrap();
        // Chain of depth 7: d1 -> d2 -> d3 -> d4 -> d5 -> d6 -> d7 (only d1..=d5 should load).
        for i in 1..=6 {
            write_file(
                dir.path(),
                &format!("d{i}.py"),
                &format!("import d{}\ndef f{i}(): return {i}\n", i + 1),
            );
        }
        write_file(dir.path(), "d7.py", "def f7(): return 7\n");

        let bundled = resolve_suite(parse("import d1\n"), dir.path());
        for i in 1..=5 {
            assert!(bundled.iter().any(|s| matches!(
                s,
                S::FunctionDef(f) if f.name.as_str().ends_with(&format!("_f{i}"))
            )));
        }
        assert!(!bundled.iter().any(|s| matches!(
            s,
            S::FunctionDef(f) if f.name.as_str().ends_with("_f6") || f.name.as_str().ends_with("_f7")
        )));

        // File count limit: 30 independent modules, only first 24 load.
        let dir2 = tempfile::tempdir().unwrap();
        let mut imports = String::new();
        for i in 0..30 {
            write_file(dir2.path(), &format!("m{i}.py"), &format!("V = {i}\n"));
            imports.push_str(&format!("import m{i}\n"));
        }
        let bundled2 = resolve_suite(parse(&imports), dir2.path());
        let mod_objs = bundled2
            .iter()
            .filter(|s| {
                matches!(
                    s,
                    S::Assign(a)
                        if matches!(a.targets.as_slice(), [E::Name(n)] if n.id.as_str().starts_with("__pylib_mod_"))
                )
            })
            .count();
        assert_eq!(mod_objs, MAX_FILES);
    }
}
