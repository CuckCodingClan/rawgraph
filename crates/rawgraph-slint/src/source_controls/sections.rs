//! Node sections of the Controls column that are not parameter rows: LUT file, Layer stack, Metadata
//! Metadata Filter ranges, Draw brush panel, Capture EV card, Lens / Merge notes,
//! "publish to group" and the heading of the Lift / Gamma / Gain groups. The
//! widgets are in
//! `ui/node_sections.slint`, their state in `ControlsState` (`ui/controls.slint`).
//!
//! `refresh` pushes the state of the selected node (it only updates models in place when the shape
//! is unchanged, so a slider that is being dragged is never rebuilt); `wire` connects the callbacks.

use std::cell::RefCell;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use rawgraph_core::{
    layer_key, layer_settings, BrushStroke, Graph, ImageId, KeyKind, LutState, Measure, Mode, NamedRange, Node, NodeData, NodeId, NodeKind, LAYER_BLEND_MODES, LAYER_FIELDS, LAYER_FILTERS,
    LAYER_FITS,
};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

use super::after_change;
use super::ranges_logic::{chip_lines, RangeBuf, CHIP_LINE_PX};
use crate::app::App;
use crate::controls;
use crate::develop_text;
use crate::provider::Provider;
use crate::{ChipLine, ControlsState, Ctx, InfoRow, LayerItem, MainWindow, ParamItem, RangeItem, Shared};

/// Brush settings of the Draw panel (not part of the graph). The brush tool of the viewer reads
/// them through [`brush`].
#[derive(Clone, Debug, PartialEq)]
pub struct Brush {
    /// Brush diameter in percent of the image's long edge.
    pub size_pct: f32,
    pub hardness: f32,
    pub flow: f32,
    pub erase: bool,
    /// Displacement paint: the liquify tool (`BRUSH_TOOL_*`).
    pub tool: u8,
    /// Colour paint: the colour as the picker shows it (display-encoded RGB) and the opacity.
    pub colour: [f32; 3],
    pub opacity: f32,
    /// "Clear all strokes" waits for a second click.
    pub confirm_clear: bool,
}

impl Default for Brush {
    fn default() -> Self {
        Self { size_pct: 6.0, hardness: 0.5, flow: 1.0, erase: false, tool: 0, colour: [0.9, 0.25, 0.2], opacity: 1.0, confirm_clear: false }
    }
}

/// Brush size range of the slider in percent of the long edge (the core's radius limits are 0.0005
/// and 0.5 of it, i.e. 0.1 % and 100 % as a diameter; the slider stops at 40 %).
const SIZE_MIN: f32 = 0.1;
const SIZE_MAX: f32 = 40.0;

/// What a pick in the "publish to group" list does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Publish {
    Nothing,
    Node,
    Param(&'static str),
    Unpublish(usize),
}

#[derive(Default)]
struct State {
    ranges: RangeBuf,
    brush: Brush,
    publish: Vec<Publish>,
    polling: bool,
    lut_gen: u64,
    /// Group edit mode: the nodes the "Add node section" list offers (entry 0 is its heading).
    group_add: Vec<NodeId>,
}

type ProfileMap = std::collections::BTreeMap<std::path::PathBuf, Option<rawgraph_io::InputProfile>>;

/// Colour profiles of rendered files, read on a background thread once per file (`None`: being read).
static PROFILES: std::sync::Mutex<ProfileMap> = std::sync::Mutex::new(std::collections::BTreeMap::new());

/// The colour profile of the rendered file `path`, once known; starts the read otherwise.
fn profile_of(path: &Path) -> Option<rawgraph_io::InputProfile> {
    let mut map = PROFILES.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(known) = map.get(path) {
        return known.clone();
    }
    map.insert(path.to_path_buf(), None);
    drop(map);
    let owned = path.to_path_buf();
    let spawned = std::thread::Builder::new().name("rawgraph-profile".into()).spawn(move || {
        // A small decode: only the profile is kept.
        let profile = crate::mem_guard::load(&owned, Some(64)).map(|l| l.profile).unwrap_or(rawgraph_io::InputProfile::Untagged);
        PROFILES.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(owned, Some(profile));
    });
    if spawned.is_err() {
        PROFILES.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(path);
    }
    None
}

/// What the White Balance card shows besides its controls.
struct WbLines {
    as_shot: String,
    rendered: String,
    profile: String,
    profile_warn: bool,
}

/// `None` without an image of the node.
fn wb_lines(app: &App, id: NodeId) -> Option<WbLines> {
    let image = app.controls_image(id)?;
    let entry = app.project.as_ref()?.image(image)?;
    let as_shot = develop_text::as_shot_line(Some(&entry.capture));
    if rawgraph_io::source_kind(&entry.path) != Some(rawgraph_io::SourceKind::Rendered) {
        return Some(WbLines { as_shot, rendered: String::new(), profile: String::new(), profile_warn: false });
    }
    let (profile, profile_warn) = match profile_of(&entry.path) {
        Some(p) => develop_text::profile_text(&p),
        None => {
            poll();
            ("Colour profile: reading\u{2026}".to_owned(), false)
        }
    };
    Some(WbLines { as_shot, rendered: develop_text::RENDERED_NOTE.to_owned(), profile, profile_warn })
}

/// The lines under the parameters of the selected node: (value lines, note, note is a warning).
/// Noise Reduction ISO factor, Sharpen / Clarity / Filter notes. (Crop / Rotate shows no sizes: the
/// viewer shows the result.)
fn info_lines(app: &App, n: &Node, id: NodeId, image: ImageId) -> (Vec<String>, String, bool) {
    let valid = app.controls_image(id);
    match n.kind {
        NodeKind::NoiseReduction if n.toggle("iso_adaptive", image) => {
            let iso = valid.and_then(|i| app.project.as_ref()?.image(i)?.capture.iso);
            (vec![develop_text::iso_scale_line(iso)], develop_text::ISO_NOTE.to_owned(), false)
        }
        NodeKind::Sharpen => (Vec::new(), develop_text::SHARPEN_NOTE.to_owned(), true),
        NodeKind::Clarity => (Vec::new(), develop_text::CLARITY_NOTE.to_owned(), false),
        NodeKind::Blur => (Vec::new(), format!("{}\n{}", develop_text::HIGH_PASS_NOTE, develop_text::FILTER_INPUT_NOTE), false),
        NodeKind::Source => match valid.and_then(|i| app.project.as_ref()?.image(i)).filter(|e| rawgraph_io::source_kind(&e.path) == Some(rawgraph_io::SourceKind::Rendered)) {
            Some(e) => match profile_of(&e.path) {
                Some(p) => {
                    let (text, warn) = develop_text::profile_text(&p);
                    (Vec::new(), text, warn)
                }
                None => {
                    poll();
                    (Vec::new(), "Colour profile: reading\u{2026}".to_owned(), false)
                }
            },
            None => (Vec::new(), String::new(), false),
        },
        _ => (Vec::new(), String::new(), false),
    }
}

struct Env {
    weak: slint::Weak<MainWindow>,
    ctx: Shared,
    provider: Arc<Provider>,
}

thread_local! {
    static ST: RefCell<State> = RefCell::new(State::default());
    static ENV: RefCell<Option<Env>> = const { RefCell::new(None) };
}

/// Sets the brush colour of the Draw panel (display-encoded RGB, as the picker shows it).
pub fn set_brush_colour(rgb: [f32; 3]) {
    ST.with(|st| st.borrow_mut().brush.colour = rgb.map(|v| if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 }));
}

