//! Pure logic of the range table of a Metadata Filter node: validation with readable messages
//! (the core only answers yes or no), adding and removing rows, reading typed numbers, dates and
//! times for every kind of key. No Slint types.

use rawgraph_core::graph::{MAX_RANGES, MAX_RANGE_NAME_CHARS};
use rawgraph_core::metadata_edit::time_fix::text::{civil, from_civil};
use rawgraph_core::{KeyKind, NamedRange};

/// Why a range table cannot be stored. The wording follows what the core checks.
#[derive(Clone, Debug, PartialEq)]
pub enum RangeProblem {
    TooMany,
    NameTooLong(usize),
    DuplicateName(String),
    MinAboveMax(String),
    NotANumber(String),
    BadDateTime(String),
    BadTime(String),
    FromAfterTo(String),
    BadHue(String),
}

impl std::fmt::Display for RangeProblem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RangeProblem::TooMany => write!(f, "At most {MAX_RANGES} ranges are possible"),
            RangeProblem::NameTooLong(i) => write!(f, "The name of range {} is longer than {MAX_RANGE_NAME_CHARS} characters", i + 1),
            RangeProblem::DuplicateName(n) => write!(f, "The name \"{n}\" is used twice; names must be unique"),
            RangeProblem::MinAboveMax(n) => write!(f, "{n}: the minimum is above the maximum"),
            RangeProblem::NotANumber(n) => write!(f, "{n}: minimum and maximum must be numbers"),
            RangeProblem::BadDateTime(n) => write!(f, "{n}: write dates as YYYY-MM-DD HH:MM (empty: open end); the old value is kept"),
            RangeProblem::BadTime(n) => write!(f, "{n}: write times as HH:MM (empty: open end); the old value is kept"),
            RangeProblem::FromAfterTo(n) => write!(f, "{n}: the start is after the end"),
            RangeProblem::BadHue(n) => write!(f, "{n}: write hues as degrees from 0 to 360 (a start above the end runs through 360); the old value is kept"),
        }
    }
}

/// Checks a table the way `Node::set_data` does, and says what is wrong. `kind` decides which
/// fields count (a Number range needs `min <= max`, a date range `from <= to`).
pub fn validate(rows: &[NamedRange], kind: KeyKind) -> Result<(), RangeProblem> {
    if rows.len() > MAX_RANGES {
        return Err(RangeProblem::TooMany);
    }
    for (i, r) in rows.iter().enumerate() {
        if r.name.chars().count() > MAX_RANGE_NAME_CHARS {
            return Err(RangeProblem::NameTooLong(i));
        }
        let label = row_label(i, &r.name);
        if !r.min.is_finite() || !r.max.is_finite() {
            return Err(RangeProblem::NotANumber(label));
        }
        if kind == KeyKind::Hue {
            // Degrees; a start above the end wraps through 360, so min > max is fine here.
            if !hue_in_range(r.min) || !hue_in_range(r.max) {
                return Err(RangeProblem::BadHue(label));
            }
        } else if r.min > r.max {
            return Err(RangeProblem::MinAboveMax(label));
        }
        if kind == KeyKind::DateTime && r.from.zip(r.to).is_some_and(|(f, t)| f > t) {
            return Err(RangeProblem::FromAfterTo(label));
        }
        if !r.name.is_empty() && rows[..i].iter().any(|o| o.name == r.name) {
            return Err(RangeProblem::DuplicateName(r.name.clone()));
        }
    }
    Ok(())
}

fn row_label(i: usize, name: &str) -> String {
    if name.is_empty() {
        format!("Range {}", i + 1)
    } else {
        format!("\"{name}\"")
    }
}

/// A new row after the last one: a range that starts above the last maximum (numbers), an open
/// range (dates, times), no option picked yet (choices), an empty text.
pub fn next_row(rows: &[NamedRange], kind: KeyKind) -> Option<NamedRange> {
    if rows.len() >= MAX_RANGES {
        return None;
    }
    if kind == KeyKind::Hue {
        // The next arc of 60 degrees after the last one (it may wrap through 360).
        let start = rows.last().map_or(0.0, |r| r.max.rem_euclid(360.0).floor());
        return Some(NamedRange::number("", start, (start + 60.0) % 360.0));
    }
    if kind != KeyKind::Number {
        return Some(NamedRange::default());
    }
    let min = rows.last().map_or(0.0, |r| (r.max + 1.0).floor());
    Some(NamedRange::number("", min, min + 99.0))
}

/// Removes row `idx` of `rows`; returns whether it existed.
#[cfg(test)]
fn remove_row(rows: &mut Vec<NamedRange>, idx: usize) -> bool {
    if idx < rows.len() {
        rows.remove(idx);
        true
    } else {
        false
    }
}

