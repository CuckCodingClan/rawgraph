//! Pure rules of the Controls column: which parameters a node shows in its current state, how
//! values are written and read, and the type-ahead logic of the choice dropdown. No Slint types
//! in here. Ported from `rawgraph-app/src/inspector.rs` and `dropdown.rs`.

use rawgraph_core::graph::ParamSpec;
use rawgraph_core::{Measure, NodeKind};

/// The egui editors show at most this many decimals and drop trailing zeros.
const MAX_DECIMALS: usize = 3;

/// Whether parameter `name` of a `kind` node is left out of the Controls in the node's current
/// state. `choice(other)` reads the current index of another Choice parameter.
pub fn hidden(kind: NodeKind, name: &str, choice: &dyn Fn(&str) -> usize) -> bool {
    match kind {
        NodeKind::NormalMap => {
            let model = choice("source") == 0;
            (model && matches!(name, "strength" | "smoothing" | "flip_y")) || (!model && name == "detail")
        }
        // The Keyword measure has no numeric range; the numeric measures have no keyword test.
        NodeKind::MetadataFilter | NodeKind::MetadataSplit => {
            let keyword = choice("measure") == Measure::Keyword as usize;
            (keyword && matches!(name, "min" | "max" | "missing")) || (!keyword && name == "keyword_op")
        }
        NodeKind::Generator => generator_hidden(name, choice),
        // Only the Motion kernel has a direction.
        NodeKind::Blur => name == "angle" && choice("kernel") != 3,
        // The tabs of the curves editor choose the channel.
        NodeKind::PointCurve => name == "channel",
        _ => false,
    }
}

fn generator_hidden(name: &str, choice: &dyn Fn(&str) -> usize) -> bool {
    let ty = choice("type");
    if name.starts_with("solid_") {
        // One colour picker (on the `solid_r` row) edits all three components.
        return ty != 3 || matches!(name, "solid_g" | "solid_b");
    }
    // The start/end colours and the ramp stops are edited in the gradient editor, not as sliders.
    if name.starts_with("start_") || name.starts_with("end_") || (name.starts_with("ramp_") && !matches!(name, "ramp_interpolation" | "ramp_smoothness" | "ramp_dither")) {
        return true;
    }
    (ty != 0 && (name.starts_with("gradient_") || name.starts_with("ramp_")))
        || (ty != 1 && name == "seed")
        || (ty != 2 && matches!(name, "cell_size" | "invert"))
        || (ty != 4 && name == "chart")
        || (ty == 0 && choice("gradient_style") != 1 && matches!(name, "gradient_scale_y" | "gradient_frame_axes"))
        || (name == "ramp_smoothness" && choice("ramp_interpolation") != 1)
}

/// Whether the All | Individual switch is shown: not inside a group (a group is all or
/// individual as a whole), and not for a Source, Merge or Live Capture, whose settings are
/// collection-level.
pub fn mode_switch_shown(kind: NodeKind, in_group: bool) -> bool {
    !in_group && !matches!(kind, NodeKind::Source | NodeKind::Merge | NodeKind::LiveCapture | NodeKind::VirtualWebcam)
}

/// The line under the mode switch while a node is Individual; empty in All mode.
pub fn mode_note(individual: bool, has_own: bool, adjusted: usize) -> String {
    if !individual {
        return String::new();
    }
    let n = format!("{adjusted} image{} adjusted", if adjusted == 1 { "" } else { "s" });
    if has_own { format!("Own values · {n}") } else { format!("Inherits All · {n}") }
}

/// Stored value → shown value. The Filter radius is stored in per-mille and shown in per cent.
pub fn display_scale(kind: NodeKind, name: &str) -> f32 {
    if kind == NodeKind::Blur && name == "radius" { 0.1 } else { 1.0 }
}

/// Angles that go all the way round get a dial (Generator gradient angle, Blur motion direction).
pub fn is_angle(kind: NodeKind, name: &str) -> bool {
    matches!((kind, name), (NodeKind::Generator, "gradient_angle") | (NodeKind::Blur, "angle"))
}

/// Whether the Controls show the specialised editor of `kind` (curves, gradient ramp) in the
/// section of the node. The Generator's gradient editor only shows for type Gradient.
pub fn has_editor(kind: NodeKind, generator_type: usize) -> bool {
    kind == NodeKind::PointCurve || (kind == NodeKind::Generator && generator_type == 0)
}

