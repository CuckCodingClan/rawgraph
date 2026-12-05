//! Slint glue of the scopes panel: `ScopesState` global <-> panel state and analysis frames.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use rawgraph_scope_prep::{ParadeMode, WaveformMode};
use slint::{ComponentHandle, Image, Model, ModelRc, SharedString, VecModel};

use super::layout::{Kind, Layout, Panel};
use super::view::{self, Frame, PaneView};
use super::{needs_resample, spawn_thread, Shared};
use crate::{MainWindow, ReadoutSpan, ScopeSlot, ScopesState};

thread_local! {
    /// Newest frame shown (UI thread): pictures stay while only the layout / a mode changes.
    static LAST: RefCell<Option<Frame>> = const { RefCell::new(None) };
    static RESAMPLE: RefCell<Option<Rc<dyn Fn()>>> = const { RefCell::new(None) };
    /// The slots model the panel shows. It is updated row by row, never replaced: a new model
    /// would rebuild every tile 30 times a second during Live Capture and close an open kind or
    /// mode popup.
    static SLOTS: RefCell<Option<Rc<VecModel<ScopeSlot>>>> = const { RefCell::new(None) };
    static SETTINGS_PATH: RefCell<Option<std::path::PathBuf>> = const { RefCell::new(None) };
}

/// Puts `rows` into `model` in place: same length -> row updates only (the repeater keeps its
/// instances), other length -> the rows are replaced.
fn update_rows<T: Clone + 'static>(model: &VecModel<T>, rows: Vec<T>) {
    if model.row_count() == rows.len() {
        for (i, r) in rows.into_iter().enumerate() {
            model.set_row_data(i, r);
        }
    } else {
        model.set_vec(rows);
    }
}

/// Called (UI thread) when the scopes need the current picture sampled finer than the last
/// frame was (a frequency pane was just chosen): the owner re-renders the current image.
pub fn set_resample_hook(f: impl Fn() + 'static) {
    RESAMPLE.with(|r| *r.borrow_mut() = Some(Rc::new(f)));
}

fn image_of(p: &Option<super::raster::Raw>) -> Image {
    p.as_ref().map(|r| Image::from_rgba8_premultiplied(r.to_buffer())).unwrap_or_default()
}

fn slot_of(p: &PaneView) -> ScopeSlot {
    let s = &p.slot;
    ScopeSlot {
        kind: s.kind.index(),
        picture: image_of(&p.picture),
        waveform_mode: WaveformMode::ALL.iter().position(|m| *m == s.waveform_mode).unwrap_or(0) as i32,
        parade_mode: [ParadeMode::Rgb, ParadeMode::Yrgb, ParadeMode::YCbCr].iter().position(|m| *m == s.parade_mode).unwrap_or(0) as i32,
        hist_log: s.hist_log,
        hist_stacked: s.hist_stacked,
        freq_2d: s.freq_2d,
        vector_band: s.vector_band,
        vector_zoom: s.vector_zoom,
        vector_targets: s.vector_targets,
        vector_skin: s.vector_skin,
        vector_colour: s.vector_colour,
        vector_gain: s.vector_gain,
        graticule: s.graticule,
        hover: s.hover,
        frequency_chroma: s.frequency_chroma,
        clip_markers: s.clip_markers,
        glow: s.glow,
        lowpass: s.lowpass,
        planes: p.planes,
        hist_clip_lo: p.hist_clip.0,
        hist_clip_hi: p.hist_clip.1,
        curve_y: p.curves[0].as_str().into(),
        curve_cb: p.curves[1].as_str().into(),
        curve_cr: p.curves[2].as_str().into(),
        noise_line: p.noise_line,
        res_line: p.res_line,
        axis_end: p.axis_end.as_str().into(),
        noise_text: p.noise_text.as_str().into(),
        res_text: p.res_text.as_str().into(),
    }
}