/// "400" instead of "400.0", "0.5" stays.
pub fn number_text(v: f32) -> String {
    if (v - v.round()).abs() < 1e-4 {
        format!("{v:.0}")
    } else {
        format!("{v}")
    }
}

/// What the user typed into a Min / Max field. `,` counts as the decimal point.
pub fn parse_number(text: &str) -> Option<f32> {
    text.trim().replace(',', ".").parse::<f32>().ok().filter(|v| v.is_finite())
}

/// `2024-05-01 10:30` (minute precision, the camera's local time); empty for an open end.
pub fn datetime_text(ms: Option<i64>) -> String {
    ms.map_or_else(String::new, |ms| {
        let (y, mo, d, h, mi, _) = civil(ms);
        format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}")
    })
}

/// Reads `YYYY-MM-DD`, `YYYY-MM-DD HH:MM` or `YYYY-MM-DD HH:MM:SS` (also with `/`, `.` or `:` between the
/// date parts and a `T` before the time). `Ok(None)` is the open end (empty text); `Err` is unreadable.
/// An end (`end`) without seconds runs to the end of its minute, a day without time to the end of the day.
pub fn parse_datetime(text: &str, end: bool) -> Result<Option<i64>, ()> {
    let t = text.trim();
    if t.is_empty() {
        return Ok(None);
    }
    let mut parts = t.split(|c: char| c.is_whitespace() || c == 'T').filter(|p| !p.is_empty());
    let date = parts.next().ok_or(())?;
    let time = parts.next();
    if parts.next().is_some() {
        return Err(());
    }
    let mut d = date.split(['-', '/', '.', ':']);
    let (y, mo, da) = (d.next(), d.next(), d.next());
    if d.next().is_some() {
        return Err(());
    }
    let num = |s: Option<&str>| s.and_then(|s| s.trim().parse::<u32>().ok()).ok_or(());
    let (y, mo, da) = (i64::from(num(y)?), num(mo)?, num(da)?);
    let (h, mi, s) = match time {
        None => (if end { 23 } else { 0 }, if end { 59 } else { 0 }, if end { 59 } else { 0 }),
        Some(t) => {
            let mut p = t.split(':');
            let (h, mi, s) = (p.next(), p.next(), p.next());
            if p.next().is_some() {
                return Err(());
            }
            (num(h)?, num(mi)?, s.map_or(Ok(if end { 59 } else { 0 }), |s| num(Some(s)))?)
        }
    };
    let ms = from_civil(y, mo, da, h, mi, s).ok_or(())?;
    // An end covers its whole last second (a minute, or a day, when it was written that way).
    Ok(Some(if end { ms + 999 } else { ms }))
}

/// `22:30` for minute 1350; empty for an open end.
pub fn minute_text(m: Option<i64>) -> String {
    m.map_or_else(String::new, |m| format!("{:02}:{:02}", m.div_euclid(60), m.rem_euclid(60)))
}

/// Reads `HH:MM` (or `H:MM`); `Ok(None)` for empty text.
pub fn parse_minute(text: &str) -> Result<Option<i64>, ()> {
    let t = text.trim();
    if t.is_empty() {
        return Ok(None);
    }
    let (h, m) = t.split_once(':').ok_or(())?;
    let (h, m) = (h.trim().parse::<i64>().map_err(|_| ())?, m.trim().parse::<i64>().map_err(|_| ())?);
    if (0..24).contains(&h) && (0..60).contains(&m) {
        Ok(Some(h * 60 + m))
    } else {
        Err(())
    }
}

/// A date range as a box row shows it: `2024-05-01 10:00 to open`.
pub fn datetime_range_text(r: &NamedRange) -> String {
    let side = |v: Option<i64>| if v.is_some() { datetime_text(v) } else { "open".to_owned() };
    format!("{} to {}", side(r.from), side(r.to))
}

/// A time-of-day range as a box row shows it: `22:00 to 02:00`.
pub fn time_range_text(r: &NamedRange) -> String {
    format!("{} to {}", minute_text(Some(r.from.unwrap_or(0))), minute_text(Some(r.to.unwrap_or(1439))))
}

/// Whether `v` is a hue angle: 0 to 360 degrees, both included.
pub fn hue_in_range(v: f32) -> bool {
    v.is_finite() && (0.0..=360.0).contains(&v)
}

/// What the user typed into a hue field: degrees from 0 to 360 (`,` is the decimal point, a trailing
/// `deg` or degree sign is ignored). Anything else is `None`.
pub fn parse_hue(text: &str) -> Option<f32> {
    let t = text.trim();
    let t = t.strip_suffix("deg").or_else(|| t.strip_suffix('\u{b0}')).unwrap_or(t);
    parse_number(t).filter(|v| hue_in_range(*v))
}