/// The brush settings the Draw panel shows (for the brush tool).
pub fn brush() -> Brush {
    ST.with(|st| st.borrow().brush.clone())
}

/// Brush keys of the viewer: `[` / `]` size, `{` / `}` (Shift+`[` / `]`) hardness. `true`: handled.
pub fn brush_key(text: &str) -> bool {
    ST.with(|st| {
        let b = &mut st.borrow_mut().brush;
        match text {
            "[" => b.size_pct = (b.size_pct / crate::brush_logic::SIZE_STEP).clamp(SIZE_MIN, SIZE_MAX),
            "]" => b.size_pct = (b.size_pct * crate::brush_logic::SIZE_STEP).clamp(SIZE_MIN, SIZE_MAX),
            "{" => b.hardness = ((b.hardness - 0.1) * 100.0).round().clamp(0.0, 100.0) / 100.0,
            "}" => b.hardness = ((b.hardness + 0.1) * 100.0).round().clamp(0.0, 100.0) / 100.0,
            _ => return false,
        }
        true
    })
}

// ------------------------------------------------------------------------------ pure rules

/// The node as if it were in All mode: collection-level settings are read from the All values.
fn all_choice(n: &Node, name: &str) -> usize {
    let mut a = n.clone();
    a.mode = Mode::All;
    a.choice(name, ImageId(0))
}

/// Sets (or, with `None`, removes) the LUT file of a LUT node for `image`: in All mode for every
/// image, in Individual mode for this image only. Removing a file in Individual mode stores an
/// EMPTY path for the image ("no LUT for this image"), so it does not fall back to the file of All.
pub fn set_lut_file(graph: &mut Graph, id: NodeId, image: ImageId, file: Option<String>) -> Result<(), String> {
    let Some(n) = graph.node_mut(id).filter(|n| n.kind == NodeKind::Lut) else { return Err("The LUT node no longer exists".to_owned()) };
    let data = match file {
        Some(f) => Some(NodeData::LutFile(f)),
        None if n.mode == Mode::Individual => Some(NodeData::LutFile(String::new())),
        None => None,
    };
    if n.set_data(image, data) {
        Ok(())
    } else {
        Err(format!("This LUT path is too long (the limit is {} characters)", rawgraph_core::export::MAX_EXPORT_TEXT_CHARS))
    }
}

/// Draw uses a generated identity when it has no image input (its mask belongs to the node).
pub fn draw_image(g: &Graph, draw: NodeId, viewed: ImageId) -> ImageId {
    if g.input_edge(draw, 0).is_none() { ImageId(u64::MAX - draw.0) } else { viewed }
}

pub fn strokes_of(n: &Node, image: ImageId) -> Vec<BrushStroke> {
    match n.data(image) {
        Some(NodeData::Strokes(v)) => v.clone(),
        _ => Vec::new(),
    }
}

fn ranges_of(n: &Node, image: ImageId) -> Vec<NamedRange> {
    match n.data(image) {
        Some(NodeData::Ranges(r)) => r.clone(),
        _ => Vec::new(),
    }
}

fn is_modified(n: &Node, image: ImageId, name: &str) -> bool {
    n.param_spec(name).is_some_and(|s| (n.param(name, image) - s.default).abs() > 1e-4)
}

fn item(label: &str, kind: i32, value: f32, min: f32, max: f32, default: f32, log: bool) -> ParamItem {
    ParamItem {
        label: label.into(),
        unit: "".into(),
        kind,
        value,
        minimum: min,
        maximum: max,
        default_value: default,
        choice: "".into(),
        text: controls::format_value(value).into(),
        choices: ModelRc::new(VecModel::from(Vec::<SharedString>::new())),
        logarithmic: log,
        interpolated: false,
        inactive: false,
        inactive_text: "".into(),
    }
}

/// The layer stack as the Controls list it: the top layer first, the bottom (canvas) layer last.
/// The bottom layer is the lowest CONNECTED one.
#[cfg(test)]
fn layer_items(g: &Graph, id: NodeId, image: ImageId) -> Vec<LayerItem> {
    layer_items_of(g, g.node(id), id, image)
}

/// [`layer_items`] reading the settings from `n` (the node as shown: interpolated behind a Timelapse node).
fn layer_items_of(g: &Graph, n: Option<&Node>, id: NodeId, image: ImageId) -> Vec<LayerItem> {
    let Some(n) = n.filter(|n| n.kind == NodeKind::Layer) else { return Vec::new() };
    let layers = n.layers();
    let len = layers.len();
    let first_connected = (0..len).find(|p| g.input_of(id, *p).is_some());
    layers
        .iter()
        .copied()
        .enumerate()
        .rev()
        .map(|(pos, lid)| {
            let s = layer_settings(n, pos, image);
            LayerItem {
                pos: pos as i32,
                title: controls::layer_title(pos, len).into(),
                active: s.on,
                blend: s.blend as i32,
                fit: s.fit as i32,
                filter: s.filter as i32,
                opacity: s.opacity,
                opacity_text: controls::format_value(s.opacity).into(),
                modified: LAYER_FIELDS.iter().any(|f| is_modified(n, image, &layer_key(lid, f))),
                bottom: first_connected == Some(pos),
                removable: len > 1,
            }
        })
        .collect()
}

/// What the LUT card shows: (file, status line, is a warning, note, still reading).
struct LutView {
    file: Option<String>,
    status: String,
    warn: bool,
    note: String,
    pending: bool,
}

fn lut_view(n: &Node, image: ImageId) -> LutView {
    let file = rawgraph_core::lut_file(n, image).map(str::to_owned);
    let (status, warn, pending) = match file.as_deref().and_then(rawgraph_core::lut_file_status) {
        Some(LutState::Ready(l)) => (controls::lut_line(&l.describe(), l.title.as_deref()), false, false),
        Some(LutState::Failed(e)) => (format!("{e}. The image passes through unchanged."), true, false),
        Some(LutState::Unknown) => ("Reading the file\u{2026}".to_owned(), false, true),
        None => (String::new(), false, false),
    };
    let note = if n.choice("input_space", image) == 0 { controls::LUT_DISPLAY_NOTE.to_owned() } else { String::new() };
    LutView { file, status, warn, note, pending }
}

/// The Capture EV card: file facts, the absolute EV100 of the image and the line below it.
struct CaptureView {
    rows: Vec<InfoRow>,
    ev: Vec<ParamItem>,
    line: String,
    warn: bool,
}

