//! Pure rules of the Controls column: which parameters a node shows in its current state, how
//! values are written and read, and the type-ahead logic of the choice dropdown. No Slint types
//! in here.

use rawgraph_core::graph::ParamSpec;
use rawgraph_core::{layer_of_param, CaptureInfo, ImageId, LensProfile, Measure, Node, NodeKind};

/// The editors show at most this many decimals and drop trailing zeros.
const MAX_DECIMALS: usize = 3;

/// Whether parameter `name` of a `kind` node is left out of the Controls in the node's current
/// state. `choice(other)` reads the current index of another Choice parameter.
pub fn hidden(kind: NodeKind, name: &str, choice: &dyn Fn(&str) -> usize) -> bool {
    match kind {
        NodeKind::NormalMap => {
            let model = choice("source") == 0;
            (model && matches!(name, "strength" | "smoothing" | "flip_y")) || (!model && name == "detail")
        }
        // Only the Text keys have the contains / does not contain test; the ranges live in the node section.
        NodeKind::MetadataSplit => {
            let measure = Measure::from_index(choice("measure"));
            let text = measure.is_some_and(|m| m.kind() == rawgraph_core::KeyKind::Text);
            // "Measure on" only matters for the content keys that can be measured on the edited picture.
            let content = measure.is_some_and(rawgraph_core::edited_content::measures_on_edited);
            (name == "keyword_op" && !text) || (name == "measure_on" && !content)
        }
        NodeKind::Generator => generator_hidden(name, choice),
        // The sky model has one fixed input size.
        NodeKind::AiMask => name == "quality" && choice("target") == 2,
        // Only the Motion kernel has a direction.
        NodeKind::Blur => name == "angle" && choice("kernel") != 3,
        // The viewer's own switch (never set in a project); also hidden in group Controls.
        NodeKind::Transform => name == "show_all",
        // Manual: the four sliders; Auto (DNG): the same sliders on top of the file's profile;
        // Profile (lensfun): what to correct and how much.
        NodeKind::LensManual => {
            let profile = choice("mode") == rawgraph_core::LENS_MODE_PROFILE;
            if name.starts_with("lf_") { !profile } else { profile && name != "mode" }
        }
        // The tabs of the curves editor choose the channel.
        NodeKind::PointCurve => matches!(name, "channel" | "curve_mode") || (choice("curve_mode") == 0 && matches!(name, "shadows" | "darks" | "lights" | "highlights")),
        // Quality, WebP lossless, long edge / percent and the colour space follow the format and size.
        NodeKind::Export => crate::export_nodes::param_hidden(name, choice),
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
        || (ty != 1 && (name == "seed" || name == "noise_style" || name.starts_with("noise_")))
        || (ty == 1 && choice("noise_style") == 0 && name.starts_with("noise_") && name != "noise_style")
        || (ty == 1 && choice("noise_style") != 0 && name == "seed")
        || (ty != 2 && matches!(name, "cell_size" | "invert"))
        || (ty != 4 && name == "chart")
        || (ty == 0 && choice("gradient_style") != 1 && matches!(name, "gradient_scale_y" | "gradient_frame_axes"))
        || (name == "ramp_smoothness" && choice("ramp_interpolation") != 1)
}

/// Whether the All | Individual switch is shown: not inside a group (a group is all or
/// individual as a whole), and not for a Source, Merge or Live Capture, whose settings are
/// collection-level.
pub fn mode_switch_shown(kind: NodeKind, in_group: bool) -> bool {
    !in_group && !matches!(kind, NodeKind::Source | NodeKind::Timelapse | NodeKind::Merge | NodeKind::LiveCapture | NodeKind::VirtualWebcam)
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

/// Line-1 label: name and unit.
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
    format_decimals(v, MAX_DECIMALS)
}

/// Most decimals a value of `unit` shows: 0 for `K` (colour temperature), 2 for `%`, 1 for `px`, 3 for
/// everything else.
pub fn decimals_for(unit: &str) -> usize {
    match unit.trim() {
        "K" => 0,
        "%" => 2,
        "px" => 1,
        _ => MAX_DECIMALS,
    }
}

/// The value text of parameter `name` of a `kind` node: [`format_value_for`], except the White Balance
/// tints, which show at most one decimal.
pub fn format_param(kind: NodeKind, name: &str, v: f32, unit: &str) -> String {
    if kind == NodeKind::Develop && matches!(name, "tint" | "shift_tint") {
        return format_decimals(v, 1);
    }
    format_value_for(v, unit)
}

/// [`format_value`] with the decimals of the parameter's unit (`%` 2, `px` 1), trailing zeros dropped.
pub fn format_value_for(v: f32, unit: &str) -> String {
    format_decimals(v, decimals_for(unit))
}

fn format_decimals(v: f32, decimals: usize) -> String {
    let s = format!("{v:.decimals$}");
    let s = if s.contains('.') { s.trim_end_matches('0').trim_end_matches('.') } else { s.as_str() };
    if s.is_empty() || s == "-" || s == "-0" { "0".to_owned() } else { s.to_owned() }
}

/// Parameters edited with the endless jog wheel instead of a slider: the Export node's size values,
/// which have no natural maximum.
pub fn uses_jog(kind: NodeKind, name: &str) -> bool {
    kind == NodeKind::Export && matches!(name, "long_edge" | "short_edge" | "width" | "height" | "fit_width" | "fit_height" | "megapixels" | "percent")
}

/// What the user typed into the value field, as a shown value. `,` counts as the decimal point.
pub fn parse_value(text: &str) -> Option<f32> {
    let t = text.trim().replace(',', ".");
    t.parse::<f32>().ok().filter(|v| v.is_finite())
}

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

/// Kinds with a section of their own instead of (only) parameter rows: the Source's folder card,
/// the Live Capture panel, the Group's sections and the node sections of `source_controls/sections.rs`.
#[cfg(test)]
pub fn has_own_section(kind: NodeKind) -> bool {
    matches!(
        kind,
        NodeKind::Source | NodeKind::LiveCapture | NodeKind::Group | NodeKind::Layer | NodeKind::Lut | NodeKind::MetadataSplit | NodeKind::Draw | NodeKind::Exposure | NodeKind::Export | NodeKind::Timelapse | NodeKind::Metadata | NodeKind::SpotRemoval | NodeKind::Transform
    )
}

/// The line the Controls show for kinds that have nothing to adjust or whose editor is not
/// implemented yet, so the panel is never empty or silently incomplete. `None`: the rows are the story.
pub fn note(kind: NodeKind) -> Option<&'static str> {
    Some(match kind {
        NodeKind::Output => "Nothing to adjust: this node shows the final result.",
        NodeKind::DepthMap => "Depth comes from the configured local worker. This node has no settings.",
        NodeKind::Draw => "Paint in the viewer. Width and height set the size without an input; Paint chooses a mask, a colour layer or a displacement field.",
        _ => return None,
    })
}

