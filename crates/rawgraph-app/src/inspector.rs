//! Inspector: parameters of the selected node for the selected image, plus the
//! view-only display settings.

use eframe::egui::{self, Color32, RichText};
use rawgraph_core::{CaptureInfo, ImageId, Mode, NodeId, NodeKind};

use crate::develop;
use crate::groups::{self, is_changed, ParamGroup};
use crate::node_ui;
use crate::session::Session;

pub fn format_ev(v: Option<f32>) -> String {
    v.map_or_else(|| "unknown".to_owned(), |v| format!("{v:+.2}"))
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

#[cfg(test)]
fn capture_summary(c: &CaptureInfo) -> String {
    let iso = c.iso.map_or("ISO ?".to_owned(), |v| format!("ISO {v:.0}"));
    let shutter = c.shutter_s.map_or("? s".to_owned(), |t| {
        if t > 0.0 && t < 1.0 {
            format!("1/{:.0} s", 1.0 / t)
        } else {
            format!("{t:.1} s")
        }
    });
    let aperture = c.aperture.filter(|v| *v > 0.0).map_or("f/?".to_owned(), |n| format!("f/{n:.1}"));
    format!("{iso}  {shutter}  {aperture}")
}

/// True if the selected image is a JPEG/PNG/TIFF (already developed).
fn is_rendered(session: &Session) -> bool {
    session.current_entry().is_some_and(|e| rawgraph_io::source_kind(&e.path) == Some(rawgraph_io::SourceKind::Rendered))
}

pub fn show(ui: &mut egui::Ui, session: &mut Session) {
    show_with(ui, session, |_| {});
}

/// `show`, with `leading` laid out at the top of the scrolled content (tests use it to inject an oversized child).
fn show_with(ui: &mut egui::Ui, session: &mut Session, leading: impl FnOnce(&mut egui::Ui)) {
    // A vertical-only ScrollArea grows to its widest child, and the resizable
    // right panel then adopts that width. Scrolling both axes makes the viewport
    // a hard boundary; the panel divider stays the only way to change the width.
    let mut area = egui::ScrollArea::both().auto_shrink([false, false]);
    if let Some(y) = session.inspector_scroll {
        // `--inspector-scroll`: screenshots of a long inspector.
        area = area.vertical_scroll_offset(y);
    }
    area.show(ui, |ui| {
        leading(ui);
        let develop_selected = session.selected_node.and_then(|id| session.project.graph.node(id)).is_some_and(|n| n.kind == NodeKind::Develop);
        if is_rendered(session) && !develop_selected {
            ui.group(|ui| {
                ui.label(
                    RichText::new("Rendered source (JPEG/PNG/TIFF): limited latitude, white balance is already baked in. Highlights that are clipped cannot be recovered.")
                        .color(Color32::from_rgb(235, 190, 120)),
                );
                profile_line(ui, session);
            });
            ui.add_space(6.0);
        }
        node_section(ui, session);
    });
}

/// "Colour profile: ..." for the selected rendered image, once its proxy has been decoded.
pub fn profile_line(ui: &mut egui::Ui, session: &Session) {
    if !is_rendered(session) {
        return;
    }
    if let Some(profile) = session.provider.profile_of(session.current_image()) {
        let (text, warn) = profile_text(&profile);
        let rich = RichText::new(text);
        ui.label(if warn { rich.color(Color32::from_rgb(255, 170, 90)) } else { rich.weak() });
    }
}

/// Text for an embedded colour profile and whether it deserves a warning.
pub fn profile_text(profile: &rawgraph_io::InputProfile) -> (String, bool) {
    use rawgraph_io::InputProfile;
    match profile {
        InputProfile::Untagged => ("Colour profile: untagged \u{2014} treated as sRGB".to_owned(), false),
        InputProfile::Srgb => ("Colour profile: sRGB".to_owned(), false),
        InputProfile::Matrix(name) => (format!("Colour profile: {name}"), false),
        InputProfile::UnsupportedTreatedAsSrgb(why) => (format!("Warning: the embedded colour profile cannot be used ({why}); the file is read as sRGB, so its colours may be off"), true),
    }
}

fn node_section(ui: &mut egui::Ui, session: &mut Session) {
    let image_name = session.current_entry().map(crate::testimages::display_name).unwrap_or_default();
    let Some(id) = session.selected_node.filter(|id| session.project.graph.node(*id).is_some()) else {
        ui.heading("Controls");
        ui.label(RichText::new("Select a node in the graph to edit its parameters.").weak());
        return;
    };
    let kind = session.project.graph.node(id).map_or(NodeKind::Source, |n| n.kind);
    if kind == NodeKind::Group {
        group_section(ui, session, id);
        return;
    }
    let image = if kind == NodeKind::Draw { session.draw_image(id, session.current_image()) } else { session.current_image() };
    ui.heading(kind.label());
    if session.node_sel.len() > 1 {
        ui.label(RichText::new(format!("{} nodes selected", session.node_sel.len())).color(Color32::from_rgb(255, 210, 90)));
    }
    ui.label(RichText::new(format!("Node {} | image: {}", id.0, image_name)).weak());
    ui.add_space(4.0);

    let specs = kind.params();
    if specs.is_empty() {
        ui.label(RichText::new("This node has no parameters.").weak());
    } else {
        // All | Individual toggle. Switching only changes the mode; the core keeps all values.
        // A Source and a Merge only have collection-level settings, which cannot differ per image.
        let mut mode = session.project.graph.node(id).map_or(Mode::All, |n| n.mode);
        let before = mode;
        if session.project.graph.parent_of(id).is_none() && !matches!(kind, NodeKind::Source | NodeKind::Merge) {
            ui.horizontal(|ui| {
                ui.label("Mode");
                ui.selectable_value(&mut mode, Mode::All, "All").on_hover_text("One set of values for every image");
                ui.selectable_value(&mut mode, Mode::Individual, "Individual")
                    .on_hover_text("Values stored per image; images without their own values inherit the All values");
            });
        }
        if mode != before {
            session.set_mode(id, mode);
        }
        ui.add_space(4.0);

        let (grouped, rest) = groups::param_groups(kind);
        if kind == NodeKind::Transform {
            // The crop tool comes first: its aspect combo belongs next to the picture.
            let size = source_size(session, id, image);
            crate::tool_panels::crop_section(ui, session, id, size);
            // The result sizes sit right under the crop tool, where they are always in view.
            transform_size_line(ui, session, id, image);
        }
        if kind == NodeKind::Develop {
            develop_section(ui, session, id, image, &grouped, &rest);
        } else if kind == NodeKind::ColorWheels {
            for group in &grouped {
                wheel_group_ui(ui, session, id, image, group);
            }
        } else if kind == NodeKind::Source {
            node_ui::source_section(ui, session, id);
        } else if kind == NodeKind::Merge {
            node_ui::merge_rule_section(ui, session, id);
        } else if kind == NodeKind::Layer {
            node_ui::layer_section(ui, session, id, image);
        } else if kind == NodeKind::Export {
            node_ui::export_section(ui, session, id, image);
        } else if kind == NodeKind::LensManual {
            if let Some(spec) = kind.param_spec("mode") {
                ui.label("Correction");
                param_widget_opts(ui, session, id, spec, image, false);
            }
            node_ui::lens_status_ui(ui, session, id, image);
            ui.add_space(4.0);
            let auto = session.project.graph.node(id).is_some_and(|n| n.choice("mode", image) == 1);
            ui.label(RichText::new(if auto { "Fine-tuning" } else { "Manual correction" }).strong());
            for name in rest.iter().filter(|n| **n != "mode") {
                if let Some(spec) = kind.param_spec(name) {
                    param_widget(ui, session, id, spec, image);
                }
            }
        } else {
            let keyword_measure = matches!(kind, NodeKind::MetadataFilter | NodeKind::MetadataSplit)
                && session.project.graph.node(id).is_some_and(|n| n.choice("measure", image) == rawgraph_core::Measure::Keyword as usize);
            for name in rest {
                if kind == NodeKind::NormalMap {
                    let model = session.project.graph.node(id).is_some_and(|n| n.choice("source", image) == 0);
                    if (model && matches!(name, "strength" | "smoothing" | "flip_y")) || (!model && name == "detail") { continue; }
                }
                // The Keyword measure has no numeric range; the numeric measures have no keyword test.
                if matches!(kind, NodeKind::MetadataFilter | NodeKind::MetadataSplit) && ((keyword_measure && matches!(name, "min" | "max" | "missing")) || (!keyword_measure && name == "keyword_op")) {
                    continue;
                }
                if kind == NodeKind::Generator && name.starts_with("solid_") {
                    if name == "solid_r" && session.project.graph.node(id).is_some_and(|n| n.choice("type", image) == 3) {
                        let names = ["solid_r", "solid_g", "solid_b"];
                        let node = session.project.graph.node(id).unwrap();
                        let original = names.map(|name| node.param(name, image));
                        let mut rgb = original;
                        ui.horizontal(|ui| {
                            let label = ui.label("Colour");
                            if crate::color_picker::show(ui, egui::Id::unique(("solid_colour", id.0)), &mut rgb) {
                                for (name, value) in names.into_iter().zip(rgb) { session.set_param_selected(id, image, name, value); }
                            }
                            if let Some(spec) = kind.param_spec("solid_r") { publish_menu(&label, session, id, spec); }
                        });
                    }
                    continue;
                }
                if kind == NodeKind::Generator {
                    let Some(node) = session.project.graph.node(id) else { continue };
                    let ty = node.choice("type", image);
                    if (ty != 0 && (name == "vertical" || name.starts_with("gradient_") || name.starts_with("ramp_")))
                        || (ty != 1 && name == "seed") || (ty != 2 && matches!(name, "cell_size" | "invert"))
                        || (ty == 0 && node.choice("gradient_style", image) != 1 && matches!(name, "gradient_scale_y" | "gradient_frame_axes"))
                        || (ty == 0 && node.choice("gradient_style", image) == 1 && name == "vertical")
                        || (name == "ramp_smoothness" && node.choice("ramp_interpolation", image) != 1) { continue; }
                }
                if kind == NodeKind::Generator && (name.starts_with("start_") || name.starts_with("end_") || (name.starts_with("ramp_") && !matches!(name, "ramp_interpolation" | "ramp_smoothness" | "ramp_dither"))) { continue; }
                if kind == NodeKind::Blur && name == "angle" && !session.project.graph.node(id).is_some_and(|n| n.choice("kernel", image) == 3) {
                    continue;
                }
                // The tabs of the curves editor choose the channel.
                if kind == NodeKind::PointCurve && name == "channel" {
                    continue;
                }
                if kind == NodeKind::Generator && session.project.graph.node(id).is_some_and(|n| n.choice("gradient_style", image) == 1) && name == "gradient_scale_y" { continue; }
                if kind == NodeKind::Generator && session.project.graph.node(id).is_some_and(|n| n.choice("gradient_style", image) == 1) && name == "gradient_scale" {
                    param_pair(ui, session, id, ["gradient_scale", "gradient_scale_y"], ["Scale (%)", "X", "Y"], image);
                    continue;
                }
                if kind == NodeKind::Generator && name == "gradient_center_y" { continue; }
                if kind == NodeKind::Generator && name == "gradient_center_x" {
                    param_pair(ui, session, id, ["gradient_center_x", "gradient_center_y"], ["Center (%)", "X", "Y"], image);
                    continue;
                }
                if let Some(spec) = kind.param_spec(name) {
                    param_widget(ui, session, id, spec, image);
                }
            }
            for group in &grouped {
                group_ui(ui, session, id, image, group);
            }
        }
        if kind == NodeKind::Clarity {
            ui.add_space(6.0);
            ui.label(RichText::new(CLARITY_NOTE).weak());
        }
        if kind == NodeKind::NoiseReduction && session.project.graph.node(id).is_some_and(|n| n.toggle("iso_adaptive", image)) {
            let iso = session.current_entry().and_then(|e| e.capture.iso);
            ui.label(RichText::new(groups::iso_scale_line(iso)).monospace());
            ui.label(RichText::new("The strength is scaled with the capture ISO of this image (tuned at ISO 2500).").weak());
        }
        if kind == NodeKind::Sharpen {
            ui.add_space(6.0);
            ui.label(RichText::new("Sharpening may appear weaker in a reduced preview than in the full-size export. Zoom in to inspect detail, and check the export.").color(Color32::from_rgb(235, 190, 120)));
        }

        let node = session.project.graph.node(id);
        if let (Some(node), Mode::Individual) = (node, mode) {
            ui.add_space(6.0);
            let has = node.has_individual(image);
            let count = node.individual_count();
            ui.group(|ui| {
                if has {
                    ui.label(RichText::new("This image has its own values.").color(Color32::from_rgb(255, 196, 120)));
                } else {
                    ui.label(RichText::new("This image inherits the All values; moving a slider gives it its own.").weak());
                }
                ui.label(format!("{count} image{} adjusted", if count == 1 { "" } else { "s" }));
                if ui.add_enabled(has, egui::Button::new("Reset this image")).clicked() {
                    let targets = session.edit_targets(id, image);
                    if let Some(n) = session.project.graph.node_mut(id) {
                        for t in targets {
                            n.clear_individual(t);
                        }
                    }
                }
            });
        }
    }

    match kind {
        NodeKind::Generator if session.project.graph.node(id).is_some_and(|n| n.choice("type", image) == 0) => crate::gradient_editor::show(ui, session, id),
        NodeKind::PointCurve => crate::curve_editor::show(ui, session, id),
        NodeKind::Draw => crate::tool_panels::brush_section(ui, session, id),
        NodeKind::WhiteBalance => {
            ui.add_space(6.0);
            crate::tool_panels::wb_picker_button(ui, session, id);
        }
        NodeKind::MetadataSplit => crate::tool_panels::split_section(ui, session, id),
        NodeKind::Lut => node_ui::lut_section(ui, session, id, image),
        _ => {}
    }
    if kind == NodeKind::MetadataFilter {
        filter_section(ui, session, id, image);
    }
    if kind == NodeKind::Merge {
        merge_section(ui, session, id);
    }
    if kind == NodeKind::CaptureEv {
        capture_section(ui, session, id);
    }
    if kind == NodeKind::Blur {
        ui.add_space(8.0);
        ui.label(RichText::new("High pass: 0.5 + input − low pass (unclipped RGB); alpha is unchanged.").weak());
        ui.label(RichText::new("Add Input can expose Radius as a full-range intensity map or Direction (hue) for Motion Blur.").weak());
    }
}

/// What the Clarity / Texture inspector says about where the node runs.
pub const CLARITY_NOTE: &str = "Clarity and Texture are calculated on the CPU; nodes after them still use the GPU.";

/// One group of Lift / Gamma / Gain: master slider, red / green / blue sliders, a swatch with the
/// direction of the tint, and "Reset group".
fn wheel_group_ui(ui: &mut egui::Ui, session: &mut Session, id: NodeId, image: ImageId, group: &ParamGroup) {
    let kind = NodeKind::ColorWheels;
    let (changed, tint) = match session.project.graph.node(id) {
        Some(n) => {
            let c = ["_r", "_g", "_b"].map(|suffix| {
                let name = group.names.iter().find(|x| x.ends_with(suffix)).copied().unwrap_or("");
                n.param(name, image)
            });
            let range = group.names.last().and_then(|name| kind.param_spec(name)).map_or(1.0, |s| s.max);
            (groups::group_changed(n, image, group), groups::tint_rgb(c, range))
        }
        None => (false, [128; 3]),
    };
    ui.add_space(4.0);
    ui.group(|ui| {
        ui.set_min_width(ui.available_width());
        ui.horizontal(|ui| {
            let (r, resp) = ui.allocate_exact_size(egui::vec2(18.0, 18.0), egui::Sense::hover());
            ui.painter().rect_filled(r, 4.0, Color32::from_rgb(tint[0], tint[1], tint[2]));
            ui.painter().rect_stroke(r, 4.0, egui::Stroke::new(1.0, Color32::from_gray(150)), egui::StrokeKind::Inside);
            resp.on_hover_text("The direction of the colour tint of this group (grey: no tint).");
            let title = RichText::new(group.title.as_str()).strong();
            ui.label(if changed { title.color(Color32::from_rgb(255, 196, 120)) } else { title });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.add_enabled(changed, egui::Button::new("Reset group")).on_hover_text("Back to the defaults of this group").clicked() {
                    reset_group(session, id, image, group);
                }
            });
        });
        for name in &group.names {
            if let Some(spec) = kind.param_spec(name) {
                param_widget(ui, session, id, spec, image);
            }
        }
    });
}

