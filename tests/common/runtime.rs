#[allow(dead_code)]
mod stdlib {
    use super::py_rt::{self, PyErr, PyRes, Rt, Val};
    include!("../../sdk/stdlib_ext.rs");
    pub(super) fn datetime(ts: f64, tz: Val, date: bool) -> PyRes<Val> {
        ext_make_datetime_from_ts(ts, tz, date)
    }
    pub(super) fn timedelta(pos: Vec<Val>, kw: Vec<(String, Val)>) -> PyRes<Val> {
        ext_timedelta_ctor(pos, kw)
    }
}
use stdlib::{datetime as ext_make_datetime_from_ts, timedelta as ext_timedelta_ctor};
