use rustpython_parser::{
    Parse,
    ast::{self, Expr, Stmt},
};

#[path = "../src/convert/compact.rs"]
mod compact;
#[allow(dead_code)]
#[path = "../src/convert/transpile.rs"]
mod transpile;
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

fn collect(dir: &Path, paths: &mut Vec<PathBuf>) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let path = entry.path();
        if kind.is_dir() {
            collect(&path, paths)?;
        } else if kind.is_file() && path.extension().is_some_and(|s| s == "py") {
            paths.push(path);
        }
    }
    Ok(())
}

fn loader_attr(expr: &Expr, attr: &str) -> bool {
    matches!(expr, Expr::Attribute(a) if a.attr.as_str() == attr
        && matches!(&*a.value, Expr::Name(n) if n.id.as_str() == "loader"))
}

fn command(name: &str, decorators: &[Expr]) -> bool {
    (!name.starts_with('_') && name.len() > 3 && name.ends_with("cmd"))
        || decorators.iter().any(|d| {
            loader_attr(
                match d {
                    Expr::Call(c) => &c.func,
                    other => other,
                },
                "command",
            )
        })
}

#[derive(Default)]
struct Stats {
    module: bool,
    commands: usize,
    imports: BTreeMap<String, usize>,
}

impl Stats {
    fn walk(&mut self, body: &[Stmt], in_module: bool) {
        for stmt in body {
            match stmt {
                Stmt::Import(i) => {
                    for alias in &i.names {
                        *self.imports.entry(alias.name.to_string()).or_default() += 1;
                    }
                }
                Stmt::ImportFrom(i) => {
                    let mut key = ".".repeat(i.level.map_or(0, |n| n.to_usize()));
                    if let Some(m) = &i.module {
                        key.push_str(m.as_str());
                    }
                    *self.imports.entry(key).or_default() += 1;
                }
                Stmt::ClassDef(c) => {
                    let module = c.bases.iter().any(|b| loader_attr(b, "Module"));
                    self.module |= module;
                    self.walk(&c.body, module);
                }
                Stmt::FunctionDef(f) => {
                    self.commands +=
                        usize::from(in_module && command(f.name.as_str(), &f.decorator_list));
                    self.walk(&f.body, false);
                }
                Stmt::AsyncFunctionDef(f) => {
                    self.commands +=
                        usize::from(in_module && command(f.name.as_str(), &f.decorator_list));
                    self.walk(&f.body, false);
                }
                Stmt::With(s) => self.walk(&s.body, in_module),
                Stmt::AsyncWith(s) => self.walk(&s.body, in_module),
                Stmt::Match(s) => {
                    for case in &s.cases {
                        self.walk(&case.body, in_module);
                    }
                }
                Stmt::If(s) => self.branches(&s.body, &s.orelse, in_module),
                Stmt::For(s) => self.branches(&s.body, &s.orelse, in_module),
                Stmt::AsyncFor(s) => self.branches(&s.body, &s.orelse, in_module),
                Stmt::While(s) => self.branches(&s.body, &s.orelse, in_module),
                Stmt::Try(s) => {
                    self.try_block(&s.body, &s.handlers, &s.orelse, &s.finalbody, in_module)
                }
                Stmt::TryStar(s) => {
                    self.try_block(&s.body, &s.handlers, &s.orelse, &s.finalbody, in_module)
                }
                _ => {}
            }
        }
    }

    fn branches(&mut self, body: &[Stmt], other: &[Stmt], module: bool) {
        self.walk(body, module);
        self.walk(other, module);
    }

    fn try_block(
        &mut self,
        body: &[Stmt],
        handlers: &[ast::ExceptHandler],
        other: &[Stmt],
        end: &[Stmt],
        module: bool,
    ) {
        self.branches(body, other, module);
        for ast::ExceptHandler::ExceptHandler(h) in handlers {
            self.walk(&h.body, module);
        }
        self.walk(end, module);
    }
}

fn main() -> io::Result<()> {
    let mut args = std::env::args_os().skip(1);
    let root = PathBuf::from(args.next().unwrap_or_else(|| "modules".into()));
    let report = args
        .next()
        .unwrap_or_else(|| "ratkoheta-inventory.tsv".into());
    let mut paths = Vec::new();
    collect(&root, &mut paths)?;
    paths.sort();
    let mut out = io::BufWriter::new(fs::File::create(report)?);
    writeln!(
        out,
        "path\tbytes\tsyntax\tloader.Module\tcommands\timport_counts_json\tcompact_rust_bytes"
    )?;
    let mut totals = BTreeMap::<String, usize>::new();
    for path in paths {
        let bytes = fs::read(&path)?;
        let name = path
            .strip_prefix(&root)
            .unwrap()
            .to_string_lossy()
            .replace('\t', "\\t")
            .replace('\n', "\\n")
            .replace('\r', "\\r");
        write!(out, "{name}\t{}\t", bytes.len())?;
        let Ok(source) = std::str::from_utf8(&bytes) else {
            writeln!(out, "invalid_utf8\t\t\t\t")?;
            continue;
        };
        match ast::Suite::parse(source.trim_start_matches('\u{feff}'), &name) {
            Ok(body) => {
                let mut stats = Stats::default();
                stats.walk(&body, false);
                // Only the pure text backend; no filesystem, Telegram or HTTP
                // lowering, no rustc and no execution of any input.
                let size = (source.len() <= 640 * 1024)
                    .then(|| compact::generate(source.trim_start_matches('\u{feff}')))
                    .flatten()
                    .map(|code| code.len().to_string())
                    .unwrap_or_default();
                writeln!(
                    out,
                    "ok\t{}\t{}\t{}\t{size}",
                    stats.module,
                    stats.commands,
                    serde_json::to_string(&stats.imports)?
                )?;
                for (key, count) in stats.imports {
                    *totals.entry(key).or_default() += count;
                }
            }
            Err(e) => writeln!(out, "error@{}\t\t\t\t", u32::from(e.offset))?,
        }
    }
    out.flush()?;
    println!("Import totals: {}", serde_json::to_string(&totals)?);
    Ok(())
}
