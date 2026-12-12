//! The "Capture time" section of the Metadata node card (#130): general offset, fixed time and the offset of
//! each camera taken from a photo of a watch. The rules are pure (top of the file, tested); the Slint wiring
//! is below. The widgets are in `ui/meta_node.slint`. Every change is one undoable graph edit through
//! `meta_node::commit`, so it follows the node's All / Individual mode like every other edit.

use std::cell::RefCell;

use rawgraph_core::metadata_edit::time_fix::text::{format_datetime, format_offset, from_civil, parse_actual, parse_datetime, parse_offset};
use rawgraph_core::metadata_edit::time_fix::camera_name;
use rawgraph_core::{CameraId, CameraSync, CaptureInfo, ImageId, NodeId, TimeFix};
use slint::{ComponentHandle, ModelRc, VecModel};

use crate::app::App;
use crate::{MainWindow, MetaCamRow, MetaNodeState, Shared};

pub const NOTE: &str = "Applies to everything behind this node. Files are not changed.";

/// The Fixed time a switch to Fixed starts from when the selected image has no time.
const DEFAULT_FIXED: (i64, u32, u32) = (2000, 1, 1);

/// 0 = Offset, 1 = Fixed time.
pub fn mode_of(t: &TimeFix) -> i32 {
    i32::from(t.fixed.is_some())
}

/// Switches the mode. Fixed starts from `seed` (the selected image's time); Offset drops the fixed time and
/// keeps the offsets.
pub fn apply_mode(t: &mut TimeFix, mode: i32, seed: Option<i64>) {
    if mode == 1 {
        if t.fixed.is_none() {
            let (y, m, d) = DEFAULT_FIXED;
            t.fixed = seed.or_else(|| from_civil(y, m, d, 0, 0, 0));
        }
    } else {
        t.fixed = None;
    }
}

pub fn parse_offset_field(text: &str) -> Result<i64, String> {
    parse_offset(text).ok_or_else(|| format!("\"{}\" is not an offset. Use +0:05:12, -1 d 2:00:00 or 5 min 12 s", text.trim()))
}

pub fn parse_fixed_field(text: &str) -> Result<i64, String> {
    parse_datetime(text).ok_or_else(|| format!("\"{}\" is not a date and time. Use 2024-05-01 14:03:22", text.trim()))
}

/// "Canon EOS R5 (serial 123)": the camera with its serial when the file has one.
pub fn camera_label(cap: &CaptureInfo) -> String {
    let name = camera_name(cap);
    match cap.body_serial.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) if name.is_empty() => format!("serial {s}"),
        Some(s) => format!("{name} (serial {s})"),
        None => name,
    }
}

/// The sync of the camera of `cap` from the photo `image` (`file` its name) whose camera time is `camera_ms`
/// and on which the watch shows `actual_text`.
pub fn sync_for(cap: &CaptureInfo, image: ImageId, file: &str, camera_ms: Option<i64>, actual_text: &str) -> Result<CameraSync, String> {
    let camera = CameraId::of(cap).ok_or("This image names no camera, so its offset cannot be kept")?;
    let camera_ms = camera_ms.ok_or("This image has no capture time to compare with")?;
    let actual = parse_actual(actual_text, camera_ms).ok_or_else(|| format!("\"{}\" is not a time. Use 14:03:22 or 2024-05-01 14:03:22", actual_text.trim()))?;
    Ok(CameraSync { camera, label: camera_label(cap), offset_ms: actual - camera_ms, reference: Some(image), reference_name: file.to_owned(), actual })
}

/// Forgets the camera at list position `index`.
pub fn apply_remove(t: &mut TimeFix, index: usize) -> bool {
    match t.cameras.get(index).map(|c| c.camera.clone()) {
        Some(id) => t.remove_camera(&id),
        None => false,
    }
}

/// One line of the synced cameras list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CamLine {
    pub name: String,
    pub offset: String,
    pub reference: String,
    pub can_select: bool,
}

pub fn cam_lines(t: &TimeFix, in_project: impl Fn(ImageId) -> bool) -> Vec<CamLine> {
    t.cameras
        .iter()
        .map(|c| CamLine {
            name: c.label.clone(),
            offset: format_offset(c.offset_ms),
            reference: if c.reference_name.is_empty() { "no reference image".to_owned() } else { format!("from {}", c.reference_name) },
            can_select: c.reference.is_some_and(&in_project),
        })
        .collect()
}

// ------------------------------------------------------------------------------ the wiring

thread_local! {
    /// The last problem (a text that did not parse), shown under the section until the next change.
    static NOTE_TEXT: RefCell<String> = const { RefCell::new(String::new()) };
}

