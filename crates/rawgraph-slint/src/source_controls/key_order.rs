//! The key dropdown of the Metadata Filter: the keys in groups (Camera & lens, Exposure, Time, Library,
//! File, Technical, Content) with a header row before each group, instead of the stored order of
//! `Measure::ALL`. The stored `measure` parameter keeps the `Measure` index; only the dropdown row
//! position differs (it counts the header rows too). This is the single place that knows both.
//!
//! The lists are explicit and live here (not in `capture.rs`) so adding keys to `Measure` does not
//! touch this order; a key missing from every group is listed under an "Other" group, and a test
//! fails until it is placed.

use rawgraph_core::{Measure, NodeKind};

use crate::controls::HEADER_MARK;

/// One group of keys under a header.
pub struct Group {
    pub title: &'static str,
    pub keys: &'static [Measure],
}

/// The groups in the order the dropdown lists them.
pub const GROUPS: &[Group] = &[
    Group { title: "Camera & lens", keys: &[Measure::Camera, Measure::Lens, Measure::FocalLength, Measure::FocalLength35] },
    Group {
        title: "Exposure",
        keys: &[
            Measure::Iso,
            Measure::ShutterSeconds,
            Measure::Aperture,
            Measure::ExposureBias,
            Measure::Ev100,
            Measure::Flash,
            Measure::ExposureProgram,
            Measure::ExposureMode,
            Measure::MeteringMode,
        ],
    },
    Group { title: "Time", keys: &[Measure::CaptureTime, Measure::TimeOfDay] },
    Group { title: "Library", keys: &[Measure::Rating, Measure::Flag, Measure::ColourLabel, Measure::Keyword] },
    Group { title: "File", keys: &[Measure::FileName, Measure::Folder, Measure::FileType, Measure::Orientation] },
    Group { title: "Technical", keys: &[Measure::WbMode, Measure::AsShotKelvin, Measure::BodySerial, Measure::LensSerial, Measure::Gps] },
    // The content keys of #143, in the order of the contract (and of `Measure::DISPLAY_ORDER`).
    Group {
        title: "Content",
        keys: &[
            Measure::Brightness,
            Measure::Saturation,
            Measure::Hue,
            Measure::HueStrength,
            Measure::Contrast,
            Measure::ClipHigh,
            Measure::ClipLow,
            Measure::Warmth,
            Measure::Sharpness,
            Measure::Noise,
            Measure::Colourfulness,
            Measure::Persons,
            Measure::Faces,
            Measure::SkyShare,
            Measure::SubjectBrightness,
            Measure::EyesClosed,
        ],
    },
];

/// One row of the dropdown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Entry {
    Header(&'static str),
    Key(Measure),
}

/// Every dropdown row in order: a header, then its keys, group after group.
pub fn entries() -> Vec<Entry> {
    let mut out = Vec::with_capacity(Measure::ALL.len() + GROUPS.len() + 1);
    for g in GROUPS {
        out.push(Entry::Header(g.title));
        out.extend(g.keys.iter().map(|m| Entry::Key(*m)));
    }
    let unlisted: Vec<Measure> = Measure::ALL.iter().copied().filter(|m| !GROUPS.iter().any(|g| g.keys.contains(m))).collect();
    if !unlisted.is_empty() {
        out.push(Entry::Header("Other"));
        out.extend(unlisted.into_iter().map(Entry::Key));
    }
    out
}

/// The dropdown labels: a header is its title behind [`HEADER_MARK`], a key is its label.
pub fn dropdown_labels() -> Vec<String> {
    entries()
        .into_iter()
        .map(|e| match e {
            Entry::Header(t) => format!("{HEADER_MARK}{t}"),
            Entry::Key(m) => m.label().to_owned(),
        })
        .collect()
}

/// Whether parameter `name` of a `kind` node is the key dropdown that is shown grouped.
pub fn is_key_row(kind: NodeKind, name: &str) -> bool {
    kind == NodeKind::MetadataSplit && name == "measure"
}

/// Dropdown row of the stored `measure` index.
pub fn position_of(stored: usize) -> Option<usize> {
    let m = Measure::from_index(stored)?;
    entries().iter().position(|e| *e == Entry::Key(m))
}

/// Stored `measure` index of a dropdown row (`None` for a header or a row past the end).
pub fn stored_of(position: usize) -> Option<usize> {
    match entries().get(position)? {
        Entry::Key(m) => Some(*m as usize),
        Entry::Header(_) => None,
    }
}

