//! Pure logic of the range table of a Split by Metadata node: validation with readable messages
//! (the core only answers yes or no), adding and removing rows, and reading typed numbers. No Slint
//! types. Ported from `rawgraph-app/src/ranges_logic.rs`.

use rawgraph_core::graph::{MAX_RANGES, MAX_RANGE_NAME_CHARS};
use rawgraph_core::NamedRange;

/// Why a range table cannot be stored. The wording follows what the core checks.
#[derive(Clone, Debug, PartialEq)]
pub enum RangeProblem {
    TooMany,
    EmptyName(usize),
    NameTooLong(usize),
    DuplicateName(String),
    MinAboveMax(String),
    NotANumber(String),
}

impl std::fmt::Display for RangeProblem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RangeProblem::TooMany => write!(f, "At most {MAX_RANGES} ranges are possible"),
            RangeProblem::EmptyName(i) => write!(f, "Range {} has no name; every range needs a name", i + 1),
            RangeProblem::NameTooLong(i) => write!(f, "The name of range {} is longer than {MAX_RANGE_NAME_CHARS} characters", i + 1),
            RangeProblem::DuplicateName(n) => write!(f, "The name \"{n}\" is used twice; names must be unique"),
            RangeProblem::MinAboveMax(n) => write!(f, "\"{n}\": the minimum is above the maximum"),
            RangeProblem::NotANumber(n) => write!(f, "\"{n}\": minimum and maximum must be numbers"),
        }
    }
}

/// Checks a table the way `Node::set_data` does, and says what is wrong.
pub fn validate(rows: &[NamedRange]) -> Result<(), RangeProblem> {
    if rows.len() > MAX_RANGES {
        return Err(RangeProblem::TooMany);
    }
    for (i, r) in rows.iter().enumerate() {
        let n = r.name.chars().count();
        if n == 0 {
            return Err(RangeProblem::EmptyName(i));
        }
        if n > MAX_RANGE_NAME_CHARS {
            return Err(RangeProblem::NameTooLong(i));
        }
        if !r.min.is_finite() || !r.max.is_finite() {
            return Err(RangeProblem::NotANumber(r.name.clone()));
        }
        if r.min > r.max {
            return Err(RangeProblem::MinAboveMax(r.name.clone()));
        }
        if rows[..i].iter().any(|o| o.name == r.name) {
            return Err(RangeProblem::DuplicateName(r.name.clone()));
        }
    }
    Ok(())
}

/// A new row after the last one: a free name and a range that starts above the last maximum.
pub fn next_row(rows: &[NamedRange]) -> Option<NamedRange> {
    if rows.len() >= MAX_RANGES {
        return None;
    }
    let mut n = rows.len() + 1;
    let name = loop {
        let candidate = format!("Range {n}");
        if rows.iter().all(|r| r.name != candidate) {
            break candidate;
        }
        n += 1;
    };
    let min = rows.last().map_or(0.0, |r| (r.max + 1.0).floor());
    Some(NamedRange { name, min, max: min + 99.0 })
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

/// One row of the table as the fields show it (text, so a half-typed number survives).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TextRow {
    pub name: String,
    pub lo: String,
    pub hi: String,
}

impl TextRow {
    fn of(r: &NamedRange) -> Self {
        Self { name: r.name.clone(), lo: number_text(r.min), hi: number_text(r.max) }
    }
}

/// The editing buffer of the range table. The graph only receives valid tables; an invalid one
/// stays here, with its message, until it is fixed (egui `RangeBuf`).
#[derive(Clone, Debug, Default)]
pub struct RangeBuf {
    key: Option<(u64, u64, bool)>,
    applied: Vec<NamedRange>,
    pub rows: Vec<TextRow>,
    pub message: Option<String>,
}

impl RangeBuf {
    /// Starts again from the graph's table when the node, image or mode changed, or when the graph
    /// holds something else than what was applied from here (undo, another editor).
    pub fn sync(&mut self, key: (u64, u64, bool), graph_rows: &[NamedRange]) {
        if self.key != Some(key) || self.applied != graph_rows {
            *self = Self { key: Some(key), applied: graph_rows.to_vec(), rows: graph_rows.iter().map(TextRow::of).collect(), message: None };
        }
    }

    /// The table the fields describe, or what is wrong with it.
    pub fn parsed(&self) -> Result<Vec<NamedRange>, String> {
        let mut rows = Vec::with_capacity(self.rows.len());
        for r in &self.rows {
            match (parse_number(&r.lo), parse_number(&r.hi)) {
                (Some(min), Some(max)) => rows.push(NamedRange { name: r.name.clone(), min, max }),
                _ => return Err(RangeProblem::NotANumber(r.name.clone()).to_string()),
            }
        }
        validate(&rows).map_err(|e| e.to_string())?;
        Ok(rows)
    }

