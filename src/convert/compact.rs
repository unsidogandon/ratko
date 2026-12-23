//! Conservative fast path for single-response text commands.
use rustpython_parser::{
    Parse,
    ast::{self, Expr as E, Stmt as S},
};
use std::collections::BTreeMap;

fn name(e: &E) -> Option<&str> {
    if let E::Name(n) = e {
        Some(n.id.as_str())
    } else {
        None
    }
}

fn attr(e: &E, base: &str, field: &str) -> bool {
    matches!(e, E::Attribute(a) if name(&a.value) == Some(base) && a.attr.as_str() == field)
}

fn literal(e: &E) -> Option<&str> {
    if let E::Constant(c) = e
        && let ast::Constant::Str(s) = &c.value
    {
        Some(s)
    } else {
        None
    }
}

fn doc(body: &[S]) -> (&str, &[S]) {
    if let [S::Expr(e), rest @ ..] = body
        && let Some(s) = literal(&e.value)
    {
        (s.trim(), rest)
    } else {
        ("", body)
    }
}

struct Command<'a> {
    strings: &'a BTreeMap<&'a str, &'a str>,
    consts: &'a BTreeMap<String, ConstVal>,
    msg: &'a str,
    random: bool,
    from_choice: bool,
    from_randint: bool,
    html_escape: bool,
    utils: bool,
    used_random: std::cell::Cell<bool>,
    used_sleep: std::cell::Cell<bool>,
    used_answer: std::cell::Cell<bool>,
}

#[derive(Clone)]
enum ConstVal {
    Text(String),
    Int(i64),
    List(Vec<String>),
    Dict(BTreeMap<String, String>),
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Text,
    Int,
    List,
    Tuple,
    Dict,
}
type Locals = BTreeMap<String, (usize, Kind)>;

fn int_lit(e: &E) -> Option<i64> {
    match e {
        E::Constant(c) => match &c.value {
            ast::Constant::Int(i) => i.to_string().parse::<i64>().ok(),
            _ => None,
        },
        E::UnaryOp(u) if u.op == ast::UnaryOp::USub => int_lit(&u.operand)?.checked_neg(),
        _ => None,
    }
}

fn dictionary_from_map(entries: &BTreeMap<String, String>) -> String {
    let mut code = String::from("|key: &str| -> Option<&'static str> { match key {\n");
    for (key, value) in entries {
        code.push_str(&format!("{key:?} => Some({value:?}),\n"));
    }
    code.push_str("_ => None } }");
    code
}

fn dictionary(d: &ast::ExprDict) -> Option<String> {
    let mut entries = BTreeMap::new();
    for (key, value) in d.keys.iter().zip(&d.values) {
        entries.insert(
            literal(key.as_ref()?)?.to_owned(),
            literal(value)?.to_owned(),
        );
    }
    Some(dictionary_from_map(&entries))
}

const HOST: &str = r##"
#[link(wasm_import_module = "ratko")]
unsafe extern "C" {
    fn host_call(req: *const u8, len: usize, out: *mut u8, cap: usize) -> i32;
}
"##;
const LANG: &str = r##"
fn language() -> String {
    let req = br#"{"op":"lang"}"#;
    let mut out = [0u8; 64];
    let len = unsafe { host_call(req.as_ptr(), req.len(), out.as_mut_ptr(), out.len()) };
    out.get(..len as usize).and_then(|b| std::str::from_utf8(b).ok())
        .unwrap_or("").trim_matches('"').to_owned()
}
"##;
const RANDOM: &str = r##"
#[allow(dead_code)]
fn rand_u64() -> u64 {
    let req = br#"{"op":"random"}"#;
    let mut out = [0u8; 48];
    let len = unsafe { host_call(req.as_ptr(), req.len(), out.as_mut_ptr(), out.len()) };
    let json = std::str::from_utf8(&out[..len as usize]).unwrap();
    json.strip_prefix("{\"u64\":").unwrap().strip_suffix('}').unwrap().parse().unwrap()
}
#[allow(dead_code)]
fn choose(items: &[String]) -> String {
    let n = items.len() as u64;
    loop {
        let x = rand_u64();
        if x >= n.wrapping_neg() % n { return items[(x % n) as usize].clone(); }
    }
}
#[allow(dead_code)]
fn randint(a: i64, b: i64) -> i64 {
    let span = (b as i128 - a as i128 + 1) as u128;
    let x = rand_u64() as u128;
    (a as i128 + (x % span) as i128) as i64
}
"##;
const SLEEP_HELPER: &str = r##"
fn host_sleep_ms(ms: u64) {
    let req = format!("{{\"op\":\"sleep\",\"ms\":{ms}}}");
    let mut out = [0u8; 32];
    unsafe { host_call(req.as_ptr(), req.len(), out.as_mut_ptr(), out.len()) };
}
"##;
const ANSWER_HELPER: &str = r##"
fn host_answer(text: &str) {
    let mut req = String::with_capacity(text.len() + 32);
    req.push_str("{\"op\":\"answer\",\"text\":\"");
    for c in text.chars() {
        match c {
            '"' => req.push_str("\\\""),
            '\\' => req.push_str("\\\\"),
            '\n' => req.push_str("\\n"),
            '\r' => req.push_str("\\r"),
            '\t' => req.push_str("\\t"),
            c if (c as u32) < 0x20 => req.push(' '),
            c => req.push(c),
        }
    }
    req.push_str("\"}");
    let mut out = [0u8; 64];
    unsafe { host_call(req.as_ptr(), req.len(), out.as_mut_ptr(), out.len()) };
}
"##;

