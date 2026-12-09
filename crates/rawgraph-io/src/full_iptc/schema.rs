// Existing inspector names are persisted Metadata-node keys. Use record:dataset for unknowns.
const APPLICATION: &[(u8, &str)] = &[
    (3, "Object type reference"), (4, "Object attribute reference"), (5, "Object name"),
    (7, "Edit status"), (8, "Editorial update"), (10, "Urgency"), (12, "Subject reference"),
    (15, "Category"), (20, "Supplemental category"), (22, "Fixture identifier"), (25, "Keywords"),
    (26, "Content location code"), (27, "Content location name"), (30, "Release date"),
    (35, "Release time"), (37, "Expiration date"), (38, "Expiration time"), (40, "Special instructions"),
    (42, "Action advised"), (45, "Reference service"), (47, "Reference date"), (50, "Reference number"),
    (55, "Date created"), (60, "Time created"), (62, "Digital creation date"), (63, "Digital creation time"),
    (65, "Originating program"), (70, "Program version"), (75, "Object cycle"), (80, "By-line"),
    (85, "By-line title"), (90, "City"), (92, "Sublocation"), (95, "State"), (100, "Country code"),
    (101, "Country"), (103, "Original transmission reference"), (105, "Headline"), (110, "Credit"),
    (115, "Source"), (116, "Copyright"), (118, "Contact"), (120, "Caption"), (122, "Writer/editor"),
    (130, "Image type"), (131, "Image orientation"), (135, "Language identifier"), (150, "Audio type"),
    (151, "Audio sampling rate"), (152, "Audio sampling resolution"), (153, "Audio duration"),
    (154, "Audio outcue"), (184, "Job identifier"), (185, "Master document identifier"),
    (186, "Short document identifier"), (187, "Unique document identifier"), (188, "Owner identifier"),
    (225, "Catalog sets"),
];

pub(super) fn name(record: u8, number: u8) -> Option<&'static str> {
    match (record, number) {
        (1, 0) | (2, 0) => Some(if record == 1 { "Envelope record version" } else { "Application record version" }),
        (1, 90) => Some("Coded character set"),
        (2, _) => APPLICATION.iter().find(|&&(id, _)| id == number).map(|&(_, name)| name),
        _ => None,
    }
}

pub(super) fn id(name: &str) -> Option<(u8, u8)> {
    if let Some((record, number)) = name.split_once(':') {
        return Some((record.parse().ok()?, number.parse().ok()?));
    }
    match name {
        "Envelope record version" => return Some((1, 0)),
        "Application record version" => return Some((2, 0)),
        "Iptc.Keywords" => return Some((2, 25)),
        _ => {}
    }
    APPLICATION.iter().find(|&&(_, label)| name.eq_ignore_ascii_case(label)).map(|&(n, _)| (2, n))
}

pub(super) fn is_text(record: u8, number: u8) -> bool {
    match record {
        1 => matches!(number, 5 | 20 | 30 | 40 | 50 | 60 | 70 | 80),
        2 => APPLICATION.iter().any(|&(id, _)| id == number),
        _ => false,
    }
}

pub(super) fn repeatable(record: u8, number: u8) -> bool {
    match record {
        1 => number == 30,
        2 => matches!(number, 4 | 12 | 20 | 25..=27 | 45 | 47 | 50 | 80 | 85 | 118 | 122 | 225),
        _ => false,
    }
}
