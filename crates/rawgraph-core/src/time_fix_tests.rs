//! Graph tests of the capture-time correction of Metadata nodes (`Graph::cap_at`): Timelapse order and
//! HDR grouping behind a Metadata node use the corrected times, and nothing changes without one.

use std::collections::HashMap;

use crate::metadata_edit::time_fix::{camera_name, CameraSync};
use crate::*;

const fn id(n: u64) -> ImageId {
    ImageId(n)
}

struct Lib {
    images: Vec<ImageId>,
    caps: HashMap<ImageId, CaptureInfo>,
}

impl Lib {
    /// (id, body serial, capture ms).
    fn new(entries: &[(u64, &str, i64)]) -> Lib {
        let images = entries.iter().map(|e| id(e.0)).collect();
        let caps = entries
            .iter()
            .map(|&(n, serial, t)| {
                let cap = CaptureInfo {
                    make: Some("Canon".into()),
                    model: Some("R5".into()),
                    body_serial: Some(serial.into()),
                    captured_unix_ms: Some(t),
                    ..CaptureInfo::default()
                };
                (id(n), cap)
            })
            .collect();
        Lib { images, caps }
    }

    fn with<R>(&self, f: impl FnOnce(&Catalog) -> R) -> R {
        let cap = |i: ImageId| self.caps.get(&i).cloned();
        f(&Catalog { images: &self.images, capture: &cap, memo: None })
    }

    fn members(&self, g: &Graph, node: NodeId) -> Vec<u64> {
        self.with(|c| g.members(node, 0, c)).iter().map(|i| i.0).collect()
    }

    fn sync(&self, image: u64, offset_ms: i64) -> CameraSync {
        let cap = &self.caps[&id(image)];
        CameraSync {
            camera: CameraId::of(cap).unwrap(),
            label: camera_name(cap),
            offset_ms,
            reference: None,
            reference_name: String::new(),
            actual: 0,
        }
    }
}

/// Source -> (Metadata when `fix` is given) -> `kind`.
fn graph_with(kind: NodeKind, fix: Option<TimeFix>) -> (Graph, NodeId, Option<NodeId>) {
    let mut g = Graph::new();
    let src = g.add_node(NodeKind::Source, [0.0, 0.0]);
    let end = g.add_node(kind, [400.0, 0.0]);
    let meta = fix.map(|fix| {
        let m = g.add_node(NodeKind::Metadata, [200.0, 0.0]);
        let edits = MetaEdits { time: fix, ..MetaEdits::default() };
        assert!(g.node_mut(m).unwrap().set_data(id(0), Some(NodeData::MetaEdits(edits))));
        g.connect(src, m, 0).unwrap();
        g.connect(m, end, 0).unwrap();
        m
    });
    if meta.is_none() {
        g.connect(src, end, 0).unwrap();
    }
    (g, end, meta)
}

#[test]
fn timelapse_order_uses_the_corrected_times() {
    // Camera A is right; camera B runs 5 s fast, so its frame 2 is really before frame 1.
    let lib = Lib::new(&[(1, "A", 1_000), (2, "B", 2_000)]);
    let (g, tl, _) = graph_with(NodeKind::Timelapse, None);
    assert_eq!(lib.members(&g, tl), vec![1, 2]);
    let mut fix = TimeFix::default();
    fix.set_camera(lib.sync(2, -5_000));
    let (g, tl, _) = graph_with(NodeKind::Timelapse, Some(fix));
    assert_eq!(lib.members(&g, tl), vec![2, 1]);
}

#[test]
fn a_general_offset_alone_keeps_the_order() {
    let lib = Lib::new(&[(1, "A", 1_000), (2, "B", 2_000)]);
    let fix = TimeFix { offset_ms: 3_600_000, ..TimeFix::default() };
    let (g, tl, _) = graph_with(NodeKind::Timelapse, Some(fix));
    assert_eq!(lib.members(&g, tl), vec![1, 2]);
}

