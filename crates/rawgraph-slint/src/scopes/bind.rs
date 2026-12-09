//! Slint glue of the scopes panel: `ScopesState` global <-> panel state and analysis frames.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use rawgraph_scope_prep::{HistogramMode, ParadeMode, ScaleKind, WaveformMode};
use slint::{ComponentHandle, Image, Model, ModelRc, SharedString, VecModel};

use super::layout::{Kind, Layout, Panel, Resolution};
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
    static PLOT_SIZES: RefCell<Vec<(f32, f32)>> = const { RefCell::new(Vec::new()) };
    static SETTINGS_PATH: RefCell<Option<std::path::PathBuf>> = const { RefCell::new(None) };
    /// Scope frames shown so far, and the image their newest one is taken to belong to.
    static SHOWN: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static SCOPED: std::cell::Cell<(u64, Option<u64>)> = const { std::cell::Cell::new((0, None)) };
}

/// From the status timer (UI thread): dims the scopes while they belong to another image than the
/// one the viewer wants (`wanted`), and shows the sampling label. A scope frame that arrived while
/// no render is `pending` belongs to the wanted image; one that arrived during a render may still be
/// of the previous image, so it changes nothing.
pub fn refresh_status(ui: &MainWindow, wanted: Option<u64>, pending: bool) {
    let shown = SHOWN.with(std::cell::Cell::get);
    let (seen, mut scoped) = SCOPED.with(std::cell::Cell::get);
    if shown != seen && !pending {
        scoped = wanted;
        SCOPED.with(|s| s.set((shown, scoped)));
    }
    let st = ui.global::<ScopesState>();
    let stale = super::is_stale(scoped, wanted);
    if st.get_stale() != stale {
        st.set_stale(stale);
    }
    let text = super::step_label(super::last_step());
    if st.get_step_text().as_str() != text {
        st.set_step_text(text.into());
        st.set_step_tip(super::STEP_TIP.into());
    }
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
        hist_mode: HistogramMode::ALL.iter().position(|m| *m == s.hist_mode).unwrap_or(0) as i32,
        scale_percent: s.scale == ScaleKind::Percent,
        freq_2d: s.freq_2d,
        vector_band: s.vector_band,
        vector_zoom: s.vector_zoom,
        vector_targets: s.vector_targets,
        vector_skin: s.vector_skin,
        colourise: s.colourise,
        gain: s.gain,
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
fn show(ui: &MainWindow, mut frame: Frame) {
    PLOT_SIZES.with(|sizes| {
        for (pane, &(w, h)) in frame.panes.iter_mut().zip(sizes.borrow().iter()) {
            pane.resize_curves(w, h);
        }
    });
    let st = ui.global::<ScopesState>();
    let (cols, rows) = frame.panel.grid();
    st.set_focus(frame.panel.focus.index());
    st.set_show_readout(frame.panel.readout);
    st.set_resolution(frame.panel.resolution.index());
    st.set_layout(frame.panel.layout.index());
    st.set_cols(cols as i32);
    st.set_rows(rows as i32);
    LAST.with(|l| *l.borrow_mut() = Some(frame.clone()));
    let rows: Vec<ScopeSlot> = frame.panes.iter().map(slot_of).collect();
    let model = SLOTS.with(|m| m.borrow().clone());
    if let Some(model) = model {
        update_rows(&model, rows);
    } else {
        let model = Rc::new(VecModel::from(rows));
        SLOTS.with(|m| *m.borrow_mut() = Some(model.clone()));
        st.set_slots(ModelRc::from(model));
    }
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
                    if slot == old.slot {
                        *new = old.clone();
                    } else if !super::layout::needs_reanalysis(&old.slot, &slot) {
                        if let Some(prepared) = &old.prepared {
                            *new = view::rerender(&slot, prepared);
                        } else {
                            *new = old.clone();
                            new.slot = slot;
                        }
                    } else {
                        *new = old.clone();
                        new.slot = slot;
                        new.prepared = None;
                    }
                }
            }
            f.readout = old.readout.clone();
            f.spans = old.spans.clone();
        }
    });
    f
}

/// A layout change or changed visible analysis settings requires fresh analysis.
pub(super) fn needs_reanalysis(before: &Panel, after: &Panel) -> bool {
    before.layout != after.layout || before.resolution != after.resolution || before.grid() != after.grid() || before.visible().iter().zip(after.visible()).any(|(a, b)| super::layout::needs_reanalysis(a, &b))
}

