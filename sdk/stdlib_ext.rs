// Extended Python standard library & Ratko/Hikka utils for WASM plugins (std-only).
// Included into the generated plugin crate where `py_rt::{Val, PyErr, PyRes, Rt}`,
// `py_rt::json_parse`, and `py_rt::json_stringify` are already in scope.

fn call_stdlib_ext(
    rt: &mut Rt,
    name: &str,
    pos: Vec<Val>,
    kw: Vec<(String, Val)>,
) -> Option<PyRes<Val>> {
    match name {
        // ====================================================================
        // Time & Datetime
        // ====================================================================
        "time.time_ns" | "time.monotonic_ns" | "time.perf_counter_ns" => Some((|| {
            let secs = ext_now_secs(rt)?;
            Ok(Val::Int((secs * 1_000_000_000.0) as i64))
        })()),
        "time.monotonic" | "time.perf_counter" => Some((|| {
            let secs = ext_now_secs(rt)?;
            Ok(Val::Float(secs))
        })()),
        "time.sleep" => Some(rt.call_builtin("asyncio.sleep", pos, kw)),
        "time.gmtime" | "time.localtime" => Some((|| {
            let ts = match pos.first() {
                Some(v) if !matches!(v, Val::None) => v.to_float()?,
                _ => ext_now_secs(rt)?,
            };
            ext_make_struct_time(ts)
        })()),
        "time.strftime" => Some((|| {
            let fmt = pos
                .first()
                .ok_or_else(|| PyErr::new("TypeError", "strftime() missing format argument"))?
                .to_str();
            let parts = match pos.get(1) {
                None | Some(Val::None) => ext_ts_to_parts(ext_now_secs(rt)?)?,
                Some(t) => ext_time_tuple_parts(t)?,
            };
            Ok(Val::Str(ext_strftime(&fmt, &parts, Some(0), Some("UTC"))))
        })()),
        "datetime.datetime" => Some(ext_datetime_ctor(pos, kw)),
        "datetime.datetime.now" | "datetime.datetime.today" => Some((|| {
            let tz = pos
                .first()
                .or_else(|| ext_kw_get(&kw, "tz"))
                .filter(|v| !matches!(v, Val::None))
                .cloned()
                .unwrap_or(Val::None);
            let ts = ext_now_secs(rt)?;
            ext_make_datetime_from_ts(ts, tz, false)
        })()),
        "datetime.datetime.utcnow" => Some((|| {
            let ts = ext_now_secs(rt)?;
            ext_make_datetime_from_ts(ts, Val::None, false)
        })()),
        "datetime.datetime.fromtimestamp" => Some((|| {
            let ts = pos
                .first()
                .or_else(|| ext_kw_get(&kw, "timestamp"))
                .ok_or_else(|| PyErr::new("TypeError", "fromtimestamp() missing timestamp"))?
                .to_float()?;
            let tz = pos
                .get(1)
                .or_else(|| ext_kw_get(&kw, "tz"))
                .filter(|v| !matches!(v, Val::None))
                .cloned()
                .unwrap_or(Val::None);
            ext_make_datetime_from_ts(ts, tz, false)
        })()),
        "datetime.datetime.utcfromtimestamp" => Some((|| {
            let ts = pos
                .first()
                .ok_or_else(|| PyErr::new("TypeError", "utcfromtimestamp() missing timestamp"))?
                .to_float()?;
            ext_make_datetime_from_ts(ts, Val::None, false)
        })()),
        "datetime.datetime.fromisoformat" => Some((|| {
            let s = pos
                .first()
                .ok_or_else(|| PyErr::new("TypeError", "fromisoformat() missing argument"))?
                .to_str();
            ext_parse_isoformat(&s)
        })()),
        "datetime.datetime.strptime" => Some((|| {
            let s = pos
                .first()
                .ok_or_else(|| PyErr::new("TypeError", "strptime() expects 2 arguments"))?
                .to_str();
            let fmt = pos
                .get(1)
                .ok_or_else(|| PyErr::new("TypeError", "strptime() expects 2 arguments"))?
                .to_str();
            ext_strptime(&s, &fmt)
        })()),
        "datetime.date" => Some((|| {
            let year = ext_arg(&pos, &kw, 0, "year")
                .ok_or_else(|| PyErr::new("TypeError", "date() missing 'year'"))?
                .to_int()?;
            let month = ext_arg(&pos, &kw, 1, "month")
                .ok_or_else(|| PyErr::new("TypeError", "date() missing 'month'"))?
                .to_int()?;
            let day = ext_arg(&pos, &kw, 2, "day")
                .ok_or_else(|| PyErr::new("TypeError", "date() missing 'day'"))?
                .to_int()?;
            ext_make_datetime(year, month, day, 0, 0, 0, 0, Val::None, true)
        })()),
        "datetime.date.today" => Some((|| {
            let ts = ext_now_secs(rt)?;
            let p = ext_ts_to_parts(ts)?;
            ext_make_datetime(p.year, p.month, p.day, 0, 0, 0, 0, Val::None, true)
        })()),
        "datetime.date.fromtimestamp" => Some((|| {
            let ts = pos
                .first()
                .ok_or_else(|| PyErr::new("TypeError", "date.fromtimestamp() missing timestamp"))?
                .to_float()?;
            let p = ext_ts_to_parts(ts)?;
            ext_make_datetime(p.year, p.month, p.day, 0, 0, 0, 0, Val::None, true)
        })()),
        "datetime.timedelta" => Some(ext_timedelta_ctor(pos, kw)),
        "datetime.timezone" => Some((|| {
            let offset_val = ext_arg(&pos, &kw, 0, "offset")
                .cloned()
                .unwrap_or(Val::Float(0.0));
            let offset_secs = ext_offset_val_secs(&offset_val)?;
            let name_val = ext_arg(&pos, &kw, 1, "name").cloned().unwrap_or(Val::None);
            Ok(Val::obj(
                "TimeZone",
                vec![("offset", Val::Float(offset_secs)), ("name", name_val)],
            ))
        })()),

        // ====================================================================
        // UUID / Secrets / Random / Copy / Decimal / Traceback / Inspect
        // Textwrap / Shlex / Collections / Functools
        // ====================================================================
        "uuid.uuid4" | "uuid.uuid1" => Some((|| {
            let mut b = ext_random_bytes(rt, 16);
            b[6] = (b[6] & 0x0f) | 0x40;
            b[8] = (b[8] & 0x3f) | 0x80;
            let uuid_str = format!(
                "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
                b[0],
                b[1],
                b[2],
                b[3],
                b[4],
                b[5],
                b[6],
                b[7],
                b[8],
                b[9],
                b[10],
                b[11],
                b[12],
                b[13],
                b[14],
                b[15]
            );
            Ok(Val::obj(
                "UUID",
                vec![
                    ("hex", Val::Str(uuid_str.replace('-', ""))),
                    ("str", Val::Str(uuid_str)),
                    ("bytes", Val::Bytes(b)),
                    ("version", Val::Int(4)),
                ],
            ))
        })()),
        "secrets.token_bytes" => Some((|| {
            let n = ext_token_nbytes(&pos, &kw)?;
            Ok(Val::Bytes(ext_random_bytes(rt, n)))
        })()),
        "secrets.token_hex" => Some((|| {
            let n = ext_token_nbytes(&pos, &kw)?;
            let bytes = ext_random_bytes(rt, n);
            Ok(Val::Str(ext_to_hex(&bytes)))
        })()),
        "secrets.token_urlsafe" => Some((|| {
            let n = ext_token_nbytes(&pos, &kw)?;
            let bytes = ext_random_bytes(rt, n);
            Ok(Val::Str(ext_b64_urlsafe_nopad(&bytes)))
        })()),
        "secrets.choice" => Some((|| {
            let items = pos
                .first()
                .ok_or_else(|| PyErr::new("TypeError", "secrets.choice() missing sequence"))?
                .to_iter()?;
            if items.is_empty() {
                return Err(PyErr::new(
                    "IndexError",
                    "Cannot choose from an empty sequence",
                ));
            }
            let idx = ext_rand_below(rt, items.len() as u64) as usize;
            Ok(items[idx].clone())
        })()),
        "secrets.randbelow" => Some((|| {
            let n = pos
                .first()
                .ok_or_else(|| PyErr::new("TypeError", "secrets.randbelow() missing argument"))?
                .to_int()?;
            if n <= 0 {
                return Err(PyErr::new("ValueError", "Upper bound must be positive."));
            }
            Ok(Val::Int(ext_rand_below(rt, n as u64) as i64))
        })()),
        "secrets.compare_digest" => Some((|| {
            let a = pos
                .first()
                .ok_or_else(|| PyErr::new("TypeError", "compare_digest() expects 2 arguments"))?;
            let b = pos
                .get(1)
                .ok_or_else(|| PyErr::new("TypeError", "compare_digest() expects 2 arguments"))?;
            let eq = match (a, b) {
                (Val::Str(x), Val::Str(y)) => ext_ct_eq(x.as_bytes(), y.as_bytes()),
                (Val::Bytes(x), Val::Bytes(y)) => ext_ct_eq(x, y),
                _ => a.py_eq(b),
            };
            Ok(Val::Bool(eq))
        })()),
        "random.choices" => Some(ext_random_choices(rt, pos, kw)),
        "random.sample" => Some((|| {
            let mut items = pos
                .first()
                .ok_or_else(|| PyErr::new("TypeError", "random.sample() missing population"))?
                .to_iter()?;
            let k_i = ext_arg(&pos, &kw, 1, "k")
                .ok_or_else(|| PyErr::new("TypeError", "random.sample() missing k"))?
                .to_int()?;
            if k_i < 0 || (k_i as usize) > items.len() {
                return Err(PyErr::new(
                    "ValueError",
                    "Sample larger than population or is negative",
                ));
            }
            let k = k_i as usize;
            let n = items.len();
            for i in 0..k {
                let j = rt
                    .call_builtin(
                        "random.randint",
                        vec![Val::Int(i as i64), Val::Int((n - 1) as i64)],
                        vec![],
                    )?
                    .to_int()? as usize;
                items.swap(i, j);
            }
            items.truncate(k);
            Ok(Val::List(items))
        })()),
        "random.uniform" => Some((|| {
            let a = pos
                .first()
                .ok_or_else(|| PyErr::new("TypeError", "random.uniform() expects 2 arguments"))?
                .to_float()?;
            let b = pos
                .get(1)
                .ok_or_else(|| PyErr::new("TypeError", "random.uniform() expects 2 arguments"))?
                .to_float()?;
            let r = rt
                .call_builtin("random.random", vec![], vec![])?
                .to_float()?;
            Ok(Val::Float(a + (b - a) * r))
        })()),
        "random.seed" => Some(Ok(Val::None)),
        "copy.copy" | "copy.deepcopy" => Some(Ok(pos.into_iter().next().unwrap_or(Val::None))),
        "decimal.Decimal" => Some((|| {
            let f = match pos.first() {
                None => 0.0,
                Some(Val::Int(n)) => *n as f64,
                Some(Val::Float(f)) => *f,
                Some(Val::Bool(b)) => {
                    if *b {
                        1.0
                    } else {
                        0.0
                    }
                }
                Some(Val::Str(s)) => {
                    let clean = s.trim().replace('_', "");
                    let lower = clean.to_ascii_lowercase();
                    match lower.as_str() {
                        "nan" | "+nan" | "-nan" | "snan" => f64::NAN,
                        "inf" | "+inf" | "infinity" | "+infinity" => f64::INFINITY,
                        "-inf" | "-infinity" => f64::NEG_INFINITY,
                        _ => clean.parse::<f64>().map_err(|_| {
                            PyErr::new(
                                "InvalidOperation",
                                format!("invalid Decimal literal: {s:?}"),
                            )
                        })?,
                    }
                }
                Some(_) => {
                    return Err(PyErr::new(
                        "TypeError",
                        "conversion to Decimal is not supported",
                    ));
                }
            };
            Ok(Val::Float(f))
        })()),
        "traceback.format_exc" => Some(Ok(Val::Str(String::new()))),
        "inspect.isawaitable" => Some(Ok(Val::Bool(matches!(
            pos.first(),
            Some(Val::Obj(k, _)) if k == "Task"
        )))),
        "inspect.iscoroutinefunction" => Some(Ok(Val::Bool(false))),
        "inspect.isfunction" => Some(Ok(Val::Bool(matches!(
            pos.first(),
            Some(Val::Str(s))
                if s.starts_with("__fn:")
                    || s.starts_with("__pyfn:")
                    || s.starts_with("__builtin:")
        )))),
        "inspect.ismethod" => Some(Ok(Val::Bool(matches!(
            pos.first(),
            Some(Val::Str(s)) if s.starts_with("__pym:") || s.starts_with("__pycs:")
        )))),
        "inspect.isclass" => Some(Ok(Val::Bool(match pos.first() {
            Some(Val::Str(s)) => s.starts_with("__cls:"),
            Some(Val::Obj(k, _)) => k == "Type",
            _ => false,
        }))),
        "textwrap.wrap" => Some((|| {
            let lines = ext_textwrap_wrap(&pos, &kw)?;
            Ok(Val::List(lines.into_iter().map(Val::Str).collect()))
        })()),
        "textwrap.fill" => Some((|| {
            let lines = ext_textwrap_wrap(&pos, &kw)?;
            Ok(Val::Str(lines.join("\n")))
        })()),
        "textwrap.dedent" => Some((|| {
            let text = pos
                .first()
                .ok_or_else(|| PyErr::new("TypeError", "dedent() missing text"))?
                .to_str();
            Ok(Val::Str(ext_textwrap_dedent(&text)))
        })()),
        "textwrap.shorten" => Some(ext_textwrap_shorten(&pos, &kw)),
        "shlex.quote" => Some((|| {
            let s = pos
                .first()
                .ok_or_else(|| PyErr::new("TypeError", "shlex.quote() missing argument"))?
                .to_str();
            Ok(Val::Str(ext_shlex_quote(&s)))
        })()),
        "collections.deque" | "deque" => Some((|| {
            let mut items = match pos.first() {
                Some(v) => v.to_iter()?,
                None => Vec::new(),
            };
            if let Some(ml) = ext_arg(&pos, &kw, 1, "maxlen")
                && !matches!(ml, Val::None)
            {
                let m = ml.to_int()?;
                if m < 0 {
                    return Err(PyErr::new("ValueError", "maxlen must be non-negative"));
                }
                let m = m as usize;
                if items.len() > m {
                    items.drain(..items.len() - m);
                }
            }
            Ok(Val::List(items))
        })()),
        "collections.Counter" | "Counter" => Some((|| {
            let mut counts: Vec<(String, Val)> = Vec::new();
            if let Some(first) = pos.first() {
                match first {
                    Val::Dict(_) | Val::Obj(_, _) => {
                        for (k, v) in first.fields() {
                            ext_vec_dict_set(&mut counts, k.clone(), v.clone());
                        }
                    }
                    other => {
                        for item in other.to_iter()? {
                            let k = item.to_str();
                            if let Some((_, slot)) = counts.iter_mut().find(|(ek, _)| ek == &k) {
                                let cur = slot.to_int().unwrap_or(0);
                                *slot = Val::Int(cur + 1);
                            } else {
                                counts.push((k, Val::Int(1)));
                            }
                        }
                    }
                }
            }
            for (k, v) in kw {
                ext_vec_dict_set(&mut counts, k, v);
            }
            Ok(Val::Dict(counts))
        })()),
        "functools.wraps" => Some(Ok(Val::obj("IdentityDecorator", vec![]))),
        "functools.lru_cache" => Some(Ok(
            if pos.len() == 1
                && kw.is_empty()
                && matches!(
                    &pos[0],
                    Val::Str(s)
                        if s.starts_with("__fn:")
                            || s.starts_with("__pyfn:")
                            || s.starts_with("__pym:")
                            || s.starts_with("__pycs:")
                )
            {
                pos.into_iter().next().unwrap()
            } else {
                Val::obj("IdentityDecorator", vec![])
            },
        )),

        // ====================================================================
        // URL / JSON / CSV / OS / Pathlib / Platform / Mimetypes / PIL / Asyncio
        // ====================================================================
        "urllib.parse.urlparse" | "urllib.parse.urlsplit" => Some((|| {
            let url = pos.first().map(Val::to_str).unwrap_or_default();
            let default_scheme = ext_arg(&pos, &kw, 1, "scheme")
                .map(Val::to_str)
                .unwrap_or_default();
            let allow_fragments = ext_arg(&pos, &kw, 2, "allow_fragments")
                .map(Val::truthy)
                .unwrap_or(true);
            let is_parse = name == "urllib.parse.urlparse";
            Ok(ext_url_split(
                &url,
                &default_scheme,
                allow_fragments,
                is_parse,
            ))
        })()),
        "urllib.parse.urlunparse" | "urllib.parse.urlunsplit" => Some((|| {
            let parts_val = pos
                .first()
                .ok_or_else(|| PyErr::new("TypeError", format!("{name}() missing argument")))?;
            let is_parse = name == "urllib.parse.urlunparse";
            ext_url_unparse_val(parts_val, is_parse)
        })()),
        "urllib.parse.urljoin" => Some((|| {
            let base = pos
                .first()
                .ok_or_else(|| PyErr::new("TypeError", "urljoin() expects at least 2 arguments"))?
                .to_str();
            let url = pos
                .get(1)
                .ok_or_else(|| PyErr::new("TypeError", "urljoin() expects at least 2 arguments"))?
                .to_str();
            let allow_fragments = ext_arg(&pos, &kw, 2, "allow_fragments")
                .map(Val::truthy)
                .unwrap_or(true);
            Ok(Val::Str(ext_url_join(&base, &url, allow_fragments)))
        })()),
        "urllib.parse.parse_qs" => Some((|| {
            let qs = pos.first().map(Val::to_str).unwrap_or_default();
            let keep_blank = ext_arg(&pos, &kw, 1, "keep_blank_values").is_some_and(Val::truthy);
            let strict = ext_arg(&pos, &kw, 2, "strict_parsing").is_some_and(Val::truthy);
            let pairs = ext_parse_qsl(&qs, keep_blank, strict)?;
            let mut entries: Vec<(String, Val)> = Vec::new();
            for (k, v) in pairs {
                if let Some((_, Val::List(vals))) = entries.iter_mut().find(|(ek, _)| ek == &k) {
                    vals.push(Val::Str(v));
                } else {
                    entries.push((k, Val::List(vec![Val::Str(v)])));
                }
            }
            Ok(Val::Dict(entries))
        })()),
        "urllib.parse.parse_qsl" => Some((|| {
            let qs = pos.first().map(Val::to_str).unwrap_or_default();
            let keep_blank = ext_arg(&pos, &kw, 1, "keep_blank_values").is_some_and(Val::truthy);
            let strict = ext_arg(&pos, &kw, 2, "strict_parsing").is_some_and(Val::truthy);
            let pairs = ext_parse_qsl(&qs, keep_blank, strict)?;
            Ok(Val::List(
                pairs
                    .into_iter()
                    .map(|(k, v)| Val::List(vec![Val::Str(k), Val::Str(v)]))
                    .collect(),
            ))
        })()),
        "urllib.request.Request" => Some((|| {
            let url = ext_arg(&pos, &kw, 0, "url")
                .ok_or_else(|| PyErr::new("TypeError", "Request() missing url"))?
                .to_str();
            let data = ext_arg(&pos, &kw, 1, "data").cloned().unwrap_or(Val::None);
            let headers = ext_arg(&pos, &kw, 2, "headers")
                .cloned()
                .unwrap_or_else(|| Val::Dict(Vec::new()));
            let method = ext_kw_get(&kw, "method")
                .filter(|v| !matches!(v, Val::None))
                .map(|v| v.to_str().to_ascii_uppercase())
                .unwrap_or_else(|| {
                    if matches!(data, Val::None) {
                        "GET".into()
                    } else {
                        "POST".into()
                    }
                });
            Ok(Val::obj(
                "UrlRequest",
                vec![
                    ("full_url", Val::Str(url.clone())),
                    ("url", Val::Str(url)),
                    ("data", data),
                    ("headers", headers),
                    ("method", Val::Str(method)),
                ],
            ))
        })()),
        "urllib.request.urlopen" => Some((|| {
            let target = pos
                .first()
                .or_else(|| ext_kw_get(&kw, "url"))
                .ok_or_else(|| PyErr::new("TypeError", "urlopen() missing url"))?;
            let (url, req_data, headers, method) = if matches!(target, Val::Obj(k, _) if k == "UrlRequest")
            {
                (
                    target
                        .dict_get("url")
                        .or_else(|| target.dict_get("full_url"))
                        .map(Val::to_str)
                        .unwrap_or_default(),
                    target.dict_get("data").cloned().unwrap_or(Val::None),
                    target.dict_get("headers").cloned(),
                    target.dict_get("method").map(Val::to_str),
                )
            } else {
                (target.to_str(), Val::None, None, None)
            };
            let data = ext_arg(&pos, &kw, 1, "data")
                .filter(|v| !matches!(v, Val::None))
                .cloned()
                .unwrap_or(req_data);
            let timeout = ext_arg(&pos, &kw, 2, "timeout")
                .filter(|v| !matches!(v, Val::None))
                .cloned();
            let is_post = !matches!(data, Val::None)
                || method
                    .as_deref()
                    .is_some_and(|m| m.eq_ignore_ascii_case("POST"));
            let mut req_kw = Vec::new();
            if let Some(h) = headers
                && !matches!(h, Val::None)
            {
                req_kw.push(("headers".into(), h));
            }
            if !matches!(data, Val::None) {
                req_kw.push(("data".into(), data));
            }
            if let Some(t) = timeout {
                req_kw.push(("timeout".into(), t));
            }
            let builtin = if is_post {
                "requests.post"
            } else {
                "requests.get"
            };
            rt.call_builtin(builtin, vec![Val::Str(url)], req_kw)
        })()),
        "json.load" => Some((|| {
            let mut fp = pos
                .into_iter()
                .next()
                .ok_or_else(|| PyErr::new("TypeError", "json.load() missing file object"))?;
            let raw = rt.call_method(&mut fp, "read", vec![], vec![])?;
            let text = match raw {
                Val::Bytes(b) => String::from_utf8_lossy(&b).into_owned(),
                other => other.to_str(),
            };
            py_rt::json_parse(&text)
        })()),
        "json.dump" => Some((|| {
            let obj = pos
                .first()
                .cloned()
                .ok_or_else(|| PyErr::new("TypeError", "json.dump() missing obj"))?;
            let mut fp = pos
                .get(1)
                .cloned()
                .ok_or_else(|| PyErr::new("TypeError", "json.dump() missing fp"))?;
            let dumped = match rt.call_builtin("json.dumps", vec![obj.clone()], kw) {
                Ok(v) => v,
                Err(e) if e.kind == "NameError" => Val::Str(py_rt::json_stringify(&obj)),
                Err(e) => return Err(e),
            };
            rt.call_method(&mut fp, "write", vec![dumped], vec![])?;
            Ok(Val::None)
        })()),
        "csv.writer" => Some((|| {
            let fp = pos
                .first()
                .cloned()
                .ok_or_else(|| PyErr::new("TypeError", "csv.writer() missing file object"))?;
            let delimiter = ext_kw_get(&kw, "delimiter")
                .map(Val::to_str)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| ",".into());
            let quotechar = ext_kw_get(&kw, "quotechar")
                .map(Val::to_str)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "\"".into());
            let lineterminator = ext_kw_get(&kw, "lineterminator")
                .map(Val::to_str)
                .unwrap_or_else(|| "\r\n".into());
            Ok(Val::obj(
                "CsvWriter",
                vec![
                    ("fp", fp),
                    ("delimiter", Val::Str(delimiter)),
                    ("quotechar", Val::Str(quotechar)),
                    ("lineterminator", Val::Str(lineterminator)),
                ],
            ))
        })()),
        "csv.reader" => Some((|| {
            let src = pos
                .first()
                .cloned()
                .ok_or_else(|| PyErr::new("TypeError", "csv.reader() missing iterable"))?;
            let delim = ext_kw_get(&kw, "delimiter")
                .and_then(|v| v.to_str().chars().next())
                .unwrap_or(',');
            let quote = ext_kw_get(&kw, "quotechar")
                .and_then(|v| v.to_str().chars().next())
                .unwrap_or('"');
            let text = ext_csv_read_source(rt, src)?;
            let rows = ext_csv_parse(&text, delim, quote);
            Ok(Val::List(
                rows.into_iter()
                    .map(|r| Val::List(r.into_iter().map(Val::Str).collect()))
                    .collect(),
            ))
        })()),
        "csv.DictReader" => Some((|| {
            let src = pos
                .first()
                .cloned()
                .ok_or_else(|| PyErr::new("TypeError", "csv.DictReader() missing iterable"))?;
            let delim = ext_kw_get(&kw, "delimiter")
                .and_then(|v| v.to_str().chars().next())
                .unwrap_or(',');
            let quote = ext_kw_get(&kw, "quotechar")
                .and_then(|v| v.to_str().chars().next())
                .unwrap_or('"');
            let restkey = ext_arg(&pos, &kw, 2, "restkey")
                .filter(|v| !matches!(v, Val::None))
                .map(Val::to_str);
            let restval = ext_arg(&pos, &kw, 3, "restval")
                .cloned()
                .unwrap_or(Val::None);
            let explicit_fields = match ext_arg(&pos, &kw, 1, "fieldnames") {
                Some(v) if !matches!(v, Val::None) => Some(
                    v.to_iter()?
                        .into_iter()
                        .map(|x| x.to_str())
                        .collect::<Vec<_>>(),
                ),
                _ => None,
            };
            let text = ext_csv_read_source(rt, src)?;
            let mut rows = ext_csv_parse(&text, delim, quote).into_iter();
            let fieldnames = match explicit_fields {
                Some(f) => f,
                None => match rows.next() {
                    Some(header) => header,
                    None => return Ok(Val::List(Vec::new())),
                },
            };
            let mut out = Vec::new();
            for row in rows {
                let mut entries = Vec::with_capacity(fieldnames.len());
                for (i, field) in fieldnames.iter().enumerate() {
                    let val = row
                        .get(i)
                        .map(|s| Val::Str(s.clone()))
                        .unwrap_or_else(|| restval.clone());
                    ext_vec_dict_set(&mut entries, field.clone(), val);
                }
                if row.len() > fieldnames.len()
                    && let Some(ref rk) = restkey
                {
                    let extra = row[fieldnames.len()..]
                        .iter()
                        .cloned()
                        .map(Val::Str)
                        .collect();
                    ext_vec_dict_set(&mut entries, rk.clone(), Val::List(extra));
                }
                out.push(Val::Dict(entries));
            }
            Ok(Val::List(out))
        })()),
        "os.environ.get" | "os.getenv" => Some((|| {
            let key = pos
                .first()
                .ok_or_else(|| PyErr::new("TypeError", format!("{name}() missing key")))?
                .to_str();
            let default = ext_arg(&pos, &kw, 1, "default")
                .cloned()
                .unwrap_or(Val::None);
            let env = ext_get_env(rt);
            Ok(env.dict_get(&key).cloned().unwrap_or(default))
        })()),
        "os.environ.setdefault" => Some((|| {
            let key = pos
                .first()
                .ok_or_else(|| PyErr::new("TypeError", "setdefault() missing key"))?
                .to_str();
            let default = ext_arg(&pos, &kw, 1, "default")
                .cloned()
                .unwrap_or_else(|| Val::Str(String::new()));
            let mut env = ext_get_env(rt);
            if let Some(existing) = env.dict_get(&key) {
                return Ok(existing.clone());
            }
            env.dict_set(key, default.clone());
            rt.set_global("__ratko_env", env);
            Ok(default)
        })()),
        "os.makedirs" | "os.mkdir" => Some((|| {
            if let Some(p) = pos.first().map(Val::to_str)
                && !p.is_empty()
            {
                ext_record_dir(rt, &p);
            }
            Ok(Val::None)
        })()),
        "os.chmod" => Some(Ok(Val::None)),
        "os.path.isdir" => Some((|| {
            let p = pos.first().map(Val::to_str).unwrap_or_default();
            Ok(Val::Bool(ext_is_dir(rt, &p)))
        })()),
        "os.path.isabs" => Some((|| {
            let p = pos.first().map(Val::to_str).unwrap_or_default();
            Ok(Val::Bool(p.starts_with('/')))
        })()),
        "os.path.getsize" => Some((|| {
            let p = pos.first().map(Val::to_str).unwrap_or_default();
            let sz = ext_read_file_bytes(rt, &p)
                .map(|b| b.len() as i64)
                .unwrap_or(0);
            Ok(Val::Int(sz))
        })()),
        "os.path.relpath" => Some((|| {
            let p = pos
                .first()
                .ok_or_else(|| PyErr::new("TypeError", "relpath() missing path"))?
                .to_str();
            let start = pos
                .get(1)
                .filter(|v| !matches!(v, Val::None))
                .map(Val::to_str)
                .unwrap_or_else(|| "/tmp".into());
            Ok(Val::Str(ext_relpath(&p, &start)))
        })()),
        "os.path.normpath" => Some((|| {
            let p = pos.first().map(Val::to_str).unwrap_or_default();
            Ok(Val::Str(ext_normpath(&p)))
        })()),
        "os.listdir" => Some(Ok(Val::List(Vec::new()))),
        "os.walk" => Some((|| {
            let top = pos.first().map(Val::to_str).unwrap_or_else(|| ".".into());
            Ok(Val::List(vec![Val::List(vec![
                Val::Str(top),
                Val::List(Vec::new()),
                Val::List(Vec::new()),
            ])]))
        })()),
        "os.getcwd" | "tempfile.gettempdir" => Some(Ok(Val::Str("/tmp".into()))),
        "tempfile.mkdtemp" => Some((|| {
            let seq = match rt.get_global("__ratko_mkdtemp_seq") {
                Val::Int(n) => n + 1,
                _ => 1,
            };
            rt.set_global("__ratko_mkdtemp_seq", Val::Int(seq));
            let dir = ext_arg(&pos, &kw, 2, "dir")
                .filter(|v| !matches!(v, Val::None))
                .map(Val::to_str)
                .unwrap_or_else(|| "/tmp".into());
            let prefix = ext_arg(&pos, &kw, 1, "prefix")
                .filter(|v| !matches!(v, Val::None))
                .map(Val::to_str)
                .unwrap_or_else(|| "ratko_dir_".into());
            let suffix = ext_arg(&pos, &kw, 0, "suffix")
                .filter(|v| !matches!(v, Val::None))
                .map(Val::to_str)
                .unwrap_or_default();
            let path = ext_join_paths(&[dir, format!("{prefix}{seq}{suffix}")]);
            ext_record_dir(rt, &path);
            Ok(Val::Str(path))
        })()),
        "pathlib.Path" | "pathlib.PosixPath" | "pathlib.PurePath" => Some((|| {
            let parts: Vec<String> = pos.iter().map(ext_path_arg_str).collect();
            let joined = if parts.is_empty() {
                ".".into()
            } else {
                ext_join_paths(&parts)
            };
            Ok(ext_make_path_obj(joined))
        })()),
        "platform.system" => Some(Ok(Val::Str("Linux".into()))),
        "platform.machine" => Some(Ok(Val::Str("aarch64".into()))),
        "platform.release" => Some(Ok(Val::Str("6.1".into()))),
        "platform.python_version" => Some(Ok(Val::Str("3.11.0".into()))),
        "mimetypes.guess_type" => Some((|| {
            let url = pos.first().map(Val::to_str).unwrap_or_default();
            let mime = ext_guess_mime(&url).map(|m| Val::Str(m.to_owned()));
            Ok(Val::List(vec![mime.unwrap_or(Val::None), Val::None]))
        })()),
        "sys.modules.get" => Some(Ok(ext_arg(&pos, &kw, 1, "default")
            .cloned()
            .unwrap_or(Val::None))),
        "asyncio.get_running_loop" | "asyncio.get_event_loop" => {
            Some(Ok(Val::obj("EventLoop", vec![])))
        }
        "asyncio.as_completed" => Some((|| {
            let fs = pos
                .into_iter()
                .next()
                .unwrap_or_else(|| Val::List(Vec::new()));
            match fs {
                Val::List(_) => Ok(fs),
                other => other.to_iter().map(Val::List),
            }
        })()),
        "PIL.ImageFont.truetype" => Some((|| {
            let font = ext_arg(&pos, &kw, 0, "font")
                .map(Val::to_str)
                .unwrap_or_default();
            let size = ext_arg(&pos, &kw, 1, "size")
                .and_then(|v| v.to_int().ok())
                .unwrap_or(10);
            Ok(Val::obj(
                "PilFont",
                vec![("size", Val::Int(size)), ("font", Val::Str(font))],
            ))
        })()),
        "PIL.ImageFont.load_default" => Some((|| {
            let size = ext_arg(&pos, &kw, 0, "size")
                .and_then(|v| v.to_int().ok())
                .unwrap_or(10);
            Ok(Val::obj("PilFont", vec![("size", Val::Int(size))]))
        })()),
        "PIL.ImageOps.expand" => Some(ext_pil_expand(rt, pos, kw)),
        "PIL.ImageEnhance.Brightness"
        | "PIL.ImageEnhance.Contrast"
        | "PIL.ImageEnhance.Color"
        | "PIL.ImageEnhance.Sharpness" => Some(Ok(Val::obj(
            "PilEnhance",
            vec![("img", pos.into_iter().next().unwrap_or(Val::None))],
        ))),

        // ====================================================================
        // Ratko / Hikka Utils
        // ====================================================================
        "utils.get_link" => Some((|| {
            let user = pos
                .first()
                .ok_or_else(|| PyErr::new("TypeError", "utils.get_link() missing user"))?;
            let id = ext_entity_id_str(user);
            let display = ext_display_name(user);
            let label = if display.is_empty() { &id } else { &display };
            Ok(Val::Str(format!(
                "<a href=\"tg://user?id={id}\">{}</a>",
                ext_escape_html(label)
            )))
        })()),
        "utils.get_entity_url" => Some((|| {
            let entity = pos
                .first()
                .ok_or_else(|| PyErr::new("TypeError", "utils.get_entity_url() missing entity"))?;
            let openmsg = ext_arg(&pos, &kw, 1, "openmessage").is_some_and(Val::truthy);
            if let Some(u) = entity.dict_get("username").filter(|v| v.truthy()) {
                let uname = u.to_str();
                return Ok(Val::Str(format!(
                    "https://t.me/{}",
                    uname.trim_start_matches('@')
                )));
            }
            let id = ext_entity_id_i64(entity);
            let is_chat = matches!(entity, Val::Obj(k, _) if k == "Chat" || k == "Channel")
                || entity.dict_get("title").is_some_and(Val::truthy)
                || id < 0;
            if is_chat {
                let bare = ext_bare_channel_id(id);
                Ok(Val::Str(format!("https://t.me/c/{bare}")))
            } else if openmsg {
                Ok(Val::Str(format!("tg://openmessage?user_id={id}")))
            } else {
                Ok(Val::Str(format!("tg://user?id={id}")))
            }
        })()),
        "utils.get_message_link" => Some((|| {
            let msg = pos
                .first()
                .ok_or_else(|| PyErr::new("TypeError", "utils.get_message_link() missing msg"))?;
            let msg_id = msg
                .dict_get("id")
                .or_else(|| msg.dict_get("msg_id"))
                .and_then(|v| v.to_int().ok())
                .unwrap_or(0);
            if let Some(uname) = msg
                .dict_get("chat")
                .and_then(|c| c.dict_get("username"))
                .filter(|v| v.truthy())
            {
                return Ok(Val::Str(format!(
                    "https://t.me/{}/{msg_id}",
                    uname.to_str().trim_start_matches('@')
                )));
            }
            let chat_id = msg
                .dict_get("chat_id")
                .and_then(|v| v.to_int().ok())
                .unwrap_or(0);
            if chat_id < 0 {
                let bare = ext_bare_channel_id(chat_id);
                Ok(Val::Str(format!("https://t.me/c/{bare}/{msg_id}")))
            } else {
                Ok(Val::Str(format!(
                    "tg://openmessage?user_id={chat_id}&message_id={msg_id}"
                )))
            }
        })()),
        "utils.ascii_face" => Some((|| {
            const FACES: &[&str] = &[
                "¯\\_(ツ)_/¯",
                "( ͡° ͜ʖ ͡°)",
                "ಠ_ಠ",
                "(╯°□°)╯︵ ┻━┻",
                "(づ｡◕‿‿◕｡)づ",
                "ʕ•ᴥ•ʔ",
                "༼ つ ◕_◕ ༽つ",
                "(ノಠ益ಠ)ノ彡┻━┻",
                "(•_•)",
                "(☞ﾟヮﾟ)☞",
                "ヾ(⌐■_■)ノ♪",
                "(｡◕‿◕｡)",
                "(¬_¬)",
                "(ಥ﹏ಥ)",
                "(ง'̀-'́)ง",
            ];
            let idx = ext_rand_below(rt, FACES.len() as u64) as usize;
            Ok(Val::Str(FACES[idx].to_owned()))
        })()),
        "contextvars.Context" | "contextvars.copy_context" => Some(Ok(Val::obj("Context", vec![]))),
        "aiogram.types.InputTextMessageContent" | "aiogram.types.InlineQueryResultArticle" => {
            let keys: &[&str] = if name.ends_with("InputTextMessageContent") {
                &["message_text", "parse_mode"]
            } else {
                &["id", "title", "input_message_content"]
            };
            let mut fields = keys
                .iter()
                .zip(pos)
                .map(|(k, v)| (k.to_string(), v))
                .collect::<Vec<_>>();
            fields.extend(kw);
            if name.ends_with("InlineQueryResultArticle") {
                fields.push(("type".into(), Val::Str("article".into())));
            }
            Some(Ok(Val::Obj(
                name.rsplit('.').next().unwrap().into(),
                fields.into(),
            )))
        }
        "utils.rand" | "inline.rand" | "inline.utils.rand" => Some((|| {
            let size = pos
                .first()
                .and_then(|v| v.to_int().ok())
                .unwrap_or(8)
                .clamp(0, 65_536) as usize;
            let bytes = ext_random_bytes(rt, size.div_ceil(2));
            let mut hex = ext_to_hex(&bytes);
            hex.truncate(size);
            Ok(Val::Str(hex))
        })()),
        "utils.get_args_split_by" => Some((|| {
            let msg = pos.first().cloned().unwrap_or(Val::None);
            let sep = ext_arg(&pos, &kw, 1, "separator")
                .map(Val::to_str)
                .unwrap_or_else(|| " ".into());
            let raw = rt
                .call_builtin("utils.get_args_raw", vec![msg], vec![])?
                .to_str();
            if raw.is_empty() {
                return Ok(Val::List(Vec::new()));
            }
            if sep.is_empty() {
                let trimmed = raw.trim();
                return Ok(Val::List(if trimmed.is_empty() {
                    Vec::new()
                } else {
                    vec![Val::Str(trimmed.to_owned())]
                }));
            }
            let parts = raw
                .split(&sep)
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .map(|s| Val::Str(s.to_owned()))
                .collect();
            Ok(Val::List(parts))
        })()),
        "utils.get_base_dir" => Some(Ok(Val::Str(".ratko".into()))),
        "utils.get_named_platform" => Some(Ok(Val::Str("Ratko Rust".into()))),
        "utils.get_user" => Some((|| {
            let Some(msg) = pos.first() else {
                return Ok(Val::None);
            };
            if let Some(sender) = msg.dict_get("sender")
                && !matches!(sender, Val::None)
            {
                return Ok(sender.clone());
            }
            if msg.dict_get("out").is_some_and(Val::truthy) {
                return Ok(rt.get_self("_me"));
            }
            if let Some(sid) = msg.dict_get("sender_id").filter(|v| v.truthy()) {
                return Ok(Val::obj("User", vec![("id", sid.clone())]));
            }
            Ok(Val::None)
        })()),
        "utils.get_target" => Some((|| {
            if let Some(reply) = rt.ctx.dict_get("reply")
                && reply.truthy()
                && let Some(sid) = reply.dict_get("sender_id").filter(|v| v.truthy())
            {
                return Ok(sid.clone());
            }
            let msg = pos.first().cloned().unwrap_or(Val::None);
            if let Ok(Val::List(args)) =
                rt.call_builtin("utils.get_args", vec![msg.clone()], vec![])
                && let Some(first) = args.first()
            {
                let s = first.to_str();
                if let Ok(id) = s.parse::<i64>() {
                    return Ok(Val::Int(id));
                }
                if s.starts_with('@') {
                    if let Ok(resp) = rt.rpc(Val::Dict(vec![
                        ("op".into(), Val::Str("get_entity".into())),
                        ("entity".into(), Val::Str(s.clone())),
                    ])) {
                        let ent = resp.dict_get("entity").unwrap_or(&resp);
                        if let Some(id) = ent.dict_get("id").filter(|v| v.truthy()) {
                            return Ok(id.clone());
                        }
                    }
                    return Ok(Val::Str(s));
                }
            }
            if msg.dict_get("is_private").is_some_and(Val::truthy)
                && let Some(cid) = msg.dict_get("chat_id").filter(|v| v.truthy())
            {
                return Ok(cid.clone());
            }
            Ok(msg
                .dict_get("sender_id")
                .filter(|v| v.truthy())
                .cloned()
                .unwrap_or(Val::None))
        })()),
        "emoji.distinct_emoji_list"
        | "grapheme.graphemes"
        | "grapheme.length"
        | "grapheme.slice" => Some((|| {
            let text = pos
                .first()
                .ok_or_else(|| PyErr::new("TypeError", "missing text"))?
                .to_str();
            let parts = rt.rpc(Val::Dict(vec![
                (
                    "op".into(),
                    Val::Str(
                        if name == "emoji.distinct_emoji_list" {
                            "distinct_emoji"
                        } else {
                            "graphemes"
                        }
                        .into(),
                    ),
                ),
                ("text".into(), Val::Str(text)),
            ]))?;
            match name {
                "grapheme.length" => Ok(Val::Int(parts.py_len()?)),
                "grapheme.slice" => {
                    let start = pos
                        .get(1)
                        .filter(|v| v.truthy())
                        .map(Val::to_int)
                        .transpose()?;
                    let end = pos
                        .get(2)
                        .filter(|v| !matches!(v, Val::None))
                        .map(Val::to_int)
                        .transpose()?;
                    Ok(Val::Str(
                        parts
                            .slice(start, end, None)?
                            .to_iter()?
                            .iter()
                            .map(Val::to_str)
                            .collect(),
                    ))
                }
                _ => Ok(parts),
            }
        })()),
        "utils.uptime" | "utils.formatted_uptime" => Some((|| {
            let t = rt
                .ctx
                .dict_get("uptime")
                .map(Val::to_int)
                .transpose()?
                .unwrap_or(0);
            if name == "utils.uptime" {
                return Ok(Val::Int(t));
            }
            let days = t / 86400;
            let time = format!("{}:{:02}:{:02}", t / 3600 % 24, t / 60 % 60, t % 60);
            Ok(Val::Str(if days > 0 {
                format!("{days} day(s), {time}")
            } else {
                time
            }))
        })()),
        "utils.get_topic" => Some((|| {
            let Some(msg) = pos.first() else {
                return Ok(Val::None);
            };
            let Some(reply_to) = msg.dict_get("reply_to") else {
                return Ok(Val::None);
            };
            if !reply_to.dict_get("forum_topic").is_some_and(Val::truthy) {
                return Ok(Val::None);
            }
            let topic_id = reply_to
                .dict_get("reply_to_top_id")
                .filter(|v| v.truthy())
                .or_else(|| reply_to.dict_get("reply_to_msg_id").filter(|v| v.truthy()))
                .cloned()
                .unwrap_or(Val::None);
            Ok(topic_id)
        })()),
        "utils.register_placeholder" => Some((|| {
            if let Some(pname) = pos.first().map(Val::to_str) {
                let mut map = match rt.get_global("__ratko_placeholders") {
                    Val::Dict(m) => Val::Dict(m),
                    _ => Val::Dict(Vec::new()),
                };
                let val = pos.get(1).cloned().unwrap_or(Val::None);
                map.dict_set(pname, val);
                rt.set_global("__ratko_placeholders", map);
            }
            Ok(Val::None)
        })()),
        "utils.dnd" => Some(Ok(Val::Bool(true))),
        "pointers.PointerDict" | "pointers.PointerList" => Some((|| {
            let ns = ext_arg(&pos, &kw, 1, "module")
                .ok_or_else(|| PyErr::new("TypeError", "missing module"))?
                .to_str();
            let key = ext_arg(&pos, &kw, 2, "key")
                .ok_or_else(|| PyErr::new("TypeError", "missing key"))?
                .to_str();
            let default = ext_arg(&pos, &kw, 3, "default")
                .cloned()
                .unwrap_or_else(|| {
                    if name.ends_with("Dict") {
                        Val::Dict(vec![])
                    } else {
                        Val::List(vec![])
                    }
                });
            let value = rt.db_get(&ns, &key, default)?;
            Ok(Val::obj(
                "DbPointer",
                vec![
                    ("ns", Val::Str(ns)),
                    ("key", Val::Str(key)),
                    ("value", value),
                ],
            ))
        })()),
        "utils.wait_for_content_channel" => Some(
            rt.rpc(Val::Dict(vec![(
                "op".into(),
                Val::Str("content_channel".into()),
            )]))
            .and_then(|v| v.get_attr("id")),
        ),
        "utils.asset_channel" => Some((|| {
            let mut fields = vec![("op".into(), Val::Str("asset_channel".into()))];
            for (idx, key) in ["title", "description"].iter().enumerate() {
                fields.push((
                    key.to_string(),
                    ext_arg(&pos, &kw, idx + 1, key)
                        .cloned()
                        .unwrap_or(Val::None),
                ));
            }
            for key in ["channel", "forum", "invite_bot"] {
                fields.push((
                    key.into(),
                    Val::Bool(ext_kw_get(&kw, key).is_some_and(Val::truthy)),
                ));
            }
            let Val::Dict(data) = rt.rpc(Val::Dict(fields))? else {
                return Err(PyErr::new("RuntimeError", "invalid asset channel"));
            };
            let channel = Val::Obj("Channel".into(), data.into());
            let created = channel.get_attr("created")?;
            Ok(Val::List(vec![channel, created]))
        })()),
        "utils.asset_forum_topic" => Some(ext_asset_forum_topic(rt, pos, kw)),
        _ => Some(rt.call_builtin(name, pos, kw)),
    }
}