fn capture_view(app: &App, g: &Graph, n: &Node, id: NodeId, image: ImageId) -> Option<CaptureView> {
    let c = &app.project.as_ref()?.image(image)?.capture;
    let ev = c.ev100();
    // The stored deltas sum to `capture_ev_delta`; the node's own share is shown as interpolated
    // behind a Timelapse node.
    let upstream = g.capture_ev_delta(id, image) - n.param("ev", image);
    let own = app.shown_node(id, image).map_or_else(|| n.param("ev", image), |r| r.param("ev", image));
    let delta = upstream + own;
    let row = |key: &str, value: String| InfoRow { key: key.into(), value: value.into() };
    let missing = || "missing".to_owned();
    let rows = vec![
        row("EV100 (capture)", ev.map_or_else(|| "unknown".to_owned(), |v| format!("{v:+.2}"))),
        row("ISO", c.iso.map_or_else(missing, |v| format!("{v:.0}"))),
        row("Shutter", c.shutter_s.and_then(crate::metadata::format_shutter).unwrap_or_else(missing)),
        row("Aperture", c.aperture.and_then(crate::metadata::format_aperture).unwrap_or_else(missing)),
        row(
            "Flash",
            match c.flash_fired {
                Some(true) => "fired",
                Some(false) => "off",
                None => "unknown",
            }
            .to_owned(),
        ),
    ];
    Some(match ev {
        Some(v) => {
            let mut it = item("EV100 of this image", 0, v + delta, v + upstream - 6.0, v + upstream + 6.0, v + upstream, false);
            it.text = format!("{:.2}", v + delta).into();
            CaptureView { rows, ev: vec![it], line: format!("Capture {v:+.2}, changes up to here {delta:+.2} EV"), warn: false }
        }
        None => CaptureView {
            rows,
            ev: Vec::new(),
            line: format!("EV100 unknown (missing {}); only the change slider works. Change up to here {delta:+.2} EV", controls::missing_fields(c).join(", ")),
            warn: true,
        },
    })
}

/// The choices of the "publish to group" list of a node inside a group, and what each one does.
/// The first entry is the heading.
fn publish_view(g: &Graph, id: NodeId, image: ImageId) -> Option<(Vec<String>, Vec<Publish>)> {
    let group = g.parent_of(id)?;
    let def = g.node(group)?.group()?;
    let n = g.node(id).filter(|n| n.group().is_none())?;
    let mut labels = vec![format!("Publish to group \"{}\"\u{2026}", def.label)];
    let mut actions = vec![Publish::Nothing];
    match def.published.iter().position(|p| p.node == id && p.param.is_none()) {
        Some(i) => {
            labels.push("Unpublish the whole node".to_owned());
            actions.push(Publish::Unpublish(i));
        }
        None => {
            labels.push("Publish the whole node".to_owned());
            actions.push(Publish::Node);
        }
    }
    let choice = |name: &str| n.choice(name, image);
    for s in n.param_specs().into_iter().filter(|s| !controls::hidden(n.kind, s.name, &choice)) {
        match g.published_index(group, id, s.name) {
            Some(i) => {
                labels.push(format!("Unpublish {}", s.label));
                actions.push(Publish::Unpublish(i));
            }
            None => {
                labels.push(format!("Publish {}", s.label));
                actions.push(Publish::Param(s.name));
            }
        }
    }
    Some((labels, actions))
}

/// The info line of a Lens Correction node in Profile (lensfun) mode, and whether it is a warning.
fn lensfun_note(g: &Graph, id: NodeId, image: ImageId) -> (String, bool) {
    if !g.lens_auto_usable(id) {
        return (controls::lens_profile_unusable().to_owned(), true);
    }
    let provider = ENV.with(|e| e.borrow().as_ref().map(|e| e.provider.clone()));
    let capture = provider.and_then(|p| rawgraph_engine::ImageProvider::capture(&*p, image));
    match capture {
        None => ("Reading the camera data of this file...".to_owned(), false),
        Some(c) => {
            let result = rawgraph_io::lensfun::resolve_cached(&c);
            (result.info(), result.profile().is_none())
        }
    }
}

fn lens_note(g: &Graph, n: &Node, id: NodeId, image: ImageId) -> (String, bool) {
    let mode = n.choice("mode", image);
    if mode == rawgraph_core::LENS_MODE_PROFILE {
        return lensfun_note(g, id, image);
    }
    if mode != 1 {
        return ("Manual: only the sliders below correct the picture.".to_owned(), false);
    }
    let usable = g.lens_auto_usable(id);
    let provider = ENV.with(|e| e.borrow().as_ref().map(|e| e.provider.clone()));
    let profile = provider.as_ref().and_then(|p| p.lens_known(image));
    if usable && profile.is_none() {
        if let Some(p) = &provider {
            p.request_lens(image);
        }
        poll();
    }
    let has_data = profile.as_ref().is_some_and(Option::is_some);
    (controls::lens_status(usable, profile.as_ref()), !(usable && has_data))
}

// ------------------------------------------------------------------------------ the models

/// Replaces `rows` in `current` in place when the number of rows is the same (a slider that is
/// being dragged lives in a row and must not be rebuilt); otherwise a new model is returned.
pub(crate) fn put<T: Clone + PartialEq + 'static>(current: ModelRc<T>, rows: Vec<T>) -> Option<ModelRc<T>> {
    if current.row_count() != rows.len() {
        return Some(ModelRc::new(VecModel::from(rows)));
    }
    for (i, r) in rows.into_iter().enumerate() {
        if current.row_data(i).as_ref() != Some(&r) {
            current.set_row_data(i, r);
        }
    }
    None
}

fn strings(v: &[&str]) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from(v.iter().map(|s| SharedString::from(*s)).collect::<Vec<_>>()))
}

fn kind_code(kind: KeyKind) -> i32 {
    match kind {
        KeyKind::Number => 0,
        KeyKind::Text => 1,
        KeyKind::Choice(_) => 2,
        KeyKind::DateTime => 3,
        KeyKind::TimeOfDay => 4,
        KeyKind::Hue => 5,
    }
}

fn push_split(s: &ControlsState<'_>, buf: &RangeBuf, hint: &str) {
    let kind = buf.kind();
    let mask = |choices: &[u8]| choices.iter().fold(0_i32, |m, c| m | (1_i32 << u32::from(*c).min(30)));
    let rows = buf
        .rows
        .iter()
        .map(|r| {
            let (lo_bad, hi_bad) = r.bad(kind);
            let (hue_from, hue_to) = r.hue_arc(kind).unwrap_or((-1.0, -1.0));
            RangeItem { name: r.name.clone().into(), lo: r.lo.clone().into(), hi: r.hi.clone().into(), lo_bad, hi_bad, mask: mask(&r.choices), hue_from, hue_to }
        })
        .collect();
    if let Some(m) = put(s.get_split_rows(), rows) {
        s.set_split_rows(m);
    }
    let options: Vec<SharedString> = match kind {
        KeyKind::Choice(o) => o.iter().map(|o| SharedString::from(*o)).collect(),
        _ => Vec::new(),
    };
    let lines: Vec<ChipLine> = match kind {
        KeyKind::Choice(o) => chip_lines(o, CHIP_LINE_PX).into_iter().map(|(first, count)| ChipLine { first: first as i32, count: count as i32 }).collect(),
        _ => Vec::new(),
    };
    s.set_split_chip_lines(ModelRc::new(VecModel::from(lines)));
    s.set_split_options(ModelRc::new(VecModel::from(options)));
    s.set_split_kind(kind_code(kind));
    s.set_split_message(buf.message.clone().unwrap_or_default().into());
    s.set_split_hint(hint.into());
    s.set_split_can_add(buf.can_add());
    // The colour of each range, the same as its band in the Timeline (#159).
    let colours: Vec<slint::Color> = (0..buf.rows.len()).map(crate::timeline_filter::range_colour).map(|[r, g, b]| slint::Color::from_rgb_u8(r, g, b)).collect();
    if let Some(m) = put(s.get_split_colours(), colours) {
        s.set_split_colours(m);
    }
}