/// Line-1 label: name and unit, like the egui editors.
pub fn label(kind: NodeKind, spec: &ParamSpec) -> String {
    if kind == NodeKind::Generator && spec.name == "solid_r" {
        "Colour".to_owned()
    } else if kind == NodeKind::Blur && spec.name == "radius" {
        "Radius (% of long edge)".to_owned()
    } else if spec.unit.is_empty() {
        spec.label.to_owned()
    } else {
        format!("{} ({})", spec.label, spec.unit)
    }
}

/// Up to three decimals, trailing zeros dropped (`0.5`, `12`, `-1.25`).
pub fn format_value(v: f32) -> String {
    let s = format!("{v:.MAX_DECIMALS$}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s.is_empty() || s == "-" || s == "-0" { "0".to_owned() } else { s.to_owned() }
}

/// What the user typed into the value field, as a shown value. `,` counts as the decimal point.
pub fn parse_value(text: &str) -> Option<f32> {
    let t = text.trim().replace(',', ".");
    t.parse::<f32>().ok().filter(|v| v.is_finite())
}

/// Kinds with a section of their own instead of (only) parameter rows: the Source's folder card,
/// the Live Capture panel and the Group's sections.
impl crate::app::App {
    /// Parameter names of the rows the Controls show now, to compare before and after an
    /// edit with [`row_set_changed`].
    pub fn row_signature(&self) -> Vec<&'static str> {
        self.params().into_iter().map(|p| p.name).collect()
    }
}

/// Whether an edit changed which rows the Controls list shows (a Choice such as Blur kernel or
/// Generator type hides or shows other parameters). Then the whole model must be rebuilt: the
/// row index the widgets send back would otherwise address a different parameter.
pub fn row_set_changed<T: PartialEq>(before: &[T], after: &[T]) -> bool {
    before != after
}

#[derive(Debug, PartialEq, Eq)]
pub enum RowEdit { Rebuild, Update }

/// What a stored Controls edit does to the model. The value is already stored, so the render and
/// thumbnails follow in every case; a row that is gone from the new list (index outside it) can
/// only be handled by a rebuild.
pub fn row_edit_action(set_changed: bool, row_returned: bool) -> RowEdit {
    if set_changed || !row_returned { RowEdit::Rebuild } else { RowEdit::Update }
}

/// What the Controls panel does about a gesture (slider/dial/picker drag) whose widget was
/// destroyed by a model replacement: the release never arrives, so Live Save, undo commits and
/// thumbnail refreshes would stay paused. `down` mirrors the Controls' own `gesture(bool)`;
/// `replaced` is set when a Controls model was rebuilt.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GestureGuard {
    down: bool,
    replaced: bool,
}

impl GestureGuard {
    /// The widget reported a drag start (`true`) or end (`false`).
    pub fn gesture(&mut self, down: bool) {
        self.down = down;
        // A drag that starts now is on the new model: a rebuild before it does not matter.
        self.replaced = false;
    }

    /// A Controls model was replaced.
    pub fn model_replaced(&mut self) {
        self.replaced = true;
    }

    /// Called from the timer: `true` once when a drag was orphaned and the gesture must end.
    pub fn take_orphaned(&mut self) -> bool {
        let orphaned = self.down && self.replaced;
        if orphaned {
            self.down = false;
        }
        self.replaced = false;
        orphaned
    }
}

/// The drag state of the two widget families that report `gesture(bool)`: the Controls (their
/// models are rebuilt by `refresh_params`/`refresh_group`, which destroys the widget under the
/// pointer) and the editors (curve, gradient, colour pickers: their widgets survive a refresh). A
/// rebuild of the Controls models must only end a Controls drag, never an editor drag.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Gestures {
    controls: GestureGuard,
    editor_down: bool,
    editor_orphaned: bool,
}

impl Gestures {
    pub fn controls_gesture(&mut self, down: bool) {
        self.controls.gesture(down);
    }

    pub fn editor_gesture(&mut self, down: bool) {
        self.editor_down = down;
        self.editor_orphaned = false;
    }

    /// The editors now show another node (or none): a drag on the old editor cannot end normally.
    pub fn editor_target_changed(&mut self) {
        if self.editor_down {
            self.editor_down = false;
            self.editor_orphaned = true;
        }
    }

    /// A Controls model (params or group rows) was rebuilt.
    pub fn controls_replaced(&mut self) {
        self.controls.model_replaced();
    }