/// A block of related parameters: a collapsible header with a colour swatch
/// for colour bands, a framed block otherwise.
fn group_ui(ui: &mut egui::Ui, session: &mut Session, id: NodeId, image: ImageId, group: &ParamGroup) {
    let kind = session.project.graph.node(id).map_or(NodeKind::Source, |n| n.kind);
    let changed = session.project.graph.node(id).is_some_and(|n| group.names.iter().any(|name| is_changed(n, image, name)));
    match group.swatch {
        Some(rgb) => {
            let state_id = ui.make_persistent_id(("param-group", id.0, group.title.as_str()));
            let state = egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), state_id, changed);
            state
                .show_header(ui, |ui| {
                    let (r, _) = ui.allocate_exact_size(egui::vec2(14.0, 14.0), egui::Sense::hover());
                    ui.painter().circle_filled(r.center(), 6.0, Color32::from_rgb(rgb[0], rgb[1], rgb[2]));
                    let text = RichText::new(group.title.as_str()).strong();
                    ui.label(if changed { text.color(Color32::from_rgb(255, 196, 120)) } else { text });
                    if changed {
                        ui.label(RichText::new("changed").weak().small());
                    }
                })
                .body(|ui| {
                    for name in &group.names {
                        if let Some(spec) = kind.param_spec(name) {
                            param_widget(ui, session, id, spec, image);
                        }
                    }
                });
        }
        None => {
            ui.add_space(4.0);
            ui.group(|ui| {
                ui.set_min_width(ui.available_width());
                ui.label(RichText::new(group.title.as_str()).strong());
                for name in &group.names {
                    if let Some(spec) = kind.param_spec(name) {
                        param_widget(ui, session, id, spec, image);
                    }
                }
            });
        }
    }
}

/// "Resulting size" line below the Transform parameters (preview resolution).
fn transform_size_line(ui: &mut egui::Ui, session: &Session, id: NodeId, image: ImageId) {
    let sizes = transform_result_sizes(session, id, image);
    ui.add_space(4.0);
    for line in size_lines(&sizes) {
        ui.label(RichText::new(line).monospace());
    }
}

/// What the Crop / Rotate node makes of the picture, for the preview proxy and for the file at
/// full resolution (both run through every Crop / Rotate node upstream first).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct ResultSizes {
    /// (result, source) at preview resolution.
    pub preview: Option<((u32, u32), (u32, u32))>,
    /// Result at full resolution.
    pub full: Option<(u32, u32)>,
}

pub fn result_sizes(graph: &rawgraph_core::Graph, node: NodeId, image: ImageId, proxy: Option<(u32, u32)>, full: Option<(u32, u32)>) -> ResultSizes {
    let through = |src: (u32, u32)| crate::frames::size_after(graph, node, image, crate::frames::size_into(graph, node, image, src));
    ResultSizes { preview: proxy.map(|p| (through(p), p)), full: full.map(through) }
}

fn transform_result_sizes(session: &Session, id: NodeId, image: ImageId) -> ResultSizes {
    result_sizes(&session.project.graph, id, image, source_size(session, id, image), session.provider.full_size_of(image).filter(|_| !session.project.graph.has_upstream_kind(id, NodeKind::Panorama)))
}

/// The lines under the Crop / Rotate parameters.
pub fn size_lines(sizes: &ResultSizes) -> Vec<String> {
    let preview = match sizes.preview {
        Some(((w, h), (sw, sh))) => format!("Resulting size: {w} x {h} px (preview; source {sw} x {sh} px)"),
        None => "Resulting size: shown once the image is loaded".to_owned(),
    };
    let full = match sizes.full {
        Some((w, h)) => format!("full size: {w} x {h} px"),
        None => "full size: shown once the image is loaded".to_owned(),
    };
    vec![preview, full]
}