fn push_draw(s: &ControlsState<'_>, g: &Graph, n: &Node, id: NodeId, image: ImageId) {
    let (brush, strokes) = ST.with(|st| {
        let mut st = st.borrow_mut();
        let count = strokes_of(n, draw_image(g, id, image)).len();
        if count == 0 {
            st.brush.confirm_clear = false;
        }
        (st.brush.clone(), count)
    });
    let paint = n.choice("paint", image);
    let mut items = vec![
        item("Size (% of long edge)", 0, brush.size_pct, SIZE_MIN, SIZE_MAX, Brush::default().size_pct, true),
        item("Hardness", 0, brush.hardness, 0.0, 1.0, Brush::default().hardness, false),
        item("Flow", 0, brush.flow, 0.0, 1.0, Brush::default().flow, false),
        item("Erase", 2, if brush.erase { 1.0 } else { 0.0 }, 0.0, 1.0, 0.0, false),
    ];
    // Index 4 is the setting of the paint mode (see `set_brush_for`): the liquify tool or the opacity.
    match paint {
        rawgraph_core::graph::DRAW_PAINT_DISPLACEMENT => items.push(choice_item("Tool", usize::from(brush.tool), rawgraph_core::graph::BRUSH_TOOL_LABELS)),
        rawgraph_core::graph::DRAW_PAINT_COLOUR => items.push(item("Opacity", 0, brush.opacity, 0.0, 1.0, Brush::default().opacity, false)),
        _ => {}
    }
    s.set_draw_colour(paint == rawgraph_core::graph::DRAW_PAINT_COLOUR);
    if let Some(m) = put(s.get_draw_params(), items) {
        s.set_draw_params(m);
    }
    s.set_draw_count(controls::stroke_count_text(strokes).into());
    s.set_draw_can_undo(strokes > 0);
    s.set_draw_confirm(brush.confirm_clear);
    let individual = n.mode == Mode::Individual;
    s.set_draw_note(
        if individual {
            "Individual mode: the strokes belong to this image only. Other images keep their own strokes (or none)."
        } else {
            "Mode All: one set of strokes is shared by every image, so a stroke painted here shows on all of them. Switch the mode to Individual to paint per image."
        }
        .into(),
    );
    s.set_draw_note_warn(!individual);
    let hint = match paint {
        rawgraph_core::graph::DRAW_PAINT_COLOUR => "Paint in the viewer with the colour below. Alt erases, [ and ] change the size, { and } the hardness. Without an input the layer has the width and height set here; with one it is painted over the picture.",
        rawgraph_core::graph::DRAW_PAINT_DISPLACEMENT => "Paint in the viewer: Push follows the stroke, Twirl turns, Bloat and Pucker push out and in, Reconstruct eases the warp back, Alt (Erase) resets it. Strokes build on each other. Connect the result to the Map input of a Displace node.",
        _ => "Paint in the viewer. Alt erases, [ and ] change the size, { and } the hardness. Width and height set the mask size.",
    };
    s.set_draw_hint(hint.into());
}

fn choice_item(label: &str, current: usize, options: &[&str]) -> ParamItem {
    let mut it = item(label, 1, current as f32, 0.0, options.len().saturating_sub(1) as f32, 0.0, false);
    it.choice = options.get(current).copied().unwrap_or("").into();
    it.choices = ModelRc::new(VecModel::from(options.iter().map(|o| SharedString::from(*o)).collect::<Vec<_>>()));
    it
}

/// Pushes everything the node sections show for the selected node.
pub fn refresh(ui: &MainWindow, app: &App) {
    let s = ui.global::<ControlsState>();
    // The node as shown: values interpolated behind a Timelapse node, like the parameter rows.
    let selected = app.node.and_then(|id| app.controls_node(id).map(|(node, image)| (id, node, image)));
    let sel = app.graph().zip(selected.as_ref()).map(|(g, (id, n, image))| (g, n.as_ref(), *id, *image)).filter(|(_, n, _, _)| n.group().is_none());
    let kind = sel.map(|(_, n, _, _)| n.kind);
    let is = |k: NodeKind| kind == Some(k);

    // The line above the parameters: Merge rule, Lens status.
    let (extra, warn) = match sel {
        Some((_, n, _, _)) if n.kind == NodeKind::Merge => (controls::collision_note(all_choice(n, "collision")).to_owned(), false),
        Some((g, n, id, image)) if n.kind == NodeKind::LensManual => lens_note(g, n, id, image),
        _ => (String::new(), false),
    };
    s.set_extra_note(extra.into());
    s.set_extra_warn(warn);

    match sel.filter(|_| is(NodeKind::Lut)) {
        Some((_, n, _, image)) => {
            let v = lut_view(n, image);
            s.set_lut_shown(true);
            s.set_lut_has_file(v.file.is_some());
            s.set_lut_file(v.file.unwrap_or_default().into());
            s.set_lut_status(v.status.into());
            s.set_lut_warn(v.warn);
            s.set_lut_note(v.note.into());
            if v.pending {
                poll();
            }
        }
        None => s.set_lut_shown(false),
    }

    match sel.filter(|_| is(NodeKind::MetadataSplit)) {
        Some((_, n, id, image)) => {
            let measure_index = n.choice("measure", image);
            let measure = Measure::from_index(measure_index).unwrap_or(Measure::Iso);
            let graph_rows = ranges_of(n, image);
            ST.with(|st| {
                let mut st = st.borrow_mut();
                st.ranges.sync((id.0, image.0, n.mode == Mode::Individual, measure_index), measure.kind(), &graph_rows);
                push_split(&s, &st.ranges, controls::split_hint(measure.kind()));
            });
            s.set_split_shown(true);
        }
        None => s.set_split_shown(false),
    }

    match sel.filter(|_| is(NodeKind::Layer)) {
        Some((g, n, id, image)) => {
            let items = layer_items_of(g, Some(n), id, image);
            let (note, warn) = controls::layer_note(!(0..n.layers().len()).any(|p| g.input_of(id, p).is_some()), all_choice(n, "mode") == 1);
            if let Some(m) = put(s.get_layers(), items) {
                s.set_layers(m);
            }
            s.set_layer_note(note.into());
            s.set_layer_warn(warn);
            s.set_layers_shown(true);
        }
        None => s.set_layers_shown(false),
    }

    match draw_target(app) {
        Some((g, id, n, image)) => {
            push_draw(&s, g, &n, id, image);
            s.set_draw_shown(true);
        }
        None => s.set_draw_shown(false),
    }
    crate::brush::refresh(ui, app);
    crate::spot::refresh(ui, app);

    match sel.filter(|(_, n, _, image)| n.kind == NodeKind::Exposure && n.choice("ev_mode", *image) == 1).and_then(|(g, n, id, image)| capture_view(app, g, n, id, image)) {
        Some(v) => {
            if let Some(m) = put(s.get_capture_rows(), v.rows) {
                s.set_capture_rows(m);
            }
            if let Some(m) = put(s.get_capture_ev(), v.ev) {
                s.set_capture_ev(m);
            }
            s.set_capture_line(v.line.into());
            s.set_capture_warn(v.warn);
            s.set_capture_shown(true);
        }
        None => s.set_capture_shown(false),
    }

    // White Balance card: of the selected Develop node, else of the open Develop section of the selected group.
    match app.wb_node().and_then(|id| app.controls_node(id).map(|(n, image)| (id, n, image))) {
        Some((id, n, image)) => {
            s.set_wb_shown(true);
            s.set_wb_relative(n.toggle("wb_relative", image));
            s.set_wb_slot(controls::wb_slot(n.choice("wb", image)));
            s.set_wb_tips(strings(&controls::wb_tips().iter().map(String::as_str).collect::<Vec<_>>()));
            let lines = wb_lines(app, id);
            s.set_wb_as_shot(lines.as_ref().map(|l| l.as_shot.clone()).unwrap_or_default().into());
            s.set_wb_rendered(lines.as_ref().map(|l| l.rendered.clone()).unwrap_or_default().into());
            s.set_wb_profile(lines.as_ref().map(|l| l.profile.clone()).unwrap_or_default().into());
            s.set_wb_profile_warn(lines.as_ref().is_some_and(|l| l.profile_warn));
        }
        None => s.set_wb_shown(false),
    }

    // Lines under the parameters (ISO factor, notes, Source colour profile).
    let (lines, note, warn) = sel.map(|(_, n, id, image)| info_lines(app, n, id, image)).unwrap_or_default();
    let rows: Vec<SharedString> = lines.into_iter().map(SharedString::from).collect();
    if let Some(m) = put(s.get_info_lines(), rows) {
        s.set_info_lines(m);
    }
    s.set_info_note(note.into());
    s.set_info_warn(warn);

    // Individual mode: "Reset this image".
    push_own(&s, app);

    // Group edit mode: the member nodes that are not published as a whole yet.
    let add = app.group_add_candidates();
    let mut labels: Vec<SharedString> = vec!["Add node section\u{2026}".into()];
    labels.extend(add.iter().map(|(_, label)| SharedString::from(label.as_str())));
    s.set_group_add_shown(!add.is_empty());
    if let Some(m) = put(s.get_group_add_choices(), labels) {
        s.set_group_add_choices(m);
    }
    ST.with(|st| st.borrow_mut().group_add = add.into_iter().map(|(id, _)| id).collect());

    match sel.and_then(|(g, _, id, image)| publish_view(g, id, image)) {
        Some((labels, actions)) => {
            let rows: Vec<SharedString> = labels.into_iter().map(SharedString::from).collect();
            if let Some(m) = put(s.get_publish_choices(), rows) {
                s.set_publish_choices(m);
            }
            ST.with(|st| st.borrow_mut().publish = actions);
            s.set_publish_shown(true);
        }
        None => s.set_publish_shown(false),
    }
}