    /// Some drag is on (what keeps Live Save and thumbnail refreshes paused).
    pub fn any_down(&self) -> bool {
        self.controls.down || self.editor_down
    }

    /// Timer: `true` once when a Controls drag was orphaned by a rebuild.
    pub fn take_orphaned_controls(&mut self) -> bool {
        let editor = std::mem::take(&mut self.editor_orphaned);
        self.controls.take_orphaned() || editor
    }
}

#[cfg(test)]
pub fn has_own_section(kind: NodeKind) -> bool {
    matches!(kind, NodeKind::Source | NodeKind::LiveCapture | NodeKind::Group)
}

/// The line the Controls show for kinds that have nothing to adjust or whose egui editor is not
/// ported yet, so the panel is never empty or silently incomplete. `None`: the rows are the story.
pub fn note(kind: NodeKind) -> Option<&'static str> {
    Some(match kind {
        NodeKind::Output => "Nothing to adjust: this node shows the final result.",
        NodeKind::DepthMap => "Depth comes from the configured local worker. This node has no settings.",
        NodeKind::Transform => "Crop handles in the viewer are not yet in Slint. Use the sliders.",
        NodeKind::Draw => "The brush tool is not yet in Slint. Width and height set the mask size.",
        NodeKind::Export => "Destination folder and file name are not yet in Slint.",
        NodeKind::MetadataFilter => "The keyword text is not yet editable in Slint.",
        NodeKind::MetadataSplit => "The named ranges are not yet editable in Slint.",
        NodeKind::Layer => "Adding and removing layers is not yet in Slint.",
        NodeKind::Lut => "The LUT file picker is not yet in Slint.",
        _ => return None,
    })
}

/// The count line of the Source folder card.
pub fn source_count_text(folder_set: bool, legacy: bool, count: usize) -> String {
    if !folder_set {
        return if legacy { "All project images (legacy)".to_owned() } else { "No folder selected".to_owned() };
    }
    format!("{count} image{}", if count == 1 { "" } else { "s" })
}

// ---- dropdown type-ahead ----

/// A label matches when it contains the query, ignoring case. The empty query matches all.
pub fn matches(label: &str, query: &str) -> bool {
    query.is_empty() || label.to_lowercase().contains(&query.to_lowercase())
}

/// First label that matches the query (`-1` if none).
pub fn first_match(labels: &[impl AsRef<str>], query: &str) -> i32 {
    labels.iter().position(|l| matches(l.as_ref(), query)).map_or(-1, |i| i as i32)
}

/// The matching label after (`dir` > 0) or before `active`, wrapping round. `active` may be -1.
/// Stays on `active` if nothing matches.
pub fn step(labels: &[impl AsRef<str>], active: i32, query: &str, dir: i32) -> i32 {
    let n = labels.len() as i32;
    if n == 0 {
        return -1;
    }
    for k in 1..=n {
        let i = if active < 0 { if dir > 0 { k - 1 } else { n - k } } else { (active + dir.signum() * k).rem_euclid(n) };
        if matches(labels[i as usize].as_ref(), query) {
            return i;
        }
    }
    active
}

/// What Enter picks: the highlighted label if it matches the query, else the top match (`-1` if none).
pub fn pick(labels: &[impl AsRef<str>], active: i32, query: &str) -> i32 {
    match usize::try_from(active).ok().and_then(|i| labels.get(i)) {
        Some(l) if matches(l.as_ref(), query) => active,
        _ => first_match(labels, query),
    }
}

/// Number of matching labels before `index`: the row of `index` in the filtered list.
pub fn visible_index(labels: &[impl AsRef<str>], index: i32, query: &str) -> i32 {
    labels.iter().take(index.max(0) as usize).filter(|l| matches(l.as_ref(), query)).count() as i32
}