impl Command<'_> {
    fn int_expr(&self, e: &E, vars: &Locals) -> Option<String> {
        if let Some(n) = int_lit(e) {
            return Some(format!("{n}_i64"));
        }
        match e {
            E::Name(n) => {
                if let Some(&(id, Kind::Int)) = vars.get(n.id.as_str()) {
                    return Some(format!("v{id}"));
                }
                if let Some(ConstVal::Int(v)) = self.consts.get(n.id.as_str()) {
                    return Some(format!("{v}_i64"));
                }
                None
            }
            E::Attribute(a) if name(&a.value) == Some("self") => {
                if let Some(ConstVal::Int(v)) =
                    self.consts.get(&format!("self.{}", a.attr.as_str()))
                {
                    return Some(format!("{v}_i64"));
                }
                None
            }
            E::BinOp(b) => {
                let l = self.int_expr(&b.left, vars)?;
                let r = self.int_expr(&b.right, vars)?;
                match b.op {
                    ast::Operator::Add => Some(format!("({l}.wrapping_add({r}))")),
                    ast::Operator::Sub => Some(format!("({l}.wrapping_sub({r}))")),
                    ast::Operator::Mult => Some(format!("({l}.wrapping_mul({r}))")),
                    ast::Operator::FloorDiv => Some(format!("({l}.div_euclid({r}))")),
                    ast::Operator::Mod => Some(format!("({l}.rem_euclid({r}))")),
                    _ => None,
                }
            }
            E::Call(c) if c.keywords.is_empty() => {
                if name(&c.func) == Some("len") && c.args.len() == 1 {
                    let arg = &c.args[0];
                    if let Some(seq) = self.sequence(arg, vars) {
                        return Some(format!("({seq}.len() as i64)"));
                    }
                    if let Some(t) = self.text(arg, vars) {
                        return Some(format!("({t}.chars().count() as i64)"));
                    }
                    return None;
                }
                if (name(&c.func) == Some("randint") && self.from_randint
                    || attr(&c.func, "random", "randint") && self.random)
                    && c.args.len() == 2
                {
                    let a = self.int_expr(&c.args[0], vars)?;
                    let b = self.int_expr(&c.args[1], vars)?;
                    self.used_random.set(true);
                    return Some(format!("randint({a}, {b})"));
                }
                None
            }
            _ => None,
        }
    }

    fn sequence(&self, e: &E, vars: &Locals) -> Option<String> {
        let items = match e {
            E::Name(n) => {
                if let Some(&(id, Kind::List | Kind::Tuple)) = vars.get(n.id.as_str()) {
                    return Some(format!("v{id}"));
                }
                if let Some(ConstVal::List(v)) = self.consts.get(n.id.as_str()) {
                    let elems: Vec<String> =
                        v.iter().map(|s| format!("{s:?}.to_owned()")).collect();
                    return Some(format!("vec![{}]", elems.join(", ")));
                }
                return None;
            }
            E::Attribute(a) if name(&a.value) == Some("self") => {
                if let Some(ConstVal::List(v)) =
                    self.consts.get(&format!("self.{}", a.attr.as_str()))
                {
                    let elems: Vec<String> =
                        v.iter().map(|s| format!("{s:?}.to_owned()")).collect();
                    return Some(format!("vec![{}]", elems.join(", ")));
                }
                return None;
            }
            E::Call(c)
                if c.keywords.is_empty()
                    && self.utils
                    && attr(&c.func, "utils", "get_args")
                    && c.args.len() == 1
                    && name(&c.args[0]) == Some(self.msg) =>
            {
                return Some(
                    "args.split_whitespace().map(str::to_owned).collect::<Vec<_>>()".into(),
                );
            }
            E::List(l) => &l.elts,
            E::Tuple(t) => &t.elts,
            _ => return None,
        };
        if items.is_empty() {
            return Some("Vec::<String>::new()".into());
        }
        let values = items
            .iter()
            .map(|x| self.text(x, vars))
            .collect::<Option<Vec<_>>>()?;
        Some(format!("vec![{}]", values.join(", ")))
    }
    fn constant<'a>(&'a self, e: &'a E) -> Option<&'a str> {
        match e {
            E::Call(c) if attr(&c.func, "self", "strings") && c.keywords.is_empty() => {
                let [key] = c.args.as_slice() else {
                    return None;
                };
                self.strings.get(literal(key)?).copied()
            }
            E::Subscript(s) if attr(&s.value, "self", "strings") => {
                self.strings.get(literal(&s.slice)?).copied()
            }
            E::Name(n) => match self.consts.get(n.id.as_str()) {
                Some(ConstVal::Text(s)) => Some(s.as_str()),
                _ => None,
            },
            E::Attribute(a) if name(&a.value) == Some("self") => {
                match self.consts.get(&format!("self.{}", a.attr.as_str())) {
                    Some(ConstVal::Text(s)) => Some(s.as_str()),
                    _ => None,
                }
            }
            _ => literal(e),
        }
    }

    fn text_or_int(&self, e: &E, vars: &Locals) -> Option<String> {
        if let Some(t) = self.text(e, vars) {
            return Some(t);
        }
        self.int_expr(e, vars).map(|n| format!("{n}.to_string()"))
    }

    // Every expression produces an owned String. Python identifiers never enter Rust source.
    fn text(&self, e: &E, vars: &Locals) -> Option<String> {
        if let Some(s) = self.constant(e) {
            return Some(format!("{s:?}.to_owned()"));
        }
        let emit = |x: &E| self.text(x, vars);
        Some(match e {
            E::Name(_) => {
                let &(id, Kind::Text) = vars.get(name(e)?)? else {
                    return None;
                };
                format!("v{id}.clone()")
            }
            E::IfExp(i) => {
                let cond = self.condition(&i.test, vars)?;
                let yes = emit(&i.body)?;
                let no = emit(&i.orelse)?;
                format!("(if {cond} {{ {yes} }} else {{ {no} }})")
            }
            E::Subscript(s) => {
                if let Some(base) = name(&s.value) {
                    if let Some(&(id, Kind::Dict)) = vars.get(base) {
                        return Some(format!(
                            "v{id}(&{}).expect(\"missing key\").to_owned()",
                            emit(&s.slice)?
                        ));
                    }
                    if let Some(ConstVal::Dict(map)) = self.consts.get(base) {
                        let d = dictionary_from_map(map);
                        return Some(format!(
                            "({d})(&{}).expect(\"missing key\").to_owned()",
                            emit(&s.slice)?
                        ));
                    }
                    if let Some(&(id, Kind::List | Kind::Tuple)) = vars.get(base)
                        && let Some(idx) = self.int_expr(&s.slice, vars)
                    {
                        return Some(format!(
                            "{{ let __i = {idx}; let __u = if __i < 0 {{ v{id}.len().wrapping_sub((-__i) as usize) }} else {{ __i as usize }}; v{id}[__u].clone() }}"
                        ));
                    }
                }
                return None;
            }
            E::BinOp(b) if b.op == ast::Operator::Add => {
                format!("({} + &{})", emit(&b.left)?, emit(&b.right)?)
            }
            E::BinOp(b) if b.op == ast::Operator::Mult => {
                if let (Some(t), Some(n)) = (emit(&b.left), self.int_expr(&b.right, vars)) {
                    format!("{t}.repeat(({n}).clamp(0, 4096) as usize)")
                } else if let (Some(n), Some(t)) = (self.int_expr(&b.left, vars), emit(&b.right)) {
                    format!("{t}.repeat(({n}).clamp(0, 4096) as usize)")
                } else {
                    return None;
                }
            }
            E::BoolOp(b) if b.op == ast::BoolOp::Or => {
                let (last, rest) = b.values.split_last()?;
                let mut out = emit(last)?;
                for x in rest.iter().rev() {
                    out = format!(
                        "{{let s = {}; if s.is_empty() {{ {out} }} else {{ s }} }}",
                        emit(x)?
                    );
                }
                out
            }
            E::JoinedStr(j) => {
                let mut out = String::from("String::new()");
                for part in &j.values {
                    let value = match part {
                        E::FormattedValue(f)
                            if f.format_spec.is_none()
                                && matches!(
                                    f.conversion,
                                    ast::ConversionFlag::None | ast::ConversionFlag::Str
                                ) =>
                        {
                            self.text_or_int(&f.value, vars)?
                        }
                        E::Constant(_) => emit(part)?,
                        _ => return None,
                    };
                    out.push_str(&format!(" + &{value}"));
                }
                format!("({out})")
            }
            E::Call(c) if c.keywords.is_empty() => {
                if name(&c.func) == Some("str") && c.args.len() == 1 {
                    return self.text_or_int(&c.args[0], vars);
                }
                if name(&c.func) == Some("choice") && self.from_choice && c.args.len() == 1 {
                    self.used_random.set(true);
                    return Some(format!("choose(&{})", self.sequence(&c.args[0], vars)?));
                }
                if name(&c.func) == Some("escape") && self.html_escape && c.args.len() == 1 {
                    return Some(format!(
                        "{}.replace('&', \"&amp;\").replace('<', \"&lt;\").replace('>', \"&gt;\").replace('\"', \"&quot;\")",
                        emit(&c.args[0])?
                    ));
                }
                let E::Attribute(a) = c.func.as_ref() else {
                    return None;
                };
                match (a.attr.as_str(), c.args.as_slice()) {
                    ("get", [key, default]) => {
                        if let Some(&(id, Kind::Dict)) = vars.get(name(&a.value)?) {
                            format!(
                                "v{id}(&{}).map(str::to_owned).unwrap_or({})",
                                emit(key)?,
                                emit(default)?
                            )
                        } else if let Some(ConstVal::Dict(map)) = self.consts.get(name(&a.value)?) {
                            let d = dictionary_from_map(map);
                            format!(
                                "({d})(&{}).map(str::to_owned).unwrap_or({})",
                                emit(key)?,
                                emit(default)?
                            )
                        } else {
                            return None;
                        }
                    }
                    ("get_args_raw", [m])
                        if self.utils
                            && name(&a.value) == Some("utils")
                            && name(m) == Some(self.msg) =>
                    {
                        "args.to_owned()".into()
                    }
                    ("ascii_face", []) if self.utils && name(&a.value) == Some("utils") => {
                        self.used_random.set(true);
                        "choose(&[\"¯\\\\_(ツ)_/¯\".to_owned(), \"( ͡° ͜ʖ ͡°)\".to_owned(), \"(╯°□°）╯︵ ┻━┻\".to_owned(), \"ಠ_ಠ\".to_owned(), \"(づ｡◕‿‿◕｡)づ\".to_owned(), \"(ノಠ益ಠ)ノ彡┻━┻\".to_owned()])".into()
                    }
                    ("choice", [x]) if self.random && name(&a.value) == Some("random") => {
                        self.used_random.set(true);
                        format!("choose(&{})", self.sequence(x, vars)?)
                    }
                    ("get_lang_flag", [x]) if self.utils && name(&a.value) == Some("utils") => {
                        format!(
                            "{{ let s = {}; let code: Vec<_> = s.to_lowercase().chars().filter(char::is_ascii_alphanumeric).collect(); if code.len() == 2 {{ code.iter().map(|c| char::from_u32(c.to_ascii_uppercase() as u32 + ('🇦' as u32 - 'A' as u32)).unwrap()).collect::<String>() }} else {{ s }} }}",
                            emit(x)?
                        )
                    }
                    ("replace", [old, new]) => format!(
                        "{}.replace(&{}, &{})",
                        emit(&a.value)?,
                        emit(old)?,
                        emit(new)?
                    ),
                    ("join", [x]) => {
                        format!("{}.join(&{})", self.sequence(x, vars)?, emit(&a.value)?)
                    }
                    ("escape_html", [x]) if self.utils && name(&a.value) == Some("utils") => {
                        format!(
                            "{}.replace('&', \"&amp;\").replace('<', \"&lt;\").replace('>', \"&gt;\")",
                            emit(x)?
                        )
                    }
                    ("escape", [x]) if name(&a.value) == Some("html") => {
                        format!(
                            "{}.replace('&', \"&amp;\").replace('<', \"&lt;\").replace('>', \"&gt;\").replace('\"', \"&quot;\")",
                            emit(x)?
                        )
                    }
                    ("strip", []) => format!(
                        "{}.trim_matches(|c: char| c.is_whitespace() || ('\\x1c'..='\\x1f').contains(&c)).to_owned()",
                        emit(&a.value)?
                    ),
                    ("lstrip", []) => format!(
                        "{}.trim_start_matches(|c: char| c.is_whitespace() || ('\\x1c'..='\\x1f').contains(&c)).to_owned()",
                        emit(&a.value)?
                    ),
                    ("rstrip", []) => format!(
                        "{}.trim_end_matches(|c: char| c.is_whitespace() || ('\\x1c'..='\\x1f').contains(&c)).to_owned()",
                        emit(&a.value)?
                    ),
                    ("upper", []) => format!("{}.to_uppercase()", emit(&a.value)?),
                    ("lower", []) => format!("{}.to_lowercase()", emit(&a.value)?),
                    ("capitalize", []) => format!(
                        "{{ let s = {}; let mut c = s.chars(); match c.next() {{ None => String::new(), Some(f) => f.to_uppercase().collect::<String>() + &c.as_str().to_lowercase() }} }}",
                        emit(&a.value)?
                    ),
                    ("format", values) => {
                        // Only the shared Python/Rust subset: {}, {{ and }}.
                        let template = self.constant(&a.value)?;
                        let mut chars = template.chars();
                        let mut count = 0;
                        while let Some(ch) = chars.next() {
                            match ch {
                                '{' => match chars.next()? {
                                    '}' => count += 1,
                                    '{' => (),
                                    _ => return None,
                                },
                                '}' if chars.next()? != '}' => return None,
                                _ => (),
                            }
                        }
                        if count != values.len() {
                            return None;
                        }
                        let args = values
                            .iter()
                            .map(|v| self.text_or_int(v, vars))
                            .collect::<Option<Vec<_>>>()?;
                        format!("format!({template:?}, {})", args.join(", "))
                    }
                    _ => return None,
                }
            }
            _ => return None,
        })
    }

    fn answer(&self, e: &E, vars: &Locals) -> Option<String> {
        let E::Await(a) = e else { return None };
        let E::Call(c) = a.value.as_ref() else {
            return None;
        };
        if !c.keywords.is_empty() {
            return None;
        }
        let text = match c.args.as_slice() {
            [m, x]
                if self.utils && attr(&c.func, "utils", "answer") && name(m) == Some(self.msg) =>
            {
                x
            }
            [x] if attr(&c.func, self.msg, "edit") => x,
            _ => return None,
        };
        self.text(text, vars)
    }

    fn condition(&self, test: &E, vars: &Locals) -> Option<String> {
        match test {
            E::UnaryOp(u) if u.op == ast::UnaryOp::Not => {
                Some(format!("!({})", self.condition(&u.operand, vars)?))
            }
            E::BoolOp(b) => {
                let op = match b.op {
                    ast::BoolOp::And => " && ",
                    ast::BoolOp::Or => " || ",
                };
                let parts = b
                    .values
                    .iter()
                    .map(|v| self.condition(v, vars).map(|c| format!("({c})")))
                    .collect::<Option<Vec<_>>>()?;
                Some(parts.join(op))
            }
            E::Compare(c) => {
                let [op] = c.ops.as_slice() else { return None };
                let [rhs] = c.comparators.as_slice() else {
                    return None;
                };
                if let (Some(li), Some(ri)) =
                    (self.int_expr(&c.left, vars), self.int_expr(rhs, vars))
                {
                    let sym = match op {
                        ast::CmpOp::Eq => "==",
                        ast::CmpOp::NotEq => "!=",
                        ast::CmpOp::Lt => "<",
                        ast::CmpOp::LtE => "<=",
                        ast::CmpOp::Gt => ">",
                        ast::CmpOp::GtE => ">=",
                        _ => return None,
                    };
                    return Some(format!("({li} {sym} {ri})"));
                }
                let left = self.text(&c.left, vars)?;
                match op {
                    ast::CmpOp::In | ast::CmpOp::NotIn => {
                        let neg = if *op == ast::CmpOp::NotIn { "!" } else { "" };
                        if let Some(rn) = name(rhs) {
                            if let Some(&(id, Kind::Dict)) = vars.get(rn) {
                                return Some(format!("{neg}v{id}(&{left}).is_some()"));
                            }
                            if let Some(ConstVal::Dict(map)) = self.consts.get(rn) {
                                let d = dictionary_from_map(map);
                                return Some(format!("{neg}({d})(&{left}).is_some()"));
                            }
                        }
                        if let Some(seq) = self.sequence(rhs, vars) {
                            return Some(format!("{neg}{seq}.iter().any(|x| x == &{left})"));
                        }
                        if let Some(hay) = self.text(rhs, vars) {
                            return Some(format!("{neg}{hay}.contains(&{left})"));
                        }
                        None
                    }
                    ast::CmpOp::Eq | ast::CmpOp::NotEq => {
                        let symbol = if *op == ast::CmpOp::Eq { "==" } else { "!=" };
                        Some(format!("({left} {symbol} {})", self.text(rhs, vars)?))
                    }
                    _ => None,
                }
            }
            E::Call(c) if c.keywords.is_empty() => {
                let E::Attribute(a) = c.func.as_ref() else {
                    return None;
                };
                match (a.attr.as_str(), c.args.as_slice()) {
                    ("startswith", [p]) => Some(format!(
                        "{}.starts_with(&{})",
                        self.text(&a.value, vars)?,
                        self.text(p, vars)?
                    )),
                    ("endswith", [p]) => Some(format!(
                        "{}.ends_with(&{})",
                        self.text(&a.value, vars)?,
                        self.text(p, vars)?
                    )),
                    ("isdigit", []) => Some(format!(
                        "{{ let s = {}; !s.is_empty() && s.chars().all(|c| c.is_ascii_digit()) }}",
                        self.text(&a.value, vars)?
                    )),
                    ("isalpha", []) => Some(format!(
                        "{{ let s = {}; !s.is_empty() && s.chars().all(char::is_alphabetic) }}",
                        self.text(&a.value, vars)?
                    )),
                    _ => None,
                }
            }
            _ => {
                if let Some(seq) = self.sequence(test, vars) {
                    return Some(format!("!{seq}.is_empty()"));
                }
                if let Some(n) = self.int_expr(test, vars) {
                    return Some(format!("({n} != 0)"));
                }
                Some(format!("!{}.is_empty()", self.text(test, vars)?))
            }
        }
    }

    fn effects(&self, body: &[S], vars: &Locals) -> Option<String> {
        let mut out = String::new();
        for stmt in body {
            match stmt {
                S::If(b) => {
                    let cond = self.condition(&b.test, vars)?;
                    let yes = self.effects(&b.body, vars)?;
                    let no = self.effects(&b.orelse, vars)?;
                    out.push_str(&format!("if {cond} {{\n{yes}}} else {{\n{no}}}\n"));
                }
                S::Expr(x) => {
                    let E::Call(c) = x.value.as_ref() else {
                        return None;
                    };
                    let E::Attribute(a) = c.func.as_ref() else {
                        return None;
                    };
                    if a.attr.as_str() != "append" || !c.keywords.is_empty() {
                        return None;
                    }
                    let [value] = c.args.as_slice() else {
                        return None;
                    };
                    let &(id, Kind::List) = vars.get(name(&a.value)?)? else {
                        return None;
                    };
                    out.push_str(&format!("v{id}.push({});\n", self.text(value, vars)?));
                }
                _ => return None,
            }
        }
        Some(out)
    }

    fn sleep_ms(&self, e: &E) -> Option<u64> {
        let E::Await(a) = e else { return None };
        let E::Call(c) = a.value.as_ref() else {
            return None;
        };
        if !c.keywords.is_empty() || c.args.len() != 1 {
            return None;
        }
        if !(attr(&c.func, "asyncio", "sleep") || attr(&c.func, "utils", "sleep")) {
            return None;
        }
        let secs = match &c.args[0] {
            E::Constant(k) => match &k.value {
                ast::Constant::Int(i) => i.to_string().parse::<f64>().ok()?,
                ast::Constant::Float(f) if f.is_finite() => *f,
                _ => return None,
            },
            _ => return None,
        };
        if !(0.0..=30.0).contains(&secs) {
            return None;
        }
        Some((secs * 1000.0) as u64)
    }

    fn is_logger_stmt(stmt: &S) -> bool {
        let S::Expr(e) = stmt else { return false };
        let E::Call(c) = e.value.as_ref() else {
            return false;
        };
        let E::Attribute(a) = c.func.as_ref() else {
            return false;
        };
        matches!(name(&a.value), Some("logger" | "logging"))
            && matches!(
                a.attr.as_str(),
                "debug" | "info" | "warning" | "warn" | "error" | "exception" | "critical"
            )
    }

    // A non-final if must return on its taken branch; no branch-local bindings leak.
    fn block(&self, body: &[S], mut vars: Locals, require_return: bool) -> Option<String> {
        if let [rest @ .., S::Expr(x), S::Return(r)] = body
            && r.value.is_none()
            && matches!(x.value.as_ref(), E::Await(_))
        {
            return self.block(&body[..rest.len() + 1], vars, false);
        }
        let mut code = String::new();
        for (i, s) in body.iter().enumerate() {
            let last = i + 1 == body.len();
            match s {
                S::Pass(_) if !last => {}
                _ if !last && Self::is_logger_stmt(s) => {}
                S::Expr(x) if !last && self.sleep_ms(&x.value).is_some() => {
                    let ms = self.sleep_ms(&x.value)?;
                    self.used_sleep.set(true);
                    code.push_str(&format!("host_sleep_ms({ms});\n"));
                }
                S::Expr(x) if !last && self.answer(&x.value, &vars).is_some() => {
                    let txt = self.answer(&x.value, &vars)?;
                    self.used_answer.set(true);
                    code.push_str(&format!("host_answer(&({txt}));\n"));
                }
                S::AugAssign(a) if !last && a.op == ast::Operator::Add => {
                    let id = name(&a.target)?;
                    let &(n, kind) = vars.get(id)?;
                    match kind {
                        Kind::Text => {
                            let rhs = self.text(&a.value, &vars)?;
                            code.push_str(&format!("v{n}.push_str(&{rhs});\n"));
                        }
                        Kind::Int => {
                            let rhs = self.int_expr(&a.value, &vars)?;
                            code.push_str(&format!("v{n} = v{n}.wrapping_add({rhs});\n"));
                        }
                        _ => return None,
                    }
                }
                S::Assign(a) if !last => {
                    let [target] = a.targets.as_slice() else {
                        return None;
                    };
                    let id = name(target)?;
                    if matches!(id, "self" | "utils" | "random") || id == self.msg {
                        return None;
                    }
                    let (kind, rhs) = match a.value.as_ref() {
                        E::List(_) => (Kind::List, self.sequence(&a.value, &vars)?),
                        E::Tuple(_) => (Kind::Tuple, self.sequence(&a.value, &vars)?),
                        E::Dict(d) => (Kind::Dict, dictionary(d)?),
                        E::Call(c)
                            if c.keywords.is_empty()
                                && self.utils
                                && attr(&c.func, "utils", "get_args")
                                && c.args.len() == 1
                                && name(&c.args[0]) == Some(self.msg) =>
                        {
                            (
                                Kind::List,
                                "args.split_whitespace().map(str::to_owned).collect::<Vec<_>>()"
                                    .into(),
                            )
                        }
                        E::Call(c) if matches!(c.func.as_ref(), E::Attribute(a) if a.attr.as_str() == "split") =>
                        {
                            let E::Attribute(a) = c.func.as_ref() else {
                                return None;
                            };
                            if !c.keywords.is_empty() {
                                return None;
                            }
                            let s = self.text(&a.value, &vars)?;
                            let split = match c.args.as_slice() {
                                [] => "split_whitespace()".to_owned(),
                                [sep] if !literal(sep)?.is_empty() => {
                                    format!("split({:?})", literal(sep)?)
                                }
                                _ => return None,
                            };
                            (
                                Kind::List,
                                format!("{s}.{split}.map(str::to_owned).collect::<Vec<_>>()"),
                            )
                        }
                        _ => {
                            if let Some(t) = self.text(&a.value, &vars) {
                                (Kind::Text, t)
                            } else if let Some(n) = self.int_expr(&a.value, &vars) {
                                (Kind::Int, n)
                            } else {
                                return None;
                            }
                        }
                    };
                    if let Some(&(n, prev_kind)) = vars.get(id)
                        && prev_kind == kind
                        && matches!(kind, Kind::Text | Kind::Int | Kind::List)
                    {
                        code.push_str(&format!("v{n} = {rhs};\n"));
                    } else {
                        let n = vars.len();
                        vars.insert(id.into(), (n, kind));
                        let modifier = if matches!(kind, Kind::List | Kind::Text | Kind::Int) {
                            "mut "
                        } else {
                            ""
                        };
                        code.push_str(&format!("let {modifier}v{n} = {rhs};\n"));
                    }
                }
                S::For(f) if !last && f.orelse.is_empty() => {
                    let target = name(&f.target)?;
                    if vars.contains_key(target)
                        || matches!(target, "self" | "utils" | "random")
                        || target == self.msg
                    {
                        return None;
                    }
                    let iter = if let Some(seq) = self.sequence(&f.iter, &vars) {
                        format!("{seq}.iter().cloned()")
                    } else {
                        format!(
                            "{}.chars().map(|c| c.to_string())",
                            self.text(&f.iter, &vars)?
                        )
                    };
                    let mut locals = vars.clone();
                    let id = vars.len();
                    locals.insert(target.into(), (id, Kind::Text));
                    let body = self.effects(&f.body, &locals)?;
                    code.push_str(&format!("for v{id} in {iter} {{\n{body}}}\n"));
                }
                S::If(b) => {
                    let cond = self.condition(&b.test, &vars)?;
                    let yes = self.block(&b.body, vars.clone(), !last || require_return)?;
                    code.push_str(&format!("if {cond} {{\n{yes}}}"));
                    if last {
                        let no = self.block(&b.orelse, vars, require_return)?;
                        return Some(format!("{code} else {{\n{no}}}\n"));
                    }
                    if !b.orelse.is_empty() {
                        return None;
                    }
                    code.push('\n');
                }
                _ if last => {
                    let e = match s {
                        S::Return(r) => r.value.as_deref()?,
                        S::Expr(x) if !require_return => &x.value,
                        _ => return None,
                    };
                    let txt = self.answer(e, &vars)?;
                    if self.used_answer.get() {
                        return Some(format!(
                            "{code}host_answer(&({txt}));\nreturn String::new();\n"
                        ));
                    }
                    return Some(format!("{code}return {txt};\n"));
                }
                _ => return None,
            }
        }
        None
    }
}