pub fn after_row(ui: &MainWindow, app: &App) {
    update_headings(ui, app);
    // The ISO factor follows its slider, the White Balance lines their mode, the Crop / Rotate card its params.
    if app.node.and_then(|id| app.graph()?.node(id)).is_some_and(|n| matches!(n.kind, NodeKind::Exposure | NodeKind::Develop | NodeKind::Transform | NodeKind::NoiseReduction)) {
        refresh(ui, app);
    } else {
        push_own(&ui.global::<ControlsState>(), app);
    }
}

/// Individual mode: "Reset this image" (the stored node: its own values, not the interpolated ones).
fn push_own(s: &ControlsState<'_>, app: &App) {
    let own = app.node.and_then(|id| {
        let g = app.graph()?;
        let n = g.node(id).filter(|n| n.mode == Mode::Individual && controls::mode_switch_shown(n.kind, g.parent_of(id).is_some()))?;
        let image = app.controls_image(id)?;
        Some(n.has_individual(image))
    });
    s.set_own_shown(own.is_some());
    s.set_own_has(own.unwrap_or(false));
}

/// Lift / Gamma / Gain headings follow the sliders (swatch tint, Reset) without rebuilding the rows.
fn update_headings(ui: &MainWindow, app: &App) {
    let model = ui.get_params();
    for (i, r) in app.params().iter().enumerate().filter(|(_, r)| r.kind == 5) {
        if let Some(mut it) = model.row_data(i) {
            let text: SharedString = r.text.clone().into();
            if (it.minimum, it.maximum, it.default_value, it.value) != (r.min, r.max, r.default, r.value) || it.text != text {
                it.minimum = r.min;
                it.maximum = r.max;
                it.default_value = r.default;
                it.value = r.value;
                it.text = text;
                model.set_row_data(i, it);
            }
        }
    }
}

// ------------------------------------------------------------------------------ polling

/// Reads of LUT files and lens data finish on other threads: look again shortly (until nothing is
/// pending anymore) and render once a LUT changed.
fn poll() {
    let go = ST.with(|st| {
        let mut st = st.borrow_mut();
        !std::mem::replace(&mut st.polling, true)
    });
    if !go {
        return;
    }
    slint::Timer::single_shot(Duration::from_millis(350), || {
        ST.with(|st| st.borrow_mut().polling = false);
        let Some((weak, ctx)) = ENV.with(|e| e.borrow().as_ref().map(|e| (e.weak.clone(), e.ctx.clone()))) else { return };
        let (Some(ui), Ok(mut c)) = (weak.upgrade(), ctx.try_borrow_mut()) else { return };
        let now = rawgraph_core::lut::generation();
        let moved = ST.with(|st| std::mem::replace(&mut st.borrow_mut().lut_gen, now)) != now;
        crate::refresh_params(&ui, &c.app);
        if moved {
            crate::request_render(&c);
            crate::thumbs_stale(&mut c);
        }
    });
}

// ------------------------------------------------------------------------------ edits

fn node_mut(app: &mut App) -> Option<&mut Node> {
    let id = app.node?;
    app.project.as_mut()?.graph.node_mut(id)
}

/// [`node_mut`] for writing parameters or layer settings of the current image: on an interpolated
/// image behind a Timelapse node it first makes the image a keyframe (`App::prepare_param_edit`).
fn param_node_mut(app: &mut App) -> Option<&mut Node> {
    if let (Some(id), Some(image)) = (app.node, app.image) {
        app.prepare_param_edit(id, image);
    }
    node_mut(app)
}

/// Writes a parameter of the All values whatever the mode of the node is.
fn set_all_param(app: &mut App, name: &str, v: f32) -> bool {
    let Some(n) = node_mut(app) else { return false };
    let mode = n.mode;
    n.mode = Mode::All;
    let ok = n.set_param(name, ImageId(0), v);
    n.mode = mode;
    if ok {
        app.touch();
    }
    ok
}

fn lut_path(app: &App) -> Option<String> {
    rawgraph_core::lut_file(app.graph()?.node(app.node?)?, app.image?).map(str::to_owned)
}

/// Sets or clears the LUT file of the selected LUT node. The error is the text to show.
fn set_lut(app: &mut App, file: Option<String>) -> Result<(), String> {
    let (Some(id), Some(image)) = (app.node, app.image) else { return Err("No image selected".to_owned()) };
    let g = &mut app.project.as_mut().ok_or("No project open")?.graph;
    set_lut_file(g, id, image, file)?;
    app.touch();
    Ok(())
}

/// Runs `f` on the selected Layer node for the current image; touches the project when it says so.
fn with_layer<R>(app: &mut App, f: impl FnOnce(&mut Node, ImageId) -> (R, bool)) -> Option<R> {
    let image = app.image?;
    let n = param_node_mut(app).filter(|n| n.kind == NodeKind::Layer)?;
    let (r, changed) = f(n, image);
    if changed {
        app.touch();
    }
    Some(r)
}

/// After an edit that changes the pictures and the wiring-dependent views (LUT file, layers, strokes).
fn pixels(ui: &MainWindow, c: &mut Ctx) {
    after_change(ui, c);
    crate::thumbs_stale(c);
}

/// Light path of an edit that changes the picture but not the wiring (no model rebuild).
fn light(ui: &MainWindow, c: &mut Ctx) {
    crate::request_render(c);
    crate::thumbs_stale(c);
    refresh(ui, &c.app);
}