/// Parameters a node section of `source_controls/sections.rs` shows itself, so the generic rows
/// leave them out: the Source's switch lives in its folder card, the Layer's rows in the layer
/// stack. (Group Controls keep the generic rows of a published node.)
pub fn section_param(kind: NodeKind, name: &str) -> bool {
    match kind {
        NodeKind::Source => name == "subfolders" || name == "order",
        NodeKind::Layer => name == "mode" || layer_of_param(name).is_some(),
        // The White Balance mode is the icon row of the node's card; Temperature and Tint stay rows.
        NodeKind::Develop => matches!(name, "wb" | "wb_relative"),
        // Crop / Rotate: the card shows orientation, flips, Rotate and the aspect; `show_all` is the
        // viewer's own. The four crop edges stay rows.
        NodeKind::Transform => !matches!(name, "left" | "top" | "right" | "bottom"),
        _ => false,
    }
}

// ---- White Balance icon row ----

/// The `wb` choice shown in each slot of the icon row, left to right: As shot, the presets in the order
/// of `WB_PRESETS`, Custom last (stored index 1 stays "Custom" for saved files).
pub const WB_SLOTS: [usize; 8] = [0, 2, 3, 4, 5, 6, 7, 1];

/// Slot of the icon row that shows `mode` (-1 for an index the row does not know).
pub fn wb_slot(mode: usize) -> i32 {
    WB_SLOTS.iter().position(|m| *m == mode).map_or(-1, |p| p as i32)
}