fn eval_const_val(e: &E) -> Option<ConstVal> {
    if let Some(s) = literal(e) {
        return Some(ConstVal::Text(s.to_owned()));
    }
    if let Some(n) = int_lit(e) {
        return Some(ConstVal::Int(n));
    }
    match e {
        E::List(l) => {
            let items = l
                .elts
                .iter()
                .map(|x| literal(x).map(str::to_owned))
                .collect::<Option<Vec<_>>>()?;
            Some(ConstVal::List(items))
        }
        E::Tuple(t) => {
            let items = t
                .elts
                .iter()
                .map(|x| literal(x).map(str::to_owned))
                .collect::<Option<Vec<_>>>()?;
            Some(ConstVal::List(items))
        }
        E::Dict(d) => {
            let mut map = BTreeMap::new();
            for (k, v) in d.keys.iter().zip(&d.values) {
                map.insert(literal(k.as_ref()?)?.to_owned(), literal(v)?.to_owned());
            }
            Some(ConstVal::Dict(map))
        }
        _ => None,
    }
}

fn is_noop_client_ready(f: &ast::StmtAsyncFunctionDef) -> bool {
    for s in &f.body {
        if matches!(s, S::Pass(_)) || matches!(s, S::Expr(e) if literal(&e.value).is_some()) {
            continue;
        }
        if let S::Assign(a) = s
            && let [E::Attribute(t)] = a.targets.as_slice()
            && name(&t.value) == Some("self")
            && matches!(t.attr.as_str(), "client" | "_client" | "db" | "_db")
            && name(&a.value).is_some()
        {
            continue;
        }
        return false;
    }
    true
}