fn call_stdlib_or_builtin(
    rt: &mut Rt,
    name: &str,
    pos: Vec<Val>,
    kw: Vec<(String, Val)>,
) -> PyRes<Val> {
    call_stdlib_ext(rt, name, pos, kw)
        .unwrap_or_else(|| Err(PyErr::new("NameError", name.to_owned())))
}

fn call_stdlib_or_method(
    rt: &mut Rt,
    recv: &mut Val,
    name: &str,
    pos: Vec<Val>,
    kw: Vec<(String, Val)>,
) -> PyRes<Val> {
    if let Val::Obj(ref k, _) = *recv
        && matches!(
            k.as_str(),
            "DateTime"
                | "Time"
                | "TimeDelta"
                | "UrlParts"
                | "CsvWriter"
                | "PathObj"
                | "EventLoop"
                | "PilEnhance"
                | "IdentityDecorator"
        )
    {
        if let Some(res) = call_stdlib_method(rt, recv, name, pos, kw) {
            return res;
        }
        return Err(PyErr::new(
            "AttributeError",
            format!("object has no method '{name}'"),
        ));
    }
    rt.call_method(recv, name, pos, kw)
}

fn call_stdlib_method(
    rt: &mut Rt,
    recv: &mut Val,
    name: &str,
    pos: Vec<Val>,
    kw: Vec<(String, Val)>,
) -> Option<PyRes<Val>> {
    let kind = match recv {
        Val::Obj(k, _) => k.clone(),
        _ => return None,
    };
    match kind.as_str() {
        "DateTime" => match name {
            "timestamp" => Some((|| {
                let (ts, ..) = ext_dt_extract(recv)?;
                Ok(Val::Float(ts))
            })()),
            "strftime" => Some((|| {
                let fmt = pos
                    .first()
                    .ok_or_else(|| PyErr::new("TypeError", "strftime() missing format"))?
                    .to_str();
                let (_, parts, tzinfo, _) = ext_dt_extract(recv)?;
                let (off_secs, tz_name) = ext_tz_display(&tzinfo);
                Ok(Val::Str(ext_strftime(
                    &fmt,
                    &parts,
                    Some(off_secs),
                    Some(&tz_name),
                )))
            })()),
            "isoformat" => Some((|| {
                let (_, parts, tzinfo, is_date) = ext_dt_extract(recv)?;
                if is_date {
                    return Ok(Val::Str(format!(
                        "{:04}-{:02}-{:02}",
                        parts.year, parts.month, parts.day
                    )));
                }
                let sep = ext_arg(&pos, &kw, 0, "sep")
                    .map(Val::to_str)
                    .unwrap_or_else(|| "T".into());
                let timespec = ext_arg(&pos, &kw, 1, "timespec")
                    .map(Val::to_str)
                    .unwrap_or_else(|| "auto".into());
                let time_str = ext_format_iso_time(
                    parts.hour,
                    parts.minute,
                    parts.second,
                    parts.microsecond,
                    &timespec,
                )?;
                let mut out = format!(
                    "{:04}-{:02}-{:02}{sep}{time_str}",
                    parts.year, parts.month, parts.day
                );
                if !matches!(tzinfo, Val::None) {
                    let off = ext_tz_offset_secs(&tzinfo).round() as i64;
                    out.push_str(&ext_format_iso_offset(off));
                }
                Ok(Val::Str(out))
            })()),
            "replace" => Some((|| {
                let (_, parts, orig_tz, is_date) = ext_dt_extract(recv)?;
                let year = match ext_arg(&pos, &kw, 0, "year") {
                    Some(v) => v.to_int()?,
                    None => parts.year,
                };
                let month = match ext_arg(&pos, &kw, 1, "month") {
                    Some(v) => v.to_int()?,
                    None => parts.month,
                };
                let day = match ext_arg(&pos, &kw, 2, "day") {
                    Some(v) => v.to_int()?,
                    None => parts.day,
                };
                let hour = match ext_arg(&pos, &kw, 3, "hour") {
                    Some(v) => v.to_int()?,
                    None => parts.hour,
                };
                let minute = match ext_arg(&pos, &kw, 4, "minute") {
                    Some(v) => v.to_int()?,
                    None => parts.minute,
                };
                let second = match ext_arg(&pos, &kw, 5, "second") {
                    Some(v) => v.to_int()?,
                    None => parts.second,
                };
                let microsecond = match ext_arg(&pos, &kw, 6, "microsecond") {
                    Some(v) => v.to_int()?,
                    None => parts.microsecond,
                };
                let tzinfo = match ext_arg(&pos, &kw, 7, "tzinfo") {
                    Some(v) => v.clone(),
                    None => orig_tz,
                };
                ext_make_datetime(
                    year,
                    month,
                    day,
                    hour,
                    minute,
                    second,
                    microsecond,
                    tzinfo,
                    is_date,
                )
            })()),
            "astimezone" => Some((|| {
                let (ts, ..) = ext_dt_extract(recv)?;
                let target_tz = ext_arg(&pos, &kw, 0, "tz")
                    .filter(|v| !matches!(v, Val::None))
                    .cloned()
                    .unwrap_or_else(|| Val::obj("TimeZone", vec![("offset", Val::Float(0.0))]));
                ext_make_datetime_from_ts(ts, target_tz, false)
            })()),
            "date" => Some((|| {
                let (_, parts, ..) = ext_dt_extract(recv)?;
                ext_make_datetime(
                    parts.year,
                    parts.month,
                    parts.day,
                    0,
                    0,
                    0,
                    0,
                    Val::None,
                    true,
                )
            })()),
            "time" => Some((|| {
                let (_, parts, tzinfo, _) = ext_dt_extract(recv)?;
                Ok(Val::obj(
                    "Time",
                    vec![
                        ("hour", Val::Int(parts.hour)),
                        ("minute", Val::Int(parts.minute)),
                        ("second", Val::Int(parts.second)),
                        ("microsecond", Val::Int(parts.microsecond)),
                        ("tzinfo", tzinfo),
                    ],
                ))
            })()),
            "weekday" => Some((|| {
                let (_, parts, ..) = ext_dt_extract(recv)?;
                Ok(Val::Int(parts.wday))
            })()),
            "isoweekday" => Some((|| {
                let (_, parts, ..) = ext_dt_extract(recv)?;
                Ok(Val::Int(parts.wday + 1))
            })()),
            _ => None,
        },
        "Time" => match name {
            "isoformat" => Some((|| {
                let hour = recv
                    .dict_get("hour")
                    .and_then(|v| v.to_int().ok())
                    .unwrap_or(0);
                let minute = recv
                    .dict_get("minute")
                    .and_then(|v| v.to_int().ok())
                    .unwrap_or(0);
                let second = recv
                    .dict_get("second")
                    .and_then(|v| v.to_int().ok())
                    .unwrap_or(0);
                let microsecond = recv
                    .dict_get("microsecond")
                    .and_then(|v| v.to_int().ok())
                    .unwrap_or(0);
                let timespec = ext_arg(&pos, &kw, 0, "timespec")
                    .map(Val::to_str)
                    .unwrap_or_else(|| "auto".into());
                let mut out = ext_format_iso_time(hour, minute, second, microsecond, &timespec)?;
                if let Some(tz) = recv.dict_get("tzinfo")
                    && !matches!(tz, Val::None)
                {
                    let off = ext_tz_offset_secs(tz).round() as i64;
                    out.push_str(&ext_format_iso_offset(off));
                }
                Ok(Val::Str(out))
            })()),
            "strftime" => Some((|| {
                let fmt = pos
                    .first()
                    .ok_or_else(|| PyErr::new("TypeError", "strftime() missing format"))?
                    .to_str();
                let parts = ExtDateParts {
                    year: 1900,
                    month: 1,
                    day: 1,
                    hour: recv
                        .dict_get("hour")
                        .and_then(|v| v.to_int().ok())
                        .unwrap_or(0),
                    minute: recv
                        .dict_get("minute")
                        .and_then(|v| v.to_int().ok())
                        .unwrap_or(0),
                    second: recv
                        .dict_get("second")
                        .and_then(|v| v.to_int().ok())
                        .unwrap_or(0),
                    microsecond: recv
                        .dict_get("microsecond")
                        .and_then(|v| v.to_int().ok())
                        .unwrap_or(0),
                    wday: 0,
                    yday: 1,
                };
                let tz = recv.dict_get("tzinfo").cloned().unwrap_or(Val::None);
                let (off, tzn) = ext_tz_display(&tz);
                Ok(Val::Str(ext_strftime(&fmt, &parts, Some(off), Some(&tzn))))
            })()),
            _ => None,
        },
        "TimeDelta" => match name {
            "total_seconds" => Some((|| {
                if let Some(v) = recv.dict_get("total_secs") {
                    return Ok(Val::Float(v.to_float()?));
                }
                let days = recv
                    .dict_get("days")
                    .and_then(|v| v.to_float().ok())
                    .unwrap_or(0.0);
                let secs = recv
                    .dict_get("seconds")
                    .and_then(|v| v.to_float().ok())
                    .unwrap_or(0.0);
                let us = recv
                    .dict_get("microseconds")
                    .and_then(|v| v.to_float().ok())
                    .unwrap_or(0.0);
                Ok(Val::Float(days * 86_400.0 + secs + us / 1_000_000.0))
            })()),
            _ => None,
        },
        "UrlParts" => match name {
            "geturl" => Some(ext_url_unparse_val(recv, true)),
            _ => None,
        },
        "CsvWriter" => match name {
            "writerow" => Some((|| {
                let row = pos
                    .first()
                    .ok_or_else(|| PyErr::new("TypeError", "writerow() missing row"))?
                    .to_iter()?;
                ext_csv_write_one(rt, recv, &row)
            })()),
            "writerows" => Some((|| {
                let rows = pos
                    .first()
                    .ok_or_else(|| PyErr::new("TypeError", "writerows() missing rows"))?
                    .to_iter()?;
                for row_val in rows {
                    let row = row_val.to_iter()?;
                    ext_csv_write_one(rt, recv, &row)?;
                }
                Ok(Val::None)
            })()),
            _ => None,
        },
        "PathObj" => {
            let path = recv.dict_get("path").map(Val::to_str).unwrap_or_default();
            match name {
                "exists" => Some(Ok(Val::Bool(
                    ext_file_exists(rt, &path) || ext_is_dir(rt, &path),
                ))),
                "is_file" => Some(Ok(Val::Bool(ext_file_exists(rt, &path)))),
                "is_dir" => Some(Ok(Val::Bool(ext_is_dir(rt, &path)))),
                "read_text" => Some((|| {
                    let bytes = ext_read_file_bytes(rt, &path)?;
                    Ok(Val::Str(String::from_utf8_lossy(&bytes).into_owned()))
                })()),
                "read_bytes" => Some((|| {
                    let bytes = ext_read_file_bytes(rt, &path)?;
                    Ok(Val::Bytes(bytes))
                })()),
                "write_text" => Some((|| {
                    let text = pos
                        .first()
                        .ok_or_else(|| PyErr::new("TypeError", "write_text() missing data"))?
                        .to_str();
                    let char_len = text.chars().count() as i64;
                    rt.rpc(Val::Dict(vec![
                        ("op".into(), Val::Str("write_file".into())),
                        ("token".into(), Val::Str(path)),
                        (
                            "bytes_b64".into(),
                            Val::Str(ext_b64_encode(text.as_bytes())),
                        ),
                    ]))?;
                    Ok(Val::Int(char_len))
                })()),
                "write_bytes" => Some((|| {
                    let data = match pos.first() {
                        Some(Val::Bytes(b)) => b.clone(),
                        Some(Val::Str(s)) => s.as_bytes().to_vec(),
                        Some(_) => {
                            return Err(PyErr::new("TypeError", "write_bytes() expects bytes"));
                        }
                        None => return Err(PyErr::new("TypeError", "write_bytes() missing data")),
                    };
                    let len = data.len() as i64;
                    rt.rpc(Val::Dict(vec![
                        ("op".into(), Val::Str("write_file".into())),
                        ("token".into(), Val::Str(path)),
                        ("bytes_b64".into(), Val::Str(ext_b64_encode(&data))),
                    ]))?;
                    Ok(Val::Int(len))
                })()),
                "mkdir" => Some((|| {
                    ext_record_dir(rt, &path);
                    Ok(Val::None)
                })()),
                "unlink" => Some((|| {
                    let _ = rt.rpc(Val::Dict(vec![
                        ("op".into(), Val::Str("remove_file".into())),
                        ("path".into(), Val::Str(path)),
                    ]));
                    Ok(Val::None)
                })()),
                "resolve" => Some((|| {
                    let abs = if path.starts_with('/') {
                        ext_normpath(&path)
                    } else {
                        ext_normpath(&format!("/tmp/{path}"))
                    };
                    Ok(ext_make_path_obj(abs))
                })()),
                "as_posix" => Some(Ok(Val::Str(path.replace('\\', "/")))),
                "joinpath" => Some((|| {
                    let mut parts = vec![path];
                    for p in &pos {
                        parts.push(ext_path_arg_str(p));
                    }
                    Ok(ext_make_path_obj(ext_join_paths(&parts)))
                })()),
                _ => None,
            }
        }
        "EventLoop" => match name {
            "time" => Some(rt.call_builtin("time.time", vec![], vec![])),
            "is_running" => Some(Ok(Val::Bool(true))),
            "create_task" => Some(rt.call_builtin("asyncio.create_task", pos, kw)),
            "call_later" | "call_soon" => Some(Ok(Val::obj("TimerHandle", vec![]))),
            _ => None,
        },
        "TimerHandle" => match name {
            "cancel" => Some(Ok(Val::None)),
            "cancelled" => Some(Ok(Val::Bool(false))),
            _ => None,
        },
        "PilEnhance" => match name {
            "enhance" => Some(Ok(recv.dict_get("img").cloned().unwrap_or(Val::None))),
            _ => None,
        },
        "IdentityDecorator" => match name {
            "__call__" => Some(Ok(pos.into_iter().next().unwrap_or(Val::None))),
            _ => None,
        },
        _ => None,
    }
}