/// Pixel size of the decoded proxy of `image`, if it is in memory (the UI thread never decodes).
fn source_size(session: &Session, node: NodeId, image: ImageId) -> Option<(u32, u32)> {
    use rawgraph_engine::ImageProvider;
    if session.project.graph.has_upstream_kind(node, NodeKind::Panorama) || !session.provider.is_cached(image) {
        return None;
    }
    let src = session.provider.image(image).ok()?;
    Some((src.width(), src.height()))
}

/// The Develop inspector: white balance and baseline exposure blocks.
fn develop_section(ui: &mut egui::Ui, session: &mut Session, id: NodeId, image: ImageId, groups_: &[ParamGroup], rest: &[&'static str]) {
    use rawgraph_core::BaselineSource;
    let capture = session.current_entry().map(|e| e.capture.clone());
    let rendered = is_rendered(session);
    let settings = session.project.graph.node(id).map(|n| rawgraph_core::develop_settings(n, image, capture.as_ref()));
    let custom = session.project.graph.node(id).is_some_and(|n| n.choice("wb", image) == 1);
    let (source, baseline, total) = settings.as_ref().map_or((BaselineSource::Off, 0.0, 0.0), |s| (s.baseline_source, s.baseline_ev, s.gain_ev));
    let view = develop::develop_view(custom, capture.as_ref(), rendered, source, baseline, total);
    let kind = NodeKind::Develop;

    for group in groups_ {
        match group.title.as_str() {
            "Tone" => group_frame(ui, session, id, image, group, |ui, session| {
                for name in &group.names {
                    if let Some(spec) = kind.param_spec(name) {
                        param_widget(ui, session, id, spec, image);
                    }
                }
            }),
            "Colour" => group_frame(ui, session, id, image, group, |ui, session| {
                if let Some(spec) = kind.param_spec("wb") {
                    ui.label("White balance");
                    param_widget_opts(ui, session, id, spec, image, false);
                }
                let now_custom = session.project.graph.node(id).is_some_and(|n| n.choice("wb", image) == 1);
                if now_custom && !custom {
                    // Just switched to Custom: start from the as-shot values so nothing jumps.
                    if let (Some(s), Some(n)) = (settings.as_ref(), session.project.graph.node_mut(id)) {
                        develop::seed_node(n, image, s.as_shot);
                    }
                }
                ui.label(RichText::new(view.as_shot.as_str()).weak());
                crate::tool_panels::wb_picker_button(ui, session, id);
                if now_custom {
                    for name in ["temperature", "tint"] {
                        if let Some(spec) = kind.param_spec(name) {
                            param_widget(ui, session, id, spec, image);
                        }
                    }
                }
                if let Some(note) = view.rendered_note {
                    ui.label(RichText::new(note).color(Color32::from_rgb(235, 190, 120)));
                    profile_line(ui, session);
                }
                for name in ["vibrance", "saturation"] {
                    if let Some(spec) = kind.param_spec(name) {
                        param_widget(ui, session, id, spec, image);
                    }
                }
            }),
            _ => {},
        }
    }
    // Ungrouped Develop settings (the Legacy tone toggle) sit at the very bottom.
    ui.add_space(4.0);
    for name in rest {
        if let Some(spec) = kind.param_spec(name) {
            param_widget(ui, session, id, spec, image);
        }
    }
}

/// Sets every parameter of `group` back to its default (one undo step).
pub fn reset_group(session: &mut Session, id: NodeId, image: ImageId, group: &ParamGroup) {
    let names: Vec<&str> = group.names.clone();
    session.reset_params_selected(id, image, &names);
}

/// A framed block of parameters with its title and a "Reset" button that sets the whole group back.
fn group_frame(ui: &mut egui::Ui, session: &mut Session, id: NodeId, image: ImageId, group: &ParamGroup, body: impl FnOnce(&mut egui::Ui, &mut Session)) {
    let changed = session.project.graph.node(id).is_some_and(|n| groups::group_changed(n, image, group));
    ui.add_space(4.0);
    ui.group(|ui| {
        ui.set_min_width(ui.available_width());
        ui.horizontal(|ui| {
            let title = RichText::new(group.title.as_str()).strong();
            ui.label(if changed { title.color(Color32::from_rgb(255, 196, 120)) } else { title });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.add_enabled(changed, egui::Button::new("Reset")).on_hover_text("Back to the defaults of this group").clicked() {
                    reset_group(session, id, image, group);
                }
            });
        });
        body(ui, session);
    });
}

/// Which widget edits a parameter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WidgetKind {
    Slider,
    LogSlider,
    /// Numeric field for very wide ranges.
    Drag,
    Combo,
    Check,
}

/// Ranges wider than this get a numeric field instead of a slider.
const WIDE_RANGE: f32 = 5000.0;

pub fn widget_for(spec: &rawgraph_core::graph::ParamSpec) -> WidgetKind {
    use rawgraph_core::ParamKind;
    match spec.kind {
        ParamKind::Choice(_) => WidgetKind::Combo,
        ParamKind::Toggle => WidgetKind::Check,
        // Positive ranges use log scaling; ranges starting at zero use a power curve.
        ParamKind::Continuous if spec.logarithmic && spec.min >= 0.0 => WidgetKind::LogSlider,
        ParamKind::Continuous if spec.max - spec.min > WIDE_RANGE => WidgetKind::Drag,
        ParamKind::Continuous => WidgetKind::Slider,
    }
}

fn param_widget(ui: &mut egui::Ui, session: &mut Session, id: rawgraph_core::NodeId, spec: &rawgraph_core::graph::ParamSpec, image: rawgraph_core::ImageId) {
    param_widget_opts(ui, session, id, spec, image, true);
}

/// `show_label = false` leaves out the label above a combo box (the block title already says it).
fn param_widget_opts(ui: &mut egui::Ui, session: &mut Session, id: rawgraph_core::NodeId, spec: &rawgraph_core::graph::ParamSpec, image: rawgraph_core::ImageId, show_label: bool) {
    let current = session.project.graph.node(id).map_or(spec.default, |n| n.param(spec.name, image));
    let mut value = current;
    // The persisted Filter radius stays in per-mille for compatibility.
    let filter_radius = spec.name == "radius" && session.project.graph.node(id).is_some_and(|n| n.kind == NodeKind::Blur);
    let label = if filter_radius { "Radius (% of long edge)".to_owned() }
        else if spec.unit.is_empty() { spec.label.to_owned() } else { format!("{} ({})", spec.label, spec.unit) };
    let kind = widget_for(spec);
    // Angles that go all the way round get a dial that carries on past the end of the range.
    let node_kind = session.project.graph.node(id).map(|n| n.kind);
    if matches!((node_kind, spec.name), (Some(NodeKind::Generator), "gradient_angle") | (Some(NodeKind::Blur), "angle")) {
        // Same row shape as a slider: label left, value on the right edge; stacked when narrow.
        let dial_id = egui::Id::unique(("angle_dial", id.0, spec.name));
        let (min, max, default) = (spec.min, spec.max, spec.default);
        let sensed = |ui: &mut egui::Ui| ui.add(egui::Label::new(label.clone()).sense(egui::Sense::click())).on_hover_text("Double-click to reset to the default");
        let label_resp = if fits_inline(ui, &label) {
            ui.horizontal(|ui| {
                let label_resp = sensed(ui);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| crate::angle_dial::show(ui, dial_id, &mut value, min..=max, default, &label_resp, EDITOR_WIDTH));
                label_resp
            }).inner
        } else {
            let label_resp = sensed(ui);
            ui.horizontal(|ui| ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| crate::angle_dial::show(ui, dial_id, &mut value, min..=max, default, &label_resp, EDITOR_WIDTH)));
            label_resp
        };
        publish_menu(&label_resp, session, id, spec);
        if (value - current).abs() > f32::EPSILON {
            session.set_param_selected(id, image, spec.name, value);
        }
        return;
    }
    // The widget a right-click on opens the "Publish to group" menu.
    let menu_resp: Option<egui::Response>;
    match kind {
        WidgetKind::Check => {
            let mut on = current >= 0.5;
            let r = ui.checkbox(&mut on, label);
            if r.changed() {
                value = if on { 1.0 } else { 0.0 };
            }
            menu_resp = Some(r);
        }
        WidgetKind::Combo => {
            let rawgraph_core::ParamKind::Choice(options) = spec.kind else { return };
            let mut idx = (current.max(0.0).round() as usize).min(options.len().saturating_sub(1));
            if let Some(swatch) = session.project.graph.node(id).and_then(|n| crate::icons::swatch_for(n.kind, spec.name)) {
                let label_resp = ui.label(label.clone());
                let (changed, _) = crate::icons::swatch_row(ui, options, &mut idx, swatch);
                if changed { value = idx as f32; }
                publish_menu(&label_resp, session, id, spec);
                if (value - current).abs() > f32::EPSILON {
                    session.set_param_selected(id, image, spec.name, value);
                }
                return;
            }
            let label_resp = show_label.then(|| ui.label(label.clone()));
            let combo = egui::ComboBox::from_id_salt((id.0, spec.name))
                .selected_text(options.get(idx).copied().unwrap_or(""))
                .width((ui.available_width() - 8.0).max(80.0))
                .show_ui(ui, |ui| {
                    if let Some(i) = crate::dropdown::choices(ui, idx, options, &|_| None) { idx = i; }
                })
                .response;
            menu_resp = Some(combo.clone());
            match label_resp {
                Some(l) => {
                    combo.labelled_by(l.id);
                }
                None => combo.widget_info(|| egui::WidgetInfo::labeled(egui::Role::ComboBox, true, label.clone())),
            }
            value = idx as f32;
        }
        WidgetKind::Drag => {
            let label_resp = ui.label(label);
            let speed = ((current.abs() + 10.0) * 0.01).max(0.1);
            let resp = ui
                .add(egui::DragValue::new(&mut value).range(spec.min..=spec.max).speed(speed).max_decimals(2))
                .labelled_by(label_resp.id)
                .on_hover_text("Drag or type a value; double-click to reset");
            if resp.double_clicked() {
                value = spec.default;
            }
            menu_resp = Some(resp);
        }
        WidgetKind::Slider | WidgetKind::LogSlider => {
            menu_resp = Some(slider_row(ui, spec, &mut value, &label, filter_radius, kind == WidgetKind::LogSlider, false, EDITOR_WIDTH));
        }
    }
    if let Some(r) = menu_resp {
        publish_menu(&r, session, id, spec);
    }
    if (value - current).abs() > f32::EPSILON {
        session.set_param_selected(id, image, spec.name, value);
    }
}