/// The query after a key press: printable text is appended, Backspace removes the last character,
/// everything else (arrows, function keys, Tab, …) leaves it alone.
pub fn edit_query(query: &str, key: &str) -> String {
    let mut q = query.to_owned();
    if key == "\u{8}" {
        q.pop();
    } else if !key.is_empty() && key.chars().all(|c| !c.is_control() && !('\u{e000}'..='\u{f8ff}').contains(&c)) {
        q.push_str(key);
    }
    q
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with(pairs: &[(&'static str, usize)]) -> impl Fn(&str) -> usize {
        let m: Vec<_> = pairs.to_vec();
        move |n: &str| m.iter().find(|(k, _)| *k == n).map_or(0, |(_, v)| *v)
    }

    fn shown(kind: NodeKind, names: &[&'static str], c: &dyn Fn(&str) -> usize) -> Vec<&'static str> {
        names.iter().copied().filter(|n| !hidden(kind, n, c)).collect()
    }

    const GEN: &[&str] = &["type", "chart", "solid_r", "gradient_style", "gradient_angle", "gradient_scale", "gradient_scale_y", "gradient_frame_axes", "gradient_center_x", "gradient_reverse", "start_r", "end_b", "ramp_middle_color", "ramp_interpolation", "ramp_smoothness", "ramp_dither", "seed", "cell_size", "invert", "output"];

    #[test]
    fn generator_type_selects_its_parameters() {
        let gradient = shown(NodeKind::Generator, GEN, &with(&[("type", 0)]));
        assert_eq!(gradient, ["type", "gradient_style", "gradient_angle", "gradient_scale", "gradient_center_x", "gradient_reverse", "ramp_interpolation", "ramp_dither", "output"]);
        assert_eq!(shown(NodeKind::Generator, GEN, &with(&[("type", 1)])), ["type", "seed", "output"]);
        assert_eq!(shown(NodeKind::Generator, GEN, &with(&[("type", 2)])), ["type", "cell_size", "invert", "output"]);
        assert_eq!(shown(NodeKind::Generator, GEN, &with(&[("type", 3)])), ["type", "solid_r", "output"]);
        assert_eq!(shown(NodeKind::Generator, GEN, &with(&[("type", 4)])), ["type", "chart", "output"]);
    }

    #[test]
    fn radial_gradient_shows_the_second_scale_and_smooth_ramp_its_smoothness() {
        let radial = shown(NodeKind::Generator, GEN, &with(&[("type", 0), ("gradient_style", 1)]));
        assert!(radial.contains(&"gradient_scale_y") && radial.contains(&"gradient_frame_axes"));
        let smooth = shown(NodeKind::Generator, GEN, &with(&[("type", 0), ("ramp_interpolation", 1)]));
        assert!(smooth.contains(&"ramp_smoothness"));
        assert!(!shown(NodeKind::Generator, GEN, &with(&[("type", 0)])).contains(&"ramp_smoothness"));
    }

    #[test]
    fn blur_direction_belongs_to_the_motion_kernel() {
        assert!(hidden(NodeKind::Blur, "angle", &with(&[("kernel", 0)])));
        assert!(!hidden(NodeKind::Blur, "angle", &with(&[("kernel", 3)])));
        assert!(!hidden(NodeKind::Blur, "radius", &with(&[("kernel", 0)])));
    }

    #[test]
    fn normal_map_model_and_height_modes_differ() {
        let model = with(&[("source", 0)]);
        assert!(hidden(NodeKind::NormalMap, "strength", &model) && !hidden(NodeKind::NormalMap, "detail", &model));
        let height = with(&[("source", 1)]);
        assert!(!hidden(NodeKind::NormalMap, "strength", &height) && hidden(NodeKind::NormalMap, "detail", &height));
    }

    #[test]
    fn metadata_keyword_measure_hides_the_numeric_range() {
        let keyword = with(&[("measure", Measure::Keyword as usize)]);
        assert!(hidden(NodeKind::MetadataFilter, "min", &keyword) && !hidden(NodeKind::MetadataFilter, "keyword_op", &keyword));
        let iso = with(&[("measure", Measure::Iso as usize)]);
        assert!(!hidden(NodeKind::MetadataSplit, "max", &iso) && hidden(NodeKind::MetadataSplit, "keyword_op", &iso));
    }

    #[test]
    fn curve_channel_is_left_to_the_curve_tabs_and_other_nodes_show_everything() {
        assert!(hidden(NodeKind::PointCurve, "channel", &with(&[])));
        assert!(!hidden(NodeKind::Exposure, "ev", &with(&[])));
    }

    #[test]
    fn dials_and_the_solid_colour_row() {
        assert!(is_angle(NodeKind::Blur, "angle") && is_angle(NodeKind::Generator, "gradient_angle"));
        assert!(!is_angle(NodeKind::Transform, "angle") && !is_angle(NodeKind::Blur, "radius"));
        assert!(has_editor(NodeKind::PointCurve, 0) && has_editor(NodeKind::Generator, 0) && !has_editor(NodeKind::Generator, 3));
        let solid = with(&[("type", 3)]);
        assert!(!hidden(NodeKind::Generator, "solid_r", &solid));
        assert!(hidden(NodeKind::Generator, "solid_g", &solid) && hidden(NodeKind::Generator, "solid_b", &solid));
        let spec = NodeKind::Generator.param_spec("solid_r").unwrap();
        assert_eq!(label(NodeKind::Generator, spec), "Colour");
    }

    #[test]
    fn mode_switch_is_absent_in_groups_source_and_merge() {
        assert!(mode_switch_shown(NodeKind::Exposure, false));
        assert!(!mode_switch_shown(NodeKind::Exposure, true));
        assert!(!mode_switch_shown(NodeKind::Source, false));
        assert!(!mode_switch_shown(NodeKind::Merge, false));
        assert!(!mode_switch_shown(NodeKind::LiveCapture, false));
        assert!(!mode_switch_shown(NodeKind::VirtualWebcam, false));
    }

    #[test]
    fn mode_notes_follow_the_egui_wording() {
        assert_eq!(mode_note(false, true, 3), "");
        assert_eq!(mode_note(true, false, 1), "Inherits All · 1 image adjusted");
        assert_eq!(mode_note(true, true, 2), "Own values · 2 images adjusted");
    }

    #[test]
    fn values_use_up_to_three_decimals() {
        assert_eq!(format_value(0.5), "0.5");
        assert_eq!(format_value(12.0), "12");
        assert_eq!(format_value(-1.2504), "-1.25");
        assert_eq!(format_value(-0.0001), "0");
        assert_eq!(format_value(0.3333), "0.333");
    }

    #[test]
    fn typed_values_accept_a_decimal_comma() {
        assert_eq!(parse_value(" 1,5 "), Some(1.5));
        assert_eq!(parse_value("-3"), Some(-3.0));
        assert_eq!(parse_value("abc"), None);
        assert_eq!(parse_value("inf"), None);
    }

    #[test]
    fn filter_radius_is_shown_in_percent_and_labelled_so() {
        assert!((display_scale(NodeKind::Blur, "radius") - 0.1).abs() < 1e-6);
        assert_eq!(display_scale(NodeKind::NoiseReduction, "radius"), 1.0);
        let spec = NodeKind::Blur.param_spec("radius").unwrap();
        assert_eq!(label(NodeKind::Blur, spec), "Radius (% of long edge)");
        let ev = NodeKind::Exposure.param_spec("ev").unwrap();
        assert_eq!(label(NodeKind::Exposure, ev), "Exposure (stops)");
    }

    #[test]
    fn every_node_kind_shows_rows_or_a_note() {
        let none = |_: &str| 0usize;
        for kind in NodeKind::ALL.into_iter().chain([NodeKind::Group]) {
            let rows = kind.params().iter().filter(|s| !hidden(kind, s.name, &none)).count();
            assert!(rows > 0 || note(kind).is_some() || has_own_section(kind) || has_editor(kind, 0), "{kind:?} would show an empty Controls panel");
            if let Some(n) = note(kind) {
                assert!(!n.is_empty());
            }
        }
        // Parameter-less kinds without a section of their own say why.
        assert!(note(NodeKind::Output).is_some() && note(NodeKind::DepthMap).is_some());
        assert!(note(NodeKind::Exposure).is_none());
    }

    #[test]
    fn source_card_count_line() {
        assert_eq!(source_count_text(true, false, 1), "1 image");
        assert_eq!(source_count_text(true, false, 0), "0 images");
        assert_eq!(source_count_text(false, false, 5), "No folder selected");
        assert_eq!(source_count_text(false, true, 5), "All project images (legacy)");
    }

    const ITEMS: [&str; 4] = ["Normal", "Multiply", "Muted", "Screen"];

    #[test]
    fn typing_filters_and_enter_picks_the_top_match() {
        assert_eq!(first_match(&ITEMS, "mu"), 1);
        assert_eq!(first_match(&ITEMS, "MUT"), 2);
        assert_eq!(first_match(&ITEMS, "zz"), -1);
        // Active row 0 does not match "mu": Enter takes the top match, not the stale highlight.
        assert_eq!(pick(&ITEMS, 0, "mu"), 1);
        assert_eq!(pick(&ITEMS, 2, "mu"), 2);
        assert_eq!(pick(&ITEMS, 0, ""), 0);
        assert_eq!(pick(&ITEMS, 0, "zz"), -1);
    }

    #[test]
    fn arrows_move_over_matches_and_wrap() {
        assert_eq!(step(&ITEMS, 1, "", 1), 2);
        assert_eq!(step(&ITEMS, 3, "", 1), 0);
        assert_eq!(step(&ITEMS, 0, "", -1), 3);
        assert_eq!(step(&ITEMS, 1, "mu", 1), 2);
        assert_eq!(step(&ITEMS, 2, "mu", 1), 1);
        assert_eq!(step(&ITEMS, 0, "zz", 1), 0);
    }

    #[test]
    fn reopening_then_down_then_enter_picks_the_item_below_the_current_one() {
        // The dropdown opens with the current item highlighted and an empty query.
        let current = 1;
        let active = step(&ITEMS, current, "", 1);
        assert_eq!(pick(&ITEMS, active, ""), 2);
    }

    #[test]
    fn filtered_rows_are_numbered_among_the_visible_ones() {
        assert_eq!(visible_index(&ITEMS, 2, "mu"), 1);
        assert_eq!(visible_index(&ITEMS, 3, ""), 3);
    }

    #[test]
    fn query_editing_takes_text_and_backspace_only() {
        assert_eq!(edit_query("m", "u"), "mu");
        assert_eq!(edit_query("mu", "\u{8}"), "m");
        assert_eq!(edit_query("mu", "\u{f700}"), "mu");
        assert_eq!(edit_query("mu", "\n"), "mu");
        assert_eq!(edit_query("", "\u{8}"), "");
    }

    #[test]
    fn row_set_changes_with_the_blur_kernel() {
        use rawgraph_core::NodeKind;
        let names = |motion: bool| -> Vec<&'static str> {
            ["radius", "kernel", "angle"].into_iter().filter(|n| !hidden(NodeKind::Blur, n, &|_| if motion { 3 } else { 0 })).collect()
        };
        assert!(row_set_changed(&names(false), &names(true)));
        assert!(!row_set_changed(&names(true), &names(true)));
    }

    #[test]
    fn a_stored_edit_without_a_returned_row_still_rebuilds() {
        assert_eq!(row_edit_action(false, true), RowEdit::Update);
        assert_eq!(row_edit_action(true, true), RowEdit::Rebuild);
        assert_eq!(row_edit_action(false, false), RowEdit::Rebuild, "index outside the new row list");
    }

    #[test]
    fn an_orphaned_drag_is_released_once() {
        let mut g = GestureGuard::default();
        assert!(!g.take_orphaned());
        g.gesture(true);
        assert!(!g.take_orphaned(), "a live drag on an intact model stays");
        g.model_replaced();
        assert!(g.take_orphaned());
        assert!(!g.take_orphaned(), "only once");
        // Replacement without a drag, and a drag that starts after the replacement.
        g.model_replaced();
        g.gesture(true);
        assert!(!g.take_orphaned());
        g.gesture(false);
        g.model_replaced();
        assert!(!g.take_orphaned());
    }

    #[test]
    fn a_controls_rebuild_does_not_end_an_editor_drag() {
        let mut g = Gestures::default();
        g.editor_gesture(true);
        g.controls_replaced();
        assert!(!g.take_orphaned_controls(), "a curve/gradient/picker drag survives a Controls rebuild");
        assert!(g.any_down());
        g.editor_gesture(false);
        g.controls_gesture(true);
        g.controls_replaced();
        assert!(g.take_orphaned_controls(), "a Controls drag whose widget was destroyed ends");
        assert!(!g.any_down());
        // A Controls drag orphaned while an editor drag is also on keeps the editor drag.
        g.editor_gesture(true);
        g.controls_gesture(true);
        g.controls_replaced();
        assert!(g.take_orphaned_controls());
        assert!(g.any_down());
    }

    #[test]
    fn an_editor_drag_ends_when_the_editor_target_changes() {
        let mut g = Gestures::default();
        g.editor_target_changed();
        assert!(!g.take_orphaned_controls(), "no drag, nothing to end");
        g.editor_gesture(true);
        g.editor_target_changed();
        assert!(!g.any_down());
        assert!(g.take_orphaned_controls(), "reported once");
        assert!(!g.take_orphaned_controls());
    }
}