fn set_note(text: impl Into<String>) {
    NOTE_TEXT.with(|n| *n.borrow_mut() = text.into());
}

/// The camera time of `image` at the input of the Metadata node `node` (before its own correction).
fn camera_ms(app: &App, node: NodeId, image: ImageId, own: Option<i64>) -> Option<i64> {
    let g = app.graph()?;
    app.with_catalog(|c| g.time_before_after(c, node, image).0).flatten().or(own)
}

/// Pushes the section of the selected Metadata node `node`.
pub fn refresh(ui: &MainWindow, app: &App, node: NodeId, image: Option<ImageId>, t: &TimeFix) {
    let s = ui.global::<MetaNodeState>();
    s.set_time_mode(mode_of(t));
    s.set_time_offset(format_offset(t.offset_ms).into());
    s.set_time_fixed(t.fixed.map(format_datetime).unwrap_or_default().into());
    let entry = image.and_then(|i| app.project.as_ref()?.image(i));
    let (camera, time) = match entry {
        Some(e) => {
            let label = camera_label(&e.capture);
            let ms = camera_ms(app, node, e.id, e.capture.captured_unix_ms);
            let mut line = ms.map_or_else(|| "no capture time".to_owned(), |m| format!("camera time {}", format_datetime(m)));
            if let Some(sync) = CameraId::of(&e.capture).and_then(|id| t.cameras.iter().find(|c| c.camera == id)) {
                line.push_str(&format!(", synced {}", format_offset(sync.offset_ms)));
            }
            (if label.is_empty() { "Camera unknown".to_owned() } else { label }, line)
        }
        None => (String::new(), String::new()),
    };
    s.set_time_camera(camera.into());
    s.set_time_camera_time(time.into());
    let lines: Vec<MetaCamRow> = cam_lines(t, |i| app.project.as_ref().is_some_and(|p| p.image(i).is_some()))
        .into_iter()
        .map(|l| MetaCamRow { name: l.name.into(), offset: l.offset.into(), reference: l.reference.into(), can_select: l.can_select })
        .collect();
    s.set_cameras(ModelRc::new(VecModel::from(lines)));
    s.set_time_note(NOTE.into());
    s.set_time_status(NOTE_TEXT.with(|n| n.borrow().clone()).into());
}

