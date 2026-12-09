//! Copy / paste of graph nodes as text through the system clipboard, in the egui editor's format
//! (`Subgraph::to_json()`; per-image values are never part of it), so nodes travel between projects
//! and app instances. The internal clip (`GraphUi::clip`) is the fallback when the system clipboard
//! cannot be used. The text rules are pure and tested; only [`write`] / [`read`] touch the OS.

use rawgraph_core::Subgraph;
#[cfg(test)]
use rawgraph_core::{Graph, NodeId};

/// Clipboard text above this size is not even parsed.
pub const MAX_CLIP_BYTES: usize = 4 << 20;

/// The text for the clipboard, or `None` when no node of `ids` exists (the canvas copies through
/// `graph_edit::copy` + `Subgraph::to_json`, the same text).
#[cfg(test)]
pub fn copy_text(graph: &Graph, ids: &[NodeId]) -> Option<String> {
    let sub = graph.extract_subgraph(ids);
    (!sub.is_empty()).then(|| sub.to_json())
}

/// Parses clipboard text; the error is one line for the status bar.
#[cfg(test)]
pub fn parse_clip(text: &str) -> Result<Subgraph, String> {
    parse_clip_notes(text).map(|(s, _)| s)
}

/// Like [`parse_clip`], with the notes of the migration of nodes copied by an older version.
pub fn parse_clip_notes(text: &str) -> Result<(Subgraph, Vec<String>), String> {
    if text.len() > MAX_CLIP_BYTES {
        return Err("The clipboard text is too large to be nodes".to_owned());
    }
    if !text.trim_start().starts_with('{') {
        return Err("The clipboard does not contain RawGraph nodes".to_owned());
    }
    match Subgraph::from_json_with_notes(text) {
        Ok((s, _)) if s.is_empty() => Err("The clipboard holds no nodes".to_owned()),
        Ok(s) => Ok(s),
        Err(e) => Err(format!("The clipboard does not contain RawGraph nodes ({e})")),
    }
}

/// Where a paste comes from.
#[derive(Clone, Debug, PartialEq)]
pub enum Source {
    /// Parsed from the system clipboard text (`own`: the text this instance copied last).
    System { sub: Subgraph, notes: Vec<String>, own: bool },
    /// The internal clip (the system clipboard could not be read, or holds no nodes but we copied some).
    Internal(Subgraph),
}

/// Chooses what to paste: nodes in the system clipboard win (they may come from another project or
/// instance); without them the internal clip is used. `Err` says why nothing can be pasted.
pub fn choose(system: Option<&str>, last_copy: Option<&str>, internal: Option<&Subgraph>) -> Result<Source, String> {
    let parsed = system.map(parse_clip_notes);
    match (parsed, internal) {
        (Some(Ok((sub, notes))), _) => Ok(Source::System { own: system.is_some() && system == last_copy, sub, notes }),
        (_, Some(sub)) => Ok(Source::Internal(sub.clone())),
        (Some(Err(e)), None) => Err(e),
        (None, None) => Err("Nothing copied".to_owned()),
    }
}

thread_local! {
    /// One clipboard handle per (UI) thread, kept alive: on X11 / Wayland the copied text is served by
    /// this process and would vanish with a dropped handle unless a clipboard manager takes it over.
    static CLIPBOARD: std::cell::RefCell<Option<arboard::Clipboard>> = const { std::cell::RefCell::new(None) };
}

fn with_clipboard<R>(f: impl FnOnce(&mut arboard::Clipboard) -> Option<R>) -> Option<R> {
    if std::env::var_os("RAWGRAPH_NO_SYSTEM_CLIPBOARD").is_some() {
        return None;
    }
    CLIPBOARD.with(|slot| {
        let mut slot = slot.borrow_mut();
        if slot.is_none() {
            *slot = arboard::Clipboard::new().ok();
        }
        f(slot.as_mut()?)
    })
}

/// Puts `text` on the system clipboard; `false` when there is no clipboard (headless, Wayland without
/// a data device): the caller then keeps the internal clip only.
pub fn write(text: &str) -> bool {
    with_clipboard(|c| c.set_text(text.to_owned()).ok()).is_some()
}