/// Width of the numeric editor at the right end of a slider row.
const EDITOR_WIDTH: f32 = 64.0;
/// Narrowest track that still reads as a slider.
const MIN_TRACK: f32 = 48.0;
/// The same for the two halves of a paired X / Y row.
const PAIR_EDITOR_WIDTH: f32 = 56.0;
const PAIR_MIN_TRACK: f32 = 32.0;

fn label_width(ui: &egui::Ui, text: &str) -> f32 {
    ui.fonts_mut(|f| f.layout_no_wrap(text.to_owned(), egui::TextStyle::Body.resolve(ui.style()), ui.visuals().text_color()).size().x)
}

/// Whether label, a usable track and the value editor fit on one row in the width left.
fn fits_inline(ui: &egui::Ui, label: &str) -> bool {
    ui.available_width() >= label_width(ui, label) + MIN_TRACK + EDITOR_WIDTH + ui.spacing().item_spacing.x * 2.0
}

/// One slider: label, track and editable value on a single row when it fits, stacked otherwise.
/// `force_inline` keeps the row horizontal (the caller has checked the width).
#[allow(clippy::too_many_arguments)]
fn slider_row(ui: &mut egui::Ui, spec: &rawgraph_core::graph::ParamSpec, value: &mut f32, label: &str, filter_radius: bool, log: bool, force_inline: bool, editor_width: f32) -> egui::Response {
    let spacing = ui.spacing().item_spacing.x;
    let inline = force_inline || fits_inline(ui, label);
    let draw = |ui: &mut egui::Ui, value: &mut f32| {
        let label_resp = ui.add(egui::Label::new(label.to_owned()).sense(egui::Sense::click())).on_hover_text("Double-click to reset to the default");
        let width = (ui.available_width() - editor_width - spacing).max(20.0);
        if filter_radius {
            let mut percent = *value / 10.0;
            if crate::fine_slider::show_with_editor_width(ui, &mut percent, 0.0..=100.0, spec.default / 10.0, true, &label_resp, width, 3, Some(editor_width)).changed() { *value = percent * 10.0; }
        } else {
            crate::fine_slider::show_with_editor_width(ui, value, spec.min..=spec.max, spec.default, log, &label_resp, width, 3, Some(editor_width));
        }
        label_resp
    };
    if inline { ui.horizontal(|ui| draw(ui, value)).inner } else { draw(ui, value) }
}

/// Two related normalised sliders (such as a centre X / Y) side by side under one caption when
/// both fit; two ordinary rows otherwise. Each keeps its own range, default and publish menu.
fn param_pair(ui: &mut egui::Ui, session: &mut Session, id: rawgraph_core::NodeId, names: [&str; 2], labels: [&str; 3], image: rawgraph_core::ImageId) {
    let [caption, short_x, short_y] = labels;
    let short = [short_x, short_y];
    let kind = session.project.graph.node(id).map_or(NodeKind::Source, |n| n.kind);
    let (Some(sx), Some(sy)) = (kind.param_spec(names[0]), kind.param_spec(names[1])) else { return };
    let specs = [sx, sy];
    let spacing = ui.spacing().item_spacing.x;
    let need = label_width(ui, caption) + spacing + 2.0 * (label_width(ui, short[0]).max(label_width(ui, short[1])) + PAIR_MIN_TRACK + PAIR_EDITOR_WIDTH + spacing * 2.0) + spacing;
    if ui.available_width() < need {
        for spec in specs { param_widget(ui, session, id, spec, image); }
        return;
    }
    let mut values = specs.map(|s| session.project.graph.node(id).map_or(s.default, |n| n.param(s.name, image)));
    let before = values;
    let mut resps = Vec::new();
    ui.horizontal(|ui| {
        ui.label(caption);
        let half = ((ui.available_width() - spacing) / 2.0).max(0.0);
        for i in 0..2 {
            ui.allocate_ui_with_layout(egui::vec2(half, ui.spacing().interact_size.y), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                resps.push(slider_row(ui, specs[i], &mut values[i], short[i], false, false, true, PAIR_EDITOR_WIDTH));
            });
        }
    });
    for i in 0..2 {
        publish_menu(&resps[i], session, id, specs[i]);
        if (values[i] - before[i]).abs() > f32::EPSILON {
            // Like every other control: in Individual mode the edit reaches all selected photos.
            session.set_param_selected(id, image, specs[i].name, values[i]);
        }
    }
}

/// Right-click menu of a parameter: publish it on the group the node is in, or unpublish it.
fn publish_menu(resp: &egui::Response, session: &mut Session, id: rawgraph_core::NodeId, spec: &rawgraph_core::graph::ParamSpec) {
    // Own popup id: the default one (`widget id + "popup"`) is the combo box's own popup, and the
    // context menu closes it on every left click, so a dropdown could never be opened.
    egui::Popup::context_menu(resp).id(resp.id.with("publish_menu")).show(|ui| {
        let Some(group) = session.project.graph.parent_of(id) else {
            ui.add_enabled(false, egui::Button::new("Publish to group"))
                .on_disabled_hover_text("This node is not inside a group. Select nodes and press Ctrl+G to make one.");
            return;
        };
        let group_label = session.project.graph.node(group).and_then(|n| n.group()).map(|g| g.label.clone()).unwrap_or_default();
        if let Some(index) = session.project.graph.published_index(group, id, spec.name) {
            ui.label(RichText::new(format!("Published on \"{group_label}\"")).weak());
            if ui.button("Unpublish").clicked() {
                let _ = session.project.graph.unpublish_param(group, index);
                ui.close();
            }
            return;
        }
        let key = ui.make_persistent_id(("publish_label", id.0, spec.name));
        let mut text: String = ui.data_mut(|d| d.get_temp::<String>(key)).unwrap_or_else(|| spec.label.to_owned());
        ui.label("Label on the group");
        ui.add(egui::TextEdit::singleline(&mut text).desired_width(170.0));
        ui.data_mut(|d| d.insert_temp(key, text.clone()));
        if ui.add_enabled(!text.trim().is_empty(), egui::Button::new(format!("Publish to group \"{group_label}\""))).clicked() {
            let _ = session.project.graph.publish_param(group, id, spec.name, Some(&text));
            ui.data_mut(|d| d.remove_temp::<String>(key));
            ui.close();
        }
    });
}

/// Inspector of a Group node: name, ports and the published parameters, which edit the inner nodes directly.
fn group_section(ui: &mut egui::Ui, session: &mut Session, id: rawgraph_core::NodeId) {
    let image = session.current_image();
    let Some(def) = session.project.graph.node(id).and_then(|n| n.group()).cloned() else { return };
    ui.heading(&def.label);
    if session.node_sel.len() > 1 {
        ui.label(RichText::new(format!("{} nodes selected", session.node_sel.len())).color(Color32::from_rgb(255, 210, 90)));
    }
    let inside = session.project.graph.leaves_of(id).len();
    ui.label(RichText::new(format!("Group {} | {inside} node{} inside | double-click or Enter opens it", id.0, if inside == 1 { "" } else { "s" })).weak());
    if let Some(origin) = &def.origin {
        ui.label(RichText::new(format!("Inserted from the macro \"{origin}\". This group is a copy: editing the macro file does not change it.")).weak());
    }
    ui.add_space(4.0);
    if session.project.graph.parent_of(id).is_none() {
        let mut mode = session.project.graph.node(id).map_or(Mode::All, |n| n.mode);
        let before = mode;
        ui.horizontal(|ui| {
            ui.label("Mode");
            ui.selectable_value(&mut mode, Mode::All, "All");
            ui.selectable_value(&mut mode, Mode::Individual, "Individual");
        });
        if mode != before { session.set_mode(id, mode); }
    }
    ui.label("Name");
    if let Some(name) = crate::node_ui::text_field(ui, ui.make_persistent_id(("group_name", id.0)), &def.label, 220.0, "Group name") {
        let _ = session.project.graph.set_group_label(id, &name);
    }
    ui.add_space(6.0);
    ui.label(RichText::new("Published parameters").strong());
    if def.published.is_empty() {
        ui.label(RichText::new("None yet. Open the group, right-click a parameter in the Controls of an inner node and choose \"Publish to group\".").weak());
    }
    let mut unpublish: Option<usize> = None;
    for (i, p) in def.published.iter().enumerate() {
        let Some(spec) = session.project.graph.node(p.node).and_then(|n| n.kind.param_spec(&p.param)) else { continue };
        let individual = session.project.graph.node(p.node).is_some_and(|n| n.mode == Mode::Individual);
        ui.group(|ui| {
            ui.horizontal(|ui| {
                if let Some(label) = crate::node_ui::text_field(ui, ui.make_persistent_id(("published_label", id.0, i)), &p.label, 150.0, "Label") {
                    let _ = session.project.graph.rename_published(id, i, &label);
                }
                if ui.small_button("Unpublish").clicked() {
                    unpublish = Some(i);
                }
            });
            let inner = session.project.graph.node(p.node).map_or("node", |n| n.kind.label());
            ui.label(RichText::new(format!("{inner} (node {}) | {}", p.node.0, if individual { "Individual: moving the slider sets this image's own value" } else { "All" })).weak().small());
            param_widget(ui, session, p.node, spec, image);
            let supported = session.project.graph.node(p.node).is_some_and(|n| rawgraph_core::Graph::supported_parameter_inputs(n.kind).contains(&p.param.as_str()));
            if supported {
                if let Some(port) = session.project.graph.published_intensity_port(id, i) {
                    let wired = session.project.graph.input_edge(id, port).is_some();
                    let label = if wired { "Disconnect and remove intensity input" } else { "Remove intensity input" };
                    if ui.small_button(label).on_hover_text("Removes this group input and any wire crossing this boundary").clicked() {
                        let _ = session.project.graph.remove_group_port(id, true, port);
                    }
                } else {
                    let expose = ui.small_button("Expose intensity input").on_hover_text("Add an image input: black is neutral, white is the slider value");
                    let error_id = expose.id.with("intensity-error");
                    if expose.clicked() {
                        let error = session.project.graph.expose_published_intensity(id, i).err().map(|e| e.to_string());
                        ui.ctx().data_mut(|d| d.insert_temp(error_id, error));
                    }
                    if let Some(Some(error)) = ui.ctx().data(|d| d.get_temp::<Option<String>>(error_id)) {
                        ui.label(RichText::new(error).color(Color32::RED));
                    }
                    #[cfg(test)] ui.ctx().data_mut(|d| d.insert_temp(egui::Id::unique(("expose_intensity_test", id)), expose.rect));
                }
            }
        });
    }
    if let Some(i) = unpublish {
        let _ = session.project.graph.unpublish_param(id, i);
    }
    for (title, list, input) in [("Inputs", &def.inputs, true), ("Outputs", &def.outputs, false)] {
        ui.add_space(6.0);
        ui.label(RichText::new(title).strong());
        if list.is_empty() {
            ui.label(RichText::new("No ports").weak());
        }
        for (k, port) in list.iter().enumerate() {
            if let Some(label) = crate::node_ui::text_field(ui, ui.make_persistent_id(("group_port", id.0, input, k)), &port.label, 220.0, "Port name") {
                let _ = session.project.graph.set_group_port_label(id, input, k, &label);
            }
        }
    }
}

