//! Stabilize node: the analysis job of the Controls column. The job runs on a worker thread (the pattern of
//! `export.rs`: a progress record behind a mutex, a timer that polls it), can be stopped and continued, and
//! stores its result in the node as one undoable data change. The widgets are `StabilizeCard`
//! (`ui/node_sections.slint`), their state `ControlsState` (`ui/controls.slint`).

use std::cell::RefCell;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use rawgraph_core::{Graph, NodeData, NodeId, NodeKind, StabilizeAnalysis, TrackSet};
use rawgraph_engine::{analyze_stabilize, stabilize_data_image, stabilize_status, CancelToken, StabilizeState, StabilizeStatus};
use slint::ComponentHandle;

use crate::app::App;
use crate::provider::Provider;
use crate::{ControlsState, Ctx, MainWindow, Shared};

#[derive(Clone, Default)]
struct Progress {
    running: bool,
    cancelling: bool,
    done: usize,
    total: usize,
}

static PROGRESS: Mutex<Progress> = Mutex::new(Progress { running: false, cancelling: false, done: 0, total: 0 });
static RESULT: Mutex<Option<Result<StabilizeAnalysis, String>>> = Mutex::new(None);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

struct Env {
    weak: slint::Weak<MainWindow>,
    ctx: Shared,
    provider: Arc<Provider>,
}

#[derive(Default)]
struct State {
    cancel: Option<CancelToken>,
    /// The node the running job belongs to.
    node: Option<NodeId>,
    /// The project the running job belongs to (`Ctx::project_gen` at its start): after a project change
    /// the job is cancelled and its result dropped, never stored into a node of the same id elsewhere.
    project: u64,
    /// The status of the selected node, valid for one project state (`App::token`, node). It does not
    /// depend on the viewed image.
    status: Option<((u64, NodeId), Option<StabilizeStatus>)>,
    /// What the last job said when it failed.
    problem: String,
    polling: bool,
}

thread_local! {
    static ST: RefCell<State> = RefCell::new(State::default());
    static ENV: RefCell<Option<Env>> = const { RefCell::new(None) };
}

/// The line that says how the analysis stands. The bool is true for a state that needs the user to act.
pub fn status_line(s: &StabilizeStatus) -> (String, bool) {
    match s.state {
        StabilizeState::NotAnalysed => ("Not analysed: the images pass through unchanged until you analyse the sequence.".to_owned(), true),
        StabilizeState::Partial => (format!("Stopped after {} of {} images. Continue to finish the analysis.", s.analysed, s.images), true),
        StabilizeState::OutOfDate => ("The images or settings changed since the analysis: the images pass through unchanged. Analyse again.".to_owned(), true),
        StabilizeState::Current => {
            let mut t = format!("Analysed: {} images", s.analysed);
            if s.skipped > 0 {
                t.push_str(&format!(", {} skipped", s.skipped));
            }
            if let Some(k) = s.crop {
                t.push_str(&format!(", crop {:.0} %", k * 100.0));
            }
            (t, false)
        }
    }
}

fn running_text(p: &Progress) -> String {
    if p.cancelling {
        "Stopping…".to_owned()
    } else {
        format!("Analysing {} / {}", p.done, p.total)
    }
}