/// Applies `change` to the panel, shows the new arrangement and schedules its update.
fn update(ui: &MainWindow, shared: &Arc<Shared>, change: impl FnOnce(&mut Panel)) {
    let (panel, reanalysis) = {
        let mut inner = shared.lock();
        let before = inner.panel.clone();
        change(&mut inner.panel);
        if inner.panel == before {
            return;
        }
        let reanalysis = needs_reanalysis(&before, &inner.panel);
        if reanalysis { inner.sched.rerun(); } else { inner.redraw = true; }
        (inner.panel.clone(), reanalysis)
    };
    SETTINGS_PATH.with(|p| {
        if let Some(path) = p.borrow().as_ref() {
            if let Err(e) = std::fs::write(path, panel.to_json()) { eprintln!("scope settings not saved ({}): {e}", path.display()); }
        }
    });
    show(ui, transition(&panel));
    shared.wake.notify_one();
    if reanalysis && needs_resample(shared) {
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
    st.set_histogram_modes(ModelRc::new(VecModel::from(HistogramMode::ALL.iter().map(|m| SharedString::from(m.label())).collect::<Vec<_>>())));
    st.set_scale_modes(ModelRc::new(VecModel::from([ScaleKind::TenBit, ScaleKind::Percent].iter().map(|m| SharedString::from(m.label())).collect::<Vec<_>>())));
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
    st.on_plot_size(|slot, w, h| {
        let Ok(i) = usize::try_from(slot) else { return };
        if !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 || i >= 9 { return; }
        let changed = PLOT_SIZES.with(|sizes| {
            let mut sizes = sizes.borrow_mut();
            if sizes.len() <= i { sizes.resize(i + 1, (1.0, 1.0)); }
            if sizes[i] == (w, h) { return false; }
            sizes[i] = (w, h);
            true
        });
        if !changed { return; }
        let row = LAST.with(|last| {
            let mut last = last.borrow_mut();
            let pane = last.as_mut()?.panes.get_mut(i)?;
            pane.resize_curves(w, h);
            Some(slot_of(pane))
        });
        if let Some(row) = row {
            let model = SLOTS.with(|slots| slots.borrow().clone());
            if let Some(model) = model {
                if i < model.row_count() { model.set_row_data(i, row); }
            }
        }
    });
    shared.lock().panel = panel.clone();
    show(ui, view::empty_frame(&panel));

    let weak = ui.as_weak();
    let check = shared.clone();
    spawn_thread(shared.clone(), move |frame| {
        let check = check.clone();
        let _ = weak.upgrade_in_event_loop(move |ui| {
            // A frame made for an older panel is dropped; the change already asked for a new one.
            let panel = check.lock().panel.clone();
            if !needs_reanalysis(&panel, &frame.panel) {
                let mut frame = frame;
                for (pane, slot) in frame.panes.iter_mut().zip(panel.visible()) {
                    if pane.slot != slot {
                        if let Some(prepared) = &pane.prepared {
                            *pane = view::rerender(&slot, prepared);
                        }
                    }
                }
                frame.panel = panel;
                crate::capture::note_scopes();
                SHOWN.with(|n| n.set(n.get().wrapping_add(1)));
                show(&ui, frame);
            }
        });
    });

    st.on_set_area({
        let (shared, weak) = (shared.clone(), ui.as_weak());
        move |w, h| {
            if let Some(ui) = weak.upgrade() {
                update(&ui, &shared, |p| p.auto_grid = super::layout::auto_grid(w, h));
            }
        }
    });
    st.on_set_focus({
        let (shared, weak) = (shared.clone(), ui.as_weak());
        move |i| {
            if let (Some(ui), Some(kind)) = (weak.upgrade(), Kind::from_index(i)) {
                update(&ui, &shared, |p| { p.focus = kind; p.slots[0].kind = kind; });
            }
        }
    });
    st.on_set_readout({
        let (shared, weak) = (shared.clone(), ui.as_weak());
        move |on| {
            if let Some(ui) = weak.upgrade() { update(&ui, &shared, |p| p.readout = on); }
        }
    });
    st.on_set_resolution({
        let (shared, weak) = (shared.clone(), ui.as_weak());
        move |i| {
            if let (Some(ui), Some(r)) = (weak.upgrade(), Resolution::from_index(i)) {
                update(&ui, &shared, |p| p.resolution = r);
            }
        }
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
                    3 => s.hist_mode = HistogramMode::ALL.get(value as usize).copied().unwrap_or_default(),
                    4 => s.freq_2d = on,
                    5 => s.vector_band = value.clamp(0, 3),
                    6 => s.vector_zoom = value.clamp(0, 2),
                    7 => s.vector_targets = on,
                    8 => s.vector_skin = on,
                    9 => s.colourise = on,
                    11 => s.graticule = on,
                    12 => s.hover = on,
                    13 => s.frequency_chroma = on,
                    14 => *s = super::layout::Slot::new(s.kind),
                    15 => s.clip_markers = on,
                    16 => s.glow = on,
                    17 => s.lowpass = on,
                    18 => s.scale = if on { ScaleKind::Percent } else { ScaleKind::TenBit },
                    _ => {}
                }
            });
        }
    });
    st.on_set_gain({
        let (shared, weak) = (shared.clone(), ui.as_weak());
        move |slot, gain| {
            if !gain.is_finite() { return; }
            if let Some(ui) = weak.upgrade() {
                update(&ui, &shared, |p| {
                    if let Some(s) = usize::try_from(slot).ok().and_then(|i| p.slots.get_mut(i)) {
                        s.gain = gain.clamp(0.25, 4.0);
                    }
                });
            }
        }
    });
    st.on_set_gain_text({
        let (shared, weak) = (shared.clone(), ui.as_weak());
        move |slot, text| {
            let Ok(gain) = text.trim().parse::<f32>() else { return };
            if !gain.is_finite() { return; }
            if let Some(ui) = weak.upgrade() {
                update(&ui, &shared, |p| {
                    if let Some(s) = usize::try_from(slot).ok().and_then(|i| p.slots.get_mut(i)) {
                        s.gain = gain.clamp(0.25, 4.0);
                    }
                });
            }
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