fn filter_section(ui: &mut egui::Ui, session: &mut Session, id: rawgraph_core::NodeId, image: rawgraph_core::ImageId) {
    let keyword = session.project.graph.node(id).is_some_and(|n| n.choice("measure", image) == rawgraph_core::Measure::Keyword as usize);
    if keyword {
        node_ui::keyword_filter_field(ui, session, id, image);
    }
    ui.add_space(8.0);
    ui.group(|ui| match session.collection.filters.get(&id) {
        Some(s) if keyword => {
            ui.label(RichText::new(filter_text(s)).strong());
            ui.label(RichText::new("Keeps images with a keyword that contains the text (any part of the path, upper and lower case alike), or, with \"does not contain\", images without one. Images without keywords contain nothing.").weak());
        }
        Some(s) => {
            ui.label(RichText::new(filter_text(s)).strong());
            ui.label(RichText::new("Keeps images whose metadata value lies in the range. Images without the value follow the Missing metadata option.").weak());
        }
        None => {
            ui.label(RichText::new("Counting images...").weak());
        }
    });
}

/// "matches n of m (k without metadata)"
pub fn filter_text(s: &crate::collection::FilterStats) -> String {
    use crate::collection::with_thousands as th;
    format!("matches {} of {} ({} without metadata)", th(s.matching), th(s.reaching), th(s.missing))
}

fn merge_section(ui: &mut egui::Ui, session: &Session, id: rawgraph_core::NodeId) {
    ui.add_space(8.0);
    ui.group(|ui| {
        ui.label(RichText::new("Merge: an image comes from the first input that has it").strong());
        match session.collection.merges.get(&id) {
            Some(s) => {
                for line in merge_lines(s) {
                    ui.label(line);
                }
            }
            None => {
                ui.label(RichText::new("Counting images...").weak());
            }
        }
    });
}

pub fn merge_lines(s: &crate::collection::MergeStats) -> Vec<String> {
    use crate::collection::with_thousands as th;
    let mut v: Vec<String> = ["A", "B", "C", "D"].iter().zip(s.supplied).map(|(n, c)| format!("Input {n} supplies {} image(s)", th(c))).collect();
    v.push(format!("{} duplicate(s) resolved by port order", th(s.duplicates)));
    v.push(format!("{} image(s) in total", th(s.total)));
    v
}

