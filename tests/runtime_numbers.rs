#[path = "../sdk/py_rt.rs"]
mod py_rt;
include!("common/runtime.rs");

use py_rt::Val::{self, Bool, Bytes, Float, Int, List, Str};
use std::cmp::Ordering::{Greater, Less};

const MANIFEST: &str = "{}";

fn py_main(_: &mut py_rt::Rt) -> py_rt::PyRes<()> {
    unreachable!()
}

#[unsafe(no_mangle)]
pub extern "C" fn host_call(_: i32, _: i32, _: i32, _: i32) -> i32 {
    -1
}

#[test]
fn integer_limits() {
    let min = Int(i64::MIN);
    for result in [
        Int(i64::MAX).py_add(&Bool(true)),
        min.py_sub(&Int(1)),
        min.py_mul(&Int(-1)),
        min.py_neg(),
        min.py_floordiv(&Int(-1)),
    ] {
        assert_eq!(result.unwrap_err().kind, "OverflowError");
    }
    assert!(min.py_rem(&Int(-1)).unwrap().py_eq(&Int(0)));
    assert_eq!(Float(f64::NAN).to_int().unwrap_err().kind, "ValueError");
    for f in [f64::INFINITY, f64::NEG_INFINITY, i64::MAX as f64] {
        assert_eq!(Float(f).to_int().unwrap_err().kind, "OverflowError");
    }
    assert_eq!(Float(i64::MIN as f64).to_int().unwrap(), i64::MIN);
}

#[test]
fn division_and_modulo() {
    for (a, b, q, r) in [(-7, 3, -3, 2), (7, -3, -3, -2), (-7, -3, 2, -1)] {
        assert!(Int(a).py_floordiv(&Int(b)).unwrap().py_eq(&Int(q)));
        assert!(Int(a).py_rem(&Int(b)).unwrap().py_eq(&Int(r)));
    }
    for zero in [Bool(false), Int(0), Float(-0.0)] {
        let a = Int(1);
        for result in [a.py_div(&zero), a.py_floordiv(&zero), a.py_rem(&zero)] {
            assert_eq!(result.unwrap_err().kind, "ZeroDivisionError");
        }
    }
    let exact = Int(9_007_199_254_740_993).py_div(&Int(3)).unwrap();
    assert!(exact.py_eq(&Float(3_002_399_751_580_331.0)));
    assert!(matches!(Int(1).py_floordiv(&Float(0.1)), Ok(Float(9.0))));
    assert!(
        matches!(Int(4).py_rem(&Float(-2.0)), Ok(Float(x)) if x.to_bits() == (-0.0f64).to_bits())
    );
    assert!(matches!(Float(f64::INFINITY).py_floordiv(&Int(2)), Ok(Float(x)) if x.is_nan()));
}

#[test]
fn mixed_comparisons() {
    for (a, b) in [
        (Float(9_007_199_254_740_992.0), Int(9_007_199_254_740_993)),
        (Int(i64::MAX), Float(i64::MAX as f64)),
        (Float(-1.5), Int(-1)),
        (Int(0), Float(0.25)),
        (Float(f64::NEG_INFINITY), Int(i64::MIN)),
    ] {
        assert!(!a.py_eq(&b));
        assert_eq!(a.py_cmp(&b).unwrap(), Less);
        assert_eq!(b.py_cmp(&a).unwrap(), Greater);
    }
    assert!(!Float(f64::NAN).py_eq(&Int(0)));
    let list = |n| List(vec![Val::None, Val::Dict(vec![]), Int(n)]);
    assert_eq!(list(1).py_cmp(&list(2)).unwrap(), Less);
    assert_eq!(list(1).py_sub(&list(2)).unwrap_err().kind, "TypeError");
}

#[test]
fn slices_and_indices() {
    let s = Str("aю🙂z".into());
    for (start, stop, step, expected) in [
        (None, None, -1, "z🙂юa"),
        (None, Some(-1), -1, ""),
        (Some(-2), Some(-5), -2, "🙂a"),
        (Some(i64::MAX), Some(i64::MIN), -2, "zю"),
        (Some(i64::MIN), None, -1, ""),
        (None, None, i64::MIN, "z"),
        (Some(1), None, i64::MAX, "ю"),
    ] {
        assert_eq!(s.slice(start, stop, Some(step)).unwrap().to_str(), expected);
    }
    assert_eq!(s.slice(None, None, Some(0)).unwrap_err().kind, "ValueError");
    assert_eq!(s.get_item(&Float(1.0)).unwrap_err().kind, "TypeError");
    assert_eq!(s.get_item(&Int(1 << 32)).unwrap_err().kind, "IndexError");
    assert_eq!(s.get_item(&Bool(true)).unwrap().to_str(), "ю");
    assert!(
        Bytes(vec![1, 2, 3])
            .slice(None, None, Some(-2))
            .unwrap()
            .py_eq(&Bytes(vec![3, 1]))
    );
    assert!(
        List(vec![])
            .slice(None, None, Some(-1))
            .unwrap()
            .py_eq(&List(vec![]))
    );
    assert_eq!(s.py_mul(&Int(1 << 32)).unwrap_err().kind, "MemoryError");
}
