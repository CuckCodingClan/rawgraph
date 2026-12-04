//! Slint glue of the scopes panel: `ScopesState` global <-> panel state and analysis frames.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use rawgraph_scope_prep::{ParadeMode, WaveformMode};
use slint::{ComponentHandle, Image, ModelRc, SharedString, VecModel};

use super::layout::{Kind, Layout, Panel};
use super::view::{self, Frame, PaneView};
use super::{needs_resample, spawn_thread, Shared};
use crate::{MainWindow, ReadoutSpan, ScopeSlot, ScopesState};

thread_local! {
    /// Newest frame shown (UI thread): pictures stay while only the layout / a mode changes.
    static LAST: RefCell<Option<Frame>> = const { RefCell::new(None) };
    static RESAMPLE: RefCell<Option<Rc<dyn Fn()>>> = const { RefCell::new(None) };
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
    st.set_slots(ModelRc::new(VecModel::from(frame.panes.iter().map(slot_of).collect::<Vec<_>>())));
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

/// Applies `change` to the panel, shows the new arrangement and asks for a new analysis.
fn update(ui: &MainWindow, shared: &Arc<Shared>, change: impl FnOnce(&mut Panel)) {
    let panel = {
        let mut inner = shared.lock();
        let before = inner.panel.clone();
        change(&mut inner.panel);
        if inner.panel == before {
            return;
        }
        inner.sched.rerun();
        inner.panel.clone()
    };
    show(ui, transition(&panel));
    shared.wake.notify_one();
    if needs_resample(shared) {
        if let Some(f) = RESAMPLE.with(|r| r.borrow().clone()) {
            f();
        }
    }
}

/// Starts the scope thread and wires the panel callbacks. Call once with the window.
pub fn init(ui: &MainWindow) {
    let st = ui.global::<ScopesState>();
    let targets = view::target_positions();
    st.set_target_x(ModelRc::new(VecModel::from(targets.iter().map(|t| t.0).collect::<Vec<f32>>())));
    st.set_target_y(ModelRc::new(VecModel::from(targets.iter().map(|t| t.1).collect::<Vec<f32>>())));

    let shared = Arc::new(Shared::new());
    if super::HANDLE.set(shared.clone()).is_err() {
        return;
    }
    show(ui, view::empty_frame(&Panel::default()));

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
