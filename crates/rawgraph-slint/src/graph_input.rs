//! Selection and the pointer state machine of the node graph canvas. Plain data, unit tested.
//! Positions are `[x, y]`: screen units are canvas-local pixels, graph units the stored `Node::pos`.

use rawgraph_core::{Edge, NodeId};

use crate::graph_view::{Geometry, Hit, View, DRAG_SLOP, P};

fn sub(a: P, b: P) -> P {
    [a[0] - b[0], a[1] - b[1]]
}

fn dist(a: P, b: P) -> f32 {
    let d = sub(a, b);
    (d[0] * d[0] + d[1] * d[1]).sqrt()
}

/// Two clicks on the same node within this time (ms) open a group.
pub const DOUBLE_CLICK_MS: u64 = 400;

/// Two clicks on the same target within [`DOUBLE_CLICK_MS`]: `previous` is (time of the earlier
/// click, whether it hit the same target).
pub fn is_double(previous: Option<(u64, bool)>, now_ms: u64) -> bool {
    previous.is_some_and(|(t, same)| same && now_ms.saturating_sub(t) <= DOUBLE_CLICK_MS)
}

// ------------------------------------------------------------------ selection

/// The selected boxes of the open level, in click order; the last one is the primary (it shows in
/// the viewer and Controls).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Selection {
    ids: Vec<NodeId>,
}

impl Selection {
    pub fn ids(&self) -> &[NodeId] {
        &self.ids
    }

    #[allow(dead_code)]
    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    #[allow(dead_code)]
    pub fn len(&self) -> usize {
        self.ids.len()
    }

    pub fn contains(&self, id: NodeId) -> bool {
        self.ids.contains(&id)
    }

    pub fn primary(&self) -> Option<NodeId> {
        self.ids.last().copied()
    }

    pub fn clear(&mut self) {
        self.ids.clear();
    }

    pub fn replace(&mut self, id: NodeId) {
        self.ids = vec![id];
    }

    pub fn set(&mut self, ids: Vec<NodeId>) {
        let mut out: Vec<NodeId> = Vec::with_capacity(ids.len());
        for id in ids {
            if !out.contains(&id) {
                out.push(id);
            }
        }
        self.ids = out;
    }

    /// Shift/Ctrl-click: adds the box or removes it.
    pub fn toggle(&mut self, id: NodeId) {
        if let Some(i) = self.ids.iter().position(|x| *x == id) {
            self.ids.remove(i);
        } else {
            self.ids.push(id);
        }
    }

    /// Keeps only boxes for which `keep` is true (after an edit removed nodes).
    pub fn retain(&mut self, keep: impl Fn(NodeId) -> bool) {
        self.ids.retain(|id| keep(*id));
    }
}

// ------------------------------------------------------------------ pointer

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    Left,
    Middle,
    Right,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mods {
    pub shift: bool,
    pub ctrl: bool,
}

