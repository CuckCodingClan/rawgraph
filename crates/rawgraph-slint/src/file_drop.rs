//! Native winit file events; positions are window-local logical pixels.
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::time::Duration;

use slint::winit_030::{winit::event::WindowEvent, EventResult, WinitWindowAccessor};
use slint::ComponentHandle;

use crate::{drop_ghost, graph_glue, Ctx, GraphState, MainWindow, Shared};

/// How often the ghost follows the cursor while files hover (an OLE drag on Windows sends no CursorMoved).
const GHOST_TICK: Duration = Duration::from_millis(30);

#[derive(Default)]
struct Pending {
    cursor: Option<[f32; 2]>,
    paths: Vec<PathBuf>,
    position: Option<[f32; 2]>,
    scheduled: bool,
    hovering: bool,
    /// Repeats while files hover: moves the ghost with the native cursor.
    ticker: Rc<slint::Timer>,
}

fn logical(p: [f64; 2], scale: f64) -> [f32; 2] {
    [(p[0] / scale) as f32, (p[1] / scale) as f32]
}

/// Where a drop that did not land on the graph canvas places its nodes: the canvas centre.
fn canvas_centre(ui: &MainWindow) -> [f32; 2] {
    let gs = ui.global::<GraphState>();
    [gs.get_canvas_w() / 2.0, gs.get_canvas_h() / 2.0]
}

fn canvas_position(ui: &MainWindow, position: Option<[f32; 2]>) -> Option<[f32; 2]> {
    let p = position?;
    let gs = ui.global::<GraphState>();
    let q = [p[0] - gs.get_canvas_x(), p[1] - gs.get_canvas_y()];
    (q[0] >= 0.0 && q[1] >= 0.0 && q[0] < gs.get_canvas_w() && q[1] < gs.get_canvas_h()).then_some(q)
}

/// The canvas position the ghost is drawn at: only while files hover, and only over the canvas.
fn ghost_cursor(hovering: bool, canvas: Option<[f32; 2]>) -> Option<[f32; 2]> {
    if hovering { canvas } else { None }
}

/// Updates the canvas frame and the ghost for a cursor at window position `cursor`.
fn refresh_ghost(ui: &MainWindow, ctx: &Weak<RefCell<Ctx>>, hovering: bool, cursor: Option<[f32; 2]>) {
    let at = ghost_cursor(hovering, canvas_position(ui, cursor));
    ui.global::<GraphState>().set_drop_hover(at.is_some());
    drop_ghost::show(ui, ctx, at);
}

/// Hides the ghost and the frame and stops following the cursor.
fn end_hover(ui: &MainWindow, state: &mut Pending) {
    state.hovering = false;
    state.ticker.stop();
    ui.global::<GraphState>().set_drop_hover(false);
    drop_ghost::clear(ui);
}

// OLE drag-over does not necessarily send CursorMoved; query the native cursor on Windows.
#[cfg(windows)]
fn current_cursor(window: &slint::Window, fallback: Option<[f32; 2]>) -> Option<[f32; 2]> {
    use slint::winit_030::WinitWindowAccessor;
    use windows_sys::Win32::{Foundation::POINT, UI::WindowsAndMessaging::GetCursorPos};
    let mut point = POINT { x: 0, y: 0 };
    // SAFETY: GetCursorPos writes to a valid POINT for the duration of this call.
    if unsafe { GetCursorPos(&mut point) } == 0 {
        return fallback;
    }
    window.with_winit_window(|w| {
        let origin = w.inner_position().ok()?;
        Some(logical([(point.x - origin.x) as f64, (point.y - origin.y) as f64], w.scale_factor()))
    }).flatten().or(fallback)
}

#[cfg(not(windows))]
fn current_cursor(_window: &slint::Window, fallback: Option<[f32; 2]>) -> Option<[f32; 2]> {
    fallback
}