/// Tooltip of `mode`: "Daylight · 5500 K"; As shot and Custom say where their values come from.
pub fn wb_tip(mode: usize) -> String {
    match rawgraph_core::WB_PRESETS.get(mode) {
        Some(&(_, k, _)) if k > 0.0 => format!("{} \u{b7} {} K", rawgraph_core::WB_PRESETS[mode].0, format_value(k)),
        _ if mode == 0 => "As shot \u{b7} each image's own camera values".to_owned(),
        _ => "Custom \u{b7} your own temperature and tint".to_owned(),
    }
}

/// The tooltips in slot order.
pub fn wb_tips() -> Vec<String> {
    WB_SLOTS.iter().map(|m| wb_tip(*m)).collect()
}

/// What a Temperature or Tint edit (slider or typed value, `name` = "temperature" | "tint") writes
/// while the White Balance mode is `mode` and the sliders show `shown` (kelvin, tint). Outside Custom
/// the shown values become the node's own, the mode becomes Custom, and then the edit applies: one
/// list, one undo step. Later entries override earlier ones.
pub fn wb_slider_edit(mode: usize, shown: (f32, f32), name: &'static str, value: f32) -> Vec<(&'static str, f32)> {
    if mode == 1 {
        return vec![(name, value)];
    }
    vec![("wb", 1.0), ("temperature", shown.0), ("tint", shown.1), (name, value)]
}

/// What a click on the icon row of `picked` writes while the mode is `mode` and the sliders show `shown`:
/// `None` when it is already the mode. Switching to Custom from another mode keeps the shown values.
pub fn wb_mode_pick(mode: usize, shown: (f32, f32), picked: usize) -> Option<Vec<(&'static str, f32)>> {
    if picked == mode || !WB_SLOTS.contains(&picked) {
        return None;
    }
    Some(if picked == 1 { vec![("wb", 1.0), ("temperature", shown.0), ("tint", shown.1)] } else { vec![("wb", picked as f32)] })
}

// ---- Lift / Gamma / Gain groups ----

/// The three groups of Lift / Gamma / Gain: (title, parameter prefix).
pub const WHEELS: [(&str, &str); 3] = [("Lift", "lift"), ("Gamma", "gamma"), ("Gain", "gain")];

/// The wheel group a Color Wheels parameter belongs to.
pub fn wheel_of(name: &str) -> Option<(&'static str, &'static str)> {
    WHEELS.iter().copied().find(|(_, p)| name == *p || name.strip_prefix(p).is_some_and(|r| r.starts_with('_')))
}

/// Master and channel parameters of a wheel group.
pub fn wheel_names(prefix: &str) -> [String; 4] {
    [prefix.to_owned(), format!("{prefix}_r"), format!("{prefix}_g"), format!("{prefix}_b")]
}

/// What the heading of a wheel group shows: the channel values (tint swatch), the largest value a
/// channel slider takes, and whether anything differs from the defaults (shows Reset).
pub struct WheelState {
    pub rgb: [f32; 3],
    pub range: f32,
    pub changed: bool,
}

pub fn wheel_state(n: &Node, image: ImageId, prefix: &str) -> WheelState {
    let rgb = ["r", "g", "b"].map(|c| n.param(&format!("{prefix}_{c}"), image));
    let range = n.param_spec(&format!("{prefix}_b")).map_or(1.0, |s| s.max);
    let changed = wheel_names(prefix).iter().any(|name| n.param_spec(name).is_some_and(|s| (n.param(name, image) - s.default).abs() > 1e-4));
    WheelState { rgb, range, changed }
}