/// The system clipboard text, `None` when it cannot be read or holds no text.
pub fn read() -> Option<String> {
    with_clipboard(|c| c.get_text().ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph_edit::{paste, Anchor};
    use rawgraph_core::{ImageId, NodeKind};

    fn chain() -> (Graph, NodeId, NodeId, NodeId) {
        let mut g = Graph::new();
        let src = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let exp = g.add_node(NodeKind::Exposure, [300.0, 40.0]);
        let con = g.add_node(NodeKind::Contrast, [600.0, 40.0]);
        g.connect(src, exp, 0).unwrap();
        g.connect(exp, con, 0).unwrap();
        (g, src, exp, con)
    }

    #[test]
    fn a_text_round_trip_keeps_kinds_internal_wires_and_values() {
        let (mut g, _, exp, con) = chain();
        g.node_mut(exp).unwrap().set_param("ev", ImageId(0), 1.25);
        let text = copy_text(&g, &[exp, con]).unwrap();
        let sub = parse_clip(&text).unwrap();
        assert_eq!(sub.kinds(), vec![NodeKind::Exposure, NodeKind::Contrast]);
        let before = g.nodes().count();
        let ids = paste(&mut g, &sub, Anchor::Offset(0), None).unwrap();
        assert_eq!(g.nodes().count(), before + 2);
        assert_eq!(g.input_of(ids[1], 0), Some(ids[0]), "the wire between the copies is kept");
        assert_eq!(g.input_of(ids[0], 0), None, "never wired to the original upstream node");
        assert!((g.node(ids[0]).unwrap().param("ev", ImageId(0)) - 1.25).abs() < 1e-6);
        // Into another graph (another project or app instance): the same nodes arrive.
        let mut other = Graph::new();
        let ids = paste(&mut other, &parse_clip(&text).unwrap(), Anchor::At([10.0, 20.0]), None).unwrap();
        assert_eq!(ids.len(), 2);
        assert_eq!(other.node(ids[0]).unwrap().pos, [10.0, 20.0]);
    }

    #[test]
    fn exposed_ports_travel_with_the_text() {
        let (mut g, _, exp, _) = chain();
        g.expose_parameter(exp, "ev", rawgraph_core::PortType::Images).unwrap();
        g.expose_output(exp, 0, "Luma").unwrap();
        let sub = parse_clip(&copy_text(&g, &[exp]).unwrap()).unwrap();
        let ids = paste(&mut g, &sub, Anchor::Offset(0), None).unwrap();
        let n = g.node(ids[0]).unwrap();
        assert_eq!(n.exposed_inputs().iter().flatten().map(|p| p.parameter.as_str()).collect::<Vec<_>>(), ["ev"]);
        assert_eq!(n.exposed_outputs().iter().flatten().map(|p| p.label.as_str()).collect::<Vec<_>>(), ["Luma"]);
    }

    #[test]
    fn per_image_values_are_not_copied() {
        let (mut g, _, exp, _) = chain();
        g.node_mut(exp).unwrap().mode = rawgraph_core::Mode::Individual;
        g.node_mut(exp).unwrap().set_param("ev", ImageId(7), 2.0);
        assert!(g.node(exp).unwrap().has_individual(ImageId(7)));
        let sub = parse_clip(&copy_text(&g, &[exp]).unwrap()).unwrap();
        let ids = paste(&mut g, &sub, Anchor::Offset(0), None).unwrap();
        assert_eq!(g.node(ids[0]).unwrap().individual_count(), 0);
    }

    #[test]
    fn invalid_clipboard_text_is_refused_without_a_panic() {
        let big = "x".repeat(MAX_CLIP_BYTES + 1);
        for bad in ["", "hello", "{}", "{\"format_version\":1}", "[1,2]", "{\"format_version\":1,\"nodes\":[],\"edges\":[]}", "{\"format_version\":1,\"nodes\":[{\"kind\":\"Nope\"}],\"edges\":[]}", big.as_str()] {
            assert!(parse_clip(bad).is_err(), "{:?}", &bad[..bad.len().min(30)]);
        }
        assert!(copy_text(&Graph::new(), &[NodeId(3)]).is_none());
    }

    #[test]
    fn system_nodes_win_and_the_internal_clip_is_the_fallback() {
        let (g, _, exp, _) = chain();
        let text = copy_text(&g, &[exp]).unwrap();
        let internal = parse_clip(&text).unwrap();
        let t = Some(text.as_str());
        // Our own copy in the system clipboard.
        assert!(matches!(choose(t, t, Some(&internal)), Ok(Source::System { own: true, .. })));
        // Another instance's copy.
        assert!(matches!(choose(t, None, None), Ok(Source::System { own: false, .. })));
        // Plain text in the clipboard, or no clipboard at all: the internal clip.
        assert_eq!(choose(Some("hello"), t, Some(&internal)), Ok(Source::Internal(internal.clone())));
        assert_eq!(choose(None, None, Some(&internal)), Ok(Source::Internal(internal)));
        // Nothing at all.
        assert!(choose(Some("hello"), None, None).unwrap_err().contains("does not contain"));
        assert_eq!(choose(None, None, None), Err("Nothing copied".to_owned()));
    }

    #[test]
    fn a_pasted_selection_is_one_undo_step() {
        let (mut g, src, exp, con) = chain();
        let sub = parse_clip(&copy_text(&g, &[src, exp, con]).unwrap()).unwrap();
        let mut hist = crate::history::History::new(&g);
        paste(&mut g, &sub, Anchor::Offset(0), None).unwrap();
        hist.commit(&g);
        assert!(hist.undo().is_some_and(|back| back.nodes().count() == 3), "one step takes the whole paste back");
        assert!(hist.undo().is_none());
    }
}