/// Shows `frame`; keeps it for the hover texts and for the next layout / mode change.
fn show(ui: &MainWindow, frame: Frame) {
    let st = ui.global::<ScopesState>();
    let (cols, rows) = frame.panel.layout.grid();
    st.set_layout(frame.panel.layout.index());
    st.set_cols(cols as i32);
    st.set_rows(rows as i32);
    let rows: Vec<ScopeSlot> = frame.panes.iter().map(slot_of).collect();
    SLOTS.with(|m| {
        let mut m = m.borrow_mut();
        match m.as_ref() {
            Some(model) => update_rows(model, rows),
            None => {
                let model = Rc::new(VecModel::from(rows));
                st.set_slots(ModelRc::from(model.clone()));
                *m = Some(model);
            }
        }
    });
    st.set_readout(SharedString::from(frame.readout.as_str()));
    let spans: Vec<ReadoutSpan> = frame
        .spans
        .iter()
        .map(|s| {
            let c = view::tone_rgb(s.tone);
            ReadoutSpan { text: s.text.as_str().into(), color: slint::Color::from_rgb_u8((c >> 16) as u8, (c >> 8) as u8, c as u8) }
        })
        .collect();
    st.set_spans(ModelRc::new(VecModel::from(spans)));
    LAST.with(|l| *l.borrow_mut() = Some(frame));
}

/// The frame to show right after a panel change: new slots, pictures of the previous frame kept
/// where the same slot still shows the same kind.
fn transition(panel: &Panel) -> Frame {
    let mut f = view::empty_frame(panel);
    LAST.with(|l| {
        if let Some(old) = l.borrow().as_ref() {
            for (new, old) in f.panes.iter_mut().zip(&old.panes) {
                if new.slot.kind == old.slot.kind {
                    let slot = new.slot;
                    *new = old.clone();
                    new.slot = slot;
                }
            }
            f.readout = old.readout.clone();
            f.spans = old.spans.clone();
        }
    });
    f
}

/// Glow alone is display-only; all other changes keep the existing reanalysis behaviour.
pub(super) fn needs_reanalysis(before: &Panel, after: &Panel) -> bool {
    let mut without_glow = after.clone();
    for (new, old) in without_glow.slots.iter_mut().zip(&before.slots) {
        new.glow = old.glow;
    }
    &without_glow != before
}

/// Applies `change` to the panel, shows the new arrangement and schedules its update.
fn update(ui: &MainWindow, shared: &Arc<Shared>, change: impl FnOnce(&mut Panel)) {
    let panel = {
        let mut inner = shared.lock();
        let before = inner.panel.clone();
        change(&mut inner.panel);
        if inner.panel == before {
            return;
        }
        if needs_reanalysis(&before, &inner.panel) {
            inner.sched.rerun();
        } else {
            inner.redraw = true;
        }
        inner.panel.clone()
    };
    SETTINGS_PATH.with(|p| {
        if let Some(path) = p.borrow().as_ref() {
            if let Err(e) = std::fs::write(path, panel.to_json()) { eprintln!("scope settings not saved ({}): {e}", path.display()); }
        }
    });
    show(ui, transition(&panel));
    shared.wake.notify_one();
    if needs_resample(shared) {
        if let Some(f) = RESAMPLE.with(|r| r.borrow().clone()) {
            f();
        }
    }
}