/// Individual mode: drops the own values and data of `image` so it inherits the All values again.
/// False when the image had none (nothing to reset).
pub fn reset_image(n: &mut Node, image: ImageId) -> bool {
    if n.mode != Mode::Individual || !n.has_individual(image) {
        return false;
    }
    n.clear_individual(image);
    true
}

/// "Reset this image" of the selected node, for the image the Controls show.
fn reset_this_image(app: &mut App) -> bool {
    let Some(id) = app.node else { return false };
    let Some(image) = app.controls_image(id) else { return false };
    let done = app.project.as_mut().and_then(|p| p.graph.node_mut(id)).is_some_and(|n| reset_image(n, image));
    if done {
        app.touch();
    }
    done
}

fn reset_wheel(app: &mut App, prefix: &str) -> bool {
    let Some(image) = app.image else { return false };
    let Some(n) = param_node_mut(app) else { return false };
    let mut any = false;
    for name in controls::wheel_names(prefix) {
        if let Some(spec) = n.param_spec(&name) {
            any |= n.set_param(&name, image, spec.default);
        }
    }
    if any {
        app.touch();
    }
    any
}

/// The Draw node the Draw card and the brush edit (the selected one, or the one inside the selected Liquify
/// group) with the node as shown.
fn draw_target(app: &App) -> Option<(&Graph, NodeId, std::borrow::Cow<'_, Node>, ImageId)> {
    let id = crate::brush::draw_node(app)?;
    let (n, image) = app.controls_node(id)?;
    Some((app.graph()?, id, n, image))
}

fn strokes_set(app: &mut App, f: impl FnOnce(&mut Vec<BrushStroke>)) -> bool {
    let (Some(id), Some(viewed)) = (crate::brush::draw_node(app), app.image) else { return false };
    let Some(g) = app.project.as_mut().map(|p| &mut p.graph) else { return false };
    let image = draw_image(g, id, viewed);
    let Some(n) = g.node_mut(id).filter(|n| n.kind == NodeKind::Draw) else { return false };
    let mut strokes = strokes_of(n, image);
    f(&mut strokes);
    let ok = n.set_data(image, Some(NodeData::Strokes(strokes)));
    if ok {
        app.touch();
    }
    ok
}

fn set_brush(i: i32, v: f32, paint: usize) {
    ST.with(|st| {
        let b = &mut st.borrow_mut().brush;
        match i {
            0 => b.size_pct = v.clamp(SIZE_MIN, SIZE_MAX),
            1 => b.hardness = v.clamp(0.0, 1.0),
            2 => b.flow = v.clamp(0.0, 1.0),
            3 => b.erase = v >= 0.5,
            // The setting of the paint mode: the liquify tool or the colour opacity.
            4 if paint == rawgraph_core::graph::DRAW_PAINT_DISPLACEMENT => b.tool = (v.round().max(0.0) as u8).min(rawgraph_core::graph::BRUSH_TOOL_COUNT - 1),
            4 if paint == rawgraph_core::graph::DRAW_PAINT_COLOUR => b.opacity = v.clamp(0.0, 1.0),
            _ => {}
        }
    });
}

/// The paint mode of the Draw node the brush edits.
fn draw_paint(app: &App) -> usize {
    draw_target(app).map_or(rawgraph_core::graph::DRAW_PAINT_MASK, |(_, _, n, image)| n.choice("paint", image))
}