/// Whether a hue range runs through 360 (its start is above its end).
pub fn hue_wraps(r: &NamedRange) -> bool {
    r.min > r.max
}

/// A hue range as a box row shows it: `10 to 50 deg`, `330 to 30 deg (wraps)`.
pub fn hue_range_text(r: &NamedRange) -> String {
    format!("{} to {} deg{}", number_text(r.min), number_text(r.max), if hue_wraps(r) { " (wraps)" } else { "" })
}

/// Width of a line of option chips in logical pixels that the layout aims for (the Controls column is
/// narrower than a window; a longer line would overflow it).
pub const CHIP_LINE_PX: f32 = 250.0;
/// Gap between two chips of a line.
pub const CHIP_GAP_PX: f32 = 4.0;

/// Estimated width of the chip of `label`: about 6.6 px a character at the chip font size plus the
/// padding of the button (Slint has no text measuring from Rust, so this is an estimate).
pub fn chip_width(label: &str) -> f32 {
    label.chars().count() as f32 * 6.6 + 18.0
}

/// Wraps the option chips into lines: `(first option, number of options)` per line, in order. A line
/// takes options while their estimated widths and gaps fit `line_px`; an option wider than the line
/// has a line of its own. Every option is in exactly one line.
pub fn chip_lines(labels: &[&str], line_px: f32) -> Vec<(usize, usize)> {
    let mut lines: Vec<(usize, usize)> = Vec::new();
    let mut used = 0.0_f32;
    for (i, l) in labels.iter().enumerate() {
        let w = chip_width(l);
        match lines.last_mut() {
            Some((_, count)) if used + CHIP_GAP_PX + w <= line_px => {
                *count += 1;
                used += CHIP_GAP_PX + w;
            }
            _ => {
                lines.push((i, 1));
                used = w;
            }
        }
    }
    lines
}

/// The two value fields of a row as they are shown (empty for kinds without such fields).
fn field_texts(kind: KeyKind, r: &NamedRange) -> (String, String) {
    match kind {
        KeyKind::Number | KeyKind::Hue => (number_text(r.min), number_text(r.max)),
        KeyKind::DateTime => (datetime_text(r.from), datetime_text(r.to)),
        KeyKind::TimeOfDay => (minute_text(r.from), minute_text(r.to)),
        KeyKind::Text | KeyKind::Choice(_) => (String::new(), String::new()),
    }
}

/// One row of the table as the fields show it (text, so a half-typed value survives).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TextRow {
    pub name: String,
    pub lo: String,
    pub hi: String,
    /// The options picked (Choice keys).
    pub choices: Vec<u8>,
    /// What the graph holds for this row: a field whose text was not touched keeps this exact value.
    base: NamedRange,
}

impl TextRow {
    fn of(r: &NamedRange, kind: KeyKind) -> Self {
        let (lo, hi) = field_texts(kind, r);
        Self { name: r.name.clone(), lo, hi, choices: r.choices.clone(), base: r.clone() }
    }

    /// Which of the two value fields cannot be read (shown red).
    pub fn bad(&self, kind: KeyKind) -> (bool, bool) {
        (self.read(kind, 1).is_err(), self.read(kind, 2).is_err())
    }

    /// The value of field 1 (low) or 2 (high) for `kind`: `Ok` with the stored value when the text was not touched.
    fn read(&self, kind: KeyKind, field: i32) -> Result<Parsed, ()> {
        let (text, shown) = if field == 1 { (&self.lo, field_texts(kind, &self.base).0) } else { (&self.hi, field_texts(kind, &self.base).1) };
        let end = field == 2;
        let untouched = *text == shown;
        match kind {
            KeyKind::Number => {
                if untouched {
                    return Ok(Parsed::Num(if end { self.base.max } else { self.base.min }));
                }
                parse_number(text).map(Parsed::Num).ok_or(())
            }
            KeyKind::DateTime => {
                if untouched {
                    return Ok(Parsed::Time(if end { self.base.to } else { self.base.from }));
                }
                parse_datetime(text, end).map(Parsed::Time)
            }
            KeyKind::TimeOfDay => {
                if untouched {
                    return Ok(Parsed::Time(if end { self.base.to } else { self.base.from }));
                }
                parse_minute(text).map(Parsed::Time)
            }
            KeyKind::Hue => {
                if untouched {
                    return Ok(Parsed::Num(if end { self.base.max } else { self.base.min }));
                }
                parse_hue(text).map(Parsed::Num).ok_or(())
            }
            KeyKind::Text | KeyKind::Choice(_) => Ok(Parsed::Time(None)),
        }
    }