/// Pushes the Stabilize card for the selected node.
pub fn refresh(ui: &MainWindow, app: &App) {
    let s = ui.global::<ControlsState>();
    let sel = app.graph().zip(app.node).zip(app.image).and_then(|((g, id), image)| Some((g, g.node(id)?, id, image))).filter(|(_, n, _, _)| n.group().is_none() && n.kind == NodeKind::Stabilize);
    let Some((g, _, id, _)) = sel else {
        s.set_stab_shown(false);
        return;
    };
    let p = lock(&PROGRESS).clone();
    let job_here = p.running && ST.with(|st| st.borrow().node) == Some(id);
    let busy = p.running; // one job at a time
    s.set_stab_shown(true);
    s.set_stab_running(job_here);
    s.set_stab_busy(busy);
    s.set_stab_frac(if p.total == 0 { 0.0 } else { (p.done as f32 / p.total as f32).clamp(0.0, 1.0) });
    s.set_stab_progress(if job_here { running_text(&p).into() } else { Default::default() });

    let key = (app.token, id);
    let status = ST.with(|st| {
        let mut st = st.borrow_mut();
        if st.status.as_ref().is_none_or(|(k, _)| *k != key) {
            let fresh = ENV.with(|e| e.borrow().as_ref().map(|e| e.provider.clone())).and_then(|prov| stabilize_status(g, id, prov.as_ref()));
            st.status = Some((key, fresh));
        }
        st.status.as_ref().and_then(|(_, v)| v.clone())
    });
    let problem = ST.with(|st| st.borrow().problem.clone());
    let (line, warn) = match (&status, problem.is_empty()) {
        (_, false) => (problem, true),
        (Some(v), _) => status_line(v),
        (None, _) => ("No images".to_owned(), true),
    };
    s.set_stab_status(line.into());
    s.set_stab_warn(warn);
    let state = status.as_ref().map(|v| v.state);
    s.set_stab_label(
        match state {
            Some(StabilizeState::Partial) => "Continue",
            Some(StabilizeState::Current) | Some(StabilizeState::OutOfDate) => "Re-analyze",
            _ => "Analyze",
        }
        .into(),
    );
    s.set_stab_can_restart(state == Some(StabilizeState::Partial));
    // Notes (skipped images, the crop floor, a single tracked point …), a few of them.
    let notes = status.map(|v| v.notes).unwrap_or_default();
    let mut text = notes.iter().take(4).cloned().collect::<Vec<_>>().join("\n");
    if notes.len() > 4 {
        text.push_str(&format!("\n… and {} more", notes.len() - 4));
    }
    s.set_stab_note(text.into());
    if p.running {
        poll();
    }
}

/// The stored analysis of the node, to continue it.
fn stored(g: &Graph, node: NodeId, prov: &Provider) -> Option<StabilizeAnalysis> {
    let img = stabilize_data_image(g, node, prov)?;
    match g.node(node)?.data(img) {
        Some(NodeData::Tracking(t)) => t.analysis.clone(),
        _ => None,
    }
}

/// Starts the job for the selected Stabilize node. `restart` throws away a stopped analysis.
fn start(ui: &MainWindow, c: &mut Ctx, restart: bool) {
    if lock(&PROGRESS).running {
        return;
    }
    let Some(node) = c.app.node else { return };
    let Some(graph) = c.app.graph().filter(|g| g.node(node).is_some_and(|n| n.kind == NodeKind::Stabilize)).cloned() else { return };
    let resume = if restart { None } else { stored(&graph, node, &c.provider).filter(|a| !a.complete) };
    let provider = c.provider.clone();
    let cancel = CancelToken::new();
    *lock(&PROGRESS) = Progress { running: true, cancelling: false, done: resume.as_ref().map_or(0, |a| a.frames.len()), total: 0 };
    *lock(&RESULT) = None;
    ST.with(|st| {
        let mut st = st.borrow_mut();
        st.cancel = Some(cancel.clone());
        st.node = Some(node);
        st.project = c.project_gen.load(std::sync::atomic::Ordering::SeqCst);
        st.problem.clear();
    });
    let token = cancel.clone();
    let spawned = std::thread::Builder::new().name("rawgraph-stabilize".into()).spawn(move || {
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            analyze_stabilize(
                &graph,
                node,
                provider.as_ref(),
                &token,
                &mut |done, total| {
                    let mut p = lock(&PROGRESS);
                    p.done = done;
                    p.total = total;
                },
                resume,
            )
        }));
        let result = match outcome {
            Ok(Ok(a)) => Ok(a),
            Ok(Err(e)) => Err(format!("{e}")),
            Err(_) => Err("internal error in the analysis".to_owned()),
        };
        *lock(&RESULT) = Some(result);
    });
    if let Err(e) = spawned {
        lock(&PROGRESS).running = false;
        ST.with(|st| st.borrow_mut().problem = format!("cannot start the analysis: {e}"));
    }
    super::refresh(ui, &c.app);
    poll();
}