// ============================================================================
// Argument & Container Helpers
// ============================================================================

fn ext_kw_get<'a>(kw: &'a [(String, Val)], key: &str) -> Option<&'a Val> {
    kw.iter().rev().find(|(k, _)| k == key).map(|(_, v)| v)
}

fn ext_arg<'a>(pos: &'a [Val], kw: &'a [(String, Val)], idx: usize, key: &str) -> Option<&'a Val> {
    pos.get(idx).or_else(|| ext_kw_get(kw, key))
}

fn ext_vec_dict_set(entries: &mut Vec<(String, Val)>, key: String, val: Val) {
    if let Some((_, slot)) = entries.iter_mut().find(|(k, _)| k == &key) {
        *slot = val;
    } else {
        entries.push((key, val));
    }
}

// ============================================================================
// Time & Calendar Helpers (Howard Hinnant civil_from_days / days_from_civil)
// ============================================================================

#[derive(Clone, Copy)]
struct ExtDateParts {
    year: i64,
    month: i64,
    day: i64,
    hour: i64,
    minute: i64,
    second: i64,
    microsecond: i64,
    wday: i64, // Monday = 0 .. Sunday = 6
    yday: i64, // 1 ..= 366
}

fn ext_now_secs(rt: &mut Rt) -> PyRes<f64> {
    rt.call_builtin("time.time", vec![], vec![])?.to_float()
}