// ---- texts of the node sections ----

/// One line that says what the Merge option "Same file name" does.
pub fn collision_note(option: usize) -> &'static str {
    match option {
        1 => "Of images with the same file name, only those of the lowest-numbered input that has that name stay.",
        2 => "Of images with the same file name, only those of the highest-numbered input that has that name stay.",
        _ => "Images with the same file name from different inputs all stay.",
    }
}

pub const ALL_COMBINATIONS_HINT: &str = "Not available yet \u{2014} Match is used";

/// Title of the layer at `pos` of `len` layers (0 is the bottom).
pub fn layer_title(pos: usize, len: usize) -> String {
    let n = pos + 1;
    match (pos + 1 == len, pos == 0) {
        (true, false) => format!("Layer {n} (top)"),
        (_, true) => format!("Layer {n} (bottom)"),
        _ => format!("Layer {n}"),
    }
}

/// The text above the layer stack and whether it is a warning.
pub fn layer_note(none_connected: bool, all_combinations: bool) -> (String, bool) {
    let mut lines = Vec::new();
    if all_combinations {
        lines.push(ALL_COMBINATIONS_HINT);
    } else {
        lines.push("Match: layer j shows its k-th image for the k-th image of the layer with the most images.");
    }
    if none_connected {
        lines.push("Connect collections to the Layer inputs. Layer 1 is the bottom layer.");
    }
    (lines.join("\n"), all_combinations || none_connected)
}

/// "3D 33 – Warm film" (the title is left out when the file has none).
pub fn lut_line(describe: &str, title: Option<&str>) -> String {
    let t = title.map(str::trim).filter(|t| !t.is_empty()).map(|t| format!(" \u{2013} {t}")).unwrap_or_default();
    format!("{describe}{t}")
}

pub const LUT_DISPLAY_NOTE: &str = "Display mode applies the view transform on the CPU, the LUT, then its inverse.";

/// What the range table of a Metadata Filter says about the ranges of a key of this kind.
pub fn split_hint(kind: rawgraph_core::KeyKind) -> &'static str {
    use rawgraph_core::KeyKind;
    match kind {
        KeyKind::Number => "Each range has its own output: an image leaves through the first range that contains its value (limits included); the others go to Unmatched. A range without a name shows as Range n.",
        KeyKind::Text => "The text of a range is looked for in the value (upper and lower case alike, any part of it). An image leaves through the first range that matches; the others go to Unmatched. With \"does not contain\" an image matches when the text is not found.",
        KeyKind::Choice(_) => "Switch on the options a range takes. An image leaves through the first range that has its option on; the others go to Unmatched.",
        KeyKind::DateTime => "Dates are in the camera's local time, YYYY-MM-DD HH:MM. An empty field leaves that side open. The end includes its last minute.",
        KeyKind::TimeOfDay => "Times are HH:MM. A range that starts after its end runs through midnight (22:00 to 02:00). An empty field means the start or the end of the day.",
        KeyKind::Hue => "Hues are degrees on the colour wheel (0 red, 60 yellow, 120 green, 180 cyan, 240 blue, 300 magenta). A range whose start is above its end runs through 360 (330 to 30 = reds). Images without a dominant hue (greyish pictures) count as missing metadata.",
    }
}

/// What a Profile (lensfun) node says when it cannot see the uncropped frame.
pub fn lens_profile_unusable() -> &'static str {
    "Profile needs the uncropped frame: place this node before Crop / Rotate"
}

