#[path = "../sdk/py_rt.rs"]
mod py_rt;
include!("common/runtime.rs");

use Val::{Bool, Int, List, Str};
use py_rt::{PyRes, Rt, Val};

const MANIFEST: &str = "{}";

fn py_main(_: &mut Rt) -> PyRes<()> {
    Ok(())
}

#[unsafe(no_mangle)]
extern "C" fn host_call(_: i32, _: i32, _: i32, _: i32) -> i32 {
    -1
}

fn text(s: &str) -> Val {
    Str(s.to_owned())
}

fn call(s: &str, method: &str, args: Vec<Val>) -> PyRes<Val> {
    Rt::new().call_method(&mut text(s), method, args, vec![])
}

fn strings(v: Val) -> Vec<String> {
    let List(items) = v else {
        panic!("expected list")
    };
    items
        .into_iter()
        .map(|item| match item {
            Str(s) => s,
            _ => panic!("expected string"),
        })
        .collect()
}

#[test]
fn unicode_padding_and_tab_stops() {
    for (method, expected) in [
        ("center", "🙂🙂é中🙂"),
        ("ljust", "é中🙂🙂🙂"),
        ("rjust", "🙂🙂🙂é中"),
    ] {
        assert_eq!(
            call("é中", method, vec![Int(5), text("🙂")])
                .unwrap()
                .to_str(),
            expected
        );
    }
    let expanded = Rt::new()
        .call_method(
            &mut text("é\t中\r\t\n\t"),
            "expandtabs",
            vec![],
            vec![("tabsize".into(), Int(3))],
        )
        .unwrap();
    assert_eq!(expanded.to_str(), "é  中\r   \n   ");
    assert_eq!(
        call("\tx\t", "expandtabs", vec![Int(-1)]).unwrap().to_str(),
        "x"
    );
}

#[test]
fn split_direction_and_boundary_characters() {
    assert_eq!(
        strings(call("aaa", "rsplit", vec![text("aa")]).unwrap()),
        ["a", ""]
    );
    assert_eq!(
        strings(call(" a\x1fb  ", "split", vec![Val::None, Int(1)]).unwrap()),
        ["a", "b  "]
    );
    assert_eq!(call("\x1cx\x1e", "strip", vec![]).unwrap().to_str(), "x");
    let s = "é\r\n中\u{85}\x0b\x0c\x1c\x1d\x1e\u{2028}\u{2029}";
    assert_eq!(
        strings(call(s, "splitlines", vec![Bool(true)]).unwrap()),
        [
            "é\r\n",
            "中\u{85}",
            "\x0b",
            "\x0c",
            "\x1c",
            "\x1d",
            "\x1e",
            "\u{2028}",
            "\u{2029}"
        ]
    );
    assert_eq!(
        strings(call(s, "splitlines", vec![]).unwrap()),
        ["é", "中", "", "", "", "", "", "", ""]
    );
}

#[test]
fn empty_pattern_and_character_offsets() {
    for (start, end) in [(3, 5), (2, 1)] {
        let check = |method| call("é中", method, vec![text(""), Int(start), Int(end)]);
        assert!(matches!(check("find"), Ok(Int(-1))));
        assert!(matches!(check("rfind"), Ok(Int(-1))));
        assert!(matches!(check("count"), Ok(Int(0))));
        assert!(matches!(check("startswith"), Ok(Bool(false))));
        assert!(matches!(check("endswith"), Ok(Bool(false))));
        assert_eq!(check("rindex").unwrap_err().kind, "ValueError");
    }
    assert!(matches!(
        call("é中", "find", vec![text(""), Int(2)]),
        Ok(Int(2))
    ));
    assert!(matches!(call("é中", "count", vec![text("")]), Ok(Int(3))));
    assert!(matches!(
        call("é中é", "index", vec![text("é"), Int(-2)]),
        Ok(Int(2))
    ));
}

#[test]
fn argument_errors_and_tuple_short_circuit() {
    for (method, args) in [
        ("upper", vec![Int(1)]),
        ("zfill", vec![]),
        ("find", vec![Int(1)]),
        ("split", vec![Val::None, text("2")]),
        ("join", vec![List(vec![Int(1)])]),
        ("center", vec![Int(1), text("ab")]),
        ("strip", vec![Bool(false)]),
    ] {
        assert_eq!(
            call("abc", method, args).unwrap_err().kind,
            "TypeError",
            "{method}"
        );
    }
    assert!(matches!(
        call("abc", "startswith", vec![List(vec![text("a"), Int(1)])]),
        Ok(Bool(true))
    ));
    assert_eq!(
        Rt::new()
            .call_method(
                &mut text("abc"),
                "split",
                vec![text("b")],
                vec![("sep".into(), text("a"))]
            )
            .unwrap_err()
            .kind,
        "TypeError"
    );
}

#[test]
fn case_and_character_predicates() {
    assert_eq!(call("ßАb", "swapcase", vec![]).unwrap().to_str(), "SSаB");
    assert!(matches!(call("A中B", "istitle", vec![]), Ok(Bool(true))));
    assert!(matches!(call("42", "istitle", vec![]), Ok(Bool(false))));
    assert!(matches!(call("", "isascii", vec![]), Ok(Bool(true))));
    assert!(matches!(call("½", "isnumeric", vec![]), Ok(Bool(true))));
}