fn ext_is_leap(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn ext_days_in_month(year: i64, month: i64) -> i64 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if ext_is_leap(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

fn ext_civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    (year, m as i64, d as i64)
}

fn ext_days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = month as u64;
    let doy = (153 * if m > 2 { m - 3 } else { m + 9 } + 2) / 5 + (day as u64) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + (doe as i64) - 719_468
}

fn ext_validate_ymd_hms(
    year: i64,
    month: i64,
    day: i64,
    hour: i64,
    minute: i64,
    second: i64,
    microsecond: i64,
) -> PyRes<()> {
    if !(1..=9999).contains(&year) {
        return Err(PyErr::new(
            "ValueError",
            format!("year {year} is out of range"),
        ));
    }
    if !(1..=12).contains(&month) {
        return Err(PyErr::new("ValueError", "month must be in 1..12"));
    }
    let max_day = ext_days_in_month(year, month);
    if !(1..=max_day).contains(&day) {
        return Err(PyErr::new("ValueError", "day is out of range for month"));
    }
    if !(0..=23).contains(&hour) {
        return Err(PyErr::new("ValueError", "hour must be in 0..23"));
    }
    if !(0..=59).contains(&minute) {
        return Err(PyErr::new("ValueError", "minute must be in 0..59"));
    }
    if !(0..=59).contains(&second) {
        return Err(PyErr::new("ValueError", "second must be in 0..59"));
    }
    if !(0..=999_999).contains(&microsecond) {
        return Err(PyErr::new("ValueError", "microsecond must be in 0..999999"));
    }
    Ok(())
}

fn ext_ts_to_parts(ts: f64) -> PyRes<ExtDateParts> {
    if !ts.is_finite() || !(-62_135_596_800.0..=253_402_300_800.0).contains(&ts) {
        return Err(PyErr::new("ValueError", "timestamp out of range"));
    }
    let floor_s = ts.floor();
    let mut secs = floor_s as i64;
    let mut micros = ((ts - floor_s) * 1_000_000.0).round() as i64;
    if micros >= 1_000_000 {
        secs += 1;
        micros -= 1_000_000;
    } else if micros < 0 {
        secs -= 1;
        micros += 1_000_000;
    }
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400);
    let (year, month, day) = ext_civil_from_days(days);
    let hour = sod / 3_600;
    let minute = (sod % 3_600) / 60;
    let second = sod % 60;
    let wday = (days + 3).rem_euclid(7);
    let yday = days - ext_days_from_civil(year, 1, 1) + 1;
    Ok(ExtDateParts {
        year,
        month,
        day,
        hour,
        minute,
        second,
        microsecond: micros,
        wday,
        yday,
    })
}

fn ext_make_struct_time(ts: f64) -> PyRes<Val> {
    let p = ext_ts_to_parts(ts)?;
    Ok(Val::obj(
        "StructTime",
        vec![
            ("tm_year", Val::Int(p.year)),
            ("tm_mon", Val::Int(p.month)),
            ("tm_mday", Val::Int(p.day)),
            ("tm_hour", Val::Int(p.hour)),
            ("tm_min", Val::Int(p.minute)),
            ("tm_sec", Val::Int(p.second)),
            ("tm_wday", Val::Int(p.wday)),
            ("tm_yday", Val::Int(p.yday)),
            ("tm_isdst", Val::Int(0)),
        ],
    ))
}