/// The value the Controls row carries for a stored index (the dropdown row).
pub fn shown_value(stored: f32) -> f32 {
    if !stored.is_finite() || stored < 0.0 {
        return stored;
    }
    position_of(stored.round() as usize).map_or(stored, |p| p as f32)
}

/// The value to store for a dropdown row that was picked (`None`: a header, nothing to store).
pub fn stored_value(shown: f32) -> Option<f32> {
    if !shown.is_finite() || shown < 0.0 {
        return None;
    }
    stored_of(shown.round() as usize).map(|s| s as f32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_key_is_listed_once_and_none_falls_into_other() {
        let e = entries();
        for m in Measure::ALL {
            assert_eq!(e.iter().filter(|x| **x == Entry::Key(m)).count(), 1, "{m:?} must be in exactly one group");
        }
        assert!(!e.contains(&Entry::Header("Other")), "a key is missing from GROUPS");
        assert_eq!(e.iter().filter(|x| matches!(x, Entry::Key(_))).count(), Measure::ALL.len());
        assert_eq!(e.iter().filter(|x| matches!(x, Entry::Header(_))).count(), GROUPS.len());
        assert_eq!(e.len(), Measure::ALL.len() + GROUPS.len());
    }

    #[test]
    fn groups_come_in_the_documented_order_and_content_has_the_contract_order() {
        let titles: Vec<&str> = GROUPS.iter().map(|g| g.title).collect();
        assert_eq!(titles, ["Camera & lens", "Exposure", "Time", "Library", "File", "Technical", "Content"]);
        let content: Vec<&str> = GROUPS.last().unwrap().keys.iter().map(|m| m.label()).collect();
        assert_eq!(
            content,
            [
                "Brightness",
                "Saturation",
                "Hue (deg)",
                "Hue strength",
                "Contrast",
                "Highlights clipped (%)",
                "Shadows clipped (%)",
                "Warmth",
                "Sharpness",
                "Noise",
                "Colourfulness",
                "Persons",
                "Faces",
                "Sky (%)",
                "Subject brightness",
                "Closed eyes (faces)"
            ]
        );
    }

    #[test]
    fn the_groups_follow_capture_rs_display_order_for_the_old_keys() {
        // The old 28 keys keep the relative order of `Measure::DISPLAY_ORDER`.
        let mine: Vec<Measure> = entries().into_iter().filter_map(|e| if let Entry::Key(m) = e { Some(m) } else { None }).collect();
        let old: Vec<Measure> = mine.iter().copied().filter(|m| (*m as usize) < 28).collect();
        let theirs: Vec<Measure> = Measure::DISPLAY_ORDER.iter().copied().filter(|m| (*m as usize) < 28).collect();
        assert_eq!(old, theirs);
    }

    #[test]
    fn dropdown_position_and_stored_index_round_trip_for_all_keys() {
        let labels = dropdown_labels();
        for (stored, m) in Measure::ALL.iter().enumerate() {
            assert_eq!(*m as usize, stored, "ALL is in stored order");
            let pos = position_of(stored).expect("every key has a row");
            assert_eq!(stored_of(pos), Some(stored));
            assert_eq!(labels[pos], m.label());
            assert_eq!(stored_value(shown_value(stored as f32)), Some(stored as f32));
        }
    }

    #[test]
    fn headers_cannot_be_stored_and_are_marked() {
        let labels = dropdown_labels();
        for (i, l) in labels.iter().enumerate() {
            let header = crate::controls::is_header(l);
            assert_eq!(header, stored_of(i).is_none(), "row {i} {l:?}");
        }
        assert_eq!(crate::controls::header_title(&labels[0]), "Camera & lens");
        assert_eq!(stored_value(0.0), None, "the first row is a header");
        assert_eq!(stored_of(10_000), None);
        assert_eq!(position_of(10_000), None);
        assert_eq!(stored_value(f32::NAN), None);
        assert_eq!(stored_value(-1.0), None);
        // A stored index outside the keys is shown unchanged.
        assert_eq!(shown_value(10_000.0), 10_000.0);
    }

    #[test]
    fn only_the_filter_key_row_is_remapped() {
        assert!(is_key_row(NodeKind::MetadataSplit, "measure"));
        assert!(!is_key_row(NodeKind::MetadataSplit, "missing"));
        assert!(!is_key_row(NodeKind::Exposure, "measure"));
    }
}
