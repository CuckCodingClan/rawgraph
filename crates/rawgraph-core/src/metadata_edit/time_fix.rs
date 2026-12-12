//! Capture-time correction of a Metadata node: a general offset, a fixed time, and an offset per
//! camera (from a photo of a watch taken with each camera). Pure data, no I/O. Times are
//! camera-local Unix ms like [`CaptureInfo::captured_unix_ms`].

use serde::{Deserialize, Serialize};

use crate::capture::CaptureInfo;
use crate::graph::ImageId;

pub mod text;

/// Cameras a node remembers at most.
pub const MAX_SYNCED_CAMERAS: usize = 256;

/// Identity of a camera body: its serial number when the file has one, else make and model.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct CameraId(pub String);

impl CameraId {
    /// The camera of a capture; `None` when the file names neither a serial nor a make / model.
    pub fn of(cap: &CaptureInfo) -> Option<CameraId> {
        let serial = cap.body_serial.as_deref().map(str::trim).filter(|s| !s.is_empty());
        if let Some(s) = serial {
            return Some(CameraId(format!("serial:{s}")));
        }
        let name = camera_name(cap);
        (!name.is_empty()).then(|| CameraId(format!("model:{}", name.to_lowercase())))
    }
}

/// `Canon EOS R5` (the model alone when it already starts with the make), empty when unknown.
pub fn camera_name(cap: &CaptureInfo) -> String {
    let make = cap.make.as_deref().map(str::trim).unwrap_or_default();
    let model = cap.model.as_deref().map(str::trim).unwrap_or_default();
    if model.is_empty() || model.to_lowercase().starts_with(&make.to_lowercase()) {
        if model.is_empty() { make.to_owned() } else { model.to_owned() }
    } else {
        format!("{make} {model}")
    }
}

/// The offset of one camera and where it came from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CameraSync {
    pub camera: CameraId,
    /// Shown name of the camera (with its serial when known).
    pub label: String,
    /// Added to the camera's capture times (actual minus camera time of the reference photo).
    pub offset_ms: i64,
    /// The photo of the watch the offset was taken from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference: Option<ImageId>,
    /// File name of that photo, kept for display when the image is not in the project any more.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reference_name: String,
    /// The time the watch showed.
    pub actual: i64,
}

/// The capture-time correction of a Metadata node.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TimeFix {
    /// Added to every image whose camera has no [`CameraSync`].
    #[serde(skip_serializing_if = "is_zero")]
    pub offset_ms: i64,
    /// Fixed mode: this time replaces the capture time of every image.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fixed: Option<i64>,
    /// Per camera offsets; they replace the general offset for that camera.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub cameras: Vec<CameraSync>,
}

fn is_zero(v: &i64) -> bool {
    *v == 0
}

impl TimeFix {
    /// True if nothing is corrected.
    pub fn is_noop(&self) -> bool {
        self.offset_ms == 0 && self.fixed.is_none() && self.cameras.is_empty()
    }

    /// The offset that applies to a camera: its own sync, else the general offset.
    pub fn offset_for(&self, cap: &CaptureInfo) -> i64 {
        let id = CameraId::of(cap);
        id.and_then(|id| self.cameras.iter().find(|c| c.camera == id)).map_or(self.offset_ms, |c| c.offset_ms)
    }

    /// The corrected capture time of `cap`. Fixed wins, then the camera's sync, then the general
    /// offset. `None` when the capture has no time and no fixed time is set.
    pub fn apply(&self, cap: &CaptureInfo) -> Option<i64> {
        if let Some(f) = self.fixed {
            return Some(f);
        }
        let t = cap.captured_unix_ms?;
        Some(t.saturating_add(self.offset_for(cap)))
    }

    /// Stores the offset of `camera` (replaces an earlier sync of the same camera).
    pub fn set_camera(&mut self, sync: CameraSync) {
        match self.cameras.iter_mut().find(|c| c.camera == sync.camera) {
            Some(slot) => *slot = sync,
            None => self.cameras.push(sync),
        }
    }