fn ext_time_tuple_parts(v: &Val) -> PyRes<ExtDateParts> {
    match v {
        Val::Int(_) | Val::Float(_) => ext_ts_to_parts(v.to_float()?),
        Val::List(items) if items.len() >= 6 => {
            let year = items[0].to_int()?;
            let month = items[1].to_int()?;
            let day = items[2].to_int()?;
            let hour = items[3].to_int()?;
            let minute = items[4].to_int()?;
            let second = items[5].to_int()?;
            let days = ext_days_from_civil(year, month, day);
            let wday = items
                .get(6)
                .and_then(|x| x.to_int().ok())
                .unwrap_or_else(|| (days + 3).rem_euclid(7));
            let yday = items
                .get(7)
                .and_then(|x| x.to_int().ok())
                .unwrap_or_else(|| days - ext_days_from_civil(year, 1, 1) + 1);
            Ok(ExtDateParts {
                year,
                month,
                day,
                hour,
                minute,
                second,
                microsecond: 0,
                wday: wday.rem_euclid(7),
                yday,
            })
        }
        Val::Obj(k, _) if k == "DateTime" => Ok(ext_dt_extract(v)?.1),
        Val::Obj(_, _) | Val::Dict(_) => {
            let year = v
                .dict_get("tm_year")
                .or_else(|| v.dict_get("year"))
                .and_then(|x| x.to_int().ok())
                .unwrap_or(1970);
            let month = v
                .dict_get("tm_mon")
                .or_else(|| v.dict_get("month"))
                .and_then(|x| x.to_int().ok())
                .unwrap_or(1);
            let day = v
                .dict_get("tm_mday")
                .or_else(|| v.dict_get("day"))
                .and_then(|x| x.to_int().ok())
                .unwrap_or(1);
            let hour = v
                .dict_get("tm_hour")
                .or_else(|| v.dict_get("hour"))
                .and_then(|x| x.to_int().ok())
                .unwrap_or(0);
            let minute = v
                .dict_get("tm_min")
                .or_else(|| v.dict_get("minute"))
                .and_then(|x| x.to_int().ok())
                .unwrap_or(0);
            let second = v
                .dict_get("tm_sec")
                .or_else(|| v.dict_get("second"))
                .and_then(|x| x.to_int().ok())
                .unwrap_or(0);
            let days = ext_days_from_civil(year, month, day);
            let wday = v
                .dict_get("tm_wday")
                .and_then(|x| x.to_int().ok())
                .unwrap_or_else(|| (days + 3).rem_euclid(7));
            let yday = v
                .dict_get("tm_yday")
                .and_then(|x| x.to_int().ok())
                .unwrap_or_else(|| days - ext_days_from_civil(year, 1, 1) + 1);
            Ok(ExtDateParts {
                year,
                month,
                day,
                hour,
                minute,
                second,
                microsecond: 0,
                wday: wday.rem_euclid(7),
                yday,
            })
        }
        _ => Err(PyErr::new(
            "TypeError",
            "Tuple or struct_time argument required",
        )),
    }
}

fn ext_offset_val_secs(v: &Val) -> PyRes<f64> {
    match v {
        Val::Obj(k, _) if k == "TimeDelta" => v
            .dict_get("total_secs")
            .map(Val::to_float)
            .transpose()
            .map(|o| o.unwrap_or(0.0)),
        Val::Obj(k, _) if k == "TimeZone" => match v.dict_get("offset") {
            Some(inner) => ext_offset_val_secs(inner),
            None => Ok(0.0),
        },
        Val::None => Ok(0.0),
        other => other.to_float(),
    }
}

fn ext_tz_offset_secs(tz: &Val) -> f64 {
    ext_offset_val_secs(tz).unwrap_or(0.0)
}

fn ext_tz_display(tz: &Val) -> (i64, String) {
    if matches!(tz, Val::None) {
        return (0, "UTC".into());
    }
    let off = ext_tz_offset_secs(tz).round() as i64;
    if let Some(Val::Str(name)) = tz.dict_get("name")
        && !name.is_empty()
    {
        return (off, name.clone());
    }
    if off == 0 {
        (0, "UTC".into())
    } else {
        (off, format!("UTC{}", ext_format_iso_offset(off)))
    }
}

fn ext_format_iso_offset(off_secs: i64) -> String {
    let sign = if off_secs < 0 { '-' } else { '+' };
    let abs = off_secs.unsigned_abs();
    let h = abs / 3_600;
    let m = (abs % 3_600) / 60;
    let s = abs % 60;
    if s == 0 {
        format!("{sign}{h:02}:{m:02}")
    } else {
        format!("{sign}{h:02}:{m:02}:{s:02}")
    }
}

fn ext_format_iso_time(
    hour: i64,
    minute: i64,
    second: i64,
    microsecond: i64,
    timespec: &str,
) -> PyRes<String> {
    Ok(match timespec {
        "hours" => format!("{hour:02}"),
        "minutes" => format!("{hour:02}:{minute:02}"),
        "seconds" => format!("{hour:02}:{minute:02}:{second:02}"),
        "milliseconds" => format!(
            "{hour:02}:{minute:02}:{second:02}.{:03}",
            microsecond / 1000
        ),
        "microseconds" => format!("{hour:02}:{minute:02}:{second:02}.{microsecond:06}"),
        "auto" => {
            if microsecond != 0 {
                format!("{hour:02}:{minute:02}:{second:02}.{microsecond:06}")
            } else {
                format!("{hour:02}:{minute:02}:{second:02}")
            }
        }
        _ => return Err(PyErr::new("ValueError", "Unknown timespec value")),
    })
}

#[allow(clippy::too_many_arguments)]
fn ext_make_datetime(
    year: i64,
    month: i64,
    day: i64,
    hour: i64,
    minute: i64,
    second: i64,
    microsecond: i64,
    tzinfo: Val,
    is_date: bool,
) -> PyRes<Val> {
    ext_validate_ymd_hms(year, month, day, hour, minute, second, microsecond)?;
    let days = ext_days_from_civil(year, month, day);
    let tz_off = ext_tz_offset_secs(&tzinfo);
    let ts = (days * 86_400 + hour * 3_600 + minute * 60 + second) as f64
        + (microsecond as f64) / 1_000_000.0
        - tz_off;
    let mut fields = vec![
        ("timestamp", Val::Float(ts)),
        ("year", Val::Int(year)),
        ("month", Val::Int(month)),
        ("day", Val::Int(day)),
        ("hour", Val::Int(hour)),
        ("minute", Val::Int(minute)),
        ("second", Val::Int(second)),
        ("microsecond", Val::Int(microsecond)),
        ("tzinfo", tzinfo),
    ];
    if is_date {
        fields.push(("_is_date", Val::Bool(true)));
    }
    Ok(Val::obj("DateTime", fields))
}

fn ext_make_datetime_from_ts(ts: f64, tzinfo: Val, is_date: bool) -> PyRes<Val> {
    let tz_off = ext_tz_offset_secs(&tzinfo);
    let p = ext_ts_to_parts(ts + tz_off)?;
    let mut fields = vec![
        ("timestamp", Val::Float(ts)),
        ("year", Val::Int(p.year)),
        ("month", Val::Int(p.month)),
        ("day", Val::Int(p.day)),
        ("hour", Val::Int(p.hour)),
        ("minute", Val::Int(p.minute)),
        ("second", Val::Int(p.second)),
        ("microsecond", Val::Int(p.microsecond)),
        ("tzinfo", tzinfo),
    ];
    if is_date {
        fields.push(("_is_date", Val::Bool(true)));
    }
    Ok(Val::obj("DateTime", fields))
}

fn ext_dt_extract(v: &Val) -> PyRes<(f64, ExtDateParts, Val, bool)> {
    let tzinfo = v.dict_get("tzinfo").cloned().unwrap_or(Val::None);
    let is_date = v.dict_get("_is_date").is_some_and(Val::truthy);
    let ts = v
        .dict_get("timestamp")
        .and_then(|x| x.to_float().ok())
        .unwrap_or(0.0);
    if let (Some(y), Some(m), Some(d)) = (
        v.dict_get("year").and_then(|x| x.to_int().ok()),
        v.dict_get("month").and_then(|x| x.to_int().ok()),
        v.dict_get("day").and_then(|x| x.to_int().ok()),
    ) {
        let hour = v
            .dict_get("hour")
            .and_then(|x| x.to_int().ok())
            .unwrap_or(0);
        let minute = v
            .dict_get("minute")
            .and_then(|x| x.to_int().ok())
            .unwrap_or(0);
        let second = v
            .dict_get("second")
            .and_then(|x| x.to_int().ok())
            .unwrap_or(0);
        let microsecond = v
            .dict_get("microsecond")
            .and_then(|x| x.to_int().ok())
            .unwrap_or(0);
        let days = ext_days_from_civil(y, m, d);
        let wday = (days + 3).rem_euclid(7);
        let yday = days - ext_days_from_civil(y, 1, 1) + 1;
        return Ok((
            ts,
            ExtDateParts {
                year: y,
                month: m,
                day: d,
                hour,
                minute,
                second,
                microsecond,
                wday,
                yday,
            },
            tzinfo,
            is_date,
        ));
    }
    let tz_off = ext_tz_offset_secs(&tzinfo);
    let parts = ext_ts_to_parts(ts + tz_off)?;
    Ok((ts, parts, tzinfo, is_date))
}

fn ext_datetime_ctor(pos: Vec<Val>, kw: Vec<(String, Val)>) -> PyRes<Val> {
    let year = ext_arg(&pos, &kw, 0, "year")
        .ok_or_else(|| PyErr::new("TypeError", "datetime() missing 'year'"))?
        .to_int()?;
    let month = ext_arg(&pos, &kw, 1, "month")
        .ok_or_else(|| PyErr::new("TypeError", "datetime() missing 'month'"))?
        .to_int()?;
    let day = ext_arg(&pos, &kw, 2, "day")
        .ok_or_else(|| PyErr::new("TypeError", "datetime() missing 'day'"))?
        .to_int()?;
    let hour = match ext_arg(&pos, &kw, 3, "hour") {
        Some(v) => v.to_int()?,
        None => 0,
    };
    let minute = match ext_arg(&pos, &kw, 4, "minute") {
        Some(v) => v.to_int()?,
        None => 0,
    };
    let second = match ext_arg(&pos, &kw, 5, "second") {
        Some(v) => v.to_int()?,
        None => 0,
    };
    let microsecond = match ext_arg(&pos, &kw, 6, "microsecond") {
        Some(v) => v.to_int()?,
        None => 0,
    };
    let tzinfo = ext_arg(&pos, &kw, 7, "tzinfo")
        .cloned()
        .unwrap_or(Val::None);
    ext_make_datetime(
        year,
        month,
        day,
        hour,
        minute,
        second,
        microsecond,
        tzinfo,
        false,
    )
}

fn ext_timedelta_ctor(pos: Vec<Val>, kw: Vec<(String, Val)>) -> PyRes<Val> {
    let get = |idx: usize, key: &str| -> PyRes<f64> {
        match ext_arg(&pos, &kw, idx, key) {
            Some(v) => v.to_float(),
            None => Ok(0.0),
        }
    };
    let days = get(0, "days")?;
    let seconds = get(1, "seconds")?;
    let microseconds = get(2, "microseconds")?;
    let milliseconds = get(3, "milliseconds")?;
    let minutes = get(4, "minutes")?;
    let hours = get(5, "hours")?;
    let weeks = get(6, "weeks")?;
    let total = (days + weeks * 7.0) * 86_400.0
        + hours * 3_600.0
        + minutes * 60.0
        + seconds
        + milliseconds / 1_000.0
        + microseconds / 1_000_000.0;
    let total_us = (total * 1_000_000.0).round() as i64;
    let norm_us = total_us.rem_euclid(1_000_000);
    let total_whole_s = total_us.div_euclid(1_000_000);
    let norm_s = total_whole_s.rem_euclid(86_400);
    let norm_days = total_whole_s.div_euclid(86_400);
    Ok(Val::obj(
        "TimeDelta",
        vec![
            ("total_secs", Val::Float(total)),
            ("days", Val::Int(norm_days)),
            ("seconds", Val::Int(norm_s)),
            ("microseconds", Val::Int(norm_us)),
        ],
    ))
}

const EXT_MON_ABBR: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];
const EXT_MON_FULL: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];
const EXT_DAY_ABBR: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
const EXT_DAY_FULL: [&str; 7] = [
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
    "Sunday",
];

fn ext_strftime(
    fmt: &str,
    p: &ExtDateParts,
    tz_offset_secs: Option<i64>,
    tz_name: Option<&str>,
) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(fmt.len() + 16);
    let mut chars = fmt.chars();
    let mon_idx = (p.month.clamp(1, 12) - 1) as usize;
    let wday_idx = p.wday.rem_euclid(7) as usize;
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        let Some(code) = chars.next() else {
            out.push('%');
            break;
        };
        match code {
            'Y' => {
                let _ = write!(out, "{:04}", p.year);
            }
            'y' => {
                let _ = write!(out, "{:02}", p.year.rem_euclid(100));
            }
            'm' => {
                let _ = write!(out, "{:02}", p.month);
            }
            'd' => {
                let _ = write!(out, "{:02}", p.day);
            }
            'e' => {
                let _ = write!(out, "{:2}", p.day);
            }
            'H' => {
                let _ = write!(out, "{:02}", p.hour);
            }
            'I' => {
                let h12 = match p.hour % 12 {
                    0 => 12,
                    h => h,
                };
                let _ = write!(out, "{h12:02}");
            }
            'p' => out.push_str(if p.hour < 12 { "AM" } else { "PM" }),
            'M' => {
                let _ = write!(out, "{:02}", p.minute);
            }
            'S' => {
                let _ = write!(out, "{:02}", p.second);
            }
            'f' => {
                let _ = write!(out, "{:06}", p.microsecond);
            }
            'b' => out.push_str(EXT_MON_ABBR[mon_idx]),
            'B' => out.push_str(EXT_MON_FULL[mon_idx]),
            'a' => out.push_str(EXT_DAY_ABBR[wday_idx]),
            'A' => out.push_str(EXT_DAY_FULL[wday_idx]),
            'j' => {
                let _ = write!(out, "{:03}", p.yday);
            }
            'w' => {
                let _ = write!(out, "{}", (p.wday + 1).rem_euclid(7));
            }
            'u' => {
                let _ = write!(out, "{}", p.wday.rem_euclid(7) + 1);
            }
            'Z' => {
                if let Some(n) = tz_name {
                    out.push_str(n);
                }
            }
            'z' => {
                if let Some(off) = tz_offset_secs {
                    let sign = if off < 0 { '-' } else { '+' };
                    let abs = off.unsigned_abs();
                    let _ = write!(out, "{sign}{:02}{:02}", abs / 3_600, (abs % 3_600) / 60);
                }
            }
            'x' => {
                let _ = write!(
                    out,
                    "{:02}/{:02}/{:02}",
                    p.month,
                    p.day,
                    p.year.rem_euclid(100)
                );
            }
            'X' | 'T' => {
                let _ = write!(out, "{:02}:{:02}:{:02}", p.hour, p.minute, p.second);
            }
            'F' => {
                let _ = write!(out, "{:04}-{:02}-{:02}", p.year, p.month, p.day);
            }
            'c' => {
                let _ = write!(
                    out,
                    "{} {} {:2} {:02}:{:02}:{:02} {:04}",
                    EXT_DAY_ABBR[wday_idx],
                    EXT_MON_ABBR[mon_idx],
                    p.day,
                    p.hour,
                    p.minute,
                    p.second,
                    p.year
                );
            }
            's' => {
                let days = ext_days_from_civil(p.year, p.month, p.day);
                let secs = days * 86_400 + p.hour * 3_600 + p.minute * 60 + p.second
                    - tz_offset_secs.unwrap_or(0);
                let _ = write!(out, "{secs}");
            }
            '%' => out.push('%'),
            other => {
                out.push('%');
                out.push(other);
            }
        }
    }
    out
}

fn ext_parse_tz_suffix(s: &str) -> PyRes<Option<Val>> {
    if s.is_empty() {
        return Ok(None);
    }
    if s == "Z" || s == "z" {
        return Ok(Some(Val::obj(
            "TimeZone",
            vec![("offset", Val::Float(0.0))],
        )));
    }
    let b = s.as_bytes();
    let sign: f64 = match b[0] {
        b'+' => 1.0,
        b'-' => -1.0,
        _ => {
            return Err(PyErr::new(
                "ValueError",
                format!("invalid ISO timezone: {s:?}"),
            ));
        }
    };
    let rest = &s[1..];
    let (h, m, sec) = if rest.len() == 5 && rest.as_bytes()[2] == b':' {
        (
            rest[0..2].parse::<u32>(),
            rest[3..5].parse::<u32>(),
            Ok(0u32),
        )
    } else if rest.len() == 4 {
        (
            rest[0..2].parse::<u32>(),
            rest[2..4].parse::<u32>(),
            Ok(0u32),
        )
    } else if rest.len() == 8 && rest.as_bytes()[2] == b':' && rest.as_bytes()[5] == b':' {
        (
            rest[0..2].parse::<u32>(),
            rest[3..5].parse::<u32>(),
            rest[6..8].parse::<u32>(),
        )
    } else if rest.len() == 2 {
        (rest[0..2].parse::<u32>(), Ok(0u32), Ok(0u32))
    } else {
        return Err(PyErr::new(
            "ValueError",
            format!("invalid ISO timezone: {s:?}"),
        ));
    };
    let (Ok(h), Ok(m), Ok(sec)) = (h, m, sec) else {
        return Err(PyErr::new(
            "ValueError",
            format!("invalid ISO timezone: {s:?}"),
        ));
    };
    if h >= 24 || m >= 60 || sec >= 60 {
        return Err(PyErr::new("ValueError", "timezone offset out of range"));
    }
    let total = sign * ((h * 3_600 + m * 60 + sec) as f64);
    Ok(Some(Val::obj(
        "TimeZone",
        vec![("offset", Val::Float(total))],
    )))
}