fn capture_section(ui: &mut egui::Ui, session: &mut Session, id: rawgraph_core::NodeId) {
    let Some(entry) = session.current_entry() else { return };
    let image = entry.id;
    let c = entry.capture.clone();
    let ev = c.ev100();
    let delta = session.project.graph.capture_ev_delta(id, image);
    let upstream = develop::upstream_delta(&session.project.graph, id, image);
    let mut new_delta = None;
    ui.add_space(8.0);
    ui.group(|ui| {
        ui.set_min_width(ui.available_width());
        ui.label(RichText::new("Capture exposure value").strong());
        egui::Grid::new("capture_grid").num_columns(2).spacing([14.0, 3.0]).show(ui, |ui| {
            ui.label("EV100 (capture)");
            ui.label(RichText::new(format_ev(ev)).monospace());
            ui.end_row();
            ui.label("ISO");
            ui.label(c.iso.map_or("missing".to_owned(), |v| format!("{v:.0}")));
            ui.end_row();
            ui.label("Shutter");
            ui.label(c.shutter_s.map_or("missing".to_owned(), |t| if t < 1.0 && t > 0.0 { format!("1/{:.0} s", 1.0 / t) } else { format!("{t} s") }));
            ui.end_row();
            ui.label("Aperture");
            ui.label(c.aperture.filter(|v| *v > 0.0).map_or("missing".to_owned(), |n| format!("f/{n:.1}")));
            ui.end_row();
            ui.label("Flash");
            ui.label(match c.flash_fired {
                Some(true) => "fired",
                Some(false) => "off",
                None => "unknown",
            });
            ui.end_row();
        });
        ui.add_space(4.0);
        match ev {
            Some(v) => {
                let mut abs = develop::absolute_ev(Some(v), delta).unwrap_or(v);
                ui.horizontal(|ui| {
                    ui.label("EV100 of this image");
                    let r = ui
                        .add(egui::DragValue::new(&mut abs).speed(0.05).max_decimals(2).range((v + upstream - 6.0)..=(v + upstream + 6.0)))
                        .on_hover_text("Absolute value after all Capture EV changes up to and including this node. Type a value to set this node's change so the result matches.");
                    if r.changed() {
                        new_delta = Some(develop::delta_for_absolute(v, upstream, abs));
                    }
                });
                ui.label(RichText::new(format!("Capture {v:+.2}, changes up to here {delta:+.2} EV")).weak());
            }
            None => {
                let missing = missing_fields(&c).join(", ");
                let mut dummy = 0.0f32;
                ui.horizontal(|ui| {
                    ui.label("EV100 of this image");
                    ui.add_enabled(false, egui::DragValue::new(&mut dummy));
                    ui.label(RichText::new("unknown").color(Color32::from_rgb(255, 190, 110)));
                });
                ui.label(RichText::new(format!("EV100 unknown (missing {missing}); only the change slider works. Change up to here {delta:+.2} EV")).color(Color32::from_rgb(255, 190, 110)));
            }
        }
    });
    if let (Some(d), Some(n)) = (new_delta, session.project.graph.node_mut(id)) {
        n.set_param("delta", image, d);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn published_intensity_controls_click_exposes_named_port_and_undoes() {
        let mut s = crate::session::tests::demo_session();
        let image = s.current_image();
        let mut g = rawgraph_core::Graph::new();
        let source = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let exposure = g.add_node(NodeKind::Exposure, [260.0, 0.0]);
        let output = g.add_node(NodeKind::Output, [540.0, 0.0]);
        g.connect(source, exposure, 0).unwrap();
        g.connect(exposure, output, 0).unwrap();
        g.node_mut(exposure).unwrap().set_param("ev", image, 2.0);
        let group = g.group_nodes(&[exposure], "Published exposure").unwrap();
        let published = g.publish_param(group, exposure, "ev", Some("Brightness")).unwrap();
        let before = g.clone();
        s.project.graph = g;
        s.set_node_selection(crate::selection::NodeSelection::single(group));
        let mut history = crate::history::History::new(&before);
        let ctx = egui::Context::default();
        let frame = |s: &mut Session, events| {
            let raw = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(480.0, 720.0))), events, ..Default::default() };
            ctx.run_ui(raw, |ui| {
                egui::CentralPanel::default().show(ui, |ui| group_section(ui, s, group));
            }).drop_without_applying_deltas();
        };
        for _ in 0..3 { frame(&mut s, vec![]); }
        let pos = ctx.data(|d| d.get_temp::<egui::Rect>(egui::Id::unique(("expose_intensity_test", group)))).unwrap().center();
        frame(&mut s, vec![egui::Event::PointerMoved(pos)]);
        for pressed in [true, false] {
            frame(&mut s, vec![egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE }]);
            let _ = history.commit_if_changed(&s.project.graph, pressed);
        }
        let g = &s.project.graph;
        let port = g.published_intensity_port(group, published).expect("new group input");
        assert_eq!(g.node(group).unwrap().group().unwrap().inputs[port].label, "Brightness");
        assert_eq!(g.resolve_input(group, port).0, exposure);
        assert_eq!(g.edges(), before.edges());
        assert_eq!(g.node(exposure).unwrap().param("ev", image), 2.0);
        assert_eq!(history.undo().unwrap(), before);
    }

    /// A child wider than the viewport must not widen the resizable Controls panel; the divider still must.
    #[test]
    fn oversized_child_does_not_widen_controls_but_divider_still_resizes() {
        let mut s = crate::session::tests::demo_session();
        let ctx = egui::Context::default();
        let width = std::cell::Cell::new(0.0_f32);
        let run = |s: &mut Session, events: Vec<egui::Event>, overflow: bool| {
            let raw = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1000.0, 700.0))), events, ..Default::default() };
            ctx.run_ui(raw, |ui| {
                let panel = egui::Panel::right("controls-width-test").resizable(true).default_size(370.0).size_range(300.0..=900.0).show(ui, |ui| {
                    egui::CentralPanel::default().frame(egui::Frame::NONE).show(ui, |ui| {
                        show_with(ui, s, |ui| {
                            if overflow {
                                ui.allocate_space(egui::vec2(ui.available_width() + 20.0, 1.0));
                            }
                        })
                    });
                });
                width.set(panel.response.rect.width());
            }).drop_without_applying_deltas();
        };
        for _ in 0..3 { run(&mut s, vec![], false); }
        let before = width.get();
        for _ in 0..30 { run(&mut s, vec![], true); }
        assert!((width.get() - before).abs() < 1.0, "oversized child widened Controls: {before} -> {}", width.get());

        let start = egui::pos2(1000.0 - before - 1.0, 300.0);
        let end = start - egui::vec2(50.0, 0.0);
        let button = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
        run(&mut s, vec![egui::Event::PointerMoved(start)], true);
        run(&mut s, vec![button(start, true)], true);
        run(&mut s, vec![egui::Event::PointerMoved(end)], true);
        run(&mut s, vec![button(end, false)], true);
        run(&mut s, vec![], true);
        assert!(width.get() > before + 30.0, "divider must still resize Controls: {before} -> {}", width.get());
    }

    #[test]
    fn widgets_follow_the_parameter_kind() {
        use rawgraph_core::NodeKind;
        let spec = |k: NodeKind, name: &str| *k.param_spec(name).unwrap();
        assert_eq!(widget_for(&spec(NodeKind::Exposure, "ev")), WidgetKind::Slider);
        assert_eq!(widget_for(&spec(NodeKind::Contrast, "pivot")), WidgetKind::LogSlider, "logarithmic hint");
        assert_eq!(widget_for(&spec(NodeKind::MetadataFilter, "measure")), WidgetKind::Combo);
        assert_eq!(widget_for(&spec(NodeKind::MetadataFilter, "missing")), WidgetKind::Combo);
        assert_eq!(widget_for(&spec(NodeKind::MetadataFilter, "invert")), WidgetKind::Check);
        assert_eq!(widget_for(&spec(NodeKind::MetadataFilter, "min")), WidgetKind::Drag, "very wide range");
        assert_eq!(widget_for(&spec(NodeKind::NoiseReduction, "luma")), WidgetKind::Slider);
    }

    #[test]
    fn develop_params_form_the_two_blocks() {
        let (groups, _) = groups::param_groups(NodeKind::Develop);
        assert_eq!(groups.iter().map(|g| g.title.as_str()).collect::<Vec<_>>(), vec!["Tone", "Colour"]);
        assert_eq!(widget_for(&NodeKind::Develop.param_spec("brightness").copied().unwrap()), WidgetKind::Slider);
        let spec = |n: &str| *NodeKind::Develop.param_spec(n).unwrap();
        assert_eq!(widget_for(&spec("wb")), WidgetKind::Combo);
        assert_eq!(widget_for(&spec("baseline")), WidgetKind::Check);
        assert_eq!(widget_for(&spec("temperature")), WidgetKind::LogSlider, "temperature is logarithmic");
    }

    #[test]
    fn filter_and_merge_texts() {
        let f = crate::collection::FilterStats { reaching: 1204, matching: 900, missing: 7 };
        assert_eq!(filter_text(&f), "matches 900 of 1,204 (7 without metadata)");
        let m = crate::collection::MergeStats { supplied: [3, 2, 0, 0], duplicates: 1, total: 5, dropped: 0 };
        let lines = merge_lines(&m);
        assert_eq!(lines[0], "Input A supplies 3 image(s)");
        assert!(lines[4].starts_with("1 duplicate"));
    }

    #[test]
    fn input_profile_texts() {
        use rawgraph_io::InputProfile;
        assert_eq!(profile_text(&InputProfile::Untagged), ("Colour profile: untagged \u{2014} treated as sRGB".to_owned(), false));
        assert_eq!(profile_text(&InputProfile::Srgb), ("Colour profile: sRGB".to_owned(), false));
        assert_eq!(profile_text(&InputProfile::Matrix("Adobe RGB (1998)".to_owned())), ("Colour profile: Adobe RGB (1998)".to_owned(), false));
        let (text, warn) = profile_text(&InputProfile::UnsupportedTreatedAsSrgb("CMYK profile".to_owned()));
        assert!(warn && text.starts_with("Warning:") && text.contains("CMYK profile") && text.contains("read as sRGB"), "{text}");
    }

    #[test]
    fn ev_text() {
        assert_eq!(format_ev(None), "unknown");
        assert_eq!(format_ev(Some(1.0)), "+1.00");
    }

    #[test]
    fn missing_aperture_is_named() {
        let c = CaptureInfo { iso: Some(100.0), shutter_s: Some(0.01), aperture: None, ..Default::default() };
        assert_eq!(missing_fields(&c), vec!["aperture"]);
        assert!(capture_summary(&c).contains("f/?"));
    }

    // ---- what the inspector says for the new nodes (the text that is really painted)

    fn painted_text(out: &egui::FullOutput) -> String {
        fn walk(shape: &egui::Shape, into: &mut Vec<String>) {
            match shape {
                egui::Shape::Text(t) => into.push(t.galley.text().to_owned()),
                egui::Shape::Vec(v) => v.iter().for_each(|s| walk(s, into)),
                _ => {}
            }
        }
        let mut lines = Vec::new();
        for clipped in &out.shapes {
            walk(&clipped.shape, &mut lines);
        }
        lines.join("\n")
    }

    fn inspector_text(session: &mut Session) -> String {
        let ctx = egui::Context::default();
        let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(420.0, 1400.0))), ..Default::default() };
        let first = ctx.run_ui(input.clone(), |ui| {
            egui::CentralPanel::default().show(ui, |ui| show(ui, session));
        });
        first.drop_without_applying_deltas();
        // A second frame, so that everything that needs a frame to settle is there.
        let out = ctx.run_ui(input, |ui| {
            egui::CentralPanel::default().show(ui, |ui| show(ui, session));
        });
        let text = painted_text(&out);
        out.drop_without_applying_deltas();
        text
    }

    fn session_with(kind: NodeKind) -> (Session, NodeId) {
        let mut s = crate::session::tests::demo_session();
        let id = s.project.graph.add_node(kind, [0.0, 0.0]);
        s.selected_node = Some(id);
        (s, id)
    }

    #[test]
    fn normal_controls_follow_source() {
        let (mut s, id) = session_with(NodeKind::NormalMap);
        let image = s.current_image();
        let text = inspector_text(&mut s);
        assert!(text.contains("Detail") && !text.contains("Smoothing") && !text.contains("Flip Y"));
        s.project.graph.node_mut(id).unwrap().set_param("source", image, 1.0);
        let text = inspector_text(&mut s);
        assert!(!text.contains("Detail") && text.contains("Strength") && text.contains("Smoothing") && text.contains("Flip Y"));
    }

    #[test]
    fn generator_controls_match_the_selected_type() {
        let (mut s, id) = session_with(NodeKind::Generator);
        let image = s.current_image();
        for (ty, shown, hidden) in [
            (0.0, vec!["Gradient angle", "Gradient scale", "Reverse gradient"], vec!["Noise seed", "Pattern cell size", "Invert pattern"]),
            (1.0, vec!["Noise seed"], vec!["Gradient angle", "Gradient scale", "Pattern cell size", "Invert pattern"]),
            (2.0, vec!["Pattern cell size", "Invert pattern"], vec!["Gradient angle", "Gradient scale", "Noise seed"]),
            (3.0, vec!["Colour"], vec!["Gradient angle", "Gradient scale", "Noise seed", "Pattern cell size", "Invert pattern"]),
        ] {
            s.project.graph.node_mut(id).unwrap().set_param("type", image, ty);
            let text = inspector_text(&mut s);
            for label in shown { assert!(text.contains(label), "missing {label}: {text}"); }
            for label in hidden { assert!(!text.contains(label), "unexpected {label}: {text}"); }
        }
        s.project.graph.node_mut(id).unwrap().set_param("type", image, 0.0);
        s.project.graph.node_mut(id).unwrap().set_param("gradient_style", image, 1.0);
        let text = inspector_text(&mut s);
        assert!(text.contains("Gradient angle") && text.contains("Scale (%)"), "radial axes and rotation: {text}");
    }

    #[test]
    fn the_filter_kernel_menu_selects_every_kernel() {
        use eframe::egui::{Event, PointerButton, Modifiers, Pos2};
        let (mut s, id) = session_with(NodeKind::Blur);
        let src = s.node_by_index(0).unwrap();
        s.project.graph.connect(src, id, 0).unwrap();
        let img = s.current_image();
        let ctx = egui::Context::default();
        let mut t = 0.0;
        let mut frame = |s: &mut Session, events: Vec<Event>| {
            t += 0.05;
            let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(Pos2::ZERO, egui::vec2(420.0, 1400.0))), time: Some(t), events, ..Default::default() };
            let out = ctx.run_ui(input, |ui| { egui::CentralPanel::default().show(ui, |ui| show(ui, s)); });
            let mut found = Vec::new();
            fn walk(shape: &egui::Shape, into: &mut Vec<(String, egui::Rect)>) {
                match shape {
                    egui::Shape::Text(t) => into.push((t.galley.text().to_owned(), egui::Rect::from_min_size(t.pos, t.galley.size()))),
                    egui::Shape::Vec(v) => v.iter().for_each(|s| walk(s, into)),
                    _ => {}
                }
            }
            for c in &out.shapes { walk(&c.shape, &mut found); }
            out.drop_without_applying_deltas();
            found
        };
        let click = |p: Pos2| vec![Event::PointerMoved(p), Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE }, Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }];
        frame(&mut s, vec![]);
        let options = ["Box", "Lens (disk)", "Motion", "Median"];
        for (want, name) in [(1, options[0]), (2, options[1]), (3, options[2]), (7, options[3])] {
            let texts = frame(&mut s, vec![]);
            let current = ["Gaussian", "Box", "Lens (disk)", "Motion", "Median"];
            let (_, combo) = texts.iter().find(|(t, _)| current.contains(&t.as_str())).expect("kernel combo is shown").clone();
            let texts = frame(&mut s, click(combo.center()));
            let texts = if texts.iter().any(|(t, _)| t == name) { texts } else { frame(&mut s, vec![]) };
            let (_, item) = texts.iter().rev().find(|(t, _)| t == name).unwrap_or_else(|| panic!("{name} missing in the open menu")).clone();
            frame(&mut s, click(item.center()));
            frame(&mut s, vec![]);
            assert_eq!(s.project.graph.node(id).unwrap().choice("kernel", img), want, "selecting {name}");
        }
    }

    #[test]
    fn the_wheels_inspector_has_three_groups_with_sliders_swatches_and_reset() {
        let (mut s, id) = session_with(NodeKind::ColorWheels);
        let img = s.current_image();
        let text = inspector_text(&mut s);
        for needle in ["Lift / Gamma / Gain", "Lift", "Gamma", "Gain", "Lift red", "Lift green", "Lift blue", "Gamma blue", "Gain green", "Reset group"] {
            assert!(text.contains(needle), "{needle:?} missing in:\n{text}");
        }
        assert_eq!(text.matches("Reset group").count(), 3, "one button per group");
        // The reset button of a group puts exactly its four values back.
        {
            let n = s.project.graph.node_mut(id).unwrap();
            n.set_param("gain_r", img, 0.3);
            n.set_param("lift_b", img, 0.1);
            n.set_param("gamma", img, 0.2);
        }
        let (groups, _) = groups::param_groups(NodeKind::ColorWheels);
        let node = s.project.graph.node(id).unwrap();
        assert!(groups::group_changed(node, img, &groups[0]) && groups::group_changed(node, img, &groups[1]) && groups::group_changed(node, img, &groups[2]));
        let swatch = groups::tint_rgb([node.param("gain_r", img), node.param("gain_g", img), node.param("gain_b", img)], 2.0);
        assert!(swatch[0] > swatch[1] && swatch[0] > swatch[2], "gain_r +0.3 tints towards red: {swatch:?}");
    }

    #[test]
    fn the_clarity_inspector_names_its_two_sliders_and_the_cpu_note() {
        let (mut s, _) = session_with(NodeKind::Clarity);
        let text = inspector_text(&mut s);
        for needle in ["Clarity / Texture", "Clarity", "Texture", CLARITY_NOTE] {
            assert!(text.contains(needle), "{needle:?} missing in:\n{text}");
        }
        assert_eq!(CLARITY_NOTE, "Clarity and Texture are calculated on the CPU; nodes after them still use the GPU.");
    }

    #[test]
    fn noise_reduction_shows_the_iso_factor_only_while_iso_adaptive_is_on() {
        let (mut s, id) = session_with(NodeKind::NoiseReduction);
        let img = s.current_image();
        let off = inspector_text(&mut s);
        assert!(off.contains("ISO adaptive") && !off.contains("strength x"), "{off}");
        s.project.graph.node_mut(id).unwrap().set_param("iso_adaptive", img, 1.0);
        let known = s.current_entry().and_then(|e| e.capture.iso);
        let on = inspector_text(&mut s);
        assert!(on.contains(&groups::iso_scale_line(known)), "{on}");
        // A project image without ISO: "ISO unknown -> x 1.00".
        let dir = tempfile::tempdir().unwrap();
        let project = crate::session::tests::png_project(dir.path(), 1);
        let mut s = Session::new(project, crate::session::tests::provider());
        let id = s.project.graph.add_node(NodeKind::NoiseReduction, [0.0, 0.0]);
        s.selected_node = Some(id);
        let img = s.current_image();
        s.project.graph.node_mut(id).unwrap().set_param("iso_adaptive", img, 1.0);
        let on = inspector_text(&mut s);
        assert!(on.contains("ISO unknown -> x 1.00"), "{on}");
    }

    #[test]
    fn the_crop_inspector_gives_the_preview_and_the_full_size_through_all_upstream_crops() {
        let mut g = rawgraph_core::Graph::new();
        let src = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let first = g.add_node(NodeKind::Transform, [0.0, 0.0]);
        let second = g.add_node(NodeKind::Transform, [0.0, 0.0]);
        g.connect(src, first, 0).unwrap();
        g.connect(first, second, 0).unwrap();
        let img = ImageId(1);
        {
            let n = g.node_mut(first).unwrap();
            n.set_param("left", img, 0.1);
            n.set_param("right", img, 0.9);
        }
        {
            let n = g.node_mut(second).unwrap();
            n.set_param("top", img, 0.25);
            n.set_param("bottom", img, 0.75);
        }
        // Full: 5632 x 3755 -> crop 80 % of the width -> crop half of the height.
        let sizes = result_sizes(&g, second, img, Some((2560, 1707)), Some((5632, 3755)));
        let lines = size_lines(&sizes);
        assert_eq!(lines[1], "full size: 4506 x 1877 px", "{lines:?}");
        assert!(lines[0].starts_with("Resulting size: 2048 x 853 px (preview; source 2560 x 1707 px)"), "{lines:?}");
        // The first crop alone only sees the file itself.
        let sizes = result_sizes(&g, first, img, None, Some((5632, 3755)));
        assert_eq!(size_lines(&sizes)[1], "full size: 4506 x 3755 px");
        assert!(size_lines(&sizes)[0].contains("once the image is loaded"));
        let none = size_lines(&ResultSizes::default());
        assert_eq!(none[1], "full size: shown once the image is loaded");
    }

    #[test]
    fn the_crop_inspector_paints_both_size_lines() {
        let (mut s, id) = session_with(NodeKind::Transform);
        let src = s.node_by_index(0).unwrap();
        s.project.graph.connect(src, id, 0).unwrap();
        // Decode the proxy so that both sizes are known (as the render worker does).
        use rawgraph_engine::ImageProvider as _;
        s.provider.image(s.current_image()).unwrap();
        let text = inspector_text(&mut s);
        assert!(text.contains("Resulting size:") && text.contains("full size:"), "{text}");
        assert!(!text.contains("full size: shown once"), "the full size of the decoded demo image is known: {text}");
    }

    // ---- Individual mode with several photos selected in the gallery

    /// The real inspector driven with pointer events; three photos selected (the last clicked one is
    /// the primary image), a fourth one not.
    struct Multi {
        ctx: egui::Context,
        s: Session,
        id: NodeId,
        history: crate::history::History,
        t: f64,
        selected: [ImageId; 3],
        other: ImageId,
    }

    impl Multi {
        fn new(kind: NodeKind) -> Self {
            let mut s = crate::session::tests::demo_session_four();
            let id = s.project.graph.add_node(kind, [0.0, 0.0]);
            s.selected_node = Some(id);
            let src = s.node_by_index(0).unwrap();
            s.project.graph.connect(src, id, 0).unwrap();
            s.refresh_visible();
            let ids: Vec<ImageId> = s.visible().to_vec();
            s.click_image(ids[0], false, false, &ids);
            s.click_image(ids[1], true, false, &ids);
            s.click_image(ids[2], true, false, &ids);
            assert_eq!(s.selected_images(), vec![ids[0], ids[1], ids[2]]);
            let history = crate::history::History::new(&s.project.graph);
            let mut m = Self { ctx: egui::Context::default(), s, id, history, t: 0.0, selected: [ids[0], ids[1], ids[2]], other: ids[3] };
            m.frame(vec![]);
            m.frame(vec![]);
            m
        }

        fn individual(mut self) -> Self {
            self.s.set_mode(self.id, Mode::Individual);
            self.history = crate::history::History::new(&self.s.project.graph);
            self
        }

        fn frame(&mut self, events: Vec<egui::Event>) -> Vec<(String, egui::Rect)> {
            self.t += 0.05;
            let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(420.0, 1400.0))), time: Some(self.t), events, ..Default::default() };
            let s = &mut self.s;
            let out = self.ctx.run_ui(input, |ui| { egui::CentralPanel::default().show(ui, |ui| show(ui, s)); });
            let mut found = Vec::new();
            fn walk(shape: &egui::Shape, into: &mut Vec<(String, egui::Rect)>) {
                match shape {
                    egui::Shape::Text(t) => into.push((t.galley.text().to_owned(), egui::Rect::from_min_size(t.pos, t.galley.size()))),
                    egui::Shape::Vec(v) => v.iter().for_each(|s| walk(s, into)),
                    _ => {}
                }
            }
            for c in &out.shapes { walk(&c.shape, &mut found); }
            out.drop_without_applying_deltas();
            let down = self.ctx.input(|i| i.pointer.any_down());
            self.history.commit_if_changed(&self.s.project.graph, down);
            found
        }

        fn label(&mut self, text: &str) -> egui::Rect {
            self.frame(vec![]).iter().find(|(t, _)| t == text).unwrap_or_else(|| panic!("{text:?} not shown")).1
        }

        fn click(&mut self, p: egui::Pos2) {
            use egui::{Event, Modifiers, PointerButton};
            self.frame(vec![Event::PointerMoved(p)]);
            self.frame(vec![Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE }]);
            self.frame(vec![Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }]);
            self.frame(vec![]);
        }

        fn param(&self, name: &str, image: ImageId) -> f32 {
            self.s.project.graph.node(self.id).unwrap().param(name, image)
        }

        fn edited(&self) -> usize {
            self.history.undo_len()
        }
    }

    #[test]
    fn a_slider_edit_in_individual_mode_reaches_every_selected_photo_only() {
        let mut m = Multi::new(NodeKind::Exposure).individual();
        {
            // Another parameter stays as it is on the other photos: only the moved one is copied.
            let n = m.s.project.graph.node_mut(m.id).unwrap();
            n.set_param("ev", m.selected[1], 0.25);
            n.set_param("ev", m.other, 0.5);
        }
        m.history = crate::history::History::new(&m.s.project.graph);
        let label = m.label("Exposure (stops)");
        m.click(egui::pos2(label.max.x + 90.0, label.center().y));
        let moved = m.param("ev", m.selected[2]);
        assert!(moved != 0.0 && moved != 0.25, "the slider moved: {moved}");
        for img in m.selected {
            assert_eq!(m.param("ev", img), moved, "{img:?} follows the selection");
        }
        assert_eq!(m.param("ev", m.other), 0.5, "the unselected photo keeps its own value");
        assert_eq!(m.edited(), 1, "one undo step");
        let undone = m.history.undo().unwrap();
        m.s.project.graph = undone;
        assert_eq!(m.param("ev", m.selected[1]), 0.25);
        assert_eq!(m.param("ev", m.selected[0]), 0.0);
    }

    #[test]
    fn all_mode_and_a_single_selection_are_unchanged() {
        let mut m = Multi::new(NodeKind::Exposure);
        let label = m.label("Exposure (stops)");
        m.click(egui::pos2(label.max.x + 90.0, label.center().y));
        let n = m.s.project.graph.node(m.id).unwrap();
        assert_eq!(n.individual_count(), 0, "All mode writes the shared value");
        assert!(n.param("ev", m.other) != 0.0, "the shared value reaches every photo");

        let mut m = Multi::new(NodeKind::Exposure).individual();
        let ids = m.s.visible().to_vec();
        m.s.click_image(ids[0], false, false, &ids);
        m.frame(vec![]);
        let label = m.label("Exposure (stops)");
        m.click(egui::pos2(label.max.x + 90.0, label.center().y));
        assert!(m.param("ev", ids[0]) != 0.0);
        assert_eq!(m.param("ev", ids[1]), 0.0, "a single selection edits one photo");
        assert_eq!(m.s.project.graph.node(m.id).unwrap().individual_count(), 1);
    }

    #[test]
    fn a_checkbox_edit_reaches_every_selected_photo() {
        let mut m = Multi::new(NodeKind::NoiseReduction).individual();
        let before: Vec<f32> = m.selected.iter().map(|i| m.param("iso_adaptive", *i)).collect();
        let label = m.label("ISO adaptive");
        m.click(label.center());
        let after: Vec<f32> = m.selected.iter().map(|i| m.param("iso_adaptive", *i)).collect();
        assert!(after.iter().all(|v| *v != before[0]) && after.windows(2).all(|w| w[0] == w[1]), "{before:?} -> {after:?}");
        assert_eq!(m.param("iso_adaptive", m.other), before[0]);
        assert_eq!(m.s.project.graph.node(m.id).unwrap().individual_count(), 3);
        assert_eq!(m.edited(), 1);
    }

    /// Drags the dial of `label` from the direction `from` to `to` (degrees, 0 = right, 90 = down)
    /// through `via`, on a circle of 10 points around its centre.
    fn turn_dial(m: &mut Multi, param: &'static str, degrees: &[f32]) {
        use egui::{Event, Modifiers, PointerButton};
        let rect = crate::angle_dial::rect(&m.ctx, egui::Id::unique(("angle_dial", m.id.0, param))).expect("the dial is shown");
        let at = |deg: f32| rect.center() + egui::vec2(deg.to_radians().cos(), deg.to_radians().sin()) * 10.0;
        let first = at(degrees[0]);
        m.frame(vec![Event::PointerMoved(first)]);
        m.frame(vec![Event::PointerButton { pos: first, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE }]);
        for d in &degrees[1..] {
            m.frame(vec![Event::PointerMoved(at(*d))]);
        }
        let last = at(*degrees.last().unwrap());
        m.frame(vec![Event::PointerButton { pos: last, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }]);
        m.frame(vec![]);
    }

    #[test]
    fn the_gradient_angle_dial_wraps_past_both_ends_and_edits_the_selection_in_one_step() {
        let mut m = Multi::new(NodeKind::Generator).individual();
        let first = m.selected[0];
        m.frame(vec![]);
        // Clockwise through 180 degrees: the value carries on at -180 instead of stopping.
        turn_dial(&mut m, "gradient_angle", &[120.0, 150.0, 175.0, 185.0, 200.0]);
        let v = m.param("gradient_angle", first);
        assert!((v + 160.0).abs() < 1.5, "200 degrees is -160 in a -180..180 range: {v}");
        for img in m.selected {
            assert_eq!(m.param("gradient_angle", img), v);
        }
        assert_eq!(m.param("gradient_angle", m.other), 0.0, "the unselected photo keeps its angle");
        assert_eq!(m.edited(), 1, "one undo step for the whole turn");
        // And back the other way.
        turn_dial(&mut m, "gradient_angle", &[-160.0, -175.0, -185.0, -200.0]);
        let v = m.param("gradient_angle", first);
        assert!((v - 160.0).abs() < 1.5, "-200 degrees is 160: {v}");
    }

    #[test]
    fn the_filter_direction_dial_wraps_at_360_and_double_click_resets() {
        let mut m = Multi::new(NodeKind::Blur);
        let first = m.selected[0];
        m.s.project.graph.node_mut(m.id).unwrap().set_param("kernel", first, 3.0);
        m.history = crate::history::History::new(&m.s.project.graph);
        m.frame(vec![]);
        turn_dial(&mut m, "angle", &[300.0, 340.0, 355.0, 365.0, 380.0]);
        let v = m.param("angle", first);
        assert!((v - 20.0).abs() < 1.5, "380 degrees is 20 in a 0..360 range: {v}");
        turn_dial(&mut m, "angle", &[20.0, 5.0, -5.0, -30.0]);
        let v = m.param("angle", first);
        assert!((v - 330.0).abs() < 1.5, "-30 degrees is 330: {v}");
        let rect = crate::angle_dial::rect(&m.ctx, egui::Id::unique(("angle_dial", m.id.0, "angle"))).unwrap();
        m.click(rect.center());
        m.click(rect.center());
        assert_eq!(m.param("angle", first), 0.0, "double-click resets to the default");
    }

    #[test]
    fn the_solid_colour_picker_edits_every_selected_photo_in_one_undo_step() {
        let mut m = Multi::new(NodeKind::Generator);
        let first = m.selected[0];
        m.s.project.graph.node_mut(m.id).unwrap().set_param("type", first, 3.0);
        let mut m = m.individual();
        let text: Vec<String> = m.frame(vec![]).into_iter().map(|(t, _)| t).collect();
        for hidden in ["Gradient angle", "Gradient scale", "Noise seed", "Pattern cell size", "Gradient ramp"] {
            assert!(!text.iter().any(|t| t == hidden), "{hidden} is not a Solid control: {text:?}");
        }
        let label = m.label("Colour");
        // The swatch button follows the label on its row.
        m.click(egui::pos2(label.max.x + 20.0, label.center().y));
        m.frame(vec![]);
        let picker = crate::color_picker::layout(&m.ctx, egui::Id::unique(("solid_colour", m.id.0))).expect("the swatch opens the picker");
        assert_eq!(m.edited(), 0, "opening the picker edits nothing");
        let p = egui::pos2(picker.square.left() + 0.75 * picker.square.width(), picker.square.top() + 0.25 * picker.square.height());
        m.click(p);
        let rgb = ["solid_r", "solid_g", "solid_b"].map(|n| m.param(n, first));
        assert_ne!(rgb, [1.0, 1.0, 1.0], "the colour changed: {rgb:?}");
        for img in m.selected {
            assert_eq!(["solid_r", "solid_g", "solid_b"].map(|n| m.param(n, img)), rgb, "{img:?} follows the selection");
        }
        assert_eq!(m.param("solid_r", m.other), 1.0, "the unselected photo keeps the default");
        assert_eq!(m.edited(), 1, "one undo step for the pick");
    }

    #[test]
    fn a_picture_button_row_edit_reaches_every_selected_photo() {
        let mut m = Multi::new(NodeKind::Generator).individual();
        let label = m.label("Type");
        let default = m.param("type", m.selected[0]);
        // The swatch row sits under the label; its second picture button is 32 + 3 px further right.
        m.click(egui::pos2(label.min.x + 32.0 + 3.0 + 16.0, label.max.y + 6.0 + 12.0));
        let chosen = m.param("type", m.selected[0]);
        assert!(chosen != default, "the second picture button was clicked");
        for img in m.selected {
            assert_eq!(m.param("type", img), chosen);
        }
        assert_eq!(m.param("type", m.other), default);
        assert_eq!(m.s.project.graph.node(m.id).unwrap().individual_count(), 3, "only the selected photos got values");
        assert_eq!(m.edited(), 1);
    }

    #[test]
    fn a_combo_box_edit_reaches_every_selected_photo() {
        let mut m = Multi::new(NodeKind::Blur).individual();
        let texts = m.frame(vec![]);
        let (_, combo) = texts.iter().find(|(t, _)| t == "Gaussian").expect("kernel combo").clone();
        m.click(combo.center());
        m.frame(vec![]);
        let item = m.frame(vec![]).iter().rev().find(|(t, _)| t == "Box").expect("menu item").1;
        m.click(item.center());
        for img in m.selected {
            assert_eq!(m.param("kernel", img), 1.0);
        }
        assert_eq!(m.param("kernel", m.other), 0.0);
        assert_eq!(m.edited(), 1);
    }

    #[test]
    fn reset_group_and_reset_this_image_follow_the_selection() {
        let mut m = Multi::new(NodeKind::ColorWheels).individual();
        {
            let n = m.s.project.graph.node_mut(m.id).unwrap();
            for img in m.selected.into_iter().chain([m.other]) {
                n.set_param("gain_r", img, 0.3);
                n.set_param("gamma", img, 0.2);
            }
            // Gain is reset, the lift of the first photo is not part of that group.
            n.set_param("lift_b", m.selected[0], 0.1);
        }
        m.history = crate::history::History::new(&m.s.project.graph);
        let texts = m.frame(vec![]);
        let reset: Vec<egui::Rect> = texts.iter().filter(|(t, _)| t == "Reset group").map(|(_, r)| *r).collect();
        assert_eq!(reset.len(), 3);
        m.click(reset[2].center());
        for img in m.selected {
            assert_eq!(m.param("gain_r", img), 0.0, "gain reset for {img:?}");
            assert_eq!(m.param("gamma", img), 0.2, "other groups keep their values");
        }
        assert_eq!(m.param("gain_r", m.other), 0.3, "the unselected photo is untouched");
        assert_eq!(m.param("lift_b", m.selected[0]), 0.1);
        assert_eq!(m.edited(), 1, "one undo step");

        // "Reset this image" clears every selected photo's own values.
        let label = m.label("Reset this image");
        m.click(label.center());
        let n = m.s.project.graph.node(m.id).unwrap();
        assert!(m.selected.iter().all(|i| !n.has_individual(*i)));
        assert!(n.has_individual(m.other));
        assert_eq!(m.edited(), 2);
    }

    #[test]
    fn a_double_click_reset_of_a_slider_follows_the_selection() {
        let mut m = Multi::new(NodeKind::Exposure).individual();
        {
            let n = m.s.project.graph.node_mut(m.id).unwrap();
            for img in m.selected.into_iter().chain([m.other]) {
                n.set_param("ev", img, 1.0);
            }
        }
        let label = m.label("Exposure (stops)");
        m.click(label.center());
        m.click(label.center());
        for img in m.selected {
            assert_eq!(m.param("ev", img), 0.0);
        }
        assert_eq!(m.param("ev", m.other), 1.0);
    }
}

#[cfg(test)]
mod compact_tests {
    include!("inspector_compact_tests.rs");
}