/// The status line of a Lens Correction node in Auto mode. `profile`: what the file's lens data read
/// as (`None`: not read yet).
pub fn lens_status(auto_usable: bool, profile: Option<&Option<LensProfile>>) -> String {
    const NONE: &str = "No lens data in this file (only DNG files with embedded corrections have it)";
    if !auto_usable {
        return "Auto needs the uncropped frame: place this node before Crop / Rotate".to_owned();
    }
    match profile {
        None => "Reading the lens data of this file...".to_owned(),
        Some(None) => NONE.to_owned(),
        Some(Some(p)) => {
            let mut parts: Vec<&str> = Vec::new();
            if let Some(w) = &p.warp {
                parts.push("distortion");
                if w.planes.len() >= 3 {
                    parts.push("fringe correction");
                }
            }
            if p.vignette.is_some() {
                parts.push("vignette");
            }
            if parts.is_empty() { NONE.to_owned() } else { format!("Lens data in file: {}", parts.join(", ")) }
        }
    }
}

/// Why a capture has no EV100 (names the missing fields).
pub fn missing_fields(c: &CaptureInfo) -> Vec<&'static str> {
    let mut m = Vec::new();
    if c.iso.is_none_or(|v| v <= 0.0) {
        m.push("ISO");
    }
    if c.shutter_s.is_none_or(|v| v <= 0.0) {
        m.push("shutter");
    }
    if c.aperture.is_none_or(|v| v <= 0.0) {
        m.push("aperture");
    }
    m
}

/// The `delta` of one Capture EV node that makes the absolute EV100 at that node equal `target`,
/// given the capture EV100 and the changes upstream of the node.
pub fn delta_for_absolute(capture_ev100: f32, upstream_delta: f32, target: f32) -> f32 {
    target - capture_ev100 - upstream_delta
}

/// Number of strokes: "3 strokes".
pub fn stroke_count_text(n: usize) -> String {
    format!("{n} stroke{}", if n == 1 { "" } else { "s" })
}

/// The count line of the Source folder card.
pub fn source_count_text(folder_set: bool, legacy: bool, count: usize) -> String {
    if !folder_set {
        return if legacy { "All project images (legacy)".to_owned() } else { "No folder selected".to_owned() };
    }
    format!("{count} image{}", if count == 1 { "" } else { "s" })
}

// ---- dropdown type-ahead ----

/// A dropdown entry that starts with this character is a group header (not selectable, only shown
/// while no query is typed). The shown text is the rest ([`header_title`]).
pub const HEADER_MARK: char = '\u{1}';

pub fn is_header(label: &str) -> bool {
    label.starts_with(HEADER_MARK)
}

/// The text a dropdown row shows: the label, or the title of a group header.
pub fn header_title(label: &str) -> &str {
    label.strip_prefix(HEADER_MARK).unwrap_or(label)
}

/// A label matches when it contains the query, ignoring case. The empty query matches all.
/// A group header never matches: it cannot be picked or stepped onto.
pub fn matches(label: &str, query: &str) -> bool {
    !is_header(label) && (query.is_empty() || label.to_lowercase().contains(&query.to_lowercase()))
}