impl Mods {
    /// Shift or Ctrl-click toggles a box in the selection.
    pub fn toggles(self) -> bool {
        self.shift || self.ctrl
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Drag {
    Idle,
    Pan { last: P },
    /// Dragging the selected boxes; `start` are their graph positions when the drag began. With
    /// `extract` (Shift held at the press) the first real movement lifts them out of their wires
    /// ([`Action::ExtractStart`]); `toggle` is the box a Shift press without movement toggles.
    Nodes { start: Vec<(NodeId, P)>, anchor: P, from: P, moved: bool, click: Option<NodeId>, extract: bool, toggle: Option<NodeId> },
    Wire { node: NodeId, port: usize, output: bool, cursor: P, from: P },
    /// Rubber band from `from` to `cursor` (screen); `base` stays selected when extending.
    Box { from: P, cursor: P, base: Vec<NodeId> },
}

/// What the app must do after a pointer event (the state machine only touches the view).
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    None,
    /// Make this the only selected box.
    Select(NodeId),
    /// Shift/Ctrl-click.
    Toggle(NodeId),
    /// Box select result (the whole selection).
    SetSelection(Vec<NodeId>),
    /// Empty canvas clicked: nothing is selected (also drops the wire selection).
    ClearSelection,
    SelectWire(Edge),
    /// A Shift-drag really started: lift these boxes out of their wires (the chain closes behind
    /// them) before the moves; part of the same gesture, so the same undo step as the drop.
    ExtractStart(Vec<NodeId>),
    /// Boxes dragged to these graph positions.
    Move(Vec<(NodeId, P)>),
    /// A drag that really moved ended.
    MoveDone(Vec<NodeId>),
    Connect { from: NodeId, from_port: usize, to: NodeId, to_port: usize },
    /// Double-click on a box (a group opens).
    Open(NodeId),
    /// Double-click on the title strip.
    Rename(NodeId, P),
    /// Double-click on a wire: remove that connection.
    DeleteWire(Edge),
    /// Double-click on empty canvas at this screen point: open the add-node search.
    Search(P),
    /// A connection dragged from a port was released on blank canvas at this screen point.
    WireToBlank { node: NodeId, port: usize, output: bool, at: P },
    /// Right click on empty canvas at this screen point.
    Menu(P),
    /// Right click on a box.
    NodeMenu(NodeId, P),
    /// Right click on a port at this screen point.
    PortMenu { node: NodeId, port: usize, output: bool, at: P },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Interaction {
    pub view: View,
    pub drag: Drag,
    /// Space held: the left button pans.
    pub pan_key: bool,
    last_click: Option<(u64, NodeId)>,
    last_wire: Option<(u64, Edge)>,
    last_empty: Option<(u64, P)>,
}

impl Default for Interaction {
    fn default() -> Self {
        Self { view: View::default(), drag: Drag::Idle, pan_key: false, last_click: None, last_wire: None, last_empty: None }
    }
}

impl Interaction {
    #[cfg(test)]
    pub fn with_view(view: View) -> Self {
        Self { view, ..Self::default() }
    }

    /// True while a gesture changes the view or the nodes by hand (stops auto-fit).
    pub fn is_dragging(&self) -> bool {
        !matches!(self.drag, Drag::Idle)
    }

    pub fn press(&mut self, g: &Geometry, sel: &Selection, p: P, button: Button, mods: Mods, now_ms: u64) -> Action {
        self.drag = Drag::Idle;
        let hit = g.hit(&self.view, p);
        let previous_click = self.last_click.take();
        let previous_wire = self.last_wire.take();
        let previous_empty = self.last_empty.take();
        if button == Button::Middle || (button == Button::Left && self.pan_key) {
            self.drag = Drag::Pan { last: p };
            return Action::None;
        }
        match (button, hit) {
            (Button::Left, Hit::Port { node, port, output }) => {
                self.drag = Drag::Wire { node, port, output, cursor: p, from: p };
                Action::None
            }
            (Button::Left, Hit::Node(id)) => {
                // Shift: a click toggles (on release), a drag pulls the box(es) out of their wires.
                if mods.shift && !mods.ctrl {
                    let ids = if sel.contains(id) { sel.ids().to_vec() } else { vec![id] };
                    let start: Vec<(NodeId, P)> = ids.iter().filter_map(|i| g.node(*i).map(|n| (*i, n.pos))).collect();
                    self.drag = Drag::Nodes { start, anchor: self.view.to_graph(p), from: p, moved: false, click: None, extract: true, toggle: Some(id) };
                    return Action::None;
                }
                if mods.toggles() {
                    return Action::Toggle(id);
                }
                if previous_click.is_some_and(|(t, n)| n == id && now_ms.saturating_sub(t) <= DOUBLE_CLICK_MS) {
                    let on_title = g.node(id).is_some_and(|node| self.view.to_graph(p)[1] < node.pos[1] + crate::graph_view::TITLE_H);
                    return if on_title { Action::Rename(id, p) } else { Action::Open(id) };
                }
                self.last_click = Some((now_ms, id));
                // Dragging a selected box moves the whole selection; a plain click on it narrows
                // the selection to it when released without moving.
                let (ids, click, action) = if sel.contains(id) { (sel.ids().to_vec(), Some(id), Action::None) } else { (vec![id], None, Action::Select(id)) };
                let start: Vec<(NodeId, P)> = ids.iter().filter_map(|i| g.node(*i).map(|n| (*i, n.pos))).collect();
                self.drag = Drag::Nodes { start, anchor: self.view.to_graph(p), from: p, moved: false, click, extract: false, toggle: None };
                action
            }
            (Button::Left, Hit::Wire(i)) => {
                let Some(edge) = g.wires.get(i).map(|w| w.edge) else { return Action::None };
                if is_double(previous_wire.map(|(t, e)| (t, e == edge)), now_ms) {
                    return Action::DeleteWire(edge);
                }
                self.last_wire = Some((now_ms, edge));
                Action::SelectWire(edge)
            }
            (Button::Left, Hit::Empty) => {
                if !mods.toggles() && previous_empty.is_some_and(|(t, q)| now_ms.saturating_sub(t) <= DOUBLE_CLICK_MS && dist(q, p) <= DRAG_SLOP * 3.0) {
                    return Action::Search(p);
                }
                self.last_empty = Some((now_ms, p));
                let base = if mods.toggles() { sel.ids().to_vec() } else { Vec::new() };
                self.drag = Drag::Box { from: p, cursor: p, base };
                if mods.toggles() {
                    Action::None
                } else {
                    Action::ClearSelection
                }
            }
            (Button::Right, Hit::Node(id)) => Action::NodeMenu(id, p),
            (Button::Right, Hit::Port { node, port, output }) => Action::PortMenu { node, port, output, at: p },
            (Button::Right, Hit::Empty) => Action::Menu(p),
            (Button::Right, _) | (Button::Middle, _) => Action::None,
        }
    }

    pub fn moved(&mut self, g: &Geometry, p: P) -> Action {
        let view = self.view;
        match &mut self.drag {
            Drag::Idle => Action::None,
            Drag::Pan { last } => {
                let d = sub(p, *last);
                *last = p;
                self.view.pan_by(d);
                Action::None
            }
            Drag::Nodes { start, anchor, from, moved, extract, .. } => {
                if !*moved && dist(*from, p) < DRAG_SLOP {
                    return Action::None;
                }
                let first = !*moved;
                *moved = true;
                if first && *extract {
                    *extract = false;
                    return Action::ExtractStart(start.iter().map(|(id, _)| *id).collect());
                }
                let at = view.to_graph(p);
                let d = sub(at, *anchor);
                Action::Move(start.iter().map(|(id, s)| (*id, [(s[0] + d[0]).round(), (s[1] + d[1]).round()])).collect())
            }
            Drag::Wire { cursor, .. } => {
                *cursor = p;
                Action::None
            }
            Drag::Box { from, cursor, base } => {
                *cursor = p;
                if dist(*from, p) < DRAG_SLOP {
                    return Action::None;
                }
                let (a, b) = (view.to_graph(*from), view.to_graph(p));
                let mut ids = base.clone();
                ids.extend(g.in_rect([a[0].min(b[0]), a[1].min(b[1])], [a[0].max(b[0]), a[1].max(b[1])]));
                Action::SetSelection(ids)
            }
        }
    }

    pub fn release(&mut self, g: &Geometry, p: P) -> Action {
        let drag = std::mem::replace(&mut self.drag, Drag::Idle);
        match drag {
            Drag::Nodes { start, moved: true, .. } => Action::MoveDone(start.into_iter().map(|(id, _)| id).collect()),
            Drag::Nodes { click: Some(id), .. } => Action::Select(id),
            Drag::Nodes { toggle: Some(id), .. } => Action::Toggle(id),
            Drag::Wire { node, port, output, from, .. } => match g.hit(&self.view, p) {
                Hit::Port { node: other, port: other_port, output: other_output } if other_output != output && other != node => {
                    if output {
                        Action::Connect { from: node, from_port: port, to: other, to_port: other_port }
                    } else {
                        Action::Connect { from: other, from_port: other_port, to: node, to_port: port }
                    }
                }
                Hit::Empty | Hit::Wire(_) if dist(from, p) > DRAG_SLOP * 3.0 => Action::WireToBlank { node, port, output, at: p },
                _ => Action::None,
            },
            _ => Action::None,
        }
    }

    /// Wheel / touchpad. `zoom` (Ctrl held, or a pinch): zoom around the cursor, `delta[1]` > 0
    /// zooms in. Otherwise pan the view by the scroll delta, both axes (two-finger touchpad
    /// scrolling moves the canvas like a document; a mouse wheel pans vertically, Shift+wheel
    /// arrives as a horizontal delta).
    pub fn scroll(&mut self, p: P, delta: P, zoom: bool) {
        if zoom {
            self.view.zoom_at(p, (1.0 + delta[1] / 600.0).clamp(0.5, 2.0));
        } else {
            self.view.pan_by(delta);
        }
    }

    pub fn fit(&mut self, g: &Geometry, canvas: P) {
        self.view = View::fit(g.bounds(), canvas);
    }

    /// The wire being dragged out of a port, in screen units (SVG path data).
    pub fn preview(&self, g: &Geometry) -> Option<String> {
        let Drag::Wire { node, port, output, cursor, .. } = self.drag else { return None };
        let anchor = self.view.to_screen(g.node(node)?.port(output, port));
        let c = if output { crate::graph_view::curve(anchor, cursor) } else { crate::graph_view::curve(cursor, anchor) };
        Some(crate::graph_view::svg(&c))
    }

    /// The rubber band as screen `[x, y, w, h]` while one is dragged.
    pub fn band(&self) -> Option<[f32; 4]> {
        let Drag::Box { from, cursor, .. } = &self.drag else { return None };
        (dist(*from, *cursor) >= DRAG_SLOP).then(|| [from[0].min(cursor[0]), from[1].min(cursor[1]), (from[0] - cursor[0]).abs(), (from[1] - cursor[1]).abs()])
    }
}

/// The letter of a Ctrl+key press: Slint delivers either the letter or the control character
/// (Ctrl+D is `\u{4}`). `None` for anything that is not a Ctrl+letter.
pub fn ctrl_letter(text: &str) -> Option<char> {
    let mut it = text.chars();
    let c = it.next()?;
    if it.next().is_some() {
        return None;
    }
    match c {
        'a'..='z' => Some(c),
        'A'..='Z' => Some(c.to_ascii_lowercase()),
        '\u{1}'..='\u{1a}' => Some((b'a' + (c as u8 - 1)) as char),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ctrl_letters_come_as_letters_or_control_characters() {
        assert_eq!(ctrl_letter("d"), Some('d'));
        assert_eq!(ctrl_letter("Z"), Some('z'));
        assert_eq!(ctrl_letter("\u{4}"), Some('d'));
        assert_eq!(ctrl_letter("\u{7}"), Some('g'));
        assert_eq!(ctrl_letter("\u{1a}"), Some('z'));
        assert_eq!(ctrl_letter(""), None);
        assert_eq!(ctrl_letter("1"), None);
        assert_eq!(ctrl_letter("ab"), None);
    }
}