#[test]
fn hdr_capture_time_groups_use_the_corrected_times() {
    // Two cameras shoot the same instant; B's clock is a minute ahead.
    let lib = Lib::new(&[(1, "A", 0), (2, "B", 60_000)]);
    let rule_capture_time = |g: &mut Graph, hdr: NodeId| g.node_mut(hdr).unwrap().set_param("group_by", id(0), 0.0);
    let (mut g, hdr, _) = graph_with(NodeKind::HdrMerge, None);
    rule_capture_time(&mut g, hdr);
    assert_eq!(lib.members(&g, hdr).len(), 2, "two groups without the correction");
    let mut fix = TimeFix::default();
    fix.set_camera(lib.sync(2, -60_000));
    let (mut g, hdr, _) = graph_with(NodeKind::HdrMerge, Some(fix));
    rule_capture_time(&mut g, hdr);
    assert_eq!(lib.members(&g, hdr).len(), 1, "one group with it");
}

#[test]
fn time_edit_for_an_export_carries_the_corrected_time() {
    let lib = Lib::new(&[(1, "A", 10_000)]);
    let (mut g, tl, _) = graph_with(NodeKind::Timelapse, Some(TimeFix { offset_ms: 5_000, ..TimeFix::default() }));
    let export = g.add_node(NodeKind::Export, [600.0, 0.0]);
    g.connect(tl, export, 0).unwrap();
    let e = lib.with(|c| g.time_edit_for(c, export, id(1))).unwrap();
    assert_eq!(e.get(&MetaKey::exif("DateTimeOriginal")), Some(&FieldEdit::Set("1970:01:01 00:00:15".into())));
    assert!(e.get(&MetaKey::exif("DateTimeDigitized")).is_some() && e.get(&MetaKey::exif("DateTime")).is_some());
    assert!(lib.with(|c| g.time_edit_for(c, tl, id(1))).is_none(), "not an Export");
    // Without a correction there is nothing to write.
    let (mut g, tl, _) = graph_with(NodeKind::Timelapse, None);
    let export = g.add_node(NodeKind::Export, [600.0, 0.0]);
    g.connect(tl, export, 0).unwrap();
    assert!(lib.with(|c| g.time_edit_for(c, export, id(1))).is_none());
}

#[test]
fn old_project_json_without_time_loads() {
    let e: MetaEdits = serde_json::from_str(r#"{"fields":[],"strip_all":true}"#).unwrap();
    assert!(e.time.is_noop() && e.strip_all);
    let json = serde_json::to_string(&MetaEdits::default()).unwrap();
    assert!(!json.contains("time"), "{json}");
}

#[test]
fn cap_at_without_a_metadata_node_is_the_catalog_value() {
    let lib = Lib::new(&[(1, "A", 1_000)]);
    let (g, tl, _) = graph_with(NodeKind::Timelapse, None);
    let got = lib.with(|c| g.cap_at(c, tl, id(1)));
    assert_eq!(got.as_ref(), lib.caps.get(&id(1)));
    // A Metadata node without a correction changes nothing either.
    let (g, tl, _) = graph_with(NodeKind::Timelapse, Some(TimeFix::default()));
    assert_eq!(lib.with(|c| g.cap_at(c, tl, id(1))).as_ref(), lib.caps.get(&id(1)));
}

#[test]
fn cap_at_corrects_behind_the_node_and_stacks_nodes_in_order() {
    let lib = Lib::new(&[(1, "A", 10_000)]);
    let (mut g, tl, meta) = graph_with(NodeKind::Timelapse, Some(TimeFix { offset_ms: 1_000, ..TimeFix::default() }));
    let meta = meta.unwrap();
    let t = |g: &Graph, node: NodeId| lib.with(|c| g.cap_at(c, node, id(1))).and_then(|c| c.captured_unix_ms);
    assert_eq!(t(&g, tl), Some(11_000));
    assert_eq!(lib.with(|c| g.time_before_after(c, meta, id(1))), (Some(10_000), Some(11_000)));
    // A second Metadata node between the first and the Timelapse adds its offset on top.
    let m2 = g.add_node(NodeKind::Metadata, [300.0, 0.0]);
    let edits = MetaEdits { time: TimeFix { offset_ms: 20_000, ..TimeFix::default() }, ..MetaEdits::default() };
    assert!(g.node_mut(m2).unwrap().set_data(id(0), Some(NodeData::MetaEdits(edits))));
    g.disconnect(tl, 0);
    g.connect(meta, m2, 0).unwrap();
    g.connect(m2, tl, 0).unwrap();
    assert_eq!(t(&g, tl), Some(31_000));
    assert_eq!(t(&g, meta), Some(11_000));
    // A bypassed Metadata node does not correct.
    g.node_mut(m2).unwrap().bypassed = true;
    assert_eq!(t(&g, tl), Some(11_000));
}
