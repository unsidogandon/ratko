#[path = "../sdk/py_rt.rs"]
mod py_rt;
include!("common/runtime.rs");

use Val::{Int, List, Str};
use py_rt::{Rt, Val, json_parse, range_iter};

const MANIFEST: &str = "{}";
fn py_main(_: &mut Rt) -> py_rt::PyRes<()> {
    unreachable!()
}

#[unsafe(no_mangle)]
extern "C" fn host_call(_: i32, _: i32, _: i32, _: i32) -> i32 {
    -1
}

#[test]
fn json_output_options_and_roundtrip() {
    let mut rt = Rt::new();
    let v = json_parse(r#"{"z":"🐾","a":[1,"я"]}"#).unwrap();
    let json = rt
        .call_builtin("json.dumps", vec![v.clone()], vec![])
        .unwrap()
        .to_str();
    assert_eq!(json, r#"{"z": "\ud83d\udc3e", "a": [1, "\u044f"]}"#);
    assert!(json_parse(&json).unwrap().py_eq(&v));
    let kw = vec![
        ("sort_keys".into(), Val::Bool(true)),
        ("ensure_ascii".into(), Val::Bool(false)),
        ("indent".into(), Int(2)),
    ];
    let pretty = rt.call_builtin("json.dumps", vec![v], kw).unwrap().to_str();
    assert_eq!(
        pretty,
        "{\n  \"a\": [\n    1,\n    \"я\"\n  ],\n  \"z\": \"🐾\"\n}"
    );
    let err = rt
        .call_builtin("json.dumps", vec![Val::Bytes(vec![255])], vec![])
        .unwrap_err();
    assert_eq!(err.kind, "TypeError");
}

#[test]
fn large_json_duplicate_keys_keep_original_order() {
    let fields = (0..128)
        .map(|n| format!("\"{n}\":{n}"))
        .collect::<Vec<_>>()
        .join(",");
    let v = json_parse(&format!("{{{fields},\"1\":12,\"1\":99}}")).unwrap();
    let Val::Dict(entries) = v else { panic!() };
    assert_eq!(entries.len(), 128);
    assert_eq!(entries[1].0, "1");
    assert!(matches!(entries[1].1, Int(99)));
}

#[test]
fn range_extremes_and_invalid_inputs() {
    let mut it = range_iter(&[Int(i64::MAX), Int(i64::MIN), Int(i64::MIN)], &[]).unwrap();
    assert!(matches!(it.next(), Some(Int(i64::MAX))));
    assert!(matches!(it.next(), Some(Int(-1))));
    assert!(it.next().is_none());
    assert!(range_iter(&[Val::Float(2.0)], &[]).is_err());
    let err = Rt::new()
        .call_builtin("range", vec![Int(500001)], vec![])
        .unwrap_err();
    assert_eq!(err.kind, "MemoryError");
}

#[test]
fn sort_errors_and_equal_keys() {
    let mut rt = Rt::new();
    let values = List(vec![Int(1), Val::Bool(true), Int(2)]);
    let sorted = rt
        .call_builtin(
            "sorted",
            vec![values],
            vec![("reverse".into(), Val::Bool(true))],
        )
        .unwrap();
    assert!(
        matches!(sorted, List(ref v) if matches!(v.as_slice(), [Int(2), Int(1), Val::Bool(true)]))
    );
    let err = rt
        .call_builtin("sorted", vec![List(vec![Int(1), Str("1".into())])], vec![])
        .unwrap_err();
    assert_eq!(err.kind, "TypeError");
}