pub(super) fn generate(src: &str) -> Option<String> {
    let suite = ast::Suite::parse(src, "<module>").ok()?;
    let (_, mut body) = doc(&suite);
    let mut loader = false;
    let mut utils = false;
    let mut random = false;
    let mut from_choice = false;
    let mut from_randint = false;
    let mut html_escape = false;
    let mut consts = BTreeMap::<String, ConstVal>::new();
    let mut alias: Option<&str> = None;
    let mut cls_def: Option<&ast::StmtClassDef> = None;

    for stmt in body {
        if matches!(stmt, S::Pass(_)) || matches!(stmt, S::Expr(x) if literal(&x.value).is_some()) {
            continue;
        }
        if let S::Import(i) = stmt {
            for a in &i.names {
                if a.asname.is_some() {
                    return None;
                }
                match a.name.as_str() {
                    "random" => random = true,
                    "logging" | "asyncio" | "html" | "typing" => {}
                    _ => return None,
                }
            }
            continue;
        }
        if let S::ImportFrom(import) = stmt {
            let level = import.level?.to_usize();
            let module = import.module.as_deref();
            if level == 0 {
                match module {
                    Some(
                        "telethon.tl.types" | "herokutl.tl.types" | "hikkatl.tl.types"
                        | "hikkatl.types" | "herokutl.types" | "typing" | "__future__",
                    ) => continue,
                    Some("random") => {
                        for a in &import.names {
                            if a.asname.is_some() {
                                return None;
                            }
                            match a.name.as_str() {
                                "choice" => from_choice = true,
                                "randint" => from_randint = true,
                                _ => return None,
                            }
                        }
                        continue;
                    }
                    Some("html") => {
                        for a in &import.names {
                            if a.asname.is_some() || a.name.as_str() != "escape" {
                                return None;
                            }
                            html_escape = true;
                        }
                        continue;
                    }
                    Some("hikka" | "heroku" | "ratko") => {
                        for a in &import.names {
                            if a.asname.is_some() {
                                return None;
                            }
                            match a.name.as_str() {
                                "loader" => loader = true,
                                "utils" => utils = true,
                                _ => return None,
                            }
                        }
                        continue;
                    }
                    _ => return None,
                }
            } else if level == 2 && module.is_none() {
                for a in &import.names {
                    if a.asname.is_some() {
                        return None;
                    }
                    match a.name.as_str() {
                        "loader" => loader = true,
                        "utils" => utils = true,
                        _ => return None,
                    }
                }
                continue;
            } else if level == 2 && module == Some("types") {
                continue;
            } else {
                return None;
            }
        }
        if let S::Assign(a) = stmt {
            let [target] = a.targets.as_slice() else {
                return None;
            };
            let id = name(target)?;
            if id == "__version__" {
                continue;
            }
            if id == "logger"
                && let E::Call(c) = a.value.as_ref()
                && attr(&c.func, "logging", "getLogger")
            {
                continue;
            }
            if attr(&a.value, "loader", "Module") && !matches!(id, "loader" | "utils") {
                alias = Some(id);
                continue;
            }
            if let Some(cv) = eval_const_val(&a.value) {
                consts.insert(id.to_owned(), cv);
                continue;
            }
            return None;
        }
        if let S::ClassDef(c) = stmt {
            if cls_def.is_some() {
                return None;
            }
            cls_def = Some(c);
            continue;
        }
        return None;
    }
    let _ = &mut body;
    if !loader {
        return None;
    }
    let cls = cls_def?;
    let [base] = cls.bases.as_slice() else {
        return None;
    };
    if !(attr(base, "loader", "Module") || alias.is_some() && name(base) == alias)
        || !cls.keywords.is_empty()
        || !cls.type_params.is_empty()
        || matches!(cls.name.as_str(), "utils" | "loader")
        || !cls.decorator_list.iter().all(|d| {
            attr(d, "loader", "tds")
                || attr(d, "loader", "unrestricted")
                || attr(d, "loader", "owner")
                || attr(d, "loader", "sudo")
                || attr(d, "loader", "ratelimit")
        })
    {
        return None;
    }
    let (_, cls_body) = doc(&cls.body);
    let mut strings: Option<BTreeMap<&str, &str>> = None;
    let mut raw_translations: Vec<(&str, &ast::StmtAssign)> = Vec::new();
    let mut methods: Vec<&ast::StmtAsyncFunctionDef> = Vec::new();

    for stmt in cls_body {
        if matches!(stmt, S::Pass(_)) || matches!(stmt, S::Expr(e) if literal(&e.value).is_some()) {
            continue;
        }
        match stmt {
            S::Assign(a) => {
                let [target] = a.targets.as_slice() else {
                    return None;
                };
                let key = name(target)?;
                if key == "strings" {
                    let E::Dict(d) = a.value.as_ref() else {
                        return None;
                    };
                    let mut map = BTreeMap::new();
                    for (k, v) in d.keys.iter().zip(&d.values) {
                        map.insert(literal(k.as_ref()?)?, literal(v)?);
                    }
                    strings = Some(map);
                } else if let Some(lang) = key.strip_prefix("strings_") {
                    if lang.len() != 2 || !lang.bytes().all(|b| b.is_ascii_lowercase()) {
                        return None;
                    }
                    raw_translations.push((lang, a));
                } else if let Some(cv) = eval_const_val(&a.value) {
                    consts.insert(format!("self.{key}"), cv);
                } else {
                    return None;
                }
            }
            S::AsyncFunctionDef(f) => {
                if f.name.as_str() == "client_ready" {
                    if is_noop_client_ready(f) {
                        continue;
                    }
                    return None;
                }
                methods.push(f);
            }
            _ => return None,
        }
    }
    let strings = strings?;
    let display = super::transpile::sanitize_display_name(strings.get("name")?, cls.name.as_str())?;
    let mut translations = BTreeMap::new();
    for (lang, a) in raw_translations {
        let mut translated = strings.clone();
        if name(&a.value) == Some("strings") {
            translations.insert(lang, translated);
        } else if let E::Dict(dict) = a.value.as_ref() {
            for (key, val) in dict.keys.iter().zip(&dict.values) {
                translated.insert(literal(key.as_ref()?)?, literal(val)?);
            }
            translations.insert(lang, translated);
        } else {
            return None;
        }
    }
    if !(1..=24).contains(&methods.len()) {
        return None;
    }
    let mut commands = BTreeMap::new();
    let mut arms = String::new();
    let mut localized = false;
    let mut need_random = false;
    let mut need_sleep = false;
    let mut need_answer = false;
    for f in methods {
        let id = f.name.as_str();
        let mut is_cmd_deco = false;
        let mut deco_doc: Option<&str> = None;
        for d in &f.decorator_list {
            if attr(d, "loader", "command") {
                is_cmd_deco = true;
            } else if let E::Call(c) = d
                && attr(&c.func, "loader", "command")
            {
                is_cmd_deco = true;
                if let Some(first) = c.args.first() {
                    deco_doc = literal(first);
                }
                for kw in &c.keywords {
                    let k = kw.arg.as_deref()?;
                    if k.ends_with("_doc") || k.ends_with("_docs") {
                        let s = literal(&kw.value)?;
                        if k == "ru_doc" || deco_doc.is_none() {
                            deco_doc = Some(s);
                        }
                    } else if k == "alias" && literal(&kw.value).is_some() {
                        // accepted
                    } else {
                        return None;
                    }
                }
            } else if attr(d, "loader", "unrestricted")
                || attr(d, "loader", "owner")
                || attr(d, "loader", "sudo")
                || attr(d, "loader", "ratelimit")
            {
                // accepted
            } else {
                return None;
            }
        }
        if !is_cmd_deco && !(id.ends_with("cmd") && id.len() > 3 && !id.starts_with('_')) {
            return None;
        }
        let args = &f.args;
        let [this, message] = args.args.as_slice() else {
            return None;
        };
        let msg = message.def.arg.as_str();
        if this.def.arg.as_str() != "self"
            || matches!(msg, "self" | "utils" | "random")
            || !args.posonlyargs.is_empty()
            || !args.kwonlyargs.is_empty()
            || args.vararg.is_some()
            || args.kwarg.is_some()
            || args.args.iter().any(|p| p.default.is_some())
            || !f.type_params.is_empty()
            || id == "strings"
        {
            return None;
        }
        let cmd = id
            .strip_suffix("cmd")
            .filter(|s| !s.is_empty())
            .unwrap_or(id)
            .to_ascii_lowercase();
        let (body_doc, body) = doc(&f.body);
        let desc = if !body_doc.is_empty() {
            body_doc
        } else {
            deco_doc.unwrap_or("")
        };
        if cmd.len() > 32
            || !cmd.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            || desc.len() > 256
            || commands.insert(cmd.clone(), desc).is_some()
        {
            return None;
        }
        let render = |strings_map| -> Option<(String, bool, bool, bool)> {
            let helper = Command {
                strings: strings_map,
                consts: &consts,
                msg,
                random,
                from_choice,
                from_randint,
                html_escape,
                utils,
                used_random: std::cell::Cell::new(false),
                used_sleep: std::cell::Cell::new(false),
                used_answer: std::cell::Cell::new(false),
            };
            let code = helper.block(body, Locals::new(), false)?;
            Some((
                code,
                helper.used_random.get(),
                helper.used_sleep.get(),
                helper.used_answer.get(),
            ))
        };
        let (code, r1, s1, a1) = render(&strings)?;
        need_random |= r1;
        need_sleep |= s1;
        need_answer |= a1;
        let mut variants = String::new();
        for (lang, dict) in &translations {
            let (variant, r2, s2, a2) = render(dict)?;
            need_random |= r2;
            need_sleep |= s2;
            need_answer |= a2;
            if variant != code {
                variants.push_str(&format!("{lang:?} => {{\n{variant}}}\n"));
            }
        }
        if variants.is_empty() {
            arms.push_str(&format!("{cmd:?} => {{\n{code}}}\n"));
        } else {
            localized = true;
            arms.push_str(&format!(
                "{cmd:?} => match language().as_str() {{\n{variants}_ => {{\n{code}}}\n}},\n"
            ));
        }
    }
    let manifest =
        serde_json::json!({"abi":2,"html":true,"name":display,"commands":commands,"options":{},"channel":super::transpile::extract_meta_developer(src)})
            .to_string();
    if manifest.len() > 16384 {
        return None;
    }
    let mut helpers = String::new();
    if need_random || need_sleep || need_answer || localized {
        helpers.push_str(HOST);
    }
    if need_random {
        helpers.push_str(RANDOM);
    }
    if need_sleep {
        helpers.push_str(SLEEP_HELPER);
    }
    if need_answer {
        helpers.push_str(ANSWER_HELPER);
    }
    if localized {
        helpers.push_str(LANG);
    }
    Some(format!(
        r#"const MANIFEST: &str = {manifest:?};
{helpers}
#[allow(unused_variables, unused_parens, unused_mut)]
fn run(cmd: &str, args: &str) -> String {{
    match cmd {{
{arms}        _ => String::new(),
    }}
}}

static mut BUFFER: [u8; 65536] = [0; 65536];
#[unsafe(no_mangle)]
pub extern "C" fn ratko_buffer() -> *mut u8 {{
    (&raw mut BUFFER).cast()
}}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn ratko_run(len: usize) -> i32 {{
    if len > 65536 {{ return -1; }}
    let ptr = ratko_buffer();
    let input = unsafe {{ std::slice::from_raw_parts(ptr, len) }};
    let output = if len == 0 {{ MANIFEST.to_owned() }} else {{
        let Ok(s) = std::str::from_utf8(input) else {{ return -1 }};
        let Some((cmd, args)) = s.split_once('\n') else {{ return -1 }};
        run(cmd, args)
    }};
    if output.len() > 65536 {{ return -1; }}
    unsafe {{ ptr.copy_from_nonoverlapping(output.as_ptr(), output.len()) }};
    output.len() as i32
}}
"#
    ))
}
