//! Human-readable formatting for decoder EXIF values.
use rawler::formats::tiff::{Rational, SRational};

pub(super) fn ratio(v: Rational) -> Option<f64> { (v.d != 0).then(|| v.n as f64 / v.d as f64) }
pub(super) fn signed(v: SRational) -> Option<f64> { (v.d != 0).then(|| v.n as f64 / v.d as f64) }
pub(super) fn num(v: f64) -> String {
    let s = format!("{v:.2}");
    s.trim_end_matches('0').trim_end_matches('.').to_owned()
}
pub(super) fn exposure(v: Rational) -> Option<String> {
    let seconds = ratio(v)?;
    if seconds > 0.0 && seconds < 1.0 { Some(format!("{v} s")) } else { Some(format!("{} s", num(seconds))) }
}
pub(super) fn apex_shutter(v: SRational) -> Option<String> {
    let seconds = 2f64.powf(-signed(v)?);
    if !seconds.is_finite() || seconds <= 0.0 { return None; }
    if seconds < 1.0 { Some(format!("1/{} s", (1.0 / seconds).round() as u64)) } else { Some(format!("{} s", num(seconds))) }
}
pub(super) fn aperture(v: f64) -> String { format!("f/{}", num(v)) }
pub(super) fn apex_aperture(v: Rational) -> Option<String> { ratio(v).map(|x| aperture(2f64.powf(x / 2.0))) }
pub(super) fn ev(v: SRational) -> Option<String> { signed(v).map(|x| format!("{}{} EV", if x >= 0.0 { "+" } else { "" }, num(x))) }
pub(super) fn lens(v: &[Rational; 4]) -> String {
    let range = |a: Rational, b: Rational| match (ratio(a).filter(|x| *x > 0.0), ratio(b).filter(|x| *x > 0.0)) {
        (Some(a), Some(b)) if (a-b).abs() > 0.001 => format!("{}-{}", num(a), num(b)),
        (Some(a), _) | (_, Some(a)) => num(a),
        _ => String::new(),
    };
    let focal = range(v[0], v[1]); let f = range(v[2], v[3]);
    [if focal.is_empty() { String::new() } else { format!("{focal} mm") }, if f.is_empty() { String::new() } else { format!("f/{f}") }].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ")
}
pub(super) fn enumeration(n: u16, values: &[(u16, &str)]) -> String {
    values.iter().find(|(code, _)| *code == n).map(|(_, label)| (*label).to_owned()).unwrap_or_else(|| format!("Unknown ({n})"))
}
pub(super) fn flash(n: u16) -> String {
    if n & !0x7f != 0 { return format!("Unknown ({n})"); }
    let mut parts = vec![if n & 1 != 0 { "Fired" } else { "Did not fire" }];
    match (n >> 1) & 3 { 2 => parts.push("return not detected"), 3 => parts.push("return detected"), _ => {} }
    match (n >> 3) & 3 { 1 => parts.push("compulsory flash"), 2 => parts.push("compulsory suppression"), 3 => parts.push("auto mode"), _ => {} }
    if n & 0x20 != 0 { parts.push("no flash function"); }
    if n & 0x40 != 0 { parts.push("red-eye reduction"); }
    parts.join(", ")
}
pub(super) fn coordinate(v: &[Rational; 3], reference: &str) -> Option<f64> {
    let value = ratio(v[0])? + ratio(v[1])? / 60.0 + ratio(v[2])? / 3600.0;
    Some(if reference.eq_ignore_ascii_case("S") || reference.eq_ignore_ascii_case("W") { -value } else { value })
}
pub(super) fn coordinate_text(value: f64, positive: char, negative: char) -> String {
    let abs = value.abs(); let degrees = abs.floor(); let minutes = ((abs - degrees) * 60.0).floor();
    let seconds = ((abs - degrees) * 60.0 - minutes) * 60.0;
    let hemi = if value.is_sign_negative() { negative } else { positive };
    format!("{value:.6}° ({degrees:.0}° {minutes:.0}′ {seconds:.2}″ {hemi})")
}
#[cfg(test)]
mod tests {
    use super::*;
    fn r(n: u32, d: u32) -> Rational { Rational { n, d } }
    #[test] fn formats() {
        assert_eq!(exposure(r(1,200)).as_deref(), Some("1/200 s"));
        assert_eq!(apex_aperture(r(3,1)).as_deref(), Some("f/2.83"));
        assert_eq!(lens(&[r(24,1),r(70,1),r(28,10),r(28,10)]), "24-70 mm f/2.8");
        assert_eq!(enumeration(99, &[(1,"Manual")]), "Unknown (99)");
        assert_eq!(ev(SRational { n: 7, d: 10 }).as_deref(), Some("+0.7 EV"));
    }
}