fn ext_parse_isoformat(raw: &str) -> PyRes<Val> {
    let s = raw.trim();
    let invalid = || PyErr::new("ValueError", format!("Invalid isoformat string: {raw:?}"));
    if s.len() < 8 {
        return Err(invalid());
    }
    let (year, month, day, mut rest) =
        if s.len() >= 10 && s.as_bytes()[4] == b'-' && s.as_bytes()[7] == b'-' {
            let y = s[0..4].parse::<i64>().map_err(|_| invalid())?;
            let m = s[5..7].parse::<i64>().map_err(|_| invalid())?;
            let d = s[8..10].parse::<i64>().map_err(|_| invalid())?;
            (y, m, d, &s[10..])
        } else if s.as_bytes()[0..8].iter().all(u8::is_ascii_digit) {
            let y = s[0..4].parse::<i64>().map_err(|_| invalid())?;
            let m = s[4..6].parse::<i64>().map_err(|_| invalid())?;
            let d = s[6..8].parse::<i64>().map_err(|_| invalid())?;
            (y, m, d, &s[8..])
        } else {
            return Err(invalid());
        };
    if rest.is_empty() {
        return ext_make_datetime(year, month, day, 0, 0, 0, 0, Val::None, false);
    }
    let sep = rest.as_bytes()[0];
    if !matches!(sep, b'T' | b't' | b' ') {
        return Err(invalid());
    }
    rest = &rest[1..];
    // Split optional timezone suffix at Z/z/+/-
    let tz_pos = rest
        .bytes()
        .position(|b| matches!(b, b'Z' | b'z' | b'+' | b'-'));
    let (time_part, tz_part) = match tz_pos {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };
    let (hms_part, frac_part) = match time_part
        .split_once('.')
        .or_else(|| time_part.split_once(','))
    {
        Some((a, b)) => (a, b),
        None => (time_part, ""),
    };
    let (hour, minute, second) = if hms_part.contains(':') {
        let segs: Vec<&str> = hms_part.split(':').collect();
        match segs.as_slice() {
            [h, m] => (
                h.parse::<i64>().map_err(|_| invalid())?,
                m.parse::<i64>().map_err(|_| invalid())?,
                0,
            ),
            [h, m, sec] => (
                h.parse::<i64>().map_err(|_| invalid())?,
                m.parse::<i64>().map_err(|_| invalid())?,
                sec.parse::<i64>().map_err(|_| invalid())?,
            ),
            _ => return Err(invalid()),
        }
    } else if hms_part.len() == 6 {
        (
            hms_part[0..2].parse::<i64>().map_err(|_| invalid())?,
            hms_part[2..4].parse::<i64>().map_err(|_| invalid())?,
            hms_part[4..6].parse::<i64>().map_err(|_| invalid())?,
        )
    } else if hms_part.len() == 4 {
        (
            hms_part[0..2].parse::<i64>().map_err(|_| invalid())?,
            hms_part[2..4].parse::<i64>().map_err(|_| invalid())?,
            0,
        )
    } else if hms_part.len() == 2 {
        (hms_part.parse::<i64>().map_err(|_| invalid())?, 0, 0)
    } else {
        return Err(invalid());
    };
    let microsecond = if frac_part.is_empty() {
        0
    } else {
        if !frac_part.bytes().all(|b| b.is_ascii_digit()) {
            return Err(invalid());
        }
        let mut padded = String::with_capacity(6);
        for c in frac_part.chars().take(6) {
            padded.push(c);
        }
        while padded.len() < 6 {
            padded.push('0');
        }
        padded.parse::<i64>().map_err(|_| invalid())?
    };
    let tzinfo = ext_parse_tz_suffix(tz_part)?.unwrap_or(Val::None);
    ext_make_datetime(
        year,
        month,
        day,
        hour,
        minute,
        second,
        microsecond,
        tzinfo,
        false,
    )
}

fn ext_take_digits<'a>(s: &'a str, min_len: usize, max_len: usize) -> Option<(i64, &'a str)> {
    let mut n = 0usize;
    for b in s.bytes().take(max_len) {
        if b.is_ascii_digit() {
            n += 1;
        } else {
            break;
        }
    }
    if n < min_len {
        return None;
    }
    let val = s[..n].parse::<i64>().ok()?;
    Some((val, &s[n..]))
}

fn ext_expand_strptime_fmt(fmt: &str) -> String {
    let mut out = String::with_capacity(fmt.len());
    let mut chars = fmt.chars();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('%') => out.push_str("%%"),
            Some('x') => out.push_str("%m/%d/%y"),
            Some('X') => out.push_str("%H:%M:%S"),
            Some('c') => out.push_str("%a %b %d %H:%M:%S %Y"),
            Some('F') => out.push_str("%Y-%m-%d"),
            Some('T') => out.push_str("%H:%M:%S"),
            Some(other) => {
                out.push('%');
                out.push(other);
            }
            None => out.push('%'),
        }
    }
    out
}

fn ext_strptime(input: &str, fmt: &str) -> PyRes<Val> {
    let expanded = ext_expand_strptime_fmt(fmt);
    let err = || {
        PyErr::new(
            "ValueError",
            format!("time data {input:?} does not match format {fmt:?}"),
        )
    };
    let mut year = 1900i64;
    let mut month: Option<i64> = None;
    let mut day: Option<i64> = None;
    let mut yday: Option<i64> = None;
    let mut hour = 0i64;
    let mut hour12: Option<i64> = None;
    let mut is_pm: Option<bool> = None;
    let mut minute = 0i64;
    let mut second = 0i64;
    let mut microsecond = 0i64;
    let mut tzinfo = Val::None;

    let mut cur = input;
    let mut fchars = expanded.chars().peekable();
    while let Some(fc) = fchars.next() {
        if fc.is_whitespace() {
            while fchars.peek().is_some_and(|c| c.is_whitespace()) {
                fchars.next();
            }
            let trimmed = cur.trim_start();
            cur = trimmed;
            continue;
        }
        if fc != '%' {
            if let Some(rest) = cur.strip_prefix(fc) {
                cur = rest;
                continue;
            }
            return Err(err());
        }
        let Some(code) = fchars.next() else {
            return Err(err());
        };
        match code {
            '%' => {
                cur = cur.strip_prefix('%').ok_or_else(err)?;
            }
            'Y' => {
                let (v, r) = ext_take_digits(cur, 1, 4).ok_or_else(err)?;
                year = v;
                cur = r;
            }
            'y' => {
                let (v, r) = ext_take_digits(cur, 1, 2).ok_or_else(err)?;
                year = if v <= 68 { 2000 + v } else { 1900 + v };
                cur = r;
            }
            'm' => {
                let (v, r) = ext_take_digits(cur, 1, 2).ok_or_else(err)?;
                month = Some(v);
                cur = r;
            }
            'd' | 'e' => {
                cur = cur.trim_start_matches(' ');
                let (v, r) = ext_take_digits(cur, 1, 2).ok_or_else(err)?;
                day = Some(v);
                cur = r;
            }
            'H' => {
                let (v, r) = ext_take_digits(cur, 1, 2).ok_or_else(err)?;
                hour = v;
                cur = r;
            }
            'I' => {
                let (v, r) = ext_take_digits(cur, 1, 2).ok_or_else(err)?;
                if !(1..=12).contains(&v) {
                    return Err(err());
                }
                hour12 = Some(v);
                cur = r;
            }
            'p' => {
                if cur.len() < 2 {
                    return Err(err());
                }
                let tag = &cur[..2];
                if tag.eq_ignore_ascii_case("am") {
                    is_pm = Some(false);
                } else if tag.eq_ignore_ascii_case("pm") {
                    is_pm = Some(true);
                } else {
                    return Err(err());
                }
                cur = &cur[2..];
            }
            'M' => {
                let (v, r) = ext_take_digits(cur, 1, 2).ok_or_else(err)?;
                minute = v;
                cur = r;
            }
            'S' => {
                let (v, r) = ext_take_digits(cur, 1, 2).ok_or_else(err)?;
                second = v;
                cur = r;
            }
            'f' => {
                let mut n = 0usize;
                for b in cur.bytes().take(6) {
                    if b.is_ascii_digit() {
                        n += 1;
                    } else {
                        break;
                    }
                }
                if n == 0 {
                    return Err(err());
                }
                let mut padded = cur[..n].to_owned();
                while padded.len() < 6 {
                    padded.push('0');
                }
                microsecond = padded.parse::<i64>().map_err(|_| err())?;
                cur = &cur[n..];
            }
            'j' => {
                let (v, r) = ext_take_digits(cur, 1, 3).ok_or_else(err)?;
                yday = Some(v);
                cur = r;
            }
            'b' => {
                let mut matched = None;
                for (i, &m) in EXT_MON_ABBR.iter().enumerate() {
                    if cur.len() >= m.len() && cur[..m.len()].eq_ignore_ascii_case(m) {
                        matched = Some((i as i64 + 1, &cur[m.len()..]));
                        break;
                    }
                }
                let (m, r) = matched.ok_or_else(err)?;
                month = Some(m);
                cur = r;
            }
            'B' => {
                let mut matched = None;
                for (i, &m) in EXT_MON_FULL.iter().enumerate() {
                    if cur.len() >= m.len() && cur[..m.len()].eq_ignore_ascii_case(m) {
                        matched = Some((i as i64 + 1, &cur[m.len()..]));
                        break;
                    }
                }
                let (m, r) = matched.ok_or_else(err)?;
                month = Some(m);
                cur = r;
            }
            'a' => {
                let mut rest_opt = None;
                for &d in &EXT_DAY_ABBR {
                    if cur.len() >= d.len() && cur[..d.len()].eq_ignore_ascii_case(d) {
                        rest_opt = Some(&cur[d.len()..]);
                        break;
                    }
                }
                cur = rest_opt.ok_or_else(err)?;
            }
            'A' => {
                let mut rest_opt = None;
                for &d in &EXT_DAY_FULL {
                    if cur.len() >= d.len() && cur[..d.len()].eq_ignore_ascii_case(d) {
                        rest_opt = Some(&cur[d.len()..]);
                        break;
                    }
                }
                cur = rest_opt.ok_or_else(err)?;
            }
            'w' => {
                let (_, r) = ext_take_digits(cur, 1, 1).ok_or_else(err)?;
                cur = r;
            }
            'z' => {
                if cur.starts_with('Z') || cur.starts_with('z') {
                    tzinfo = Val::obj("TimeZone", vec![("offset", Val::Float(0.0))]);
                    cur = &cur[1..];
                } else {
                    let take =
                        if cur.len() >= 9 && cur.as_bytes()[3] == b':' && cur.as_bytes()[6] == b':'
                        {
                            9
                        } else if cur.len() >= 6 && cur.as_bytes()[3] == b':' {
                            6
                        } else if cur.len() >= 5 {
                            5
                        } else {
                            return Err(err());
                        };
                    tzinfo = ext_parse_tz_suffix(&cur[..take])?.ok_or_else(err)?;
                    cur = &cur[take..];
                }
            }
            'Z' => {
                let end = cur
                    .bytes()
                    .take_while(|b| b.is_ascii_alphabetic() || *b == b'/' || *b == b'_')
                    .count();
                if end == 0 {
                    return Err(err());
                }
                let name = &cur[..end];
                if name.eq_ignore_ascii_case("UTC") || name.eq_ignore_ascii_case("GMT") {
                    tzinfo = Val::obj("TimeZone", vec![("offset", Val::Float(0.0))]);
                }
                cur = &cur[end..];
            }
            _ => return Err(err()),
        }
    }
    if !cur.trim().is_empty() {
        return Err(err());
    }
    if let Some(h12) = hour12 {
        hour = match (h12, is_pm) {
            (12, Some(false)) => 0,
            (12, Some(true)) => 12,
            (h, Some(true)) => h + 12,
            (h, _) => h,
        };
    }
    let (final_month, final_day) = match (month, day, yday) {
        (None, None, Some(jd)) if (1..=366).contains(&jd) => {
            let jan1 = ext_days_from_civil(year, 1, 1);
            let (_, m, d) = ext_civil_from_days(jan1 + jd - 1);
            (m, d)
        }
        (m, d, _) => (m.unwrap_or(1), d.unwrap_or(1)),
    };
    ext_make_datetime(
        year,
        final_month,
        final_day,
        hour,
        minute,
        second,
        microsecond,
        tzinfo,
        false,
    )
}

// ============================================================================
// Random / Encoding / Constant-Time Helpers
// ============================================================================

fn ext_random_u64(rt: &mut Rt) -> u64 {
    if let Ok(resp) = rt.rpc(Val::Dict(vec![
        ("op".into(), Val::Str("random".into())),
        ("signed".into(), Val::Bool(true)),
    ])) {
        if let Some(Val::Int(n)) = resp.dict_get("i64") {
            return *n as u64;
        }
        if let Some(Val::Int(n)) = resp.dict_get("u64") {
            return *n as u64;
        }
        if let Some(Val::Float(f)) = resp.dict_get("u64") {
            return *f as u64;
        }
    }
    if let Ok(Val::Bytes(b)) = rt.call_builtin("os.urandom", vec![Val::Int(8)], vec![])
        && b.len() == 8
    {
        return u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]);
    }
    0x9E37_79B9_7F4A_7C15
}

fn ext_random_bytes(rt: &mut Rt, n: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(n);
    while out.len() < n {
        let chunk = ext_random_u64(rt).to_le_bytes();
        let take = (n - out.len()).min(8);
        out.extend_from_slice(&chunk[..take]);
    }
    out
}

fn ext_rand_below(rt: &mut Rt, bound: u64) -> u64 {
    if bound <= 1 {
        return 0;
    }
    let zone = u64::MAX - (u64::MAX % bound);
    for _ in 0..64 {
        let r = ext_random_u64(rt);
        if r < zone {
            return r % bound;
        }
    }
    ext_random_u64(rt) % bound
}

fn ext_token_nbytes(pos: &[Val], kw: &[(String, Val)]) -> PyRes<usize> {
    let n = match ext_arg(pos, kw, 0, "nbytes") {
        None | Some(Val::None) => 32,
        Some(v) => v.to_int()?,
    };
    if n < 0 {
        return Err(PyErr::new("ValueError", "negative byte count"));
    }
    Ok((n as usize).min(65_536))
}

fn ext_to_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn ext_b64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

fn ext_b64_urlsafe_nopad(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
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
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 63) as usize] as char);
        }
    }
    out
}