pub fn wire(ui: &MainWindow, ctx: &Shared) {
    let s = ui.global::<ControlsState>();
    let provider = ctx.borrow().provider.clone();
    ENV.with(|e| *e.borrow_mut() = Some(Env { weak: ui.as_weak(), ctx: ctx.clone(), provider }));
    ST.with(|st| st.borrow_mut().lut_gen = rawgraph_core::lut::generation());
    s.set_layer_blends(strings(&LAYER_BLEND_MODES));
    s.set_layer_fits(strings(&LAYER_FITS));
    s.set_layer_filters(strings(&LAYER_FILTERS));

    macro_rules! on {
        ($setter:ident, |$c:ident, $ui:ident $(, $a:ident)*| $body:block) => {{
            let (ctx, weak) = (ctx.clone(), ui.as_weak());
            s.$setter(move |$($a),*| {
                let (Some($ui), Ok(mut guard)) = (weak.upgrade(), ctx.try_borrow_mut()) else { return };
                let $c = &mut *guard;
                $body
            });
        }};
    }

    // Source: include subfolders (a new scan of the folder is found by the folder sync).
    on!(on_source_set_recursive, |c, ui, on| {
        if set_all_param(&mut c.app, "subfolders", if on { 1.0 } else { 0.0 }) {
            after_change(&ui, c);
        }
    });

    on!(on_source_set_order, |c, ui, order| {
        if set_all_param(&mut c.app, "order", order as f32) {
            after_change(&ui, c);
        }
    });

    // LUT. The file dialog runs before the project is borrowed (it is modal and may pump events).
    s.on_lut_pick({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move || {
            let Some(file) = rfd::FileDialog::new().set_title("Choose a LUT file").add_filter("Adobe / Resolve LUT", &["cube"]).pick_file() else { return };
            let (Some(ui), Ok(mut guard)) = (weak.upgrade(), ctx.try_borrow_mut()) else { return };
            let c = &mut *guard;
            match set_lut(&mut c.app, Some(file.to_string_lossy().into_owned())) {
                Ok(()) => {
                    pixels(&ui, c);
                    poll();
                }
                Err(e) => crate::graph_glue::say(&ui, c, e),
            }
        }
    });
    on!(on_lut_clear, |c, ui| {
        if set_lut(&mut c.app, None).is_ok() {
            pixels(&ui, c);
        }
    });
    on!(on_lut_reload, |c, ui| {
        if let Some(path) = lut_path(&c.app) {
            rawgraph_core::lut::forget(Path::new(&path));
            crate::request_render(c);
            crate::thumbs_stale(c);
            refresh(&ui, &c.app);
            poll();
        }
    });

    // Metadata Filter: the range table.
    on!(on_split_edit, |c, ui, i, field, text| {
        ST.with(|st| st.borrow_mut().ranges.edit(i.max(0) as usize, field, &text));
        commit_ranges(&ui, c);
    });
    on!(on_split_add, |c, ui| {
        ST.with(|st| st.borrow_mut().ranges.add());
        commit_ranges(&ui, c);
    });
    on!(on_split_remove, |c, ui, i| {
        ST.with(|st| st.borrow_mut().ranges.remove(i.max(0) as usize));
        commit_ranges(&ui, c);
    });
    // A click on a row's colour mark: that range is selected in the Timeline's filter mode too (#159).
    on!(on_split_select, |c, ui, i| {
        crate::timeline_filter_glue::select(&ui, c, i);
    });

    // Layer: settings of one layer (field 0 on, 1 blend, 2 opacity, 3 fit, 4 filter), add, remove.
    on!(on_layer_set, |c, ui, pos, field, v| {
        let done = with_layer(&mut c.app, |n, image| {
            let lid = n.layers().get(pos.max(0) as usize).copied();
            let field = LAYER_FIELDS.get(field.max(0) as usize).copied();
            let ok = lid.zip(field).is_some_and(|(lid, f)| n.set_param(&layer_key(lid, f), image, v));
            ((), ok)
        });
        if done.is_some() {
            light(&ui, c);
        }
    });
    on!(on_layer_text, |c, ui, pos, text| {
        let Some(v) = controls::parse_value(&text) else {
            refresh(&ui, &c.app);
            return;
        };
        let done = with_layer(&mut c.app, |n, image| {
            let lid = n.layers().get(pos.max(0) as usize).copied();
            let ok = lid.is_some_and(|lid| n.set_param(&layer_key(lid, "opacity"), image, v));
            ((), ok)
        });
        if done.is_some() {
            light(&ui, c);
        }
    });
    on!(on_layer_reset, |c, ui, pos| {
        let done = with_layer(&mut c.app, |n, image| {
            let Some(lid) = n.layers().get(pos.max(0) as usize).copied() else { return ((), false) };
            let mut any = false;
            for f in LAYER_FIELDS {
                let key = layer_key(lid, f);
                if let Some(spec) = n.param_spec(&key) {
                    any |= n.set_param(&key, image, spec.default);
                }
            }
            ((), any)
        });
        if done.is_some() {
            light(&ui, c);
        }
    });
    on!(on_layer_remove, |c, ui, pos| {
        let Some(id) = c.app.node else { return };
        let ok = c.app.project.as_mut().is_some_and(|p| {
            let lid = p.graph.node(id).and_then(|n| n.layers().get(pos.max(0) as usize).copied());
            lid.is_some_and(|lid| p.graph.remove_layer(id, lid))
        });
        if ok {
            c.app.touch();
            pixels(&ui, c);
        }
    });
    on!(on_layer_add, |c, ui| {
        let Some(id) = c.app.node else { return };
        if c.app.project.as_mut().is_some_and(|p| p.graph.add_layer(id).is_some()) {
            c.app.touch();
            pixels(&ui, c);
        }
    });

    // Draw: brush settings live here, strokes in the node.
    on!(on_draw_set, |c, ui, i, v| {
        let paint = draw_paint(&c.app);
        set_brush(i, v, paint);
        refresh(&ui, &c.app);
    });
    on!(on_draw_text, |c, ui, i, text| {
        if let Some(v) = controls::parse_value(&text) {
            let paint = draw_paint(&c.app);
            set_brush(i, v, paint);
        }
        refresh(&ui, &c.app);
    });
    on!(on_draw_undo, |c, ui| {
        if strokes_set(&mut c.app, |s| {
            s.pop();
        }) {
            pixels(&ui, c);
        }
    });
    on!(on_draw_clear, |c, ui| {
        ST.with(|st| st.borrow_mut().brush.confirm_clear = true);
        refresh(&ui, &c.app);
    });
    on!(on_draw_clear_yes, |c, ui| {
        ST.with(|st| st.borrow_mut().brush.confirm_clear = false);
        if strokes_set(&mut c.app, Vec::clear) {
            pixels(&ui, c);
        } else {
            refresh(&ui, &c.app);
        }
    });
    on!(on_draw_clear_cancel, |c, ui| {
        ST.with(|st| st.borrow_mut().brush.confirm_clear = false);
        refresh(&ui, &c.app);
    });

    // Capture EV: the absolute EV100 of the image sets this node's change.
    on!(on_capture_ev_set, |c, ui, v| {
        set_capture_ev(&ui, c, v);
    });
    on!(on_capture_ev_text, |c, ui, text| {
        match controls::parse_value(&text) {
            Some(v) => set_capture_ev(&ui, c, v),
            None => refresh(&ui, &c.app),
        }
    });

    // Publish a parameter (or the whole node) on the group the node is in.
    on!(on_publish_picked, |c, ui, i| {
        let Some(action) = ST.with(|st| st.borrow().publish.get(i.max(0) as usize).copied()) else { return };
        let Some(id) = c.app.node else { return };
        let Some(p) = c.app.project.as_mut() else { return };
        let Some(group) = p.graph.parent_of(id) else { return };
        let done = match action {
            Publish::Nothing => return,
            Publish::Node => p.graph.publish_node(group, id, None).map(|_| ()),
            Publish::Param(name) => p.graph.publish_param(group, id, name, None).map(|_| ()),
            Publish::Unpublish(index) => p.graph.unpublish_param(group, index),
        };
        match done {
            Ok(()) => {
                c.app.touch();
                after_change(&ui, c);
            }
            Err(e) => crate::graph_glue::say(&ui, c, e.to_string()),
        }
    });

    on!(on_wb_relative_picked, |c, ui, relative| {
        if c.app.set_wb_params(&[("wb_relative", if relative { 1.0 } else { 0.0 })]).is_some() {
            crate::graph_glue::graph_edited(&ui, c);
            crate::thumbs_stale(c);
        }
    });

    // White Balance: a click on the icon row (slot -> stored mode). One edit, one undo step.
    on!(on_wb_pick, |c, ui, slot| {
        let Some(mode) = controls::WB_SLOTS.get(slot.max(0) as usize).copied() else { return };
        if c.app.pick_wb_mode(mode) {
            crate::graph_glue::graph_edited(&ui, c);
            crate::thumbs_stale(c);
        }
    });

    // Lift / Gamma / Gain: Reset of the group whose heading is row `i`.
    on!(on_wheel_reset, |c, ui, i| {
        let rows = c.app.params();
        let Some(row) = rows.get(i.max(0) as usize).filter(|r| r.kind == 5) else { return };
        if reset_wheel(&mut c.app, row.name) {
            crate::request_render(c);
            crate::thumbs_stale(c);
            crate::refresh_params(&ui, &c.app);
        }
    });

    // Group edit mode: intensity-map input of a slider, reorder and rename the published entries.
    on!(on_group_add_picked, |c, ui, i| {
        // Entry 0 is the heading of the list.
        let Some(node) = ST.with(|st| usize::try_from(i).ok().and_then(|i| i.checked_sub(1)).and_then(|k| st.borrow().group_add.get(k).copied())) else { return };
        match c.app.add_group_section(node) {
            Ok(true) => after_change(&ui, c),
            Ok(false) => {}
            Err(e) => crate::graph_glue::say(&ui, c, e),
        }
    });
    on!(on_group_drop, |c, ui, from, to| {
        if c.app.drop_group_entry(from.max(0) as usize, to.max(0) as usize) {
            after_change(&ui, c);
        }
    });
    // Individual mode: the image inherits the All values again.
    on!(on_own_reset, |c, ui| {
        if reset_this_image(&mut c.app) {
            crate::graph_glue::graph_edited(&ui, c);
            crate::thumbs_stale(c);
        }
    });
    on!(on_group_input, |c, ui, index| {
        match c.app.toggle_group_input(index.max(0) as usize) {
            Ok(true) => after_change(&ui, c),
            Ok(false) => {}
            Err(e) => crate::graph_glue::say(&ui, c, e),
        }
    });
    on!(on_group_move, |c, ui, published, dir| {
        if c.app.move_group_entry(published.max(0) as usize, dir) {
            after_change(&ui, c);
        }
    });
    on!(on_group_rename_entry, |c, ui, published, label| {
        if c.app.rename_group_entry(published.max(0) as usize, &label) {
            after_change(&ui, c);
        }
    });
}

/// Stores the range table when it is valid and changed; the message says what is wrong otherwise.
fn commit_ranges(ui: &MainWindow, c: &mut Ctx) {
    let Some(rows) = ST.with(|st| st.borrow_mut().ranges.commit()) else {
        refresh(ui, &c.app);
        return;
    };
    let Some(image) = c.app.image else { return };
    let ok = node_mut(&mut c.app).filter(|n| n.kind == NodeKind::MetadataSplit).is_some_and(|n| n.set_data(image, Some(NodeData::Ranges(rows.clone()))));
    ST.with(|st| st.borrow_mut().ranges.applied(rows, ok));
    if ok {
        c.app.touch();
        after_change(ui, c);
    } else {
        refresh(ui, &c.app);
    }
}