    /// The arc of a hue row for the colour bar: (from, to) in degrees, `None` while a field cannot be read.
    pub fn hue_arc(&self, kind: KeyKind) -> Option<(f32, f32)> {
        match (self.read(kind, 1), self.read(kind, 2)) {
            (Ok(Parsed::Num(a)), Ok(Parsed::Num(b))) if kind == KeyKind::Hue => Some((a, b)),
            _ => None,
        }
    }
}

enum Parsed {
    Num(f32),
    Time(Option<i64>),
}

/// The editing buffer of the range table. The graph only receives valid tables; an invalid one
/// stays here, with its message, until it is fixed.
#[derive(Clone, Debug)]
pub struct RangeBuf {
    key: Option<(u64, u64, bool, usize)>,
    kind: KeyKind,
    applied: Vec<NamedRange>,
    pub rows: Vec<TextRow>,
    pub message: Option<String>,
}

impl Default for RangeBuf {
    fn default() -> Self {
        Self { key: None, kind: KeyKind::Number, applied: Vec::new(), rows: Vec::new(), message: None }
    }
}

impl RangeBuf {
    /// Starts again from the graph's table when the node, image, mode or key changed, or when the
    /// graph holds something else than what was applied from here (undo, another editor).
    pub fn sync(&mut self, key: (u64, u64, bool, usize), kind: KeyKind, graph_rows: &[NamedRange]) {
        if self.key != Some(key) || self.applied != graph_rows {
            *self = Self { key: Some(key), kind, applied: graph_rows.to_vec(), rows: graph_rows.iter().map(|r| TextRow::of(r, kind)).collect(), message: None };
        }
    }

    pub fn kind(&self) -> KeyKind {
        self.kind
    }

    /// The table the fields describe, or what is wrong with it.
    pub fn parsed(&self) -> Result<Vec<NamedRange>, String> {
        let mut rows = Vec::with_capacity(self.rows.len());
        for (i, t) in self.rows.iter().enumerate() {
            let mut r = t.base.clone();
            r.name.clone_from(&t.name);
            let label = row_label(i, &t.name);
            let lo = t.read(self.kind, 1);
            let hi = t.read(self.kind, 2);
            match self.kind {
                KeyKind::Number | KeyKind::Hue => match (lo, hi) {
                    (Ok(Parsed::Num(a)), Ok(Parsed::Num(b))) => (r.min, r.max) = (a, b),
                    _ if self.kind == KeyKind::Hue => return Err(RangeProblem::BadHue(label).to_string()),
                    _ => return Err(RangeProblem::NotANumber(label).to_string()),
                },
                KeyKind::DateTime => match (lo, hi) {
                    (Ok(Parsed::Time(a)), Ok(Parsed::Time(b))) => (r.from, r.to) = (a, b),
                    _ => return Err(RangeProblem::BadDateTime(label).to_string()),
                },
                KeyKind::TimeOfDay => match (lo, hi) {
                    (Ok(Parsed::Time(a)), Ok(Parsed::Time(b))) => (r.from, r.to) = (a, b),
                    _ => return Err(RangeProblem::BadTime(label).to_string()),
                },
                KeyKind::Choice(_) => r.choices.clone_from(&t.choices),
                KeyKind::Text => {}
            }
            rows.push(r);
        }
        validate(&rows, self.kind).map_err(|e| e.to_string())?;
        Ok(rows)
    }

    /// Sets field `field` (0 name, 1 low, 2 high; 3 toggles option number `text` of a Choice key) of row `i`.
    pub fn edit(&mut self, i: usize, field: i32, text: &str) {
        let Some(r) = self.rows.get_mut(i) else { return };
        match field {
            0 => r.name = text.trim().to_owned(),
            1 => r.lo = text.trim().to_owned(),
            2 => r.hi = text.trim().to_owned(),
            _ => {
                if let Ok(o) = text.trim().parse::<u8>() {
                    match r.choices.iter().position(|c| *c == o) {
                        Some(p) => {
                            r.choices.remove(p);
                        }
                        None => {
                            r.choices.push(o);
                            r.choices.sort_unstable();
                        }
                    }
                }
            }
        }
    }

    pub fn can_add(&self) -> bool {
        self.rows.len() < MAX_RANGES
    }

    /// Adds a row after the last one (only to a table that is valid right now).
    pub fn add(&mut self) {
        match self.parsed() {
            Ok(rows) => {
                if let Some(row) = next_row(&rows, self.kind) {
                    self.rows.push(TextRow::of(&row, self.kind));
                }
            }
            Err(m) => self.message = Some(m),
        }
    }

    pub fn remove(&mut self, i: usize) {
        if i < self.rows.len() {
            self.rows.remove(i);
        }
    }

    /// After an edit: the table to store in the graph when it is valid and differs from what is
    /// stored. An invalid table sets the message and stores nothing.
    pub fn commit(&mut self) -> Option<Vec<NamedRange>> {
        match self.parsed() {
            Ok(rows) => {
                self.message = None;
                (rows != self.applied).then_some(rows)
            }
            Err(m) => {
                self.message = Some(m);
                None
            }
        }
    }