/// Starts the scope thread and wires the panel callbacks. Call once with the window.
pub fn init(ui: &MainWindow, path: std::path::PathBuf) {
    let panel = std::fs::read_to_string(&path).map(|s| Panel::from_json(&s)).unwrap_or_default();
    SETTINGS_PATH.with(|p| *p.borrow_mut() = Some(path));
    let st = ui.global::<ScopesState>();
    let targets = view::target_positions(0.75);
    st.set_target_x(ModelRc::new(VecModel::from(targets.iter().map(|t| t.0).collect::<Vec<f32>>())));
    st.set_target_y(ModelRc::new(VecModel::from(targets.iter().map(|t| t.1).collect::<Vec<f32>>())));
    let targets = view::target_positions(1.0);
    st.set_target_100_x(ModelRc::new(VecModel::from(targets.iter().map(|t| t.0).collect::<Vec<f32>>())));
    st.set_target_100_y(ModelRc::new(VecModel::from(targets.iter().map(|t| t.1).collect::<Vec<f32>>())));

    let shared = Arc::new(Shared::new());
    if super::HANDLE.set(shared.clone()).is_err() {
        return;
    }
    shared.lock().panel = panel.clone();
    show(ui, view::empty_frame(&panel));

    let weak = ui.as_weak();
    let check = shared.clone();
    spawn_thread(shared.clone(), move |frame| {
        let check = check.clone();
        let _ = weak.upgrade_in_event_loop(move |ui| {
            // A frame made for an older panel is dropped; the change already asked for a new one.
            if check.lock().panel == frame.panel {
                crate::capture::note_scopes();
                show(&ui, frame);
            }
        });
    });

    st.on_set_layout({
        let (shared, weak) = (shared.clone(), ui.as_weak());
        move |i| {
            if let (Some(ui), Some(l)) = (weak.upgrade(), Layout::from_index(i)) {
                update(&ui, &shared, |p| p.layout = l);
            }
        }
    });
    st.on_set_kind({
        let (shared, weak) = (shared.clone(), ui.as_weak());
        move |slot, kind| {
            if let (Some(ui), Some(k)) = (weak.upgrade(), Kind::from_index(kind)) {
                update(&ui, &shared, |p| {
                    if let Some(s) = usize::try_from(slot).ok().and_then(|i| p.slots.get_mut(i)) {
                        s.kind = k;
                    }
                });
            }
        }
    });
    st.on_set_mode({
        let (shared, weak) = (shared.clone(), ui.as_weak());
        move |slot, which, value| {
            let Some(ui) = weak.upgrade() else { return };
            update(&ui, &shared, |p| {
                let Some(s) = usize::try_from(slot).ok().and_then(|i| p.slots.get_mut(i)) else { return };
                let on = value != 0;
                match which {
                    0 => s.waveform_mode = WaveformMode::ALL.get(value as usize).copied().unwrap_or_default(),
                    1 => s.parade_mode = [ParadeMode::Rgb, ParadeMode::Yrgb, ParadeMode::YCbCr].get(value as usize).copied().unwrap_or_default(),
                    2 => s.hist_log = on,
                    3 => s.hist_stacked = on,
                    4 => s.freq_2d = on,
                    5 => s.vector_band = value.clamp(0, 3),
                    6 => s.vector_zoom = value.clamp(0, 2),
                    7 => s.vector_targets = on,
                    8 => s.vector_skin = on,
                    9 => s.vector_colour = on,
                    10 => s.vector_gain = value.clamp(0, 3),
                    11 => s.graticule = on,
                    12 => s.hover = on,
                    13 => s.frequency_chroma = on,
                    14 => *s = super::layout::Slot::new(s.kind),
                    15 => s.clip_markers = on,
                    16 => s.glow = on,
                    17 => s.lowpass = on,
                    _ => {}
                }
            });
        }
    });
    st.on_freq_hover(|slot, tx| {
        LAST.with(|l| {
            let l = l.borrow();
            let pane = l.as_ref().and_then(|f| usize::try_from(slot).ok().and_then(|i| f.panes.get(i)));
            pane.map(|p| p.hover.curve_text(tx)).unwrap_or_default().into()
        })
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glow_redraws_but_lowpass_reanalyses() {
        let before = Panel::default();
        let mut after = before.clone();
        after.slots[0].glow = false;
        assert!(!needs_reanalysis(&before, &after));
        after.slots[0].lowpass = true;
        assert!(needs_reanalysis(&before, &after));
    }

    #[test]
    fn same_length_updates_rows_in_place() {
        let model = VecModel::from(vec![1, 2, 3, 4]);
        update_rows(&model, vec![5, 6, 7, 8]);
        assert_eq!(model.iter().collect::<Vec<_>>(), vec![5, 6, 7, 8]);
        update_rows(&model, vec![9]);
        assert_eq!(model.iter().collect::<Vec<_>>(), vec![9]);
    }
}