fn set_capture_ev(ui: &MainWindow, c: &mut Ctx, absolute: f32) {
    let (Some(id), Some(image)) = (c.app.node, c.app.image) else { return };
    let Some(g) = c.app.graph() else { return };
    let ev = c.app.project.as_ref().and_then(|p| p.image(image)).and_then(|e| e.capture.ev100());
    if !g.node(id).is_some_and(|n| n.kind == NodeKind::Exposure && n.choice("ev_mode", image) == 1) || ev.is_none() {
        return;
    }
    let v = ev.unwrap_or_default();
    // `capture_ev_delta` sums the stored deltas, so the stored own share comes off it.
    let own = g.node(id).map_or(0.0, |n| n.param("ev", image));
    let upstream = g.capture_ev_delta(id, image) - own;
    let delta = controls::delta_for_absolute(v, upstream, absolute);
    if param_node_mut(&mut c.app).is_some_and(|n| n.set_param("ev", image, delta)) {
        c.app.touch();
        light(ui, c);
        // The generic "EV change" slider shows the same value.
        crate::refresh_params(ui, &c.app);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const IMG: ImageId = ImageId(1);

    #[test]
    fn lut_file_is_set_for_all_and_cleared_per_mode() {
        let mut g = Graph::new();
        let lut = g.add_node(NodeKind::Lut, [0.0, 0.0]);
        assert_eq!(set_lut_file(&mut g, lut, IMG, Some("D:/looks/warm.cube".to_owned())), Ok(()));
        assert_eq!(rawgraph_core::lut_file(g.node(lut).unwrap(), ImageId(7)), Some("D:/looks/warm.cube"), "All mode: every image");
        // Individual mode: removing stores "no LUT" for this image, the others keep the file.
        g.node_mut(lut).unwrap().mode = Mode::Individual;
        assert_eq!(set_lut_file(&mut g, lut, IMG, None), Ok(()));
        assert_eq!(rawgraph_core::lut_file(g.node(lut).unwrap(), IMG), None);
        assert_eq!(rawgraph_core::lut_file(g.node(lut).unwrap(), ImageId(2)), Some("D:/looks/warm.cube"));
        // All mode: removing removes the data.
        g.node_mut(lut).unwrap().mode = Mode::All;
        assert_eq!(set_lut_file(&mut g, lut, IMG, None), Ok(()));
        assert_eq!(rawgraph_core::lut_file(g.node(lut).unwrap(), IMG), None);
        let source = g.add_node(NodeKind::Source, [0.0, 0.0]);
        assert!(set_lut_file(&mut g, source, IMG, None).is_err(), "not a LUT node");
        assert!(set_lut_file(&mut g, lut, IMG, Some("x".repeat(2000))).is_err(), "too long");
    }

    #[test]
    fn layer_stack_lists_the_top_first_and_marks_the_lowest_connected_as_canvas() {
        let mut g = Graph::new();
        let a = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let layer = g.add_node(NodeKind::Layer, [0.0, 0.0]);
        g.add_layer(layer).unwrap();
        g.connect(a, layer, 1).unwrap();
        g.connect(a, layer, 2).unwrap();
        let items = layer_items(&g, layer, IMG);
        assert_eq!(items.iter().map(|l| l.pos).collect::<Vec<_>>(), [2, 1, 0], "top layer first");
        assert_eq!(items.iter().map(|l| l.title.to_string()).collect::<Vec<_>>(), ["Layer 3 (top)", "Layer 2", "Layer 1 (bottom)"]);
        assert_eq!(items.iter().filter(|l| l.bottom).map(|l| l.pos).collect::<Vec<_>>(), [1], "the lowest connected layer");
        assert!(items.iter().all(|l| l.active && l.removable && !l.modified && l.opacity == 1.0));
        // A change marks the layer and is read back.
        let lid = g.node(layer).unwrap().layers()[2];
        g.node_mut(layer).unwrap().set_param(&layer_key(lid, "blend"), IMG, 3.0);
        g.node_mut(layer).unwrap().set_param(&layer_key(lid, "opacity"), IMG, 0.25);
        let top = &layer_items(&g, layer, IMG)[0];
        assert!(top.modified && top.blend == 3 && (top.opacity - 0.25).abs() < 1e-6);
        assert_eq!(top.opacity_text.to_string(), "0.25");
        // Not a Layer node: nothing.
        assert!(layer_items(&g, a, IMG).is_empty());
    }

    #[test]
    fn publish_list_offers_the_node_and_its_parameters_and_marks_published_ones() {
        let mut g = Graph::new();
        let exp = g.add_node(NodeKind::Exposure, [0.0, 0.0]);
        let group = g.group_nodes(&[exp], "Mine").unwrap();
        let (labels, actions) = publish_view(&g, exp, IMG).expect("the node is in a group");
        assert_eq!(labels[0], "Publish to group \"Mine\"\u{2026}");
        assert_eq!(actions[0], Publish::Nothing);
        assert_eq!(actions[1], Publish::Node);
        assert!(actions.contains(&Publish::Param("ev")));
        g.publish_param(group, exp, "ev", None).unwrap();
        let (labels, actions) = publish_view(&g, exp, IMG).unwrap();
        let i = actions.iter().position(|a| matches!(a, Publish::Unpublish(_))).expect("ev is published");
        assert!(labels[i].starts_with("Unpublish "), "a published entry offers to unpublish it: {}", labels[i]);
        assert!(labels.iter().all(|l| !l.contains('\u{2713}')), "no check-mark glyph (the UI font has none)");
        assert_eq!(labels.len(), actions.len());
        // A node outside every group has no publish list.
        let free = g.add_node(NodeKind::Exposure, [0.0, 0.0]);
        assert!(publish_view(&g, free, IMG).is_none());
    }

    #[test]
    fn draw_without_input_uses_its_own_identity() {
        let mut g = Graph::new();
        let draw = g.add_node(NodeKind::Draw, [0.0, 0.0]);
        assert_eq!(draw_image(&g, draw, IMG), ImageId(u64::MAX - draw.0));
        let src = g.add_node(NodeKind::Source, [0.0, 0.0]);
        g.connect(src, draw, 0).unwrap();
        assert_eq!(draw_image(&g, draw, IMG), IMG);
    }

    #[test]
    fn reset_this_image_drops_only_that_images_own_values() {
        let mut g = Graph::new();
        let id = g.add_node(NodeKind::Exposure, [0.0, 0.0]);
        let n = g.node_mut(id).unwrap();
        n.set_param("ev", ImageId(0), 0.5);
        assert!(!reset_image(n, IMG), "All mode: nothing to reset");
        n.mode = Mode::Individual;
        n.set_param("ev", IMG, 2.0);
        n.set_param("ev", ImageId(2), -1.0);
        assert!(reset_image(n, IMG));
        assert!(!n.has_individual(IMG) && n.has_individual(ImageId(2)));
        assert_eq!(n.individual_count(), 1);
        assert!(!reset_image(n, IMG), "already inherits");
    }

    #[test]
    fn brush_defaults_stay_inside_the_slider_range() {
        let b = Brush::default();
        assert!(b.size_pct >= SIZE_MIN && b.size_pct <= SIZE_MAX);
        assert!(!b.erase && !b.confirm_clear);
    }
}
