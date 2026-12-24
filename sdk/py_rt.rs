#![allow(dead_code, unused_variables, unused_mut)]
//! Ratko ABI v2 self-contained Python-like runtime for WASM plugins (std-only).

use std::cmp::Ordering;
use std::fmt;
use std::sync::Mutex;

#[link(wasm_import_module = "ratko")]
unsafe extern "C" {
    fn host_call(req_ptr: i32, req_len: i32, out_ptr: i32, out_cap: i32) -> i32;
}

static BUFFER: Mutex<[u8; 65536]> = Mutex::new([0; 65536]);

#[unsafe(no_mangle)]
pub extern "C" fn ratko_buffer() -> i32 {
    BUFFER.lock().unwrap().as_mut_ptr() as i32
}

#[unsafe(no_mangle)]
pub extern "C" fn ratko_run(len: i32) -> i32 {
    if len == 0 {
        let manifest = crate::MANIFEST.as_bytes();
        let mut data = BUFFER.lock().unwrap();
        if manifest.len() > data.len() {
            return -1;
        }
        data[..manifest.len()].copy_from_slice(manifest);
        return manifest.len() as i32;
    }
    if len < 0 || (len as usize) > 65536 {
        return -1;
    }
    let request = {
        let data = BUFFER.lock().unwrap();
        String::from_utf8_lossy(&data[..len as usize]).into_owned()
    };
    let (header, req_args) = match request.split_once('\n') {
        Some((h, a)) => (h, a),
        None => (request.as_str(), ""),
    };
    let mut parts = header.split('\0');
    let cmd = parts.next().unwrap_or("").to_owned();
    let header_opts: Vec<(String, String)> = parts
        .filter_map(|p| p.split_once('='))
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();

    let mut rt = Rt::new();
    if !cmd.is_empty() {
        rt.cmd = cmd;
    }
    if !req_args.is_empty() || rt.args.is_empty() {
        rt.args = req_args.to_owned();
    }
    if !header_opts.is_empty() {
        rt.merge_header_options(header_opts);
    }

    if let Err(e) = crate::py_main(&mut rt) {
        let detail: String = e.to_string().chars().take(512).collect();
        BUFFER.lock().unwrap()[..detail.len()].copy_from_slice(detail.as_bytes());
        return -(detail.len() as i32) - 1;
    }

    if rt.final_output.is_empty() {
        return 0;
    }
    let out = rt.final_output.as_bytes();
    let mut data = BUFFER.lock().unwrap();
    if out.len() > data.len() {
        return -1;
    }
    data[..out.len()].copy_from_slice(out);
    out.len() as i32
}

// ============================================================================
// Errors & Dynamic Value Type
// ============================================================================

#[derive(Clone, Debug)]
pub struct PyErr {
    pub input_hint: Option<&'static str>,
    pub kind: String,
    pub msg: String,
    origin: Option<(&'static str, usize)>,
    callers: Vec<(&'static str, usize)>,
}

impl PyErr {
    pub fn new(kind: impl Into<String>, msg: impl Into<String>) -> Self {
        Self {
            kind: kind.into(),
            input_hint: None,
            msg: msg.into(),
            origin: None,
            callers: Vec::new(),
        }
    }

    pub fn input(mut self, kind: &str, hint: &'static str) -> Self {
        if self.kind == kind && self.origin.is_none() {
            self.input_hint = Some(hint);
        }
        self
    }

    pub fn locate(mut self, function: &'static str, line: usize) -> Self {
        if self.origin.is_none() && line > 0 {
            self.origin = Some((function, line));
        } else if line > 0 && self.callers.len() < 32 {
            self.callers.push((function, line));
        }
        self
    }
}

impl fmt::Display for PyErr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some((function, line)) = self.origin {
            write!(f, "{function}, строка {line}: ")?;
        }
        if self.msg.is_empty() {
            f.write_str(&self.kind)?;
        } else {
            write!(f, "{}: {}", self.kind, self.msg)?;
        }
        for (function, line) in &self.callers {
            write!(f, "\n  ↳ {function}, строка {line}")?;
        }
        Ok(())
    }
}

pub type PyRes<T> = Result<T, PyErr>;

#[derive(Clone, Debug)]
pub enum Val {
    None,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    Bytes(Vec<u8>),
    List(Vec<Val>),
    Dict(Vec<(String, Val)>),
    // Shared snapshots avoid recursively cloning every child on attribute reads.
    Obj(String, std::rc::Rc<Vec<(String, Val)>>),
}

impl Val {
    pub fn fields(&self) -> &[(String, Val)] {
        match self {
            Val::Obj(_, fields) => fields,
            Val::Dict(fields) => fields,
            _ => &[],
        }
    }
    fn fields_mut(&mut self) -> Option<&mut Vec<(String, Val)>> {
        match self {
            Val::Obj(_, fields) => Some(std::rc::Rc::make_mut(fields)),
            Val::Dict(fields) => Some(fields),
            _ => None,
        }
    }
    pub fn truthy(&self) -> bool {
        match self {
            Val::Obj(k, _) if k == "DbPointer" => self.dict_get("value").is_some_and(Val::truthy),
            Val::Obj(k, _) if k == "TTLCache" => self.py_len().unwrap_or(0) != 0,
            Val::None => false,
            Val::Bool(b) => *b,
            Val::Int(n) => *n != 0,
            Val::Float(f) => *f != 0.0,
            Val::Str(s) => !s.is_empty(),
            Val::Bytes(b) => !b.is_empty(),
            Val::List(v) => !v.is_empty(),
            Val::Dict(m) => !m.is_empty(),
            Val::Obj(_, _) => true,
        }
    }

    fn repr(&self) -> String {
        match self {
            Val::Str(s) => format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'")),
            other => other.to_str(),
        }
    }

    pub fn to_str(&self) -> String {
        match self {
            Val::None => "None".into(),
            Val::Bool(true) => "True".into(),
            Val::Bool(false) => "False".into(),
            Val::Int(n) => n.to_string(),
            Val::Float(f) => format_float(*f),
            Val::Str(s) => s.clone(),
            Val::Bytes(b) => {
                let mut out = String::from("b'");
                for &byte in b {
                    match byte {
                        b'\\' => out.push_str("\\\\"),
                        b'\'' => out.push_str("\\'"),
                        b'\n' => out.push_str("\\n"),
                        b'\r' => out.push_str("\\r"),
                        b'\t' => out.push_str("\\t"),
                        0x20..=0x7e => out.push(byte as char),
                        _ => out.push_str(&format!("\\x{byte:02x}")),
                    }
                }
                out.push('\'');
                out
            }
            Val::List(items) => {
                let inner: Vec<String> = items.iter().map(Val::repr).collect();
                format!("[{}]", inner.join(", "))
            }
            Val::Dict(items) => {
                let inner: Vec<String> = items
                    .iter()
                    .map(|(k, v)| format!("'{}': {}", k.replace('\'', "\\'"), v.repr()))
                    .collect();
                format!("{{{}}}", inner.join(", "))
            }
            Val::Obj(kind, fields) => {
                if let Some(Val::Str(msg)) = self.dict_get("__error_text") {
                    return msg.clone();
                }
                if kind == "PathObj"
                    && let Some((_, Val::Str(p))) = fields.iter().find(|(k, _)| k == "path")
                {
                    return p.clone();
                }
                if kind == "UUID"
                    && let Some((_, Val::Str(s))) = fields.iter().find(|(k, _)| k == "str")
                {
                    return s.clone();
                }
                format!("<{kind}>")
            }
        }
    }

    pub fn to_int(&self) -> PyRes<i64> {
        match self {
            Val::Int(n) => Ok(*n),
            Val::Bool(b) => Ok(if *b { 1 } else { 0 }),
            Val::Float(f) if f.is_nan() => {
                Err(PyErr::new("ValueError", "cannot convert NaN to integer"))
            }
            Val::Float(f) if *f < i64::MIN as f64 || *f >= -(i64::MIN as f64) => {
                Err(int_overflow())
            }
            Val::Float(f) => Ok(*f as i64),
            Val::Str(s) => s
                .trim()
                .parse::<i64>()
                .map_err(|_| PyErr::new("ValueError", format!("invalid literal for int(): {s:?}"))),
            Val::Bytes(b) => std::str::from_utf8(b)
                .ok()
                .and_then(|s| s.trim().parse::<i64>().ok())
                .ok_or_else(|| PyErr::new("ValueError", "invalid bytes literal for int()")),
            _ => Err(PyErr::new(
                "TypeError",
                "int() argument must be a string or a number",
            )),
        }
    }

    pub fn to_float(&self) -> PyRes<f64> {
        match self {
            Val::Float(f) => Ok(*f),
            Val::Int(n) => Ok(*n as f64),
            Val::Bool(b) => Ok(if *b { 1.0 } else { 0.0 }),
            Val::Str(s) => s.trim().parse::<f64>().map_err(|_| {
                PyErr::new(
                    "ValueError",
                    format!("could not convert string to float: {s:?}"),
                )
            }),
            Val::Bytes(b) => std::str::from_utf8(b)
                .ok()
                .and_then(|s| s.trim().parse::<f64>().ok())
                .ok_or_else(|| PyErr::new("ValueError", "could not convert bytes to float")),
            _ => Err(PyErr::new(
                "TypeError",
                "float() argument must be a string or a number",
            )),
        }
    }

    fn as_num_pair(&self, other: &Val) -> Option<NumPair> {
        match (self, other) {
            (Val::Int(a), Val::Int(b)) => Some(NumPair::Int(*a, *b)),
            (Val::Bool(a), Val::Bool(b)) => Some(NumPair::Int(*a as i64, *b as i64)),
            (Val::Bool(a), Val::Int(b)) => Some(NumPair::Int(*a as i64, *b)),
            (Val::Int(a), Val::Bool(b)) => Some(NumPair::Int(*a, *b as i64)),
            (Val::Float(a), Val::Float(b)) => Some(NumPair::Float(*a, *b)),
            (Val::Float(a), Val::Int(b)) => Some(NumPair::Float(*a, *b as f64)),
            (Val::Int(a), Val::Float(b)) => Some(NumPair::Float(*a as f64, *b)),
            (Val::Float(a), Val::Bool(b)) => Some(NumPair::Float(*a, *b as i64 as f64)),
            (Val::Bool(a), Val::Float(b)) => Some(NumPair::Float(*a as i64 as f64, *b)),
            _ => None,
        }
    }

    fn index(&self) -> PyRes<i64> {
        match self {
            Val::Int(n) => Ok(*n),
            Val::Bool(b) => Ok(*b as i64),
            _ => Err(PyErr::new("TypeError", "sequence index must be an integer")),
        }
    }

    pub fn py_eq(&self, other: &Val) -> bool {
        if let (Val::Int(n), Val::Float(f)) | (Val::Float(f), Val::Int(n)) = (self, other) {
            return cmp_int_float(*n, *f) == Some(Ordering::Equal);
        }
        if let Some(pair) = self.as_num_pair(other) {
            return match pair {
                NumPair::Int(a, b) => a == b,
                NumPair::Float(a, b) => a == b,
            };
        }
        match (self, other) {
            (Val::None, Val::None) => true,
            (Val::Str(a), Val::Str(b)) => a == b,
            (Val::Bytes(a), Val::Bytes(b)) => a == b,
            (Val::List(a), Val::List(b)) => {
                a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.py_eq(y))
            }
            (Val::Dict(a), Val::Dict(b)) => {
                a.len() == b.len()
                    && a.iter().all(|(k, v)| {
                        b.iter()
                            .find(|(bk, _)| bk == k)
                            .is_some_and(|(_, bv)| v.py_eq(bv))
                    })
            }
            (Val::Obj(k1, f1), Val::Obj(k2, f2)) => {
                k1 == k2
                    && f1.len() == f2.len()
                    && f1.iter().all(|(k, v)| {
                        f2.iter()
                            .find(|(bk, _)| bk == k)
                            .is_some_and(|(_, bv)| v.py_eq(bv))
                    })
            }
            _ => false,
        }
    }

    pub fn py_cmp(&self, other: &Val) -> PyRes<Ordering> {
        if let (Val::Obj(a, _), Val::Obj(b, _)) = (self, other)
            && a == b
            && matches!(a.as_str(), "DateTime" | "TimeDelta")
        {
            let key = if a == "DateTime" {
                "timestamp"
            } else {
                "total_secs"
            };
            return self.get_attr(key)?.py_cmp(&other.get_attr(key)?);
        }
        if let (Val::Int(n), Val::Float(f)) | (Val::Float(f), Val::Int(n)) = (self, other) {
            let ord = cmp_int_float(*n, *f)
                .ok_or_else(|| PyErr::new("ValueError", "cannot compare NaN"))?;
            return Ok(if matches!(self, Val::Float(_)) {
                ord.reverse()
            } else {
                ord
            });
        }
        if let Some(pair) = self.as_num_pair(other) {
            return match pair {
                NumPair::Int(a, b) => Ok(a.cmp(&b)),
                NumPair::Float(a, b) => a
                    .partial_cmp(&b)
                    .ok_or_else(|| PyErr::new("ValueError", "cannot compare NaN")),
            };
        }
        match (self, other) {
            (Val::Str(a), Val::Str(b)) => Ok(a.cmp(b)),
            (Val::Bytes(a), Val::Bytes(b)) => Ok(a.cmp(b)),
            (Val::List(a), Val::List(b)) => {
                for (x, y) in a.iter().zip(b.iter()) {
                    if !x.py_eq(y) {
                        return x.py_cmp(y);
                    }
                }
                Ok(a.len().cmp(&b.len()))
            }
            _ => Err(PyErr::new(
                "TypeError",
                "ordering not supported between instances",
            )),
        }
    }

    pub fn py_add(&self, other: &Val) -> PyRes<Val> {
        if let Some(pair) = self.as_num_pair(other) {
            return Ok(match pair {
                NumPair::Int(a, b) => Val::Int(a.checked_add(b).ok_or_else(int_overflow)?),
                NumPair::Float(a, b) => Val::Float(a + b),
            });
        }
        match (self, other) {
            (Val::Str(a), Val::Str(b)) => {
                let mut out = String::with_capacity(a.len() + b.len());
                out.push_str(a);
                out.push_str(b);
                Ok(Val::Str(out))
            }
            (Val::List(a), Val::List(b)) => {
                let mut out = Vec::with_capacity(a.len() + b.len());
                out.extend_from_slice(a);
                out.extend_from_slice(b);
                Ok(Val::List(out))
            }
            (Val::Bytes(a), Val::Bytes(b)) => {
                let mut out = Vec::with_capacity(a.len() + b.len());
                out.extend_from_slice(a);
                out.extend_from_slice(b);
                Ok(Val::Bytes(out))
            }
            (Val::Obj(ka, _), Val::Obj(kb, _)) if ka == "DateTime" && kb == "TimeDelta" => {
                let ts = self
                    .dict_get("timestamp")
                    .and_then(|v| v.to_float().ok())
                    .unwrap_or(0.0)
                    + other
                        .dict_get("total_secs")
                        .and_then(|v| v.to_float().ok())
                        .unwrap_or(0.0);
                crate::ext_make_datetime_from_ts(
                    ts,
                    self.dict_get("tzinfo").cloned().unwrap_or(Val::None),
                    self.dict_get("_is_date").is_some_and(Val::truthy),
                )
            }
            (Val::Obj(ka, _), Val::Obj(kb, _)) if ka == "TimeDelta" && kb == "TimeDelta" => {
                let total = self
                    .dict_get("total_secs")
                    .and_then(|v| v.to_float().ok())
                    .unwrap_or(0.0)
                    + other
                        .dict_get("total_secs")
                        .and_then(|v| v.to_float().ok())
                        .unwrap_or(0.0);
                let days = (total / 86400.0).floor() as i64;
                let rem = total - (days as f64) * 86400.0;
                Ok(Val::obj(
                    "TimeDelta",
                    vec![
                        ("total_secs", Val::Float(total)),
                        ("days", Val::Int(days)),
                        ("seconds", Val::Int(rem.floor() as i64)),
                        (
                            "microseconds",
                            Val::Int(((rem - rem.floor()) * 1_000_000.0).round() as i64),
                        ),
                    ],
                ))
            }
            _ => Err(PyErr::new("TypeError", "unsupported operand types for +")),
        }
    }

    pub fn py_sub(&self, other: &Val) -> PyRes<Val> {
        if let Some(pair) = self.as_num_pair(other) {
            return Ok(match pair {
                NumPair::Int(a, b) => Val::Int(a.checked_sub(b).ok_or_else(int_overflow)?),
                NumPair::Float(a, b) => Val::Float(a - b),
            });
        }
        match (self, other) {
            (Val::Obj(ka, _), Val::Obj(kb, _)) if ka == "DateTime" && kb == "TimeDelta" => {
                let ts = self
                    .dict_get("timestamp")
                    .and_then(|v| v.to_float().ok())
                    .unwrap_or(0.0)
                    - other
                        .dict_get("total_secs")
                        .and_then(|v| v.to_float().ok())
                        .unwrap_or(0.0);
                crate::ext_make_datetime_from_ts(
                    ts,
                    self.dict_get("tzinfo").cloned().unwrap_or(Val::None),
                    self.dict_get("_is_date").is_some_and(Val::truthy),
                )
            }
            (Val::Obj(a, _), Val::Obj(b, _)) if a == "TimeDelta" && b == "TimeDelta" => {
                let seconds = self.get_attr("total_secs")?.to_float()?
                    - other.get_attr("total_secs")?.to_float()?;
                crate::ext_timedelta_ctor(vec![], vec![("seconds".into(), Val::Float(seconds))])
            }
            (Val::Obj(ka, _), Val::Obj(kb, _)) if ka == "DateTime" && kb == "DateTime" => {
                let total = self
                    .dict_get("timestamp")
                    .and_then(|v| v.to_float().ok())
                    .unwrap_or(0.0)
                    - other
                        .dict_get("timestamp")
                        .and_then(|v| v.to_float().ok())
                        .unwrap_or(0.0);
                let days = (total / 86400.0).floor() as i64;
                let rem = total - (days as f64) * 86400.0;
                Ok(Val::obj(
                    "TimeDelta",
                    vec![
                        ("total_secs", Val::Float(total)),
                        ("days", Val::Int(days)),
                        ("seconds", Val::Int(rem.floor() as i64)),
                        (
                            "microseconds",
                            Val::Int(((rem - rem.floor()) * 1_000_000.0).round() as i64),
                        ),
                    ],
                ))
            }
            _ => Err(PyErr::new("TypeError", "unsupported operand types for -")),
        }
    }

    pub fn py_mul(&self, other: &Val) -> PyRes<Val> {
        if let Some(pair) = self.as_num_pair(other) {
            return Ok(match pair {
                NumPair::Int(a, b) => Val::Int(a.checked_mul(b).ok_or_else(int_overflow)?),
                NumPair::Float(a, b) => Val::Float(a * b),
            });
        }
        const MAX_REPEAT_BYTES: usize = 8 * 1024 * 1024;
        const MAX_REPEAT_ITEMS: usize = 500_000;
        let as_count = |v: &Val| -> Option<i64> {
            match v {
                Val::Int(n) => Some(*n),
                Val::Bool(b) => Some(*b as i64),
                _ => None,
            }
        };
        match (self, other) {
            (Val::Str(s), v) | (v, Val::Str(s)) if as_count(v).is_some() => {
                let n = as_count(v).unwrap();
                if n <= 0 || s.is_empty() {
                    return Ok(Val::Str(String::new()));
                }
                let n = usize::try_from(n).unwrap_or(usize::MAX);
                if s.len().saturating_mul(n) > MAX_REPEAT_BYTES {
                    return Err(PyErr::new("MemoryError", "repeated string too large"));
                }
                Ok(Val::Str(s.repeat(n)))
            }
            (Val::List(items), v) | (v, Val::List(items)) if as_count(v).is_some() => {
                let n = as_count(v).unwrap();
                if n <= 0 || items.is_empty() {
                    return Ok(Val::List(Vec::new()));
                }
                let n = usize::try_from(n).unwrap_or(usize::MAX);
                if items.len().saturating_mul(n) > MAX_REPEAT_ITEMS {
                    return Err(PyErr::new("MemoryError", "repeated list too large"));
                }
                let mut out = Vec::with_capacity(items.len() * n);
                for _ in 0..n {
                    out.extend_from_slice(items);
                }
                Ok(Val::List(out))
            }
            (Val::Bytes(b), v) | (v, Val::Bytes(b)) if as_count(v).is_some() => {
                let n = as_count(v).unwrap();
                if n <= 0 || b.is_empty() {
                    return Ok(Val::Bytes(Vec::new()));
                }
                let n = usize::try_from(n).unwrap_or(usize::MAX);
                if b.len().saturating_mul(n) > MAX_REPEAT_BYTES {
                    return Err(PyErr::new("MemoryError", "repeated bytes too large"));
                }
                Ok(Val::Bytes(b.repeat(n)))
            }
            _ => Err(PyErr::new("TypeError", "unsupported operand types for *")),
        }
    }

    pub fn py_div(&self, other: &Val) -> PyRes<Val> {
        if let Val::Obj(k, _) = self
            && k == "PathObj"
        {
            let a = self.to_str();
            let b = other.to_str();
            let joined = if b.starts_with('/') {
                b
            } else if a.is_empty() || a.ends_with('/') {
                format!("{a}{b}")
            } else {
                format!("{a}/{b}")
            };
            return Ok(Val::obj("PathObj", vec![("path", Val::Str(joined))]));
        }
        let Some(pair) = self.as_num_pair(other) else {
            return Err(PyErr::new("TypeError", "unsupported operand types for /"));
        };
        let (a, b) = match pair {
            NumPair::Int(a, b) if b != 0 => return Ok(Val::Float(int_ratio(a, b))),
            NumPair::Int(_, _) => return Err(PyErr::new("ZeroDivisionError", "division by zero")),
            NumPair::Float(a, b) => (a, b),
        };
        if b == 0.0 {
            return Err(PyErr::new("ZeroDivisionError", "division by zero"));
        }
        Ok(Val::Float(a / b))
    }

    pub fn py_floordiv(&self, other: &Val) -> PyRes<Val> {
        let Some(pair) = self.as_num_pair(other) else {
            return Err(PyErr::new("TypeError", "unsupported operand types for //"));
        };
        match pair {
            NumPair::Int(a, b) => {
                if b == 0 {
                    return Err(PyErr::new(
                        "ZeroDivisionError",
                        "integer division or modulo by zero",
                    ));
                }
                if a == i64::MIN && b == -1 {
                    return Err(int_overflow());
                }
                let q = a / b;
                let r = a % b;
                let res = if r != 0 && ((r < 0) != (b < 0)) {
                    q - 1
                } else {
                    q
                };
                Ok(Val::Int(res))
            }
            NumPair::Float(a, b) => {
                if b == 0.0 {
                    return Err(PyErr::new(
                        "ZeroDivisionError",
                        "float floor division by zero",
                    ));
                }
                Ok(Val::Float(float_divmod(a, b).0))
            }
        }
    }

    pub fn py_rem(&self, other: &Val) -> PyRes<Val> {
        if let Some(pair) = self.as_num_pair(other) {
            return match pair {
                NumPair::Int(a, b) => {
                    if b == 0 {
                        return Err(PyErr::new("ZeroDivisionError", "integer modulo by zero"));
                    }
                    if a == i64::MIN && b == -1 {
                        return Ok(Val::Int(0));
                    }
                    let r = a % b;
                    let res = if r != 0 && ((r < 0) != (b < 0)) {
                        r + b
                    } else {
                        r
                    };
                    Ok(Val::Int(res))
                }
                NumPair::Float(a, b) => {
                    if b == 0.0 {
                        return Err(PyErr::new("ZeroDivisionError", "float modulo by zero"));
                    }
                    Ok(Val::Float(float_divmod(a, b).1))
                }
            };
        }
        if let Val::Str(fmt_str) = self {
            return Ok(Val::Str(percent_format(fmt_str, other)));
        }
        Err(PyErr::new("TypeError", "unsupported operand types for %"))
    }

    pub fn py_neg(&self) -> PyRes<Val> {
        match self {
            Val::Int(n) => n.checked_neg().map(Val::Int).ok_or_else(int_overflow),
            Val::Bool(b) => Ok(Val::Int(if *b { -1 } else { 0 })),
            Val::Float(f) => Ok(Val::Float(-*f)),
            _ => Err(PyErr::new("TypeError", "bad operand type for unary -")),
        }
    }

    pub fn py_contains(&self, item: &Val) -> bool {
        match self {
            Val::Obj(k, _) if k == "DbPointer" => {
                self.dict_get("value").is_some_and(|v| v.py_contains(item))
            }
            Val::Obj(k, _) if k == "TTLCache" => self.get_item(item).is_ok(),
            Val::Str(s) => match item {
                Val::Str(sub) => s.contains(sub.as_str()),
                _ => false,
            },
            Val::Bytes(b) => match item {
                Val::Bytes(sub) => {
                    sub.is_empty() || b.windows(sub.len()).any(|w| w == sub.as_slice())
                }
                Val::Int(n) => (0..=255).contains(n) && b.contains(&(*n as u8)),
                Val::Bool(n) => b.contains(&(*n as u8)),
                _ => false,
            },
            Val::List(v) => v.iter().any(|x| x.py_eq(item)),
            Val::Dict(_) | Val::Obj(_, _) => {
                let m = self.fields();
                let k = item.to_str();
                m.iter().any(|(mk, _)| mk == &k)
            }
            _ => false,
        }
    }

    pub fn py_len(&self) -> PyRes<i64> {
        match self {
            Val::Obj(k, _) if k == "DbPointer" => self.get_attr("value")?.py_len(),
            Val::Obj(k, _) if k == "TTLCache" => Ok(self.cache_items()?.len() as i64),
            Val::Str(s) => Ok(s.chars().count() as i64),
            Val::Bytes(b) => Ok(b.len() as i64),
            Val::List(v) => Ok(v.len() as i64),
            Val::Dict(_) | Val::Obj(_, _) => Ok(self.fields().len() as i64),
            _ => Err(PyErr::new("TypeError", "object has no len()")),
        }
    }

    pub fn get_item(&self, key: &Val) -> PyRes<Val> {
        match self {
            Val::Obj(k, _) if k == "DbPointer" => self.get_attr("value")?.get_item(key),
            Val::Obj(k, _) if k == "TTLCache" => self
                .cache_items()?
                .into_iter()
                .find(|(stored, _, _)| stored.py_eq(key))
                .map(|(_, v, _)| v)
                .ok_or_else(|| PyErr::new("KeyError", key.to_str())),
            Val::List(v) => {
                let i = resolve_index(key.index()?, v.len())
                    .ok_or_else(|| PyErr::new("IndexError", "list index out of range"))?;
                Ok(v[i].clone())
            }
            Val::Str(s) => {
                let chars: Vec<char> = s.chars().collect();
                let i = resolve_index(key.index()?, chars.len())
                    .ok_or_else(|| PyErr::new("IndexError", "string index out of range"))?;
                Ok(Val::Str(chars[i].to_string()))
            }
            Val::Bytes(b) => {
                let i = resolve_index(key.index()?, b.len())
                    .ok_or_else(|| PyErr::new("IndexError", "bytes index out of range"))?;
                Ok(Val::Int(b[i] as i64))
            }
            Val::Obj(k, fields)
                if matches!(k.as_str(), "SqliteRow" | "StructTime" | "UrlParts") =>
            {
                if let Val::Int(i) = key {
                    let idx = resolve_index(*i, fields.len())
                        .ok_or_else(|| PyErr::new("IndexError", "row index out of range"))?;
                    return Ok(fields[idx].1.clone());
                }
                let ks = key.to_str();
                fields
                    .iter()
                    .find(|(mk, _)| mk == &ks)
                    .map(|(_, v)| v.clone())
                    .ok_or_else(|| PyErr::new("KeyError", ks))
            }
            Val::Dict(_) | Val::Obj(_, _) => {
                let m = self.fields();
                let k = key.to_str();
                m.iter()
                    .find(|(mk, _)| mk == &k)
                    .map(|(_, v)| v.clone())
                    .ok_or_else(|| PyErr::new("KeyError", k))
            }
            _ => Err(PyErr::new("TypeError", "object is not subscriptable")),
        }
    }

    pub fn set_item(&mut self, key: Val, val: Val) -> PyRes<()> {
        match self {
            Val::Obj(k, _) if k == "TTLCache" => {
                let max = self.get_attr("maxsize")?.to_int()?;
                if max < 1 {
                    return Err(PyErr::new("ValueError", "value too large"));
                }
                let until = cache_now()? + self.get_attr("ttl")?.to_float()?;
                let mut items = self.cache_items()?;
                items.retain(|(stored, _, _)| !stored.py_eq(&key));
                if items.len() >= max as usize {
                    items.remove(0);
                }
                items.push((key, val, until));
                self.store_cache(items);
                Ok(())
            }
            Val::List(v) => {
                let i = resolve_index(key.index()?, v.len()).ok_or_else(|| {
                    PyErr::new("IndexError", "list assignment index out of range")
                })?;
                v[i] = val;
                Ok(())
            }
            Val::Bytes(b) => {
                let i = resolve_index(key.index()?, b.len()).ok_or_else(|| {
                    PyErr::new("IndexError", "bytes assignment index out of range")
                })?;
                b[i] = u8::try_from(val.index()?)
                    .map_err(|_| PyErr::new("ValueError", "byte must be in range(0, 256)"))?;
                Ok(())
            }
            Val::Dict(_) | Val::Obj(_, _) => {
                self.dict_set(key.to_str(), val);
                Ok(())
            }
            _ => Err(PyErr::new(
                "TypeError",
                "object does not support item assignment",
            )),
        }
    }

    pub fn set_slice(
        &mut self,
        start: Option<i64>,
        stop: Option<i64>,
        step: Option<i64>,
        replacement: Vec<Val>,
    ) -> PyRes<()> {
        let step = step.unwrap_or(1);
        if step == 0 {
            return Err(PyErr::new("ValueError", "slice step cannot be zero"));
        }
        let Val::List(v) = self else {
            return Err(PyErr::new(
                "TypeError",
                "object does not support slice assignment",
            ));
        };
        if step == 1 {
            let len = v.len() as i64;
            let lo = start
                .map(|x| if x < 0 { (len + x).max(0) } else { x.min(len) })
                .unwrap_or(0) as usize;
            let hi = stop
                .map(|x| if x < 0 { (len + x).max(0) } else { x.min(len) })
                .unwrap_or(len)
                .max(lo as i64) as usize;
            v.splice(lo..hi, replacement);
            return Ok(());
        }
        let indices: Vec<usize> = slice_indices(v.len(), start, stop, step).collect();
        if replacement.is_empty() {
            let mut sorted = indices;
            sorted.sort_unstable();
            for idx in sorted.into_iter().rev() {
                v.remove(idx);
            }
            return Ok(());
        }
        if indices.len() != replacement.len() {
            return Err(PyErr::new(
                "ValueError",
                "attempt to assign sequence of wrong size to extended slice",
            ));
        }
        for (idx, val) in indices.into_iter().zip(replacement) {
            v[idx] = val;
        }
        Ok(())
    }

    pub fn del_item(&mut self, key: &Val) -> PyRes<()> {
        match self {
            Val::List(v) => {
                let i = resolve_index(key.index()?, v.len())
                    .ok_or_else(|| PyErr::new("IndexError", "list index out of range"))?;
                v.remove(i);
                Ok(())
            }
            Val::Dict(_) | Val::Obj(_, _) => {
                let m = self.fields_mut().unwrap();
                let k = key.to_str();
                if let Some(pos) = m.iter().position(|(mk, _)| mk == &k) {
                    m.remove(pos);
                    Ok(())
                } else {
                    Err(PyErr::new("KeyError", k))
                }
            }
            _ => Err(PyErr::new(
                "TypeError",
                "object does not support item deletion",
            )),
        }
    }

    pub fn slice(&self, start: Option<i64>, stop: Option<i64>, step: Option<i64>) -> PyRes<Val> {
        let step = step.unwrap_or(1);
        if step == 0 {
            return Err(PyErr::new("ValueError", "slice step cannot be zero"));
        }
        match self {
            Val::Str(s) => {
                let chars: Vec<char> = s.chars().collect();
                let indices = slice_indices(chars.len(), start, stop, step);
                let out: String = indices.into_iter().map(|i| chars[i]).collect();
                Ok(Val::Str(out))
            }
            Val::List(v) => {
                if step == 1 {
                    let len = v.len() as i64;
                    let lo = start
                        .map(|x| if x < 0 { (len + x).max(0) } else { x.min(len) })
                        .unwrap_or(0) as usize;
                    let hi = stop
                        .map(|x| if x < 0 { (len + x).max(0) } else { x.min(len) })
                        .unwrap_or(len) as usize;
                    return Ok(Val::List(if lo < hi {
                        v[lo..hi].to_vec()
                    } else {
                        Vec::new()
                    }));
                }
                let indices = slice_indices(v.len(), start, stop, step);
                let out: Vec<Val> = indices.into_iter().map(|i| v[i].clone()).collect();
                Ok(Val::List(out))
            }
            Val::Bytes(b) => {
                if step == 1 {
                    let len = b.len() as i64;
                    let lo = start
                        .map(|x| if x < 0 { (len + x).max(0) } else { x.min(len) })
                        .unwrap_or(0) as usize;
                    let hi = stop
                        .map(|x| if x < 0 { (len + x).max(0) } else { x.min(len) })
                        .unwrap_or(len) as usize;
                    return Ok(Val::Bytes(if lo < hi {
                        b[lo..hi].to_vec()
                    } else {
                        Vec::new()
                    }));
                }
                let indices = slice_indices(b.len(), start, stop, step);
                let out: Vec<u8> = indices.into_iter().map(|i| b[i]).collect();
                Ok(Val::Bytes(out))
            }
            _ => Err(PyErr::new("TypeError", "object is not sliceable")),
        }
    }

    fn cache_items(&self) -> PyRes<Vec<(Val, Val, f64)>> {
        let now = cache_now()?;
        let Some(Val::List(rows)) = self.dict_get("_entries") else {
            return Ok(Vec::new());
        };
        Ok(rows
            .iter()
            .filter_map(|row| {
                let Val::List(parts) = row else {
                    return None;
                };
                let [key, value, Val::Float(expiry)] = parts.as_slice() else {
                    return None;
                };
                (*expiry > now).then(|| (key.clone(), value.clone(), *expiry))
            })
            .collect())
    }

    fn store_cache(&mut self, items: Vec<(Val, Val, f64)>) {
        self.dict_set(
            "_entries".into(),
            Val::List(
                items
                    .into_iter()
                    .map(|(k, v, t)| Val::List(vec![k, v, Val::Float(t)]))
                    .collect(),
            ),
        );
    }

    pub fn to_iter(&self) -> PyRes<Vec<Val>> {
        match self {
            Val::Obj(k, _) if k == "DbPointer" => self.get_attr("value")?.to_iter(),
            Val::Obj(k, _) if k == "TTLCache" => {
                Ok(self.cache_items()?.into_iter().map(|(k, _, _)| k).collect())
            }
            Val::List(v) => Ok(v.clone()),
            Val::Dict(m) => Ok(m.iter().map(|(k, _)| Val::Str(k.clone())).collect()),
            Val::Str(s) => Ok(s.chars().map(|c| Val::Str(c.to_string())).collect()),
            Val::Bytes(b) => Ok(b.iter().map(|&x| Val::Int(x as i64)).collect()),
            Val::Obj(k, fields) if k == "SqliteCursor" => fields
                .iter()
                .find(|(fk, _)| fk == "rows")
                .and_then(|(_, v)| match v {
                    Val::List(rows) => Some(rows.clone()),
                    _ => None,
                })
                .map(Ok)
                .unwrap_or_else(|| Ok(Vec::new())),
            Val::Obj(k, fields) if k == "Task" => fields
                .iter()
                .find(|(fk, _)| fk == "value")
                .map(|(_, v)| v.to_iter())
                .unwrap_or_else(|| Ok(Vec::new())),
            _ => Err(PyErr::new("TypeError", "object is not iterable")),
        }
    }

    pub fn get_attr(&self, name: &str) -> PyRes<Val> {
        match self {
            Val::Obj(kind, fields) => {
                if let Some((_, v)) = fields.iter().find(|(k, _)| k == name) {
                    return Ok(v.clone());
                }
                if kind == "HttpResponse" {
                    match name {
                        "body" | "text" => {
                            if let Some((_, Val::Str(s))) =
                                fields.iter().find(|(k, _)| k == "text" || k == "body")
                            {
                                return Ok(Val::Str(s.clone()));
                            }
                            if let Some((_, Val::Str(b64))) = fields
                                .iter()
                                .find(|(k, _)| k == "bytes_b64" || k == "body_b64")
                            {
                                return Ok(Val::Str(
                                    String::from_utf8_lossy(&base64_decode(b64)).into_owned(),
                                ));
                            }
                            return Ok(Val::Str(String::new()));
                        }
                        "content" => {
                            if let Some((_, Val::Str(b64))) = fields
                                .iter()
                                .find(|(k, _)| k == "bytes_b64" || k == "body_b64")
                            {
                                return Ok(Val::Bytes(base64_decode(b64)));
                            }
                            if let Some((_, Val::Str(s))) =
                                fields.iter().find(|(k, _)| k == "text" || k == "body")
                            {
                                return Ok(Val::Bytes(s.as_bytes().to_vec()));
                            }
                            return Ok(Val::Bytes(Vec::new()));
                        }
                        _ => {}
                    }
                }
                Err(PyErr::new(
                    "AttributeError",
                    format!("no attribute '{name}'"),
                ))
            }
            Val::Dict(fields) => fields
                .iter()
                .find(|(k, _)| k == name)
                .map(|(_, v)| v.clone())
                .ok_or_else(|| PyErr::new("AttributeError", format!("no attribute '{name}'"))),
            _ => Err(PyErr::new(
                "AttributeError",
                format!("no attribute '{name}'"),
            )),
        }
    }

    pub fn set_attr(&mut self, name: &str, val: Val) {
        if let Some(fields) = self.fields_mut() {
            if let Some((_, v)) = fields.iter_mut().find(|(k, _)| k == name) {
                *v = val;
            } else {
                fields.push((name.to_owned(), val));
            }
        }
    }

    pub fn has_attr(&self, name: &str) -> bool {
        match self {
            Val::Obj(_, _) | Val::Dict(_) => self.fields().iter().any(|(k, _)| k == name),
            _ => false,
        }
    }

    pub fn obj(kind: &str, fields: Vec<(&str, Val)>) -> Val {
        Val::Obj(
            kind.to_owned(),
            std::rc::Rc::new(fields.into_iter().map(|(k, v)| (k.to_owned(), v)).collect()),
        )
    }

    pub fn dict(entries: Vec<(Val, Val)>) -> Val {
        let mut d = Val::Dict(Vec::with_capacity(entries.len()));
        for (k, v) in entries {
            d.dict_set(k.to_str(), v);
        }
        d
    }

    pub fn dict_get(&self, key: &str) -> Option<&Val> {
        match self {
            Val::Dict(_) | Val::Obj(_, _) => {
                self.fields().iter().find(|(k, _)| k == key).map(|(_, v)| v)
            }
            _ => None,
        }
    }

    pub fn dict_set(&mut self, key: String, val: Val) {
        if let Some(m) = self.fields_mut() {
            if let Some((_, v)) = m.iter_mut().find(|(k, _)| k == &key) {
                *v = val;
            } else {
                m.push((key, val));
            }
        }
    }

    pub fn format_str(template: &str, pos: &[Val], kw: &[(String, Val)]) -> String {
        let mut out = String::with_capacity(template.len());
        let chars: Vec<char> = template.chars().collect();
        let mut i = 0usize;
        let mut auto_idx = 0usize;

        while i < chars.len() {
            match chars[i] {
                '{' => {
                    if i + 1 < chars.len() && chars[i + 1] == '{' {
                        out.push('{');
                        i += 2;
                        continue;
                    }
                    let start = i + 1;
                    let mut depth = 1usize;
                    let mut j = start;
                    while j < chars.len() && depth > 0 {
                        if chars[j] == '{' {
                            depth += 1;
                        } else if chars[j] == '}' {
                            depth -= 1;
                        }
                        if depth > 0 {
                            j += 1;
                        }
                    }
                    if depth != 0 {
                        out.push('{');
                        i += 1;
                        continue;
                    }
                    let field: String = chars[start..j].iter().collect();
                    i = j + 1;

                    let (field_and_conv, spec) = match field.split_once(':') {
                        Some((a, b)) => (a, b),
                        None => (field.as_str(), ""),
                    };
                    let (field_name, conv) = match field_and_conv.rsplit_once('!') {
                        Some((a, b)) if matches!(b, "s" | "r" | "a") => (a, Some(b)),
                        _ => (field_and_conv, None),
                    };

                    let val_opt: Option<Val> = if field_name.is_empty() {
                        let v = pos.get(auto_idx).cloned();
                        auto_idx += 1;
                        v
                    } else if let Ok(idx) = field_name.parse::<usize>() {
                        pos.get(idx).cloned()
                    } else {
                        resolve_format_field(field_name, pos, kw)
                    };

                    if let Some(val) = val_opt {
                        let formatted = match conv {
                            Some("r") => apply_format_spec(&Val::Str(val.repr()), spec),
                            Some("s") => apply_format_spec(&Val::Str(val.to_str()), spec),
                            _ => apply_format_spec(&val, spec),
                        };
                        out.push_str(&formatted);
                    }
                }
                '}' => {
                    if i + 1 < chars.len() && chars[i + 1] == '}' {
                        out.push('}');
                        i += 2;
                    } else {
                        out.push('}');
                        i += 1;
                    }
                }
                c => {
                    out.push(c);
                    i += 1;
                }
            }
        }
        out
    }
}

enum NumPair {
    Int(i64, i64),
    Float(f64, f64),
}

fn int_overflow() -> PyErr {
    PyErr::new("OverflowError", "integer out of range for i64")
}

fn cmp_int_float(n: i64, f: f64) -> Option<Ordering> {
    // Compare integral parts before converting anything to a rounded double.
    if f >= -(i64::MIN as f64) {
        return Some(Ordering::Less);
    }
    if f < i64::MIN as f64 {
        return Some(Ordering::Greater);
    }
    match n.cmp(&(f as i64)) {
        Ordering::Equal => 0.0_f64.partial_cmp(&f.fract()),
        ord if !f.is_nan() => Some(ord),
        _ => None,
    }
}

fn int_ratio(a: i64, b: i64) -> f64 {
    if a.unsigned_abs() <= 1 << 53 && b.unsigned_abs() <= 1 << 53 {
        return a as f64 / b as f64;
    }
    // Keep at least 55 significant bits and fold any remainder into the
    // low bit so the cast rounds once, including halfway cases.
    let x = a.unsigned_abs();
    let y = b.unsigned_abs();
    let shift = (55 + x.leading_zeros()).saturating_sub(y.leading_zeros());
    let scaled = (x as u128) << shift;
    let y = y as u128;
    let q = scaled / y | u128::from(scaled % y != 0);
    let result = q as f64 / (1_u128 << shift) as f64;
    if (a < 0) != (b < 0) { -result } else { result }
}

fn float_divmod(a: f64, b: f64) -> (f64, f64) {
    // As in Python, derive the quotient from the remainder, then snap
    // the nearly integral quotient to compensate for roundoff.
    let mut r = a % b;
    let mut q = (a - r) / b;
    if r == 0.0 {
        r = 0.0_f64.copysign(b);
    } else if (r < 0.0) != (b < 0.0) {
        r += b;
        q -= 1.0;
    }
    let floor = q.floor();
    let q = if q == 0.0 {
        0.0_f64.copysign(a / b)
    } else if q - floor > 0.5 {
        floor + 1.0
    } else {
        floor
    };
    (q, r)
}

fn format_float(f: f64) -> String {
    if f.is_nan() {
        return "nan".into();
    }
    if f.is_infinite() {
        return if f.is_sign_positive() { "inf" } else { "-inf" }.into();
    }
    if f != 0.0 && !(1e-4..1e16).contains(&f.abs()) {
        let scientific = format!("{f:e}");
        if let Some((mantissa, exponent)) = scientific.split_once('e') {
            if let Ok(exp) = exponent.parse::<i32>() {
                return format!("{mantissa}e{exp:+03}");
            }
        }
    }
    let s = f.to_string();
    if !s.contains('.') && !s.contains('e') && !s.contains('E') {
        format!("{s}.0")
    } else {
        s
    }
}

fn cache_now() -> PyRes<f64> {
    let req = br#"{"op":"time"}"#;
    let mut buf = [0u8; 128];
    let n = unsafe {
        host_call(
            req.as_ptr() as i32,
            req.len() as i32,
            buf.as_mut_ptr() as i32,
            buf.len() as i32,
        )
    };
    if n <= 0 || n as usize > buf.len() {
        return Err(PyErr::new("RuntimeError", "clock unavailable"));
    }
    json_parse(std::str::from_utf8(&buf[..n as usize]).unwrap_or(""))?
        .get_attr("now")?
        .to_float()
}

fn resolve_index(idx: i64, len: usize) -> Option<usize> {
    let i = if idx < 0 { len as i64 + idx } else { idx };
    if i < 0 || i >= len as i64 {
        None
    } else {
        Some(i as usize)
    }
}

fn slice_indices(
    len: usize,
    start: Option<i64>,
    stop: Option<i64>,
    step: i64,
) -> impl Iterator<Item = usize> {
    let len = len as i64;
    let reverse = step < 0;
    let (lo, hi) = if reverse { (-1, len - 1) } else { (0, len) };
    let normalize = |v: i64| (if v < 0 { len + v } else { v }).clamp(lo, hi);
    // An omitted reverse stop is before index zero, unlike explicit -1.
    let first = start
        .map(normalize)
        .unwrap_or(if reverse { hi } else { lo });
    let end = stop.map(normalize).unwrap_or(if reverse { lo } else { hi });
    std::iter::successors(Some(first), move |i| i.checked_add(step))
        .take_while(move |&i| if reverse { i > end } else { i < end })
        .map(|i| i as usize)
}

fn resolve_format_field(expr: &str, pos: &[Val], kw: &[(String, Val)]) -> Option<Val> {
    let mut parts = expr.split('.');
    let root = parts.next()?;
    let (base_name, bracket_key) = match root.split_once('[') {
        Some((b, rest)) => (b, rest.strip_suffix(']')),
        None => (root, None),
    };
    let mut cur = if let Ok(idx) = base_name.parse::<usize>() {
        pos.get(idx)?.clone()
    } else {
        kw.iter()
            .rev()
            .find(|(k, _)| k == base_name)
            .map(|(_, v)| v.clone())?
    };
    if let Some(bk) = bracket_key {
        let key_val = if let Ok(idx) = bk.parse::<i64>() {
            Val::Int(idx)
        } else {
            Val::Str(bk.trim_matches(['\'', '"']).to_owned())
        };
        cur = cur.get_item(&key_val).ok()?;
    }
    for attr in parts {
        cur = cur.get_attr(attr).ok()?;
    }
    Some(cur)
}

fn apply_format_spec(val: &Val, spec: &str) -> String {
    if spec.is_empty() {
        return val.to_str();
    }
    let chars: Vec<char> = spec.chars().collect();
    let mut p = 0usize;
    let mut fill = ' ';
    let mut align: Option<char> = None;

    if chars.len() >= 2 && matches!(chars[1], '<' | '>' | '^' | '=') {
        fill = chars[0];
        align = Some(chars[1]);
        p = 2;
    } else if !chars.is_empty() && matches!(chars[0], '<' | '>' | '^' | '=') {
        align = Some(chars[0]);
        p = 1;
    }

    let mut sign: Option<char> = None;
    if p < chars.len() && matches!(chars[p], '+' | '-' | ' ') {
        sign = Some(chars[p]);
        p += 1;
    }
    if p < chars.len() && chars[p] == '#' {
        p += 1;
    }
    let mut zero_pad = false;
    if p < chars.len() && chars[p] == '0' {
        zero_pad = true;
        if align.is_none() {
            fill = '0';
        }
        p += 1;
    }
    let width_start = p;
    while p < chars.len() && chars[p].is_ascii_digit() {
        p += 1;
    }
    let width: usize = if p > width_start {
        chars[width_start..p]
            .iter()
            .collect::<String>()
            .parse()
            .unwrap_or(0)
    } else {
        0
    };
    let mut grouping: Option<char> = None;
    if p < chars.len() && matches!(chars[p], ',' | '_') {
        grouping = Some(chars[p]);
        p += 1;
    }
    let mut precision: Option<usize> = None;
    if p < chars.len() && chars[p] == '.' {
        p += 1;
        let prec_start = p;
        while p < chars.len() && chars[p].is_ascii_digit() {
            p += 1;
        }
        precision = Some(
            chars[prec_start..p]
                .iter()
                .collect::<String>()
                .parse()
                .unwrap_or(0),
        );
    }
    let ty = if p < chars.len() {
        Some(chars[p])
    } else {
        None
    };

    let is_num = matches!(val, Val::Int(_) | Val::Float(_) | Val::Bool(_));
    let mut body = match ty {
        Some('f') | Some('F') => {
            let f = val.to_float().unwrap_or(0.0);
            let prec = precision.unwrap_or(6);
            let s = format!("{:.*}", prec, f.abs());
            let s = if let Some(g) = grouping {
                group_thousands(&s, g)
            } else {
                s
            };
            add_sign(f < 0.0, sign, s)
        }
        Some('%') => {
            let f = val.to_float().unwrap_or(0.0) * 100.0;
            let prec = precision.unwrap_or(6);
            let s = format!("{:.*}%", prec, f.abs());
            add_sign(f < 0.0, sign, s)
        }
        Some('d') => {
            let n = val.to_int().unwrap_or(0);
            let s = n.unsigned_abs().to_string();
            let s = if let Some(g) = grouping {
                group_thousands(&s, g)
            } else {
                s
            };
            add_sign(n < 0, sign, s)
        }
        Some('x') => {
            let n = val.to_int().unwrap_or(0);
            add_sign(n < 0, sign, format!("{:x}", n.unsigned_abs()))
        }
        Some('X') => {
            let n = val.to_int().unwrap_or(0);
            add_sign(n < 0, sign, format!("{:X}", n.unsigned_abs()))
        }
        Some('b') => {
            let n = val.to_int().unwrap_or(0);
            add_sign(n < 0, sign, format!("{:b}", n.unsigned_abs()))
        }
        Some('o') => {
            let n = val.to_int().unwrap_or(0);
            add_sign(n < 0, sign, format!("{:o}", n.unsigned_abs()))
        }
        Some('s') => {
            let s = val.to_str();
            if let Some(prec) = precision {
                s.chars().take(prec).collect()
            } else {
                s
            }
        }
        _ => {
            if is_num && (grouping.is_some() || precision.is_some() || sign.is_some()) {
                match val {
                    Val::Int(n) => {
                        let s = n.unsigned_abs().to_string();
                        let s = if let Some(g) = grouping {
                            group_thousands(&s, g)
                        } else {
                            s
                        };
                        add_sign(*n < 0, sign, s)
                    }
                    _ => {
                        let f = val.to_float().unwrap_or(0.0);
                        let s = if let Some(prec) = precision {
                            format!("{:.*}", prec, f.abs())
                        } else {
                            format_float(f.abs())
                        };
                        let s = if let Some(g) = grouping {
                            group_thousands(&s, g)
                        } else {
                            s
                        };
                        add_sign(f < 0.0, sign, s)
                    }
                }
            } else {
                let s = val.to_str();
                if let Some(prec) = precision {
                    s.chars().take(prec).collect()
                } else {
                    s
                }
            }
        }
    };

    let char_len = body.chars().count();
    if width > char_len {
        let pad = width - char_len;
        let effective_align = align.unwrap_or(if is_num { '>' } else { '<' });
        if zero_pad
            && align.is_none()
            && (body.starts_with('-') || body.starts_with('+') || body.starts_with(' '))
        {
            let prefix = body.remove(0);
            let zeros: String = std::iter::repeat_n('0', pad).collect();
            return format!("{prefix}{zeros}{body}");
        }
        match effective_align {
            '<' => {
                let p: String = std::iter::repeat_n(fill, pad).collect();
                body.push_str(&p);
            }
            '>' | '=' => {
                let p: String = std::iter::repeat_n(fill, pad).collect();
                body = format!("{p}{body}");
            }
            '^' => {
                let left = pad / 2;
                let right = pad - left;
                let lp: String = std::iter::repeat_n(fill, left).collect();
                let rp: String = std::iter::repeat_n(fill, right).collect();
                body = format!("{lp}{body}{rp}");
            }
            _ => {}
        }
    }
    body
}

fn add_sign(neg: bool, sign: Option<char>, s: String) -> String {
    if neg {
        format!("-{s}")
    } else if let Some('+') = sign {
        format!("+{s}")
    } else if let Some(' ') = sign {
        format!(" {s}")
    } else {
        s
    }
}

fn group_thousands(s: &str, sep: char) -> String {
    let (int_part, frac_part) = match s.split_once('.') {
        Some((a, b)) => (a, Some(b)),
        None => (s, None),
    };
    let bytes = int_part.as_bytes();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, &b) in bytes.iter().enumerate() {
        if i > 0 && (bytes.len() - i).is_multiple_of(3) {
            out.push(sep);
        }
        out.push(b as char);
    }
    if let Some(f) = frac_part {
        out.push('.');
        out.push_str(f);
    }
    out
}

fn percent_format(fmt_str: &str, arg: &Val) -> String {
    let args = match arg {
        Val::List(v) => v.as_slice(),
        _ => std::slice::from_ref(arg),
    };
    let mut out = String::with_capacity(fmt_str.len());
    let chars: Vec<char> = fmt_str.chars().collect();
    let mut i = 0;
    let mut idx = 0;
    while i < chars.len() {
        if chars[i] == '%' && i + 1 < chars.len() {
            if chars[i + 1] == '%' {
                out.push('%');
                i += 2;
                continue;
            }
            let mut j = i + 1;
            while j < chars.len() && !chars[j].is_ascii_alphabetic() {
                j += 1;
            }
            if j < chars.len() {
                let spec: String = chars[i + 1..=j].iter().collect();
                if let Some(v) = args.get(idx) {
                    out.push_str(&apply_format_spec(v, &spec));
                    idx += 1;
                }
                i = j + 1;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

// ============================================================================
// Mini JSON Parser & Serializer (zero external crates)
// ============================================================================

pub fn json_parse(s: &str) -> PyRes<Val> {
    let mut p = JsonParser {
        bytes: s.as_bytes(),
        pos: 0,
    };
    p.skip_ws();
    let val = p.parse_val(0)?;
    p.skip_ws();
    if p.pos != p.bytes.len() {
        return Err(PyErr::new("JSONDecodeError", "trailing characters in JSON"));
    }
    Ok(val)
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn skip_ws(&mut self) {
        while let Some(b) = self.peek() {
            if matches!(b, b' ' | b'\t' | b'\n' | b'\r') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn parse_val(&mut self, depth: usize) -> PyRes<Val> {
        if depth > 128 {
            return Err(PyErr::new("JSONDecodeError", "JSON nesting too deep"));
        }
        self.skip_ws();
        match self.peek() {
            Some(b'n') => self.expect_lit(b"null", Val::None),
            Some(b't') => self.expect_lit(b"true", Val::Bool(true)),
            Some(b'f') => self.expect_lit(b"false", Val::Bool(false)),
            Some(b'"') => self.parse_str().map(Val::Str),
            Some(b'[') => self.parse_array(depth + 1),
            Some(b'{') => self.parse_object(depth + 1),
            Some(b'-') | Some(b'0'..=b'9') => self.parse_number(),
            Some(c) => Err(PyErr::new(
                "JSONDecodeError",
                format!("unexpected byte '{}'", c as char),
            )),
            None => Err(PyErr::new("JSONDecodeError", "unexpected end of JSON")),
        }
    }

    fn expect_lit(&mut self, lit: &[u8], val: Val) -> PyRes<Val> {
        if self.bytes[self.pos..].starts_with(lit) {
            self.pos += lit.len();
            Ok(val)
        } else {
            Err(PyErr::new("JSONDecodeError", "invalid JSON literal"))
        }
    }

    fn parse_str(&mut self) -> PyRes<String> {
        if self.peek() != Some(b'"') {
            return Err(PyErr::new("JSONDecodeError", "expected '\"'"));
        }
        self.pos += 1;
        let fast_start = self.pos;
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b == b'"' {
                let s = std::str::from_utf8(&self.bytes[fast_start..self.pos])
                    .map_err(|_| PyErr::new("JSONDecodeError", "invalid UTF-8 in JSON string"))?;
                self.pos += 1;
                return Ok(s.to_owned());
            }
            if b == b'\\' || b < 0x20 {
                break;
            }
            self.pos += 1;
        }
        let mut out = String::from(
            std::str::from_utf8(&self.bytes[fast_start..self.pos])
                .map_err(|_| PyErr::new("JSONDecodeError", "invalid UTF-8 in JSON string"))?,
        );
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b == b'"' {
                self.pos += 1;
                return Ok(out);
            }
            if b == b'\\' {
                self.pos += 1;
                let esc = self
                    .peek()
                    .ok_or_else(|| PyErr::new("JSONDecodeError", "unterminated escape"))?;
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\x08'),
                    b'f' => out.push('\x0c'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let code = self.parse_hex4()?;
                        if (0xD800..=0xDBFF).contains(&code) {
                            if self.bytes[self.pos..].starts_with(b"\\u") {
                                let saved = self.pos;
                                self.pos += 2;
                                if let Ok(low) = self.parse_hex4() {
                                    if (0xDC00..=0xDFFF).contains(&low) {
                                        let cp = 0x10000
                                            + (((code as u32) - 0xD800) << 10)
                                            + ((low as u32) - 0xDC00);
                                        out.push(char::from_u32(cp).unwrap_or('\u{FFFD}'));
                                        continue;
                                    }
                                }
                                self.pos = saved;
                            }
                            out.push('\u{FFFD}');
                        } else if (0xDC00..=0xDFFF).contains(&code) {
                            out.push('\u{FFFD}');
                        } else {
                            out.push(char::from_u32(code as u32).unwrap_or('\u{FFFD}'));
                        }
                    }
                    _ => return Err(PyErr::new("JSONDecodeError", "invalid escape sequence")),
                }
            } else if b < 0x20 {
                return Err(PyErr::new("JSONDecodeError", "unescaped control character"));
            } else {
                let start = self.pos;
                while self.pos < self.bytes.len()
                    && self.bytes[self.pos] != b'"'
                    && self.bytes[self.pos] != b'\\'
                    && self.bytes[self.pos] >= 0x20
                {
                    self.pos += 1;
                }
                let chunk = std::str::from_utf8(&self.bytes[start..self.pos])
                    .map_err(|_| PyErr::new("JSONDecodeError", "invalid UTF-8 in JSON string"))?;
                out.push_str(chunk);
            }
        }
        Err(PyErr::new("JSONDecodeError", "unterminated JSON string"))
    }

    fn parse_hex4(&mut self) -> PyRes<u16> {
        if self.pos + 4 > self.bytes.len() {
            return Err(PyErr::new("JSONDecodeError", "incomplete \\uXXXX escape"));
        }
        let s = std::str::from_utf8(&self.bytes[self.pos..self.pos + 4])
            .map_err(|_| PyErr::new("JSONDecodeError", "invalid \\uXXXX escape"))?;
        let v = u16::from_str_radix(s, 16)
            .map_err(|_| PyErr::new("JSONDecodeError", "invalid hex in \\uXXXX escape"))?;
        self.pos += 4;
        Ok(v)
    }

    fn parse_number(&mut self) -> PyRes<Val> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.peek() {
            Some(b'0') => self.pos += 1,
            Some(b'1'..=b'9') => {
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
            }
            _ => return Err(PyErr::new("JSONDecodeError", "invalid JSON number")),
        }
        let mut is_float = false;
        if self.peek() == Some(b'.') {
            is_float = true;
            self.pos += 1;
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(PyErr::new(
                    "JSONDecodeError",
                    "invalid fraction in JSON number",
                ));
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            is_float = true;
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(PyErr::new(
                    "JSONDecodeError",
                    "invalid exponent in JSON number",
                ));
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        let slice = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| PyErr::new("JSONDecodeError", "invalid number"))?;
        if !is_float {
            if let Ok(n) = slice.parse::<i64>() {
                return Ok(Val::Int(n));
            }
        }
        let f = slice
            .parse::<f64>()
            .map_err(|_| PyErr::new("JSONDecodeError", "invalid float"))?;
        Ok(Val::Float(f))
    }

    fn parse_array(&mut self, depth: usize) -> PyRes<Val> {
        self.pos += 1; // '['
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(Val::List(items));
        }
        loop {
            items.push(self.parse_val(depth)?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(Val::List(items));
                }
                _ => {
                    return Err(PyErr::new(
                        "JSONDecodeError",
                        "expected ',' or ']' in array",
                    ));
                }
            }
        }
    }

    fn parse_object(&mut self, depth: usize) -> PyRes<Val> {
        self.pos += 1; // '{'
        let mut entries: Vec<(String, Val)> = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(Val::Dict(entries));
        }
        loop {
            self.skip_ws();
            let key = self.parse_str()?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err(PyErr::new("JSONDecodeError", "expected ':' in object"));
            }
            self.pos += 1;
            let val = self.parse_val(depth)?;
            if let Some((_, slot)) = entries.iter_mut().find(|(k, _)| k == &key) {
                *slot = val;
            } else {
                entries.push((key, val));
            }
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(Val::Dict(entries));
                }
                _ => {
                    return Err(PyErr::new(
                        "JSONDecodeError",
                        "expected ',' or '}' in object",
                    ));
                }
            }
        }
    }
}

pub fn json_stringify(v: &Val) -> String {
    let mut out = String::new();
    json_write(v, &mut out);
    out
}

fn json_write(v: &Val, out: &mut String) {
    match v {
        Val::None => out.push_str("null"),
        Val::Bool(true) => out.push_str("true"),
        Val::Bool(false) => out.push_str("false"),
        Val::Int(n) => out.push_str(&n.to_string()),
        Val::Float(f) => {
            if f.is_finite() {
                out.push_str(&format_float(*f));
            } else {
                out.push_str("null");
            }
        }
        Val::Str(s) => json_write_str(s, out),
        Val::Bytes(b) => json_write_str(&String::from_utf8_lossy(b), out),
        Val::List(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                json_write(item, out);
            }
            out.push(']');
        }
        Val::Dict(_) | Val::Obj(_, _) => {
            let entries = v.fields();
            out.push('{');
            for (i, (k, val)) in entries.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                json_write_str(k, out);
                out.push(':');
                json_write(val, out);
            }
            out.push('}');
        }
    }
}

fn json_write_str(s: &str, out: &mut String) {
    out.push('"');
    let bytes = s.as_bytes();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'"' || b == b'\\' || b < 0x20 {
            if start < i {
                out.push_str(&s[start..i]);
            }
            match b {
                b'"' => out.push_str("\\\""),
                b'\\' => out.push_str("\\\\"),
                0x08 => out.push_str("\\b"),
                0x0c => out.push_str("\\f"),
                b'\n' => out.push_str("\\n"),
                b'\r' => out.push_str("\\r"),
                b'\t' => out.push_str("\\t"),
                _ => out.push_str(&format!("\\u{:04x}", b)),
            }
            start = i + 1;
        }
        i += 1;
    }
    if start < bytes.len() {
        out.push_str(&s[start..]);
    }
    out.push('"');
}

#[cfg(not(rt_no_json_dumps))]
struct JsonOptions {
    ascii: bool,
    sort: bool,
    allow_nan: bool,
    indent: Option<String>,
    separator: String,
    colon: String,
}

#[cfg(not(rt_no_json_dumps))]
impl JsonOptions {
    fn from_kwargs(kw: &[(String, Val)]) -> PyRes<Self> {
        for (key, _) in kw {
            if !matches!(
                key.as_str(),
                "ensure_ascii" | "sort_keys" | "allow_nan" | "indent" | "separators"
            ) {
                return Err(PyErr::new(
                    "TypeError",
                    format!("unsupported json.dumps() option '{key}'"),
                ));
            }
        }
        let indent = match kw_get(kw, "indent") {
            None | Some(Val::None) => None,
            Some(Val::Str(s)) if s.len() <= 128 => Some(s.clone()),
            Some(Val::Int(i)) if *i <= 128 => Some(" ".repeat((*i).max(0) as usize)),
            Some(Val::Str(_) | Val::Int(_)) => {
                return Err(PyErr::new("ValueError", "JSON indent too large"));
            }
            _ => return Err(PyErr::new("TypeError", "invalid JSON indent")),
        };
        let (separator, colon) = match kw_get(kw, "separators") {
            None | Some(Val::None) => (
                if indent.is_some() { "," } else { ", " }.to_owned(),
                ": ".to_owned(),
            ),
            Some(Val::List(parts)) => match parts.as_slice() {
                [Val::Str(a), Val::Str(b)] if a.len() <= 128 && b.len() <= 128 => {
                    (a.clone(), b.clone())
                }
                _ => return Err(PyErr::new("ValueError", "expected two short separators")),
            },
            _ => return Err(PyErr::new("TypeError", "invalid separators")),
        };
        Ok(Self {
            ascii: kw_get(kw, "ensure_ascii").is_none_or(Val::truthy),
            sort: kw_get(kw, "sort_keys").is_some_and(Val::truthy),
            allow_nan: kw_get(kw, "allow_nan").is_none_or(Val::truthy),
            indent,
            separator,
            colon,
        })
    }

    fn newline(&self, out: &mut String, level: usize) {
        if let Some(indent) = &self.indent {
            out.push('\n');
            for _ in 0..level {
                out.push_str(indent);
            }
        }
    }

    fn string(&self, s: &str, out: &mut String) {
        if !self.ascii || s.bytes().all(|b| b < 127) {
            json_write_str(s, out);
            return;
        }
        use std::fmt::Write;
        let mut encoded = String::new();
        json_write_str(s, &mut encoded);
        for unit in encoded.encode_utf16() {
            if unit < 127 {
                out.push(unit as u8 as char);
            } else {
                let _ = write!(out, "\\u{unit:04x}");
            }
        }
    }

    fn write(&self, v: &Val, out: &mut String, depth: usize) -> PyRes<()> {
        if depth > 128 || out.len() > 2 * 1024 * 1024 {
            return Err(PyErr::new(
                "ValueError",
                "JSON output exceeds runtime limit",
            ));
        }
        match v {
            Val::Str(s) => self.string(s, out),
            Val::List(values) => {
                out.push('[');
                for (i, item) in values.iter().enumerate() {
                    if i > 0 {
                        out.push_str(&self.separator);
                    }
                    self.newline(out, depth + 1);
                    self.write(item, out, depth + 1)?;
                }
                if !values.is_empty() {
                    self.newline(out, depth);
                }
                out.push(']');
            }
            Val::Dict(entries) => {
                let mut fields: Vec<_> = entries.iter().collect();
                if self.sort {
                    fields.sort_by(|a, b| a.0.cmp(&b.0));
                }
                out.push('{');
                for (i, (k, item)) in fields.into_iter().enumerate() {
                    if i > 0 {
                        out.push_str(&self.separator);
                    }
                    self.newline(out, depth + 1);
                    self.string(k, out);
                    out.push_str(&self.colon);
                    self.write(item, out, depth + 1)?;
                }
                if !entries.is_empty() {
                    self.newline(out, depth);
                }
                out.push('}');
            }
            Val::Bytes(_) | Val::Obj(..) => {
                return Err(PyErr::new("TypeError", "object is not JSON serializable"));
            }
            Val::Float(x) if !x.is_finite() => {
                if !self.allow_nan {
                    return Err(PyErr::new("ValueError", "non-finite JSON number"));
                }
                out.push_str(if x.is_nan() {
                    "NaN"
                } else if x.is_sign_negative() {
                    "-Infinity"
                } else {
                    "Infinity"
                });
            }
            _ => json_write(v, out),
        }
        if out.len() > 2 * 1024 * 1024 {
            return Err(PyErr::new(
                "ValueError",
                "JSON output exceeds runtime limit",
            ));
        }
        Ok(())
    }
}

// ============================================================================
// Encodings: CP1251 & Base64 & URL Encoding
// ============================================================================

const CP1251_HIGH: [u16; 128] = [
    0x0402, 0x0403, 0x201A, 0x0453, 0x201E, 0x2026, 0x2020, 0x2021, 0x20AC, 0x2030, 0x0409, 0x2039,
    0x040A, 0x040C, 0x040B, 0x040F, 0x0452, 0x2018, 0x2019, 0x201C, 0x201D, 0x2022, 0x2013, 0x2014,
    0xFFFF, 0x2122, 0x0459, 0x203A, 0x045A, 0x045C, 0x045B, 0x045F, 0x00A0, 0x040E, 0x045E, 0x0408,
    0x00A4, 0x0490, 0x00A6, 0x00A7, 0x0401, 0x00A9, 0x0404, 0x00AB, 0x00AC, 0x00AD, 0x00AE, 0x0407,
    0x00B0, 0x00B1, 0x0406, 0x0456, 0x0491, 0x00B5, 0x00B6, 0x00B7, 0x0451, 0x2116, 0x0454, 0x00BB,
    0x0458, 0x0405, 0x0455, 0x0457, 0x0410, 0x0411, 0x0412, 0x0413, 0x0414, 0x0415, 0x0416, 0x0417,
    0x0418, 0x0419, 0x041A, 0x041B, 0x041C, 0x041D, 0x041E, 0x041F, 0x0420, 0x0421, 0x0422, 0x0423,
    0x0424, 0x0425, 0x0426, 0x0427, 0x0428, 0x0429, 0x042A, 0x042B, 0x042C, 0x042D, 0x042E, 0x042F,
    0x0430, 0x0431, 0x0432, 0x0433, 0x0434, 0x0435, 0x0436, 0x0437, 0x0438, 0x0439, 0x043A, 0x043B,
    0x043C, 0x043D, 0x043E, 0x043F, 0x0440, 0x0441, 0x0442, 0x0443, 0x0444, 0x0445, 0x0446, 0x0447,
    0x0448, 0x0449, 0x044A, 0x044B, 0x044C, 0x044D, 0x044E, 0x044F,
];

fn decode_bytes(b: &[u8], encoding: &str, errors: &str) -> PyRes<String> {
    let enc = encoding.to_ascii_lowercase().replace('_', "-");
    let errs = errors.to_ascii_lowercase();
    match enc.as_str() {
        "utf-8" | "utf8" => decode_utf8(b, &errs),
        "utf-8-sig" | "utf8-sig" => {
            let sliced = b.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(b);
            decode_utf8(sliced, &errs)
        }
        "ascii" | "us-ascii" => {
            let mut out = String::with_capacity(b.len());
            for &byte in b {
                if byte < 0x80 {
                    out.push(byte as char);
                } else if errs == "ignore" {
                    continue;
                } else if errs == "replace" {
                    out.push('\u{FFFD}');
                } else {
                    return Err(PyErr::new(
                        "UnicodeDecodeError",
                        format!("'ascii' codec can't decode byte 0x{byte:02x}"),
                    ));
                }
            }
            Ok(out)
        }
        "cp1251" | "windows-1251" | "windows1251" => {
            let mut out = String::with_capacity(b.len());
            for &byte in b {
                if byte < 0x80 {
                    out.push(byte as char);
                } else {
                    let u = CP1251_HIGH[(byte - 0x80) as usize];
                    if u == 0xFFFF {
                        if errs == "ignore" {
                            continue;
                        } else if errs == "replace" {
                            out.push('\u{FFFD}');
                        } else {
                            return Err(PyErr::new(
                                "UnicodeDecodeError",
                                format!("'cp1251' codec can't decode byte 0x{byte:02x}"),
                            ));
                        }
                    } else if let Some(ch) = char::from_u32(u as u32) {
                        out.push(ch);
                    }
                }
            }
            Ok(out)
        }
        "latin-1" | "latin1" | "iso-8859-1" => Ok(b.iter().map(|&x| x as char).collect()),
        _ => decode_utf8(b, &errs),
    }
}

fn decode_utf8(b: &[u8], errors: &str) -> PyRes<String> {
    if let Ok(s) = std::str::from_utf8(b) {
        return Ok(s.to_owned());
    }
    match errors {
        "replace" => Ok(String::from_utf8_lossy(b).into_owned()),
        "ignore" => {
            let mut out = String::new();
            let mut rest = b;
            while !rest.is_empty() {
                match std::str::from_utf8(rest) {
                    Ok(valid) => {
                        out.push_str(valid);
                        break;
                    }
                    Err(e) => {
                        let (valid, after) = rest.split_at(e.valid_up_to());
                        if let Ok(s) = std::str::from_utf8(valid) {
                            out.push_str(s);
                        }
                        let skip = e.error_len().unwrap_or(after.len()).max(1);
                        rest = &after[skip.min(after.len())..];
                    }
                }
            }
            Ok(out)
        }
        _ => Err(PyErr::new(
            "UnicodeDecodeError",
            "'utf-8' codec can't decode bytes",
        )),
    }
}

fn encode_str(s: &str, encoding: &str) -> PyRes<Vec<u8>> {
    let enc = encoding.to_ascii_lowercase().replace('_', "-");
    match enc.as_str() {
        "utf-8" | "utf8" => Ok(s.as_bytes().to_vec()),
        "utf-8-sig" => {
            let mut out = vec![0xEF, 0xBB, 0xBF];
            out.extend_from_slice(s.as_bytes());
            Ok(out)
        }
        "ascii" | "us-ascii" => {
            if s.is_ascii() {
                Ok(s.as_bytes().to_vec())
            } else {
                Err(PyErr::new(
                    "UnicodeEncodeError",
                    "'ascii' codec can't encode non-ASCII characters",
                ))
            }
        }
        "latin-1" | "latin1" | "iso-8859-1" => {
            Ok(s.chars().map(|c| (c as u32 & 0xff) as u8).collect())
        }
        "cp1251" | "windows-1251" | "windows1251" => {
            let mut out = Vec::with_capacity(s.len());
            for c in s.chars() {
                let code = c as u32;
                if code < 0x80 {
                    out.push(code as u8);
                } else if let Some(idx) = CP1251_HIGH.iter().position(|&u| u as u32 == code) {
                    out.push((0x80 + idx) as u8);
                } else {
                    out.push(b'?');
                }
            }
            Ok(out)
        }
        _ => Ok(s.as_bytes().to_vec()),
    }
}

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((n >> 6) & 63) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 63) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn base64_decode(input: &str) -> Vec<u8> {
    let val = |b: u8| -> Option<u32> {
        match b {
            b'A'..=b'Z' => Some((b - b'A') as u32),
            b'a'..=b'z' => Some((b - b'a' + 26) as u32),
            b'0'..=b'9' => Some((b - b'0' + 52) as u32),
            b'+' | b'-' => Some(62),
            b'/' | b'_' => Some(63),
            _ => None,
        }
    };
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut buf = 0u32;
    let mut bits = 0u32;
    for b in input.bytes() {
        if b == b'=' {
            break;
        }
        if let Some(v) = val(b) {
            buf = (buf << 6) | v;
            bits += 6;
            if bits >= 8 {
                bits -= 8;
                out.push(((buf >> bits) & 0xff) as u8);
            }
        }
    }
    out
}

fn url_encode_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn encode_query_pairs(dict: &Val) -> String {
    let mut pairs = Vec::new();
    match dict {
        Val::Dict(_) | Val::Obj(_, _) => {
            for (k, v) in dict.fields() {
                if !matches!(v, Val::None) {
                    pairs.push(format!(
                        "{}={}",
                        url_encode_component(k),
                        url_encode_component(&v.to_str())
                    ));
                }
            }
        }
        Val::List(items) => {
            for item in items {
                if let Val::List(pair) = item {
                    if pair.len() == 2 {
                        pairs.push(format!(
                            "{}={}",
                            url_encode_component(&pair[0].to_str()),
                            url_encode_component(&pair[1].to_str())
                        ));
                    }
                }
            }
        }
        _ => {}
    }
    pairs.join("&")
}

// ============================================================================
// Runtime Struct `Rt`
// ============================================================================

pub struct Rt {
    pub cmd: String,
    pub args: String,
    pub lang: String,
    pub ctx: Val,
    pub self_attrs: Vec<(String, Val)>,
    inline_units: Val,
    pub globals: Vec<(String, Val)>,
    pub strings: Vec<(String, String)>,
    pub strings_ru: Vec<(String, String)>,
    pub config_defaults: Vec<(String, Val)>,
    pub answered: bool,
    pub final_output: String,
    rng_state: u64,
    rpc_buf: Vec<u8>,
    temp_seq: u64,
    mem_files: Vec<Vec<u8>>,
}

impl Default for Rt {
    fn default() -> Self {
        Self::new()
    }
}

pub struct BoundArgs {
    function: &'static str,
    pub values: Vec<Option<Val>>,
    pub extra: Vec<Val>,
    pub keywords: Vec<(String, Val)>,
}

impl BoundArgs {
    pub fn required(&mut self, index: usize, name: &str) -> PyRes<Val> {
        self.values[index].take().ok_or_else(|| {
            PyErr::new(
                "TypeError",
                format!("{}() missing required argument '{name}'", self.function),
            )
        })
    }
}

pub fn bind_args(
    function: &'static str,
    pos: Vec<Val>,
    kw: Vec<(String, Val)>,
    names: &[&str],
    positional_only: usize,
    positional: usize,
    varargs: bool,
    kwargs: bool,
) -> PyRes<BoundArgs> {
    if !varargs && pos.len() > positional {
        return Err(PyErr::new(
            "TypeError",
            format!(
                "{function}() takes {positional} positional arguments but {} were given",
                pos.len()
            ),
        ));
    }
    let mut values = vec![None; names.len()];
    let mut remaining = pos.into_iter();
    for slot in &mut values[..positional] {
        *slot = remaining.next();
    }
    let mut keywords = Vec::new();
    for (key, value) in kw {
        if let Some(i) = names[positional_only..].iter().position(|&k| k == key) {
            let slot = &mut values[positional_only + i];
            if slot.is_none() {
                *slot = Some(value);
                continue;
            }
        } else if !kwargs {
            return Err(PyErr::new(
                "TypeError",
                format!("{function}() unexpected keyword '{key}'"),
            ));
        } else if !keywords.iter().any(|(k, _)| k == &key) {
            keywords.push((key, value));
            continue;
        }
        return Err(PyErr::new(
            "TypeError",
            format!("{function}() multiple values for '{key}'"),
        ));
    }
    Ok(BoundArgs {
        function,
        values,
        extra: remaining.collect(),
        keywords,
    })
}

fn integer_arg(value: &Val) -> PyRes<i64> {
    match value {
        Val::Int(n) => Ok(*n),
        Val::Bool(b) => Ok(*b as i64),
        _ => Err(PyErr::new("TypeError", "expected an integer")),
    }
}

pub struct RangeIter {
    current: i64,
    step: i64,
    remaining: u64,
}

impl Iterator for RangeIter {
    type Item = Val;
    fn next(&mut self) -> Option<Val> {
        if self.remaining == 0 {
            return None;
        }
        let value = self.current;
        self.remaining -= 1;
        if self.remaining != 0 {
            self.current += self.step;
        }
        Some(Val::Int(value))
    }
}

pub fn range_iter(pos: &[Val], kw: &[(String, Val)]) -> PyRes<RangeIter> {
    if !kw.is_empty() {
        return Err(PyErr::new(
            "TypeError",
            "range() takes no keyword arguments",
        ));
    }
    let (start, stop, step) = match pos {
        [stop] => (0, integer_arg(stop)?, 1),
        [start, stop] => (integer_arg(start)?, integer_arg(stop)?, 1),
        [start, stop, step] => (integer_arg(start)?, integer_arg(stop)?, integer_arg(step)?),
        _ => return Err(PyErr::new("TypeError", "range expected 1 to 3 arguments")),
    };
    if step == 0 {
        return Err(PyErr::new("ValueError", "range() arg 3 must not be zero"));
    }
    let remaining = if (step > 0 && start < stop) || (step < 0 && start > stop) {
        start.abs_diff(stop).div_ceil(step.unsigned_abs())
    } else {
        0
    };
    Ok(RangeIter {
        current: start,
        step,
        remaining,
    })
}

#[cfg(not(rt_no_sort))]
fn sort_values(items: &mut [Val], reverse: bool) -> PyRes<()> {
    let mut error = None;
    items.sort_by(|a, b| match a.py_cmp(b) {
        Ok(order) if reverse => order.reverse(),
        Ok(order) => order,
        Err(e) => {
            error = Some(e);
            Ordering::Equal
        }
    });
    error.map_or(Ok(()), Err)
}

impl Rt {
    pub fn new() -> Self {
        let mut rt = Self {
            cmd: String::new(),
            args: String::new(),
            lang: "ru".into(),
            ctx: Val::Dict(Vec::new()),
            self_attrs: Vec::new(),
            inline_units: Val::Dict(Vec::new()),
            globals: Vec::new(),
            strings: Vec::new(),
            strings_ru: Vec::new(),
            config_defaults: Vec::new(),
            answered: false,
            final_output: String::new(),
            rng_state: 0x9E37_79B9_7F4A_7C15,
            rpc_buf: vec![0; 4096],
            temp_seq: 0,
            mem_files: Vec::new(),
        };
        if let Ok(ctx_val) = rt.rpc(Val::dict(vec![(
            Val::Str("op".into()),
            Val::Str("ctx".into()),
        )])) {
            if let Some(Val::Str(lang)) = ctx_val.dict_get("lang") {
                if !lang.is_empty() {
                    rt.lang = lang.clone();
                }
            }
            if let Some(Val::Str(cmd)) = ctx_val.dict_get("cmd") {
                if !cmd.is_empty() {
                    rt.cmd = cmd.clone();
                }
            }
            if let Some(Val::Str(args)) = ctx_val.dict_get("args") {
                rt.args = args.clone();
            }
            let seed_a = ctx_val
                .dict_get("msg_id")
                .and_then(|v| v.to_int().ok())
                .unwrap_or(1) as u64;
            let seed_b = ctx_val
                .dict_get("chat_id")
                .and_then(|v| v.to_int().ok())
                .unwrap_or(2) as u64;
            let seed_c = ctx_val
                .dict_get("seed")
                .or_else(|| ctx_val.dict_get("now"))
                .and_then(|v| v.to_int().ok())
                .unwrap_or(3) as u64;
            let s = seed_a.wrapping_mul(0x517C_C1B7_2722_0A95)
                ^ seed_b.wrapping_mul(0x9E37_79B9_7F4A_7C15)
                ^ seed_c.wrapping_mul(0xBF58_476D_1CE4_E5B9);
            if s != 0 {
                rt.rng_state = s;
            }
            rt.ctx = ctx_val;
        }
        rt
    }

    fn merge_header_options(&mut self, opts: Vec<(String, String)>) {
        let mut existing = self
            .ctx
            .dict_get("options")
            .cloned()
            .unwrap_or_else(|| Val::Dict(Vec::new()));
        for (k, v) in opts {
            if existing.dict_get(&k).is_none() {
                existing.dict_set(k, Val::Str(v));
            }
        }
        self.ctx.dict_set("options".into(), existing);
    }

    fn next_rand(&mut self) -> u64 {
        let mut x = self.rng_state;
        if x == 0 {
            x = 0x9E37_79B9_7F4A_7C15;
        }
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.rng_state = x;
        x
    }

    fn rpc_raw(&mut self, payload: &str) -> PyRes<usize> {
        let req_bytes = payload.as_bytes();
        let buf = &mut self.rpc_buf;
        let mut attempts = 0usize;
        loop {
            attempts += 1;
            let n = unsafe {
                host_call(
                    req_bytes.as_ptr() as i32,
                    req_bytes.len() as i32,
                    buf.as_mut_ptr() as i32,
                    buf.len() as i32,
                )
            };
            if n >= 0 {
                let u = n as usize;
                if u > buf.len() {
                    return Err(PyErr::new(
                        "RuntimeError",
                        "host_call returned length > capacity",
                    ));
                }
                return Ok(u);
            }
            let needed = n.unsigned_abs() as usize;
            if needed > buf.len() && needed <= 4 * 1024 * 1024 && attempts < 4 {
                buf.resize(needed, 0);
                continue;
            }
            return Err(PyErr::new("RuntimeError", format!("host_call error: {n}")));
        }
    }

    pub fn rpc(&mut self, req: Val) -> PyRes<Val> {
        let payload = json_stringify(&req);
        let len = self.rpc_raw(&payload)?;
        if len == 0 {
            return Ok(Val::None);
        }
        let val = {
            let text = std::str::from_utf8(&self.rpc_buf[..len])
                .map_err(|e| PyErr::new("UnicodeDecodeError", e.to_string()))?;
            json_parse(text)?
        };
        if self.rpc_buf.len() > 65536 {
            self.rpc_buf.truncate(65536);
            self.rpc_buf.shrink_to(65536);
        }
        if let Some(err) = val.dict_get("error") {
            if err.truthy() {
                return Err(PyErr::new("RuntimeError", err.to_str()));
            }
        }
        Ok(val)
    }

    pub fn get_self(&self, name: &str) -> Val {
        if let Some((_, v)) = self.self_attrs.iter().find(|(k, _)| k == name) {
            return v.clone();
        }
        match name {
            "allmodules" => {
                let mut commands = self.get_self("commands");
                if !matches!(commands, Val::Dict(_)) {
                    commands = Val::Dict(Vec::new());
                }
                for name in ["config", "cfg"] {
                    commands.dict_set(name.into(), Val::obj("ConfigCommand", vec![]));
                }
                Val::obj("ModuleRegistry", vec![("commands", commands)])
            }
            "client" | "_client" => Val::obj("Client", vec![]),
            "db" | "_db" => Val::obj("DB", vec![]),
            "inline" => {
                let id = self.ctx.dict_get("bot_id").cloned().unwrap_or(Val::None);
                Val::obj(
                    "Inline",
                    vec![
                        ("_units", self.inline_units.clone()),
                        ("bot_id", id.clone()),
                        ("bot", Val::obj("InlineBot", vec![("id", id)])),
                    ],
                )
            }
            "_me" => {
                let mut me = self.ctx.dict_get("me").cloned().unwrap_or(Val::None);
                if !matches!(me, Val::Dict(_) | Val::Obj(_, _)) {
                    me = Val::obj("User", vec![]);
                }
                me.set_attr("id", self.get_self("_tg_id"));
                me
            }
            "_tg_id" | "tg_id" => self
                .ctx
                .dict_get("me_id")
                .or_else(|| self.ctx.dict_get("me").and_then(|m| m.dict_get("id")))
                .cloned()
                .unwrap_or(Val::Int(0)),
            "strings" => {
                let mut d = Val::Dict(Vec::new());
                for (k, v) in &self.strings {
                    d.dict_set(k.clone(), Val::Str(v.clone()));
                }
                if self.lang == "ru" {
                    for (k, v) in &self.strings_ru {
                        d.dict_set(k.clone(), Val::Str(v.clone()));
                    }
                }
                d
            }
            "config" => {
                let mut d = Val::Dict(Vec::new());
                for (k, v) in &self.config_defaults {
                    d.dict_set(k.clone(), v.clone());
                }
                if let Some(Val::Dict(opts)) = self.ctx.dict_get("options") {
                    for (k, v) in opts {
                        let def = self
                            .config_defaults
                            .iter()
                            .find(|(dk, _)| dk == k)
                            .map(|(_, dv)| dv);
                        d.dict_set(k.clone(), coerce_config_val(v.clone(), def));
                    }
                }
                d
            }
            _ => Val::None,
        }
    }

    pub fn mutate_item(&mut self, target: &mut Val, key: Val, value: Option<Val>) -> PyRes<()> {
        if matches!(target,Val::Obj(kind,_) if kind=="DbPointer") {
            let ns = target.get_attr("ns")?.to_str();
            let field = target.get_attr("key")?.to_str();
            let mut data = self.db_get(&ns, &field, target.get_attr("value")?)?;
            if let Some(v) = value {
                data.set_item(key, v)?;
            } else {
                data.del_item(&key)?;
            }
            self.db_set(&ns, &field, data.clone())?;
            target.set_attr("value", data);
            return Ok(());
        }
        if let Some(v) = value {
            target.set_item(key, v)
        } else {
            target.del_item(&key)
        }
    }
    pub fn lookup_module(&mut self, name: String) -> PyRes<Val> {
        if !name.is_empty() && self.get_self("name").to_str().eq_ignore_ascii_case(&name) {
            return Ok(Val::obj("Self", vec![]));
        }
        let data = self.rpc(Val::dict(vec![
            (Val::Str("op".into()), Val::Str("lookup".into())),
            (Val::Str("name".into()), Val::Str(name)),
        ]))?;
        match data {
            Val::Dict(items) => Ok(Val::Obj("ModuleInfo".into(), items.into())),
            _ => Ok(Val::None),
        }
    }
    pub fn set_self(&mut self, name: &str, v: Val) {
        if let Some((_, slot)) = self.self_attrs.iter_mut().find(|(k, _)| k == name) {
            *slot = v;
        } else {
            self.self_attrs.push((name.to_owned(), v));
        }
    }

    pub fn get_global(&self, name: &str) -> Val {
        self.globals
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.clone())
            .unwrap_or(Val::None)
    }

    pub fn set_global(&mut self, name: &str, v: Val) {
        if let Some((_, slot)) = self.globals.iter_mut().find(|(k, _)| k == name) {
            *slot = v;
        } else {
            self.globals.push((name.to_owned(), v));
        }
    }

    pub fn get_string(&self, key: &str) -> Val {
        if self.lang == "ru" {
            if let Some((_, v)) = self.strings_ru.iter().rev().find(|(k, _)| k == key) {
                return Val::Str(v.clone());
            }
        }
        if let Some((_, v)) = self.strings.iter().rev().find(|(k, _)| k == key) {
            return Val::Str(v.clone());
        }
        Val::Str(key.to_owned())
    }

    pub fn get_config(&mut self, key: &str) -> Val {
        let default = self
            .config_defaults
            .iter()
            .find(|(k, _)| k == key)
            .or_else(|| {
                let lower = key.to_ascii_lowercase();
                self.config_defaults
                    .iter()
                    .find(|(k, _)| k.to_ascii_lowercase() == lower)
            })
            .map(|(_, v)| v.clone());

        if let Some(opts) = self.ctx.dict_get("options") {
            let lower = key.to_ascii_lowercase();
            if let Some(raw) = opts.dict_get(key).or_else(|| opts.dict_get(&lower)) {
                if !matches!(raw, Val::None) {
                    return coerce_config_val(raw.clone(), default.as_ref());
                }
            }
        }

        if let Ok(resp) = self.rpc(Val::dict(vec![
            (Val::Str("op".into()), Val::Str("cfg_get".into())),
            (Val::Str("key".into()), Val::Str(key.to_owned())),
        ])) {
            if let Some(raw) = resp.dict_get("value") {
                if !matches!(raw, Val::None) {
                    return coerce_config_val(raw.clone(), default.as_ref());
                }
            }
        }

        default.unwrap_or(Val::None)
    }

    pub fn set_config(&mut self, key: &str, v: Val) -> PyRes<()> {
        let mut opts = self
            .ctx
            .dict_get("options")
            .cloned()
            .unwrap_or_else(|| Val::Dict(Vec::new()));
        opts.dict_set(key.to_owned(), v.clone());
        self.ctx.dict_set("options".into(), opts);

        self.rpc(Val::dict(vec![
            (Val::Str("op".into()), Val::Str("cfg_set".into())),
            (Val::Str("key".into()), Val::Str(key.to_owned())),
            (Val::Str("value".into()), v),
        ]))?;
        Ok(())
    }

    pub fn db_get(&mut self, ns: &str, key: &str, default: Val) -> PyRes<Val> {
        let resp = self.rpc(Val::dict(vec![
            (Val::Str("op".into()), Val::Str("db_get".into())),
            (Val::Str("ns".into()), Val::Str(ns.to_owned())),
            (Val::Str("key".into()), Val::Str(key.to_owned())),
        ]))?;
        if let Some(Val::Bool(false)) = resp.dict_get("found") {
            return Ok(default);
        }
        match resp.dict_get("value") {
            Some(Val::None) => {
                if matches!(resp.dict_get("found"), Some(Val::Bool(true))) {
                    Ok(Val::None)
                } else {
                    Ok(default)
                }
            }
            Some(v) => Ok(v.clone()),
            None => Ok(default),
        }
    }

    pub fn db_set(&mut self, ns: &str, key: &str, val: Val) -> PyRes<()> {
        self.rpc(Val::dict(vec![
            (Val::Str("op".into()), Val::Str("db_set".into())),
            (Val::Str("ns".into()), Val::Str(ns.to_owned())),
            (Val::Str("key".into()), Val::Str(key.to_owned())),
            (Val::Str("value".into()), val),
        ]))?;
        Ok(())
    }

    pub fn new_mem_file(&mut self, data: Vec<u8>, binary: bool) -> Val {
        let id = self.mem_files.len() as i64;
        self.mem_files.push(data);
        Val::obj(
            "FileHandle",
            vec![
                ("mem_id", Val::Int(id)),
                ("mode", Val::Str(if binary { "rb" } else { "r" }.into())),
                ("encoding", Val::Str("utf-8".into())),
            ],
        )
    }

    fn mem_file_bytes(&self, v: &Val) -> Option<Vec<u8>> {
        if let Some(Val::Int(id)) = v.dict_get("mem_id")
            && let Some(buf) = self.mem_files.get(*id as usize)
        {
            return Some(buf.clone());
        }
        if let Some(Val::Bytes(b)) = v.dict_get("content") {
            return Some(b.clone());
        }
        if let Some(Val::Str(s)) = v.dict_get("content") {
            return Some(s.as_bytes().to_vec());
        }
        None
    }

    fn mem_file_write(&mut self, v: &mut Val, bytes: &[u8]) {
        if let Some(Val::Int(id)) = v.dict_get("mem_id")
            && let Some(slot) = self.mem_files.get_mut(*id as usize)
        {
            slot.extend_from_slice(bytes);
            return;
        }
        let mut cur = self.mem_file_bytes(v).unwrap_or_default();
        cur.extend_from_slice(bytes);
        v.set_attr("content", Val::Bytes(cur));
    }

    fn attach_file(&self, req: &mut Val, file: &Val) {
        if matches!(file, Val::Obj(k, _) if k == "FileHandle") {
            if let Some(name) = file.dict_get("name").filter(|v| v.truthy()) {
                req.dict_set("filename".into(), Val::Str(name.to_str()));
            }
            if let Some(bytes) = self.mem_file_bytes(file) {
                req.dict_set("bytes_b64".into(), Val::Str(base64_encode(&bytes)));
                return;
            }
        }
        attach_file_param(req, file);
    }

    pub fn make_message(&self) -> Val {
        let src = self.ctx.dict_get("message").unwrap_or(&self.ctx);
        build_message_obj(src, &self.ctx, false)
    }

    // ========================================================================
    // Method Dispatch
    // ========================================================================

    pub fn call_method(
        &mut self,
        recv: &mut Val,
        name: &str,
        pos: Vec<Val>,
        kw: Vec<(String, Val)>,
    ) -> PyRes<Val> {
        match recv {
            Val::Str(s) => call_str_method(s, name, pos, kw),
            Val::Bytes(b) => call_bytes_method(b, name, pos, kw),
            Val::List(v) => call_list_method(v, name, pos, kw),
            Val::Dict(m) => call_dict_method(m, name, pos, kw),
            Val::Obj(kind, _) => {
                let kind_str = kind.clone();
                match kind_str.as_str() {
                    "ModuleRegistry" if name == "log" => {
                        let text = pos.first().map(Val::to_str).unwrap_or_default();
                        self.rpc(Val::Dict(vec![
                            ("op".into(), Val::Str("module_log".into())),
                            ("text".into(), Val::Str(text)),
                        ]))?;
                        Ok(Val::None)
                    }
                    "DbPointer" => {
                        let ns = recv.get_attr("ns")?.to_str();
                        let key = recv.get_attr("key")?.to_str();
                        let mut value = self.db_get(&ns, &key, recv.get_attr("value")?)?;
                        if !matches!(value, Val::List(_) | Val::Dict(_)) {
                            return Err(PyErr::new("TypeError", "pointer needs a list or dict"));
                        }
                        let original = value.clone();
                        let result = self.call_method(&mut value, name, pos, kw)?;
                        if !value.py_eq(&original) {
                            self.db_set(&ns, &key, value.clone())?;
                        }
                        recv.set_attr("value", value);
                        Ok(result)
                    }
                    "TTLCache" => {
                        let mut items = recv.cache_items()?;
                        let result = match name {
                            "get" | "pop" => {
                                let key = pos
                                    .first()
                                    .ok_or_else(|| PyErr::new("TypeError", "missing key"))?;
                                if let Some(i) = items.iter().position(|(k, _, _)| k.py_eq(key)) {
                                    let entry = items.remove(i);
                                    let value = entry.1.clone();
                                    if name == "get" {
                                        items.push(entry);
                                    }
                                    value
                                } else if name == "pop" && pos.len() < 2 {
                                    return Err(PyErr::new("KeyError", key.to_str()));
                                } else {
                                    pos.get(1).cloned().unwrap_or(Val::None)
                                }
                            }
                            "clear" => {
                                items.clear();
                                Val::None
                            }
                            "expire" if pos.is_empty() => Val::None,
                            "keys" | "values" | "items" => Val::List(
                                items
                                    .iter()
                                    .map(|(k, v, _)| match name {
                                        "keys" => k.clone(),
                                        "values" => v.clone(),
                                        _ => Val::List(vec![k.clone(), v.clone()]),
                                    })
                                    .collect(),
                            ),
                            _ => {
                                return Err(PyErr::new(
                                    "AttributeError",
                                    format!("TTLCache has no method '{name}'"),
                                ));
                            }
                        };
                        recv.store_cache(items);
                        Ok(result)
                    }
                    "InlineBot" if name == "send_message" => {
                        let chat = pos
                            .first()
                            .or_else(|| kw_get(&kw, "chat_id"))
                            .ok_or_else(|| PyErr::new("TypeError", "missing chat_id"))?
                            .to_int()?;
                        let text = pos
                            .get(1)
                            .or_else(|| kw_get(&kw, "text"))
                            .ok_or_else(|| PyErr::new("TypeError", "missing text"))?
                            .to_str();
                        let result = self.rpc(Val::Dict(vec![
                            ("op".into(), Val::Str("bot_notice".into())),
                            ("chat_id".into(), Val::Int(chat)),
                            ("text".into(), Val::Str(text)),
                        ]))?;
                        Ok(Val::obj(
                            "BotMessage",
                            vec![
                                ("message_id", result.get_attr("message_id")?),
                                ("text", result.get_attr("text")?),
                            ],
                        ))
                    }
                    "InlineBot" if name == "get_me" => {
                        let id = recv.get_attr("id")?;
                        if !id.truthy() {
                            return Err(PyErr::new(
                                "RuntimeError",
                                "Inline bot requires live mode",
                            ));
                        }
                        Ok(Val::obj("User", vec![("id", id), ("bot", Val::Bool(true))]))
                    }
                    "TCPConnector" if name == "close" => {
                        recv.set_attr("closed", Val::Bool(true));
                        Ok(Val::None)
                    }
                    "Message" => self.call_message_method(recv, name, pos, kw),
                    #[cfg(not(rt_no_client))]
                    "Client" => self.call_client_method(name, pos, kw),
                    #[cfg(not(rt_no_db))]
                    "DB" => self.call_db_method(name, pos, kw),
                    #[cfg(not(rt_no_http))]
                    "HttpSession" => self.call_http_session_method(recv, name, pos, kw),
                    #[cfg(not(rt_no_http))]
                    "HttpResponse" => call_http_response_method(recv, name),
                    "DateTime" if name == "timestamp" => recv.get_attr("timestamp"),
                    #[cfg(not(rt_no_media))]
                    "MediaProcess" => match name {
                        "communicate" if pos.is_empty() => Ok(Val::List(vec![
                            recv.get_attr("stdout")?,
                            recv.get_attr("stderr")?,
                        ])),
                        "wait" | "poll" => recv.get_attr("returncode"),
                        _ => Err(PyErr::new("AttributeError", name.to_owned())),
                    },
                    #[cfg(not(rt_no_http))]
                    "FormData" => call_formdata_method(recv, name, pos, kw),
                    #[cfg(not(rt_no_files))]
                    "FileHandle" => self.call_file_handle_method(recv, name, pos, kw),
                    #[cfg(not(rt_no_regex))]
                    "Regex" => self.call_regex_method(recv, name, pos, kw),
                    #[cfg(not(rt_no_regex))]
                    "RegexMatch" => call_regex_match_method(recv, name, pos),
                    #[cfg(not(rt_no_regex))]
                    "UrlExtractor" => self.call_urlextract_method(name, pos, kw),
                    #[cfg(not(rt_no_pil))]
                    "PilImage" => self.call_pil_image_method(recv, name, pos, kw),
                    #[cfg(not(rt_no_pil))]
                    "PilDraw" => self.call_pil_draw_method(recv, name, pos, kw),
                    #[cfg(not(rt_no_genai))]
                    "GenaiClient" => match name {
                        "__enter__" | "__aenter__" => Ok(recv.clone()),
                        "__exit__" | "__aexit__" | "close" => Ok(Val::None),
                        _ => Err(PyErr::new(
                            "AttributeError",
                            format!("GenaiClient has no method '{name}'"),
                        )),
                    },
                    #[cfg(not(rt_no_genai))]
                    "GenaiModels" => self.call_genai_models_method(recv, name, pos, kw),
                    #[cfg(not(rt_no_genai))]
                    "LegacyGeminiModel" => self.call_legacy_gemini_method(recv, name, pos, kw),
                    #[cfg(not(rt_no_genai))]
                    "GeminiChat" => self.call_gemini_chat_method(recv, name, pos, kw),
                    #[cfg(not(rt_no_crypto))]
                    "Fernet" => self.call_fernet_method(recv, name, pos, kw),
                    #[cfg(not(rt_no_crypto))]
                    "Ed25519PrivateKey" => self.call_ed25519_private_method(recv, name, pos, kw),
                    #[cfg(not(rt_no_crypto))]
                    "Ed25519PublicKey" => self.call_ed25519_public_method(recv, name, pos, kw),
                    #[cfg(not(rt_no_sqlite))]
                    "SqliteConn" => self.call_sqlite_conn_method(recv, name, pos, kw),
                    #[cfg(not(rt_no_sqlite))]
                    "SqliteCursor" => self.call_sqlite_cursor_method(recv, name, pos, kw),
                    #[cfg(not(rt_no_http))]
                    "ProxyConnector" if name == "from_url" => {
                        let url = pos
                            .first()
                            .or_else(|| kw_get(&kw, "url"))
                            .map(Val::to_str)
                            .unwrap_or_default();
                        Ok(Val::obj("ProxyConnector", vec![("url", Val::Str(url))]))
                    }
                    #[cfg(not(rt_no_inline))]
                    "Inline" => self.call_inline_method(name, pos, kw),
                    #[cfg(not(rt_no_inline))]
                    "InlineForm" => self.call_inline_form_method(recv, name, pos, kw),
                    "ContextManager" => match name {
                        "__enter__" | "__aenter__" => {
                            Ok(recv.dict_get("value").cloned().unwrap_or(Val::None))
                        }
                        "__exit__" | "__aexit__" => Ok(Val::None),
                        _ => Err(PyErr::new(
                            "AttributeError",
                            format!("ContextManager has no method '{name}'"),
                        )),
                    },
                    "Conversation" => match name {
                        "__enter__" | "__aenter__" => Ok(recv.clone()),
                        "__exit__" | "__aexit__" | "cancel" | "mark_read" => Ok(Val::None),
                        "send_message" | "send_file" => {
                            let entity = recv.dict_get("entity").cloned().unwrap_or(Val::None);
                            let text = if name == "send_message" {
                                pos.first()
                                    .or_else(|| kw_get(&kw, "message"))
                                    .or_else(|| kw_get(&kw, "text"))
                                    .map(Val::to_str)
                                    .unwrap_or_default()
                            } else {
                                kw_get(&kw, "caption").map(Val::to_str).unwrap_or_default()
                            };
                            let mut req = Val::dict(vec![
                                (Val::Str("op".into()), Val::Str("conv_send".into())),
                                (Val::Str("entity".into()), entity),
                                (Val::Str("text".into()), Val::Str(text)),
                            ]);
                            if name == "send_file" {
                                if let Some(f) = pos.first().or_else(|| kw_get(&kw, "file")) {
                                    self.attach_file(&mut req, f);
                                }
                            } else if let Some(f) = kw_get(&kw, "file") {
                                self.attach_file(&mut req, f);
                            }
                            let resp = self.rpc(req)?;
                            if let Some(id) =
                                resp.dict_get("msg_id").or_else(|| resp.dict_get("id"))
                            {
                                recv.set_attr("last_id", id.clone());
                            }
                            Ok(build_message_obj(&resp, &self.ctx, false))
                        }
                        "get_response" | "get_edit" => {
                            let entity = recv.dict_get("entity").cloned().unwrap_or(Val::None);
                            let last_id = recv.dict_get("last_id").cloned().unwrap_or(Val::Int(0));
                            let timeout = kw_get(&kw, "timeout")
                                .or_else(|| recv.dict_get("timeout"))
                                .and_then(|v| v.to_float().ok())
                                .unwrap_or(12.0);
                            let resp = self.rpc(Val::dict(vec![
                                (Val::Str("op".into()), Val::Str("conv_recv".into())),
                                (Val::Str("entity".into()), entity),
                                (Val::Str("min_id".into()), last_id),
                                (Val::Str("timeout".into()), Val::Float(timeout)),
                            ]))?;
                            if let Some(id) =
                                resp.dict_get("id").or_else(|| resp.dict_get("msg_id"))
                            {
                                recv.set_attr("last_id", id.clone());
                            }
                            Ok(build_message_obj(&resp, &self.ctx, false))
                        }
                        _ => Err(PyErr::new(
                            "AttributeError",
                            format!("Conversation has no method '{name}'"),
                        )),
                    },
                    "LoopHandle" => match name {
                        "start" | "stop" => {
                            let lname = recv.dict_get("name").map(Val::to_str).unwrap_or_default();
                            let active = name == "start";
                            recv.set_attr("status", Val::Bool(active));
                            let _ = self.rpc(Val::dict(vec![
                                (Val::Str("op".into()), Val::Str("loop_control".into())),
                                (Val::Str("name".into()), Val::Str(lname)),
                                (Val::Str("active".into()), Val::Bool(active)),
                            ]));
                            Ok(Val::None)
                        }
                        _ => Err(PyErr::new(
                            "AttributeError",
                            format!("LoopHandle has no method '{name}'"),
                        )),
                    },
                    #[cfg(not(rt_no_crypto))]
                    "Hasher" => match name {
                        "update" => {
                            let extra = match pos.first() {
                                Some(Val::Bytes(b)) => b.clone(),
                                Some(Val::Str(s)) => s.as_bytes().to_vec(),
                                _ => Vec::new(),
                            };
                            let mut cur = match recv.dict_get("buf") {
                                Some(Val::Bytes(b)) => b.clone(),
                                _ => Vec::new(),
                            };
                            cur.extend_from_slice(&extra);
                            recv.set_attr("buf", Val::Bytes(cur));
                            Ok(Val::None)
                        }
                        "hexdigest" | "digest" => {
                            let buf = match recv.dict_get("buf") {
                                Some(Val::Bytes(b)) => b.clone(),
                                _ => Vec::new(),
                            };
                            let alg = recv
                                .dict_get("alg")
                                .map(Val::to_str)
                                .unwrap_or_else(|| "sha256".into());
                            let mut req = Val::dict(vec![
                                (Val::Str("op".into()), Val::Str("hash".into())),
                                (Val::Str("alg".into()), Val::Str(alg)),
                                (Val::Str("bytes_b64".into()), Val::Str(base64_encode(&buf))),
                            ]);
                            if let Some(Val::Bytes(k)) = recv.dict_get("hmac_key") {
                                req.dict_set("hmac_key_b64".into(), Val::Str(base64_encode(k)));
                            }
                            let resp = self.rpc(req)?;
                            if name == "digest" {
                                Ok(Val::Bytes(
                                    resp.dict_get("bytes_b64")
                                        .map(|v| base64_decode(&v.to_str()))
                                        .unwrap_or_default(),
                                ))
                            } else {
                                Ok(resp
                                    .dict_get("hex")
                                    .cloned()
                                    .unwrap_or(Val::Str(String::new())))
                            }
                        }
                        _ => Err(PyErr::new(
                            "AttributeError",
                            format!("Hasher has no method '{name}'"),
                        )),
                    },
                    "Task" => match name {
                        "add_done_callback" | "cancel" => Ok(Val::None),
                        "done" => Ok(Val::Bool(true)),
                        "result" => Ok(recv.dict_get("value").cloned().unwrap_or(Val::None)),
                        _ => Ok(Val::None),
                    },
                    "AsyncLock" => match name {
                        "__enter__" | "__aenter__" => Ok(recv.clone()),
                        "__exit__" | "__aexit__" | "release" => Ok(Val::None),
                        "acquire" => Ok(Val::Bool(true)),
                        "locked" => Ok(Val::Bool(false)),
                        _ => Err(PyErr::new(
                            "AttributeError",
                            format!("Lock/Semaphore has no method '{name}'"),
                        )),
                    },
                    "AsyncEvent" => match name {
                        "set" => {
                            recv.set_attr("is_set_flag", Val::Bool(true));
                            Ok(Val::None)
                        }
                        "clear" => {
                            recv.set_attr("is_set_flag", Val::Bool(false));
                            Ok(Val::None)
                        }
                        "is_set" => Ok(Val::Bool(
                            recv.dict_get("is_set_flag").is_some_and(Val::truthy),
                        )),
                        "wait" => Ok(Val::Bool(true)),
                        _ => Err(PyErr::new(
                            "AttributeError",
                            format!("Event has no method '{name}'"),
                        )),
                    },
                    "AsyncQueue" => match name {
                        "put" | "put_nowait" => {
                            let val = pos.first().cloned().unwrap_or(Val::None);
                            let mut items = match recv.dict_get("items") {
                                Some(Val::List(v)) => v.clone(),
                                _ => Vec::new(),
                            };
                            items.push(val);
                            recv.set_attr("items", Val::List(items));
                            Ok(Val::None)
                        }
                        "get" | "get_nowait" => {
                            let mut items = match recv.dict_get("items") {
                                Some(Val::List(v)) => v.clone(),
                                _ => Vec::new(),
                            };
                            if items.is_empty() {
                                return Err(PyErr::new("QueueEmpty", "queue is empty"));
                            }
                            let first = items.remove(0);
                            recv.set_attr("items", Val::List(items));
                            Ok(first)
                        }
                        "empty" => Ok(Val::Bool(match recv.dict_get("items") {
                            Some(Val::List(v)) => v.is_empty(),
                            _ => true,
                        })),
                        "qsize" => Ok(Val::Int(match recv.dict_get("items") {
                            Some(Val::List(v)) => v.len() as i64,
                            _ => 0,
                        })),
                        "task_done" | "join" => Ok(Val::None),
                        _ => Err(PyErr::new(
                            "AttributeError",
                            format!("Queue has no method '{name}'"),
                        )),
                    },
                    "StreamHandler" if name == "setFormatter" => {
                        recv.set_attr("formatter", pos.first().cloned().unwrap_or(Val::None));
                        Ok(Val::None)
                    }
                    "Logger" => match name {
                        "addHandler" => {
                            let mut handlers = recv
                                .dict_get("handlers")
                                .and_then(|h| h.to_iter().ok())
                                .unwrap_or_default();
                            handlers.push(
                                pos.first()
                                    .ok_or_else(|| PyErr::new("TypeError", "missing handler"))?
                                    .clone(),
                            );
                            recv.set_attr("handlers", Val::List(handlers));
                            Ok(Val::None)
                        }
                        "setLevel" => {
                            let level = pos
                                .first()
                                .ok_or_else(|| PyErr::new("TypeError", "missing level"))?
                                .clone();
                            recv.set_attr("level", level);
                            Ok(Val::None)
                        }
                        "getEffectiveLevel" => Ok(recv
                            .dict_get("level")
                            .cloned()
                            .unwrap_or_else(|| self.get_global("__logging_level"))),
                        "debug" | "info" | "warning" | "warn" | "error" | "exception"
                        | "critical" | "log" => Ok(Val::None),
                        _ => Err(PyErr::new(
                            "AttributeError",
                            format!("Logger has no method '{name}'"),
                        )),
                    },
                    "TempDir" => match name {
                        "cleanup" | "__exit__" | "__aexit__" => Ok(Val::None),
                        "__enter__" | "__aenter__" => {
                            Ok(recv.dict_get("path").cloned().unwrap_or(Val::None))
                        }
                        _ => Err(PyErr::new(
                            "AttributeError",
                            format!("TempDir has no method '{name}'"),
                        )),
                    },
                    _ => match name {
                        "__enter__" | "__aenter__" => Ok(recv.clone()),
                        "__exit__" | "__aexit__" | "close" => Ok(Val::None),
                        "get" => {
                            let key = pos.first().map(Val::to_str).unwrap_or_default();
                            let def = pos.get(1).cloned().unwrap_or(Val::None);
                            Ok(recv.dict_get(&key).cloned().unwrap_or(def))
                        }
                        _ => Err(PyErr::new(
                            "AttributeError",
                            format!("{kind_str} has no method '{name}'"),
                        )),
                    },
                }
            }
            _ => Err(PyErr::new(
                "AttributeError",
                format!("value has no method '{name}'"),
            )),
        }
    }

    fn call_message_method(
        &mut self,
        recv: &mut Val,
        name: &str,
        pos: Vec<Val>,
        kw: Vec<(String, Val)>,
    ) -> PyRes<Val> {
        let msg_id = recv.dict_get("id").cloned().unwrap_or(Val::Int(0));
        let chat_id = recv.dict_get("chat_id").cloned().unwrap_or(Val::Int(0));
        match name {
            "get_sender" | "get_input_sender" => recv.get_attr("sender"),
            "get_chat" | "get_input_chat" => recv.get_attr("chat"),
            "get_reply_message" => {
                if let Some(reply_val) = self.ctx.dict_get("reply") {
                    if matches!(reply_val, Val::Dict(_) | Val::Obj(_, _)) && reply_val.truthy() {
                        return Ok(build_message_obj(reply_val, &self.ctx, true));
                    }
                    return Ok(Val::None);
                }
                let reply_id = recv
                    .dict_get("reply_to_msg_id")
                    .cloned()
                    .unwrap_or(Val::None);
                if !reply_id.truthy() {
                    return Ok(Val::None);
                }
                if let Ok(resp) = self.rpc(Val::dict(vec![
                    (Val::Str("op".into()), Val::Str("get_reply_message".into())),
                    (Val::Str("msg_id".into()), msg_id),
                    (Val::Str("chat_id".into()), chat_id),
                ])) {
                    if matches!(resp, Val::Dict(_) | Val::Obj(_, _)) && resp.truthy() {
                        let inner = resp.dict_get("message").unwrap_or(&resp);
                        if inner.truthy() {
                            return Ok(build_message_obj(inner, &self.ctx, true));
                        }
                    }
                }
                Ok(Val::None)
            }
            "delete" => {
                self.rpc(Val::dict(vec![
                    (Val::Str("op".into()), Val::Str("delete".into())),
                    (Val::Str("msg_id".into()), msg_id),
                    (Val::Str("chat_id".into()), chat_id),
                ]))?;
                Ok(Val::None)
            }
            "edit" => {
                let text = pos
                    .first()
                    .or_else(|| kw_get(&kw, "text"))
                    .map(Val::to_str)
                    .unwrap_or_default();
                let resp = self.rpc(Val::dict(vec![
                    (Val::Str("op".into()), Val::Str("edit".into())),
                    (Val::Str("msg_id".into()), msg_id),
                    (Val::Str("chat_id".into()), chat_id),
                    (Val::Str("text".into()), Val::Str(text.clone())),
                ]))?;
                self.answered = true;
                recv.set_attr("text", Val::Str(text.clone()));
                recv.set_attr("raw_text", Val::Str(text));
                if let Some(new_id) = resp.dict_get("msg_id").or_else(|| resp.dict_get("id")) {
                    recv.set_attr("id", new_id.clone());
                }
                Ok(recv.clone())
            }
            "reply" | "respond" => {
                let text = pos
                    .first()
                    .or_else(|| kw_get(&kw, "text"))
                    .or_else(|| kw_get(&kw, "message"))
                    .map(Val::to_str)
                    .unwrap_or_default();
                let mut req = Val::dict(vec![
                    (
                        Val::Str("op".into()),
                        Val::Str(
                            if name == "reply" {
                                "reply"
                            } else {
                                "send_message"
                            }
                            .into(),
                        ),
                    ),
                    (Val::Str("msg_id".into()), msg_id),
                    (Val::Str("chat_id".into()), chat_id.clone()),
                    (Val::Str("entity".into()), chat_id),
                    (Val::Str("text".into()), Val::Str(text)),
                ]);
                if let Some(file) = kw_get(&kw, "file") {
                    self.attach_file(&mut req, file);
                }
                let resp = self.rpc(req)?;
                self.answered = true;
                if matches!(resp, Val::Dict(_) | Val::Obj(_, _))
                    && (resp.dict_get("id").is_some() || resp.dict_get("msg_id").is_some())
                {
                    Ok(build_message_obj(&resp, &self.ctx, false))
                } else {
                    Ok(recv.clone())
                }
            }
            "download_media" => {
                let is_reply = recv.dict_get("_is_reply").is_some_and(Val::truthy)
                    || self
                        .ctx
                        .dict_get("reply")
                        .and_then(|r| r.dict_get("id").or_else(|| r.dict_get("msg_id")))
                        .is_some_and(|rid| rid.py_eq(&msg_id));
                let target = if is_reply { "reply" } else { "message" };
                let mut req = Val::dict(vec![
                    (Val::Str("op".into()), Val::Str("download_media".into())),
                    (Val::Str("target".into()), Val::Str(target.into())),
                    (Val::Str("msg_id".into()), msg_id),
                    (Val::Str("chat_id".into()), chat_id),
                ]);
                let want_bytes = pos
                    .first()
                    .or_else(|| kw_get(&kw, "file"))
                    .is_some_and(|v| matches!(v, Val::Str(s) if s == "bytes"));
                if let Some(Val::Str(p)) = pos.first().or_else(|| kw_get(&kw, "file")) {
                    if p != "bytes" && !p.is_empty() {
                        req.dict_set("path".into(), Val::Str(p.clone()));
                    }
                }
                let resp = self.rpc(req)?;
                if want_bytes {
                    if let Some(bytes) = extract_bytes_from_resp(&resp) {
                        return Ok(Val::Bytes(bytes));
                    }
                }
                if let Some(p) = resp.dict_get("path").or_else(|| resp.dict_get("token")) {
                    if p.truthy() {
                        return Ok(Val::Str(p.to_str()));
                    }
                }
                if let Val::Str(s) = resp {
                    return Ok(Val::Str(s));
                }
                Ok(Val::None)
            }
            "click" => {
                let mut req = Val::dict(vec![
                    (Val::Str("op".into()), Val::Str("click".into())),
                    (Val::Str("msg_id".into()), msg_id),
                    (Val::Str("chat_id".into()), chat_id),
                ]);
                if let Some(v) = pos.first() {
                    if matches!(v, Val::Int(_)) {
                        req.dict_set("row".into(), v.clone());
                    } else if matches!(v, Val::Str(_)) {
                        req.dict_set("text".into(), v.clone());
                    }
                }
                if let Some(v) = pos.get(1) {
                    req.dict_set("col".into(), v.clone());
                }
                if let Some(v) = kw_get(&kw, "text") {
                    req.dict_set("text".into(), v.clone());
                }
                if let Some(v) = kw_get(&kw, "data") {
                    if let Val::Bytes(b) = v {
                        req.dict_set("data_b64".into(), Val::Str(base64_encode(b)));
                    } else {
                        req.dict_set("data".into(), v.clone());
                    }
                }
                let resp = self.rpc(req)?;
                Ok(Val::obj(
                    "BotCallbackAnswer",
                    vec![
                        (
                            "message",
                            resp.dict_get("message").cloned().unwrap_or(Val::None),
                        ),
                        (
                            "alert",
                            resp.dict_get("alert").cloned().unwrap_or(Val::Bool(false)),
                        ),
                        ("url", resp.dict_get("url").cloned().unwrap_or(Val::None)),
                    ],
                ))
            }
            _ => Err(PyErr::new(
                "AttributeError",
                format!("Message has no method '{name}'"),
            )),
        }
    }

    #[cfg(not(rt_no_client))]
    fn call_client_method(
        &mut self,
        name: &str,
        pos: Vec<Val>,
        kw: Vec<(String, Val)>,
    ) -> PyRes<Val> {
        match name {
            #[cfg(not(rt_no_events))]
            "add_event_handler" | "remove_event_handler" => {
                let cb = pos
                    .first()
                    .or_else(|| kw_get(&kw, "callback"))
                    .cloned()
                    .ok_or_else(|| PyErr::new("TypeError", "missing callback"))?;
                let filter = pos
                    .get(1)
                    .or_else(|| kw_get(&kw, "event"))
                    .cloned()
                    .unwrap_or(Val::None);
                self.register_event(cb, filter, name == "remove_event_handler")
            }
            #[cfg(not(rt_no_events))]
            "list_event_handlers" => Ok(self.event_list()),
            "is_bot" => Ok(self
                .get_self("_me")
                .dict_get("bot")
                .cloned()
                .unwrap_or(Val::Bool(false))),
            "get_me" => {
                let resp = self.rpc(Val::dict(vec![(
                    Val::Str("op".into()),
                    Val::Str("get_me".into()),
                )]))?;
                let src = resp
                    .dict_get("user")
                    .or_else(|| resp.dict_get("me"))
                    .unwrap_or(&resp);
                if pos
                    .first()
                    .or_else(|| kw_get(&kw, "input_peer"))
                    .is_some_and(Val::truthy)
                {
                    return Ok(Val::obj(
                        "InputPeerUser",
                        vec![("user_id", src.get_attr("id")?)],
                    ));
                }
                Ok(wrap_entity_obj("User", src))
            }
            "iter_messages" => {
                let entity = pos
                    .first()
                    .or_else(|| kw_get(&kw, "entity"))
                    .map(extract_entity_id)
                    .unwrap_or(Val::None);
                let mut req = Val::dict(vec![
                    (Val::Str("op".into()), Val::Str("iter_messages".into())),
                    (Val::Str("entity".into()), entity),
                ]);
                if let Some(limit) = pos.get(1).or_else(|| kw_get(&kw, "limit")) {
                    req.dict_set("limit".into(), limit.clone());
                }
                for k in [
                    "from_user",
                    "search",
                    "reverse",
                    "offset_id",
                    "min_id",
                    "max_id",
                ] {
                    if let Some(v) = kw_get(&kw, k) {
                        let val = if k == "from_user" {
                            extract_entity_id(v)
                        } else {
                            v.clone()
                        };
                        req.dict_set(k.into(), val);
                    }
                }
                let resp = self.rpc(req)?;
                let list = match &resp {
                    Val::List(v) => v.as_slice(),
                    _ => match resp.dict_get("messages") {
                        Some(Val::List(v)) => v.as_slice(),
                        _ => &[],
                    },
                };
                let msgs = list
                    .iter()
                    .map(|m| build_message_obj(m, &self.ctx, false))
                    .collect();
                Ok(Val::List(msgs))
            }
            "get_messages" => {
                let entity = pos
                    .first()
                    .or_else(|| kw_get(&kw, "entity"))
                    .map(extract_entity_id)
                    .unwrap_or(Val::None);
                let mut req = Val::dict(vec![
                    (Val::Str("op".into()), Val::Str("get_messages".into())),
                    (Val::Str("entity".into()), entity),
                ]);
                let ids_arg = kw_get(&kw, "ids");
                let single_id = matches!(ids_arg, Some(Val::Int(_)));
                if let Some(limit) = pos.get(1).or_else(|| kw_get(&kw, "limit")) {
                    req.dict_set("limit".into(), limit.clone());
                }
                if let Some(ids) = ids_arg {
                    req.dict_set("ids".into(), ids.clone());
                }
                let resp = self.rpc(req)?;
                if single_id {
                    if let Some(Val::List(v)) = resp.dict_get("messages") {
                        return Ok(v
                            .first()
                            .map(|m| build_message_obj(m, &self.ctx, false))
                            .unwrap_or(Val::None));
                    }
                    if let Val::List(v) = &resp {
                        return Ok(v
                            .first()
                            .map(|m| build_message_obj(m, &self.ctx, false))
                            .unwrap_or(Val::None));
                    }
                    if resp.dict_get("id").is_some() || resp.dict_get("msg_id").is_some() {
                        return Ok(build_message_obj(&resp, &self.ctx, false));
                    }
                    return Ok(Val::None);
                }
                let list = match &resp {
                    Val::List(v) => v.as_slice(),
                    _ => match resp.dict_get("messages") {
                        Some(Val::List(v)) => v.as_slice(),
                        _ => &[],
                    },
                };
                Ok(Val::List(
                    list.iter()
                        .map(|m| build_message_obj(m, &self.ctx, false))
                        .collect(),
                ))
            }
            "delete_messages" => {
                let entity = pos
                    .first()
                    .or_else(|| kw_get(&kw, "entity"))
                    .map(extract_entity_id)
                    .unwrap_or(Val::None);
                let ids_raw = pos
                    .get(1)
                    .or_else(|| kw_get(&kw, "message_ids"))
                    .or_else(|| kw_get(&kw, "ids"))
                    .cloned()
                    .unwrap_or(Val::List(Vec::new()));
                let ids = normalize_msg_ids(ids_raw);
                let revoke = kw_get(&kw, "revoke").map(Val::truthy).unwrap_or(true);
                self.rpc(Val::dict(vec![
                    (Val::Str("op".into()), Val::Str("delete_messages".into())),
                    (Val::Str("entity".into()), entity),
                    (Val::Str("ids".into()), Val::List(ids)),
                    (Val::Str("revoke".into()), Val::Bool(revoke)),
                ]))?;
                Ok(Val::None)
            }
            "send_message" => {
                let entity = pos
                    .first()
                    .or_else(|| kw_get(&kw, "entity"))
                    .map(extract_entity_id)
                    .unwrap_or(Val::None);
                let text = pos
                    .get(1)
                    .or_else(|| kw_get(&kw, "message"))
                    .or_else(|| kw_get(&kw, "text"))
                    .map(Val::to_str)
                    .unwrap_or_default();
                let mut req = Val::dict(vec![
                    (Val::Str("op".into()), Val::Str("send_message".into())),
                    (Val::Str("entity".into()), entity),
                    (Val::Str("text".into()), Val::Str(text)),
                ]);
                if let Some(reply_to) = kw_get(&kw, "reply_to") {
                    req.dict_set("reply_to".into(), extract_msg_id(reply_to));
                }
                if let Some(file) = kw_get(&kw, "file") {
                    self.attach_file(&mut req, file);
                }
                let resp = self.rpc(req)?;
                self.answered = true;
                Ok(build_message_obj(&resp, &self.ctx, false))
            }
            "send_file" => {
                let entity = pos
                    .first()
                    .or_else(|| kw_get(&kw, "entity"))
                    .map(extract_entity_id)
                    .unwrap_or(Val::None);
                let file = pos
                    .get(1)
                    .or_else(|| kw_get(&kw, "file"))
                    .cloned()
                    .unwrap_or(Val::None);
                let caption = pos
                    .get(2)
                    .or_else(|| kw_get(&kw, "caption"))
                    .map(|v| {
                        if matches!(v, Val::None) {
                            String::new()
                        } else {
                            v.to_str()
                        }
                    })
                    .unwrap_or_default();
                let mut req = Val::dict(vec![
                    (Val::Str("op".into()), Val::Str("send_file".into())),
                    (Val::Str("entity".into()), entity),
                    (Val::Str("caption".into()), Val::Str(caption)),
                ]);
                self.attach_file(&mut req, &file);
                if let Some(reply_to) = kw_get(&kw, "reply_to") {
                    req.dict_set("reply_to".into(), extract_msg_id(reply_to));
                }
                for k in ["force_document", "voice_note", "video_note"] {
                    if let Some(v) = kw_get(&kw, k) {
                        req.dict_set(k.into(), Val::Bool(v.truthy()));
                    }
                }
                let resp = self.rpc(req)?;
                self.answered = true;
                Ok(build_message_obj(&resp, &self.ctx, false))
            }
            "download_media" => {
                let target = pos
                    .first()
                    .and_then(|v| v.dict_get("_is_reply"))
                    .is_some_and(Val::truthy);
                if let Some(mut msg) = pos.first().cloned() {
                    if matches!(&msg, Val::Obj(k, _) if k == "Message") {
                        let rest = pos.into_iter().skip(1).collect();
                        return self.call_message_method(&mut msg, "download_media", rest, kw);
                    }
                }
                let resp = self.rpc(Val::dict(vec![
                    (Val::Str("op".into()), Val::Str("download_media".into())),
                    (
                        Val::Str("target".into()),
                        Val::Str(if target { "reply" } else { "message" }.into()),
                    ),
                ]))?;
                Ok(resp
                    .dict_get("path")
                    .or_else(|| resp.dict_get("token"))
                    .cloned()
                    .unwrap_or(Val::None))
            }
            "get_entity" => {
                let entity = pos
                    .first()
                    .or_else(|| kw_get(&kw, "entity"))
                    .map(extract_entity_id)
                    .unwrap_or(Val::None);
                let resp = self.rpc(Val::dict(vec![
                    (Val::Str("op".into()), Val::Str("get_entity".into())),
                    (Val::Str("entity".into()), entity),
                ]))?;
                let src = resp.dict_get("entity").unwrap_or(&resp);
                let kind = if src.dict_get("title").is_some() {
                    "Chat"
                } else {
                    "User"
                };
                Ok(wrap_entity_obj(kind, src))
            }
            "get_peer_id" => Ok(pos.first().map(extract_entity_id).unwrap_or(Val::Int(0))),
            "conversation" => {
                let entity = pos
                    .first()
                    .or_else(|| kw_get(&kw, "entity"))
                    .map(extract_entity_id)
                    .unwrap_or(Val::None);
                let timeout = kw_get(&kw, "timeout")
                    .or_else(|| pos.get(1))
                    .and_then(|v| v.to_float().ok())
                    .unwrap_or(12.0)
                    .clamp(1.0, 20.0);
                let resp = self.rpc(Val::dict(vec![
                    (Val::Str("op".into()), Val::Str("conv_open".into())),
                    (Val::Str("entity".into()), entity.clone()),
                ]))?;
                let last_id = resp.dict_get("last_id").cloned().unwrap_or(Val::Int(0));
                let resolved = resp.dict_get("entity").cloned().unwrap_or(entity);
                Ok(Val::obj(
                    "Conversation",
                    vec![
                        ("entity", resolved),
                        ("timeout", Val::Float(timeout)),
                        ("last_id", last_id),
                    ],
                ))
            }
            "iter_dialogs" | "get_dialogs" => {
                let limit = pos
                    .first()
                    .or_else(|| kw_get(&kw, "limit"))
                    .and_then(|v| v.to_int().ok())
                    .unwrap_or(100)
                    .clamp(1, 200);
                let resp = self.rpc(Val::dict(vec![
                    (Val::Str("op".into()), Val::Str("iter_dialogs".into())),
                    (Val::Str("limit".into()), Val::Int(limit)),
                ]))?;
                let items = match resp.dict_get("dialogs") {
                    Some(Val::List(v)) => v
                        .iter()
                        .map(|d| {
                            let is_user = d.dict_get("is_user").is_some_and(Val::truthy);
                            let is_group = d.dict_get("is_group").is_some_and(Val::truthy);
                            let is_channel = d.dict_get("is_channel").is_some_and(Val::truthy);
                            let ent = wrap_entity_obj(
                                if is_user {
                                    "User"
                                } else if is_channel {
                                    "Channel"
                                } else {
                                    "Chat"
                                },
                                d,
                            );
                            Val::obj(
                                "Dialog",
                                vec![
                                    ("id", d.dict_get("id").cloned().unwrap_or(Val::Int(0))),
                                    (
                                        "name",
                                        d.dict_get("name")
                                            .cloned()
                                            .unwrap_or(Val::Str(String::new())),
                                    ),
                                    (
                                        "title",
                                        d.dict_get("name")
                                            .cloned()
                                            .unwrap_or(Val::Str(String::new())),
                                    ),
                                    ("is_user", Val::Bool(is_user)),
                                    ("is_group", Val::Bool(is_group)),
                                    ("is_channel", Val::Bool(is_channel)),
                                    ("entity", ent),
                                ],
                            )
                        })
                        .collect(),
                    _ => Vec::new(),
                };
                Ok(Val::List(items))
            }
            "get_participants" | "iter_participants" => {
                let entity = pos
                    .first()
                    .or_else(|| kw_get(&kw, "entity"))
                    .map(extract_entity_id)
                    .unwrap_or(Val::None);
                let limit = pos
                    .get(1)
                    .or_else(|| kw_get(&kw, "limit"))
                    .and_then(|v| v.to_int().ok())
                    .unwrap_or(100)
                    .clamp(1, 200);
                let resp = self.rpc(Val::dict(vec![
                    (Val::Str("op".into()), Val::Str("get_participants".into())),
                    (Val::Str("entity".into()), entity),
                    (Val::Str("limit".into()), Val::Int(limit)),
                ]))?;
                let items = match resp.dict_get("users") {
                    Some(Val::List(v)) => v.iter().map(|u| wrap_entity_obj("User", u)).collect(),
                    _ => Vec::new(),
                };
                Ok(Val::List(items))
            }
            "get_profile_photos" | "iter_profile_photos" => {
                let entity = pos
                    .first()
                    .or_else(|| kw_get(&kw, "entity"))
                    .map(extract_entity_id)
                    .unwrap_or(Val::None);
                let limit = pos
                    .get(1)
                    .or_else(|| kw_get(&kw, "limit"))
                    .and_then(|v| v.to_int().ok())
                    .unwrap_or(20)
                    .clamp(1, 50);
                let resp = self.rpc(Val::dict(vec![
                    (Val::Str("op".into()), Val::Str("get_profile_photos".into())),
                    (Val::Str("entity".into()), entity),
                    (Val::Str("limit".into()), Val::Int(limit)),
                ]))?;
                let items = match resp.dict_get("photos") {
                    Some(Val::List(v)) => v
                        .iter()
                        .map(|p| {
                            Val::obj(
                                "Photo",
                                vec![
                                    ("id", p.dict_get("id").cloned().unwrap_or(Val::Int(0))),
                                    ("entity", p.dict_get("entity").cloned().unwrap_or(Val::None)),
                                    ("index", p.dict_get("index").cloned().unwrap_or(Val::Int(0))),
                                ],
                            )
                        })
                        .collect(),
                    _ => Vec::new(),
                };
                Ok(Val::List(items))
            }
            "download_profile_photo" => {
                let entity = pos
                    .first()
                    .or_else(|| kw_get(&kw, "entity"))
                    .map(extract_entity_id)
                    .unwrap_or(Val::None);
                let file_arg = pos.get(1).or_else(|| kw_get(&kw, "file"));
                let want_bytes = file_arg.is_some_and(|v| {
                    matches!(v, Val::Str(s) if s == "bytes")
                        || matches!(v, Val::Obj(k, _) if k == "FileHandle")
                });
                let resp = self.rpc(Val::dict(vec![
                    (
                        Val::Str("op".into()),
                        Val::Str("download_profile_photo".into()),
                    ),
                    (Val::Str("entity".into()), entity),
                    (Val::Str("as_bytes".into()), Val::Bool(want_bytes)),
                ]))?;
                if resp.dict_get("missing").is_some_and(Val::truthy) {
                    return Ok(Val::None);
                }
                if want_bytes {
                    if let Some(Val::Str(b64)) = resp.dict_get("bytes_b64") {
                        let bytes = base64_decode(b64);
                        if let Some(mut fh) = file_arg.cloned()
                            && matches!(&fh, Val::Obj(k, _) if k == "FileHandle")
                        {
                            self.mem_file_write(&mut fh, &bytes);
                            return Ok(fh);
                        }
                        return Ok(Val::Bytes(bytes));
                    }
                }
                Ok(resp
                    .dict_get("path")
                    .or_else(|| resp.dict_get("token"))
                    .cloned()
                    .unwrap_or(Val::None))
            }
            _ => Err(PyErr::new(
                "AttributeError",
                format!("Client has no method '{name}'"),
            )),
        }
    }

    #[cfg(not(rt_no_db))]
    fn call_db_method(&mut self, name: &str, pos: Vec<Val>, kw: Vec<(String, Val)>) -> PyRes<Val> {
        match name {
            "setdefault" => {
                let (ns, key, default) = match pos.as_slice() {
                    [ns, key, value] => (ns.to_str(), key.to_str(), value.clone()),
                    [ns, ..] => (
                        ns.to_str(),
                        String::new(),
                        pos.get(1).cloned().unwrap_or(Val::None),
                    ),
                    _ => return Err(PyErr::new("TypeError", "setdefault needs a namespace")),
                };
                let response = self.rpc(Val::Dict(vec![
                    ("op".into(), Val::Str("db_get".into())),
                    ("ns".into(), Val::Str(ns.clone())),
                    ("key".into(), Val::Str(key.clone())),
                ]))?;
                if response.dict_get("found").is_some_and(Val::truthy) {
                    Ok(response.dict_get("value").cloned().unwrap_or(Val::None))
                } else {
                    self.db_set(&ns, &key, default.clone())?;
                    Ok(default)
                }
            }
            "get" => {
                let ns = pos.first().map(Val::to_str).unwrap_or_default();
                let key = pos.get(1).map(Val::to_str).unwrap_or_default();
                let default = pos
                    .get(2)
                    .or_else(|| kw_get(&kw, "default"))
                    .cloned()
                    .unwrap_or(Val::None);
                self.db_get(&ns, &key, default)
            }
            "set" => {
                let ns = pos.first().map(Val::to_str).unwrap_or_default();
                let key = pos.get(1).map(Val::to_str).unwrap_or_default();
                let val = pos.get(2).cloned().unwrap_or(Val::None);
                self.db_set(&ns, &key, val)?;
                Ok(Val::None)
            }
            _ => Err(PyErr::new(
                "AttributeError",
                format!("DB has no method '{name}'"),
            )),
        }
    }

    #[cfg(not(rt_no_http))]
    fn call_http_session_method(
        &mut self,
        recv: &Val,
        name: &str,
        pos: Vec<Val>,
        kw: Vec<(String, Val)>,
    ) -> PyRes<Val> {
        match name {
            "__aenter__" | "__enter__" => Ok(recv.clone()),
            "__aexit__" | "__exit__" | "close" => Ok(Val::None),
            "get" | "post" | "put" | "delete" | "patch" | "head" | "request" => {
                let (method, url_idx) = if name == "request" {
                    (
                        pos.first()
                            .map(|v| v.to_str().to_ascii_uppercase())
                            .unwrap_or_else(|| "GET".into()),
                        1usize,
                    )
                } else {
                    (name.to_ascii_uppercase(), 0usize)
                };
                let mut url = pos
                    .get(url_idx)
                    .or_else(|| kw_get(&kw, "url"))
                    .map(Val::to_str)
                    .unwrap_or_default();

                if let Some(params) = kw_get(&kw, "params") {
                    let qs = encode_query_pairs(params);
                    if !qs.is_empty() {
                        if url.contains('?') {
                            url.push('&');
                        } else {
                            url.push('?');
                        }
                        url.push_str(&qs);
                    }
                }

                let mut headers = Val::Dict(Vec::new());
                if let Some(Val::Dict(sh)) = recv.dict_get("headers") {
                    for (k, v) in sh {
                        headers.dict_set(k.clone(), Val::Str(v.to_str()));
                    }
                }
                if let Some(Val::Dict(ch)) = kw_get(&kw, "headers") {
                    for (k, v) in ch {
                        headers.dict_set(k.clone(), Val::Str(v.to_str()));
                    }
                }

                let mut req = Val::dict(vec![
                    (Val::Str("op".into()), Val::Str("http".into())),
                    (Val::Str("method".into()), Val::Str(method)),
                    (Val::Str("url".into()), Val::Str(url)),
                ]);

                let proxy = kw_get(&kw, "proxy").or_else(|| recv.dict_get("proxy"));
                if let Some(p) = proxy
                    && p.truthy()
                {
                    req.dict_set("proxy".into(), Val::Str(p.to_str()));
                }

                let timeout = kw_get(&kw, "timeout").or_else(|| recv.dict_get("timeout"));
                if let Some(t) = timeout {
                    if let Some(total) = t.dict_get("total") {
                        if !matches!(total, Val::None) {
                            req.dict_set("timeout".into(), total.clone());
                        }
                    } else if !matches!(t, Val::None) {
                        req.dict_set("timeout".into(), t.clone());
                    }
                }

                let has_files = matches!(kw_get(&kw, "files"), Some(Val::Dict(f)) if !f.is_empty());
                if let Some(json_val) = kw_get(&kw, "json") {
                    if !matches!(json_val, Val::None) {
                        req.dict_set("body".into(), Val::Str(json_stringify(json_val)));
                        if !has_header_ci(&headers, "content-type") {
                            headers.dict_set(
                                "Content-Type".into(),
                                Val::Str("application/json".into()),
                            );
                        }
                    }
                } else if let Some(data) = kw_get(&kw, "data") {
                    match data {
                        Val::Obj(k, _) if k == "FormData" => {
                            let fields = data
                                .dict_get("fields")
                                .cloned()
                                .unwrap_or_else(|| Val::List(Vec::new()));
                            req.dict_set("multipart".into(), fields);
                        }
                        Val::Dict(pairs) if has_files => {
                            let mut parts = Vec::new();
                            for (k, v) in pairs {
                                parts.push(Val::dict(vec![
                                    (Val::Str("name".into()), Val::Str(k.clone())),
                                    (Val::Str("value".into()), Val::Str(v.to_str())),
                                ]));
                            }
                            req.dict_set("multipart".into(), Val::List(parts));
                        }
                        Val::Dict(_) => {
                            req.dict_set("body".into(), Val::Str(encode_query_pairs(data)));
                            if !has_header_ci(&headers, "content-type") {
                                headers.dict_set(
                                    "Content-Type".into(),
                                    Val::Str("application/x-www-form-urlencoded".into()),
                                );
                            }
                        }
                        Val::Bytes(b) => {
                            req.dict_set("body_b64".into(), Val::Str(base64_encode(b)));
                        }
                        Val::Str(s) => {
                            req.dict_set("body".into(), Val::Str(s.clone()));
                        }
                        Val::None => {}
                        other => {
                            req.dict_set("body".into(), Val::Str(other.to_str()));
                        }
                    }
                }

                if let Some(Val::Dict(files)) = kw_get(&kw, "files") {
                    let mut parts = match req.dict_get("multipart") {
                        Some(Val::List(v)) => v.clone(),
                        _ => Vec::new(),
                    };
                    for (fname, fval) in files {
                        parts.push(requests_file_to_part(fname, fval));
                    }
                    req.dict_set("multipart".into(), Val::List(parts));
                }

                req.dict_set("headers".into(), headers);
                let resp = self.rpc(req)?;
                Ok(build_http_response(&resp))
            }
            _ => Err(PyErr::new(
                "AttributeError",
                format!("HttpSession has no method '{name}'"),
            )),
        }
    }

    #[cfg(not(rt_no_files))]
    fn call_file_handle_method(
        &mut self,
        recv: &mut Val,
        name: &str,
        pos: Vec<Val>,
        kw: Vec<(String, Val)>,
    ) -> PyRes<Val> {
        let _ = kw;
        match name {
            "__enter__" | "__aenter__" => Ok(recv.clone()),
            "__exit__" | "__aexit__" | "close" | "flush" | "seek" => Ok(Val::None),
            "read" | "getvalue" => {
                let mode = recv
                    .dict_get("mode")
                    .map(Val::to_str)
                    .unwrap_or_else(|| "r".into());
                let encoding = recv
                    .dict_get("encoding")
                    .map(Val::to_str)
                    .unwrap_or_else(|| "utf-8".into());
                let size_opt = pos
                    .first()
                    .and_then(|v| v.to_int().ok())
                    .filter(|&n| n >= 0)
                    .map(|n| n as usize);

                let bytes = if let Some(b) = self.mem_file_bytes(recv) {
                    b
                } else {
                    let token = recv
                        .dict_get("token")
                        .or_else(|| recv.dict_get("path"))
                        .cloned()
                        .unwrap_or(Val::Str(String::new()));
                    let resp = self.rpc(Val::dict(vec![
                        (Val::Str("op".into()), Val::Str("read_file".into())),
                        (Val::Str("token".into()), token),
                    ]))?;
                    extract_bytes_from_resp(&resp).unwrap_or_default()
                };

                if mode.contains('b') {
                    let sliced = match size_opt {
                        Some(n) => bytes[..n.min(bytes.len())].to_vec(),
                        None => bytes,
                    };
                    Ok(Val::Bytes(sliced))
                } else {
                    let text = decode_bytes(&bytes, &encoding, "strict")?;
                    let sliced = match size_opt {
                        Some(n) => text.chars().take(n).collect(),
                        None => text,
                    };
                    Ok(Val::Str(sliced))
                }
            }
            "readlines" => {
                let content = self.call_file_handle_method(recv, "read", vec![], vec![])?;
                let s = content.to_str();
                Ok(Val::List(split_lines(&s, true)))
            }
            "write" => {
                let chunk = pos.first().cloned().unwrap_or(Val::Str(String::new()));
                let new_bytes = match &chunk {
                    Val::Bytes(b) => b.clone(),
                    other => other.to_str().into_bytes(),
                };
                let written = new_bytes.len() as i64;
                self.mem_file_write(recv, &new_bytes);
                if let Some(tok) = recv.dict_get("token").cloned() {
                    let _ = self.rpc(Val::dict(vec![
                        (Val::Str("op".into()), Val::Str("write_file".into())),
                        (Val::Str("token".into()), tok),
                        (
                            Val::Str("bytes_b64".into()),
                            Val::Str(base64_encode(&new_bytes)),
                        ),
                    ]));
                }
                Ok(Val::Int(written))
            }
            _ => Err(PyErr::new(
                "AttributeError",
                format!("FileHandle has no method '{name}'"),
            )),
        }
    }

    #[cfg(not(rt_no_regex))]
    fn call_regex_method(
        &mut self,
        recv: &Val,
        name: &str,
        pos: Vec<Val>,
        kw: Vec<(String, Val)>,
    ) -> PyRes<Val> {
        let pattern = recv
            .dict_get("pattern")
            .map(Val::to_str)
            .unwrap_or_default();
        let flags = recv
            .dict_get("flags")
            .and_then(|v| v.to_int().ok())
            .unwrap_or(0);
        match name {
            "match" | "search" | "fullmatch" => {
                let text = pos.first().map(Val::to_str).unwrap_or_default();
                self.run_regex_match(name, &pattern, flags, &text)
            }
            "finditer" => {
                let text = pos.first().map(Val::to_str).unwrap_or_default();
                self.run_regex_finditer(&pattern, flags, &text)
            }
            "sub" => {
                let repl = pos.first().map(Val::to_str).unwrap_or_default();
                let text = pos.get(1).map(Val::to_str).unwrap_or_default();
                let count = pos
                    .get(2)
                    .or_else(|| kw_get(&kw, "count"))
                    .and_then(|v| v.to_int().ok())
                    .unwrap_or(0);
                self.run_regex_sub(&pattern, flags, &repl, &text, count)
            }
            "findall" => {
                let text = pos.first().map(Val::to_str).unwrap_or_default();
                self.run_regex_findall(&pattern, flags, &text)
            }
            "split" => {
                let text = pos.first().map(Val::to_str).unwrap_or_default();
                let maxsplit = pos
                    .get(1)
                    .or_else(|| kw_get(&kw, "maxsplit"))
                    .and_then(|v| v.to_int().ok())
                    .unwrap_or(0);
                self.run_regex_split(&pattern, flags, &text, maxsplit)
            }
            _ => Err(PyErr::new(
                "AttributeError",
                format!("Regex has no method '{name}'"),
            )),
        }
    }

    #[cfg(not(rt_no_genai))]
    fn genai_encode_contents(&mut self, contents: &Val) -> PyRes<Val> {
        let items = match contents {
            Val::List(v) => v.clone(),
            other => vec![other.clone()],
        };
        let mut out = Vec::with_capacity(items.len());
        for item in items {
            match item {
                Val::Str(s) => out.push(Val::Str(s)),
                Val::Obj(ref k, _) if k == "PilImage" => {
                    let id = item.get_attr("_id")?;
                    let saved = self.rpc(Val::dict(vec![
                        (Val::Str("op".into()), Val::Str("image".into())),
                        (Val::Str("action".into()), Val::Str("save".into())),
                        (Val::Str("id".into()), id),
                        (Val::Str("format".into()), Val::Str("PNG".into())),
                    ]))?;
                    if let Some(b64) = saved.dict_get("bytes_b64") {
                        out.push(Val::dict(vec![(
                            Val::Str("inline_data".into()),
                            Val::dict(vec![
                                (Val::Str("mime_type".into()), Val::Str("image/png".into())),
                                (Val::Str("data_b64".into()), b64.clone()),
                            ]),
                        )]));
                    }
                }
                Val::Obj(ref k, _) if k == "GenaiPart" => {
                    if let Some(t) = item.dict_get("text") {
                        out.push(Val::dict(vec![(Val::Str("text".into()), t.clone())]));
                    } else if let Some(blob) = item.dict_get("inline_data") {
                        let mime = blob
                            .dict_get("mime_type")
                            .map(Val::to_str)
                            .unwrap_or_else(|| "image/png".into());
                        let b64 = blob
                            .dict_get("data_b64")
                            .map(Val::to_str)
                            .or_else(|| match blob.dict_get("data") {
                                Some(Val::Bytes(b)) => Some(base64_encode(b)),
                                _ => None,
                            })
                            .unwrap_or_default();
                        out.push(Val::dict(vec![(
                            Val::Str("inline_data".into()),
                            Val::dict(vec![
                                (Val::Str("mime_type".into()), Val::Str(mime)),
                                (Val::Str("data_b64".into()), Val::Str(b64)),
                            ]),
                        )]));
                    }
                }
                Val::Dict(_) | Val::Obj(_, _) => {
                    if let Some(Val::List(parts)) = item.dict_get("parts") {
                        let mut enc_parts = Vec::with_capacity(parts.len());
                        for p in parts {
                            if let Val::List(mut single) = self.genai_encode_contents(p)? {
                                enc_parts.append(&mut single);
                            }
                        }
                        let role = item
                            .dict_get("role")
                            .map(Val::to_str)
                            .unwrap_or_else(|| "user".into());
                        out.push(Val::dict(vec![
                            (Val::Str("role".into()), Val::Str(role)),
                            (Val::Str("parts".into()), Val::List(enc_parts)),
                        ]));
                    } else if let Some(Val::Bytes(b)) = item.dict_get("data") {
                        let mime = item
                            .dict_get("mime_type")
                            .map(Val::to_str)
                            .unwrap_or_else(|| "image/png".into());
                        out.push(Val::dict(vec![(
                            Val::Str("inline_data".into()),
                            Val::dict(vec![
                                (Val::Str("mime_type".into()), Val::Str(mime)),
                                (Val::Str("data_b64".into()), Val::Str(base64_encode(b))),
                            ]),
                        )]));
                    } else {
                        out.push(item);
                    }
                }
                other => out.push(Val::Str(other.to_str())),
            }
        }
        Ok(Val::List(out))
    }

    #[cfg(not(rt_no_genai))]
    fn genai_list_models(&mut self, api_key: &str, proxy: Option<&Val>) -> PyRes<Val> {
        let mut req = Val::dict(vec![
            (Val::Str("op".into()), Val::Str("genai".into())),
            (Val::Str("action".into()), Val::Str("list_models".into())),
            (Val::Str("api_key".into()), Val::Str(api_key.to_owned())),
        ]);
        if let Some(p) = proxy
            && p.truthy()
        {
            req.dict_set("proxy".into(), Val::Str(p.to_str()));
        }
        let resp = self.rpc(req)?;
        let models = match resp.dict_get("models") {
            Some(Val::List(list)) => list
                .iter()
                .map(|m| {
                    Val::obj(
                        "GenaiModelInfo",
                        vec![
                            (
                                "name",
                                m.dict_get("name")
                                    .cloned()
                                    .unwrap_or(Val::Str(String::new())),
                            ),
                            (
                                "display_name",
                                m.dict_get("display_name")
                                    .cloned()
                                    .unwrap_or(Val::Str(String::new())),
                            ),
                            (
                                "supported_generation_methods",
                                m.dict_get("supported_generation_methods")
                                    .cloned()
                                    .unwrap_or_else(|| Val::List(Vec::new())),
                            ),
                        ],
                    )
                })
                .collect(),
            _ => Vec::new(),
        };
        Ok(Val::List(models))
    }

    #[cfg(not(rt_no_genai))]
    fn call_genai_models_method(
        &mut self,
        recv: &Val,
        name: &str,
        pos: Vec<Val>,
        kw: Vec<(String, Val)>,
    ) -> PyRes<Val> {
        let api_key = recv
            .dict_get("api_key")
            .map(Val::to_str)
            .unwrap_or_default();
        let proxy = recv.dict_get("proxy");
        match name {
            "generate_content" => {
                let model = kw_get(&kw, "model")
                    .or_else(|| pos.first())
                    .map(Val::to_str)
                    .unwrap_or_else(|| "gemini-2.0-flash".into());
                let raw_contents = kw_get(&kw, "contents")
                    .or_else(|| pos.get(1))
                    .cloned()
                    .unwrap_or(Val::Str(String::new()));
                let contents = self.genai_encode_contents(&raw_contents)?;
                let mut req = Val::dict(vec![
                    (Val::Str("op".into()), Val::Str("genai".into())),
                    (
                        Val::Str("action".into()),
                        Val::Str("generate_content".into()),
                    ),
                    (Val::Str("api_key".into()), Val::Str(api_key)),
                    (Val::Str("model".into()), Val::Str(model)),
                    (Val::Str("contents".into()), contents),
                ]);
                if let Some(cfg) = kw_get(&kw, "config").or_else(|| pos.get(2))
                    && !matches!(cfg, Val::None)
                {
                    if let Some(sys) = cfg.dict_get("system_instruction") {
                        req.dict_set("system_instruction".into(), sys.clone());
                    }
                    if let Some(safety) = cfg.dict_get("safety_settings") {
                        req.dict_set("safety_settings".into(), safety.clone());
                    }
                    if let Some(tools) = cfg.dict_get("tools") {
                        req.dict_set("tools".into(), tools.clone());
                    }
                    req.dict_set("config".into(), cfg.clone());
                }
                if let Some(p) = proxy
                    && p.truthy()
                {
                    req.dict_set("proxy".into(), Val::Str(p.to_str()));
                }
                let resp = self.rpc(req)?;
                Ok(genai_wrap_response(&resp))
            }
            "generate_images" => {
                let model = kw_get(&kw, "model")
                    .or_else(|| pos.first())
                    .map(Val::to_str)
                    .unwrap_or_else(|| "imagen-3.0-generate-002".into());
                let prompt = kw_get(&kw, "prompt")
                    .or_else(|| pos.get(1))
                    .map(Val::to_str)
                    .unwrap_or_default();
                let mut req = Val::dict(vec![
                    (Val::Str("op".into()), Val::Str("genai".into())),
                    (
                        Val::Str("action".into()),
                        Val::Str("generate_images".into()),
                    ),
                    (Val::Str("api_key".into()), Val::Str(api_key)),
                    (Val::Str("model".into()), Val::Str(model)),
                    (Val::Str("prompt".into()), Val::Str(prompt)),
                ]);
                if let Some(cfg) = kw_get(&kw, "config").or_else(|| pos.get(2))
                    && !matches!(cfg, Val::None)
                {
                    req.dict_set("config".into(), cfg.clone());
                }
                if let Some(p) = proxy
                    && p.truthy()
                {
                    req.dict_set("proxy".into(), Val::Str(p.to_str()));
                }
                let resp = self.rpc(req)?;
                let imgs = match resp.dict_get("generated_images") {
                    Some(Val::List(list)) => list
                        .iter()
                        .map(|gi| {
                            let img_obj = gi.dict_get("image").unwrap_or(gi);
                            let bytes = img_obj
                                .dict_get("image_bytes_b64")
                                .map(|v| base64_decode(&v.to_str()))
                                .unwrap_or_default();
                            let mime = img_obj
                                .dict_get("mime_type")
                                .cloned()
                                .unwrap_or_else(|| Val::Str("image/png".into()));
                            Val::obj(
                                "GeneratedImage",
                                vec![(
                                    "image",
                                    Val::obj(
                                        "GenaiImage",
                                        vec![
                                            ("image_bytes", Val::Bytes(bytes)),
                                            ("mime_type", mime),
                                        ],
                                    ),
                                )],
                            )
                        })
                        .collect(),
                    _ => Vec::new(),
                };
                Ok(Val::obj(
                    "GenerateImagesResponse",
                    vec![("generated_images", Val::List(imgs))],
                ))
            }
            "list" => self.genai_list_models(&api_key, proxy),
            _ => Err(PyErr::new(
                "AttributeError",
                format!("GenaiModels has no method '{name}'"),
            )),
        }
    }

    #[cfg(not(rt_no_genai))]
    fn call_legacy_gemini_method(
        &mut self,
        recv: &Val,
        name: &str,
        pos: Vec<Val>,
        kw: Vec<(String, Val)>,
    ) -> PyRes<Val> {
        let model = recv
            .dict_get("model")
            .map(Val::to_str)
            .unwrap_or_else(|| "gemini-2.0-flash".into());
        match name {
            "generate_content" | "generate_content_async" => {
                let api_key = self.get_global("__genai_api_key").to_str();
                let raw = pos
                    .first()
                    .or_else(|| kw_get(&kw, "contents"))
                    .cloned()
                    .unwrap_or(Val::Str(String::new()));
                let contents = self.genai_encode_contents(&raw)?;
                let mut req = Val::dict(vec![
                    (Val::Str("op".into()), Val::Str("genai".into())),
                    (
                        Val::Str("action".into()),
                        Val::Str("generate_content".into()),
                    ),
                    (Val::Str("api_key".into()), Val::Str(api_key)),
                    (Val::Str("model".into()), Val::Str(model)),
                    (Val::Str("contents".into()), contents),
                ]);
                for k in ["system_instruction", "generation_config", "safety_settings"] {
                    if let Some(v) = kw_get(&kw, k).or_else(|| recv.dict_get(k))
                        && !matches!(v, Val::None)
                    {
                        req.dict_set(k.into(), v.clone());
                    }
                }
                let resp = self.rpc(req)?;
                Ok(genai_wrap_response(&resp))
            }
            "start_chat" => {
                let history = kw_get(&kw, "history")
                    .or_else(|| pos.first())
                    .cloned()
                    .unwrap_or_else(|| Val::List(Vec::new()));
                Ok(Val::obj(
                    "GeminiChat",
                    vec![
                        ("model", Val::Str(model)),
                        ("history", history),
                        (
                            "system_instruction",
                            recv.dict_get("system_instruction")
                                .cloned()
                                .unwrap_or(Val::None),
                        ),
                        (
                            "generation_config",
                            recv.dict_get("generation_config")
                                .cloned()
                                .unwrap_or(Val::None),
                        ),
                    ],
                ))
            }
            _ => Err(PyErr::new(
                "AttributeError",
                format!("GenerativeModel has no method '{name}'"),
            )),
        }
    }

    #[cfg(not(rt_no_genai))]
    fn call_gemini_chat_method(
        &mut self,
        recv: &mut Val,
        name: &str,
        pos: Vec<Val>,
        kw: Vec<(String, Val)>,
    ) -> PyRes<Val> {
        if !matches!(name, "send_message" | "send_message_async") {
            return Err(PyErr::new(
                "AttributeError",
                format!("GeminiChat has no method '{name}'"),
            ));
        }
        let msg = pos
            .first()
            .or_else(|| kw_get(&kw, "content"))
            .cloned()
            .unwrap_or(Val::Str(String::new()));
        let mut history = match recv.dict_get("history") {
            Some(Val::List(v)) => v.clone(),
            _ => Vec::new(),
        };
        let encoded_msg = self.genai_encode_contents(&msg)?;
        let parts = match encoded_msg {
            Val::List(v) => v,
            other => vec![other],
        };
        history.push(Val::dict(vec![
            (Val::Str("role".into()), Val::Str("user".into())),
            (Val::Str("parts".into()), Val::List(parts)),
        ]));
        let api_key = self.get_global("__genai_api_key").to_str();
        let model = recv
            .dict_get("model")
            .map(Val::to_str)
            .unwrap_or_else(|| "gemini-2.0-flash".into());
        let mut req = Val::dict(vec![
            (Val::Str("op".into()), Val::Str("genai".into())),
            (
                Val::Str("action".into()),
                Val::Str("generate_content".into()),
            ),
            (Val::Str("api_key".into()), Val::Str(api_key)),
            (Val::Str("model".into()), Val::Str(model)),
            (Val::Str("contents".into()), Val::List(history.clone())),
        ]);
        for k in ["system_instruction", "generation_config"] {
            if let Some(v) = recv.dict_get(k)
                && !matches!(v, Val::None)
            {
                req.dict_set(k.into(), v.clone());
            }
        }
        let resp = self.rpc(req)?;
        let wrapped = genai_wrap_response(&resp);
        let reply_text = wrapped
            .dict_get("text")
            .map(Val::to_str)
            .unwrap_or_default();
        history.push(Val::dict(vec![
            (Val::Str("role".into()), Val::Str("model".into())),
            (
                Val::Str("parts".into()),
                Val::List(vec![Val::dict(vec![(
                    Val::Str("text".into()),
                    Val::Str(reply_text),
                )])]),
            ),
        ]));
        recv.set_attr("history", Val::List(history));
        Ok(wrapped)
    }

    #[cfg(not(rt_no_crypto))]
    fn call_fernet_method(
        &mut self,
        recv: &Val,
        name: &str,
        pos: Vec<Val>,
        kw: Vec<(String, Val)>,
    ) -> PyRes<Val> {
        let key = recv.dict_get("key").map(Val::to_str).unwrap_or_default();
        match name {
            "encrypt" => {
                let raw = match pos.first() {
                    Some(Val::Bytes(b)) => b.clone(),
                    Some(Val::Str(s)) => s.as_bytes().to_vec(),
                    _ => return Err(PyErr::new("TypeError", "encrypt() expects bytes")),
                };
                let resp = self.rpc(Val::dict(vec![
                    (Val::Str("op".into()), Val::Str("crypto".into())),
                    (Val::Str("action".into()), Val::Str("fernet_encrypt".into())),
                    (Val::Str("key".into()), Val::Str(key)),
                    (Val::Str("data_b64".into()), Val::Str(base64_encode(&raw))),
                ]))?;
                Ok(Val::Bytes(
                    resp.dict_get("token")
                        .map(Val::to_str)
                        .unwrap_or_default()
                        .into_bytes(),
                ))
            }
            "decrypt" => {
                let token = match pos.first() {
                    Some(Val::Bytes(b)) => String::from_utf8_lossy(b).into_owned(),
                    Some(Val::Str(s)) => s.clone(),
                    _ => return Err(PyErr::new("TypeError", "decrypt() expects bytes or str")),
                };
                let mut req = Val::dict(vec![
                    (Val::Str("op".into()), Val::Str("crypto".into())),
                    (Val::Str("action".into()), Val::Str("fernet_decrypt".into())),
                    (Val::Str("key".into()), Val::Str(key)),
                    (Val::Str("token".into()), Val::Str(token)),
                ]);
                if let Some(ttl) = pos.get(1).or_else(|| kw_get(&kw, "ttl"))
                    && !matches!(ttl, Val::None)
                {
                    req.dict_set("ttl".into(), ttl.clone());
                }
                let resp = self.rpc(req).map_err(|e| {
                    if e.msg.contains("InvalidToken") {
                        PyErr::new("InvalidToken", e.msg)
                    } else {
                        e
                    }
                })?;
                let bytes = resp
                    .dict_get("data_b64")
                    .map(|v| base64_decode(&v.to_str()))
                    .unwrap_or_default();
                Ok(Val::Bytes(bytes))
            }
            _ => Err(PyErr::new(
                "AttributeError",
                format!("Fernet has no method '{name}'"),
            )),
        }
    }

    #[cfg(not(rt_no_crypto))]
    fn call_ed25519_private_method(
        &mut self,
        recv: &Val,
        name: &str,
        pos: Vec<Val>,
        kw: Vec<(String, Val)>,
    ) -> PyRes<Val> {
        let priv_b64 = recv
            .dict_get("private_b64")
            .map(Val::to_str)
            .unwrap_or_default();
        let pub_b64 = recv
            .dict_get("public_b64")
            .map(Val::to_str)
            .unwrap_or_default();
        match name {
            "public_key" => Ok(Val::obj(
                "Ed25519PublicKey",
                vec![("public_b64", Val::Str(pub_b64))],
            )),
            "sign" => {
                let raw = match pos.first() {
                    Some(Val::Bytes(b)) => b.clone(),
                    Some(Val::Str(s)) => s.as_bytes().to_vec(),
                    _ => return Err(PyErr::new("TypeError", "sign() expects bytes")),
                };
                let resp = self.rpc(Val::dict(vec![
                    (Val::Str("op".into()), Val::Str("crypto".into())),
                    (Val::Str("action".into()), Val::Str("ed25519_sign".into())),
                    (Val::Str("private_b64".into()), Val::Str(priv_b64)),
                    (Val::Str("data_b64".into()), Val::Str(base64_encode(&raw))),
                ]))?;
                let sig = resp
                    .dict_get("sig_b64")
                    .map(|v| base64_decode(&v.to_str()))
                    .unwrap_or_default();
                Ok(Val::Bytes(sig))
            }
            "private_bytes" => {
                let encoding = pos
                    .first()
                    .or_else(|| kw_get(&kw, "encoding"))
                    .map(Val::to_str)
                    .unwrap_or_else(|| "Raw".into());
                let format = pos
                    .get(1)
                    .or_else(|| kw_get(&kw, "format"))
                    .map(Val::to_str)
                    .unwrap_or_else(|| "Raw".into());
                let resp = self.rpc(Val::dict(vec![
                    (Val::Str("op".into()), Val::Str("crypto".into())),
                    (Val::Str("action".into()), Val::Str("ed25519_export".into())),
                    (Val::Str("kind".into()), Val::Str("private".into())),
                    (Val::Str("key_b64".into()), Val::Str(priv_b64)),
                    (Val::Str("encoding".into()), Val::Str(encoding)),
                    (Val::Str("format".into()), Val::Str(format)),
                ]))?;
                let out = resp
                    .dict_get("bytes_b64")
                    .map(|v| base64_decode(&v.to_str()))
                    .unwrap_or_default();
                Ok(Val::Bytes(out))
            }
            _ => Err(PyErr::new(
                "AttributeError",
                format!("Ed25519PrivateKey has no method '{name}'"),
            )),
        }
    }

    #[cfg(not(rt_no_crypto))]
    fn call_ed25519_public_method(
        &mut self,
        recv: &Val,
        name: &str,
        pos: Vec<Val>,
        kw: Vec<(String, Val)>,
    ) -> PyRes<Val> {
        let pub_b64 = recv
            .dict_get("public_b64")
            .map(Val::to_str)
            .unwrap_or_default();
        match name {
            "verify" => {
                let sig = match pos.first() {
                    Some(Val::Bytes(b)) => b.clone(),
                    Some(Val::Str(s)) => s.as_bytes().to_vec(),
                    _ => return Err(PyErr::new("TypeError", "verify() expects signature bytes")),
                };
                let data = match pos.get(1) {
                    Some(Val::Bytes(b)) => b.clone(),
                    Some(Val::Str(s)) => s.as_bytes().to_vec(),
                    _ => return Err(PyErr::new("TypeError", "verify() expects data bytes")),
                };
                self.rpc(Val::dict(vec![
                    (Val::Str("op".into()), Val::Str("crypto".into())),
                    (Val::Str("action".into()), Val::Str("ed25519_verify".into())),
                    (Val::Str("public_b64".into()), Val::Str(pub_b64)),
                    (Val::Str("sig_b64".into()), Val::Str(base64_encode(&sig))),
                    (Val::Str("data_b64".into()), Val::Str(base64_encode(&data))),
                ]))
                .map_err(|e| {
                    if e.msg.contains("InvalidSignature") {
                        PyErr::new("InvalidSignature", e.msg)
                    } else {
                        e
                    }
                })?;
                Ok(Val::None)
            }
            "public_bytes" => {
                let encoding = pos
                    .first()
                    .or_else(|| kw_get(&kw, "encoding"))
                    .map(Val::to_str)
                    .unwrap_or_else(|| "Raw".into());
                let format = pos
                    .get(1)
                    .or_else(|| kw_get(&kw, "format"))
                    .map(Val::to_str)
                    .unwrap_or_else(|| "Raw".into());
                let resp = self.rpc(Val::dict(vec![
                    (Val::Str("op".into()), Val::Str("crypto".into())),
                    (Val::Str("action".into()), Val::Str("ed25519_export".into())),
                    (Val::Str("kind".into()), Val::Str("public".into())),
                    (Val::Str("key_b64".into()), Val::Str(pub_b64)),
                    (Val::Str("encoding".into()), Val::Str(encoding)),
                    (Val::Str("format".into()), Val::Str(format)),
                ]))?;
                let out = resp
                    .dict_get("bytes_b64")
                    .map(|v| base64_decode(&v.to_str()))
                    .unwrap_or_default();
                Ok(Val::Bytes(out))
            }
            _ => Err(PyErr::new(
                "AttributeError",
                format!("Ed25519PublicKey has no method '{name}'"),
            )),
        }
    }

    #[cfg(not(rt_no_sqlite))]
    fn sqlite_pack_param(v: &Val) -> Val {
        match v {
            Val::Bytes(b) => Val::dict(vec![(
                Val::Str("_bytes_b64".into()),
                Val::Str(base64_encode(b)),
            )]),
            Val::List(items) => Val::List(items.iter().map(Self::sqlite_pack_param).collect()),
            Val::Dict(entries) => Val::Dict(
                entries
                    .iter()
                    .map(|(k, val)| (k.clone(), Self::sqlite_pack_param(val)))
                    .collect(),
            ),
            other => other.clone(),
        }
    }

    #[cfg(not(rt_no_sqlite))]
    fn sqlite_unpack_cell(v: &Val) -> Val {
        if let Some(Val::Str(b64)) = v.dict_get("_bytes_b64") {
            return Val::Bytes(base64_decode(b64));
        }
        v.clone()
    }

    #[cfg(not(rt_no_sqlite))]
    fn sqlite_run_execute(&mut self, conn_id: Val, row_factory: Val, pos: Vec<Val>) -> PyRes<Val> {
        let sql = pos
            .first()
            .map(Val::to_str)
            .ok_or_else(|| PyErr::new("TypeError", "execute() missing SQL"))?;
        let mut req = Val::dict(vec![
            (Val::Str("op".into()), Val::Str("sqlite".into())),
            (Val::Str("action".into()), Val::Str("execute".into())),
            (Val::Str("id".into()), conn_id.clone()),
            (Val::Str("sql".into()), Val::Str(sql)),
        ]);
        if let Some(params) = pos.get(1)
            && !matches!(params, Val::None)
        {
            req.dict_set("params".into(), Self::sqlite_pack_param(params));
        }
        let resp = self.rpc(req)?;
        let cols: Vec<String> = match resp.dict_get("columns") {
            Some(Val::List(c)) => c.iter().map(Val::to_str).collect(),
            _ => Vec::new(),
        };
        let use_row = matches!(&row_factory, Val::Str(s) if s == "sqlite3.Row");
        let rows: Vec<Val> = match resp.dict_get("rows") {
            Some(Val::List(raw_rows)) => raw_rows
                .iter()
                .map(|r| match r {
                    Val::List(cells) => {
                        let unpacked: Vec<Val> =
                            cells.iter().map(Self::sqlite_unpack_cell).collect();
                        if use_row && !cols.is_empty() {
                            let pairs: Vec<(String, Val)> =
                                cols.iter().cloned().zip(unpacked).collect();
                            Val::Obj("SqliteRow".into(), pairs.into())
                        } else {
                            Val::List(unpacked)
                        }
                    }
                    other => other.clone(),
                })
                .collect(),
            _ => Vec::new(),
        };
        let desc = Val::List(
            cols.iter()
                .map(|c| {
                    Val::List(vec![
                        Val::Str(c.clone()),
                        Val::None,
                        Val::None,
                        Val::None,
                        Val::None,
                        Val::None,
                        Val::None,
                    ])
                })
                .collect(),
        );
        Ok(Val::obj(
            "SqliteCursor",
            vec![
                ("_id", conn_id),
                ("row_factory", row_factory),
                ("rows", Val::List(rows)),
                ("pos", Val::Int(0)),
                ("description", desc),
                (
                    "rowcount",
                    resp.dict_get("rowcount").cloned().unwrap_or(Val::Int(-1)),
                ),
                (
                    "lastrowid",
                    resp.dict_get("lastrowid").cloned().unwrap_or(Val::Int(0)),
                ),
            ],
        ))
    }

    #[cfg(not(rt_no_sqlite))]
    fn call_sqlite_conn_method(
        &mut self,
        recv: &mut Val,
        name: &str,
        pos: Vec<Val>,
        kw: Vec<(String, Val)>,
    ) -> PyRes<Val> {
        let _ = kw;
        let id = recv.get_attr("_id")?;
        let rf = recv.dict_get("row_factory").cloned().unwrap_or(Val::None);
        match name {
            "__enter__" | "__aenter__" => Ok(recv.clone()),
            "__aexit__" => self.call_sqlite_conn_method(recv, "close", vec![], vec![]),
            "execute_fetchall" => self.sqlite_run_execute(id, rf, pos)?.get_attr("rows"),
            "__exit__" => {
                let _ = self.rpc(Val::dict(vec![
                    (Val::Str("op".into()), Val::Str("sqlite".into())),
                    (Val::Str("action".into()), Val::Str("commit".into())),
                    (Val::Str("id".into()), id),
                ]));
                Ok(Val::None)
            }
            "cursor" => Ok(Val::obj(
                "SqliteCursor",
                vec![
                    ("_id", id),
                    ("row_factory", rf),
                    ("rows", Val::List(Vec::new())),
                    ("pos", Val::Int(0)),
                    ("description", Val::None),
                    ("rowcount", Val::Int(-1)),
                    ("lastrowid", Val::Int(0)),
                ],
            )),
            "execute" => self.sqlite_run_execute(id, rf, pos),
            "executemany" => {
                let sql = pos
                    .first()
                    .map(Val::to_str)
                    .ok_or_else(|| PyErr::new("TypeError", "executemany() missing SQL"))?;
                let params_list = pos
                    .get(1)
                    .map(Self::sqlite_pack_param)
                    .unwrap_or_else(|| Val::List(Vec::new()));
                let resp = self.rpc(Val::dict(vec![
                    (Val::Str("op".into()), Val::Str("sqlite".into())),
                    (Val::Str("action".into()), Val::Str("executemany".into())),
                    (Val::Str("id".into()), id.clone()),
                    (Val::Str("sql".into()), Val::Str(sql)),
                    (Val::Str("params_list".into()), params_list),
                ]))?;
                Ok(Val::obj(
                    "SqliteCursor",
                    vec![
                        ("_id", id),
                        ("row_factory", rf),
                        ("rows", Val::List(Vec::new())),
                        ("pos", Val::Int(0)),
                        ("description", Val::None),
                        (
                            "rowcount",
                            resp.dict_get("rowcount").cloned().unwrap_or(Val::Int(0)),
                        ),
                        ("lastrowid", Val::Int(0)),
                    ],
                ))
            }
            "executescript" => {
                let script = pos
                    .first()
                    .map(Val::to_str)
                    .ok_or_else(|| PyErr::new("TypeError", "executescript() missing SQL"))?;
                self.rpc(Val::dict(vec![
                    (Val::Str("op".into()), Val::Str("sqlite".into())),
                    (Val::Str("action".into()), Val::Str("executescript".into())),
                    (Val::Str("id".into()), id.clone()),
                    (Val::Str("script".into()), Val::Str(script)),
                ]))?;
                Ok(Val::obj(
                    "SqliteCursor",
                    vec![
                        ("_id", id),
                        ("row_factory", rf),
                        ("rows", Val::List(Vec::new())),
                        ("pos", Val::Int(0)),
                        ("description", Val::None),
                        ("rowcount", Val::Int(-1)),
                        ("lastrowid", Val::Int(0)),
                    ],
                ))
            }
            "commit" | "rollback" | "close" => {
                self.rpc(Val::dict(vec![
                    (Val::Str("op".into()), Val::Str("sqlite".into())),
                    (Val::Str("action".into()), Val::Str(name.into())),
                    (Val::Str("id".into()), id),
                ]))?;
                Ok(Val::None)
            }
            _ => Err(PyErr::new(
                "AttributeError",
                format!("Connection has no method '{name}'"),
            )),
        }
    }

    #[cfg(not(rt_no_sqlite))]
    fn call_sqlite_cursor_method(
        &mut self,
        recv: &mut Val,
        name: &str,
        pos: Vec<Val>,
        kw: Vec<(String, Val)>,
    ) -> PyRes<Val> {
        let _ = kw;
        let id = recv.get_attr("_id")?;
        let rf = recv.dict_get("row_factory").cloned().unwrap_or(Val::None);
        match name {
            "__aenter__" => Ok(recv.clone()),
            "__aexit__" => Ok(Val::None),
            "execute" => {
                let cur = self.sqlite_run_execute(id, rf, pos)?;
                for k in ["rows", "pos", "description", "rowcount", "lastrowid"] {
                    if let Ok(v) = cur.get_attr(k) {
                        recv.set_attr(k, v);
                    }
                }
                Ok(recv.clone())
            }
            "executemany" => {
                let sql = pos
                    .first()
                    .map(Val::to_str)
                    .ok_or_else(|| PyErr::new("TypeError", "executemany() missing SQL"))?;
                let params_list = pos
                    .get(1)
                    .map(Self::sqlite_pack_param)
                    .unwrap_or_else(|| Val::List(Vec::new()));
                let resp = self.rpc(Val::dict(vec![
                    (Val::Str("op".into()), Val::Str("sqlite".into())),
                    (Val::Str("action".into()), Val::Str("executemany".into())),
                    (Val::Str("id".into()), id),
                    (Val::Str("sql".into()), Val::Str(sql)),
                    (Val::Str("params_list".into()), params_list),
                ]))?;
                recv.set_attr("rows", Val::List(Vec::new()));
                recv.set_attr("pos", Val::Int(0));
                recv.set_attr(
                    "rowcount",
                    resp.dict_get("rowcount").cloned().unwrap_or(Val::Int(0)),
                );
                Ok(recv.clone())
            }
            "fetchone" => {
                let cur_pos = recv
                    .dict_get("pos")
                    .and_then(|v| v.to_int().ok())
                    .unwrap_or(0) as usize;
                let item = match recv.dict_get("rows") {
                    Some(Val::List(rows)) => rows.get(cur_pos).cloned(),
                    _ => None,
                };
                if let Some(v) = item {
                    recv.set_attr("pos", Val::Int((cur_pos + 1) as i64));
                    Ok(v)
                } else {
                    Ok(Val::None)
                }
            }
            "fetchall" => {
                let cur_pos = recv
                    .dict_get("pos")
                    .and_then(|v| v.to_int().ok())
                    .unwrap_or(0) as usize;
                let rest = match recv.dict_get("rows") {
                    Some(Val::List(rows)) if cur_pos < rows.len() => rows[cur_pos..].to_vec(),
                    _ => Vec::new(),
                };
                let total = match recv.dict_get("rows") {
                    Some(Val::List(rows)) => rows.len(),
                    _ => 0,
                };
                recv.set_attr("pos", Val::Int(total as i64));
                Ok(Val::List(rest))
            }
            "fetchmany" => {
                let cur_pos = recv
                    .dict_get("pos")
                    .and_then(|v| v.to_int().ok())
                    .unwrap_or(0) as usize;
                let count = pos
                    .first()
                    .and_then(|v| v.to_int().ok())
                    .unwrap_or(1)
                    .max(0) as usize;
                let (slice, next_pos) = match recv.dict_get("rows") {
                    Some(Val::List(rows)) if cur_pos < rows.len() => {
                        let end = (cur_pos + count).min(rows.len());
                        (rows[cur_pos..end].to_vec(), end)
                    }
                    _ => (Vec::new(), cur_pos),
                };
                recv.set_attr("pos", Val::Int(next_pos as i64));
                Ok(Val::List(slice))
            }
            "close" => Ok(Val::None),
            _ => Err(PyErr::new(
                "AttributeError",
                format!("Cursor has no method '{name}'"),
            )),
        }
    }

    #[cfg(not(rt_no_regex))]
    fn call_urlextract_method(
        &mut self,
        name: &str,
        pos: Vec<Val>,
        kw: Vec<(String, Val)>,
    ) -> PyRes<Val> {
        let _ = kw;
        const URL_PAT: &str = r#"https?://[^\s<>"'\)\]]+|(?:[a-zA-Z0-9-]+\.)+(?:com|org|net|ru|io|me|gg|dev|app|xyz|info|co|ai|tv|cc|su|ua|by|kz|de|uk|fr|jp|cn|bot|pro|site|online|store|shop|club|top|tech|cloud|link|click|live)(?:/[^\s<>"'\)\]]*)?"#;
        match name {
            "find_urls" | "gen_urls" => {
                let text = pos.first().map(Val::to_str).unwrap_or_default();
                let found = self.run_regex_findall(URL_PAT, 2, &text)?;
                if kw_get(&kw, "only_unique").is_some_and(Val::truthy) {
                    if let Val::List(items) = found {
                        let mut uniq = Vec::new();
                        for it in items {
                            if !uniq.iter().any(|x: &Val| x.py_eq(&it)) {
                                uniq.push(it);
                            }
                        }
                        return Ok(Val::List(uniq));
                    }
                }
                Ok(found)
            }
            "has_urls" => {
                let text = pos.first().map(Val::to_str).unwrap_or_default();
                let m = self.run_regex_match("search", URL_PAT, 2, &text)?;
                Ok(Val::Bool(m.truthy()))
            }
            _ => Err(PyErr::new(
                "AttributeError",
                format!("URLExtract has no method '{name}'"),
            )),
        }
    }

    #[cfg(not(rt_no_pil))]
    fn pil_open(&mut self, pos: Vec<Val>, kw: Vec<(String, Val)>) -> PyRes<Val> {
        let _ = kw;
        let src = pos
            .first()
            .ok_or_else(|| PyErr::new("TypeError", "Image.open() expects source"))?;
        let mut req = Val::dict(vec![
            (Val::Str("op".into()), Val::Str("image".into())),
            (Val::Str("action".into()), Val::Str("open".into())),
        ]);
        match src {
            Val::Bytes(b) => {
                req.dict_set("bytes_b64".into(), Val::Str(base64_encode(b)));
            }
            Val::Obj(k, _) if k == "FileHandle" => {
                if let Some(b) = self.mem_file_bytes(src) {
                    req.dict_set("bytes_b64".into(), Val::Str(base64_encode(&b)));
                } else if let Some(tok) = src.dict_get("token").or_else(|| src.dict_get("path")) {
                    req.dict_set("token".into(), tok.clone());
                } else {
                    return Err(PyErr::new("ValueError", "empty image stream"));
                }
            }
            Val::Str(s) => {
                req.dict_set("token".into(), Val::Str(s.clone()));
            }
            _ => return Err(PyErr::new("TypeError", "unsupported image source")),
        }
        let resp = self.rpc(req)?;
        Ok(pil_wrap_image(&resp))
    }

    #[cfg(not(rt_no_pil))]
    fn pil_new(&mut self, pos: Vec<Val>, kw: Vec<(String, Val)>) -> PyRes<Val> {
        let mode = pos
            .first()
            .or_else(|| kw_get(&kw, "mode"))
            .map(Val::to_str)
            .unwrap_or_else(|| "RGB".into());
        let size = pos
            .get(1)
            .or_else(|| kw_get(&kw, "size"))
            .cloned()
            .ok_or_else(|| PyErr::new("TypeError", "Image.new() missing size"))?;
        let color = pos
            .get(2)
            .or_else(|| kw_get(&kw, "color"))
            .cloned()
            .unwrap_or(Val::Int(0));
        let resp = self.rpc(Val::dict(vec![
            (Val::Str("op".into()), Val::Str("image".into())),
            (Val::Str("action".into()), Val::Str("new".into())),
            (Val::Str("mode".into()), Val::Str(mode)),
            (Val::Str("size".into()), size),
            (Val::Str("color".into()), color),
        ]))?;
        Ok(pil_wrap_image(&resp))
    }

    #[cfg(not(rt_no_pil))]
    fn pil_composite(&mut self, pos: Vec<Val>, kw: Vec<(String, Val)>) -> PyRes<Val> {
        let _ = kw;
        let im1 = pos
            .first()
            .ok_or_else(|| PyErr::new("TypeError", "Image.composite() expects 3 arguments"))?
            .get_attr("_id")?;
        let im2 = pos
            .get(1)
            .ok_or_else(|| PyErr::new("TypeError", "Image.composite() expects 3 arguments"))?
            .get_attr("_id")?;
        let mask = pos
            .get(2)
            .ok_or_else(|| PyErr::new("TypeError", "Image.composite() expects 3 arguments"))?
            .get_attr("_id")?;
        let resp = self.rpc(Val::dict(vec![
            (Val::Str("op".into()), Val::Str("image".into())),
            (Val::Str("action".into()), Val::Str("composite".into())),
            (Val::Str("im1_id".into()), im1),
            (Val::Str("im2_id".into()), im2),
            (Val::Str("mask_id".into()), mask),
        ]))?;
        Ok(pil_wrap_image(&resp))
    }

    #[cfg(not(rt_no_pil))]
    fn pil_alpha_composite(&mut self, pos: Vec<Val>, kw: Vec<(String, Val)>) -> PyRes<Val> {
        let _ = kw;
        let im1 = pos
            .first()
            .ok_or_else(|| PyErr::new("TypeError", "Image.alpha_composite() expects 2 arguments"))?
            .get_attr("_id")?;
        let im2 = pos
            .get(1)
            .ok_or_else(|| PyErr::new("TypeError", "Image.alpha_composite() expects 2 arguments"))?
            .get_attr("_id")?;
        let mut req = Val::dict(vec![
            (Val::Str("op".into()), Val::Str("image".into())),
            (
                Val::Str("action".into()),
                Val::Str("alpha_composite".into()),
            ),
            (Val::Str("im1_id".into()), im1),
            (Val::Str("im2_id".into()), im2),
        ]);
        if let Some(dest) = pos.get(2) {
            req.dict_set("dest".into(), dest.clone());
        }
        let resp = self.rpc(req)?;
        Ok(pil_wrap_image(&resp))
    }

    #[cfg(not(rt_no_pil))]
    fn call_pil_image_method(
        &mut self,
        recv: &mut Val,
        name: &str,
        pos: Vec<Val>,
        kw: Vec<(String, Val)>,
    ) -> PyRes<Val> {
        let id = recv.get_attr("_id")?;
        match name {
            "__enter__" => Ok(recv.clone()),
            "__exit__" | "close" => {
                let _ = self.rpc(Val::dict(vec![
                    (Val::Str("op".into()), Val::Str("image".into())),
                    (Val::Str("action".into()), Val::Str("close".into())),
                    (Val::Str("id".into()), id),
                ]));
                Ok(Val::None)
            }
            "convert" => {
                let mode = pos
                    .first()
                    .or_else(|| kw_get(&kw, "mode"))
                    .map(Val::to_str)
                    .unwrap_or_else(|| "RGBA".into());
                let resp = self.rpc(Val::dict(vec![
                    (Val::Str("op".into()), Val::Str("image".into())),
                    (Val::Str("action".into()), Val::Str("convert".into())),
                    (Val::Str("id".into()), id),
                    (Val::Str("mode".into()), Val::Str(mode)),
                ]))?;
                Ok(pil_wrap_image(&resp))
            }
            "resize" => {
                let size = pos
                    .first()
                    .or_else(|| kw_get(&kw, "size"))
                    .cloned()
                    .ok_or_else(|| PyErr::new("TypeError", "resize() missing size"))?;
                let resample = pos
                    .get(1)
                    .or_else(|| kw_get(&kw, "resample"))
                    .cloned()
                    .unwrap_or(Val::Int(1));
                let resp = self.rpc(Val::dict(vec![
                    (Val::Str("op".into()), Val::Str("image".into())),
                    (Val::Str("action".into()), Val::Str("resize".into())),
                    (Val::Str("id".into()), id),
                    (Val::Str("size".into()), size),
                    (Val::Str("resample".into()), resample),
                ]))?;
                Ok(pil_wrap_image(&resp))
            }
            "thumbnail" => {
                let size = pos
                    .first()
                    .or_else(|| kw_get(&kw, "size"))
                    .cloned()
                    .ok_or_else(|| PyErr::new("TypeError", "thumbnail() missing size"))?;
                let resp = self.rpc(Val::dict(vec![
                    (Val::Str("op".into()), Val::Str("image".into())),
                    (Val::Str("action".into()), Val::Str("thumbnail".into())),
                    (Val::Str("id".into()), id),
                    (Val::Str("size".into()), size),
                ]))?;
                let updated = pil_wrap_image(&resp);
                for k in ["width", "height", "size", "mode"] {
                    if let Ok(v) = updated.get_attr(k) {
                        recv.set_attr(k, v);
                    }
                }
                Ok(Val::None)
            }
            "crop" => {
                let bbox = pos
                    .first()
                    .or_else(|| kw_get(&kw, "box"))
                    .cloned()
                    .ok_or_else(|| PyErr::new("TypeError", "crop() missing box"))?;
                let resp = self.rpc(Val::dict(vec![
                    (Val::Str("op".into()), Val::Str("image".into())),
                    (Val::Str("action".into()), Val::Str("crop".into())),
                    (Val::Str("id".into()), id),
                    (Val::Str("box".into()), bbox),
                ]))?;
                Ok(pil_wrap_image(&resp))
            }
            "rotate" => {
                let angle = pos
                    .first()
                    .or_else(|| kw_get(&kw, "angle"))
                    .and_then(|v| v.to_float().ok())
                    .unwrap_or(0.0);
                let expand = kw_get(&kw, "expand").is_some_and(Val::truthy);
                let resp = self.rpc(Val::dict(vec![
                    (Val::Str("op".into()), Val::Str("image".into())),
                    (Val::Str("action".into()), Val::Str("rotate".into())),
                    (Val::Str("id".into()), id),
                    (Val::Str("angle".into()), Val::Float(angle)),
                    (Val::Str("expand".into()), Val::Bool(expand)),
                ]))?;
                Ok(pil_wrap_image(&resp))
            }
            "transpose" => {
                let method = pos
                    .first()
                    .or_else(|| kw_get(&kw, "method"))
                    .and_then(|v| v.to_int().ok())
                    .unwrap_or(0);
                let resp = self.rpc(Val::dict(vec![
                    (Val::Str("op".into()), Val::Str("image".into())),
                    (Val::Str("action".into()), Val::Str("transpose".into())),
                    (Val::Str("id".into()), id),
                    (Val::Str("method".into()), Val::Int(method)),
                ]))?;
                Ok(pil_wrap_image(&resp))
            }
            "paste" => {
                let im = pos
                    .first()
                    .cloned()
                    .ok_or_else(|| PyErr::new("TypeError", "paste() missing source"))?;
                let bbox = pos
                    .get(1)
                    .or_else(|| kw_get(&kw, "box"))
                    .cloned()
                    .unwrap_or_else(|| Val::List(vec![Val::Int(0), Val::Int(0)]));
                let mask = pos.get(2).or_else(|| kw_get(&kw, "mask"));
                let mut req = Val::dict(vec![
                    (Val::Str("op".into()), Val::Str("image".into())),
                    (Val::Str("action".into()), Val::Str("paste".into())),
                    (Val::Str("id".into()), id),
                    (Val::Str("box".into()), bbox),
                ]);
                if matches!(&im, Val::Obj(k, _) if k == "PilImage") {
                    req.dict_set("src_id".into(), im.get_attr("_id")?);
                } else {
                    req.dict_set("color".into(), im);
                }
                if let Some(m) = mask
                    && matches!(m, Val::Obj(k, _) if k == "PilImage")
                {
                    req.dict_set("mask_id".into(), m.get_attr("_id")?);
                }
                self.rpc(req)?;
                Ok(Val::None)
            }
            "alpha_composite" => {
                let other = pos
                    .first()
                    .ok_or_else(|| PyErr::new("TypeError", "alpha_composite() missing image"))?
                    .get_attr("_id")?;
                let mut req = Val::dict(vec![
                    (Val::Str("op".into()), Val::Str("image".into())),
                    (
                        Val::Str("action".into()),
                        Val::Str("alpha_composite".into()),
                    ),
                    (Val::Str("im1_id".into()), id),
                    (Val::Str("im2_id".into()), other),
                ]);
                if let Some(dest) = pos.get(1).or_else(|| kw_get(&kw, "dest")) {
                    req.dict_set("dest".into(), dest.clone());
                }
                let resp = self.rpc(req)?;
                let updated = pil_wrap_image(&resp);
                if let Ok(new_id) = updated.get_attr("_id") {
                    recv.set_attr("_id", new_id);
                }
                Ok(Val::None)
            }
            "filter" => {
                let radius = pos
                    .first()
                    .and_then(|f| f.dict_get("radius"))
                    .and_then(|v| v.to_float().ok())
                    .unwrap_or(2.0);
                let resp = self.rpc(Val::dict(vec![
                    (Val::Str("op".into()), Val::Str("image".into())),
                    (Val::Str("action".into()), Val::Str("blur".into())),
                    (Val::Str("id".into()), id),
                    (Val::Str("radius".into()), Val::Float(radius)),
                ]))?;
                Ok(pil_wrap_image(&resp))
            }
            "copy" => {
                let resp = self.rpc(Val::dict(vec![
                    (Val::Str("op".into()), Val::Str("image".into())),
                    (Val::Str("action".into()), Val::Str("copy".into())),
                    (Val::Str("id".into()), id),
                ]))?;
                Ok(pil_wrap_image(&resp))
            }
            "getpixel" => {
                let xy = pos
                    .first()
                    .cloned()
                    .ok_or_else(|| PyErr::new("TypeError", "getpixel() missing xy"))?;
                let resp = self.rpc(Val::dict(vec![
                    (Val::Str("op".into()), Val::Str("image".into())),
                    (Val::Str("action".into()), Val::Str("getpixel".into())),
                    (Val::Str("id".into()), id),
                    (Val::Str("xy".into()), xy),
                ]))?;
                Ok(resp.dict_get("value").cloned().unwrap_or(Val::Int(0)))
            }
            "putpixel" => {
                let xy = pos
                    .first()
                    .cloned()
                    .ok_or_else(|| PyErr::new("TypeError", "putpixel() missing xy"))?;
                let val = pos
                    .get(1)
                    .cloned()
                    .ok_or_else(|| PyErr::new("TypeError", "putpixel() missing value"))?;
                self.rpc(Val::dict(vec![
                    (Val::Str("op".into()), Val::Str("image".into())),
                    (Val::Str("action".into()), Val::Str("putpixel".into())),
                    (Val::Str("id".into()), id),
                    (Val::Str("xy".into()), xy),
                    (Val::Str("value".into()), val),
                ]))?;
                Ok(Val::None)
            }
            "save" => {
                let mut target = pos
                    .first()
                    .or_else(|| kw_get(&kw, "fp"))
                    .cloned()
                    .ok_or_else(|| PyErr::new("TypeError", "save() missing target"))?;
                let mut fmt = pos
                    .get(1)
                    .or_else(|| kw_get(&kw, "format"))
                    .filter(|v| !matches!(v, Val::None))
                    .map(Val::to_str)
                    .unwrap_or_default();
                let quality = kw_get(&kw, "quality")
                    .and_then(|v| v.to_int().ok())
                    .unwrap_or(85);
                if fmt.is_empty() {
                    if let Val::Str(ref s) = target {
                        let lower = s.to_ascii_lowercase();
                        if lower.ends_with(".jpg") || lower.ends_with(".jpeg") {
                            fmt = "JPEG".into();
                        } else if lower.ends_with(".webp") {
                            fmt = "WEBP".into();
                        } else {
                            fmt = "PNG".into();
                        }
                    } else {
                        fmt = "PNG".into();
                    }
                }
                let mut req = Val::dict(vec![
                    (Val::Str("op".into()), Val::Str("image".into())),
                    (Val::Str("action".into()), Val::Str("save".into())),
                    (Val::Str("id".into()), id),
                    (Val::Str("format".into()), Val::Str(fmt)),
                    (Val::Str("quality".into()), Val::Int(quality)),
                ]);
                if let Val::Str(ref tok) = target {
                    req.dict_set("token".into(), Val::Str(tok.clone()));
                    self.rpc(req)?;
                    return Ok(Val::None);
                }
                let resp = self.rpc(req)?;
                let bytes = match resp.dict_get("bytes_b64") {
                    Some(Val::Str(b64)) => base64_decode(b64),
                    _ => Vec::new(),
                };
                if matches!(&target, Val::Obj(k, _) if k == "FileHandle") {
                    let _ = self.call_file_handle_method(
                        &mut target,
                        "write",
                        vec![Val::Bytes(bytes)],
                        vec![],
                    );
                }
                Ok(Val::None)
            }
            _ => Err(PyErr::new(
                "AttributeError",
                format!("Image has no method '{name}'"),
            )),
        }
    }

    #[cfg(not(rt_no_pil))]
    fn call_pil_draw_method(
        &mut self,
        recv: &Val,
        name: &str,
        pos: Vec<Val>,
        kw: Vec<(String, Val)>,
    ) -> PyRes<Val> {
        let id = recv.get_attr("_id")?;
        if matches!(
            name,
            "rectangle" | "ellipse" | "line" | "polygon" | "rounded_rectangle" | "point"
        ) {
            let xy = pos
                .first()
                .or_else(|| kw_get(&kw, "xy"))
                .cloned()
                .ok_or_else(|| PyErr::new("TypeError", format!("{name}() missing xy")))?;
            let mut req = Val::dict(vec![
                (Val::Str("op".into()), Val::Str("image".into())),
                (Val::Str("action".into()), Val::Str("draw".into())),
                (Val::Str("id".into()), id),
                (Val::Str("op_kind".into()), Val::Str(name.into())),
                (Val::Str("draw_op".into()), Val::Str(name.into())),
                (Val::Str("xy".into()), xy),
            ]);
            for k in ["fill", "outline", "width", "radius"] {
                if let Some(v) = kw_get(&kw, k) {
                    req.dict_set(k.into(), v.clone());
                }
            }
            if req.dict_get("fill").is_none()
                && let Some(v) = pos.get(1)
            {
                req.dict_set("fill".into(), v.clone());
            }
            self.rpc(req)?;
            return Ok(Val::None);
        }
        if name == "text" {
            return Ok(Val::None);
        }
        Err(PyErr::new(
            "AttributeError",
            format!("ImageDraw has no method '{name}'"),
        ))
    }

    #[cfg(not(rt_no_regex))]
    fn run_regex_match(
        &mut self,
        action: &str,
        pattern: &str,
        flags: i64,
        text: &str,
    ) -> PyRes<Val> {
        let mut payload = String::with_capacity(64 + action.len() + pattern.len() + text.len());
        payload.push_str("{\"op\":\"regex\",\"action\":");
        json_write_str(action, &mut payload);
        payload.push_str(",\"pattern\":");
        json_write_str(pattern, &mut payload);
        payload.push_str(",\"flags\":");
        payload.push_str(&flags.to_string());
        payload.push_str(",\"text\":");
        json_write_str(text, &mut payload);
        payload.push('}');
        let len = self.rpc_raw(&payload)?;
        if len == 0 {
            return Ok(Val::None);
        }
        let raw = &self.rpc_buf[..len];
        if raw == b"{\"matched\":false}" {
            return Ok(Val::None);
        }
        let resp = {
            let s = std::str::from_utf8(raw)
                .map_err(|e| PyErr::new("UnicodeDecodeError", e.to_string()))?;
            json_parse(s)?
        };
        if let Some(err) = resp.dict_get("error") {
            if err.truthy() {
                return Err(PyErr::new("RuntimeError", err.to_str()));
            }
        }
        if matches!(resp, Val::None) {
            return Ok(Val::None);
        }
        if let Some(Val::Bool(false)) = resp.dict_get("matched") {
            return Ok(Val::None);
        }
        let groups = match resp.dict_get("groups") {
            Some(Val::List(v)) => v.clone(),
            _ => match resp.dict_get("match") {
                Some(Val::None) => return Ok(Val::None),
                Some(Val::Str(s)) => vec![Val::Str(s.clone())],
                _ => return Ok(Val::None),
            },
        };
        if groups.is_empty() {
            return Ok(Val::None);
        }
        let groupdict = resp
            .dict_get("groupdict")
            .cloned()
            .unwrap_or_else(|| Val::Dict(Vec::new()));
        let start = resp.dict_get("start").cloned().unwrap_or(Val::Int(0));
        let end = resp.dict_get("end").cloned().unwrap_or(Val::Int(0));
        Ok(Val::obj(
            "RegexMatch",
            vec![
                ("groups", Val::List(groups)),
                ("groupdict", groupdict),
                ("start", start),
                ("end", end),
            ],
        ))
    }

    #[cfg(not(rt_no_regex))]
    fn run_regex_sub(
        &mut self,
        pattern: &str,
        flags: i64,
        repl: &str,
        text: &str,
        count: i64,
    ) -> PyRes<Val> {
        let resp = self.rpc(Val::dict(vec![
            (Val::Str("op".into()), Val::Str("regex".into())),
            (Val::Str("action".into()), Val::Str("sub".into())),
            (Val::Str("pattern".into()), Val::Str(pattern.into())),
            (Val::Str("flags".into()), Val::Int(flags)),
            (Val::Str("repl".into()), Val::Str(repl.into())),
            (Val::Str("text".into()), Val::Str(text.into())),
            (Val::Str("count".into()), Val::Int(count)),
        ]))?;
        Ok(Val::Str(
            resp.dict_get("result")
                .or_else(|| resp.dict_get("text"))
                .map(Val::to_str)
                .unwrap_or_else(|| resp.to_str()),
        ))
    }

    #[cfg(not(rt_no_regex))]
    fn run_regex_finditer(&mut self, pattern: &str, flags: i64, text: &str) -> PyRes<Val> {
        let resp = self.rpc(Val::dict(vec![
            (Val::Str("op".into()), Val::Str("regex".into())),
            (Val::Str("action".into()), Val::Str("finditer".into())),
            (Val::Str("pattern".into()), Val::Str(pattern.into())),
            (Val::Str("flags".into()), Val::Int(flags)),
            (Val::Str("text".into()), Val::Str(text.into())),
        ]))?;
        let items = match resp.dict_get("items") {
            Some(Val::List(v)) => v
                .iter()
                .map(|m| {
                    let groups = match m.dict_get("groups") {
                        Some(Val::List(g)) => g.clone(),
                        _ => Vec::new(),
                    };
                    let groupdict = m
                        .dict_get("groupdict")
                        .cloned()
                        .unwrap_or_else(|| Val::Dict(Vec::new()));
                    let start = m.dict_get("start").cloned().unwrap_or(Val::Int(0));
                    let end = m.dict_get("end").cloned().unwrap_or(Val::Int(0));
                    Val::obj(
                        "RegexMatch",
                        vec![
                            ("groups", Val::List(groups)),
                            ("groupdict", groupdict),
                            ("start", start),
                            ("end", end),
                        ],
                    )
                })
                .collect(),
            _ => Vec::new(),
        };
        Ok(Val::List(items))
    }

    #[cfg(not(rt_no_regex))]
    fn run_regex_findall(&mut self, pattern: &str, flags: i64, text: &str) -> PyRes<Val> {
        let resp = self.rpc(Val::dict(vec![
            (Val::Str("op".into()), Val::Str("regex".into())),
            (Val::Str("action".into()), Val::Str("findall".into())),
            (Val::Str("pattern".into()), Val::Str(pattern.into())),
            (Val::Str("flags".into()), Val::Int(flags)),
            (Val::Str("text".into()), Val::Str(text.into())),
        ]))?;
        match resp {
            Val::List(v) => Ok(Val::List(v)),
            _ => Ok(resp
                .dict_get("items")
                .or_else(|| resp.dict_get("matches"))
                .or_else(|| resp.dict_get("result"))
                .cloned()
                .unwrap_or_else(|| Val::List(Vec::new()))),
        }
    }

    #[cfg(not(rt_no_regex))]
    fn run_regex_split(
        &mut self,
        pattern: &str,
        flags: i64,
        text: &str,
        maxsplit: i64,
    ) -> PyRes<Val> {
        let resp = self.rpc(Val::dict(vec![
            (Val::Str("op".into()), Val::Str("regex".into())),
            (Val::Str("action".into()), Val::Str("split".into())),
            (Val::Str("pattern".into()), Val::Str(pattern.into())),
            (Val::Str("flags".into()), Val::Int(flags)),
            (Val::Str("text".into()), Val::Str(text.into())),
            (Val::Str("maxsplit".into()), Val::Int(maxsplit)),
        ]))?;
        match resp {
            Val::List(v) => Ok(Val::List(v)),
            _ => Ok(resp
                .dict_get("items")
                .or_else(|| resp.dict_get("result"))
                .or_else(|| resp.dict_get("parts"))
                .cloned()
                .unwrap_or_else(|| Val::List(Vec::new()))),
        }
    }

    #[cfg(not(rt_no_events))]
    fn event_list(&self) -> Val {
        match self.get_self("__ratko_events") {
            Val::List(v) => Val::List(v),
            _ => Val::List(vec![]),
        }
    }

    #[cfg(not(rt_no_events))]
    pub fn event_builder(
        &self,
        kind: &str,
        pos: Vec<Val>,
        mut kw: Vec<(String, Val)>,
    ) -> PyRes<Val> {
        if !matches!(
            kind,
            "NewMessage"
                | "MessageEdited"
                | "MessageDeleted"
                | "MessageRead"
                | "UserUpdate"
                | "ChatAction"
                | "Raw"
        ) {
            return Err(PyErr::new("NotImplementedError", format!("events.{kind}")));
        }
        if pos.len() > 1 || !pos.is_empty() && kw_get(&kw, "chats").is_some() {
            return Err(PyErr::new("TypeError", "invalid event arguments"));
        }
        if let Some(chats) = pos.into_iter().next() {
            kw.push((if kind == "Raw" { "types" } else { "chats" }.into(), chats))
        }
        for (key, _) in &kw {
            if !matches!(
                key.as_str(),
                "chats"
                    | "blacklist_chats"
                    | "incoming"
                    | "outgoing"
                    | "forwards"
                    | "from_users"
                    | "pattern"
                    | "func"
                    | "inbox"
                    | "types"
            ) {
                return Err(PyErr::new(
                    "TypeError",
                    format!("unsupported event filter {key}"),
                ));
            }
        }
        kw.push(("kind".into(), Val::Str(kind.into())));
        Ok(Val::Obj("EventBuilder".into(), kw.into()))
    }

    #[cfg(not(rt_no_events))]
    pub fn register_event(&mut self, cb: Val, builder: Val, remove: bool) -> PyRes<Val> {
        let Val::List(mut entries) = self.event_list() else {
            unreachable!()
        };
        let builder = match builder {
            Val::Str(s) => {
                self.event_builder(s.rsplit('.').next().unwrap_or(""), vec![], vec![])?
            }
            Val::None if !remove => self.get_self(&format!("__event_deco:{}", cb.to_str())),
            v => v,
        };
        if remove {
            let before = entries.len();
            entries.retain(|entry| {
                let Val::List(pair) = entry else { return false };
                !pair[0].py_eq(&cb)
                    || !matches!(builder, Val::None)
                        && !pair[1]
                            .dict_get("kind")
                            .zip(builder.dict_get("kind"))
                            .is_some_and(|(a, b)| a.py_eq(b))
            });
            let count = before - entries.len();
            self.set_self("__ratko_events", Val::List(entries));
            return Ok(Val::Int(count as i64));
        }
        if !matches!(&builder,Val::Obj(k,_) if k=="EventBuilder") {
            return Err(PyErr::new("TypeError", "expected a Telegram event builder"));
        }
        let entry = Val::List(vec![cb, builder]);
        if !entries.iter().any(|e| e.py_eq(&entry)) {
            if entries.len() >= 64 {
                return Err(PyErr::new("ValueError", "too many event handlers"));
            }
            entries.push(entry);
        }
        self.set_self("__ratko_events", Val::List(entries));
        Ok(Val::None)
    }

    #[cfg(not(rt_no_events))]
    pub fn restore_events(&mut self) -> bool {
        let Some(Val::Dict(state)) = self.ctx.dict_get("event_state") else {
            return false;
        };
        for (k, v) in state {
            let target = match k.as_str() {
                "self_attrs" => &mut self.self_attrs,
                "globals" => &mut self.globals,
                _ => continue,
            };
            if let Val::Dict(fields) = v {
                *target = fields
                    .iter()
                    .map(|(key, val)| (key.clone(), unpack_inline(val)))
                    .collect()
            }
        }
        true
    }
    #[cfg(not(rt_no_events))]
    pub fn save_events(&mut self) -> PyRes<()> {
        self.rpc(Val::Dict(vec![
            ("op".into(), Val::Str("event_state".into())),
            ("state".into(), self.inline_state()),
        ]))?;
        Ok(())
    }
    #[cfg(not(rt_no_events))]
    pub fn event_calls(&mut self, msg: &Val) -> PyRes<Vec<(Val, Val, Val)>> {
        let kind = match self.cmd.as_str() {
            "__event_new" => "NewMessage",
            "__event_edit" => "MessageEdited",
            "__event_delete" => "MessageDeleted",
            "__event_read" => "MessageRead",
            "__event_user" => "UserUpdate",
            "__event_action" => "ChatAction",
            "__event_raw" => "Raw",
            _ => return Ok(vec![]),
        };
        let mut event = if kind == "MessageDeleted" {
            let data = json_parse(&self.args)?;
            let ids = data.get_attr("deleted_ids")?;
            let first = match &ids {
                Val::List(ids) => ids.first().cloned().unwrap_or(Val::None),
                _ => Val::None,
            };
            Val::obj(
                "DeletedEvent",
                vec![
                    ("chat_id", data.get_attr("chat_id")?),
                    ("deleted_id", first),
                    ("deleted_ids", ids),
                    ("client", Val::obj("Client", vec![])),
                ],
            )
        } else if matches!(kind, "MessageRead" | "UserUpdate" | "ChatAction" | "Raw") {
            let mut data = json_parse(&self.args)?;
            if kind != "Raw" {
                data.dict_set("client".into(), Val::obj("Client", vec![]));
            }
            if kind == "ChatAction" {
                data.dict_set("action_message".into(), msg.clone());
            }
            data
        } else {
            let mut ev = msg.clone();
            ev.set_attr("message", msg.clone());
            ev
        };
        let outgoing = event.dict_get("out").is_some_and(Val::truthy);
        let forwarded = self.ctx.dict_get("forwarded").is_some_and(Val::truthy);
        let mut calls = Vec::new();
        let Val::List(entries) = self.event_list() else {
            unreachable!()
        };
        'handler: for entry in entries {
            let Val::List(pair) = entry else { continue };
            let [cb, filter] = pair.as_slice() else {
                continue;
            };
            if filter.get_attr("kind")?.to_str() != kind {
                continue;
            }
            let value = |key: &str| filter.dict_get(key).filter(|v| !matches!(v, Val::None));
            if let Some(types) = value("types") {
                let tag = event.get_attr("_type")?.to_str();
                let accept = |v: &Val| v.to_str().rsplit('.').next() == Some(tag.as_str());
                if !match types {
                    Val::List(list) => list.iter().any(accept),
                    one => accept(one),
                } {
                    continue;
                }
            }
            if kind == "MessageRead"
                && event.get_attr("inbox")?.truthy() != value("inbox").is_some_and(Val::truthy)
            {
                continue;
            }
            let inc = value("incoming").map(Val::truthy);
            let out = value("outgoing").map(Val::truthy);
            if !if outgoing {
                out.unwrap_or(!inc.unwrap_or(false))
            } else {
                inc.unwrap_or(!out.unwrap_or(false))
            } {
                continue;
            }
            if value("forwards").is_some_and(|v| v.truthy() != forwarded) {
                continue;
            }
            for (key, field) in [("chats", "chat_id"), ("from_users", "sender_id")] {
                if let Some(ids) = value(key) {
                    let id = event.dict_get(field).unwrap_or(&Val::None);
                    let allowed = |v: &Val| extract_entity_id(v).py_eq(id);
                    let hit = match ids {
                        Val::List(list) => list.iter().any(allowed),
                        one => allowed(one),
                    };
                    if hit == (key == "chats" && value("blacklist_chats").is_some_and(Val::truthy))
                    {
                        continue 'handler;
                    }
                }
            }
            let matched = if let Some(p) = value("pattern") {
                let pat = p.dict_get("pattern").unwrap_or(p).to_str();
                let flags = p
                    .dict_get("flags")
                    .and_then(|v| v.to_int().ok())
                    .unwrap_or(0);
                let m = self.run_regex_match(
                    "match",
                    &pat,
                    flags,
                    &msg.get_attr("raw_text")?.to_str(),
                )?;
                if !m.truthy() {
                    continue;
                }
                m
            } else {
                Val::None
            };
            event.set_attr("pattern_match", matched);
            calls.push((
                cb.clone(),
                event.clone(),
                value("func").cloned().unwrap_or(Val::None),
            ));
        }
        Ok(calls)
    }

    #[cfg(not(rt_no_inline))]
    pub fn inline_callback(&mut self) -> PyRes<(Val, Vec<Val>, Vec<(String, Val)>)> {
        let cb = self.ctx.get_attr("callback")?;
        let callback = cb.get_attr("callback")?;
        let uid = cb.get_attr("uid")?;
        let text = cb.get_attr("text").unwrap_or(Val::Str(String::new()));
        if let Some(state) = cb.dict_get("state") {
            for (key, target) in [
                ("self_attrs", &mut self.self_attrs),
                ("globals", &mut self.globals),
            ] {
                if let Some(Val::Dict(fields)) = state.dict_get(key) {
                    *target = fields
                        .iter()
                        .map(|(k, v)| (k.clone(), unpack_inline(v)))
                        .collect();
                }
            }
        }
        let mut call = self.inline_handle(uid, text);
        call.set_attr("from_user", cb.get_attr("from_user")?);
        if let Some(buttons) = cb.dict_get("buttons") {
            let mut form = call.get_attr("form")?;
            form.dict_set("buttons".into(), buttons.clone());
            self.inline_units
                .dict_set(form.get_attr("uid")?.to_str(), form.clone());
            call.set_attr("form", form);
        }
        let mut pos = vec![call];
        if let Some(Val::List(args)) = cb.dict_get("args") {
            pos.extend_from_slice(args);
        }
        let kw = match cb.dict_get("kwargs") {
            Some(Val::Dict(fields)) => fields.clone(),
            _ => Vec::new(),
        };
        Ok((callback, pos, kw))
    }

    #[cfg(not(rt_no_inline))]
    fn inline_handle(&mut self, uid: Val, text: Val) -> Val {
        let form = Val::Dict(vec![
            ("id".into(), uid.clone()),
            ("uid".into(), uid.clone()),
            ("text".into(), text.clone()),
        ]);
        if uid.truthy() {
            self.inline_units.dict_set(uid.to_str(), form.clone());
        }
        Val::obj(
            "InlineForm",
            vec![
                ("form", form),
                ("unit_id", uid.clone()),
                ("uid", uid),
                ("text", text),
            ],
        )
    }

    fn inline_state(&self) -> Val {
        Val::Dict(vec![
            ("self_attrs".into(), pack_inline_fields(&self.self_attrs)),
            ("globals".into(), pack_inline_fields(&self.globals)),
        ])
    }

    #[cfg(not(rt_no_inline))]
    fn send_inline_form(
        &mut self,
        recv: Option<&Val>,
        pos: &[Val],
        kw: &[(String, Val)],
    ) -> PyRes<Val> {
        let text = kw_get(kw, "text")
            .or_else(|| pos.first())
            .or_else(|| recv.and_then(|r| r.dict_get("text")))
            .map(Val::to_str)
            .unwrap_or_default();
        let markup =
            kw_get(kw, "reply_markup").or_else(|| pos.get(if recv.is_some() { 1 } else { 2 }));
        let text = Val::Str(text);
        let mut req = Val::Dict(vec![
            ("op".into(), Val::Str("inline_form".into())),
            ("text".into(), text.clone()),
            ("state".into(), self.inline_state()),
        ]);
        if recv.is_none() {
            req.dict_set(
                "public".into(),
                Val::Bool(kw_get(kw, "disable_security").is_some_and(Val::truthy)),
            );
            req.dict_set(
                "ttl".into(),
                kw_get(kw, "ttl").cloned().unwrap_or(Val::None),
            );
        }
        if recv.is_none() || markup.is_some() {
            req.dict_set("reply_markup".into(), markup.cloned().unwrap_or(Val::None));
        }
        let result = self.rpc(req)?;
        self.answered = true;
        let uid = result
            .dict_get("uid")
            .or_else(|| recv.and_then(|r| r.dict_get("uid")))
            .cloned()
            .unwrap_or(Val::None);
        let mut handle = self.inline_handle(uid, text);
        if let Some(user) = recv.and_then(|r| r.dict_get("from_user")) {
            handle.set_attr("from_user", user.clone());
        }
        Ok(handle)
    }

    #[cfg(not(rt_no_inline))]
    fn call_inline_method(
        &mut self,
        name: &str,
        pos: Vec<Val>,
        kw: Vec<(String, Val)>,
    ) -> PyRes<Val> {
        match name {
            "form" => self.send_inline_form(None, &pos, &kw),
            "list" => {
                let msg = kw_get(&kw, "message").or_else(|| pos.first());
                let strings = kw_get(&kw, "strings")
                    .or_else(|| pos.get(1))
                    .cloned()
                    .unwrap_or_else(|| Val::List(Vec::new()));
                let mut req = Val::dict(vec![
                    (Val::Str("op".into()), Val::Str("inline_pages".into())),
                    (Val::Str("pages".into()), strings),
                ]);
                if let Some(m) = msg {
                    if let Some(id) = m.dict_get("id") {
                        req.dict_set("msg_id".into(), id.clone());
                    }
                    if let Some(cid) = m.dict_get("chat_id") {
                        req.dict_set("chat_id".into(), cid.clone());
                    }
                }
                let _ = self.rpc(req)?;
                self.answered = true;
                Ok(Val::obj("InlineForm", vec![]))
            }
            _ => Err(PyErr::new(
                "AttributeError",
                format!("Inline has no method '{name}'"),
            )),
        }
    }

    #[cfg(not(rt_no_inline))]
    fn call_inline_form_method(
        &mut self,
        recv: &mut Val,
        name: &str,
        pos: Vec<Val>,
        kw: Vec<(String, Val)>,
    ) -> PyRes<Val> {
        match name {
            "edit" => {
                *recv = self.send_inline_form(Some(recv), &pos, &kw)?;
                Ok(recv.clone())
            }
            "answer" => {
                let text = kw_get(&kw, "text")
                    .or_else(|| pos.first())
                    .map(Val::to_str)
                    .unwrap_or_default();
                let alert = kw_get(&kw, "show_alert")
                    .or_else(|| pos.get(1))
                    .is_some_and(Val::truthy);
                self.rpc(Val::Dict(vec![
                    ("op".into(), Val::Str("inline_answer".into())),
                    ("text".into(), Val::Str(text)),
                    ("show_alert".into(), Val::Bool(alert)),
                    ("state".into(), self.inline_state()),
                ]))?;
                self.answered = true;
                Ok(Val::Bool(true))
            }
            "delete" | "unload" => {
                self.rpc(Val::Dict(vec![(
                    "op".into(),
                    Val::Str("inline_close".into()),
                )]))?;
                if let (Val::Dict(units), Some(uid)) =
                    (&mut self.inline_units, recv.dict_get("uid"))
                {
                    units.retain(|(k, _)| k != &uid.to_str());
                }
                self.answered = true;
                Ok(Val::Bool(true))
            }
            _ => Err(PyErr::new(
                "AttributeError",
                format!("InlineForm has no method '{name}'"),
            )),
        }
    }

    // ========================================================================
    // Builtin & Stdlib Function Dispatch
    // ========================================================================

    pub fn call_builtin(
        &mut self,
        name: &str,
        pos: Vec<Val>,
        kw: Vec<(String, Val)>,
    ) -> PyRes<Val> {
        match name {
            "len" => pos
                .first()
                .ok_or_else(|| PyErr::new("TypeError", "len() takes exactly one argument"))?
                .py_len()
                .map(Val::Int),
            "str" => {
                if pos.is_empty() {
                    Ok(Val::Str(String::new()))
                } else if pos.len() >= 2 {
                    if let Val::Bytes(b) = &pos[0] {
                        let enc = pos[1].to_str();
                        let errs = pos
                            .get(2)
                            .map(Val::to_str)
                            .unwrap_or_else(|| "strict".into());
                        return decode_bytes(b, &enc, &errs).map(Val::Str);
                    }
                    Ok(Val::Str(pos[0].to_str()))
                } else {
                    Ok(Val::Str(pos[0].to_str()))
                }
            }
            "int" => {
                if pos.is_empty() {
                    return Ok(Val::Int(0));
                }
                let base_opt = pos.get(1).or_else(|| kw_get(&kw, "base"));
                if let Some(base_val) = base_opt {
                    let base = base_val.to_int()?;
                    let raw = pos[0].to_str();
                    let s = raw.trim();
                    let (neg, body) = if let Some(rest) = s.strip_prefix('-') {
                        (true, rest)
                    } else if let Some(rest) = s.strip_prefix('+') {
                        (false, rest)
                    } else {
                        (false, s)
                    };
                    let (radix, digits) = if base == 0 {
                        if let Some(h) = body.strip_prefix("0x").or_else(|| body.strip_prefix("0X"))
                        {
                            (16u32, h)
                        } else if let Some(o) =
                            body.strip_prefix("0o").or_else(|| body.strip_prefix("0O"))
                        {
                            (8u32, o)
                        } else if let Some(b) =
                            body.strip_prefix("0b").or_else(|| body.strip_prefix("0B"))
                        {
                            (2u32, b)
                        } else {
                            (10u32, body)
                        }
                    } else if (2..=36).contains(&base) {
                        let d = match base {
                            16 => body
                                .strip_prefix("0x")
                                .or_else(|| body.strip_prefix("0X"))
                                .unwrap_or(body),
                            8 => body
                                .strip_prefix("0o")
                                .or_else(|| body.strip_prefix("0O"))
                                .unwrap_or(body),
                            2 => body
                                .strip_prefix("0b")
                                .or_else(|| body.strip_prefix("0B"))
                                .unwrap_or(body),
                            _ => body,
                        };
                        (base as u32, d)
                    } else {
                        return Err(PyErr::new(
                            "ValueError",
                            "int() base must be >= 2 and <= 36, or 0",
                        ));
                    };
                    let clean: String = digits.chars().filter(|&c| c != '_').collect();
                    let n = i64::from_str_radix(&clean, radix).map_err(|_| {
                        PyErr::new(
                            "ValueError",
                            format!("invalid literal for int() with base {radix}: {raw:?}"),
                        )
                    })?;
                    return Ok(Val::Int(if neg { n.wrapping_neg() } else { n }));
                }
                pos[0].to_int().map(Val::Int)
            }
            "float" => {
                if pos.is_empty() {
                    Ok(Val::Float(0.0))
                } else {
                    pos[0].to_float().map(Val::Float)
                }
            }
            "bool" => Ok(Val::Bool(pos.first().is_some_and(Val::truthy))),
            "list" | "tuple" => {
                if pos.is_empty() {
                    Ok(Val::List(Vec::new()))
                } else {
                    pos[0].to_iter().map(Val::List)
                }
            }
            "set" => {
                if pos.is_empty() {
                    return Ok(Val::List(Vec::new()));
                }
                let mut out: Vec<Val> = Vec::new();
                for item in pos[0].to_iter()? {
                    if !out.iter().any(|x| x.py_eq(&item)) {
                        out.push(item);
                    }
                }
                Ok(Val::List(out))
            }
            "dict" => {
                let mut d = Val::Dict(Vec::new());
                if let Some(first) = pos.first() {
                    match first {
                        Val::Dict(_) | Val::Obj(_, _) => {
                            for (k, v) in first.fields() {
                                d.dict_set(k.clone(), v.clone());
                            }
                        }
                        other => {
                            for pair in other.to_iter()? {
                                let parts = pair.to_iter()?;
                                if parts.len() != 2 {
                                    return Err(PyErr::new(
                                        "ValueError",
                                        "dictionary update sequence element has length != 2",
                                    ));
                                }
                                d.dict_set(parts[0].to_str(), parts[1].clone());
                            }
                        }
                    }
                }
                for (k, v) in kw {
                    d.dict_set(k, v);
                }
                Ok(d)
            }
            "range" => {
                let range = range_iter(&pos, &kw)?;
                if range.remaining > 500_000 {
                    return Err(PyErr::new("MemoryError", "range too large to materialize"));
                }
                let mut out = Vec::with_capacity(range.remaining as usize);
                out.extend(range);
                Ok(Val::List(out))
            }
            "enumerate" => {
                let items = pos
                    .first()
                    .ok_or_else(|| PyErr::new("TypeError", "enumerate() missing iterable"))?
                    .to_iter()?;
                let start = pos
                    .get(1)
                    .or_else(|| kw_get(&kw, "start"))
                    .map(integer_arg)
                    .transpose()?
                    .unwrap_or(0);
                if start
                    .checked_add(items.len().saturating_sub(1) as i64)
                    .is_none()
                {
                    return Err(PyErr::new("OverflowError", "enumerate index out of range"));
                }
                let out = items
                    .into_iter()
                    .enumerate()
                    .map(|(i, v)| Val::List(vec![Val::Int(start + i as i64), v]))
                    .collect();
                Ok(Val::List(out))
            }
            "min" | "max" => {
                let is_max = name == "max";
                let items = if pos.len() == 1 {
                    pos[0].to_iter()?
                } else if pos.len() > 1 {
                    pos
                } else {
                    return Err(PyErr::new(
                        "TypeError",
                        format!("{name}() expected at least 1 argument"),
                    ));
                };
                if items.is_empty() {
                    if let Some(def) = kw_get(&kw, "default") {
                        return Ok(def.clone());
                    }
                    return Err(PyErr::new(
                        "ValueError",
                        format!("{name}() arg is an empty sequence"),
                    ));
                }
                let mut best = items[0].clone();
                for item in &items[1..] {
                    let ord = item.py_cmp(&best)?;
                    if (is_max && ord == Ordering::Greater) || (!is_max && ord == Ordering::Less) {
                        best = item.clone();
                    }
                }
                Ok(best)
            }
            "sum" => {
                let items = pos
                    .first()
                    .ok_or_else(|| PyErr::new("TypeError", "sum() missing iterable"))?
                    .to_iter()?;
                let mut acc = pos
                    .get(1)
                    .or_else(|| kw_get(&kw, "start"))
                    .cloned()
                    .unwrap_or(Val::Int(0));
                for item in items {
                    acc = acc.py_add(&item)?;
                }
                Ok(acc)
            }
            "abs" => match pos.first() {
                Some(v @ Val::Obj(k, _)) if k == "TimeDelta" => crate::ext_timedelta_ctor(
                    vec![],
                    vec![(
                        "seconds".into(),
                        Val::Float(v.get_attr("total_secs")?.to_float()?.abs()),
                    )],
                ),
                Some(Val::Int(n)) => n
                    .checked_abs()
                    .map(Val::Int)
                    .ok_or_else(|| PyErr::new("OverflowError", "abs() out of range")),
                Some(Val::Bool(b)) => Ok(Val::Int(if *b { 1 } else { 0 })),
                Some(Val::Float(f)) => Ok(Val::Float(f.abs())),
                _ => Err(PyErr::new("TypeError", "bad operand type for abs()")),
            },
            "round" => {
                let v = pos
                    .first()
                    .ok_or_else(|| PyErr::new("TypeError", "round() missing argument"))?;
                let ndigits = pos
                    .get(1)
                    .or_else(|| kw_get(&kw, "ndigits"))
                    .filter(|d| !matches!(d, Val::None));
                match (v, ndigits) {
                    (Val::Int(n), None) => Ok(Val::Int(*n)),
                    (Val::Bool(b), None) => Ok(Val::Int(*b as i64)),
                    (Val::Float(f), None) => Ok(Val::Int(f.round_ties_even() as i64)),
                    (Val::Int(n), Some(d)) => {
                        let k = d.to_int()?;
                        if k >= 0 {
                            Ok(Val::Int(*n))
                        } else {
                            let factor = 10f64.powi((-k) as i32);
                            Ok(Val::Int(
                                ((*n as f64 / factor).round_ties_even() * factor) as i64,
                            ))
                        }
                    }
                    (val, Some(d)) => {
                        let f = val.to_float()?;
                        let k = d.to_int()? as i32;
                        let factor = 10f64.powi(k);
                        Ok(Val::Float((f * factor).round_ties_even() / factor))
                    }
                    _ => Err(PyErr::new("TypeError", "type does not define __round__")),
                }
            }
            #[cfg(not(rt_no_sort))]
            "sorted" => {
                let mut items = pos
                    .first()
                    .ok_or_else(|| PyErr::new("TypeError", "sorted() missing iterable"))?
                    .to_iter()?;
                let reverse = kw_get(&kw, "reverse").is_some_and(Val::truthy);
                sort_values(&mut items, reverse)?;
                Ok(Val::List(items))
            }
            "reversed" => {
                let mut items = pos
                    .first()
                    .ok_or_else(|| PyErr::new("TypeError", "reversed() missing sequence"))?
                    .to_iter()?;
                items.reverse();
                Ok(Val::List(items))
            }
            "any" => {
                let items = pos
                    .first()
                    .ok_or_else(|| PyErr::new("TypeError", "any() missing iterable"))?
                    .to_iter()?;
                Ok(Val::Bool(items.iter().any(Val::truthy)))
            }
            "all" => {
                let items = pos
                    .first()
                    .ok_or_else(|| PyErr::new("TypeError", "all() missing iterable"))?
                    .to_iter()?;
                Ok(Val::Bool(items.iter().all(Val::truthy)))
            }
            "isinstance" => {
                let obj = pos
                    .first()
                    .ok_or_else(|| PyErr::new("TypeError", "isinstance() expects 2 arguments"))?;
                let ty = pos
                    .get(1)
                    .ok_or_else(|| PyErr::new("TypeError", "isinstance() expects 2 arguments"))?;
                Ok(Val::Bool(check_isinstance(obj, ty)))
            }
            "hasattr" => {
                let obj = pos
                    .first()
                    .ok_or_else(|| PyErr::new("TypeError", "hasattr() expects 2 arguments"))?;
                let attr = pos
                    .get(1)
                    .ok_or_else(|| PyErr::new("TypeError", "hasattr() expects 2 arguments"))?
                    .to_str();
                Ok(Val::Bool(obj.has_attr(&attr)))
            }
            "getattr" => {
                let obj = pos
                    .first()
                    .ok_or_else(|| PyErr::new("TypeError", "getattr() expects 2 or 3 arguments"))?;
                let attr = pos
                    .get(1)
                    .ok_or_else(|| PyErr::new("TypeError", "getattr() expects 2 or 3 arguments"))?
                    .to_str();
                match obj.get_attr(&attr) {
                    Ok(v) => Ok(v),
                    Err(e) => {
                        if let Some(def) = pos.get(2) {
                            Ok(def.clone())
                        } else {
                            Err(e)
                        }
                    }
                }
            }
            "bytes" => match pos.first() {
                None => Ok(Val::Bytes(Vec::new())),
                Some(Val::Bytes(b)) => Ok(Val::Bytes(b.clone())),
                Some(Val::Str(s)) => {
                    let enc = pos
                        .get(1)
                        .or_else(|| kw_get(&kw, "encoding"))
                        .map(Val::to_str)
                        .unwrap_or_else(|| "utf-8".into());
                    encode_str(s, &enc).map(Val::Bytes)
                }
                Some(Val::Int(n)) => {
                    if *n < 0 {
                        return Err(PyErr::new("ValueError", "negative count"));
                    }
                    let cap = (*n as usize).min(8 * 1024 * 1024);
                    Ok(Val::Bytes(vec![0u8; cap]))
                }
                Some(other) => {
                    let items = other.to_iter()?;
                    let mut out = Vec::with_capacity(items.len());
                    for item in items {
                        let n = item.to_int()?;
                        if !(0..=255).contains(&n) {
                            return Err(PyErr::new("ValueError", "bytes must be in range(0, 256)"));
                        }
                        out.push(n as u8);
                    }
                    Ok(Val::Bytes(out))
                }
            },
            "next" => {
                let items = pos
                    .first()
                    .ok_or_else(|| PyErr::new("TypeError", "next() missing iterator"))?
                    .to_iter()?;
                if let Some(first) = items.into_iter().next() {
                    Ok(first)
                } else if let Some(def) = pos.get(1) {
                    Ok(def.clone())
                } else {
                    Err(PyErr::new("StopIteration", ""))
                }
            }
            "open" | "aiofiles.open" => {
                let path = pos
                    .first()
                    .or_else(|| kw_get(&kw, "file"))
                    .map(Val::to_str)
                    .unwrap_or_default();
                let mode = pos
                    .get(1)
                    .or_else(|| kw_get(&kw, "mode"))
                    .map(Val::to_str)
                    .unwrap_or_else(|| "r".into());
                let encoding = kw_get(&kw, "encoding")
                    .or_else(|| pos.get(3))
                    .filter(|v| !matches!(v, Val::None))
                    .map(Val::to_str)
                    .unwrap_or_else(|| "utf-8".into());
                Ok(Val::obj(
                    "FileHandle",
                    vec![
                        ("token", Val::Str(path.clone())),
                        ("path", Val::Str(path.clone())),
                        ("name", Val::Str(path)),
                        ("mode", Val::Str(mode)),
                        ("encoding", Val::Str(encoding)),
                    ],
                ))
            }
            "utils.get_args_raw" => {
                if let Some(m) = pos.first() {
                    if m.dict_get("_is_reply").is_some_and(Val::truthy) {
                        let raw = m
                            .dict_get("raw_text")
                            .or_else(|| m.dict_get("text"))
                            .map(Val::to_str)
                            .unwrap_or_default();
                        let rest = raw
                            .split_once(|c: char| c.is_whitespace())
                            .map(|(_, r)| r.trim_start().to_owned())
                            .unwrap_or_default();
                        return Ok(Val::Str(rest));
                    }
                }
                Ok(Val::Str(self.args.clone()))
            }
            "utils.get_args" => {
                let raw = self
                    .call_builtin("utils.get_args_raw", pos, vec![])?
                    .to_str();
                Ok(Val::List(
                    raw.split_whitespace()
                        .map(|s| Val::Str(s.to_owned()))
                        .collect(),
                ))
            }
            "utils.escape_html" => {
                let s = pos.first().map(Val::to_str).unwrap_or_default();
                Ok(Val::Str(escape_html(&s, false)))
            }
            "html.escape" => {
                let s = pos.first().map(Val::to_str).unwrap_or_default();
                let quote = pos
                    .get(1)
                    .or_else(|| kw_get(&kw, "quote"))
                    .map(Val::truthy)
                    .unwrap_or(true);
                Ok(Val::Str(escape_html(&s, quote)))
            }
            "utils.animate" => {
                let mut message = pos
                    .first()
                    .or_else(|| kw_get(&kw, "message"))
                    .cloned()
                    .unwrap_or_else(|| self.make_message());
                let frames = pos
                    .get(1)
                    .or_else(|| kw_get(&kw, "frames"))
                    .ok_or_else(|| PyErr::new("TypeError", "missing frames"))?
                    .to_iter()?;
                let delay = pos
                    .get(2)
                    .or_else(|| kw_get(&kw, "interval"))
                    .map(Val::to_float)
                    .transpose()?
                    .unwrap_or(0.5)
                    .clamp(0.3, 30.0);
                if frames.len() > 200 || frames.len().saturating_sub(1) as f64 * delay > 60.0 {
                    return Err(PyErr::new(
                        "ValueError",
                        "animation exceeds command duration",
                    ));
                }
                for (i, frame) in frames.into_iter().enumerate() {
                    if i > 0 {
                        self.rpc(Val::Dict(vec![
                            ("op".into(), Val::Str("sleep".into())),
                            ("ms".into(), Val::Int((delay * 1000.0) as i64)),
                        ]))?;
                    }
                    message = self.call_builtin("utils.answer", vec![message, frame], vec![])?;
                }
                Ok(message)
            }
            "utils.answer" => {
                let msg = pos.first();
                let text = pos
                    .get(1)
                    .or_else(|| kw_get(&kw, "response"))
                    .or_else(|| kw_get(&kw, "text"))
                    .map(Val::to_str)
                    .unwrap_or_default();
                let mut req = Val::dict(vec![
                    (Val::Str("op".into()), Val::Str("answer".into())),
                    (Val::Str("text".into()), Val::Str(text.clone())),
                ]);
                if let Some(m) = msg {
                    if let Some(id) = m.dict_get("id") {
                        req.dict_set("msg_id".into(), id.clone());
                    }
                    if let Some(cid) = m.dict_get("chat_id") {
                        req.dict_set("chat_id".into(), cid.clone());
                    }
                }
                if let Some(rm) = kw_get(&kw, "reply_markup") {
                    req.dict_set("reply_markup".into(), rm.clone());
                }
                let resp = self.rpc(req)?;
                self.answered = true;
                if matches!(resp, Val::Dict(_) | Val::Obj(_, _))
                    && (resp.dict_get("id").is_some() || resp.dict_get("msg_id").is_some())
                {
                    Ok(build_message_obj(&resp, &self.ctx, false))
                } else {
                    let mut m = msg.cloned().unwrap_or_else(|| self.make_message());
                    m.set_attr("text", Val::Str(text.clone()));
                    m.set_attr("raw_text", Val::Str(text));
                    Ok(m)
                }
            }
            "utils.answer_file" => {
                let msg = pos.first();
                let file = pos
                    .get(1)
                    .or_else(|| kw_get(&kw, "file"))
                    .cloned()
                    .unwrap_or(Val::None);
                let caption = pos
                    .get(2)
                    .or_else(|| kw_get(&kw, "caption"))
                    .map(|v| {
                        if matches!(v, Val::None) {
                            String::new()
                        } else {
                            v.to_str()
                        }
                    })
                    .unwrap_or_default();
                let mut req = Val::dict(vec![
                    (Val::Str("op".into()), Val::Str("answer_file".into())),
                    (Val::Str("caption".into()), Val::Str(caption)),
                ]);
                if let Some(m) = msg {
                    if let Some(id) = m.dict_get("id") {
                        req.dict_set("msg_id".into(), id.clone());
                    }
                    if let Some(cid) = m.dict_get("chat_id") {
                        req.dict_set("chat_id".into(), cid.clone());
                    }
                }
                self.attach_file(&mut req, &file);
                let resp = self.rpc(req)?;
                self.answered = true;
                if matches!(resp, Val::Dict(_) | Val::Obj(_, _))
                    && (resp.dict_get("id").is_some() || resp.dict_get("msg_id").is_some())
                {
                    Ok(build_message_obj(&resp, &self.ctx, false))
                } else {
                    Ok(msg.cloned().unwrap_or_else(|| self.make_message()))
                }
            }
            "utils.sleep" | "asyncio.sleep" => {
                let secs = pos
                    .first()
                    .and_then(|v| v.to_float().ok())
                    .unwrap_or(0.0)
                    .max(0.0);
                let _ = self.rpc(Val::dict(vec![
                    (Val::Str("op".into()), Val::Str("sleep".into())),
                    (Val::Str("secs".into()), Val::Float(secs)),
                    (Val::Str("ms".into()), Val::Int((secs * 1000.0) as i64)),
                ]));
                Ok(Val::None)
            }
            "telethon.utils.get_display_name"
            | "herokutl.utils.get_display_name"
            | "hikkatl.utils.get_display_name"
            | "utils.get_display_name"
            | "get_display_name" => {
                let user = pos
                    .first()
                    .ok_or_else(|| PyErr::new("TypeError", "missing entity"))?;
                let field = |k: &str| user.dict_get(k).filter(|v| v.truthy()).map(Val::to_str);
                let full = [field("first_name"), field("last_name")]
                    .into_iter()
                    .flatten()
                    .collect::<Vec<_>>()
                    .join(" ");
                Ok(Val::Str(if full.is_empty() {
                    field("title")
                        .or_else(|| field("name"))
                        .or_else(|| field("username"))
                        .or_else(|| field("id"))
                        .unwrap_or_default()
                } else {
                    full
                }))
            }
            "json.loads" => {
                let raw = match pos.first() {
                    Some(Val::Bytes(b)) => decode_bytes(b, "utf-8", "strict")?,
                    Some(Val::Str(s)) => return json_parse(s),
                    Some(_) => return Err(PyErr::new("TypeError", "expected str or bytes")),
                    None => return Err(PyErr::new("TypeError", "json.loads() missing argument")),
                };
                json_parse(&raw)
            }
            #[cfg(not(rt_no_json_dumps))]
            "json.dumps" => {
                let [v] = pos.as_slice() else {
                    return Err(PyErr::new(
                        "TypeError",
                        "json.dumps() expects one positional argument",
                    ));
                };
                let mut out = String::new();
                JsonOptions::from_kwargs(&kw)?.write(v, &mut out, 0)?;
                Ok(Val::Str(out))
            }
            #[cfg(not(rt_no_genai))]
            "google.genai.Client" | "genai.Client" => {
                let api_key = kw_get(&kw, "api_key")
                    .or_else(|| pos.first())
                    .map(Val::to_str)
                    .unwrap_or_default();
                let proxy = kw_get(&kw, "http_options")
                    .and_then(|o| o.dict_get("proxy"))
                    .or_else(|| kw_get(&kw, "proxy"))
                    .cloned()
                    .unwrap_or(Val::None);
                let models = Val::obj(
                    "GenaiModels",
                    vec![
                        ("api_key", Val::Str(api_key.clone())),
                        ("proxy", proxy.clone()),
                    ],
                );
                Ok(Val::obj(
                    "GenaiClient",
                    vec![
                        ("api_key", Val::Str(api_key)),
                        ("proxy", proxy),
                        ("models", models),
                    ],
                ))
            }
            #[cfg(not(rt_no_genai))]
            "google.genai.types.Part.from_text" | "genai.types.Part.from_text" => {
                let text = kw_get(&kw, "text")
                    .or_else(|| pos.first())
                    .map(Val::to_str)
                    .unwrap_or_default();
                Ok(Val::obj("GenaiPart", vec![("text", Val::Str(text))]))
            }
            #[cfg(not(rt_no_genai))]
            "google.genai.types.Part.from_bytes" | "genai.types.Part.from_bytes" => {
                let data = kw_get(&kw, "data")
                    .or_else(|| pos.first())
                    .cloned()
                    .unwrap_or(Val::Bytes(Vec::new()));
                let mime = kw_get(&kw, "mime_type")
                    .or_else(|| pos.get(1))
                    .map(Val::to_str)
                    .unwrap_or_else(|| "image/png".into());
                let bytes = match data {
                    Val::Bytes(b) => b,
                    Val::Str(s) => s.into_bytes(),
                    _ => Vec::new(),
                };
                let b64 = base64_encode(&bytes);
                Ok(Val::obj(
                    "GenaiPart",
                    vec![(
                        "inline_data",
                        Val::obj(
                            "GenaiBlob",
                            vec![
                                ("mime_type", Val::Str(mime)),
                                ("data", Val::Bytes(bytes)),
                                ("data_b64", Val::Str(b64)),
                            ],
                        ),
                    )],
                ))
            }
            #[cfg(not(rt_no_genai))]
            "google.genai.types.Blob" | "genai.types.Blob" => {
                let data = kw_get(&kw, "data")
                    .or_else(|| pos.first())
                    .cloned()
                    .unwrap_or(Val::Bytes(Vec::new()));
                let mime = kw_get(&kw, "mime_type")
                    .or_else(|| pos.get(1))
                    .map(Val::to_str)
                    .unwrap_or_else(|| "application/octet-stream".into());
                let bytes = match data {
                    Val::Bytes(b) => b,
                    Val::Str(s) => s.into_bytes(),
                    _ => Vec::new(),
                };
                let b64 = base64_encode(&bytes);
                Ok(Val::obj(
                    "GenaiBlob",
                    vec![
                        ("mime_type", Val::Str(mime)),
                        ("data", Val::Bytes(bytes)),
                        ("data_b64", Val::Str(b64)),
                    ],
                ))
            }
            #[cfg(not(rt_no_genai))]
            "google.genai.types.Part"
            | "genai.types.Part"
            | "google.genai.types.Content"
            | "genai.types.Content"
            | "google.genai.types.GenerateContentConfig"
            | "genai.types.GenerateContentConfig"
            | "google.genai.types.GenerateImagesConfig"
            | "genai.types.GenerateImagesConfig"
            | "google.genai.types.SafetySetting"
            | "genai.types.SafetySetting"
            | "google.genai.types.ThinkingConfig"
            | "genai.types.ThinkingConfig"
            | "google.genai.types.ImageConfig"
            | "genai.types.ImageConfig"
            | "google.genai.types.HttpOptions"
            | "genai.types.HttpOptions"
            | "google.genai.types.Tool"
            | "genai.types.Tool"
            | "google.genai.types.GoogleSearch"
            | "genai.types.GoogleSearch"
            | "google.generativeai.types.GenerationConfig"
            | "google.generativeai.GenerationConfig" => {
                let mut fields = kw;
                if name.ends_with(".Part") && !pos.is_empty() {
                    fields.push(("text".into(), pos[0].clone()));
                }
                Ok(Val::Dict(fields))
            }
            #[cfg(not(rt_no_genai))]
            "google.generativeai.configure" => {
                if let Some(k) = kw_get(&kw, "api_key").or_else(|| pos.first()) {
                    self.set_global("__genai_api_key", Val::Str(k.to_str()));
                }
                Ok(Val::None)
            }
            #[cfg(not(rt_no_genai))]
            "google.generativeai.GenerativeModel" => {
                let model = pos
                    .first()
                    .or_else(|| kw_get(&kw, "model_name"))
                    .map(Val::to_str)
                    .unwrap_or_else(|| "gemini-2.0-flash".into());
                let sys = kw_get(&kw, "system_instruction")
                    .cloned()
                    .unwrap_or(Val::None);
                let gcfg = kw_get(&kw, "generation_config")
                    .cloned()
                    .unwrap_or(Val::None);
                let safety = kw_get(&kw, "safety_settings").cloned().unwrap_or(Val::None);
                Ok(Val::obj(
                    "LegacyGeminiModel",
                    vec![
                        ("model", Val::Str(model)),
                        ("system_instruction", sys),
                        ("generation_config", gcfg),
                        ("safety_settings", safety),
                    ],
                ))
            }
            #[cfg(not(rt_no_genai))]
            "google.generativeai.list_models" => {
                let key = self.get_global("__genai_api_key").to_str();
                self.genai_list_models(&key, None)
            }
            #[cfg(not(rt_no_crypto))]
            "cryptography.fernet.Fernet" => {
                let key = pos
                    .first()
                    .or_else(|| kw_get(&kw, "key"))
                    .map(|v| match v {
                        Val::Bytes(b) => String::from_utf8_lossy(b).into_owned(),
                        other => other.to_str(),
                    })
                    .ok_or_else(|| PyErr::new("TypeError", "Fernet() missing key"))?;
                Ok(Val::obj("Fernet", vec![("key", Val::Str(key))]))
            }
            #[cfg(not(rt_no_crypto))]
            "cryptography.fernet.Fernet.generate_key" => {
                let resp = self.rpc(Val::dict(vec![
                    (Val::Str("op".into()), Val::Str("crypto".into())),
                    (
                        Val::Str("action".into()),
                        Val::Str("fernet_generate_key".into()),
                    ),
                ]))?;
                Ok(Val::Bytes(
                    resp.dict_get("key")
                        .map(Val::to_str)
                        .unwrap_or_default()
                        .into_bytes(),
                ))
            }
            #[cfg(not(rt_no_crypto))]
            "cryptography.hazmat.primitives.asymmetric.ed25519.Ed25519PrivateKey.generate" => {
                let resp = self.rpc(Val::dict(vec![
                    (Val::Str("op".into()), Val::Str("crypto".into())),
                    (
                        Val::Str("action".into()),
                        Val::Str("ed25519_generate".into()),
                    ),
                ]))?;
                Ok(Val::obj(
                    "Ed25519PrivateKey",
                    vec![
                        (
                            "private_b64",
                            resp.dict_get("private_b64")
                                .cloned()
                                .unwrap_or(Val::Str(String::new())),
                        ),
                        (
                            "public_b64",
                            resp.dict_get("public_b64")
                                .cloned()
                                .unwrap_or(Val::Str(String::new())),
                        ),
                    ],
                ))
            }
            #[cfg(not(rt_no_crypto))]
            "cryptography.hazmat.primitives.asymmetric.ed25519.Ed25519PrivateKey.from_private_bytes" =>
            {
                let raw = match pos.first() {
                    Some(Val::Bytes(b)) => b.clone(),
                    Some(Val::Str(s)) => s.as_bytes().to_vec(),
                    _ => return Err(PyErr::new("TypeError", "expected bytes")),
                };
                let resp = self.rpc(Val::dict(vec![
                    (Val::Str("op".into()), Val::Str("crypto".into())),
                    (
                        Val::Str("action".into()),
                        Val::Str("ed25519_from_private".into()),
                    ),
                    (
                        Val::Str("private_b64".into()),
                        Val::Str(base64_encode(&raw)),
                    ),
                ]))?;
                Ok(Val::obj(
                    "Ed25519PrivateKey",
                    vec![
                        (
                            "private_b64",
                            resp.dict_get("private_b64")
                                .cloned()
                                .unwrap_or(Val::Str(String::new())),
                        ),
                        (
                            "public_b64",
                            resp.dict_get("public_b64")
                                .cloned()
                                .unwrap_or(Val::Str(String::new())),
                        ),
                    ],
                ))
            }
            #[cfg(not(rt_no_crypto))]
            "cryptography.hazmat.primitives.asymmetric.ed25519.Ed25519PublicKey.from_public_bytes" =>
            {
                let raw = match pos.first() {
                    Some(Val::Bytes(b)) => b.clone(),
                    Some(Val::Str(s)) => s.as_bytes().to_vec(),
                    _ => return Err(PyErr::new("TypeError", "expected bytes")),
                };
                Ok(Val::obj(
                    "Ed25519PublicKey",
                    vec![("public_b64", Val::Str(base64_encode(&raw)))],
                ))
            }
            #[cfg(not(rt_no_crypto))]
            "cryptography.hazmat.primitives.serialization.NoEncryption" => {
                Ok(Val::obj("NoEncryption", vec![]))
            }
            #[cfg(not(rt_no_sqlite))]
            "sqlite3.connect" | "aiosqlite.connect" => {
                let path = pos
                    .first()
                    .or_else(|| kw_get(&kw, "database"))
                    .map(Val::to_str)
                    .unwrap_or_else(|| ":memory:".into());
                let resp = self.rpc(Val::dict(vec![
                    (Val::Str("op".into()), Val::Str("sqlite".into())),
                    (Val::Str("action".into()), Val::Str("connect".into())),
                    (Val::Str("path".into()), Val::Str(path)),
                ]))?;
                let id = resp.dict_get("id").cloned().unwrap_or(Val::Int(0));
                Ok(Val::obj(
                    "SqliteConn",
                    vec![("_id", id), ("row_factory", Val::None)],
                ))
            }
            #[cfg(not(rt_no_ocr))]
            "pytesseract.image_to_string" => {
                let img = pos
                    .first()
                    .or_else(|| kw_get(&kw, "image"))
                    .ok_or_else(|| PyErr::new("TypeError", "image_to_string() missing image"))?;
                let mut req = Val::dict(vec![
                    (Val::Str("op".into()), Val::Str("ocr".into())),
                    (
                        Val::Str("action".into()),
                        Val::Str("image_to_string".into()),
                    ),
                ]);
                match img {
                    Val::Obj(k, _) if k == "PilImage" => {
                        let id = img.get_attr("_id")?;
                        let saved = self.rpc(Val::dict(vec![
                            (Val::Str("op".into()), Val::Str("image".into())),
                            (Val::Str("action".into()), Val::Str("save".into())),
                            (Val::Str("id".into()), id),
                            (Val::Str("format".into()), Val::Str("PNG".into())),
                        ]))?;
                        if let Some(b64) = saved.dict_get("bytes_b64") {
                            req.dict_set("bytes_b64".into(), b64.clone());
                        }
                    }
                    Val::Bytes(b) => {
                        req.dict_set("bytes_b64".into(), Val::Str(base64_encode(b)));
                    }
                    Val::Obj(k, _) if k == "FileHandle" => {
                        if let Some(b) = self.mem_file_bytes(img) {
                            req.dict_set("bytes_b64".into(), Val::Str(base64_encode(&b)));
                        } else if let Some(tok) =
                            img.dict_get("token").or_else(|| img.dict_get("path"))
                        {
                            req.dict_set("token".into(), tok.clone());
                        }
                    }
                    Val::Str(s) => {
                        req.dict_set("token".into(), Val::Str(s.clone()));
                    }
                    _ => return Err(PyErr::new("TypeError", "unsupported OCR image")),
                }
                if let Some(lang) = pos.get(1).or_else(|| kw_get(&kw, "lang"))
                    && !matches!(lang, Val::None)
                {
                    req.dict_set("lang".into(), Val::Str(lang.to_str()));
                }
                if let Some(cfg) = kw_get(&kw, "config")
                    && !matches!(cfg, Val::None)
                {
                    req.dict_set("config".into(), Val::Str(cfg.to_str()));
                }
                let resp = self.rpc(req)?;
                Ok(resp
                    .dict_get("text")
                    .cloned()
                    .unwrap_or_else(|| Val::Str(String::new())))
            }
            #[cfg(not(rt_no_ocr))]
            "pytesseract.get_languages" => {
                let resp = self.rpc(Val::dict(vec![
                    (Val::Str("op".into()), Val::Str("ocr".into())),
                    (Val::Str("action".into()), Val::Str("get_languages".into())),
                ]))?;
                Ok(resp
                    .dict_get("languages")
                    .cloned()
                    .unwrap_or_else(|| Val::List(Vec::new())))
            }
            #[cfg(not(rt_no_numpy))]
            "numpy.array" | "numpy.asarray" => {
                let v = pos
                    .first()
                    .cloned()
                    .unwrap_or_else(|| Val::List(Vec::new()));
                Ok(match v {
                    Val::List(_) => v,
                    other => Val::List(other.to_iter()?),
                })
            }
            #[cfg(not(rt_no_numpy))]
            "numpy.zeros" | "numpy.ones" | "numpy.full" => {
                let fill = if name == "numpy.ones" {
                    Val::Float(1.0)
                } else if name == "numpy.full" {
                    pos.get(1).cloned().unwrap_or(Val::Float(0.0))
                } else {
                    Val::Float(0.0)
                };
                numpy_filled(pos.first().unwrap_or(&Val::Int(0)), &fill)
            }
            #[cfg(not(rt_no_numpy))]
            "numpy.arange" => {
                let (start, stop, step) = match pos.len() {
                    1 => (0.0, pos[0].to_float()?, 1.0),
                    2 => (pos[0].to_float()?, pos[1].to_float()?, 1.0),
                    3 => (pos[0].to_float()?, pos[1].to_float()?, pos[2].to_float()?),
                    _ => return Err(PyErr::new("TypeError", "arange() expects 1..3 args")),
                };
                if step == 0.0 || !step.is_finite() {
                    return Err(PyErr::new("ValueError", "invalid step"));
                }
                let mut out = Vec::new();
                let mut x = start;
                while (step > 0.0 && x < stop) || (step < 0.0 && x > stop) {
                    if out.len() >= 100_000 {
                        return Err(PyErr::new("MemoryError", "arange too large"));
                    }
                    out.push(Val::Float(x));
                    x += step;
                }
                Ok(Val::List(out))
            }
            #[cfg(not(rt_no_numpy))]
            "numpy.linspace" => {
                let start = pos
                    .first()
                    .ok_or_else(|| PyErr::new("TypeError", "linspace"))?
                    .to_float()?;
                let stop = pos
                    .get(1)
                    .ok_or_else(|| PyErr::new("TypeError", "linspace"))?
                    .to_float()?;
                let num = pos
                    .get(2)
                    .or_else(|| kw_get(&kw, "num"))
                    .and_then(|v| v.to_int().ok())
                    .unwrap_or(50)
                    .clamp(0, 100_000) as usize;
                let mut out = Vec::with_capacity(num);
                if num == 1 {
                    out.push(Val::Float(start));
                } else if num > 1 {
                    let step = (stop - start) / ((num - 1) as f64);
                    for i in 0..num {
                        out.push(Val::Float(start + step * (i as f64)));
                    }
                }
                Ok(Val::List(out))
            }
            #[cfg(not(rt_no_numpy))]
            "numpy.sum" | "numpy.mean" | "numpy.std" | "numpy.min" | "numpy.max" => {
                let mut nums = Vec::new();
                if let Some(v) = pos.first() {
                    numpy_flatten(v, &mut nums)?;
                }
                if nums.is_empty() {
                    return Ok(Val::Float(0.0));
                }
                let sum: f64 = nums.iter().sum();
                let res = match name {
                    "numpy.sum" => sum,
                    "numpy.mean" => sum / (nums.len() as f64),
                    "numpy.std" => {
                        let mean = sum / (nums.len() as f64);
                        let var: f64 = nums.iter().map(|x| (x - mean) * (x - mean)).sum::<f64>()
                            / (nums.len() as f64);
                        var.sqrt()
                    }
                    "numpy.min" => nums.iter().copied().fold(f64::INFINITY, f64::min),
                    _ => nums.iter().copied().fold(f64::NEG_INFINITY, f64::max),
                };
                Ok(Val::Float(res))
            }
            #[cfg(not(rt_no_numpy))]
            "numpy.clip" => {
                let a = pos.first().ok_or_else(|| PyErr::new("TypeError", "clip"))?;
                let lo = pos
                    .get(1)
                    .and_then(|v| v.to_float().ok())
                    .unwrap_or(f64::NEG_INFINITY);
                let hi = pos
                    .get(2)
                    .and_then(|v| v.to_float().ok())
                    .unwrap_or(f64::INFINITY);
                numpy_map(a, &|x| x.clamp(lo, hi))
            }
            #[cfg(not(rt_no_numpy))]
            "numpy.sqrt" => {
                let a = pos.first().ok_or_else(|| PyErr::new("TypeError", "sqrt"))?;
                numpy_map(a, &f64::sqrt)
            }
            #[cfg(not(rt_no_numpy))]
            "numpy.abs" => {
                let a = pos.first().ok_or_else(|| PyErr::new("TypeError", "abs"))?;
                numpy_map(a, &f64::abs)
            }
            #[cfg(not(rt_no_numpy))]
            "numpy.dot" => {
                let (mut a, mut b) = (Vec::new(), Vec::new());
                if let (Some(x), Some(y)) = (pos.first(), pos.get(1)) {
                    numpy_flatten(x, &mut a)?;
                    numpy_flatten(y, &mut b)?;
                }
                let s: f64 = a.iter().zip(b.iter()).map(|(x, y)| x * y).sum();
                Ok(Val::Float(s))
            }
            #[cfg(not(rt_no_regex))]
            "urlextract.URLExtract" => Ok(Val::obj("UrlExtractor", vec![])),
            #[cfg(not(rt_no_pil))]
            "PIL.Image.open" => self.pil_open(pos, kw),
            #[cfg(not(rt_no_pil))]
            "PIL.Image.new" => self.pil_new(pos, kw),
            #[cfg(not(rt_no_pil))]
            "PIL.Image.composite" => self.pil_composite(pos, kw),
            #[cfg(not(rt_no_pil))]
            "PIL.Image.alpha_composite" => self.pil_alpha_composite(pos, kw),
            #[cfg(not(rt_no_pil))]
            "PIL.ImageDraw.Draw" => {
                let img = pos
                    .first()
                    .ok_or_else(|| PyErr::new("TypeError", "ImageDraw.Draw() expects image"))?;
                let id = img.get_attr("_id")?;
                Ok(Val::obj("PilDraw", vec![("_id", id)]))
            }
            #[cfg(not(rt_no_pil))]
            "PIL.ImageOps.fit" => {
                let img = pos
                    .first()
                    .ok_or_else(|| PyErr::new("TypeError", "ImageOps.fit() expects image"))?;
                let size = pos
                    .get(1)
                    .or_else(|| kw_get(&kw, "size"))
                    .cloned()
                    .ok_or_else(|| PyErr::new("TypeError", "ImageOps.fit() missing size"))?;
                let id = img.get_attr("_id")?;
                let resp = self.rpc(Val::dict(vec![
                    (Val::Str("op".into()), Val::Str("image".into())),
                    (Val::Str("action".into()), Val::Str("fit".into())),
                    (Val::Str("id".into()), id),
                    (Val::Str("size".into()), size),
                ]))?;
                Ok(pil_wrap_image(&resp))
            }
            #[cfg(not(rt_no_pil))]
            "PIL.ImageFilter.GaussianBlur" => {
                let radius = pos
                    .first()
                    .or_else(|| kw_get(&kw, "radius"))
                    .and_then(|v| v.to_float().ok())
                    .unwrap_or(2.0);
                Ok(Val::obj(
                    "PilFilter",
                    vec![
                        ("kind", Val::Str("blur".into())),
                        ("radius", Val::Float(radius)),
                    ],
                ))
            }
            #[cfg(not(rt_no_regex))]
            "re.compile" => {
                let pattern = pos.first().map(Val::to_str).unwrap_or_default();
                let flags = pos
                    .get(1)
                    .or_else(|| kw_get(&kw, "flags"))
                    .and_then(|v| v.to_int().ok())
                    .unwrap_or(0);
                Ok(Val::obj(
                    "Regex",
                    vec![("pattern", Val::Str(pattern)), ("flags", Val::Int(flags))],
                ))
            }
            #[cfg(not(rt_no_regex))]
            "re.search" | "re.match" | "re.fullmatch" => {
                let action = name.strip_prefix("re.").unwrap_or(name);
                let pattern = pos.first().map(Val::to_str).unwrap_or_default();
                let text = pos.get(1).map(Val::to_str).unwrap_or_default();
                let flags = pos
                    .get(2)
                    .or_else(|| kw_get(&kw, "flags"))
                    .and_then(|v| v.to_int().ok())
                    .unwrap_or(0);
                self.run_regex_match(action, &pattern, flags, &text)
            }
            #[cfg(not(rt_no_regex))]
            "re.finditer" => {
                let pattern = pos.first().map(Val::to_str).unwrap_or_default();
                let text = pos.get(1).map(Val::to_str).unwrap_or_default();
                let flags = pos
                    .get(2)
                    .or_else(|| kw_get(&kw, "flags"))
                    .and_then(|v| v.to_int().ok())
                    .unwrap_or(0);
                self.run_regex_finditer(&pattern, flags, &text)
            }
            #[cfg(not(rt_no_regex))]
            "re.sub" => {
                let pattern = pos.first().map(Val::to_str).unwrap_or_default();
                let repl = pos.get(1).map(Val::to_str).unwrap_or_default();
                let text = pos.get(2).map(Val::to_str).unwrap_or_default();
                let count = pos
                    .get(3)
                    .or_else(|| kw_get(&kw, "count"))
                    .and_then(|v| v.to_int().ok())
                    .unwrap_or(0);
                let flags = pos
                    .get(4)
                    .or_else(|| kw_get(&kw, "flags"))
                    .and_then(|v| v.to_int().ok())
                    .unwrap_or(0);
                self.run_regex_sub(&pattern, flags, &repl, &text, count)
            }
            #[cfg(not(rt_no_regex))]
            "re.findall" => {
                let pattern = pos.first().map(Val::to_str).unwrap_or_default();
                let text = pos.get(1).map(Val::to_str).unwrap_or_default();
                let flags = pos
                    .get(2)
                    .or_else(|| kw_get(&kw, "flags"))
                    .and_then(|v| v.to_int().ok())
                    .unwrap_or(0);
                self.run_regex_findall(&pattern, flags, &text)
            }
            #[cfg(not(rt_no_regex))]
            "re.split" => {
                let pattern = pos.first().map(Val::to_str).unwrap_or_default();
                let text = pos.get(1).map(Val::to_str).unwrap_or_default();
                let maxsplit = pos
                    .get(2)
                    .or_else(|| kw_get(&kw, "maxsplit"))
                    .and_then(|v| v.to_int().ok())
                    .unwrap_or(0);
                let flags = pos
                    .get(3)
                    .or_else(|| kw_get(&kw, "flags"))
                    .and_then(|v| v.to_int().ok())
                    .unwrap_or(0);
                self.run_regex_split(&pattern, flags, &text, maxsplit)
            }
            #[cfg(not(rt_no_regex))]
            "re.escape" => {
                let s = pos.first().map(Val::to_str).unwrap_or_default();
                let mut out = String::with_capacity(s.len() * 2);
                for c in s.chars() {
                    if "()[]{}?*+-|^$\\.&~# \t\n\r\x0b\x0c".contains(c) {
                        out.push('\\');
                    }
                    out.push(c);
                }
                Ok(Val::Str(out))
            }
            "random.randint" => {
                let a = pos
                    .first()
                    .ok_or_else(|| PyErr::new("TypeError", "randint() expects 2 arguments"))?
                    .to_int()?;
                let b = pos
                    .get(1)
                    .ok_or_else(|| PyErr::new("TypeError", "randint() expects 2 arguments"))?
                    .to_int()?;
                if a > b {
                    return Err(PyErr::new("ValueError", "empty range for randint()"));
                }
                let span = (b as i128 - a as i128 + 1) as u128;
                let r = (self.next_rand() as u128) % span;
                Ok(Val::Int((a as i128 + r as i128) as i64))
            }
            "random.choice" => {
                let items = pos
                    .first()
                    .ok_or_else(|| PyErr::new("TypeError", "choice() expects 1 argument"))?
                    .to_iter()?;
                if items.is_empty() {
                    return Err(PyErr::new(
                        "IndexError",
                        "cannot choose from an empty sequence",
                    ));
                }
                let idx = (self.next_rand() as usize) % items.len();
                Ok(items[idx].clone())
            }
            "random.shuffle" => {
                let mut items = pos
                    .first()
                    .ok_or_else(|| PyErr::new("TypeError", "shuffle() expects 1 argument"))?
                    .to_iter()?;
                for i in (1..items.len()).rev() {
                    let j = (self.next_rand() as usize) % (i + 1);
                    items.swap(i, j);
                }
                Ok(Val::List(items))
            }
            "random.random" => {
                let f = ((self.next_rand() >> 11) as f64) * (1.0 / ((1u64 << 53) as f64));
                Ok(Val::Float(f))
            }
            "dict.fromkeys" | "OrderedDict.fromkeys" | "collections.OrderedDict.fromkeys" => {
                let keys = pos
                    .first()
                    .ok_or_else(|| PyErr::new("TypeError", "fromkeys() missing iterable"))?
                    .to_iter()?;
                let val = pos.get(1).cloned().unwrap_or(Val::None);
                let mut d = Val::Dict(Vec::with_capacity(keys.len()));
                for k in keys {
                    d.dict_set(k.to_str(), val.clone());
                }
                Ok(d)
            }
            "str.maketrans" => {
                let mut entries: Vec<(String, Val)> = Vec::new();
                match pos.as_slice() {
                    [Val::Dict(m)] => {
                        for (k, v) in m {
                            entries.push((k.clone(), v.clone()));
                        }
                    }
                    [Val::Str(from), Val::Str(to)] => {
                        let fc: Vec<char> = from.chars().collect();
                        let tc: Vec<char> = to.chars().collect();
                        if fc.len() != tc.len() {
                            return Err(PyErr::new(
                                "ValueError",
                                "the first two maketrans arguments must have equal length",
                            ));
                        }
                        for (a, b) in fc.into_iter().zip(tc) {
                            entries.push((a.to_string(), Val::Str(b.to_string())));
                        }
                    }
                    [Val::Str(from), Val::Str(to), Val::Str(del)] => {
                        let fc: Vec<char> = from.chars().collect();
                        let tc: Vec<char> = to.chars().collect();
                        if fc.len() != tc.len() {
                            return Err(PyErr::new(
                                "ValueError",
                                "the first two maketrans arguments must have equal length",
                            ));
                        }
                        for (a, b) in fc.into_iter().zip(tc) {
                            entries.push((a.to_string(), Val::Str(b.to_string())));
                        }
                        for c in del.chars() {
                            entries.push((c.to_string(), Val::None));
                        }
                    }
                    _ => return Err(PyErr::new("TypeError", "invalid str.maketrans() arguments")),
                }
                Ok(Val::Dict(entries))
            }
            "bytes.fromhex" | "bytearray.fromhex" => {
                let raw = pos.first().map(Val::to_str).unwrap_or_default();
                let clean: Vec<u8> = raw.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
                if clean.len() % 2 != 0 {
                    return Err(PyErr::new(
                        "ValueError",
                        "non-hexadecimal number found in fromhex()",
                    ));
                }
                let mut out = Vec::with_capacity(clean.len() / 2);
                for pair in clean.chunks_exact(2) {
                    let s = std::str::from_utf8(pair)
                        .map_err(|_| PyErr::new("ValueError", "invalid hex"))?;
                    let b = u8::from_str_radix(s, 16)
                        .map_err(|_| PyErr::new("ValueError", "invalid hex"))?;
                    out.push(b);
                }
                Ok(Val::Bytes(out))
            }
            "int.from_bytes" => {
                let raw = match pos.first() {
                    Some(Val::Bytes(b)) => b.clone(),
                    Some(Val::List(v)) => v
                        .iter()
                        .map(|x| x.to_int().map(|n| (n & 0xff) as u8))
                        .collect::<PyRes<Vec<u8>>>()?,
                    _ => return Err(PyErr::new("TypeError", "int.from_bytes() expects bytes")),
                };
                let order = pos
                    .get(1)
                    .or_else(|| kw_get(&kw, "byteorder"))
                    .map(Val::to_str)
                    .unwrap_or_else(|| "big".into());
                let signed = kw_get(&kw, "signed")
                    .or_else(|| pos.get(2))
                    .is_some_and(Val::truthy);
                let mut acc: i128 = 0;
                if order == "little" {
                    for &b in raw.iter().rev() {
                        acc = (acc << 8) | (b as i128);
                    }
                } else {
                    for &b in &raw {
                        acc = (acc << 8) | (b as i128);
                    }
                }
                if signed && !raw.is_empty() && raw.len() <= 15 {
                    let bits = (raw.len() * 8) as u32;
                    let sign_bit = 1i128 << (bits - 1);
                    if (acc & sign_bit) != 0 {
                        acc -= 1i128 << bits;
                    }
                }
                Ok(Val::Int(acc as i64))
            }
            "float.fromhex" => {
                let s = pos.first().map(Val::to_str).unwrap_or_default();
                let f = s.trim().parse::<f64>().unwrap_or(0.0);
                Ok(Val::Float(f))
            }
            "os.urandom" => {
                let n = pos
                    .first()
                    .and_then(|v| v.to_int().ok())
                    .unwrap_or(0)
                    .clamp(0, 65536) as usize;
                let mut out = Vec::with_capacity(n);
                while out.len() < n {
                    let r = self.next_rand().to_le_bytes();
                    let take = (n - out.len()).min(8);
                    out.extend_from_slice(&r[..take]);
                }
                Ok(Val::Bytes(out))
            }
            "asyncio.Semaphore"
            | "asyncio.BoundedSemaphore"
            | "asyncio.Lock"
            | "threading.Lock"
            | "threading.RLock"
            | "threading.Semaphore" => Ok(Val::obj("AsyncLock", vec![])),
            "asyncio.Event" | "threading.Event" => Ok(Val::obj(
                "AsyncEvent",
                vec![("is_set_flag", Val::Bool(false))],
            )),
            "asyncio.Queue" => Ok(Val::obj(
                "AsyncQueue",
                vec![("items", Val::List(Vec::new()))],
            )),
            "asyncio.ensure_future" => Ok(Val::obj(
                "Task",
                vec![("value", pos.into_iter().next().unwrap_or(Val::None))],
            )),
            "asyncio.shield" => Ok(pos.into_iter().next().unwrap_or(Val::None)),
            "asyncio.current_task" => Ok(Val::None),
            "asyncio.gather" => Ok(Val::List(pos)),
            "asyncio.wait_for" => Ok(pos.into_iter().next().unwrap_or(Val::None)),
            "datetime.datetime.now"
            | "datetime.datetime.utcnow"
            | "datetime.datetime.fromtimestamp" => {
                let time = if name.ends_with(".fromtimestamp") {
                    pos.first()
                        .cloned()
                        .ok_or_else(|| PyErr::new("TypeError", "missing timestamp"))?
                } else {
                    self.rpc(Val::Dict(vec![("op".into(), Val::Str("time".into()))]))?
                        .get_attr("now")?
                };
                Ok(Val::obj("DateTime", vec![("timestamp", time)]))
            }
            "cachetools.TTLCache" => {
                let max = pos
                    .first()
                    .or_else(|| kw_get(&kw, "maxsize"))
                    .ok_or_else(|| PyErr::new("TypeError", "missing maxsize"))?
                    .to_int()?;
                let ttl = pos
                    .get(1)
                    .or_else(|| kw_get(&kw, "ttl"))
                    .ok_or_else(|| PyErr::new("TypeError", "missing ttl"))?
                    .to_float()?;
                if pos.len() > 2
                    || kw
                        .iter()
                        .any(|(key, _)| !matches!(key.as_str(), "ttl" | "maxsize"))
                {
                    return Err(PyErr::new(
                        "NotImplementedError",
                        "custom TTLCache parameters",
                    ));
                }
                Ok(Val::obj(
                    "TTLCache",
                    vec![("maxsize", Val::Int(max)), ("ttl", Val::Float(ttl))],
                ))
            }
            "time.time" => {
                if let Ok(resp) = self.rpc(Val::dict(vec![(
                    Val::Str("op".into()),
                    Val::Str("time".into()),
                )])) {
                    if let Some(t) = resp
                        .dict_get("time")
                        .or_else(|| resp.dict_get("now"))
                        .or_else(|| resp.dict_get("ts"))
                    {
                        if let Ok(f) = t.to_float() {
                            return Ok(Val::Float(f));
                        }
                    }
                    if let Ok(f) = resp.to_float() {
                        return Ok(Val::Float(f));
                    }
                }
                let fallback = self
                    .ctx
                    .dict_get("now")
                    .or_else(|| self.ctx.dict_get("time"))
                    .and_then(|v| v.to_float().ok())
                    .unwrap_or(0.0);
                Ok(Val::Float(fallback))
            }
            #[cfg(not(rt_no_http))]
            "aiohttp.TCPConnector" => {
                let limit = kw_get(&kw, "limit").cloned().unwrap_or(Val::Int(100));
                Ok(Val::obj(
                    "TCPConnector",
                    vec![("closed", Val::Bool(false)), ("limit", limit)],
                ))
            }
            #[cfg(not(rt_no_http))]
            "aiohttp.ClientSession"
            | "httpx.Client"
            | "httpx.AsyncClient"
            | "requests.Session"
            | "cloudscraper.create_scraper" => {
                if name == "cloudscraper.create_scraper" && (!kw.is_empty() || !pos.is_empty()) {
                    return Err(PyErr::new(
                        "NotImplementedError",
                        "only standard HTTP session supported",
                    ));
                }
                if kw_get(&kw, "connector")
                    .and_then(|v| v.dict_get("closed"))
                    .is_some_and(Val::truthy)
                {
                    return Err(PyErr::new("RuntimeError", "Connector is closed"));
                }
                let headers = kw_get(&kw, "headers")
                    .cloned()
                    .unwrap_or_else(|| Val::Dict(Vec::new()));
                let timeout = kw_get(&kw, "timeout").cloned().unwrap_or(Val::None);
                let proxy = kw_get(&kw, "proxy")
                    .or_else(|| kw_get(&kw, "proxies"))
                    .cloned()
                    .or_else(|| {
                        kw_get(&kw, "connector")
                            .and_then(|c| c.dict_get("url"))
                            .cloned()
                    })
                    .unwrap_or(Val::None);
                Ok(Val::obj(
                    "HttpSession",
                    vec![("headers", headers), ("timeout", timeout), ("proxy", proxy)],
                ))
            }
            #[cfg(not(rt_no_http))]
            "aiohttp_socks.ProxyConnector" | "aiohttp_proxy.ProxyConnector" => {
                let url = pos
                    .first()
                    .or_else(|| kw_get(&kw, "url"))
                    .map(Val::to_str)
                    .unwrap_or_default();
                Ok(Val::obj("ProxyConnector", vec![("url", Val::Str(url))]))
            }
            #[cfg(not(rt_no_http))]
            "aiohttp_socks.ProxyConnector.from_url" | "aiohttp_proxy.ProxyConnector.from_url" => {
                let url = pos
                    .first()
                    .or_else(|| kw_get(&kw, "url"))
                    .map(Val::to_str)
                    .unwrap_or_default();
                Ok(Val::obj("ProxyConnector", vec![("url", Val::Str(url))]))
            }
            #[cfg(not(rt_no_http))]
            "aiohttp.FormData" => Ok(Val::obj(
                "FormData",
                vec![("fields", Val::List(Vec::new()))],
            )),
            #[cfg(not(rt_no_http))]
            "aiohttp.ClientTimeout" => {
                let total = kw_get(&kw, "total")
                    .or_else(|| pos.first())
                    .cloned()
                    .unwrap_or(Val::None);
                Ok(Val::obj("ClientTimeout", vec![("total", total)]))
            }
            #[cfg(not(rt_no_media))]
            "shutil.which" | "imageio_ffmpeg.get_ffmpeg_exe" => {
                let tool = if name == "shutil.which" {
                    pos.first().map(Val::to_str).unwrap_or_default()
                } else {
                    "ffmpeg".into()
                };
                let result = self.rpc(Val::Dict(vec![
                    ("op".into(), Val::Str("media_which".into())),
                    ("tool".into(), Val::Str(tool.clone())),
                ]))?;
                Ok(if result.get_attr("available")?.truthy() {
                    Val::Str(tool)
                } else {
                    Val::None
                })
            }
            #[cfg(not(rt_no_media))]
            "subprocess.run"
            | "subprocess.check_call"
            | "subprocess.check_output"
            | "asyncio.create_subprocess_exec" => {
                let flag = |k: &str| kw_get(&kw, k).is_some_and(Val::truthy);
                if flag("shell") || flag("input") || flag("executable") {
                    return Err(PyErr::new(
                        "ValueError",
                        "only media argument lists are supported",
                    ));
                }
                let args = if name == "asyncio.create_subprocess_exec" {
                    Val::List(pos)
                } else {
                    pos.first()
                        .or_else(|| kw_get(&kw, "args"))
                        .cloned()
                        .unwrap_or(Val::None)
                };
                let Val::List(args) = args else {
                    return Err(PyErr::new("TypeError", "expected argument list"));
                };
                let result = self.rpc(Val::Dict(vec![
                    ("op".into(), Val::Str("media_run".into())),
                    (
                        "args".into(),
                        Val::List(args.into_iter().map(|v| Val::Str(v.to_str())).collect()),
                    ),
                ]))?;
                let code = result.get_attr("returncode")?;
                let stream = |key: &str| -> PyRes<Val> {
                    let text = result.get_attr(key)?.to_str();
                    Ok(
                        if flag("text") || flag("encoding") || flag("universal_newlines") {
                            Val::Str(text)
                        } else {
                            Val::Bytes(text.into_bytes())
                        },
                    )
                };
                if code.truthy() && (flag("check") || name.starts_with("subprocess.check_")) {
                    return Err(PyErr::new(
                        "CalledProcessError",
                        result.get_attr("stderr")?.to_str(),
                    ));
                }
                match name {
                    "subprocess.check_call" => Ok(code),
                    "subprocess.check_output" => stream("stdout"),
                    _ => Ok(Val::obj(
                        "MediaProcess",
                        vec![
                            ("returncode", code),
                            ("stdout", stream("stdout")?),
                            ("stderr", stream("stderr")?),
                        ],
                    )),
                }
            }
            #[cfg(not(rt_no_http))]
            "requests.get" | "requests.post" | "requests.put" | "requests.patch"
            | "requests.head" | "requests.delete" | "httpx.get" | "httpx.post" | "httpx.put"
            | "httpx.delete" | "httpx.patch" | "httpx.head" => {
                let method = name.split_once('.').unwrap().1;
                let session = Val::obj(
                    "HttpSession",
                    vec![("headers", Val::Dict(Vec::new())), ("timeout", Val::None)],
                );
                self.call_http_session_method(&session, method, pos, kw)
            }
            #[cfg(not(rt_no_files))]
            "shutil.rmtree" => {
                if let Some(p) = pos.first().map(Val::to_str)
                    && p.starts_with("@tmp_")
                {
                    let _ = self.rpc(Val::dict(vec![
                        (Val::Str("op".into()), Val::Str("remove_file".into())),
                        (Val::Str("token".into()), Val::Str(p)),
                    ]));
                }
                Ok(Val::None)
            }
            #[cfg(not(rt_no_files))]
            "os.path.basename" => {
                let p = pos.first().map(Val::to_str).unwrap_or_default();
                let trimmed = p.trim_end_matches(['/', '\\']);
                let base = trimmed
                    .rsplit_once(['/', '\\'])
                    .map(|(_, b)| b)
                    .unwrap_or(trimmed);
                Ok(Val::Str(base.to_owned()))
            }
            #[cfg(not(rt_no_files))]
            "os.path.join" => {
                let mut out = String::new();
                for part in pos {
                    let s = part.to_str();
                    if s.is_empty() {
                        continue;
                    }
                    if s.starts_with('/') {
                        out = s;
                    } else if out.is_empty() || out.ends_with('/') {
                        out.push_str(&s);
                    } else {
                        out.push('/');
                        out.push_str(&s);
                    }
                }
                Ok(Val::Str(out))
            }
            #[cfg(not(rt_no_files))]
            "os.path.splitext" => {
                let p = pos.first().map(Val::to_str).unwrap_or_default();
                let sep_idx = p.rfind(['/', '\\']).map(|i| i + 1).unwrap_or(0);
                let tail = &p[sep_idx..];
                if let Some(dot) = tail.rfind('.') {
                    if dot > 0 && !tail[..dot].chars().all(|c| c == '.') {
                        let split_at = sep_idx + dot;
                        return Ok(Val::List(vec![
                            Val::Str(p[..split_at].to_owned()),
                            Val::Str(p[split_at..].to_owned()),
                        ]));
                    }
                }
                Ok(Val::List(vec![Val::Str(p), Val::Str(String::new())]))
            }
            #[cfg(not(rt_no_files))]
            "os.path.exists" | "os.path.isfile" => {
                let p = pos.first().map(Val::to_str).unwrap_or_default();
                if p.is_empty() {
                    return Ok(Val::Bool(false));
                }
                if let Ok(resp) = self.rpc(Val::dict(vec![
                    (Val::Str("op".into()), Val::Str("file_exists".into())),
                    (Val::Str("path".into()), Val::Str(p)),
                ])) {
                    if let Some(b) = resp.dict_get("exists") {
                        return Ok(Val::Bool(b.truthy()));
                    }
                    return Ok(Val::Bool(resp.truthy()));
                }
                Ok(Val::Bool(false))
            }
            #[cfg(not(rt_no_files))]
            "os.path.expanduser" => {
                let p = pos.first().map(Val::to_str).unwrap_or_default();
                if p == "~" {
                    Ok(Val::Str("/tmp".into()))
                } else if let Some(rest) = p.strip_prefix("~/") {
                    Ok(Val::Str(format!("/tmp/{rest}")))
                } else {
                    Ok(Val::Str(p))
                }
            }
            #[cfg(not(rt_no_files))]
            "os.path.abspath" => {
                let p = pos.first().map(Val::to_str).unwrap_or_default();
                if p.starts_with('/') {
                    Ok(Val::Str(p))
                } else {
                    Ok(Val::Str(format!("/tmp/{p}")))
                }
            }
            #[cfg(not(rt_no_files))]
            "os.remove" | "os.unlink" => {
                let p = pos.first().map(Val::to_str).unwrap_or_default();
                let _ = self.rpc(Val::dict(vec![
                    (Val::Str("op".into()), Val::Str("remove_file".into())),
                    (Val::Str("path".into()), Val::Str(p)),
                ]));
                Ok(Val::None)
            }
            #[cfg(not(rt_no_files))]
            "os.close" => Ok(Val::None),
            #[cfg(not(rt_no_files))]
            "tempfile.mkstemp" => {
                let suffix = kw_get(&kw, "suffix")
                    .or_else(|| pos.first())
                    .map(Val::to_str)
                    .unwrap_or_default();
                let prefix = kw_get(&kw, "prefix")
                    .or_else(|| pos.get(1))
                    .map(Val::to_str)
                    .unwrap_or_else(|| "tmp".into());
                self.temp_seq += 1;
                let fd = (100 + self.temp_seq) as i64;
                let path = match self.rpc(Val::dict(vec![
                    (Val::Str("op".into()), Val::Str("mkstemp".into())),
                    (Val::Str("suffix".into()), Val::Str(suffix.clone())),
                    (Val::Str("prefix".into()), Val::Str(prefix.clone())),
                ])) {
                    Ok(resp) => resp
                        .dict_get("path")
                        .or_else(|| resp.dict_get("token"))
                        .map(Val::to_str)
                        .unwrap_or_else(|| format!("/tmp/{prefix}_{}{suffix}", self.temp_seq)),
                    Err(_) => format!("/tmp/{prefix}_{}{suffix}", self.temp_seq),
                };
                Ok(Val::List(vec![Val::Int(fd), Val::Str(path)]))
            }
            #[cfg(not(rt_no_files))]
            "tempfile.NamedTemporaryFile" => {
                let mode = kw_get(&kw, "mode")
                    .or_else(|| pos.first())
                    .map(Val::to_str)
                    .unwrap_or_else(|| "w+b".into());
                let suffix = kw_get(&kw, "suffix").map(Val::to_str).unwrap_or_default();
                let prefix = kw_get(&kw, "prefix")
                    .map(Val::to_str)
                    .unwrap_or_else(|| "tmp".into());
                self.temp_seq += 1;
                let path = match self.rpc(Val::dict(vec![
                    (Val::Str("op".into()), Val::Str("mkstemp".into())),
                    (Val::Str("suffix".into()), Val::Str(suffix.clone())),
                    (Val::Str("prefix".into()), Val::Str(prefix.clone())),
                ])) {
                    Ok(resp) => resp
                        .dict_get("path")
                        .or_else(|| resp.dict_get("token"))
                        .map(Val::to_str)
                        .unwrap_or_else(|| format!("/tmp/{prefix}_{}{suffix}", self.temp_seq)),
                    Err(_) => format!("/tmp/{prefix}_{}{suffix}", self.temp_seq),
                };
                Ok(Val::obj(
                    "FileHandle",
                    vec![
                        ("token", Val::Str(path.clone())),
                        ("path", Val::Str(path.clone())),
                        ("name", Val::Str(path)),
                        ("mode", Val::Str(mode)),
                        ("encoding", Val::Str("utf-8".into())),
                    ],
                ))
            }
            #[cfg(not(rt_no_files))]
            "tempfile.TemporaryDirectory" => {
                self.temp_seq += 1;
                let path = format!("/tmp/ratko_dir_{}", self.temp_seq);
                Ok(Val::obj(
                    "TempDir",
                    vec![("path", Val::Str(path.clone())), ("name", Val::Str(path))],
                ))
            }
            "logging.basicConfig" => {
                if let Some(level) = kw_get(&kw, "level") {
                    self.set_global("__logging_level", level.clone());
                }
                Ok(Val::None)
            }
            "logging.StreamHandler" => {
                Ok(Val::obj("StreamHandler", vec![("formatter", Val::None)]))
            }
            "logging.Formatter" => Ok(Val::obj(
                "Formatter",
                vec![(
                    "fmt",
                    pos.first()
                        .or_else(|| kw_get(&kw, "fmt"))
                        .cloned()
                        .unwrap_or(Val::None),
                )],
            )),
            "logging.getLogger" => {
                let lname = pos
                    .first()
                    .map(Val::to_str)
                    .unwrap_or_else(|| "root".into());
                Ok(Val::obj("Logger", vec![("name", Val::Str(lname))]))
            }
            "collections.OrderedDict"
            | "OrderedDict"
            | "collections.defaultdict"
            | "defaultdict" => {
                if name.contains("defaultdict") {
                    let rest = if pos.len() > 1 {
                        pos[1..].to_vec()
                    } else {
                        Vec::new()
                    };
                    self.call_builtin("dict", rest, kw)
                } else {
                    self.call_builtin("dict", pos, kw)
                }
            }
            "collections.Counter" | "Counter" => {
                let mut counts: Vec<(String, i64)> = Vec::new();
                if let Some(first) = pos.first() {
                    for item in first.to_iter()? {
                        let k = item.to_str();
                        if let Some((_, c)) = counts.iter_mut().find(|(ek, _)| ek == &k) {
                            *c += 1;
                        } else {
                            counts.push((k, 1));
                        }
                    }
                }
                Ok(Val::Dict(
                    counts.into_iter().map(|(k, c)| (k, Val::Int(c))).collect(),
                ))
            }
            #[cfg(not(rt_no_crypto))]
            "hashlib.md5" | "hashlib.sha1" | "hashlib.sha256" | "hashlib.sha384"
            | "hashlib.sha512" | "hashlib.new" => {
                let (alg, data_idx) = if name == "hashlib.new" {
                    (
                        pos.first()
                            .map(Val::to_str)
                            .unwrap_or_else(|| "sha256".into()),
                        1,
                    )
                } else {
                    (name.strip_prefix("hashlib.").unwrap().to_owned(), 0)
                };
                let init = match pos.get(data_idx) {
                    Some(Val::Bytes(b)) => b.clone(),
                    Some(Val::Str(s)) => s.as_bytes().to_vec(),
                    _ => Vec::new(),
                };
                Ok(Val::obj(
                    "Hasher",
                    vec![("alg", Val::Str(alg)), ("buf", Val::Bytes(init))],
                ))
            }
            #[cfg(not(rt_no_crypto))]
            "hmac.new" => {
                let key = match pos.first().or_else(|| kw_get(&kw, "key")) {
                    Some(Val::Bytes(b)) => b.clone(),
                    Some(Val::Str(s)) => s.as_bytes().to_vec(),
                    _ => Vec::new(),
                };
                let msg = match pos.get(1).or_else(|| kw_get(&kw, "msg")) {
                    Some(Val::Bytes(b)) => b.clone(),
                    Some(Val::Str(s)) => s.as_bytes().to_vec(),
                    _ => Vec::new(),
                };
                let alg = pos
                    .get(2)
                    .or_else(|| kw_get(&kw, "digestmod"))
                    .map(|v| {
                        let s = v.to_str();
                        s.rsplit('.')
                            .next()
                            .unwrap_or("sha256")
                            .to_ascii_lowercase()
                    })
                    .unwrap_or_else(|| "sha256".into());
                Ok(Val::obj(
                    "Hasher",
                    vec![
                        ("alg", Val::Str(alg)),
                        ("buf", Val::Bytes(msg)),
                        ("hmac_key", Val::Bytes(key)),
                    ],
                ))
            }
            #[cfg(not(rt_no_crypto))]
            "hmac.compare_digest" => {
                let a = pos.first().cloned().unwrap_or(Val::None);
                let b = pos.get(1).cloned().unwrap_or(Val::None);
                Ok(Val::Bool(a.py_eq(&b)))
            }
            #[cfg(not(rt_no_crypto))]
            "base64.b64encode" => {
                let b = match pos.first() {
                    Some(Val::Bytes(b)) => b.clone(),
                    Some(Val::Str(s)) => s.as_bytes().to_vec(),
                    _ => Vec::new(),
                };
                Ok(Val::Bytes(base64_encode(&b).into_bytes()))
            }
            #[cfg(not(rt_no_crypto))]
            "base64.b64decode" => {
                let s = pos.first().map(Val::to_str).unwrap_or_default();
                Ok(Val::Bytes(base64_decode(&s)))
            }
            #[cfg(not(rt_no_shlex))]
            "shlex.split" => {
                let s = pos.first().map(Val::to_str).unwrap_or_default();
                let mut out = Vec::new();
                let mut cur = String::new();
                let mut quote: Option<char> = None;
                let mut escaped = false;
                let mut in_token = false;
                for ch in s.chars() {
                    if escaped {
                        cur.push(ch);
                        escaped = false;
                        in_token = true;
                        continue;
                    }
                    if ch == '\\' && quote != Some('\'') {
                        escaped = true;
                        continue;
                    }
                    if let Some(q) = quote {
                        if ch == q {
                            quote = None;
                        } else {
                            cur.push(ch);
                        }
                        in_token = true;
                    } else if ch == '\'' || ch == '"' {
                        quote = Some(ch);
                        in_token = true;
                    } else if ch.is_whitespace() {
                        if in_token {
                            out.push(Val::Str(std::mem::take(&mut cur)));
                            in_token = false;
                        }
                    } else {
                        cur.push(ch);
                        in_token = true;
                    }
                }
                if in_token {
                    out.push(Val::Str(cur));
                }
                Ok(Val::List(out))
            }
            "asyncio.create_task" => {
                let v = pos.into_iter().next().unwrap_or(Val::None);
                Ok(Val::obj("Task", vec![("value", v)]))
            }
            _ => Err(PyErr::new("NameError", format!("unknown builtin '{name}'"))),
        }
    }
}

// ============================================================================
// Helpers for Methods & Builtins
// ============================================================================

fn kw_get<'a>(kw: &'a [(String, Val)], key: &str) -> Option<&'a Val> {
    kw.iter().rev().find(|(k, _)| k == key).map(|(_, v)| v)
}

fn coerce_config_val(raw: Val, default: Option<&Val>) -> Val {
    match (&raw, default) {
        (Val::Str(s), Some(Val::Bool(_))) => {
            let l = s.trim().to_ascii_lowercase();
            Val::Bool(match l.as_str() {
                "true" | "1" | "yes" | "on" => true,
                "false" | "0" | "no" | "off" | "" => false,
                _ => !l.is_empty(),
            })
        }
        (Val::Str(s), Some(Val::Int(_))) => s
            .trim()
            .parse::<i64>()
            .map(Val::Int)
            .unwrap_or_else(|_| default.cloned().unwrap_or(raw)),
        (Val::Str(s), Some(Val::Float(_))) => s
            .trim()
            .parse::<f64>()
            .map(Val::Float)
            .unwrap_or_else(|_| default.cloned().unwrap_or(raw)),
        (Val::Str(s), Some(Val::List(_))) => {
            let trimmed = s.trim();
            if trimmed.starts_with('[') {
                if let Ok(v @ Val::List(_)) = json_parse(trimmed) {
                    return v;
                }
            }
            if trimmed.is_empty() {
                Val::List(Vec::new())
            } else {
                Val::List(
                    trimmed
                        .split(',')
                        .map(|p| Val::Str(p.trim().to_owned()))
                        .collect(),
                )
            }
        }
        (Val::Str(s), Some(Val::Dict(_))) => {
            let trimmed = s.trim();
            if trimmed.starts_with('{') {
                if let Ok(v @ Val::Dict(_)) = json_parse(trimmed) {
                    return v;
                }
            }
            default.cloned().unwrap_or(raw)
        }
        (Val::Str(s), None) => {
            let l = s.trim().to_ascii_lowercase();
            if l == "true" {
                Val::Bool(true)
            } else if l == "false" {
                Val::Bool(false)
            } else {
                raw
            }
        }
        _ => raw,
    }
}

fn build_message_obj(src: &Val, ctx: &Val, is_reply: bool) -> Val {
    let id = src
        .dict_get("msg_id")
        .or_else(|| src.dict_get("id"))
        .cloned()
        .unwrap_or(Val::Int(0));
    let chat_id = src
        .dict_get("chat_id")
        .or_else(|| ctx.dict_get("chat_id"))
        .cloned()
        .unwrap_or(Val::Int(0));
    let sender_id = src
        .dict_get("sender_id")
        .or_else(|| src.dict_get("from_id"))
        .cloned()
        .unwrap_or(Val::Int(0));
    let out = src.dict_get("out").map(Val::truthy).unwrap_or(!is_reply);
    let raw_text = src
        .dict_get("raw_text")
        .or_else(|| src.dict_get("text"))
        .map(|v| {
            if matches!(v, Val::None) {
                String::new()
            } else {
                v.to_str()
            }
        })
        .unwrap_or_default();
    let text = src
        .dict_get("text")
        .or_else(|| src.dict_get("raw_text"))
        .map(|v| {
            if matches!(v, Val::None) {
                String::new()
            } else {
                v.to_str()
            }
        })
        .unwrap_or_else(|| raw_text.clone());
    let reply_to_msg_id = src
        .dict_get("reply_to_msg_id")
        .or_else(|| {
            src.dict_get("reply_to")
                .and_then(|h| h.dict_get("reply_to_msg_id"))
        })
        .cloned()
        .or_else(|| {
            if !is_reply {
                ctx.dict_get("reply")
                    .and_then(|r| r.dict_get("id").or_else(|| r.dict_get("msg_id")))
                    .cloned()
            } else {
                None
            }
        })
        .unwrap_or(Val::None);
    let is_private = src
        .dict_get("is_private")
        .or_else(|| ctx.dict_get("is_private"))
        .map(Val::truthy)
        .unwrap_or(false);
    let has_reply = src
        .dict_get("has_reply")
        .map(Val::truthy)
        .unwrap_or_else(|| {
            reply_to_msg_id.truthy()
                || (!is_reply && ctx.dict_get("reply").is_some_and(Val::truthy))
        });
    let media_kind = |prefix: &str| {
        if src
            .dict_get("mime_type")
            .is_some_and(|m| m.to_str().starts_with(prefix))
        {
            Val::obj(
                "Document",
                vec![
                    ("_is_reply", Val::Bool(is_reply)),
                    ("mime_type", src.dict_get("mime_type").unwrap().clone()),
                ],
            )
        } else {
            Val::None
        }
    };
    let has_photo = src
        .dict_get("has_photo")
        .map(Val::truthy)
        .unwrap_or_else(|| src.dict_get("photo").is_some_and(Val::truthy));
    let photo = if has_photo {
        src.dict_get("photo")
            .filter(|v| v.truthy() && !matches!(v, Val::Bool(_)))
            .cloned()
            .unwrap_or_else(|| Val::obj("Photo", vec![]))
    } else {
        Val::None
    };

    let file = if let Some(f) = src.dict_get("file") {
        if f.truthy() {
            let fname = f
                .dict_get("name")
                .cloned()
                .unwrap_or_else(|| Val::Str(String::new()));
            let fsize = f.dict_get("size").cloned().unwrap_or(Val::Int(0));
            let fid = f
                .dict_get("id")
                .cloned()
                .unwrap_or_else(|| Val::Str(String::new()));
            let fmime = f
                .dict_get("mime_type")
                .cloned()
                .unwrap_or_else(|| Val::Str(String::new()));
            let fext = f
                .dict_get("ext")
                .cloned()
                .unwrap_or_else(|| Val::Str(String::new()));
            Val::obj(
                "File",
                vec![
                    ("name", fname),
                    ("size", fsize),
                    ("id", fid),
                    ("mime_type", fmime),
                    ("ext", fext),
                ],
            )
        } else {
            Val::None
        }
    } else if src.dict_get("file_name").is_some()
        || src.dict_get("file_size").is_some()
        || src.dict_get("file_id").is_some()
    {
        Val::obj(
            "File",
            vec![
                (
                    "name",
                    src.dict_get("file_name")
                        .cloned()
                        .unwrap_or_else(|| Val::Str(String::new())),
                ),
                (
                    "size",
                    src.dict_get("file_size").cloned().unwrap_or(Val::Int(0)),
                ),
                (
                    "id",
                    src.dict_get("file_id")
                        .cloned()
                        .unwrap_or_else(|| Val::Str(String::new())),
                ),
            ],
        )
    } else {
        Val::None
    };

    let media = if let Some(m) = src.dict_get("media") {
        if m.truthy() {
            if matches!(m, Val::Bool(true)) {
                Val::obj("Media", vec![])
            } else {
                m.clone()
            }
        } else if has_photo || file.truthy() {
            Val::obj("Media", vec![])
        } else {
            Val::None
        }
    } else if has_photo || file.truthy() {
        Val::obj("Media", vec![])
    } else {
        Val::None
    };

    let peer_id = if is_private {
        Val::obj("PeerUser", vec![("user_id", chat_id.clone())])
    } else {
        Val::obj(
            "PeerChat",
            vec![
                ("chat_id", chat_id.clone()),
                ("channel_id", chat_id.clone()),
            ],
        )
    };
    let chat_title = src
        .dict_get("chat_title")
        .or_else(|| ctx.dict_get("chat_title"))
        .cloned()
        .unwrap_or_else(|| Val::Str(String::new()));
    let chat = match src.dict_get("chat") {
        Some(Val::Dict(v)) => Val::Obj(
            if is_private { "User" } else { "Chat" }.into(),
            v.clone().into(),
        ),
        _ => Val::obj(
            if is_private { "User" } else { "Chat" },
            vec![("id", chat_id.clone()), ("title", chat_title)],
        ),
    };
    let sender = match src.dict_get("sender") {
        Some(Val::Dict(fields)) => Val::Obj(
            if fields.iter().any(|(k, _)| k == "title") {
                "Channel"
            } else {
                "User"
            }
            .into(),
            fields.clone().into(),
        ),
        _ => Val::None,
    };
    let is_channel = chat_id.to_int().is_ok_and(|id| id < -1000000000000);
    let date = src.dict_get("date").cloned().unwrap_or(Val::Int(0));

    Val::obj(
        "Message",
        vec![
            ("id", id),
            ("chat_id", chat_id),
            ("sender_id", sender_id.clone()),
            ("sender", sender),
            (
                "is_group",
                src.dict_get("is_group")
                    .cloned()
                    .unwrap_or(Val::Bool(!is_private)),
            ),
            ("is_channel", Val::Bool(is_channel)),
            (
                "grouped_id",
                src.dict_get("grouped_id").cloned().unwrap_or(Val::None),
            ),
            (
                "from_id",
                Val::obj("PeerUser", vec![("user_id", sender_id)]),
            ),
            ("out", Val::Bool(out)),
            ("raw_text", Val::Str(raw_text.clone())),
            ("text", Val::Str(text)),
            ("message", Val::Str(raw_text)),
            ("reply_to_msg_id", reply_to_msg_id),
            (
                "reply_to",
                src.dict_get("reply_to").cloned().unwrap_or(Val::None),
            ),
            ("is_private", Val::Bool(is_private)),
            ("has_reply", Val::Bool(has_reply)),
            ("is_reply", Val::Bool(has_reply)),
            ("has_photo", Val::Bool(has_photo)),
            ("photo", photo),
            ("video", media_kind("video/")),
            (
                "gif",
                if src.dict_get("animated").is_some_and(Val::truthy) {
                    media_kind("")
                } else {
                    media_kind("image/gif")
                },
            ),
            ("audio", media_kind("audio/")),
            ("media", media),
            ("to_id", peer_id.clone()),
            ("input_chat", peer_id.clone()),
            ("peer_id", peer_id),
            (
                "mentioned",
                src.dict_get("mentioned")
                    .cloned()
                    .unwrap_or(Val::Bool(false)),
            ),
            (
                "silent",
                src.dict_get("silent").cloned().unwrap_or(Val::Bool(false)),
            ),
            (
                "entities",
                src.dict_get("entities")
                    .cloned()
                    .unwrap_or_else(|| Val::List(vec![])),
            ),
            ("chat", chat),
            ("client", Val::obj("Client", vec![])),
            ("file", file.clone()),
            ("document", file),
            ("date", date),
            ("_is_reply", Val::Bool(is_reply)),
        ],
    )
}

fn wrap_entity_obj(kind: &str, src: &Val) -> Val {
    let mut fields = match src {
        Val::Dict(_) | Val::Obj(_, _) => src.fields().to_vec(),
        _ => Vec::new(),
    };
    let ensure = |fields: &mut Vec<(String, Val)>, k: &str, def: Val| {
        if !fields.iter().any(|(ek, _)| ek == k) {
            fields.push((k.to_owned(), def));
        }
    };
    ensure(&mut fields, "id", Val::Int(0));
    ensure(&mut fields, "username", Val::None);
    if kind == "User" {
        ensure(&mut fields, "first_name", Val::Str(String::new()));
        ensure(&mut fields, "last_name", Val::None);
    } else {
        ensure(&mut fields, "title", Val::Str(String::new()));
    }
    Val::Obj(kind.to_owned(), fields.into())
}

fn extract_entity_id(v: &Val) -> Val {
    match v {
        Val::Obj(_, _) | Val::Dict(_) => v
            .dict_get("id")
            .or_else(|| v.dict_get("chat_id"))
            .or_else(|| v.dict_get("user_id"))
            .or_else(|| v.dict_get("channel_id"))
            .cloned()
            .unwrap_or_else(|| v.clone()),
        _ => v.clone(),
    }
}

fn extract_msg_id(v: &Val) -> Val {
    match v {
        Val::Obj(_, _) | Val::Dict(_) => v.dict_get("id").cloned().unwrap_or(Val::Int(0)),
        _ => v.clone(),
    }
}

fn normalize_msg_ids(v: Val) -> Vec<Val> {
    match v {
        Val::List(items) => items.iter().map(extract_msg_id).collect(),
        Val::None => Vec::new(),
        other => vec![extract_msg_id(&other)],
    }
}

fn attach_file_param(req: &mut Val, file: &Val) {
    match file {
        Val::Obj(k, _) if k == "FileHandle" => {
            if let Some(tok) = file.dict_get("token").or_else(|| file.dict_get("path")) {
                req.dict_set("file_token".into(), tok.clone());
                req.dict_set("file".into(), tok.clone());
            }
        }
        Val::Bytes(b) => {
            req.dict_set("bytes_b64".into(), Val::Str(base64_encode(b)));
        }
        Val::Str(s) => {
            req.dict_set("file".into(), Val::Str(s.clone()));
        }
        Val::None => {}
        other => {
            req.dict_set("file".into(), other.clone());
        }
    }
}

fn extract_bytes_from_resp(resp: &Val) -> Option<Vec<u8>> {
    if let Some(Val::Str(b64)) = resp
        .dict_get("bytes_b64")
        .or_else(|| resp.dict_get("body_b64"))
        .or_else(|| resp.dict_get("data_b64"))
    {
        return Some(base64_decode(b64));
    }
    if let Some(Val::List(arr)) = resp.dict_get("bytes") {
        let mut out = Vec::with_capacity(arr.len());
        for v in arr {
            if let Ok(n) = v.to_int() {
                out.push((n & 0xff) as u8);
            }
        }
        return Some(out);
    }
    if let Some(Val::Str(s)) = resp
        .dict_get("data")
        .or_else(|| resp.dict_get("body"))
        .or_else(|| resp.dict_get("text"))
    {
        return Some(s.as_bytes().to_vec());
    }
    if let Val::Str(s) = resp {
        return Some(s.as_bytes().to_vec());
    }
    if let Val::Bytes(b) = resp {
        return Some(b.clone());
    }
    None
}

fn has_header_ci(headers: &Val, name: &str) -> bool {
    if let Val::Dict(m) = headers {
        let lower = name.to_ascii_lowercase();
        m.iter().any(|(k, _)| k.to_ascii_lowercase() == lower)
    } else {
        false
    }
}

#[cfg(not(rt_no_genai))]
fn genai_wrap_response(resp: &Val) -> Val {
    let text = resp
        .dict_get("text")
        .cloned()
        .unwrap_or_else(|| Val::Str(String::new()));
    let cands = match resp.dict_get("candidates") {
        Some(Val::List(list)) => list
            .iter()
            .map(|c| {
                let content = c.dict_get("content").unwrap_or(c);
                let parts = match content.dict_get("parts") {
                    Some(Val::List(plist)) => plist
                        .iter()
                        .map(|p| {
                            let ptext = p.dict_get("text").cloned().unwrap_or(Val::None);
                            let inline = if let Some(id) = p.dict_get("inline_data") {
                                let mime = id
                                    .dict_get("mime_type")
                                    .cloned()
                                    .unwrap_or_else(|| Val::Str("image/png".into()));
                                let bytes = id
                                    .dict_get("data_b64")
                                    .map(|v| base64_decode(&v.to_str()))
                                    .unwrap_or_default();
                                Val::obj(
                                    "GenaiBlob",
                                    vec![("mime_type", mime), ("data", Val::Bytes(bytes))],
                                )
                            } else {
                                Val::None
                            };
                            Val::obj("GenaiPart", vec![("text", ptext), ("inline_data", inline)])
                        })
                        .collect(),
                    _ => Vec::new(),
                };
                let role = content
                    .dict_get("role")
                    .cloned()
                    .unwrap_or_else(|| Val::Str("model".into()));
                Val::obj(
                    "GenaiCandidate",
                    vec![
                        (
                            "finish_reason",
                            c.dict_get("finish_reason").cloned().unwrap_or(Val::None),
                        ),
                        (
                            "content",
                            Val::obj(
                                "GenaiContent",
                                vec![("role", role), ("parts", Val::List(parts))],
                            ),
                        ),
                    ],
                )
            })
            .collect(),
        _ => Vec::new(),
    };
    let parts = cands
        .first()
        .and_then(|c| c.dict_get("content"))
        .and_then(|c| c.dict_get("parts"))
        .cloned()
        .unwrap_or_else(|| Val::List(Vec::new()));
    Val::obj(
        "GenerateContentResponse",
        vec![
            ("text", text),
            ("candidates", Val::List(cands)),
            ("parts", parts),
            (
                "usage_metadata",
                resp.dict_get("usage_metadata")
                    .cloned()
                    .unwrap_or(Val::None),
            ),
        ],
    )
}

#[cfg(not(rt_no_numpy))]
fn numpy_filled(shape: &Val, fill: &Val) -> PyRes<Val> {
    match shape {
        Val::Int(n) => {
            let n = (*n).clamp(0, 100_000) as usize;
            Ok(Val::List(vec![fill.clone(); n]))
        }
        Val::List(dims) => {
            if dims.is_empty() {
                return Ok(fill.clone());
            }
            let n = dims[0].to_int()?.clamp(0, 10_000) as usize;
            if dims.len() == 1 {
                return Ok(Val::List(vec![fill.clone(); n]));
            }
            let sub_shape = Val::List(dims[1..].to_vec());
            let mut out = Vec::with_capacity(n);
            for _ in 0..n {
                out.push(numpy_filled(&sub_shape, fill)?);
            }
            Ok(Val::List(out))
        }
        _ => Err(PyErr::new("TypeError", "invalid numpy shape")),
    }
}

#[cfg(not(rt_no_numpy))]
fn numpy_flatten(v: &Val, out: &mut Vec<f64>) -> PyRes<()> {
    match v {
        Val::List(items) => {
            for it in items {
                numpy_flatten(it, out)?;
            }
        }
        other => out.push(other.to_float()?),
    }
    Ok(())
}

#[cfg(not(rt_no_numpy))]
fn numpy_map(v: &Val, f: &dyn Fn(f64) -> f64) -> PyRes<Val> {
    match v {
        Val::List(items) => {
            let mut out = Vec::with_capacity(items.len());
            for it in items {
                out.push(numpy_map(it, f)?);
            }
            Ok(Val::List(out))
        }
        other => Ok(Val::Float(f(other.to_float()?))),
    }
}

#[cfg(not(rt_no_pil))]
fn pil_wrap_image(resp: &Val) -> Val {
    let id = resp.dict_get("id").cloned().unwrap_or(Val::Int(0));
    let w = resp.dict_get("width").cloned().unwrap_or(Val::Int(0));
    let h = resp.dict_get("height").cloned().unwrap_or(Val::Int(0));
    let mode = resp
        .dict_get("mode")
        .cloned()
        .unwrap_or_else(|| Val::Str("RGBA".into()));
    let format = resp.dict_get("format").cloned().unwrap_or(Val::None);
    Val::obj(
        "PilImage",
        vec![
            ("_id", id),
            ("width", w.clone()),
            ("height", h.clone()),
            ("size", Val::List(vec![w, h])),
            ("mode", mode),
            ("format", format),
        ],
    )
}

#[cfg(not(rt_no_http))]
fn build_http_response(resp: &Val) -> Val {
    let status = resp
        .dict_get("status")
        .or_else(|| resp.dict_get("status_code"))
        .and_then(|v| v.to_int().ok())
        .unwrap_or(200);
    let body_b64 = resp
        .dict_get("bytes_b64")
        .or_else(|| resp.dict_get("body_b64"))
        .filter(|v| !matches!(v, Val::None))
        .cloned();
    let text_val = resp
        .dict_get("body")
        .or_else(|| resp.dict_get("text"))
        .filter(|v| !matches!(v, Val::None))
        .cloned();
    let headers = resp
        .dict_get("headers")
        .cloned()
        .unwrap_or_else(|| Val::Dict(Vec::new()));
    let mut fields = vec![
        ("status".to_owned(), Val::Int(status)),
        ("status_code".to_owned(), Val::Int(status)),
        ("ok".to_owned(), Val::Bool((200..300).contains(&status))),
        ("headers".to_owned(), headers),
    ];
    if let Some(b64) = body_b64 {
        fields.push(("bytes_b64".to_owned(), b64));
        if let Some(t) = text_val {
            if t.truthy() {
                fields.push(("text".to_owned(), t));
            }
        }
    } else if let Some(t) = text_val {
        fields.push(("text".to_owned(), t));
    } else {
        fields.push(("text".to_owned(), Val::Str(String::new())));
    }
    Val::Obj("HttpResponse".to_owned(), fields.into())
}

#[cfg(not(rt_no_http))]
fn call_http_response_method(recv: &Val, name: &str) -> PyRes<Val> {
    match name {
        "__aenter__" | "__enter__" => Ok(recv.clone()),
        "__aexit__" | "__exit__" | "close" => Ok(Val::None),
        "text" => recv.get_attr("text"),
        "json" => {
            let text = recv.get_attr("text")?.to_str();
            json_parse(&text)
        }
        "read" => recv.get_attr("content"),
        "raise_for_status" => {
            let status = recv
                .dict_get("status")
                .and_then(|v| v.to_int().ok())
                .unwrap_or(200);
            if status >= 400 {
                Err(PyErr::new(
                    "HTTPError",
                    format!("HTTP error status {status}"),
                ))
            } else {
                Ok(Val::None)
            }
        }
        _ => Err(PyErr::new(
            "AttributeError",
            format!("HttpResponse has no method '{name}'"),
        )),
    }
}

#[cfg(not(rt_no_http))]
fn call_formdata_method(
    recv: &mut Val,
    name: &str,
    pos: Vec<Val>,
    kw: Vec<(String, Val)>,
) -> PyRes<Val> {
    match name {
        "add_field" => {
            let field_name = pos
                .first()
                .or_else(|| kw_get(&kw, "name"))
                .map(Val::to_str)
                .unwrap_or_default();
            let value = pos
                .get(1)
                .or_else(|| kw_get(&kw, "value"))
                .cloned()
                .unwrap_or(Val::Str(String::new()));
            let mut filename = kw_get(&kw, "filename")
                .or_else(|| pos.get(2))
                .filter(|v| !matches!(v, Val::None))
                .map(Val::to_str);
            let content_type = kw_get(&kw, "content_type")
                .or_else(|| pos.get(3))
                .filter(|v| !matches!(v, Val::None))
                .map(Val::to_str);

            let mut entry = Val::dict(vec![(Val::Str("name".into()), Val::Str(field_name))]);
            match value {
                Val::Obj(ref k, _) if k == "FileHandle" => {
                    let tok = value
                        .dict_get("token")
                        .or_else(|| value.dict_get("path"))
                        .map(Val::to_str)
                        .unwrap_or_default();
                    if filename.is_none() {
                        let base = tok
                            .trim_end_matches(['/', '\\'])
                            .rsplit_once(['/', '\\'])
                            .map(|(_, b)| b)
                            .unwrap_or(&tok);
                        if !base.is_empty() {
                            filename = Some(base.to_owned());
                        }
                    }
                    entry.dict_set("file_token".into(), Val::Str(tok));
                }
                Val::Bytes(b) => {
                    entry.dict_set("bytes_b64".into(), Val::Str(base64_encode(&b)));
                }
                other => {
                    entry.dict_set("value".into(), Val::Str(other.to_str()));
                }
            }
            if let Some(fnm) = filename {
                entry.dict_set("filename".into(), Val::Str(fnm));
            }
            if let Some(ct) = content_type {
                entry.dict_set("content_type".into(), Val::Str(ct));
            }
            let mut fields = match recv.dict_get("fields") {
                Some(Val::List(v)) => v.clone(),
                _ => Vec::new(),
            };
            fields.push(entry);
            recv.set_attr("fields", Val::List(fields));
            Ok(Val::None)
        }
        _ => Err(PyErr::new(
            "AttributeError",
            format!("FormData has no method '{name}'"),
        )),
    }
}

fn requests_file_to_part(name: &str, fval: &Val) -> Val {
    let mut entry = Val::dict(vec![(Val::Str("name".into()), Val::Str(name.to_owned()))]);
    match fval {
        Val::List(tuple) if tuple.len() >= 2 => {
            entry.dict_set("filename".into(), Val::Str(tuple[0].to_str()));
            fill_part_body(&mut entry, &tuple[1]);
            if let Some(ct) = tuple.get(2) {
                if !matches!(ct, Val::None) {
                    entry.dict_set("content_type".into(), Val::Str(ct.to_str()));
                }
            }
        }
        other => fill_part_body(&mut entry, other),
    }
    entry
}

fn fill_part_body(entry: &mut Val, val: &Val) {
    match val {
        Val::Obj(k, _) if k == "FileHandle" => {
            let tok = val
                .dict_get("token")
                .or_else(|| val.dict_get("path"))
                .map(Val::to_str)
                .unwrap_or_default();
            entry.dict_set("file_token".into(), Val::Str(tok));
        }
        Val::Bytes(b) => {
            entry.dict_set("bytes_b64".into(), Val::Str(base64_encode(b)));
        }
        other => {
            entry.dict_set("value".into(), Val::Str(other.to_str()));
        }
    }
}

#[cfg(not(rt_no_regex))]
fn call_regex_match_method(recv: &Val, name: &str, pos: Vec<Val>) -> PyRes<Val> {
    let groups = match recv.dict_get("groups") {
        Some(Val::List(v)) => v.as_slice(),
        _ => &[],
    };
    let groupdict = recv.dict_get("groupdict");
    match name {
        "group" => {
            if pos.is_empty() {
                return Ok(groups.first().cloned().unwrap_or(Val::None));
            }
            let lookup = |arg: &Val| -> PyRes<Val> {
                if let Val::Str(k) = arg {
                    return groupdict
                        .and_then(|d| d.dict_get(k))
                        .cloned()
                        .ok_or_else(|| PyErr::new("IndexError", format!("no such group {k:?}")));
                }
                let idx = arg.to_int()?;
                if idx < 0 || (idx as usize) >= groups.len() {
                    return Err(PyErr::new("IndexError", "no such group"));
                }
                Ok(groups[idx as usize].clone())
            };
            if pos.len() == 1 {
                lookup(&pos[0])
            } else {
                let mut out = Vec::with_capacity(pos.len());
                for arg in &pos {
                    out.push(lookup(arg)?);
                }
                Ok(Val::List(out))
            }
        }
        "groups" => {
            let default = pos.first().cloned().unwrap_or(Val::None);
            let rest = if groups.len() > 1 { &groups[1..] } else { &[] };
            let out = rest
                .iter()
                .map(|v| {
                    if matches!(v, Val::None) {
                        default.clone()
                    } else {
                        v.clone()
                    }
                })
                .collect();
            Ok(Val::List(out))
        }
        "groupdict" => {
            let default = pos.first().cloned().unwrap_or(Val::None);
            let mut out = Val::Dict(Vec::new());
            if let Some(Val::Dict(m)) = groupdict {
                for (k, v) in m {
                    let val = if matches!(v, Val::None) {
                        default.clone()
                    } else {
                        v.clone()
                    };
                    out.dict_set(k.clone(), val);
                }
            }
            Ok(out)
        }
        "start" => Ok(recv.dict_get("start").cloned().unwrap_or(Val::Int(0))),
        "end" => Ok(recv.dict_get("end").cloned().unwrap_or(Val::Int(0))),
        "span" => Ok(Val::List(vec![
            recv.dict_get("start").cloned().unwrap_or(Val::Int(0)),
            recv.dict_get("end").cloned().unwrap_or(Val::Int(0)),
        ])),
        _ => Err(PyErr::new(
            "AttributeError",
            format!("RegexMatch has no method '{name}'"),
        )),
    }
}

// Tag arrays as well as non-JSON types so user data cannot imitate a type tag.
fn pack_inline_fields(fields: &[(String, Val)]) -> Val {
    Val::Dict(
        fields
            .iter()
            .map(|(k, v)| (k.clone(), pack_inline(v)))
            .collect(),
    )
}

fn pack_inline(v: &Val) -> Val {
    let (tag, payload) = match v {
        Val::Obj(kind, fields) => (
            "obj",
            Val::List(vec![Val::Str(kind.clone()), pack_inline_fields(fields)]),
        ),
        Val::Bytes(bytes) => (
            "bytes",
            Val::List(bytes.iter().map(|b| Val::Int(*b as i64)).collect()),
        ),
        Val::Float(f) => ("float", Val::Str(f.to_string())),
        Val::List(items) => ("list", Val::List(items.iter().map(pack_inline).collect())),
        Val::Dict(fields) => return pack_inline_fields(fields),
        _ => return v.clone(),
    };
    Val::List(vec![Val::Str(tag.into()), payload])
}

fn unpack_inline(v: &Val) -> Val {
    let fields = |items: &[(String, Val)]| {
        items
            .iter()
            .map(|(k, v)| (k.clone(), unpack_inline(v)))
            .collect()
    };
    match v {
        Val::Dict(items) => Val::Dict(fields(items)),
        Val::List(pair) => match pair.as_slice() {
            [Val::Str(tag), Val::List(items)] if tag == "obj" => match items.as_slice() {
                [Val::Str(kind), Val::Dict(attrs)] => Val::Obj(kind.clone(), fields(attrs).into()),
                _ => Val::None,
            },
            [Val::Str(tag), Val::List(items)] if tag == "bytes" => Val::Bytes(
                items
                    .iter()
                    .filter_map(|b| b.to_int().ok().and_then(|n| u8::try_from(n).ok()))
                    .collect(),
            ),
            [Val::Str(tag), Val::Str(s)] if tag == "float" => {
                s.parse().map(Val::Float).unwrap_or(Val::None)
            }
            [Val::Str(tag), Val::List(items)] if tag == "list" => {
                Val::List(items.iter().map(unpack_inline).collect())
            }
            _ => v.clone(),
        },
        _ => v.clone(),
    }
}

fn escape_html(s: &str, quote: bool) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' if quote => out.push_str("&quot;"),
            '\'' if quote => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

fn check_isinstance(obj: &Val, ty: &Val) -> bool {
    match ty {
        Val::List(types) => types.iter().any(|t| check_isinstance(obj, t)),
        Val::None => matches!(obj, Val::None),
        Val::Obj(k, _) if k == "Type" => ty
            .dict_get("name")
            .is_some_and(|n| check_type_name(obj, &n.to_str())),
        Val::Str(name) => check_type_name(obj, name),
        Val::Obj(kind, _) => check_type_name(obj, kind),
        _ => false,
    }
}

fn check_type_name(obj: &Val, raw_name: &str) -> bool {
    let name = raw_name.rsplit('.').next().unwrap_or(raw_name);
    match (obj, name) {
        (Val::None, "NoneType" | "None") => true,
        (Val::Bool(_), "bool" | "int") => true,
        (Val::Int(_), "int") => true,
        (Val::Float(_), "float") => true,
        (Val::Str(_), "str") => true,
        (Val::Bytes(_), "bytes" | "bytearray") => true,
        (Val::List(_), "list" | "tuple" | "set") => true,
        (Val::Dict(_), "dict") => true,
        (Val::Obj(kind, _), target) => kind == target || kind.eq_ignore_ascii_case(target),
        (_, "object") => true,
        _ => false,
    }
}

// ============================================================================
// Builtin Type Methods (Str, Bytes, List, Dict)
// ============================================================================

fn call_str_method(s: &str, name: &str, pos: Vec<Val>, kw: Vec<(String, Val)>) -> PyRes<Val> {
    let (min, max, keywords): (_, _, &[&str]) = match name {
        "strip" | "lstrip" | "rstrip" => (0, 1, &[]),
        "split" | "rsplit" => (0, 2, &["sep", "maxsplit"]),
        "splitlines" => (0, 1, &["keepends"]),
        "expandtabs" => (0, 1, &["tabsize"]),
        "center" | "ljust" | "rjust" => (1, 2, &[]),
        "join" | "partition" | "rpartition" | "removeprefix" | "removesuffix" | "zfill"
        | "translate" => (1, 1, &[]),
        "find" | "rfind" | "index" | "rindex" | "count" | "startswith" | "endswith" => (1, 3, &[]),
        "replace" => (2, 3, &["", "", "count"]),
        "encode" => (0, 2, &["encoding", "errors"]),
        "format" => return Ok(Val::Str(Val::format_str(s, &pos, &kw))),
        "casefold" | "lower" | "upper" | "title" | "capitalize" | "swapcase" | "isascii"
        | "istitle" | "isdigit" | "isnumeric" | "isalpha" | "isalnum" | "isspace" | "islower"
        | "isupper" => (0, 0, &[]),
        _ => {
            return Err(PyErr::new(
                "AttributeError",
                format!("'str' object has no attribute '{name}'"),
            ));
        }
    };
    if !(min..=max).contains(&pos.len()) {
        return Err(PyErr::new(
            "TypeError",
            format!("invalid argument count for str.{name}()"),
        ));
    }
    for (i, (key, _)) in kw.iter().enumerate() {
        if key.is_empty()
            || !keywords[pos.len().min(keywords.len())..].contains(&key.as_str())
            || kw[..i].iter().any(|(k, _)| k == key)
        {
            return Err(PyErr::new(
                "TypeError",
                format!("invalid keyword '{key}' for str.{name}()"),
            ));
        }
    }
    match name {
        "isascii" => Ok(Val::Bool(s.is_ascii())),
        "isnumeric" => Ok(Val::Bool(!s.is_empty() && s.chars().all(char::is_numeric))),
        "istitle" => {
            let mut prev = false;
            let mut seen = false;
            for c in s.chars() {
                if c.is_uppercase() && prev || c.is_lowercase() && !prev {
                    return Ok(Val::Bool(false));
                }
                prev = c.is_uppercase() || c.is_lowercase();
                seen |= prev;
            }
            Ok(Val::Bool(seen))
        }
        "swapcase" => {
            let mut out = String::new();
            for c in s.chars() {
                if c.is_lowercase() {
                    out.extend(c.to_uppercase());
                } else if c.is_uppercase() {
                    out.extend(c.to_lowercase());
                } else {
                    out.push(c);
                }
            }
            Ok(Val::Str(out))
        }
        "expandtabs" => {
            let size = pos
                .first()
                .or_else(|| kw_get(&kw, "tabsize"))
                .map(str_integer)
                .transpose()?
                .unwrap_or(8)
                .max(0) as usize;
            let mut col = 0;
            let mut out = String::new();
            for c in s.chars() {
                if c == '\t' {
                    if size > 0 {
                        let n = size - col % size;
                        out.try_reserve(n)
                            .map_err(|_| PyErr::new("MemoryError", "expanded string too large"))?;
                        out.extend(std::iter::repeat_n(' ', n));
                        col += n;
                    }
                } else {
                    out.push(c);
                    col = if matches!(c, '\r' | '\n') { 0 } else { col + 1 };
                }
            }
            Ok(Val::Str(out))
        }
        "center" | "ljust" | "rjust" => {
            let width = str_integer(&pos[0])?.max(0) as usize;
            let fill = pos.get(1).map(str_argument).transpose()?.unwrap_or(" ");
            if fill.chars().count() != 1 {
                return Err(PyErr::new(
                    "TypeError",
                    "fill character must be exactly one character long",
                ));
            }
            let pad = width.saturating_sub(s.chars().count());
            let left = match name {
                "ljust" => 0,
                "rjust" => pad,
                _ => pad / 2 + (pad & width & 1),
            };
            let mut out = String::new();
            out.try_reserve(s.len().saturating_add(pad.saturating_mul(fill.len())))
                .map_err(|_| PyErr::new("MemoryError", "padded string too large"))?;
            out.extend(std::iter::repeat_n(fill, left));
            out.push_str(s);
            out.extend(std::iter::repeat_n(fill, pad - left));
            Ok(Val::Str(out))
        }
        "casefold" => Ok(Val::Str(
            s.to_lowercase().replace('ß', "ss").replace('ς', "σ"),
        )),
        "lower" => Ok(Val::Str(if s.is_ascii() {
            s.to_ascii_lowercase()
        } else {
            s.to_lowercase()
        })),
        "upper" => Ok(Val::Str(if s.is_ascii() {
            s.to_ascii_uppercase()
        } else {
            s.to_uppercase()
        })),
        "title" => {
            let mut out = String::with_capacity(s.len());
            let mut new_word = true;
            for c in s.chars() {
                if c.is_lowercase() || c.is_uppercase() {
                    if new_word {
                        out.extend(c.to_uppercase());
                        new_word = false;
                    } else {
                        out.extend(c.to_lowercase());
                    }
                } else {
                    out.push(c);
                    new_word = true;
                }
            }
            Ok(Val::Str(out))
        }
        "capitalize" => {
            let mut chars = s.chars();
            let out = match chars.next() {
                None => String::new(),
                Some(first) => {
                    let mut r: String = first.to_uppercase().collect();
                    r.push_str(&chars.as_str().to_lowercase());
                    r
                }
            };
            Ok(Val::Str(out))
        }
        "strip" | "lstrip" | "rstrip" => {
            let chars = pos
                .first()
                .filter(|v| !matches!(v, Val::None))
                .map(str_argument)
                .transpose()?;
            let pred = |c| chars.map_or_else(|| str_space(c), |set| set.contains(c));
            Ok(Val::Str(
                match name {
                    "lstrip" => s.trim_start_matches(pred),
                    "rstrip" => s.trim_end_matches(pred),
                    _ => s.trim_matches(pred),
                }
                .to_owned(),
            ))
        }
        "split" | "rsplit" => {
            let sep = pos
                .first()
                .or_else(|| kw_get(&kw, "sep"))
                .filter(|v| !matches!(v, Val::None));
            let maxsplit = pos
                .get(1)
                .or_else(|| kw_get(&kw, "maxsplit"))
                .map(str_integer)
                .transpose()?
                .unwrap_or(-1);
            split_str(s, sep, maxsplit, name == "rsplit")
        }
        "splitlines" => {
            let keepends = pos
                .first()
                .or_else(|| kw_get(&kw, "keepends"))
                .map(str_integer)
                .transpose()?
                .unwrap_or(0)
                != 0;
            Ok(Val::List(split_lines(s, keepends)))
        }
        "join" => {
            let items = pos
                .first()
                .ok_or_else(|| PyErr::new("TypeError", "str.join() missing iterable"))?
                .to_iter()?;
            let parts = items.iter().map(str_argument).collect::<PyRes<Vec<_>>>()?;
            Ok(Val::Str(parts.join(s)))
        }
        "replace" => {
            let old = str_argument(&pos[0])?;
            let new = str_argument(&pos[1])?;
            if let Some(cnt_val) = pos.get(2).or_else(|| kw_get(&kw, "count")) {
                let cnt = str_integer(cnt_val)?;
                if cnt >= 0 {
                    return Ok(Val::Str(s.replacen(old, new, cnt as usize)));
                }
            }
            Ok(Val::Str(s.replace(old, new)))
        }
        "startswith" | "endswith" => {
            let sub = slice_str_range(s, pos.get(1), pos.get(2))?;
            let patterns = match &pos[0] {
                Val::List(items) => items.as_slice(),
                other => std::slice::from_ref(other),
            };
            for pat in patterns {
                let needle = str_argument(pat)?;
                if sub.is_some_and(|(_, text)| match name {
                    "startswith" => text.starts_with(needle),
                    _ => text.ends_with(needle),
                }) {
                    return Ok(Val::Bool(true));
                }
            }
            Ok(Val::Bool(false))
        }
        "removeprefix" => Ok(Val::Str(
            s.strip_prefix(str_argument(&pos[0])?)
                .unwrap_or(s)
                .to_owned(),
        )),
        "removesuffix" => Ok(Val::Str(
            s.strip_suffix(str_argument(&pos[0])?)
                .unwrap_or(s)
                .to_owned(),
        )),
        "isdigit" => Ok(Val::Bool(
            !s.is_empty() && s.chars().all(|c| c.is_ascii_digit()),
        )),
        "isalpha" => Ok(Val::Bool(
            !s.is_empty() && s.chars().all(char::is_alphabetic),
        )),
        "isalnum" => Ok(Val::Bool(
            !s.is_empty() && s.chars().all(char::is_alphanumeric),
        )),
        "isspace" => Ok(Val::Bool(!s.is_empty() && s.chars().all(str_space))),
        "islower" => Ok(Val::Bool(
            s.chars().any(char::is_lowercase) && !s.chars().any(char::is_uppercase),
        )),
        "isupper" => Ok(Val::Bool(
            s.chars().any(char::is_uppercase) && !s.chars().any(char::is_lowercase),
        )),
        "find" | "rfind" | "index" | "rindex" | "count" => {
            let needle = str_argument(&pos[0])?;
            if let Some((start, sub)) = slice_str_range(s, pos.get(1), pos.get(2))? {
                if name == "count" {
                    return Ok(Val::Int(sub.matches(needle).count() as i64));
                }
                let found = if name.starts_with('r') {
                    sub.rfind(needle)
                } else {
                    sub.find(needle)
                };
                if let Some(bp) = found {
                    return Ok(Val::Int((start + sub[..bp].chars().count()) as i64));
                }
            }
            match name {
                "index" | "rindex" => Err(PyErr::new("ValueError", "substring not found")),
                "count" => Ok(Val::Int(0)),
                _ => Ok(Val::Int(-1)),
            }
        }
        "encode" => {
            let enc = pos
                .first()
                .or_else(|| kw_get(&kw, "encoding"))
                .map(Val::to_str)
                .unwrap_or_else(|| "utf-8".into());
            encode_str(s, &enc).map(Val::Bytes)
        }
        "translate" => {
            let table = &pos[0];
            let mut out = String::with_capacity(s.len());
            for ch in s.chars() {
                let c_str = ch.to_string();
                let ord_str = (ch as u32).to_string();
                let mapped = table.dict_get(&c_str).or_else(|| table.dict_get(&ord_str));
                match mapped {
                    None => out.push(ch),
                    Some(Val::None) => {}
                    Some(Val::Int(code)) => {
                        if let Some(nc) = char::from_u32(*code as u32) {
                            out.push(nc);
                        }
                    }
                    Some(other) => out.push_str(&other.to_str()),
                }
            }
            Ok(Val::Str(out))
        }
        "zfill" => {
            let width = str_integer(&pos[0])?.max(0) as usize;
            let len = s.chars().count();
            if width <= len {
                return Ok(Val::Str(s.to_owned()));
            }
            let pad: String = std::iter::repeat_n('0', width - len).collect();
            if let Some(rest) = s.strip_prefix(['+', '-']) {
                let sign = &s[..1];
                Ok(Val::Str(format!("{sign}{pad}{rest}")))
            } else {
                Ok(Val::Str(format!("{pad}{s}")))
            }
        }
        "partition" | "rpartition" => {
            let sep = str_argument(&pos[0])?.to_owned();
            if sep.is_empty() {
                return Err(PyErr::new("ValueError", "empty separator"));
            }
            let found = if name == "partition" {
                s.split_once(&sep)
            } else {
                s.rsplit_once(&sep)
            };
            let parts = match found {
                Some((a, b)) => vec![
                    Val::Str(a.to_owned()),
                    Val::Str(sep),
                    Val::Str(b.to_owned()),
                ],
                None if name == "partition" => vec![
                    Val::Str(s.to_owned()),
                    Val::Str(String::new()),
                    Val::Str(String::new()),
                ],
                None => vec![
                    Val::Str(String::new()),
                    Val::Str(String::new()),
                    Val::Str(s.to_owned()),
                ],
            };
            Ok(Val::List(parts))
        }
        _ => Err(PyErr::new(
            "AttributeError",
            format!("'str' object has no attribute '{name}'"),
        )),
    }
}

fn str_integer(v: &Val) -> PyRes<i64> {
    match v {
        Val::Int(n) => Ok(*n),
        Val::Bool(b) => Ok(i64::from(*b)),
        _ => Err(PyErr::new("TypeError", "expected an integer")),
    }
}

fn str_argument(v: &Val) -> PyRes<&str> {
    match v {
        Val::Str(s) => Ok(s),
        _ => Err(PyErr::new("TypeError", "expected a string")),
    }
}

fn str_space(c: char) -> bool {
    if c.is_ascii() {
        matches!(
            c,
            ' ' | '\t' | '\n' | '\r' | '\x0b' | '\x0c' | '\x1c'..='\x1f'
        )
    } else {
        c.is_whitespace()
    }
}

fn split_str(s: &str, sep: Option<&Val>, maxsplit: i64, from_right: bool) -> PyRes<Val> {
    if let Some(sep_val) = sep {
        let sep_s = str_argument(sep_val)?;
        if sep_s.is_empty() {
            return Err(PyErr::new("ValueError", "empty separator"));
        }
        let limit = usize::try_from(maxsplit)
            .unwrap_or(usize::MAX)
            .saturating_add(1);
        let parts: Vec<Val> = if !from_right {
            s.splitn(limit, sep_s)
                .map(|p| Val::Str(p.to_owned()))
                .collect()
        } else {
            let mut v: Vec<Val> = s
                .rsplitn(limit, sep_s)
                .map(|p| Val::Str(p.to_owned()))
                .collect();
            v.reverse();
            v
        };
        return Ok(Val::List(parts));
    }

    if maxsplit < 0 {
        return Ok(Val::List(
            s.split(str_space)
                .filter(|p| !p.is_empty())
                .map(|p| Val::Str(p.to_owned()))
                .collect(),
        ));
    }
    let max = maxsplit as usize;
    if !from_right {
        let mut out = Vec::new();
        let mut rest = s.trim_start_matches(str_space);
        let mut splits = 0usize;
        while !rest.is_empty() && splits < max {
            if let Some(ws_idx) = rest.find(str_space) {
                out.push(Val::Str(rest[..ws_idx].to_owned()));
                rest = rest[ws_idx..].trim_start_matches(str_space);
                splits += 1;
            } else {
                break;
            }
        }
        if !rest.is_empty() {
            out.push(Val::Str(rest.to_owned()));
        }
        Ok(Val::List(out))
    } else {
        let mut out = Vec::new();
        let mut rest = s.trim_end_matches(str_space);
        let mut splits = 0usize;
        while !rest.is_empty() && splits < max {
            if let Some(ws_idx) = rest.rfind(str_space) {
                let ws_len = rest[ws_idx..]
                    .chars()
                    .next()
                    .map(char::len_utf8)
                    .unwrap_or(1);
                out.push(Val::Str(rest[ws_idx + ws_len..].to_owned()));
                rest = rest[..ws_idx].trim_end_matches(str_space);
                splits += 1;
            } else {
                break;
            }
        }
        if !rest.is_empty() {
            out.push(Val::Str(rest.to_owned()));
        }
        out.reverse();
        Ok(Val::List(out))
    }
}

fn split_lines(s: &str, keepends: bool) -> Vec<Val> {
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut chars = s.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        if matches!(c, '\n'..='\r' | '\x1c'..='\x1e' | '\u{85}' | '\u{2028}' | '\u{2029}') {
            let mut end = i + c.len_utf8();
            if c == '\r' && chars.next_if(|(_, ch)| *ch == '\n').is_some() {
                end += 1;
            }
            out.push(Val::Str(
                s[start..if keepends { end } else { i }].to_owned(),
            ));
            start = end;
        }
    }
    if start < s.len() {
        out.push(Val::Str(s[start..].to_owned()));
    }
    out
}

fn slice_str_range<'a>(
    s: &'a str,
    start: Option<&Val>,
    end: Option<&Val>,
) -> PyRes<Option<(usize, &'a str)>> {
    if start.is_none() && end.is_none() {
        return Ok(Some((0, s)));
    }
    let char_count = s.chars().count() as i64;
    let st = match start {
        Some(v) if !matches!(v, Val::None) => {
            let x = str_integer(v)?;
            if x < 0 { (char_count + x).max(0) } else { x }
        }
        _ => 0,
    };
    let en = match end {
        Some(v) if !matches!(v, Val::None) => {
            let x = str_integer(v)?;
            if x < 0 {
                (char_count + x).max(0)
            } else {
                x.min(char_count)
            }
        }
        _ => char_count,
    };
    if st > en {
        return Ok(None);
    }
    let (st, en) = (st as usize, en as usize);
    let start_byte = s.char_indices().nth(st).map(|(i, _)| i).unwrap_or(s.len());
    let end_byte = s.char_indices().nth(en).map(|(i, _)| i).unwrap_or(s.len());
    Ok(Some((st, &s[start_byte..end_byte])))
}

fn call_bytes_method(b: &[u8], name: &str, pos: Vec<Val>, kw: Vec<(String, Val)>) -> PyRes<Val> {
    match name {
        "decode" => {
            let enc = pos
                .first()
                .or_else(|| kw_get(&kw, "encoding"))
                .map(Val::to_str)
                .unwrap_or_else(|| "utf-8".into());
            let errs = pos
                .get(1)
                .or_else(|| kw_get(&kw, "errors"))
                .map(Val::to_str)
                .unwrap_or_else(|| "strict".into());
            decode_bytes(b, &enc, &errs).map(Val::Str)
        }
        "strip" | "lstrip" | "rstrip" => {
            let is_trim = |x: u8| -> bool {
                match pos.first() {
                    None | Some(Val::None) => {
                        matches!(x, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
                    }
                    Some(Val::Bytes(set)) => set.contains(&x),
                    Some(Val::Str(set)) => set.as_bytes().contains(&x),
                    _ => false,
                }
            };
            let mut start = 0usize;
            let mut end = b.len();
            if name != "rstrip" {
                while start < end && is_trim(b[start]) {
                    start += 1;
                }
            }
            if name != "lstrip" {
                while end > start && is_trim(b[end - 1]) {
                    end -= 1;
                }
            }
            Ok(Val::Bytes(b[start..end].to_vec()))
        }
        "startswith" => {
            let pat = match pos.first() {
                Some(Val::Bytes(p)) => p.as_slice(),
                Some(Val::Str(s)) => s.as_bytes(),
                _ => return Err(PyErr::new("TypeError", "bytes.startswith() expects bytes")),
            };
            Ok(Val::Bool(b.starts_with(pat)))
        }
        "endswith" => {
            let pat = match pos.first() {
                Some(Val::Bytes(p)) => p.as_slice(),
                Some(Val::Str(s)) => s.as_bytes(),
                _ => return Err(PyErr::new("TypeError", "bytes.endswith() expects bytes")),
            };
            Ok(Val::Bool(b.ends_with(pat)))
        }
        _ => Err(PyErr::new(
            "AttributeError",
            format!("'bytes' object has no attribute '{name}'"),
        )),
    }
}

fn call_list_method(
    v: &mut Vec<Val>,
    name: &str,
    pos: Vec<Val>,
    kw: Vec<(String, Val)>,
) -> PyRes<Val> {
    match name {
        "append" => {
            let item = pos
                .into_iter()
                .next()
                .ok_or_else(|| PyErr::new("TypeError", "list.append() missing argument"))?;
            v.push(item);
            Ok(Val::None)
        }
        "extend" => {
            let items = pos
                .first()
                .ok_or_else(|| PyErr::new("TypeError", "list.extend() missing iterable"))?
                .to_iter()?;
            v.extend(items);
            Ok(Val::None)
        }
        "insert" => {
            let idx = pos
                .first()
                .ok_or_else(|| PyErr::new("TypeError", "list.insert() missing index"))?
                .to_int()?;
            let item = pos
                .get(1)
                .cloned()
                .ok_or_else(|| PyErr::new("TypeError", "list.insert() missing object"))?;
            let len = v.len() as i64;
            let pos_i = (if idx < 0 {
                (len + idx).max(0)
            } else {
                idx.min(len)
            }) as usize;
            v.insert(pos_i, item);
            Ok(Val::None)
        }
        "remove" => {
            let target = pos
                .first()
                .ok_or_else(|| PyErr::new("TypeError", "list.remove() missing argument"))?;
            if let Some(i) = v.iter().position(|x| x.py_eq(target)) {
                v.remove(i);
                Ok(Val::None)
            } else {
                Err(PyErr::new("ValueError", "list.remove(x): x not in list"))
            }
        }
        "pop" => {
            if v.is_empty() {
                return Err(PyErr::new("IndexError", "pop from empty list"));
            }
            let idx = pos.first().map(Val::to_int).transpose()?.unwrap_or(-1);
            let i = resolve_index(idx, v.len())
                .ok_or_else(|| PyErr::new("IndexError", "pop index out of range"))?;
            Ok(v.remove(i))
        }
        "copy" => Ok(Val::List(v.clone())),
        "clear" => {
            v.clear();
            Ok(Val::None)
        }
        "index" => {
            let target = pos
                .first()
                .ok_or_else(|| PyErr::new("TypeError", "list.index() missing argument"))?;
            let len = v.len() as i64;
            let st = match pos.get(1) {
                Some(x) => {
                    let i = x.to_int()?;
                    (if i < 0 { (len + i).max(0) } else { i.min(len) }) as usize
                }
                None => 0,
            };
            let en = match pos.get(2) {
                Some(x) => {
                    let i = x.to_int()?;
                    (if i < 0 { (len + i).max(0) } else { i.min(len) }) as usize
                }
                None => v.len(),
            };
            for (idx, item) in v.iter().enumerate().take(en).skip(st) {
                if item.py_eq(target) {
                    return Ok(Val::Int(idx as i64));
                }
            }
            Err(PyErr::new("ValueError", "value is not in list"))
        }
        "count" => {
            let target = pos
                .first()
                .ok_or_else(|| PyErr::new("TypeError", "list.count() missing argument"))?;
            let c = v.iter().filter(|x| x.py_eq(target)).count() as i64;
            Ok(Val::Int(c))
        }
        "add" => {
            let item = pos
                .into_iter()
                .next()
                .ok_or_else(|| PyErr::new("TypeError", "set.add() missing argument"))?;
            if !v.iter().any(|x| x.py_eq(&item)) {
                v.push(item);
            }
            Ok(Val::None)
        }
        "discard" => {
            if let Some(target) = pos.first() {
                if let Some(i) = v.iter().position(|x| x.py_eq(target)) {
                    v.remove(i);
                }
            }
            Ok(Val::None)
        }
        "update" => {
            for arg in pos {
                for item in arg.to_iter()? {
                    if !v.iter().any(|x| x.py_eq(&item)) {
                        v.push(item);
                    }
                }
            }
            Ok(Val::None)
        }
        "reverse" => {
            v.reverse();
            Ok(Val::None)
        }
        #[cfg(not(rt_no_sort))]
        "sort" => {
            let reverse = kw_get(&kw, "reverse").is_some_and(Val::truthy);
            sort_values(v, reverse)?;
            Ok(Val::None)
        }
        _ => Err(PyErr::new(
            "AttributeError",
            format!("'list' object has no attribute '{name}'"),
        )),
    }
}

fn call_dict_method(
    m: &mut Vec<(String, Val)>,
    name: &str,
    pos: Vec<Val>,
    kw: Vec<(String, Val)>,
) -> PyRes<Val> {
    match name {
        "get" => {
            let key = pos
                .first()
                .ok_or_else(|| PyErr::new("TypeError", "dict.get() missing key"))?
                .to_str();
            let def = pos.get(1).cloned().unwrap_or(Val::None);
            Ok(m.iter()
                .find(|(k, _)| k == &key)
                .map(|(_, v)| v.clone())
                .unwrap_or(def))
        }
        "items" => Ok(Val::List(
            m.iter()
                .map(|(k, v)| Val::List(vec![Val::Str(k.clone()), v.clone()]))
                .collect(),
        )),
        "keys" => Ok(Val::List(
            m.iter().map(|(k, _)| Val::Str(k.clone())).collect(),
        )),
        "values" => Ok(Val::List(m.iter().map(|(_, v)| v.clone()).collect())),
        "pop" => {
            let key = pos
                .first()
                .ok_or_else(|| PyErr::new("TypeError", "dict.pop() missing key"))?
                .to_str();
            if let Some(i) = m.iter().position(|(k, _)| k == &key) {
                Ok(m.remove(i).1)
            } else if let Some(def) = pos.get(1) {
                Ok(def.clone())
            } else {
                Err(PyErr::new("KeyError", key))
            }
        }
        "copy" => Ok(Val::Dict(m.clone())),
        "update" => {
            let mut set_entry = |k: String, val: Val| {
                if let Some((_, slot)) = m.iter_mut().find(|(ek, _)| ek == &k) {
                    *slot = val;
                } else {
                    m.push((k, val));
                }
            };
            if let Some(first) = pos.first() {
                match first {
                    Val::Dict(_) | Val::Obj(_, _) => {
                        for (k, v) in first.fields() {
                            set_entry(k.clone(), v.clone());
                        }
                    }
                    other => {
                        for pair in other.to_iter()? {
                            let parts = pair.to_iter()?;
                            if parts.len() != 2 {
                                return Err(PyErr::new(
                                    "ValueError",
                                    "dict update sequence element has length != 2",
                                ));
                            }
                            set_entry(parts[0].to_str(), parts[1].clone());
                        }
                    }
                }
            }
            for (k, v) in kw {
                set_entry(k, v);
            }
            Ok(Val::None)
        }
        "clear" => {
            m.clear();
            Ok(Val::None)
        }
        "move_to_end" => {
            let key = pos
                .first()
                .ok_or_else(|| PyErr::new("TypeError", "move_to_end() missing key"))?
                .to_str();
            let last = pos
                .get(1)
                .or_else(|| kw_get(&kw, "last"))
                .map(Val::truthy)
                .unwrap_or(true);
            let i = m
                .iter()
                .position(|(k, _)| k == &key)
                .ok_or_else(|| PyErr::new("KeyError", key))?;
            let entry = m.remove(i);
            if last {
                m.push(entry);
            } else {
                m.insert(0, entry);
            }
            Ok(Val::None)
        }
        "popitem" => {
            if m.is_empty() {
                return Err(PyErr::new("KeyError", "popitem(): dictionary is empty"));
            }
            let last = pos
                .first()
                .or_else(|| kw_get(&kw, "last"))
                .map(Val::truthy)
                .unwrap_or(true);
            let (k, v) = if last { m.pop().unwrap() } else { m.remove(0) };
            Ok(Val::List(vec![Val::Str(k), v]))
        }
        "setdefault" => {
            let key = pos
                .first()
                .ok_or_else(|| PyErr::new("TypeError", "dict.setdefault() missing key"))?
                .to_str();
            if let Some((_, v)) = m.iter().find(|(k, _)| k == &key) {
                return Ok(v.clone());
            }
            let def = pos.get(1).cloned().unwrap_or(Val::None);
            m.push((key, def.clone()));
            Ok(def)
        }
        _ => Err(PyErr::new(
            "AttributeError",
            format!("'dict' object has no attribute '{name}'"),
        )),
    }
}