fn ext_b64_decode(input: &str) -> Vec<u8> {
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

fn ext_ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn ext_random_choices(rt: &mut Rt, pos: Vec<Val>, kw: Vec<(String, Val)>) -> PyRes<Val> {
    let pop = ext_arg(&pos, &kw, 0, "population")
        .ok_or_else(|| PyErr::new("TypeError", "random.choices() missing population"))?
        .to_iter()?;
    let k_i = match ext_kw_get(&kw, "k").or_else(|| pos.get(2)) {
        Some(v) => v.to_int()?,
        None => 1,
    };
    if k_i <= 0 {
        return Ok(Val::List(Vec::new()));
    }
    let k = (k_i as usize).min(500_000);
    if pop.is_empty() {
        return Err(PyErr::new(
            "IndexError",
            "Cannot choose from an empty sequence",
        ));
    }
    let weights_opt = ext_arg(&pos, &kw, 1, "weights").filter(|v| !matches!(v, Val::None));
    let cum_opt = ext_kw_get(&kw, "cum_weights").filter(|v| !matches!(v, Val::None));
    if weights_opt.is_some() && cum_opt.is_some() {
        return Err(PyErr::new(
            "TypeError",
            "Cannot specify both weights and cumulative weights",
        ));
    }
    let cum: Option<Vec<f64>> = if let Some(cw) = cum_opt {
        let raw: Vec<f64> = cw
            .to_iter()?
            .iter()
            .map(Val::to_float)
            .collect::<PyRes<_>>()?;
        Some(raw)
    } else if let Some(w) = weights_opt {
        let mut acc = 0.0f64;
        let mut out = Vec::with_capacity(pop.len());
        for v in w.to_iter()? {
            acc += v.to_float()?;
            out.push(acc);
        }
        Some(out)
    } else {
        None
    };

    let mut result = Vec::with_capacity(k);
    if let Some(cum) = cum {
        if cum.len() != pop.len() {
            return Err(PyErr::new(
                "ValueError",
                "The number of weights does not match the population",
            ));
        }
        let total = *cum.last().unwrap_or(&0.0);
        if total <= 0.0 || !total.is_finite() {
            return Err(PyErr::new(
                "ValueError",
                "Total of weights must be greater than zero",
            ));
        }
        let last = pop.len() - 1;
        for _ in 0..k {
            let r = rt
                .call_builtin("random.random", vec![], vec![])?
                .to_float()?
                * total;
            let idx = cum.partition_point(|&w| w <= r).min(last);
            result.push(pop[idx].clone());
        }
    } else {
        let last = (pop.len() - 1) as i64;
        for _ in 0..k {
            let idx = rt
                .call_builtin("random.randint", vec![Val::Int(0), Val::Int(last)], vec![])?
                .to_int()? as usize;
            result.push(pop[idx].clone());
        }
    }
    Ok(Val::List(result))
}

// ============================================================================
// Textwrap & Shlex Helpers
// ============================================================================

fn ext_textwrap_wrap(pos: &[Val], kw: &[(String, Val)]) -> PyRes<Vec<String>> {
    let text = pos
        .first()
        .ok_or_else(|| PyErr::new("TypeError", "textwrap.wrap() missing text"))?
        .to_str();
    let width_i = match ext_arg(pos, kw, 1, "width") {
        Some(v) => v.to_int()?,
        None => 70,
    };
    if width_i <= 0 {
        return Err(PyErr::new("ValueError", "invalid width (must be > 0)"));
    }
    let width = width_i as usize;
    let initial_indent = ext_kw_get(kw, "initial_indent")
        .map(Val::to_str)
        .unwrap_or_default();
    let subsequent_indent = ext_kw_get(kw, "subsequent_indent")
        .map(Val::to_str)
        .unwrap_or_default();
    let break_long_words = ext_kw_get(kw, "break_long_words")
        .map(Val::truthy)
        .unwrap_or(true);

    let words: Vec<&str> = text.split_whitespace().collect();
    if words.is_empty() {
        return Ok(Vec::new());
    }
    let indent_for = |is_first: bool| -> (&str, usize) {
        let ind = if is_first {
            initial_indent.as_str()
        } else {
            subsequent_indent.as_str()
        };
        (ind, ind.chars().count())
    };

    let (init_ind, mut cur_len) = indent_for(true);
    let mut cur = init_ind.to_owned();
    let mut lines: Vec<String> = Vec::new();
    let mut has_word = false;

    for word in words {
        let wlen = word.chars().count();
        let needed = if has_word { 1 + wlen } else { wlen };
        if cur_len + needed <= width {
            if has_word {
                cur.push(' ');
                cur_len += 1;
            }
            cur.push_str(word);
            cur_len += wlen;
            has_word = true;
        } else {
            if has_word {
                lines.push(cur);
                let (ind, ilen) = indent_for(false);
                cur = ind.to_owned();
                cur_len = ilen;
                has_word = false;
            }
            let avail = width.saturating_sub(cur_len).max(1);
            if wlen > avail && break_long_words {
                let chars: Vec<char> = word.chars().collect();
                let mut i = 0;
                while i < chars.len() {
                    let space = width.saturating_sub(cur_len).max(1);
                    let end = (i + space).min(chars.len());
                    for &c in &chars[i..end] {
                        cur.push(c);
                    }
                    cur_len += end - i;
                    has_word = true;
                    i = end;
                    if i < chars.len() {
                        lines.push(cur);
                        let (ind, ilen) = indent_for(false);
                        cur = ind.to_owned();
                        cur_len = ilen;
                        has_word = false;
                    }
                }
            } else {
                cur.push_str(word);
                cur_len += wlen;
                has_word = true;
            }
        }
    }
    if has_word {
        lines.push(cur);
    }
    Ok(lines)
}

fn ext_textwrap_dedent(text: &str) -> String {
    let mut margin: Option<&str> = None;
    for line in text.split('\n') {
        let stripped_cr = line.strip_suffix('\r').unwrap_or(line);
        let content = stripped_cr.trim_start_matches([' ', '\t']);
        if content.is_empty() {
            continue;
        }
        let indent = &stripped_cr[..stripped_cr.len() - content.len()];
        margin = Some(match margin {
            None => indent,
            Some(m) => {
                let common = m
                    .bytes()
                    .zip(indent.bytes())
                    .take_while(|(a, b)| a == b)
                    .count();
                &m[..common]
            }
        });
    }
    let mlen = margin.map_or(0, str::len);
    let mut out = String::with_capacity(text.len());
    for (i, line) in text.split('\n').enumerate() {
        if i > 0 {
            out.push('\n');
        }
        let (body, has_cr) = match line.strip_suffix('\r') {
            Some(b) => (b, true),
            None => (line, false),
        };
        if body.trim_start_matches([' ', '\t']).is_empty() {
            if has_cr {
                out.push('\r');
            }
        } else {
            let cut = mlen.min(body.len());
            out.push_str(&body[cut..]);
            if has_cr {
                out.push('\r');
            }
        }
    }
    out
}

fn ext_textwrap_shorten(pos: &[Val], kw: &[(String, Val)]) -> PyRes<Val> {
    let text = pos
        .first()
        .ok_or_else(|| PyErr::new("TypeError", "shorten() missing text"))?
        .to_str();
    let width_i = match ext_arg(pos, kw, 1, "width") {
        Some(v) => v.to_int()?,
        None => 70,
    };
    if width_i <= 0 {
        return Err(PyErr::new("ValueError", "invalid width (must be > 0)"));
    }
    let width = width_i as usize;
    let placeholder = ext_kw_get(kw, "placeholder")
        .map(Val::to_str)
        .unwrap_or_else(|| " [...]".into());

    let words: Vec<&str> = text.split_whitespace().collect();
    let collapsed = words.join(" ");
    if collapsed.chars().count() <= width {
        return Ok(Val::Str(collapsed));
    }
    let ph_len = placeholder.chars().count();
    let mut out = String::new();
    let mut out_len = 0usize;
    for w in words {
        let wlen = w.chars().count();
        let add = if out.is_empty() { wlen } else { 1 + wlen };
        if out_len + add + ph_len <= width {
            if !out.is_empty() {
                out.push(' ');
                out_len += 1;
            }
            out.push_str(w);
            out_len += wlen;
        } else {
            break;
        }
    }
    if out.is_empty() {
        let trimmed = placeholder.trim_start();
        if trimmed.chars().count() <= width {
            Ok(Val::Str(trimmed.to_owned()))
        } else {
            Err(PyErr::new(
                "ValueError",
                "placeholder too large for max width",
            ))
        }
    } else {
        out.push_str(&placeholder);
        Ok(Val::Str(out))
    }
}

fn ext_shlex_quote(s: &str) -> String {
    if s.is_empty() {
        return "''".into();
    }
    let safe = s.bytes().all(|b| {
        b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'_' | b'@' | b'%' | b'+' | b'=' | b':' | b',' | b'.' | b'/' | b'-'
            )
    });
    if safe {
        s.to_owned()
    } else {
        format!("'{}'", s.replace('\'', "'\"'\"'"))
    }
}

// ============================================================================
// URL Parsing / Unparsing / Joining / Query Helpers
// ============================================================================

fn ext_split_raw_url<'a>(
    url: &'a str,
    default_scheme: &str,
    allow_fragments: bool,
    parse_params: bool,
) -> (String, &'a str, &'a str, &'a str, &'a str, &'a str) {
    let mut rest = url;
    let mut scheme = default_scheme.to_ascii_lowercase();
    if let Some(colon) = rest.find(':') {
        let cand = &rest[..colon];
        if !cand.is_empty()
            && cand.as_bytes()[0].is_ascii_alphabetic()
            && cand
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
        {
            scheme = cand.to_ascii_lowercase();
            rest = &rest[colon + 1..];
        }
    }
    let netloc = if let Some(after_slashes) = rest.strip_prefix("//") {
        let end = after_slashes
            .find(['/', '?', '#'])
            .unwrap_or(after_slashes.len());
        rest = &after_slashes[end..];
        &after_slashes[..end]
    } else {
        ""
    };
    let fragment = if allow_fragments {
        if let Some((before, f)) = rest.split_once('#') {
            rest = before;
            f
        } else {
            ""
        }
    } else {
        ""
    };
    let query = if let Some((before, q)) = rest.split_once('?') {
        rest = before;
        q
    } else {
        ""
    };
    let (path, params) = if parse_params {
        let from = rest.rfind('/').map_or(0, |i| i + 1);
        if let Some(rel) = rest[from..].find(';') {
            let idx = from + rel;
            (&rest[..idx], &rest[idx + 1..])
        } else {
            (rest, "")
        }
    } else {
        (rest, "")
    };
    (scheme, netloc, path, params, query, fragment)
}

fn ext_parse_netloc(netloc: &str) -> (Val, Val, Val, Val) {
    if netloc.is_empty() {
        return (Val::None, Val::None, Val::None, Val::None);
    }
    let (username, password, hostport) = match netloc.rsplit_once('@') {
        Some((userinfo, hp)) => match userinfo.split_once(':') {
            Some((u, p)) => (Val::Str(u.to_owned()), Val::Str(p.to_owned()), hp),
            None => (Val::Str(userinfo.to_owned()), Val::None, hp),
        },
        None => (Val::None, Val::None, netloc),
    };
    let (hostname, port) = if hostport.is_empty() {
        (Val::None, Val::None)
    } else if let Some(after_lb) = hostport.strip_prefix('[') {
        if let Some((host, tail)) = after_lb.split_once(']') {
            let port = tail
                .strip_prefix(':')
                .and_then(|p| p.parse::<u16>().ok())
                .map(|p| Val::Int(p as i64))
                .unwrap_or(Val::None);
            (Val::Str(host.to_ascii_lowercase()), port)
        } else {
            (Val::Str(hostport.to_ascii_lowercase()), Val::None)
        }
    } else if let Some((h, p_str)) = hostport.rsplit_once(':') {
        let host = if h.is_empty() {
            Val::None
        } else {
            Val::Str(h.to_ascii_lowercase())
        };
        let port = p_str
            .parse::<u16>()
            .ok()
            .map(|p| Val::Int(p as i64))
            .unwrap_or(Val::None);
        (host, port)
    } else {
        (Val::Str(hostport.to_ascii_lowercase()), Val::None)
    };
    (username, password, hostname, port)
}

fn ext_url_split(
    url: &str,
    default_scheme: &str,
    allow_fragments: bool,
    parse_params: bool,
) -> Val {
    let (scheme, netloc, path, params, query, fragment) =
        ext_split_raw_url(url, default_scheme, allow_fragments, parse_params);
    let (username, password, hostname, port) = ext_parse_netloc(netloc);
    Val::obj(
        "UrlParts",
        vec![
            ("scheme", Val::Str(scheme)),
            ("netloc", Val::Str(netloc.to_owned())),
            ("path", Val::Str(path.to_owned())),
            ("params", Val::Str(params.to_owned())),
            ("query", Val::Str(query.to_owned())),
            ("fragment", Val::Str(fragment.to_owned())),
            ("hostname", hostname),
            ("port", port),
            ("username", username),
            ("password", password),
        ],
    )
}

fn ext_url_unparse_parts(
    scheme: &str,
    netloc: &str,
    path: &str,
    params: &str,
    query: &str,
    fragment: &str,
) -> String {
    let mut out = String::new();
    if !scheme.is_empty() {
        out.push_str(scheme);
        out.push(':');
    }
    if !netloc.is_empty()
        || (!scheme.is_empty()
            && path.starts_with('/')
            && matches!(
                scheme,
                "http" | "https" | "ftp" | "ws" | "wss" | "file" | "sftp" | "ssh"
            ))
    {
        out.push_str("//");
        out.push_str(netloc);
    }
    if !netloc.is_empty() && !path.is_empty() && !path.starts_with('/') {
        out.push('/');
    }
    out.push_str(path);
    if !params.is_empty() {
        out.push(';');
        out.push_str(params);
    }
    if !query.is_empty() {
        out.push('?');
        out.push_str(query);
    }
    if !fragment.is_empty() {
        out.push('#');
        out.push_str(fragment);
    }
    out
}

fn ext_url_unparse_val(parts_val: &Val, with_params: bool) -> PyRes<Val> {
    if matches!(parts_val, Val::Obj(k, _) if k == "UrlParts") {
        let g = |k: &str| parts_val.dict_get(k).map(Val::to_str).unwrap_or_default();
        let params = if with_params {
            g("params")
        } else {
            String::new()
        };
        return Ok(Val::Str(ext_url_unparse_parts(
            &g("scheme"),
            &g("netloc"),
            &g("path"),
            &params,
            &g("query"),
            &g("fragment"),
        )));
    }
    let items = parts_val.to_iter()?;
    let need = if with_params { 6 } else { 5 };
    if items.len() != need {
        return Err(PyErr::new(
            "ValueError",
            format!("expected {need} URL components, got {}", items.len()),
        ));
    }
    let s = |i: usize| {
        if matches!(items[i], Val::None) {
            String::new()
        } else {
            items[i].to_str()
        }
    };
    let url = if with_params {
        ext_url_unparse_parts(&s(0), &s(1), &s(2), &s(3), &s(4), &s(5))
    } else {
        ext_url_unparse_parts(&s(0), &s(1), &s(2), "", &s(3), &s(4))
    };
    Ok(Val::Str(url))
}

fn ext_remove_dot_segments(path: &str) -> String {
    let abs = path.starts_with('/');
    let trailing_slash = path.ends_with('/')
        || path.ends_with("/.")
        || path.ends_with("/..")
        || path == "."
        || path == "..";
    let mut stack: Vec<&str> = Vec::new();
    for seg in path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if !stack.is_empty() && stack.last() != Some(&"..") {
                    stack.pop();
                } else if !abs {
                    stack.push("..");
                }
            }
            other => stack.push(other),
        }
    }
    let mut out = String::new();
    if abs {
        out.push('/');
    }
    out.push_str(&stack.join("/"));
    if trailing_slash && !out.ends_with('/') {
        out.push('/');
    }
    out
}

fn ext_url_join(base: &str, url: &str, allow_fragments: bool) -> String {
    if base.is_empty() {
        return url.to_owned();
    }
    if url.is_empty() {
        return base.to_owned();
    }
    let (b_scheme, b_netloc, b_path, b_params, b_query, b_frag) =
        ext_split_raw_url(base, "", allow_fragments, true);
    let (u_scheme, u_netloc, u_path, u_params, u_query, u_frag) =
        ext_split_raw_url(url, "", allow_fragments, true);

    if !u_scheme.is_empty() && u_scheme != b_scheme {
        return url.to_owned();
    }
    let scheme = if u_scheme.is_empty() {
        b_scheme
    } else {
        u_scheme
    };
    if !u_netloc.is_empty() {
        let norm = ext_remove_dot_segments(u_path);
        return ext_url_unparse_parts(&scheme, u_netloc, &norm, u_params, u_query, u_frag);
    }
    let netloc = b_netloc;
    if u_path.is_empty() {
        let (params, query, frag) = if !u_params.is_empty() {
            (u_params, u_query, u_frag)
        } else if !u_query.is_empty() {
            (b_params, u_query, u_frag)
        } else if !u_frag.is_empty() || url.contains('#') {
            (b_params, b_query, u_frag)
        } else {
            (b_params, b_query, b_frag)
        };
        return ext_url_unparse_parts(&scheme, netloc, b_path, params, query, frag);
    }
    let merged = if u_path.starts_with('/') {
        u_path.to_owned()
    } else if !netloc.is_empty() && b_path.is_empty() {
        format!("/{u_path}")
    } else if let Some(slash) = b_path.rfind('/') {
        format!("{}{u_path}", &b_path[..=slash])
    } else {
        u_path.to_owned()
    };
    let norm = ext_remove_dot_segments(&merged);
    ext_url_unparse_parts(&scheme, netloc, &norm, u_params, u_query, u_frag)
}