/// Whether the row of `label` is listed: matching labels, and the group headers while there is no query.
pub fn row_shown(label: &str, query: &str) -> bool {
    if is_header(label) {
        query.is_empty()
    } else {
        matches(label, query)
    }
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

/// Number of listed rows (matching labels and visible group headers) before `index`: the row of
/// `index` in the filtered list.
pub fn visible_index(labels: &[impl AsRef<str>], index: i32, query: &str) -> i32 {
    labels.iter().take(index.max(0) as usize).filter(|l| row_shown(l.as_ref(), query)).count() as i32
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
    fn dropdown_group_headers_are_listed_but_never_picked() {
        let h = |t: &str| format!("{HEADER_MARK}{t}");
        let labels = [h("Camera"), "Camera".to_owned(), "Lens".to_owned(), h("Exposure"), "ISO".to_owned()];
        assert!(is_header(&labels[0]) && !is_header(&labels[1]));
        assert_eq!(header_title(&labels[0]), "Camera");
        assert_eq!(header_title("ISO"), "ISO");
        // No query: headers are rows; a query hides them and they never match.
        assert!(row_shown(&labels[0], "") && !row_shown(&labels[0], "c"));
        assert!(!matches(&labels[0], "") && !matches(&labels[0], "camera"));
        assert_eq!(visible_index(&labels, 4, ""), 4);
        assert_eq!(visible_index(&labels, 5, "i"), 1, "only ISO counts while typing i");
        assert_eq!(visible_index(&labels, 5, "e"), 2, "Camera and Lens match, the headers do not");
        // Keyboard: stepping and Enter skip the headers.
        assert_eq!(first_match(&labels, ""), 1);
        assert_eq!(step(&labels, 2, "", 1), 4);
        assert_eq!(step(&labels, 4, "", -1), 2);
        assert_eq!(step(&labels, 1, "", -1), 4, "wraps past the header");
        assert_eq!(pick(&labels, 0, ""), 1, "a header is never the highlighted pick");
    }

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
        assert!(!hidden(NodeKind::MetadataSplit, "keyword_op", &keyword) && !hidden(NodeKind::MetadataSplit, "missing", &keyword));
        let camera = with(&[("measure", Measure::Camera as usize)]);
        assert!(!hidden(NodeKind::MetadataSplit, "keyword_op", &camera), "every text key has the test");
        let iso = with(&[("measure", Measure::Iso as usize)]);
        assert!(hidden(NodeKind::MetadataSplit, "keyword_op", &iso) && !hidden(NodeKind::MetadataSplit, "measure", &iso));
    }

    #[test]
    fn measure_on_is_shown_for_the_content_keys_that_can_be_measured_on_the_edited_picture_only() {
        for (m, shown) in [(Measure::Brightness, true), (Measure::Hue, true), (Measure::Noise, true), (Measure::Persons, false), (Measure::SubjectBrightness, false), (Measure::Iso, false), (Measure::Keyword, false)] {
            let c = with(&[("measure", m as usize)]);
            assert_eq!(!hidden(NodeKind::MetadataSplit, "measure_on", &c), shown, "{m:?}");
        }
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
        // Per unit: % 2 decimals, px 1, the rest 3; trailing zeros still dropped.
        assert_eq!(format_value_for(33.3333, "%"), "33.33");
        assert_eq!(format_value_for(50.0, "%"), "50");
        assert_eq!(format_value_for(12.345, "px"), "12.3");
        assert_eq!(format_value_for(2048.04, "px"), "2048");
        assert_eq!(format_value_for(0.3333, "EV"), "0.333");
        assert_eq!(format_value_for(0.3333, ""), "0.333");
        assert_eq!(format_value_for(-0.001, "%"), "0");
        assert_eq!(format_value_for(100.0, "px"), "100");
        // White Balance (#151): Temperature in whole kelvin, Tint at most one decimal.
        assert_eq!(format_value_for(9575.897, "K"), "9576");
        assert_eq!(format_param(NodeKind::Develop, "temperature", 2850.0, "K"), "2850");
        assert_eq!(format_param(NodeKind::Develop, "tint", 4.567, ""), "4.6");
        assert_eq!(format_param(NodeKind::Develop, "tint", -3.0, ""), "-3");
        assert_eq!(format_param(NodeKind::Develop, "shift_tint", 0.04, ""), "0");
        assert_eq!(format_param(NodeKind::Exposure, "ev", 0.3333, "EV"), "0.333");
    }

    #[test]
    fn export_size_values_use_the_jog_wheel() {
        for name in ["long_edge", "short_edge", "width", "height", "fit_width", "fit_height", "megapixels", "percent"] {
            assert!(uses_jog(NodeKind::Export, name), "{name}");
        }
        assert!(!uses_jog(NodeKind::Export, "quality") && !uses_jog(NodeKind::Blur, "radius") && !uses_jog(NodeKind::Export, "size"));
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
        // Crop / Rotate: no tool explanation in the Controls (the tools are on screen).
        assert!(note(NodeKind::Transform).is_none());
    }

    #[test]
    fn source_card_count_line() {
        assert_eq!(source_count_text(true, false, 1), "1 image");
        assert_eq!(source_count_text(true, false, 0), "0 images");
        assert_eq!(source_count_text(false, false, 5), "No folder selected");
        assert_eq!(source_count_text(false, true, 5), "All project images (legacy)");
    }

    #[test]
    fn wheel_groups_are_found_by_prefix_and_report_their_tint_and_changes() {
        assert_eq!(wheel_of("lift"), Some(("Lift", "lift")));
        assert_eq!(wheel_of("gamma_g"), Some(("Gamma", "gamma")));
        assert_eq!(wheel_of("gain_b").map(|w| w.1), Some("gain"));
        assert_eq!(wheel_of("saturation"), None);
        assert_eq!(wheel_names("lift"), ["lift", "lift_r", "lift_g", "lift_b"]);
        let mut n = wheels_node();
        let img = ImageId(1);
        let w = wheel_state(&n, img, "gain");
        assert!(!w.changed && w.rgb == [0.0; 3] && (w.range - 2.0).abs() < 1e-6);
        n.set_param("gain_r", img, 0.5);
        let w = wheel_state(&n, img, "gain");
        assert!(w.changed && w.rgb[0] == 0.5);
        assert!(!wheel_state(&n, img, "lift").changed, "another group is untouched");
    }

    fn wheels_node() -> Node {
        let mut g = rawgraph_core::Graph::new();
        let id = g.add_node(NodeKind::ColorWheels, [0.0, 0.0]);
        g.node(id).unwrap().clone()
    }

    #[test]
    fn section_params_are_left_out_of_the_generic_rows() {
        assert!(section_param(NodeKind::Source, "subfolders"));
        assert!(section_param(NodeKind::Source, "order"));
        assert!(section_param(NodeKind::Layer, "mode"));
        assert!(section_param(NodeKind::Layer, "l3_blend"));
        assert!(!section_param(NodeKind::Exposure, "ev"));
        assert!(!section_param(NodeKind::Merge, "collision"), "the Merge rule stays a dropdown");
        assert!(section_param(NodeKind::Develop, "wb"));
        assert!(!section_param(NodeKind::Develop, "temperature") && !section_param(NodeKind::Develop, "tint"));
        // Crop / Rotate: the card owns everything but the four crop edges.
        for name in ["angle", "rotate", "flip_h", "flip_v", "aspect", "aspect_swap", "show_all"] {
            assert!(section_param(NodeKind::Transform, name), "{name}");
        }
        for name in ["left", "top", "right", "bottom"] {
            assert!(!section_param(NodeKind::Transform, name), "{name}");
        }
    }

    #[test]
    fn the_white_balance_row_covers_every_mode_once_and_has_tips() {
        let mut slots = WB_SLOTS.to_vec();
        slots.sort_unstable();
        assert_eq!(slots, (0..rawgraph_core::WB_PRESETS.len()).collect::<Vec<_>>());
        assert_eq!((wb_slot(0), wb_slot(2), wb_slot(1), wb_slot(99)), (0, 1, 7, -1));
        assert_eq!(wb_tip(2), "Daylight \u{b7} 5500 K");
        assert_eq!(wb_tip(5), "Tungsten \u{b7} 2850 K");
        assert_eq!(wb_tips().len(), 8);
    }

    #[test]
    fn a_slider_edit_outside_custom_switches_to_custom_starting_from_the_shown_values() {
        let shown = (5500.0, 10.0);
        // Custom: only the edit.
        assert_eq!(wb_slider_edit(1, shown, "tint", 20.0), vec![("tint", 20.0)]);
        // Any other mode: Custom, the shown values, then the edit on top.
        for mode in [0, 2, 5, 7] {
            let items = wb_slider_edit(mode, shown, "temperature", 6000.0);
            let mut state = [("wb", mode as f32), ("temperature", 0.0), ("tint", 0.0)];
            for (name, v) in &items {
                state.iter_mut().find(|(n, _)| n == name).unwrap().1 = *v;
            }
            assert_eq!(state, [("wb", 1.0), ("temperature", 6000.0), ("tint", 10.0)], "mode {mode}");
        }
    }

    #[test]
    fn a_mode_click_changes_the_mode_and_seeds_custom_with_the_shown_values() {
        let shown = (2850.0, 0.0);
        assert_eq!(wb_mode_pick(5, shown, 5), None, "already the mode");
        assert_eq!(wb_mode_pick(5, shown, 1), Some(vec![("wb", 1.0), ("temperature", 2850.0), ("tint", 0.0)]));
        assert_eq!(wb_mode_pick(1, shown, 3), Some(vec![("wb", 3.0)]));
        assert_eq!(wb_mode_pick(1, shown, 0), Some(vec![("wb", 0.0)]));
        assert_eq!(wb_mode_pick(0, shown, 42), None);
    }

    #[test]
    fn section_texts() {
        assert!(collision_note(1).contains("lowest-numbered") && collision_note(2).contains("highest-numbered"));
        assert_eq!(collision_note(9), collision_note(0));
        assert_eq!(layer_title(2, 3), "Layer 3 (top)");
        assert_eq!(layer_title(0, 3), "Layer 1 (bottom)");
        assert_eq!(layer_title(1, 3), "Layer 2");
        assert_eq!(layer_title(0, 1), "Layer 1 (bottom)");
        let (text, warn) = layer_note(true, false);
        assert!(warn && text.contains("Connect collections"));
        let (text, warn) = layer_note(false, false);
        assert!(!warn && text.starts_with("Match"));
        assert_eq!(layer_note(false, true).0.lines().next(), Some(ALL_COMBINATIONS_HINT));
        assert_eq!(lut_line("3D 33", Some(" Warm ")), "3D 33 \u{2013} Warm");
        assert_eq!(lut_line("1D 1024", None), "1D 1024");
        assert_eq!(lut_line("1D 1024", Some("  ")), "1D 1024");
        use rawgraph_core::KeyKind;
        let kinds = [KeyKind::Number, KeyKind::Text, KeyKind::Choice(&["a"]), KeyKind::DateTime, KeyKind::TimeOfDay, KeyKind::Hue];
        let hints: std::collections::HashSet<&str> = kinds.iter().map(|k| split_hint(*k)).collect();
        assert_eq!(hints.len(), kinds.len(), "one hint per kind of key");
        assert_eq!(stroke_count_text(1), "1 stroke");
        assert_eq!(stroke_count_text(3), "3 strokes");
    }

    #[test]
    fn lens_status_follows_the_egui_wording() {
        assert!(lens_status(false, None).starts_with("Auto needs the uncropped frame"));
        assert!(lens_status(true, None).starts_with("Reading"));
        assert!(lens_status(true, Some(&None)).starts_with("No lens data"));
        let warp = rawgraph_core::WarpRectilinear { planes: vec![[1.0, 0.0, 0.0, 0.0, 0.0, 0.0]; 3], center: [0.5, 0.5] };
        let p = LensProfile { warp: Some(warp), vignette: None };
        assert_eq!(lens_status(true, Some(&Some(p))), "Lens data in file: distortion, fringe correction");
        assert!(lens_status(true, Some(&Some(LensProfile::default()))).starts_with("No lens data"));
    }

    #[test]
    fn capture_ev_helpers() {
        let c = CaptureInfo { iso: Some(100.0), shutter_s: None, aperture: Some(0.0), ..Default::default() };
        assert_eq!(missing_fields(&c), ["shutter", "aperture"]);
        assert!(missing_fields(&CaptureInfo { iso: Some(100.0), shutter_s: Some(0.01), aperture: Some(2.8), ..Default::default() }).is_empty());
        // Absolute 12 at capture 10 with +0.5 upstream: this node adds 1.5.
        assert!((delta_for_absolute(10.0, 0.5, 12.0) - 1.5).abs() < 1e-6);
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