    /// Sets field `field` (0 name, 1 minimum, 2 maximum) of row `i`.
    pub fn edit(&mut self, i: usize, field: i32, text: &str) {
        if let Some(r) = self.rows.get_mut(i) {
            match field {
                0 => r.name = text.trim().to_owned(),
                1 => r.lo = text.trim().to_owned(),
                _ => r.hi = text.trim().to_owned(),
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
                if let Some(row) = next_row(&rows) {
                    self.rows.push(TextRow::of(&row));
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

    fn r(name: &str, min: f32, max: f32) -> NamedRange {
        NamedRange { name: name.to_owned(), min, max }
    }

    #[test]
    fn every_problem_has_its_message() {
        assert_eq!(validate(&[r("Low", 0.0, 400.0), r("High", 401.0, 6400.0)]), Ok(()));
        assert_eq!(validate(&[]), Ok(()), "no ranges at all is fine: everything is unmatched");
        let e = validate(&[r("", 0.0, 1.0)]).unwrap_err();
        assert_eq!(e, RangeProblem::EmptyName(0));
        assert!(e.to_string().contains("no name"), "{e}");
        let e = validate(&[r("A", 5.0, 1.0)]).unwrap_err();
        assert!(matches!(e, RangeProblem::MinAboveMax(_)) && e.to_string().contains("minimum is above the maximum"), "{e}");
        let e = validate(&[r("A", 0.0, 1.0), r("A", 2.0, 3.0)]).unwrap_err();
        assert_eq!(e, RangeProblem::DuplicateName("A".to_owned()));
        assert!(e.to_string().contains("used twice"));
        let many: Vec<NamedRange> = (0..7).map(|i| r(&format!("R{i}"), 0.0, 1.0)).collect();
        let e = validate(&many).unwrap_err();
        assert_eq!(e, RangeProblem::TooMany);
        assert!(e.to_string().contains("At most 6"));
        let long = "x".repeat(41);
        assert!(validate(&[r(&long, 0.0, 1.0)]).unwrap_err().to_string().contains("longer than 40"));
        assert!(validate(&[r("A", f32::NAN, 1.0)]).unwrap_err().to_string().contains("numbers"));
        assert!(validate(&[r(&"x".repeat(40), 0.0, 1.0)]).is_ok());
    }

    #[test]
    fn the_core_agrees_with_every_message() {
        let mut g = Graph::new();
        let id = g.add_node(NodeKind::MetadataSplit, [0.0, 0.0]);
        let many: Vec<NamedRange> = (0..7).map(|i| r(&format!("R{i}"), 0.0, 1.0)).collect();
        let cases = [
            vec![r("", 0.0, 1.0)],
            vec![r("A", 5.0, 1.0)],
            vec![r("A", 0.0, 1.0), r("A", 2.0, 3.0)],
            many,
            vec![r(&"x".repeat(41), 0.0, 1.0)],
            vec![r("A", f32::NAN, 1.0)],
            vec![r("Low", 0.0, 400.0), r("High", 401.0, 6400.0)],
            vec![],
        ];
        for rows in cases {
            let mine = validate(&rows).is_ok();
            let core = g.node_mut(id).unwrap().set_data(ImageId(1), Some(NodeData::Ranges(rows.clone())));
            assert_eq!(mine, core, "validator and core disagree on {rows:?}");
        }
    }

    #[test]
    fn rows_are_added_up_to_six_and_removed() {
        let mut rows: Vec<NamedRange> = Vec::new();
        for _ in 0..MAX_RANGES {
            let row = next_row(&rows).expect("room for another row");
            rows.push(row);
            assert_eq!(validate(&rows), Ok(()), "every added row keeps the table valid: {rows:?}");
        }
        assert_eq!(rows.len(), 6);
        assert!(next_row(&rows).is_none(), "the seventh is refused");
        assert!(remove_row(&mut rows, 2));
        assert_eq!(rows.len(), 5);
        assert!(!remove_row(&mut rows, 9));
        let again = next_row(&rows).unwrap();
        assert!(rows.iter().all(|x| x.name != again.name), "the new name is free: {}", again.name);
        assert_eq!(next_row(&[]).unwrap(), r("Range 1", 0.0, 99.0));
        let after = next_row(&[r("Low", 0.0, 400.0)]).unwrap();
        assert_eq!((after.min, after.max), (401.0, 500.0));
    }

    #[test]
    fn the_buffer_keeps_an_invalid_table_and_stores_only_valid_ones() {
        let stored = vec![r("Low", 0.0, 400.0), r("High", 401.0, 6400.0)];
        let mut b = RangeBuf::default();
        b.sync((1, 1, false), &stored);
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
        // Text that is no number.
        b.edit(1, 1, "abc");
        assert_eq!(b.commit(), None);
        assert!(b.message.as_deref().unwrap().contains("must be numbers"));
        // The graph holding something else (undo) restarts the buffer.
        b.sync((1, 1, false), &stored);
        assert_eq!(b.rows[0].lo, "0");
        assert!(b.message.is_none());
        // Another image starts again too.
        b.edit(0, 0, "Dark");
        b.sync((1, 2, false), &stored);
        assert_eq!(b.rows[0].name, "Low");
    }

    #[test]
    fn rows_are_added_and_removed_in_the_buffer() {
        let mut b = RangeBuf::default();
        b.sync((1, 1, false), &[]);
        for _ in 0..MAX_RANGES {
            assert!(b.can_add());
            b.add();
        }
        assert_eq!(b.rows.len(), 6);
        assert!(!b.can_add());
        b.add();
        assert_eq!(b.rows.len(), 6, "a seventh row is refused");
        assert_eq!(b.rows[0], TextRow { name: "Range 1".into(), lo: "0".into(), hi: "99".into() });
        b.remove(0);
        assert_eq!(b.rows.len(), 5);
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
}