/// Stores the result of a job in the node: one data change, so one undo step.
fn store(c: &mut Ctx, node: NodeId, a: StabilizeAnalysis) -> bool {
    let prov = c.provider.clone();
    let Some(project) = c.app.project.as_mut() else { return false };
    let Some(img) = stabilize_data_image(&project.graph, node, prov.as_ref()) else { return false };
    let Some(n) = project.graph.node_mut(node) else { return false };
    let mut t: TrackSet = match n.data(img) {
        Some(NodeData::Tracking(t)) => t.clone(),
        _ => TrackSet::default(),
    };
    t.analysis = Some(a);
    if !n.set_data(img, Some(NodeData::Tracking(t))) {
        return false;
    }
    c.app.touch();
    true
}

/// Hands a finished job over to the project and shows the new state.
fn finish(ui: &MainWindow, c: &mut Ctx, result: Result<StabilizeAnalysis, String>) {
    lock(&PROGRESS).running = false;
    let (node, project) = ST.with(|st| {
        let mut st = st.borrow_mut();
        st.cancel = None;
        (st.node.take(), st.project)
    });
    // Another project is open now: the result belongs to the old one.
    let node = node.filter(|_| project == c.project_gen.load(std::sync::atomic::Ordering::SeqCst));
    match (result, node) {
        (Ok(a), Some(node)) => {
            if !store(c, node, a) {
                ST.with(|st| st.borrow_mut().problem = "The result could not be stored (the node is gone or the data was refused).".to_owned());
            }
            super::after_change(ui, c);
            crate::thumbs_stale(c);
        }
        (Err(e), _) => {
            ST.with(|st| st.borrow_mut().problem = format!("Analysis failed: {e}"));
            super::refresh(ui, &c.app);
        }
        (Ok(_), None) => {}
    }
}

/// 120 ms timer while a job runs: progress, and the hand-over of the result.
fn poll() {
    let go = ST.with(|st| !std::mem::replace(&mut st.borrow_mut().polling, true));
    if !go {
        return;
    }
    slint::Timer::single_shot(Duration::from_millis(120), || {
        ST.with(|st| st.borrow_mut().polling = false);
        let Some((weak, ctx)) = ENV.with(|e| e.borrow().as_ref().map(|e| (e.weak.clone(), e.ctx.clone()))) else { return };
        let Some(ui) = weak.upgrade() else { return };
        // Borrow first: a result taken while the context is busy would be lost (and the card stuck).
        let Ok(mut c) = ctx.try_borrow_mut() else {
            poll();
            return;
        };
        let finished = lock(&RESULT).take();
        // A project change stops the job; its result is dropped in `finish`.
        if finished.is_none() && ST.with(|st| st.borrow().project) != c.project_gen.load(std::sync::atomic::Ordering::SeqCst) {
            if let Some(cancel) = ST.with(|st| st.borrow().cancel.clone()) {
                cancel.cancel();
            }
        }
        match finished {
            Some(result) => finish(&ui, &mut c, result),
            None => {
                super::refresh(&ui, &c.app);
                if lock(&PROGRESS).running {
                    poll();
                }
            }
        }
    });
}

pub fn wire(ui: &MainWindow, ctx: &Shared) {
    let provider = ctx.borrow().provider.clone();
    ENV.with(|e| *e.borrow_mut() = Some(Env { weak: ui.as_weak(), ctx: ctx.clone(), provider }));
    let s = ui.global::<ControlsState>();
    for restart in [false, true] {
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        let run = move || {
            let (Some(ui), Ok(mut c)) = (weak.upgrade(), ctx.try_borrow_mut()) else { return };
            start(&ui, &mut c, restart);
        };
        if restart {
            s.on_stab_restart(run);
        } else {
            s.on_stab_analyze(run);
        }
    }
    s.on_stab_cancel(|| {
        if let Some(cancel) = ST.with(|st| st.borrow().cancel.clone()) {
            cancel.cancel();
            lock(&PROGRESS).cancelling = true;
        }
    });
}