    /// The graph took `rows` (or refused them).
    pub fn applied(&mut self, rows: Vec<NamedRange>, ok: bool) {
        if ok {
            self.applied = rows;
        } else {
            self.message = Some("The ranges were refused".to_owned());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rawgraph_core::{Graph, ImageId, NodeData, NodeKind};

    const N: KeyKind = KeyKind::Number;
    const OPTIONS: &[&str] = &["a", "b", "c"];

    fn r(name: &str, min: f32, max: f32) -> NamedRange {
        NamedRange::number(name, min, max)
    }

    fn at(y: i64, mo: u32, d: u32, h: u32, mi: u32) -> i64 {
        from_civil(y, mo, d, h, mi, 0).unwrap()
    }

    #[test]
    fn every_problem_has_its_message() {
        assert_eq!(validate(&[r("Low", 0.0, 400.0), r("High", 401.0, 6400.0)], N), Ok(()));
        assert_eq!(validate(&[], N), Ok(()), "no ranges at all is fine: everything is unmatched");
        assert_eq!(validate(&[r("", 0.0, 1.0), r("", 2.0, 3.0)], N), Ok(()), "unnamed ranges keep their Range n label");
        let e = validate(&[r("A", 5.0, 1.0)], N).unwrap_err();
        assert!(matches!(e, RangeProblem::MinAboveMax(_)) && e.to_string().contains("minimum is above the maximum"), "{e}");
        let e = validate(&[r("A", 0.0, 1.0), r("A", 2.0, 3.0)], N).unwrap_err();
        assert_eq!(e, RangeProblem::DuplicateName("A".to_owned()));
        assert!(e.to_string().contains("used twice"));
        let many: Vec<NamedRange> = (0..13).map(|i| r(&format!("R{i}"), 0.0, 1.0)).collect();
        let e = validate(&many, N).unwrap_err();
        assert_eq!(e, RangeProblem::TooMany);
        assert!(e.to_string().contains("At most 12"));
        let long = "x".repeat(41);
        assert!(validate(&[r(&long, 0.0, 1.0)], N).unwrap_err().to_string().contains("longer than 40"));
        assert!(validate(&[r("A", f32::NAN, 1.0)], N).unwrap_err().to_string().contains("numbers"));
        assert!(validate(&[r(&"x".repeat(40), 0.0, 1.0)], N).is_ok());
        let mut d = NamedRange::default();
        (d.from, d.to) = (Some(10), Some(5));
        assert!(validate(&[d], KeyKind::DateTime).unwrap_err().to_string().contains("start is after the end"));
    }

    #[test]
    fn the_core_agrees_with_every_message() {
        let mut g = Graph::new();
        let id = g.add_node(NodeKind::MetadataSplit, [0.0, 0.0]);
        let many: Vec<NamedRange> = (0..13).map(|i| r(&format!("R{i}"), 0.0, 1.0)).collect();
        // min > max is valid data for the core (it wraps, see `range_matches`; the core does not know
        // the key), so only the editor refuses it, and only for Number keys.
        let inverted = vec![r("A", 5.0, 1.0)];
        assert!(g.node_mut(id).unwrap().set_data(ImageId(1), Some(NodeData::Ranges(inverted.clone()))), "the core keeps wrapping ranges");
        assert!(matches!(validate(&inverted, N), Err(RangeProblem::MinAboveMax(_))), "a Number key refuses min above max");
        assert_eq!(validate(&inverted, KeyKind::Hue), Ok(()), "a Hue key wraps");
        let cases = [
            vec![r("A", 0.0, 1.0), r("A", 2.0, 3.0)],
            many,
            vec![r(&"x".repeat(41), 0.0, 1.0)],
            vec![r("A", f32::NAN, 1.0)],
            vec![r("Low", 0.0, 400.0), r("High", 401.0, 6400.0)],
            vec![r("", 0.0, 1.0), r("", 2.0, 3.0)],
            vec![],
        ];
        for rows in cases {
            let mine = validate(&rows, N).is_ok();
            let core = g.node_mut(id).unwrap().set_data(ImageId(1), Some(NodeData::Ranges(rows.clone())));
            assert_eq!(mine, core, "validator and core disagree on {rows:?}");
        }
    }

    #[test]
    fn rows_are_added_up_to_twelve_and_removed() {
        let mut rows: Vec<NamedRange> = Vec::new();
        for _ in 0..MAX_RANGES {
            let row = next_row(&rows, N).expect("room for another row");
            rows.push(row);
            assert_eq!(validate(&rows, N), Ok(()), "every added row keeps the table valid: {rows:?}");
        }
        assert_eq!(rows.len(), 12);
        assert!(next_row(&rows, N).is_none(), "the 13th is refused");
        assert!(remove_row(&mut rows, 2));
        assert_eq!(rows.len(), 11);
        assert!(!remove_row(&mut rows, 9 + 9));
        assert_eq!(next_row(&[], N).unwrap(), r("", 0.0, 99.0));
        let after = next_row(&[r("Low", 0.0, 400.0)], N).unwrap();
        assert_eq!((after.min, after.max), (401.0, 500.0));
        assert_eq!(next_row(&[], KeyKind::Text).unwrap(), NamedRange::default());
    }

    #[test]
    fn the_buffer_keeps_an_invalid_table_and_stores_only_valid_ones() {
        let stored = vec![r("Low", 0.0, 400.0), r("High", 401.0, 6400.0)];
        let mut b = RangeBuf::default();
        b.sync((1, 1, false, 0), N, &stored);
        assert_eq!(b.rows.len(), 2);
        assert_eq!(b.commit(), None, "unchanged: nothing to store");
        // A minimum above the maximum is kept in the buffer with its message.
        b.edit(0, 1, "500");
        assert_eq!(b.commit(), None);
        assert!(b.message.as_deref().unwrap().contains("minimum is above the maximum"));
        assert_eq!(b.rows[0].lo, "500");
        // Fixed: stored, message gone.
        b.edit(0, 2, "600");
        let rows = b.commit().expect("valid and changed");
        assert_eq!(rows[0], r("Low", 500.0, 600.0));
        assert!(b.message.is_none());
        b.applied(rows.clone(), true);
        assert_eq!(b.commit(), None, "applied: nothing new");
        // Text that is no number: the field is red, nothing is stored.
        b.edit(1, 1, "abc");
        assert_eq!(b.commit(), None);
        assert!(b.message.as_deref().unwrap().contains("must be numbers"));
        assert_eq!(b.rows[1].bad(N), (true, false));
        // The graph holding something else (undo) restarts the buffer.
        b.sync((1, 1, false, 0), N, &stored);
        assert_eq!(b.rows[0].lo, "0");
        assert!(b.message.is_none());
        // Another image, or another key, starts again too.
        b.edit(0, 0, "Dark");
        b.sync((1, 2, false, 0), N, &stored);
        assert_eq!(b.rows[0].name, "Low");
        b.edit(0, 0, "Dark");
        b.sync((1, 2, false, 3), N, &stored);
        assert_eq!(b.rows[0].name, "Low");
    }

    #[test]
    fn rows_are_added_and_removed_in_the_buffer() {
        let mut b = RangeBuf::default();
        b.sync((1, 1, false, 0), N, &[]);
        for _ in 0..MAX_RANGES {
            assert!(b.can_add());
            b.add();
        }
        assert_eq!(b.rows.len(), 12);
        assert!(!b.can_add());
        b.add();
        assert_eq!(b.rows.len(), 12, "a 13th row is refused");
        assert_eq!((b.rows[0].name.as_str(), b.rows[0].lo.as_str(), b.rows[0].hi.as_str()), ("", "0", "99"));
        b.remove(0);
        assert_eq!(b.rows.len(), 11);
        assert!(b.commit().is_some());
    }

    #[test]
    fn numbers_read_and_write_well() {
        assert_eq!(number_text(400.0), "400");
        assert_eq!(number_text(0.5), "0.5");
        assert_eq!(parse_number(" 1,5 "), Some(1.5));
        assert_eq!(parse_number("-3"), Some(-3.0));
        assert_eq!(parse_number("400"), Some(400.0));
        assert_eq!(parse_number("abc"), None);
        assert_eq!(parse_number("inf"), None);
        assert_eq!(parse_number("NaN"), None);
        assert_eq!(parse_number(""), None);
    }

    #[test]
    fn dates_and_times_read_and_write_well() {
        let t = at(2024, 5, 1, 10, 30);
        assert_eq!(datetime_text(Some(t)), "2024-05-01 10:30");
        assert_eq!(datetime_text(None), "");
        assert_eq!(parse_datetime("2024-05-01 10:30", false), Ok(Some(t)));
        assert_eq!(parse_datetime(" 2024-05-01T10:30 ", false), Ok(Some(t)));
        assert_eq!(parse_datetime("2024/05/01 10:30:15", false), Ok(Some(t + 15_000)));
        assert_eq!(parse_datetime("2024-05-01", false), Ok(Some(at(2024, 5, 1, 0, 0))));
        assert_eq!(parse_datetime("2024-05-01 10:30", true), Ok(Some(t + 59_999)), "an end to the minute covers the whole minute");
        assert_eq!(parse_datetime("2024-05-01", true), Ok(Some(at(2024, 5, 2, 0, 0) - 1)), "an end day covers the whole day");
        assert_eq!(parse_datetime("", false), Ok(None));
        for bad in ["2024-13-01 10:00", "2024-02-30", "yesterday", "2024-05-01 25:00", "2024-05-01 10:30 extra", "2024-05"] {
            assert_eq!(parse_datetime(bad, false), Err(()), "{bad}");
        }
        assert_eq!(minute_text(Some(22 * 60 + 5)), "22:05");
        assert_eq!(minute_text(None), "");
        assert_eq!(parse_minute("22:05"), Ok(Some(1325)));
        assert_eq!(parse_minute(" 2:05 "), Ok(Some(125)));
        assert_eq!(parse_minute(""), Ok(None));
        for bad in ["24:00", "10:60", "10", "ab:cd", "-1:00"] {
            assert_eq!(parse_minute(bad), Err(()), "{bad}");
        }
        let mut range = NamedRange { from: Some(t), ..NamedRange::default() };
        assert_eq!(datetime_range_text(&range), "2024-05-01 10:30 to open");
        (range.from, range.to) = (Some(22 * 60), Some(2 * 60));
        assert_eq!(time_range_text(&range), "22:00 to 02:00");
        assert_eq!(time_range_text(&NamedRange::default()), "00:00 to 23:59");
    }

    #[test]
    fn date_fields_keep_the_old_value_when_unreadable_and_untouched_values_exactly() {
        let kind = KeyKind::DateTime;
        let stored = NamedRange { from: Some(at(2024, 5, 1, 10, 0) + 17_000), ..NamedRange::default() }; // seconds the field cannot show
        let mut b = RangeBuf::default();
        b.sync((1, 1, false, 6), kind, std::slice::from_ref(&stored));
        assert_eq!(b.rows[0].lo, "2024-05-01 10:00");
        assert_eq!(b.commit(), None, "an untouched field keeps its exact stored value");
        b.edit(0, 2, "2024-05-02 08:00");
        let rows = b.commit().unwrap();
        assert_eq!(rows[0].from, stored.from, "the start was not touched");
        assert!(rows[0].to.is_some());
        b.applied(rows, true);
        // Garbage: red field, message, nothing stored (the graph keeps the old value).
        b.edit(0, 1, "tomorrow");
        assert_eq!(b.commit(), None);
        assert_eq!(b.rows[0].bad(kind), (true, false));
        assert!(b.message.as_deref().unwrap().contains("YYYY-MM-DD HH:MM"));
        // An end before the start is refused with its own message.
        b.edit(0, 1, "2024-06-01 00:00");
        assert_eq!(b.commit(), None);
        assert!(b.message.as_deref().unwrap().contains("start is after the end"));
        // Clearing a field opens that side.
        b.edit(0, 1, "");
        assert!(b.commit().unwrap()[0].from.is_none());
    }

    #[test]
    fn time_of_day_fields_edit_minutes_and_allow_wrapping() {
        let kind = KeyKind::TimeOfDay;
        let mut b = RangeBuf::default();
        b.sync((1, 1, false, 12), kind, &[]);
        b.add();
        b.edit(0, 1, "22:00");
        b.edit(0, 2, "02:00");
        let rows = b.commit().expect("22:00 to 02:00 wraps midnight and is valid");
        assert_eq!((rows[0].from, rows[0].to), (Some(1320), Some(120)));
        b.edit(0, 2, "2 o'clock");
        assert_eq!(b.commit(), None);
        assert_eq!(b.rows[0].bad(kind), (false, true));
        assert!(b.message.as_deref().unwrap().contains("HH:MM"));
    }

    #[test]
    fn hue_fields_parse_format_and_wrap() {
        assert_eq!(parse_hue("330"), Some(330.0));
        assert_eq!(parse_hue(" 12,5 deg "), Some(12.5));
        assert_eq!(parse_hue("30\u{b0}"), Some(30.0));
        assert_eq!(parse_hue("0"), Some(0.0));
        assert_eq!(parse_hue("360"), Some(360.0));
        for bad in ["-1", "361", "abc", "", "NaN", "inf", "1e9"] {
            assert_eq!(parse_hue(bad), None, "{bad}");
        }
        let wrap = r("Reds", 330.0, 30.0);
        assert!(hue_wraps(&wrap) && !hue_wraps(&r("Greens", 90.0, 150.0)));
        assert_eq!(hue_range_text(&wrap), "330 to 30 deg (wraps)");
        assert_eq!(hue_range_text(&r("", 10.0, 50.0)), "10 to 50 deg");
        let h = KeyKind::Hue;
        assert_eq!(validate(std::slice::from_ref(&wrap), h), Ok(()), "min above max wraps and is valid");
        assert_eq!(validate(&[wrap], N), Err(RangeProblem::MinAboveMax("\"Reds\"".to_owned())), "numbers still refuse it");
        assert!(matches!(validate(&[r("A", 0.0, 361.0)], h), Err(RangeProblem::BadHue(_))));
        assert!(matches!(validate(&[r("A", -1.0, 10.0)], h), Err(RangeProblem::BadHue(_))));
        assert!(matches!(validate(&[r("A", 0.0, f32::NAN)], h), Err(RangeProblem::NotANumber(_))));
        // The buffer: typing 330 and 30 gives a wrapping range, 400 is red and keeps the old value.
        let mut b = RangeBuf::default();
        b.sync((1, 1, false, 30), h, &[]);
        b.add();
        b.edit(0, 1, "330");
        b.edit(0, 2, "30");
        let rows = b.commit().expect("wrapping range is stored");
        assert_eq!((rows[0].min, rows[0].max), (330.0, 30.0));
        assert_eq!(b.rows[0].hue_arc(h), Some((330.0, 30.0)));
        b.applied(rows, true);
        b.edit(0, 2, "400");
        assert_eq!(b.commit(), None);
        assert_eq!(b.rows[0].bad(h), (false, true));
        assert_eq!(b.rows[0].hue_arc(h), None, "no bar while a field cannot be read");
        assert!(b.message.as_deref().unwrap().contains("0 to 360"));
        // A new row starts where the last one ended.
        let next = next_row(&[r("", 330.0, 30.0)], h).unwrap();
        assert_eq!((next.min, next.max), (30.0, 90.0));
        let next = next_row(&[r("", 300.0, 350.0)], h).unwrap();
        assert_eq!((next.min, next.max), (350.0, 50.0), "the new arc wraps through 360");
        assert_eq!(validate(&[r("", 300.0, 350.0), next], h), Ok(()));
    }

    #[test]
    fn option_chips_wrap_into_lines() {
        let lines = |labels: &[&str], px: f32| chip_lines(labels, px);
        assert!(lines(&[], 250.0).is_empty());
        // Every option is in exactly one line, in order, whatever the width.
        let labels = ["None", "Red", "Yellow", "Green", "Blue", "Purple", "Pattern / matrix", "Center-weighted", "Other"];
        for px in [20.0, 100.0, 250.0, 1000.0] {
            let l = lines(&labels, px);
            let mut next = 0;
            for (first, count) in &l {
                assert_eq!(*first, next, "lines are contiguous");
                assert!(*count >= 1);
                next += count;
            }
            assert_eq!(next, labels.len(), "width {px}");
        }
        // A wide line holds everything, a tiny one gives one option per line.
        assert_eq!(lines(&labels, 1000.0), [(0, 9)]);
        assert_eq!(lines(&labels, 10.0).len(), 9);
        // Short labels share lines (the old layout used one row each).
        let colour = lines(&["None", "Red", "Yellow", "Green", "Blue", "Purple"], CHIP_LINE_PX);
        assert!(colour.len() < 6, "{colour:?}");
        // No line (with more than one chip) is wider than the limit.
        for (first, count) in lines(&labels, CHIP_LINE_PX) {
            if count > 1 {
                let w: f32 = labels[first..first + count].iter().map(|l| chip_width(l)).sum::<f32>() + CHIP_GAP_PX * (count - 1) as f32;
                assert!(w <= CHIP_LINE_PX, "{w}");
            }
        }
        assert!(chip_width("Longer label") > chip_width("Red"));
    }

    #[test]
    fn choices_toggle_per_row_and_text_ranges_keep_their_pattern() {
        let kind = KeyKind::Choice(OPTIONS);
        let mut b = RangeBuf::default();
        b.sync((1, 1, false, 13), kind, &[]);
        b.add();
        b.edit(0, 3, "2");
        b.edit(0, 3, "0");
        assert_eq!(b.rows[0].choices, vec![0, 2], "kept sorted");
        assert_eq!(b.commit().unwrap()[0].choices, vec![0, 2]);
        b.edit(0, 3, "2");
        assert_eq!(b.rows[0].choices, vec![0]);
        b.edit(0, 3, "x");
        assert_eq!(b.rows[0].choices, vec![0], "not an option number: ignored");
        let mut t = RangeBuf::default();
        t.sync((1, 1, false, 6), KeyKind::Text, &[]);
        t.add();
        t.edit(0, 0, " Canon ");
        let rows = t.commit().unwrap();
        assert_eq!(rows[0].name, "Canon");
        t.applied(rows, true);
        t.add();
        t.edit(1, 0, "Canon");
        assert_eq!(t.commit(), None, "the same pattern twice");
        assert!(t.message.as_deref().unwrap().contains("used twice"));
    }
}