fn ext_unquote_plus(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(val) = u8::from_str_radix(hex, 16)
        {
            out.push(val);
            i += 3;
            continue;
        }
        if bytes[i] == b'+' {
            out.push(b' ');
        } else {
            out.push(bytes[i]);
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn ext_parse_qsl(qs: &str, keep_blank: bool, strict: bool) -> PyRes<Vec<(String, String)>> {
    let mut out = Vec::new();
    if qs.is_empty() {
        return Ok(out);
    }
    for part in qs.split('&') {
        if part.is_empty() {
            if strict {
                return Err(PyErr::new("ValueError", "bad query field: ''"));
            }
            continue;
        }
        let (k_raw, v_raw) = match part.split_once('=') {
            Some((k, v)) => (k, v),
            None => {
                if strict {
                    return Err(PyErr::new(
                        "ValueError",
                        format!("bad query field: {part:?}"),
                    ));
                }
                if keep_blank {
                    (part, "")
                } else {
                    continue;
                }
            }
        };
        if !v_raw.is_empty() || keep_blank {
            out.push((ext_unquote_plus(k_raw), ext_unquote_plus(v_raw)));
        }
    }
    Ok(out)
}

// ============================================================================
// CSV Helpers
// ============================================================================

fn ext_csv_read_source(rt: &mut Rt, src: Val) -> PyRes<String> {
    match src {
        Val::Str(s) => Ok(s),
        Val::Bytes(b) => Ok(String::from_utf8_lossy(&b).into_owned()),
        mut fh @ Val::Obj(_, _) if matches!(&fh, Val::Obj(k, _) if k == "FileHandle") => {
            let content = rt.call_method(&mut fh, "read", vec![], vec![])?;
            Ok(match content {
                Val::Bytes(b) => String::from_utf8_lossy(&b).into_owned(),
                other => other.to_str(),
            })
        }
        other => {
            let lines = other.to_iter()?;
            let mut joined = String::new();
            for line in lines {
                let s = line.to_str();
                joined.push_str(&s);
                if !s.ends_with('\n') && !s.ends_with('\r') {
                    joined.push('\n');
                }
            }
            Ok(joined)
        }
    }
}

fn ext_csv_parse(input: &str, delim: char, quote: char) -> Vec<Vec<String>> {
    let mut rows: Vec<Vec<String>> = Vec::new();
    if input.is_empty() {
        return rows;
    }
    let mut row: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut in_quotes = false;
    let mut has_data = false;
    let mut chars = input.chars().peekable();

    while let Some(c) = chars.next() {
        if in_quotes {
            if c == quote {
                if chars.peek() == Some(&quote) {
                    chars.next();
                    field.push(quote);
                } else {
                    in_quotes = false;
                }
            } else {
                field.push(c);
            }
        } else if c == quote && field.is_empty() {
            in_quotes = true;
            has_data = true;
        } else if c == delim {
            row.push(std::mem::take(&mut field));
            has_data = true;
        } else if c == '\r' || c == '\n' {
            if c == '\r' && chars.peek() == Some(&'\n') {
                chars.next();
            }
            if has_data || !row.is_empty() {
                row.push(std::mem::take(&mut field));
                rows.push(std::mem::take(&mut row));
                has_data = false;
            } else {
                rows.push(Vec::new());
            }
        } else {
            field.push(c);
            has_data = true;
        }
    }
    if has_data || !row.is_empty() {
        row.push(field);
        rows.push(row);
    }
    rows
}

fn ext_csv_format_row(row: &[Val], delim: &str, quote: &str, term: &str) -> String {
    let mut out = String::new();
    let escaped_q = format!("{quote}{quote}");
    for (i, cell) in row.iter().enumerate() {
        if i > 0 {
            out.push_str(delim);
        }
        let s = if matches!(cell, Val::None) {
            String::new()
        } else {
            cell.to_str()
        };
        let needs_quote =
            s.contains(delim) || s.contains(quote) || s.contains('\n') || s.contains('\r');
        if needs_quote {
            out.push_str(quote);
            out.push_str(&s.replace(quote, &escaped_q));
            out.push_str(quote);
        } else {
            out.push_str(&s);
        }
    }
    out.push_str(term);
    out
}

fn ext_csv_write_one(rt: &mut Rt, recv: &mut Val, row: &[Val]) -> PyRes<Val> {
    let delim = recv
        .dict_get("delimiter")
        .map(Val::to_str)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| ",".into());
    let quote = recv
        .dict_get("quotechar")
        .map(Val::to_str)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "\"".into());
    let term = recv
        .dict_get("lineterminator")
        .map(Val::to_str)
        .unwrap_or_else(|| "\r\n".into());
    let line = ext_csv_format_row(row, &delim, &quote, &term);
    let mut fp = recv
        .dict_get("fp")
        .cloned()
        .ok_or_else(|| PyErr::new("ValueError", "CsvWriter missing fp"))?;
    let written = rt.call_method(&mut fp, "write", vec![Val::Str(line)], vec![])?;
    recv.set_attr("fp", fp);
    Ok(written)
}

// ============================================================================
// OS / Pathlib / Env / Mimetypes / PIL Helpers
// ============================================================================

fn ext_get_env(rt: &Rt) -> Val {
    match rt.get_global("__ratko_env") {
        v @ Val::Dict(_) => v,
        _ => Val::Dict(Vec::new()),
    }
}

fn ext_record_dir(rt: &mut Rt, path: &str) {
    let norm = ext_normpath(path);
    let mut dirs = match rt.get_global("__ratko_dirs") {
        Val::List(v) => v,
        _ => Vec::new(),
    };
    let entry = Val::Str(norm);
    if !dirs.iter().any(|x| x.py_eq(&entry)) {
        dirs.push(entry);
        rt.set_global("__ratko_dirs", Val::List(dirs));
    }
}

fn ext_is_dir(rt: &Rt, path: &str) -> bool {
    if path.is_empty() {
        return false;
    }
    let norm = ext_normpath(path);
    if matches!(norm.as_str(), "/" | "/tmp" | "." | ".ratko") {
        return true;
    }
    if let Val::List(dirs) = rt.get_global("__ratko_dirs") {
        let target = Val::Str(norm);
        if dirs.iter().any(|d| d.py_eq(&target)) {
            return true;
        }
    }
    false
}

fn ext_file_exists(rt: &mut Rt, path: &str) -> bool {
    if path.is_empty() {
        return false;
    }
    if let Ok(resp) = rt.rpc(Val::Dict(vec![
        ("op".into(), Val::Str("file_exists".into())),
        ("path".into(), Val::Str(path.to_owned())),
    ])) {
        return resp
            .dict_get("exists")
            .map(Val::truthy)
            .unwrap_or_else(|| resp.truthy());
    }
    false
}

fn ext_read_file_bytes(rt: &mut Rt, path: &str) -> PyRes<Vec<u8>> {
    let resp = rt.rpc(Val::Dict(vec![
        ("op".into(), Val::Str("read_file".into())),
        ("token".into(), Val::Str(path.to_owned())),
    ]))?;
    if let Some(Val::Str(b64)) = resp
        .dict_get("bytes_b64")
        .or_else(|| resp.dict_get("body_b64"))
        .or_else(|| resp.dict_get("data_b64"))
    {
        return Ok(ext_b64_decode(b64));
    }
    if let Some(Val::Str(s)) = resp.dict_get("text").or_else(|| resp.dict_get("data")) {
        return Ok(s.as_bytes().to_vec());
    }
    Ok(Vec::new())
}

fn ext_path_arg_str(v: &Val) -> String {
    if matches!(v, Val::Obj(k, _) if k == "PathObj") {
        v.dict_get("path").map(Val::to_str).unwrap_or_default()
    } else {
        v.to_str()
    }
}

fn ext_join_paths(parts: &[String]) -> String {
    let mut out = String::new();
    for part in parts {
        if part.is_empty() {
            continue;
        }
        if part.starts_with('/') {
            out = part.clone();
        } else if out.is_empty() || out.ends_with('/') {
            out.push_str(part);
        } else {
            out.push('/');
            out.push_str(part);
        }
    }
    out
}

fn ext_normpath(path: &str) -> String {
    if path.is_empty() {
        return ".".into();
    }
    let initial_slashes = if path.starts_with('/') {
        if path.starts_with("//") && !path.starts_with("///") {
            2
        } else {
            1
        }
    } else {
        0
    };
    let mut comps: Vec<&str> = Vec::new();
    for comp in path.split('/') {
        if comp.is_empty() || comp == "." {
            continue;
        }
        if comp != ".." || (initial_slashes == 0 && comps.is_empty()) || comps.last() == Some(&"..")
        {
            comps.push(comp);
        } else if !comps.is_empty() {
            comps.pop();
        }
    }
    let prefix = "/".repeat(initial_slashes);
    let body = comps.join("/");
    let joined = format!("{prefix}{body}");
    if joined.is_empty() {
        ".".into()
    } else {
        joined
    }
}

fn ext_relpath(path: &str, start: &str) -> String {
    let to_abs = |p: &str| -> String {
        if p.starts_with('/') {
            ext_normpath(p)
        } else {
            ext_normpath(&format!("/tmp/{p}"))
        }
    };
    let p_abs = to_abs(path);
    let s_abs = to_abs(start);
    let p_parts: Vec<&str> = p_abs.split('/').filter(|s| !s.is_empty()).collect();
    let s_parts: Vec<&str> = s_abs.split('/').filter(|s| !s.is_empty()).collect();
    let common = p_parts
        .iter()
        .zip(s_parts.iter())
        .take_while(|(a, b)| a == b)
        .count();
    let mut rel: Vec<&str> = vec![".."; s_parts.len() - common];
    rel.extend_from_slice(&p_parts[common..]);
    if rel.is_empty() {
        ".".into()
    } else {
        rel.join("/")
    }
}

fn ext_make_path_obj(path: String) -> Val {
    let trimmed = path.trim_end_matches(['/', '\\']);
    let name = trimmed
        .rsplit_once(['/', '\\'])
        .map(|(_, b)| b)
        .unwrap_or(trimmed)
        .to_owned();
    let (stem, suffix) = match name.rfind('.') {
        Some(dot) if dot > 0 && !name[..dot].chars().all(|c| c == '.') => {
            (name[..dot].to_owned(), name[dot..].to_owned())
        }
        _ => (name.clone(), String::new()),
    };
    Val::obj(
        "PathObj",
        vec![
            ("path", Val::Str(path)),
            ("name", Val::Str(name)),
            ("stem", Val::Str(stem)),
            ("suffix", Val::Str(suffix)),
        ],
    )
}

fn ext_guess_mime(url: &str) -> Option<&'static str> {
    let no_frag = url.split_once('#').map_or(url, |(a, _)| a);
    let no_query = no_frag.split_once('?').map_or(no_frag, |(a, _)| a);
    let base = no_query
        .rsplit_once(['/', '\\'])
        .map_or(no_query, |(_, b)| b);
    let ext = base.rsplit_once('.')?.1.to_ascii_lowercase();
    Some(match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "ico" => "image/x-icon",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "mkv" => "video/x-matroska",
        "mov" => "video/quicktime",
        "avi" => "video/x-msvideo",
        "mp3" => "audio/mpeg",
        "ogg" => "audio/ogg",
        "opus" => "audio/opus",
        "wav" => "audio/wav",
        "flac" => "audio/flac",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "gz" => "application/gzip",
        "tar" => "application/x-tar",
        "json" => "application/json",
        "xml" => "application/xml",
        "txt" => "text/plain",
        "md" => "text/markdown",
        "html" | "htm" => "text/html",
        "css" => "text/css",
        "js" | "mjs" => "text/javascript",
        "py" => "text/x-python",
        "csv" => "text/csv",
        _ => return None,
    })
}

fn ext_pil_expand(rt: &mut Rt, pos: Vec<Val>, kw: Vec<(String, Val)>) -> PyRes<Val> {
    let img = pos
        .first()
        .cloned()
        .ok_or_else(|| PyErr::new("TypeError", "ImageOps.expand() missing image"))?;
    let (left, top, right, bottom) = match ext_arg(&pos, &kw, 1, "border") {
        None | Some(Val::None) => (0i64, 0, 0, 0),
        Some(Val::List(v)) => match v.as_slice() {
            [a, b] => {
                let x = a.to_int().unwrap_or(0).max(0);
                let y = b.to_int().unwrap_or(0).max(0);
                (x, y, x, y)
            }
            [l, t, r, b] => (
                l.to_int().unwrap_or(0).max(0),
                t.to_int().unwrap_or(0).max(0),
                r.to_int().unwrap_or(0).max(0),
                b.to_int().unwrap_or(0).max(0),
            ),
            [one] => {
                let b = one.to_int().unwrap_or(0).max(0);
                (b, b, b, b)
            }
            _ => (0, 0, 0, 0),
        },
        Some(v) => {
            let b = v.to_int().unwrap_or(0).max(0);
            (b, b, b, b)
        }
    };
    if left == 0 && top == 0 && right == 0 && bottom == 0 {
        return Ok(img);
    }
    let fill = ext_arg(&pos, &kw, 2, "fill")
        .cloned()
        .unwrap_or(Val::Int(0));
    let (Some(w), Some(h)) = (
        img.dict_get("width").and_then(|v| v.to_int().ok()),
        img.dict_get("height").and_then(|v| v.to_int().ok()),
    ) else {
        return Ok(img);
    };
    let mode = img
        .dict_get("mode")
        .cloned()
        .unwrap_or_else(|| Val::Str("RGBA".into()));
    let size = Val::List(vec![Val::Int(w + left + right), Val::Int(h + top + bottom)]);
    if let Ok(mut canvas) = rt.call_builtin("PIL.Image.new", vec![mode, size, fill], vec![])
        && rt
            .call_method(
                &mut canvas,
                "paste",
                vec![img.clone(), Val::List(vec![Val::Int(left), Val::Int(top)])],
                vec![],
            )
            .is_ok()
    {
        return Ok(canvas);
    }
    Ok(img)
}

// ============================================================================
// Ratko / Hikka Utils Helpers
// ============================================================================

fn ext_escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(c),
        }
    }
    out
}

fn ext_display_name(entity: &Val) -> String {
    let field = |k: &str| entity.dict_get(k).filter(|v| v.truthy()).map(Val::to_str);
    let full = [field("first_name"), field("last_name")]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" ");
    if !full.is_empty() {
        full
    } else {
        field("title")
            .or_else(|| field("name"))
            .or_else(|| field("username"))
            .unwrap_or_default()
    }
}

fn ext_entity_id_i64(entity: &Val) -> i64 {
    match entity {
        Val::Int(n) => *n,
        Val::Obj(_, _) | Val::Dict(_) => entity
            .dict_get("id")
            .or_else(|| entity.dict_get("user_id"))
            .or_else(|| entity.dict_get("channel_id"))
            .or_else(|| entity.dict_get("chat_id"))
            .and_then(|v| v.to_int().ok())
            .unwrap_or(0),
        _ => entity.to_int().unwrap_or(0),
    }
}

fn ext_entity_id_str(entity: &Val) -> String {
    match entity {
        Val::Obj(_, _) | Val::Dict(_) => entity
            .dict_get("id")
            .or_else(|| entity.dict_get("user_id"))
            .or_else(|| entity.dict_get("channel_id"))
            .or_else(|| entity.dict_get("chat_id"))
            .map(Val::to_str)
            .unwrap_or_else(|| "0".into()),
        _ => entity.to_str(),
    }
}

fn ext_bare_channel_id(id: i64) -> i64 {
    if id < -1_000_000_000_000 {
        (-id) - 1_000_000_000_000
    } else {
        id.abs()
    }
}

fn ext_asset_forum_topic(rt: &mut Rt, pos: Vec<Val>, kw: Vec<(String, Val)>) -> PyRes<Val> {
    let peer = ext_arg(&pos, &kw, 2, "peer")
        .or_else(|| ext_kw_get(&kw, "chat"))
        .cloned();
    let title = ext_arg(&pos, &kw, 3, "title")
        .map(Val::to_str)
        .unwrap_or_default();
    if let Some(peer_val) = peer
        && !matches!(peer_val, Val::None)
        && !title.is_empty()
    {
        let random_id = ext_random_u64(rt) as i64;
        let mut params = vec![
            ("peer".into(), peer_val),
            ("title".into(), Val::Str(title.clone())),
            ("random_id".into(), Val::Int(random_id)),
        ];
        if let Some(c) = ext_kw_get(&kw, "icon_color")
            && !matches!(c, Val::None)
        {
            params.push(("icon_color".into(), c.clone()));
        }
        if let Some(e) = ext_kw_get(&kw, "icon_emoji_id")
            && !matches!(e, Val::None)
        {
            params.push(("icon_emoji_id".into(), e.clone()));
        }
        if let Ok(resp) = rt.rpc(Val::Dict(vec![
            ("op".into(), Val::Str("telegram_request".into())),
            (
                "method".into(),
                Val::Str("messages.CreateForumTopicRequest".into()),
            ),
            ("params".into(), Val::Dict(params)),
        ])) {
            let topic_id = resp
                .dict_get("updates")
                .and_then(|u| match u {
                    Val::List(list) => list
                        .iter()
                        .find_map(|item| item.dict_get("id").and_then(|v| v.to_int().ok())),
                    _ => None,
                })
                .or_else(|| resp.dict_get("id").and_then(|v| v.to_int().ok()))
                .unwrap_or(0);
            return Ok(Val::obj(
                "ForumTopic",
                vec![("id", Val::Int(topic_id)), ("title", Val::Str(title))],
            ));
        }
    }
    Ok(Val::obj(
        "ForumTopic",
        vec![("id", Val::Int(0)), ("title", Val::Str(title))],
    ))
}