pub fn install(ui: &MainWindow, ctx: &Shared) {
    let pending = Rc::new(RefCell::new(Pending::default()));
    let weak = ui.as_weak();
    let ctx = Rc::downgrade(ctx);
    ui.window().on_winit_window_event(move |window, event| {
        // Any press, drag, wheel or key makes a running full-resolution scope frame give way (#160).
        if let Some(input) = crate::scope_frame::input_of(event) {
            crate::scope_frame::note_input(input);
        }
        let Some(ui) = weak.upgrade() else { return EventResult::Propagate };
        let mut state = pending.borrow_mut();
        match event {
            WindowEvent::Focused(true) => {
                if let Some(ctx) = ctx.upgrade() {
                    if let Ok(mut c) = ctx.try_borrow_mut() {
                        c.folder_check = std::time::Instant::now() - Duration::from_secs(3);
                    }
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                state.cursor = Some(logical([position.x, position.y], window.scale_factor() as f64));
                // Full screen: the top edge reveals the bar (the hook is shared: a window has one).
                if let Some(c) = state.cursor {
                    crate::titlebar::cursor_moved(&ui, c[1]);
                }
                if state.hovering {
                    refresh_ghost(&ui, &ctx, true, state.cursor);
                }
            }
            // Snap, maximise by the system, full screen: the caption buttons and borders follow the real state.
            WindowEvent::Resized(_) => crate::titlebar::sync(&ui, window),
            WindowEvent::HoveredFile(_) => {
                state.hovering = true;
                refresh_ghost(&ui, &ctx, true, current_cursor(window, state.cursor));
                if !state.ticker.running() {
                    let (pending, weak, ctx) = (Rc::downgrade(&pending), weak.clone(), ctx.clone());
                    state.ticker.start(slint::TimerMode::Repeated, GHOST_TICK, move || {
                        let (Some(pending), Some(ui)) = (pending.upgrade(), weak.upgrade()) else { return };
                        let Ok(state) = pending.try_borrow() else { return };
                        if !state.hovering {
                            return;
                        }
                        refresh_ghost(&ui, &ctx, true, current_cursor(ui.window(), state.cursor));
                    });
                }
            }
            WindowEvent::HoveredFileCancelled => end_hover(&ui, &mut state),
            WindowEvent::DroppedFile(path) => {
                end_hover(&ui, &mut state);
                if state.paths.is_empty() {
                    state.position = canvas_position(&ui, current_cursor(window, state.cursor));
                }
                state.paths.push(path.clone());
                if !state.scheduled {
                    state.scheduled = true;
                    let (pending, weak, ctx) = (pending.clone(), weak.clone(), ctx.clone());
                    slint::Timer::single_shot(Duration::from_millis(1), move || {
                        let (paths, position) = {
                            let mut state = pending.borrow_mut();
                            state.scheduled = false;
                            (std::mem::take(&mut state.paths), state.position.take())
                        };
                        if let (Some(ui), Some(ctx)) = (weak.upgrade(), ctx.upgrade()) {
                            // Off the canvas (gallery, viewer, panels): new Source nodes in the middle of the graph,
                            // unconnected; image files join the selected Source. On the canvas a new Source autoconnects.
                            let on_canvas = position.is_some();
                            let position = position.unwrap_or_else(|| canvas_centre(&ui));
                            if let Ok(mut c) = ctx.try_borrow_mut() {
                                graph_glue::drop_paths(&ui, &mut c, &paths, position, on_canvas);
                            }
                        }
                    });
                }
            }
            _ => {}
        }
        EventResult::Propagate
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn physical_position_is_scaled_to_logical() {
        assert_eq!(logical([300.0, 150.0], 1.5), [200.0, 100.0]);
    }

    #[test]
    fn the_ghost_shows_only_while_hovering_over_the_canvas() {
        assert_eq!(ghost_cursor(true, Some([5.0, 6.0])), Some([5.0, 6.0]));
        assert_eq!(ghost_cursor(true, None), None, "cursor left the canvas");
        assert_eq!(ghost_cursor(false, Some([5.0, 6.0])), None, "after a drop or a cancel");
    }

    #[test]
    fn pending_paths_are_batched_in_order() {
        let mut p = Pending::default();
        p.paths.push(PathBuf::from("one"));
        p.paths.push(PathBuf::from("two"));
        assert_eq!(std::mem::take(&mut p.paths), vec![PathBuf::from("one"), PathBuf::from("two")]);
        assert!(p.paths.is_empty());
    }
}