pub fn wire(ui: &MainWindow, ctx: &Shared) {
    let s = ui.global::<MetaNodeState>();
    macro_rules! on {
        ($setter:ident, |$c:ident, $ui:ident $(, $a:ident)*| $body:block) => {{
            let (ctx, weak) = (ctx.clone(), ui.as_weak());
            s.$setter(move |$($a),*| {
                let (Some($ui), Ok(mut guard)) = (weak.upgrade(), ctx.try_borrow_mut()) else { return };
                let $c = &mut *guard;
                set_note("");
                $body
            });
        }};
    }
    on!(on_set_time_mode, |c, ui, mode| {
        let seed = c.app.node.zip(c.app.image).and_then(|(n, i)| camera_ms(&c.app, n, i, None));
        crate::meta_node::commit(&ui, c, |e| apply_mode(&mut e.time, mode, seed));
    });
    on!(on_set_time_offset, |c, ui, text| {
        match parse_offset_field(&text) {
            Ok(ms) => crate::meta_node::commit(&ui, c, |e| e.time.offset_ms = ms),
            Err(msg) => {
                set_note(msg);
                crate::meta_node::refresh(&ui, &c.app);
            }
        }
    });
    on!(on_set_time_fixed, |c, ui, text| {
        match parse_fixed_field(&text) {
            Ok(ms) => crate::meta_node::commit(&ui, c, |e| e.time.fixed = Some(ms)),
            Err(msg) => {
                set_note(msg);
                crate::meta_node::refresh(&ui, &c.app);
            }
        }
    });
    on!(on_sync_camera, |c, ui, text| {
        let picked = c.app.node.zip(c.app.image).and_then(|(n, i)| Some((n, i, c.app.project.as_ref()?.image(i)?)));
        let Some((node, image, e)) = picked else {
            set_note("Select the photo of the watch first");
            return crate::meta_node::refresh(&ui, &c.app);
        };
        let ms = camera_ms(&c.app, node, image, e.capture.captured_unix_ms);
        match sync_for(&e.capture, image, &e.file_name(), ms, &text) {
            Ok(sync) => crate::meta_node::commit(&ui, c, |e| e.time.set_camera(sync)),
            Err(msg) => {
                set_note(msg);
                crate::meta_node::refresh(&ui, &c.app);
            }
        }
    });
    on!(on_remove_camera, |c, ui, i| {
        let index = i.max(0) as usize;
        crate::meta_node::commit(&ui, c, |e| {
            apply_remove(&mut e.time, index);
        });
    });
    on!(on_select_reference, |c, ui, i| {
        let target = c.app.node.zip(c.app.image).and_then(|(n, img)| {
            let g = c.app.graph()?;
            let edits = crate::meta_node::edits_of(g.node(n)?, img);
            edits.time.cameras.get(i.max(0) as usize)?.reference
        });
        let Some(id) = target else { return };
        match c.rows.iter().position(|r| *r == id) {
            Some(row) => crate::select_row(&ui, c, row),
            None => {
                set_note("That image is not in the gallery of this node");
                crate::meta_node::refresh(&ui, &c.app);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cap(serial: Option<&str>) -> CaptureInfo {
        CaptureInfo { make: Some("Canon".into()), model: Some("EOS R5".into()), body_serial: serial.map(str::to_owned), ..CaptureInfo::default() }
    }

    fn at(h: u32, m: u32, s: u32) -> i64 {
        from_civil(2024, 5, 1, h, m, s).unwrap()
    }

    #[test]
    fn sync_stores_actual_minus_camera_for_the_camera_of_the_photo() {
        let sync = sync_for(&cap(Some("123")), ImageId(7), "WATCH.CR3", Some(at(13, 58, 10)), "14:03:22").unwrap();
        assert_eq!(sync.offset_ms, 312_000);
        assert_eq!((sync.reference, sync.reference_name.as_str(), sync.actual), (Some(ImageId(7)), "WATCH.CR3", at(14, 3, 22)));
        assert_eq!(sync.label, "Canon EOS R5 (serial 123)");
        let full = sync_for(&cap(None), ImageId(7), "W", Some(at(13, 58, 10)), "2024-05-01 13:00:00").unwrap();
        assert_eq!(full.offset_ms, -3_490_000);
        assert_eq!(full.label, "Canon EOS R5");
    }

    #[test]
    fn sync_refuses_what_it_cannot_use() {
        let c = cap(Some("1"));
        assert!(sync_for(&c, ImageId(1), "A", None, "14:00:00").unwrap_err().contains("no capture time"));
        assert!(sync_for(&c, ImageId(1), "A", Some(0), "later").unwrap_err().contains("not a time"));
        assert!(sync_for(&CaptureInfo::default(), ImageId(1), "A", Some(0), "14:00:00").unwrap_err().contains("names no camera"));
    }

    #[test]
    fn a_second_sync_replaces_the_camera_and_remove_forgets_it() {
        let mut t = TimeFix::default();
        let c = cap(Some("123"));
        t.set_camera(sync_for(&c, ImageId(1), "A", Some(0), "0:00:05").unwrap());
        t.set_camera(sync_for(&c, ImageId(2), "B", Some(0), "0:00:09").unwrap());
        assert_eq!(t.cameras.len(), 1);
        let lines = cam_lines(&t, |i| i == ImageId(2));
        assert_eq!(lines, vec![CamLine { name: "Canon EOS R5 (serial 123)".into(), offset: "+0:00:09".into(), reference: "from B".into(), can_select: true }]);
        assert!(!apply_remove(&mut t, 3));
        assert!(apply_remove(&mut t, 0));
        assert!(t.is_noop());
    }

    #[test]
    fn mode_switch_keeps_offsets_and_seeds_the_fixed_time() {
        let mut t = TimeFix { offset_ms: 5000, ..TimeFix::default() };
        assert_eq!(mode_of(&t), 0);
        apply_mode(&mut t, 1, Some(at(10, 0, 0)));
        assert_eq!((mode_of(&t), t.fixed), (1, Some(at(10, 0, 0))));
        apply_mode(&mut t, 1, Some(0));
        assert_eq!(t.fixed, Some(at(10, 0, 0)), "switching again keeps the value");
        apply_mode(&mut t, 0, None);
        assert_eq!((mode_of(&t), t.offset_ms), (0, 5000));
        apply_mode(&mut t, 1, None);
        assert_eq!(t.fixed, from_civil(2000, 1, 1, 0, 0, 0));
    }

    #[test]
    fn field_parsers_explain_themselves() {
        assert_eq!(parse_offset_field("+0:05:12"), Ok(312_000));
        assert!(parse_offset_field("soon").unwrap_err().contains("is not an offset"));
        assert_eq!(parse_fixed_field("2024-05-01 10:00:00"), Ok(at(10, 0, 0)));
        assert!(parse_fixed_field("10:00:00").is_err());
    }
}