    /// Forgets the sync of `camera`; false if there was none.
    pub fn remove_camera(&mut self, camera: &CameraId) -> bool {
        let before = self.cameras.len();
        self.cameras.retain(|c| &c.camera != camera);
        self.cameras.len() != before
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.cameras.len() > MAX_SYNCED_CAMERAS {
            return Err(format!("{} synced cameras exceed the limit of {MAX_SYNCED_CAMERAS}", self.cameras.len()));
        }
        let limit = text::MAX_OFFSET_MS;
        if self.offset_ms.abs() > limit || self.cameras.iter().any(|c| c.offset_ms.abs() > limit) {
            return Err("a capture-time offset is larger than 100 years".to_owned());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cap(serial: Option<&str>, model: &str, t: Option<i64>) -> CaptureInfo {
        CaptureInfo {
            make: Some("Canon".into()),
            model: Some(model.into()),
            body_serial: serial.map(str::to_owned),
            captured_unix_ms: t,
            ..CaptureInfo::default()
        }
    }

    fn sync(c: &CaptureInfo, offset_ms: i64) -> CameraSync {
        CameraSync { camera: CameraId::of(c).unwrap(), label: camera_name(c), offset_ms, reference: None, reference_name: String::new(), actual: 0 }
    }

    #[test]
    fn camera_identity_prefers_the_serial() {
        let a = cap(Some("111"), "EOS R5", None);
        let b = cap(Some("222"), "EOS R5", None);
        let c = cap(None, "EOS R5", None);
        let d = cap(None, "eos r5", None);
        assert_ne!(CameraId::of(&a), CameraId::of(&b));
        assert_eq!(CameraId::of(&c), CameraId::of(&d));
        assert_ne!(CameraId::of(&a), CameraId::of(&c));
        assert_eq!(CameraId::of(&CaptureInfo::default()), None);
        assert_eq!(camera_name(&a), "Canon EOS R5");
        assert_eq!(camera_name(&cap(None, "Canon EOS R5", None)), "Canon EOS R5");
    }

    #[test]
    fn precedence_fixed_then_camera_then_general() {
        let a = cap(Some("111"), "EOS R5", Some(10_000));
        let b = cap(Some("222"), "EOS R5", Some(10_000));
        let mut fix = TimeFix { offset_ms: 1000, ..TimeFix::default() };
        assert_eq!(fix.apply(&a), Some(11_000));
        fix.set_camera(sync(&a, 5000));
        assert_eq!(fix.apply(&a), Some(15_000), "the camera offset replaces the general one");
        assert_eq!(fix.apply(&b), Some(11_000));
        fix.fixed = Some(42);
        assert_eq!(fix.apply(&a), Some(42));
        assert_eq!(fix.apply(&cap(None, "X", None)), Some(42), "a fixed time also dates untimed images");
    }

    #[test]
    fn untimed_images_stay_untimed_without_a_fixed_time() {
        let fix = TimeFix { offset_ms: 1000, ..TimeFix::default() };
        assert_eq!(fix.apply(&cap(None, "X", None)), None);
        assert!(TimeFix::default().is_noop());
        assert!(!fix.is_noop());
    }

    #[test]
    fn set_camera_replaces_and_remove_forgets() {
        let a = cap(Some("111"), "EOS R5", Some(0));
        let mut fix = TimeFix::default();
        fix.set_camera(sync(&a, 1));
        fix.set_camera(sync(&a, 2));
        assert_eq!(fix.cameras.len(), 1);
        assert_eq!(fix.offset_for(&a), 2);
        assert!(fix.remove_camera(&CameraId::of(&a).unwrap()));
        assert!(!fix.remove_camera(&CameraId::of(&a).unwrap()));
        assert!(fix.is_noop());
    }

    #[test]
    fn serde_skips_defaults_and_old_json_loads() {
        assert_eq!(serde_json::to_string(&TimeFix::default()).unwrap(), "{}");
        let a = cap(Some("111"), "EOS R5", Some(0));
        let mut fix = TimeFix { offset_ms: -5, fixed: Some(7), ..TimeFix::default() };
        fix.set_camera(CameraSync { reference: Some(ImageId(3)), reference_name: "A.CR3".into(), actual: 9, ..sync(&a, 4) });
        let back: TimeFix = serde_json::from_str(&serde_json::to_string(&fix).unwrap()).unwrap();
        assert_eq!(back, fix);
        assert!(fix.validate().is_ok());
        fix.offset_ms = text::MAX_OFFSET_MS + 1;
        assert!(fix.validate().is_err());
    }
}
