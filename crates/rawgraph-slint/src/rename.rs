//! File > Rename files… and File > Undo last rename (port of the egui `rename_ops.rs`, `rename_ui.rs` and
//! `app/rename.rs`). The file work itself (plan, conflicts, two-phase rename, verification, rollback, undo log,
//! recovery) is the shared crate `rawgraph_rename`; the project side is here: every renamed file that is an image
//! of the project keeps its id, hash, rating and edits, only its path changes.
//!
//! The pure part (rule fields, sources, plan, rows, refusal, log, relink, recover) works on a `Project` and is tested
//! below with temp files only. The glue at the end drives `RenameUi` (ui/rename.slint). The rename runs on its own
//! thread (`rawgraph-rename`) with a cancel flag (cancel puts every file back); the UI thread only polls progress and
//! the finished report from a 100 ms timer. A file is only ever renamed through that explicit run, never overwritten,
//! never deleted: the plan blocks every collision before anything is touched.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use rawgraph_core::ImageId;
use rawgraph_project::Project;
use rawgraph_rename::names::key;
use rawgraph_rename::{
    build, check_blocks, BlockReport, CaptionSheet, CaseChange, Control, Counter, EntryKind, ExtCase, Move, NumberPattern, Plan, PlanOptions, RealFs, RenameLog, RenameRules, RunState, SheetBinding,
    SheetColumns, SourceFile,
};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::{Ctx, MainWindow, RenameRow, RenameUi, Shared};

// ---- rule fields (what the user typed) ----

#[derive(Clone, Debug, PartialEq)]
pub struct RuleFields {
    pub template: String,
    pub counter_start: i64,
    pub counter_step: i64,
    pub counter_pad: usize,
    pub find: String,
    pub replace: String,
    pub regex: bool,
    pub case_sensitive: bool,
    pub case: CaseChange,
    pub ext_case: ExtCase,
    /// Rename same-stem files (RAW + JPEG) together.
    pub pairs: bool,
    /// Where the photo number sits in a file name: `last`, `first` or a regular expression with a group.
    pub pattern: String,
}

impl Default for RuleFields {
    fn default() -> Self {
        RuleFields {
            template: "{stem}".to_owned(),
            counter_start: 1,
            counter_step: 1,
            counter_pad: 3,
            find: String::new(),
            replace: String::new(),
            regex: false,
            case_sensitive: true,
            case: CaseChange::None,
            ext_case: ExtCase::Keep,
            pairs: false,
            pattern: "last".to_owned(),
        }
    }
}

impl RuleFields {
    pub fn rules(&self) -> Result<RenameRules, String> {
        Ok(RenameRules {
            template: self.template.clone(),
            counter: Counter { start: self.counter_start, step: self.counter_step, pad: self.counter_pad },
            find: self.find.clone(),
            replace: self.replace.clone(),
            regex: self.regex,
            case_sensitive: self.case_sensitive,
            case: self.case,
            ext_case: self.ext_case,
            number_pattern: NumberPattern::parse(&self.pattern)?,
        })
    }
}

pub fn case_from_index(i: i32) -> CaseChange {
    match i {
        1 => CaseChange::Lower,
        2 => CaseChange::Upper,
        3 => CaseChange::Title,
        _ => CaseChange::None,
    }
}

pub fn ext_from_index(i: i32) -> ExtCase {
    match i {
        1 => ExtCase::Lower,
        2 => ExtCase::Upper,
        _ => ExtCase::Keep,
    }
}

/// A number typed in a field: empty or unreadable text gives `default`, the rest is kept inside `lo..=hi`.
pub fn parse_number(text: &str, default: i64, lo: i64, hi: i64) -> i64 {
    text.trim().parse::<i64>().map_or(default, |v| v.clamp(lo, hi))
}

/// The caption sheet section of the dialog.
#[derive(Clone, Debug, PartialEq)]
pub struct SheetFields {
    pub path: String,
    pub col_number: String,
    pub col_name: String,
    pub col_caption: String,
    /// Sheet (tab) name; empty = the first one.
    pub tab: String,
}

/// Reads the sheet file with the chosen columns and number pattern.
pub fn load_sheet(f: &SheetFields, pattern: &str) -> Result<SheetBinding, String> {
    let col = |s: &str, what: &str| rawgraph_rename::sheet::column_from_letters(s).ok_or_else(|| format!("{what} column {s:?} is not a column letter (A, B, ...)"));
    let cols = SheetColumns { number: col(&f.col_number, "Number")?, name: col(&f.col_name, "Name")?, caption: col(&f.col_caption, "Caption")? };
    let pattern = NumberPattern::parse(pattern)?;
    let tab = f.tab.trim();
    let sheet = CaptionSheet::load(Path::new(f.path.trim()), &cols, (!tab.is_empty()).then_some(tab)).map_err(|e| e.to_string())?;
    Ok(SheetBinding { sheet, pattern })
}

// ---- plan ----

/// The chosen images as rename sources, in the given order (the counter follows it). Images the project does not
/// know are left out.
pub fn sources(project: &Project, ids: &[ImageId]) -> Vec<SourceFile> {
    ids.iter()
        .filter_map(|id| project.image(*id))
        .map(|e| {
            let camera = match (&e.capture.make, &e.capture.model) {
                (_, Some(model)) if !model.trim().is_empty() => Some(model.clone()),
                (Some(make), _) if !make.trim().is_empty() => Some(make.clone()),
                _ => None,
            };
            SourceFile { key: e.id.0, path: e.path.clone(), capture_unix_ms: e.capture.captured_unix_ms, camera }
        })
        .collect()
}

/// A plan and, when a caption sheet is used, its block check.
pub struct Planned {
    pub plan: Plan,
    pub blocks: Option<BlockReport>,
}

/// The preview: old -> new for every file, with every conflict. Touches nothing on disk (it only looks).
pub fn make_plan(project: &Project, ids: &[ImageId], rules: &RuleFields, sheet: Option<&CaptionSheet>) -> Result<Planned, String> {
    let plan = build(&sources(project, ids), &rules.rules()?, sheet, &PlanOptions { pairs: rules.pairs })?;
    let blocks = sheet.map(|s| check_blocks(&plan, s));
    Ok(Planned { plan, blocks })
}

/// The sheet fields name a sheet and the template uses it: then the block check must have been looked at.
pub fn uses_sheet(template: &str, sheet_loaded: bool) -> bool {
    sheet_loaded && (template.contains("{sheet_name}") || template.contains("{caption}"))
}

/// One line of the preview table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub tag: &'static str,
    pub old: String,
    pub new: String,
    pub problem: String,
    pub bad: bool,
    pub changed: bool,
}

pub fn rows(plan: &Plan, only_problems: bool) -> Vec<Row> {
    plan.entries
        .iter()
        .filter(|e| !only_problems || !e.problems.is_empty())
        .map(|e| {
            let bad = !e.problems.is_empty();
            Row {
                tag: match e.kind {
                    EntryKind::Main => "",
                    EntryKind::Sidecar => "sidecar",
                    EntryKind::Pair => "pair",
                },
                old: e.old_name(),
                new: if e.changed() || bad { e.new_name() } else { "(unchanged)".to_owned() },
                problem: e.problems.iter().map(|p| p.message()).collect::<Vec<_>>().join("; "),
                bad,
                changed: e.changed(),
            }
        })
        .collect()
}

/// "12 file(s) + 3 sidecar/pair file(s), 10 will be renamed, no conflicts" and whether it is a blocking state.
pub fn summary(plan: &Plan) -> (String, bool) {
    let main = plan.entries.iter().filter(|e| e.kind == EntryKind::Main).count();
    let extra = plan.entries.len() - main;
    let changes = plan.change_count();
    let mut text = format!("{main} file(s)");
    if extra > 0 {
        text.push_str(&format!(" + {extra} sidecar/pair file(s)"));
    }
    text.push_str(&format!(", {changes} will be renamed"));
    if plan.blocked() {
        text.push_str(&format!(" - {} with conflicts, fix them to continue", plan.problem_count()));
        (text, true)
    } else if changes == 0 {
        text.push_str(" - no name changes");
        (text, false)
    } else {
        text.push_str(" - no conflicts");
        (text, false)
    }
}

/// The block check as text: what the sheet and the folder do not agree on, then one line per block.
pub fn block_lines(plan: &Plan, report: &BlockReport) -> String {
    let mut out: Vec<String> = Vec::new();
    let list = |out: &mut Vec<String>, title: &str, items: Vec<String>| {
        if !items.is_empty() {
            let more = if items.len() > 24 { format!(" ... and {} more", items.len() - 24) } else { String::new() };
            out.push(format!("{title}: {}{more}", items.iter().take(24).cloned().collect::<Vec<_>>().join(", ")));
        }
    };
    list(&mut out, "Numbers of the sheet with no file", report.missing_numbers.iter().map(u64::to_string).collect());
    list(&mut out, "Numbers carried by several different files", report.duplicate_numbers.iter().map(|(n, v)| format!("{n} ({} files)", v.len())).collect());
    list(&mut out, "Files whose number is not in the sheet", report.unknown_numbers.iter().map(|(n, _)| n.to_string()).collect());
    list(&mut out, "Files without a number in the name", report.no_number.iter().filter_map(|&i| plan.entries.get(i)).map(|e| e.old_name()).collect());
    if !report.has_warnings() {
        out.push("No gaps, no duplicates: every number of the folder has exactly one row.".to_owned());
    }
    out.push(String::new());
    let one = |i: Option<usize>| -> String { i.and_then(|i| plan.entries.get(i)).map_or_else(|| "-".to_owned(), |e| format!("{} -> {}", e.old_name(), e.new_name())) };
    for b in report.blocks.iter().take(300) {
        let caption = if b.caption.is_empty() { "(no caption)" } else { b.caption.as_str() };
        let range = if b.first_no == b.last_no { format!("No. {}", b.first_no) } else { format!("No. {} - {}", b.first_no, b.last_no) };
        out.push(format!("{caption}, {range}, {} of {} in the folder; first: {}; last: {}", b.in_folder, b.expected(), one(b.first), one(b.last)));
    }
    if report.blocks.len() > 300 {
        out.push(format!("... and {} more blocks", report.blocks.len() - 300));
    }
    out.join("\n")
}

// ---- refusal, log, project ----

/// What else is running in the application.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Activity {
    pub scanning: bool,
    pub exporting: bool,
    /// Another job that reads the image files (named for the message).
    pub other: Option<&'static str>,
}

/// Why a rename must not run now, in plain words. The rename tool refuses while anything works on the files.
pub fn refusal(a: &Activity) -> Option<String> {
    if a.scanning {
        return Some("A folder scan is running; wait until it has finished".to_owned());
    }
    if a.exporting {
        return Some("An export is running; wait until it has finished".to_owned());
    }
    a.other.map(|o| format!("{o} is running; wait until it has finished"))
}

/// The undo log of a project: one file per project in `<data folder>/rename/`.
pub fn log_path(root: &Path, project_uuid: &str) -> PathBuf {
    let safe: String = project_uuid.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
    let safe = if safe.is_empty() { "project".to_owned() } else { safe };
    root.join("rename").join(format!("{safe}.rename-log.json"))
}

/// Whether "Undo last rename" has something to undo, and how many interrupted runs the journal holds.
pub fn log_state(path: &Path) -> (bool, usize) {
    match RenameLog::load(path) {
        Ok(l) => (l.last_undoable().is_some(), l.interrupted()),
        Err(_) => (false, 0),
    }
}

/// Whether any file of the journal entries is an image of the open project (a log of another project must not be
/// undone here).
fn belongs_to_project(project: &Project, entries: &[rawgraph_rename::log::LogEntry]) -> bool {
    let keys: HashSet<String> = project.images().iter().map(|e| key(&e.path)).collect();
    entries.iter().any(|e| keys.contains(&key(&e.old)) || keys.contains(&key(&e.new)))
}

/// Why the log cannot be used for this project, if so (the message says why).
pub fn log_refusal(project: &Project, log: &Path, undo: bool) -> Option<String> {
    let l = match RenameLog::load(log) {
        Ok(l) => l,
        Err(e) => return Some(format!("The rename log is unusable: {e}")),
    };
    let runs: Vec<&rawgraph_rename::RunRecord> = if undo {
        l.last_undoable().into_iter().collect()
    } else {
        l.runs.iter().filter(|r| matches!(r.state, RunState::Started | RunState::Phase1Done | RunState::RollingBack)).collect()
    };
    if runs.iter().any(|r| !belongs_to_project(project, &r.entries)) {
        return Some("The last rename in the log was done for another project (none of its files are images of this project); it is not undone or recovered here".to_owned());
    }
    None
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    /// Files whose name changed on disk (sidecars and pairs included).
    pub files: usize,
    /// Images of the project that now point at the new names.
    pub images: usize,
    pub warning: Option<String>,
}

/// Points the project at renamed files. All-or-nothing; files that are not images of the project (sidecars, other
/// formats) are skipped.
pub fn relink(project: &mut Project, moves: &[Move]) -> Result<usize, String> {
    let by_path: HashMap<String, ImageId> = project.images().iter().map(|e| (key(&e.path), e.id)).collect();
    let pairs: Vec<(ImageId, PathBuf)> = moves.iter().filter_map(|m| by_path.get(&key(&m.old)).map(|id| (*id, m.new.clone()))).collect();
    if pairs.is_empty() {
        return Ok(0);
    }
    project.apply_renames(&pairs).map_err(|e| e.to_string())
}

/// What happens after the files are renamed: the project follows; if it cannot, the files are renamed back.
fn follow_up(project: &mut Project, log: &Path, report: rawgraph_rename::RunReport) -> Result<Outcome, String> {
    match relink(project, &report.moved) {
        Ok(images) => Ok(Outcome { files: report.moved.len(), images, warning: report.log_warning }),
        Err(e) => match rawgraph_rename::undo_last(log, &RealFs) {
            Ok(_) => Err(format!("The project could not follow the new names ({e}); the files were renamed back")),
            Err(u) => Err(format!("The project could not follow the new names ({e}) and putting the files back failed: {u}")),
        },
    }
}

fn undo_follow_up(project: &mut Project, report: rawgraph_rename::RunReport) -> Result<Outcome, String> {
    let images = relink(project, &report.moved).map_err(|e| format!("The files were renamed back, but the project could not follow: {e}"))?;
    Ok(Outcome { files: report.moved.len(), images, warning: report.log_warning })
}

/// Finishes the runs a crash or power loss interrupted: a run whose files are all at their new names is recorded as
/// done and the project follows; any other is put back through the temporary names and the project points at the old
/// names again. Returns the text and how many images of the project followed.
pub fn recover(project: &mut Project, log: &Path, activity: &Activity) -> Result<(String, usize), String> {
    if let Some(r) = refusal(activity) {
        return Err(r);
    }
    if let Some(r) = log_refusal(project, log, false) {
        return Err(r);
    }
    let rep = rawgraph_rename::recover_interrupted(log, &RealFs).map_err(|e| e.to_string())?;
    let followed = relink(project, &rep.relink).map_err(|e| format!("The files are in order, but the project could not follow: {e}"))?;
    project.refresh_missing();
    let mut text = if rep.lines.is_empty() { "Nothing to put back".to_owned() } else { rep.lines.join("; ") };
    if followed > 0 {
        text.push_str(&format!("; {followed} image(s) of the project follow"));
    }
    if rep.stuck_runs > 0 {
        return Err(format!("{text}. {} run(s) could not be finished; the files are named above", rep.stuck_runs));
    }
    Ok((text, followed))
}

/// Everything that must hold before a rename may start (the dialog disables the button on the same rules, this is
/// the check that cannot be skipped).
pub fn precheck(plan: &Plan, activity: &Activity, log: (bool, usize), log_problem: Option<&str>) -> Result<(), String> {
    if let Some(r) = refusal(activity) {
        return Err(r);
    }
    if let Some(p) = log_problem {
        return Err(format!("The rename log is unusable, so nothing can be renamed or undone until it is fixed: {p}"));
    }
    if log.1 > 0 {
        return Err("A rename was interrupted. Recover it first; no new rename starts before that.".to_owned());
    }
    if plan.blocked() {
        return Err(format!("{} file(s) have conflicts; nothing is renamed", plan.problem_count()));
    }
    if plan.change_count() == 0 {
        return Err("No name changes".to_owned());
    }
    Ok(())
}

/// A rename or undo running on its own thread (so the window stays alive; cancel puts everything back).
pub struct RenameJob {
    pub rx: std::sync::mpsc::Receiver<Result<rawgraph_rename::RunReport, rawgraph_rename::RunError>>,
    pub control: Control,
    pub undo: bool,
    pub log: PathBuf,
}

impl RenameJob {
    /// Starts the rename of `plan` (or the undo of the log's last rename when `plan` is `None`).
    pub fn start(plan: Option<Plan>, log: PathBuf, label: String) -> RenameJob {
        let (tx, rx) = std::sync::mpsc::channel();
        let control = Control::default();
        let (c2, l2, undo) = (control.clone(), log.clone(), plan.is_none());
        let _ = std::thread::Builder::new().name("rawgraph-rename".into()).spawn(move || {
            let result = match plan {
                Some(p) => rawgraph_rename::execute_with(&p, &RealFs, Some(&l2), &label, &c2),
                None => rawgraph_rename::undo_last_with(&l2, &RealFs, &c2),
            };
            let _ = tx.send(result);
        });
        RenameJob { rx, control, undo, log }
    }

    /// (done, total) of the files renamed so far.
    pub fn progress(&self) -> (usize, usize) {
        (self.control.done.load(std::sync::atomic::Ordering::Relaxed), self.control.total.load(std::sync::atomic::Ordering::Relaxed))
    }

    pub fn cancel(&self) {
        self.control.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Applies a finished job to the project (the project follows, or the files are put back).
pub fn finish_job(project: &mut Project, job: &RenameJob, result: Result<rawgraph_rename::RunReport, rawgraph_rename::RunError>) -> Result<Outcome, String> {
    let report = result.map_err(|e| e.to_string())?;
    if job.undo {
        undo_follow_up(project, report)
    } else {
        follow_up(project, &job.log, report)
    }
}

/// The text shown after a finished job.
pub fn outcome_message(job_undo: bool, outcome: &Result<Outcome, String>) -> (bool, String) {
    match outcome {
        Ok(o) => {
            let mut text = if job_undo {
                format!("Undone: {} file(s) have their old names again.", o.files)
            } else {
                format!("Renamed {} file(s) on disk; {} image(s) of the project follow. \"Undo last rename\" reverses it.", o.files, o.images)
            };
            if let Some(w) = &o.warning {
                text.push_str(&format!(" WARNING: {w}"));
                return (true, text);
            }
            (false, text)
        }
        Err(e) => (true, format!("{} failed: {e}", if job_undo { "Undo" } else { "Rename" })),
    }
}

// ---- window glue (UI thread) ----

#[derive(Default)]
struct State {
    /// The application data folder (`<root>/rename/<project>.rename-log.json`).
    root: PathBuf,
    ids: Vec<ImageId>,
    plan: Option<Plan>,
    blocks: Option<BlockReport>,
    plan_error: Option<String>,
    sheet: Option<SheetBinding>,
    sheet_status: Option<(bool, String)>,
    ack: bool,
    confirm: bool,
    message: Option<(bool, String)>,
    /// (an undo is possible, interrupted runs in the journal) and why the journal cannot be read.
    log: (bool, usize),
    log_error: Option<String>,
    job: Option<RenameJob>,
}

thread_local! {
    static ST: RefCell<State> = RefCell::new(State::default());
}

/// True while a rename or undo runs on its thread (the folder sync waits: it must not look at half-renamed files).
pub fn running() -> bool {
    ST.with(|s| s.borrow().job.is_some())
}

fn log_of(c: &Ctx, root: &Path) -> Option<PathBuf> {
    c.app.project.as_ref().map(|p| log_path(root, p.uuid()))
}

fn activity(ui: &MainWindow, c: &Ctx, job_running: bool) -> Activity {
    Activity {
        scanning: c.folder_sync.progress.snapshot().is_some(),
        exporting: crate::export::progress().running,
        other: if job_running {
            Some("Another rename")
        } else if ui.global::<crate::ExportNodesState>().get_phase() == 1 {
            Some("The export nodes run")
        } else {
            None
        },
    }
}

fn rule_fields(ui: &MainWindow) -> RuleFields {
    let g = ui.global::<RenameUi>();
    RuleFields {
        template: g.get_template().to_string(),
        counter_start: parse_number(&g.get_counter_start(), 1, 0, 999_999_999),
        counter_step: parse_number(&g.get_counter_step(), 1, -1000, 1000),
        counter_pad: parse_number(&g.get_counter_pad(), 3, 0, 12) as usize,
        find: g.get_find().to_string(),
        replace: g.get_replace().to_string(),
        regex: g.get_regex(),
        case_sensitive: g.get_case_sensitive(),
        case: case_from_index(g.get_case_mode()),
        ext_case: ext_from_index(g.get_ext_mode()),
        pairs: g.get_pairs(),
        pattern: g.get_pattern().to_string(),
    }
}

fn sheet_fields(ui: &MainWindow) -> SheetFields {
    let g = ui.global::<RenameUi>();
    SheetFields { path: g.get_sheet_path().to_string(), col_number: g.get_col_number().to_string(), col_name: g.get_col_name().to_string(), col_caption: g.get_col_caption().to_string(), tab: g.get_sheet_tab().to_string() }
}

fn refresh_log(c: &Ctx) {
    let Some(log) = ST.with(|s| log_of(c, &s.borrow().root)) else { return };
    let problem = RenameLog::load(&log).err();
    let state = log_state(&log);
    ST.with(|s| {
        let mut s = s.borrow_mut();
        s.log = state;
        s.log_error = problem;
    });
}

/// Makes the plan again from the current fields and scope.
fn replan(ui: &MainWindow, c: &Ctx) {
    let scope = ui.global::<RenameUi>().get_scope();
    let ids: Vec<ImageId> = if scope == 1 { c.app.selection() } else { c.rows.clone() };
    let rules = rule_fields(ui);
    let result = match c.app.project.as_ref() {
        Some(p) => ST.with(|s| make_plan(p, &ids, &rules, s.borrow().sheet.as_ref().map(|b| &b.sheet))),
        None => Err("Open a project first".to_owned()),
    };
    ST.with(|s| {
        let mut s = s.borrow_mut();
        s.ids = ids;
        match result {
            Ok(p) => {
                s.plan = Some(p.plan);
                s.blocks = p.blocks;
                s.plan_error = None;
            }
            Err(e) => {
                s.plan = None;
                s.blocks = None;
                s.plan_error = Some(e);
            }
        }
        // A changed plan cancels the confirmation and the block-check acknowledgement.
        s.confirm = false;
        s.ack = false;
    });
}

/// Shows the state in the window.
fn push(ui: &MainWindow, c: &Ctx) {
    let g = ui.global::<RenameUi>();
    let sheet_loaded = ST.with(|s| s.borrow().sheet.is_some());
    g.set_n_listed(c.rows.len() as i32);
    g.set_n_selected(c.app.selection().len() as i32);
    g.set_project_name(c.app.name.clone().into());
    ST.with(|s| {
        let s = s.borrow();
        let act = activity(ui, c, s.job.is_some());
        let busy = refusal(&act);
        let needs_ack = uses_sheet(&g.get_template(), sheet_loaded);
        let (changes, blocked) = s.plan.as_ref().map_or((0, true), |p| (p.change_count(), p.blocked()));
        let can_run = s.job.is_none()
            && s.plan.is_some()
            && !blocked
            && changes > 0
            && busy.is_none()
            && (!needs_ack || s.ack)
            && s.log.1 == 0
            && s.log_error.is_none();
        let rows_model: Vec<RenameRow> = s
            .plan
            .as_ref()
            .map(|p| rows(p, g.get_only_problems()))
            .unwrap_or_default()
            .into_iter()
            .map(|r| RenameRow { tag: r.tag.into(), old: r.old.into(), new: r.new.into(), problem: r.problem.into(), bad: r.bad, changed: r.changed })
            .collect();
        g.set_rows(ModelRc::new(VecModel::from(rows_model)));
        let (text, bad) = s.plan.as_ref().map_or_else(|| (String::new(), false), summary);
        g.set_summary(text.into());
        g.set_summary_bad(bad);
        g.set_plan_error(s.plan_error.clone().unwrap_or_default().into());
        let warnings: Vec<String> = s.plan.iter().flat_map(|p| p.warnings.iter().cloned()).chain(s.blocks.iter().flat_map(|b| b.warnings.iter().cloned())).map(|w| format!("Warning: {w}")).collect();
        g.set_warnings(warnings.join("\n").into());
        let mut note = String::new();
        if let Some(e) = &s.log_error {
            note = format!("The rename log is unusable, so nothing can be renamed or undone until it is fixed: {e}");
        } else if s.log.1 > 0 {
            note = "A rename was interrupted. Recover it first; no new rename starts before that.".to_owned();
        }
        g.set_log_note(note.into());
        g.set_sheet_loaded(sheet_loaded);
        let (sheet_error, sheet_text) = s.sheet_status.clone().unwrap_or_default();
        g.set_sheet_error(sheet_error);
        g.set_sheet_status(sheet_text.into());
        g.set_block_text(match (&s.plan, &s.blocks) {
            (Some(p), Some(b)) => block_lines(p, b),
            _ => String::new(),
        }
        .into());
        g.set_needs_ack(needs_ack);
        g.set_blocks_ack(s.ack);
        let (message_error, message) = s.message.clone().unwrap_or_default();
        g.set_message_error(message_error);
        g.set_message(message.into());
        g.set_can_run(can_run);
        g.set_run_text(format!("Rename {changes} file(s)…").into());
        g.set_confirm(s.confirm);
        g.set_confirm_text(format!("Rename {changes} file(s) on disk now? Undo is kept in the rename log.").into());
        g.set_busy_text(busy.unwrap_or_default().into());
        g.set_can_undo(s.log.0 && s.log.1 == 0 && s.job.is_none() && !s.log_error.is_some() && refusal(&act).is_none());
        g.set_interrupted(s.log.1 as i32);
        g.set_running(s.job.is_some());
    });
}

/// File > Rename files…
pub fn open(ui: &MainWindow, c: &Ctx) {
    if c.app.project.is_none() {
        return ui.set_status("Open a project first".into());
    }
    let job_running = running();
    if let Some(why) = refusal(&activity(ui, c, job_running)) {
        return ui.set_status(why.into());
    }
    ST.with(|s| s.borrow_mut().message = None);
    refresh_log(c);
    replan(ui, c);
    ui.global::<RenameUi>().set_open(true);
    push(ui, c);
}

/// Refreshes what depends on the paths of the project after a job changed them.
fn after_relink(ui: &MainWindow, c: &mut Ctx) {
    if let Some(p) = c.app.project.as_ref() {
        c.provider.set_images(p.images());
    }
    c.app.touch();
    crate::refresh_gallery(ui, c);
    // Thumbnails that were being made from the old names are made again (finished tiles are kept: same images).
    if let Some(p) = c.app.project.as_ref() {
        let project = c.project_gen.load(std::sync::atomic::Ordering::SeqCst);
        let jobs: Vec<crate::thumbs::Job> = c
            .rows
            .iter()
            .enumerate()
            .filter_map(|(index, id)| {
                if crate::thumbs::has_tile(id.0) {
                    return None;
                }
                let e = p.image(*id).filter(|e| !e.missing)?;
                Some(crate::thumbs::Job { index, id: id.0, path: e.path.clone(), hash: e.content_hash.clone(), project })
            })
            .collect();
        c.pool.replace(jobs);
    }
    crate::refresh_params(ui, &c.app);
    crate::panels::refresh(ui, &c.app, &mut c.panels);
    crate::request_render(c);
}

/// Keeps the stored project in step with the disk at once (a failed save is the message that stays).
fn save_now(c: &mut Ctx) -> Option<String> {
    c.app.flush().err()
}

/// Collects the result of a running rename: the project follows (and is saved), or the error is shown.
fn poll(ui: &MainWindow, ctx: &Shared) {
    if !running() {
        return;
    }
    let Ok(mut c) = ctx.try_borrow_mut() else { return };
    let c = &mut *c;
    let (progress, result) = ST.with(|s| {
        let s = s.borrow();
        let Some(job) = s.job.as_ref() else { return (None, None) };
        match job.rx.try_recv() {
            Ok(r) => (None, Some(r)),
            Err(std::sync::mpsc::TryRecvError::Empty) => (Some(job.progress()), None),
            Err(std::sync::mpsc::TryRecvError::Disconnected) => (None, Some(Err(rawgraph_rename::RunError::Blocked("the rename thread stopped unexpectedly".into())))),
        }
    });
    if let Some((done, total)) = progress {
        let g = ui.global::<RenameUi>();
        g.set_frac(if total == 0 { 0.0 } else { (done as f32 / total as f32).clamp(0.0, 1.0) });
        g.set_progress_text(format!("{} {done}/{total}", if ST.with(|s| s.borrow().job.as_ref().is_some_and(|j| j.undo)) { "Undoing" } else { "Renaming" }).into());
        return;
    }
    let Some(result) = result else { return };
    let Some(job) = ST.with(|s| s.borrow_mut().job.take()) else { return };
    let outcome = match c.app.project.as_mut() {
        Some(p) => finish_job(p, &job, result),
        None => Err("No project is open".to_owned()),
    };
    let mut message = outcome_message(job.undo, &outcome);
    if let Ok(o) = &outcome {
        if o.images > 0 {
            after_relink(ui, c);
            if let Some(e) = save_now(c) {
                message = (true, format!("{} The project could not be saved ({e}); the rename log keeps the new names.", message.1));
            }
        }
    }
    ui.set_status(message.1.clone().into());
    ST.with(|s| s.borrow_mut().message = Some(message));
    refresh_log(c);
    replan(ui, c);
    ui.global::<RenameUi>().set_frac(0.0);
    push(ui, c);
}

/// File > Undo last rename (and the window's button): runs on its own thread like the rename.
pub fn undo_command(ui: &MainWindow, c: &Ctx) {
    let Some(project) = c.app.project.as_ref() else { return ui.set_status("Open a project first".into()) };
    let log = ST.with(|s| log_path(&s.borrow().root, project.uuid()));
    let report = |text: String, ui: &MainWindow| {
        ST.with(|s| s.borrow_mut().message = Some((true, text.clone())));
        ui.set_status(text.into());
    };
    if running() {
        return report("Undo refused: another rename is running; wait until it has finished".to_owned(), ui);
    }
    if let Some(why) = refusal(&activity(ui, c, false)) {
        return report(format!("Undo refused: {why}"), ui);
    }
    if !log_state(&log).0 {
        return report("Nothing to undo: no rename of this project is recorded".to_owned(), ui);
    }
    if let Some(why) = log_refusal(project, &log, true) {
        return report(format!("Undo refused: {why}"), ui);
    }
    ST.with(|s| {
        let mut s = s.borrow_mut();
        s.job = Some(RenameJob::start(None, log, "undo".to_owned()));
        s.message = None;
    });
    ui.set_status("Undoing the last rename…".into());
    push(ui, c);
}

fn run(ui: &MainWindow, c: &Ctx) {
    let Some(project) = c.app.project.as_ref() else { return };
    let log = ST.with(|s| log_path(&s.borrow().root, project.uuid()));
    refresh_log(c);
    let act = activity(ui, c, running());
    let checked = ST.with(|s| {
        let s = s.borrow();
        let Some(plan) = s.plan.as_ref() else { return Err("There is no preview to run".to_owned()) };
        if uses_sheet(&ui.global::<RenameUi>().get_template(), s.sheet.is_some()) && !s.ack {
            return Err("Check the first and last photo of every block first".to_owned());
        }
        precheck(plan, &act, s.log, s.log_error.as_deref())
    });
    if let Err(why) = checked {
        ST.with(|s| {
            let mut s = s.borrow_mut();
            s.message = Some((true, why));
            s.confirm = false;
        });
        return push(ui, c);
    }
    ST.with(|s| {
        let mut s = s.borrow_mut();
        let Some(plan) = s.plan.clone() else { return };
        let label = format!("{} file(s) in {}", plan.change_count(), c.app.name);
        s.job = Some(RenameJob::start(Some(plan), log, label));
        s.message = None;
        s.confirm = false;
    });
    push(ui, c);
}

fn load_sheet_now(ui: &MainWindow, c: &Ctx) {
    let fields = sheet_fields(ui);
    let pattern = ui.global::<RenameUi>().get_pattern().to_string();
    match load_sheet(&fields, &pattern) {
        Ok(b) => {
            let mut status = (false, rawgraph_rename::sheet::describe(&b.sheet));
            let ambiguous = b.sheet.ambiguous_numbers();
            if !ambiguous.is_empty() {
                let shown: Vec<String> = ambiguous.iter().take(8).map(u64::to_string).collect();
                status = (true, format!("{} - numbers with several different rows: {}", status.1, shown.join(", ")));
            }
            ST.with(|s| {
                let mut s = s.borrow_mut();
                s.sheet = Some(b);
                s.sheet_status = Some(status);
            });
        }
        Err(e) => ST.with(|s| s.borrow_mut().sheet_status = Some((true, e))),
    }
    replan(ui, c);
    push(ui, c);
}

/// Runs `f` with the window and the context (skipped while the context is borrowed elsewhere).
fn with(ui: &slint::Weak<MainWindow>, ctx: &Shared, f: impl FnOnce(&MainWindow, &mut Ctx)) {
    let (Some(ui), Ok(mut c)) = (ui.upgrade(), ctx.try_borrow_mut()) else { return };
    f(&ui, &mut c);
}

/// Window closing: a running rename is stopped (every file is put back) and the result applied to the project, so
/// the stored project and the disk agree.
pub fn shutdown(c: &mut Ctx) {
    let Some(job) = ST.with(|s| s.borrow_mut().job.take()) else { return };
    job.cancel();
    if let Ok(result) = job.rx.recv_timeout(Duration::from_secs(15)) {
        if let Some(p) = c.app.project.as_mut() {
            if finish_job(p, &job, result).is_ok_and(|o| o.images > 0) {
                c.app.touch();
            }
        }
    }
}

/// Wires the dialog and returns the progress timer (keep it alive). `root` is the application data folder.
pub fn install(ui: &MainWindow, ctx: &Shared, root: PathBuf) -> slint::Timer {
    ST.with(|s| s.borrow_mut().root = root);
    let g = ui.global::<RenameUi>();
    g.on_edited({
        let (w, c) = (ui.as_weak(), ctx.clone());
        move || {
            with(&w, &c, |ui, c| {
                replan(ui, c);
                push(ui, c);
            })
        }
    });
    g.on_toggle_problems({
        let (w, c) = (ui.as_weak(), ctx.clone());
        move |on| {
            with(&w, &c, |ui, c| {
                ui.global::<RenameUi>().set_only_problems(on);
                push(ui, c);
            })
        }
    });
    g.on_ack_changed({
        let (w, c) = (ui.as_weak(), ctx.clone());
        move |on| {
            with(&w, &c, |ui, c| {
                ST.with(|s| s.borrow_mut().ack = on);
                push(ui, c);
            })
        }
    });
    g.on_browse_sheet({
        let (w, c) = (ui.as_weak(), ctx.clone());
        move || {
            let Some(path) = rfd::FileDialog::new().set_title("Choose the caption sheet").add_filter("Sheet", &["xlsx", "xls", "xlsm", "ods", "csv"]).pick_file() else { return };
            with(&w, &c, |ui, c| {
                ui.global::<RenameUi>().set_sheet_path(path.display().to_string().into());
                load_sheet_now(ui, c);
            })
        }
    });
    g.on_load_sheet({
        let (w, c) = (ui.as_weak(), ctx.clone());
        move || with(&w, &c, |ui, c| load_sheet_now(ui, c))
    });
    g.on_clear_sheet({
        let (w, c) = (ui.as_weak(), ctx.clone());
        move || {
            with(&w, &c, |ui, c| {
                ST.with(|s| {
                    let mut s = s.borrow_mut();
                    s.sheet = None;
                    s.sheet_status = None;
                });
                ui.global::<RenameUi>().set_show_blocks(false);
                replan(ui, c);
                push(ui, c);
            })
        }
    });
    g.on_use_sheet_name({
        let (w, c) = (ui.as_weak(), ctx.clone());
        move || {
            with(&w, &c, |ui, c| {
                ui.global::<RenameUi>().set_template("{sheet_name}".into());
                replan(ui, c);
                push(ui, c);
            })
        }
    });
    g.on_ask_run({
        let (w, c) = (ui.as_weak(), ctx.clone());
        move || {
            with(&w, &c, |ui, c| {
                refresh_log(c);
                push(ui, c);
                if ui.global::<RenameUi>().get_can_run() {
                    ST.with(|s| s.borrow_mut().confirm = true);
                    push(ui, c);
                }
            })
        }
    });
    g.on_cancel_ask({
        let (w, c) = (ui.as_weak(), ctx.clone());
        move || {
            with(&w, &c, |ui, c| {
                ST.with(|s| s.borrow_mut().confirm = false);
                push(ui, c);
            })
        }
    });
    g.on_run({
        let (w, c) = (ui.as_weak(), ctx.clone());
        move || with(&w, &c, |ui, c| run(ui, c))
    });
    g.on_undo({
        let (w, c) = (ui.as_weak(), ctx.clone());
        move || with(&w, &c, |ui, c| undo_command(ui, c))
    });
    g.on_recover({
        let (w, c) = (ui.as_weak(), ctx.clone());
        move || {
            with(&w, &c, |ui, c| {
                let Some(log) = ST.with(|s| log_of(c, &s.borrow().root)) else { return };
                let act = activity(ui, c, running());
                let result = match c.app.project.as_mut() {
                    Some(p) => recover(p, &log, &act),
                    None => Err("No project is open".to_owned()),
                };
                let message = match result {
                    Ok((text, followed)) => {
                        if followed > 0 {
                            after_relink(ui, c);
                            if let Some(e) = save_now(c) {
                                ST.with(|s| s.borrow_mut().message = Some((true, format!("Recovery: the project could not be saved ({e})"))));
                            }
                        }
                        (false, format!("Recovery: {text}"))
                    }
                    Err(e) => (true, format!("Recovery failed: {e}")),
                };
                ui.set_status(message.1.clone().into());
                ST.with(|s| s.borrow_mut().message = Some(message));
                refresh_log(c);
                replan(ui, c);
                push(ui, c);
            })
        }
    });
    g.on_cancel(|| {
        ST.with(|s| {
            if let Some(job) = s.borrow().job.as_ref() {
                job.cancel();
            }
        });
    });
    g.on_close({
        let w = ui.as_weak();
        move || {
            if let Some(ui) = w.upgrade() {
                ui.global::<RenameUi>().set_open(false);
            }
        }
    });

    let timer = slint::Timer::default();
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(100), {
        let (w, c) = (ui.as_weak(), ctx.clone());
        move || {
            if let Some(ui) = w.upgrade() {
                poll(&ui, &c);
            }
        }
    });
    // Strings shown before the first open.
    let _ = SharedString::default();
    timer
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A project of dummy files `names` (distinct contents) in a folder of its own, plus the ids in project order.
    fn setup(root: &Path, names: &[&str]) -> (Project, PathBuf, Vec<ImageId>) {
        let job = root.join("job");
        std::fs::create_dir_all(&job).unwrap();
        for (i, n) in names.iter().enumerate() {
            std::fs::write(job.join(n), format!("not a real picture {i} {n}").repeat(8)).unwrap();
        }
        let mut p = Project::new();
        p.scan_folder(&job, false, &rawgraph_io::is_supported, &|_| None);
        let ids: Vec<ImageId> = p.images().iter().map(|e| e.id).collect();
        assert_eq!(ids.len(), names.len(), "every dummy file is an image of the project");
        (p, job, ids)
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        v.sort();
        v
    }

    fn counter_rules(template: &str, start: i64, pad: usize) -> RuleFields {
        RuleFields { template: template.into(), counter_start: start, counter_pad: pad, ..Default::default() }
    }

    fn plan_for(p: &Project, ids: &[ImageId], rules: &RuleFields) -> Plan {
        make_plan(p, ids, rules, None).unwrap().plan
    }

    /// The rename as the job thread does it, but on this thread (the tests have no window).
    fn run_sync(p: &mut Project, plan: &Plan, log: &Path) -> Result<Outcome, String> {
        precheck(plan, &Activity::default(), log_state(log), None)?;
        let report = rawgraph_rename::execute(plan, &RealFs, Some(log), "test").map_err(|e| e.to_string())?;
        follow_up(p, log, report)
    }

    fn undo_sync(p: &mut Project, log: &Path) -> Result<Outcome, String> {
        if let Some(r) = log_refusal(p, log, true) {
            return Err(r);
        }
        let report = rawgraph_rename::undo_last(log, &RealFs).map_err(|e| e.to_string())?;
        undo_follow_up(p, report)
    }

    #[test]
    fn the_fields_become_rules_and_bad_input_is_kept_in_range() {
        assert_eq!(parse_number("12", 1, 0, 99), 12);
        assert_eq!(parse_number(" 7 ", 1, 0, 99), 7);
        assert_eq!(parse_number("", 3, 0, 12), 3);
        assert_eq!(parse_number("abc", 3, 0, 12), 3);
        assert_eq!(parse_number("500", 3, 0, 12), 12);
        assert_eq!(parse_number("-5000", 1, -1000, 1000), -1000);
        assert_eq!(case_from_index(0), CaseChange::None);
        assert_eq!(case_from_index(3), CaseChange::Title);
        assert_eq!(case_from_index(9), CaseChange::None);
        assert_eq!(ext_from_index(1), ExtCase::Lower);
        assert_eq!(ext_from_index(2), ExtCase::Upper);
        let r = RuleFields { template: "x_{counter}".into(), counter_start: 5, counter_step: 2, counter_pad: 4, ..Default::default() }.rules().unwrap();
        assert_eq!((r.template.as_str(), r.counter.start, r.counter.step, r.counter.pad), ("x_{counter}", 5, 2, 4));
        assert!(RuleFields { pattern: "(".into(), ..Default::default() }.rules().is_err(), "an unusable number pattern is reported, not ignored");
    }

    #[test]
    fn the_default_rules_change_nothing_and_the_preview_touches_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let (p, job, ids) = setup(tmp.path(), &["a.jpg", "b.jpg", "c.jpg"]);
        let plan = plan_for(&p, &ids, &RuleFields::default());
        assert_eq!(plan.change_count(), 0);
        let plan = plan_for(&p, &ids, &counter_rules("Job_{counter}", 1, 3));
        assert!(!plan.blocked());
        assert_eq!(plan.entries.iter().map(|e| e.new_name()).collect::<Vec<_>>(), vec!["Job_001.jpg", "Job_002.jpg", "Job_003.jpg"]);
        assert_eq!(names(&job), vec!["a.jpg", "b.jpg", "c.jpg"], "the preview touches nothing");
    }

    #[test]
    fn find_replace_case_and_extension_rules_show_in_the_preview() {
        let tmp = tempfile::tempdir().unwrap();
        let (p, _job, ids) = setup(tmp.path(), &["Foo_One.JPG", "Foo_Two.JPG"]);
        let rules = RuleFields { find: "Foo".into(), replace: "bar".into(), case: CaseChange::Upper, ext_case: ExtCase::Lower, ..Default::default() };
        let plan = plan_for(&p, &ids, &rules);
        let mut got: Vec<String> = plan.entries.iter().map(|e| e.new_name()).collect();
        got.sort();
        assert_eq!(got, vec!["BAR_ONE.jpg", "BAR_TWO.jpg"]);
        let regex = RuleFields { find: r"(\w+)_(\w+)".into(), replace: "${2}-${1}".into(), regex: true, ..Default::default() };
        let mut got: Vec<String> = plan_for(&p, &ids, &regex).entries.iter().map(|e| e.new_name()).collect();
        got.sort();
        assert_eq!(got, vec!["One-Foo.JPG", "Two-Foo.JPG"]);
    }

    #[test]
    fn conflicts_block_the_run_and_no_file_is_overwritten() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut p, job, ids) = setup(tmp.path(), &["1.jpg", "2.jpg", "3.jpg"]);
        let before: Vec<Vec<u8>> = ["1.jpg", "2.jpg", "3.jpg"].iter().map(|n| std::fs::read(job.join(n)).unwrap()).collect();
        let log = tmp.path().join("data").join("a.rename-log.json");
        // Every file gets the same name: duplicate targets.
        let same = plan_for(&p, &ids, &counter_rules("same", 1, 1));
        assert!(same.blocked());
        assert!(run_sync(&mut p, &same, &log).is_err());
        // Only the first two images are renamed to 2 and 3: "3.jpg" exists and is not part of the rename.
        let partial = plan_for(&p, &ids[..2], &counter_rules("{counter}", 2, 1));
        assert!(partial.blocked(), "{:?}", partial.entries.iter().map(|e| (e.old_name(), e.new_name(), e.problems.clone())).collect::<Vec<_>>());
        let msg = run_sync(&mut p, &partial, &log).unwrap_err();
        assert!(msg.contains("conflict"), "{msg}");
        assert_eq!(names(&job), vec!["1.jpg", "2.jpg", "3.jpg"]);
        let after: Vec<Vec<u8>> = ["1.jpg", "2.jpg", "3.jpg"].iter().map(|n| std::fs::read(job.join(n)).unwrap()).collect();
        assert_eq!(before, after, "no content changed");
        assert!(!log.exists(), "a blocked run writes no log");
        // The rows mark the conflicts.
        let rows = rows(&partial, true);
        assert!(!rows.is_empty() && rows.iter().all(|r| r.bad && !r.problem.is_empty()));
        let (text, bad) = summary(&partial);
        assert!(bad && text.contains("conflicts"), "{text}");
    }

    #[test]
    fn project_images_keep_id_hash_and_rating_through_a_chain_rename_and_undo() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut p, job, ids) = setup(tmp.path(), &["1.jpg", "2.jpg", "3.jpg"]);
        let hashes: Vec<String> = ids.iter().map(|i| p.image(*i).unwrap().content_hash.clone()).collect();
        p.image_mut(ids[0]).unwrap().rating = 4;
        let log = log_path(&tmp.path().join("data"), p.uuid());
        assert_eq!(log_state(&log), (false, 0));
        // 1 -> 2, 2 -> 3, 3 -> 4: every new name but the last is an old name of the set.
        let plan = plan_for(&p, &ids, &counter_rules("{counter}", 2, 1));
        assert!(!plan.blocked());
        let out = run_sync(&mut p, &plan, &log).unwrap();
        assert_eq!((out.files, out.images), (3, 3));
        assert_eq!(names(&job), vec!["2.jpg", "3.jpg", "4.jpg"]);
        for (i, id) in ids.iter().enumerate() {
            let e = p.image(*id).unwrap();
            assert_eq!(e.file_name(), format!("{}.jpg", i + 2), "id {} follows its own file", id.0);
            assert_eq!(e.content_hash, hashes[i], "the hash is kept");
            assert!(!e.missing);
        }
        assert_eq!(p.image(ids[0]).unwrap().rating, 4, "the rating is kept");
        assert_eq!(log_state(&log), (true, 0), "the undo is offered");
        assert!(outcome_message(false, &Ok(out)).1.contains("Renamed 3"));

        let back = undo_sync(&mut p, &log).unwrap();
        assert_eq!((back.files, back.images), (3, 3));
        assert_eq!(names(&job), vec!["1.jpg", "2.jpg", "3.jpg"]);
        for (i, id) in ids.iter().enumerate() {
            assert_eq!(p.image(*id).unwrap().file_name(), format!("{}.jpg", i + 1));
            assert_eq!(p.image(*id).unwrap().content_hash, hashes[i]);
        }
        assert_eq!(log_state(&log), (false, 0), "nothing is left to undo");
        assert!(undo_sync(&mut p, &log).is_err(), "a second undo has nothing to do");
        assert_eq!(names(&job), vec!["1.jpg", "2.jpg", "3.jpg"]);
    }

    #[test]
    fn sidecars_and_pairs_follow_their_file() {
        let tmp = tempfile::tempdir().unwrap();
        let job = tmp.path().join("job");
        std::fs::create_dir_all(&job).unwrap();
        std::fs::write(job.join("IMG_1.NEF"), "raw one".repeat(10)).unwrap();
        std::fs::write(job.join("IMG_1.NEF.xmp"), "<x/>").unwrap();
        std::fs::write(job.join("IMG_1.jpg"), "jpeg one".repeat(10)).unwrap();
        let mut p = Project::new();
        p.scan_folder(&job, false, &rawgraph_io::is_supported, &|_| None);
        let nef: Vec<ImageId> = p.images().iter().filter(|e| e.file_name().ends_with(".NEF")).map(|e| e.id).collect();
        assert_eq!(nef.len(), 1);
        let rules = RuleFields { template: "Shot_{counter}".into(), pairs: true, counter_pad: 2, ..Default::default() };
        let plan = plan_for(&p, &nef, &rules);
        assert!(!plan.blocked(), "{:?}", plan.entries.iter().map(|e| (e.old_name(), e.new_name(), e.problems.clone())).collect::<Vec<_>>());
        let tags: Vec<&str> = rows(&plan, false).iter().map(|r| r.tag).collect();
        assert!(tags.contains(&"sidecar") && tags.contains(&"pair"), "{tags:?}");
        assert!(summary(&plan).0.contains("sidecar/pair"));
        let log = tmp.path().join("l.rename-log.json");
        run_sync(&mut p, &plan, &log).unwrap();
        assert_eq!(names(&job), vec!["Shot_01.NEF", "Shot_01.NEF.xmp", "Shot_01.jpg"]);
        undo_sync(&mut p, &log).unwrap();
        assert_eq!(names(&job), vec!["IMG_1.NEF", "IMG_1.NEF.xmp", "IMG_1.jpg"]);
    }

    #[test]
    fn a_log_of_another_project_is_not_undone_here() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut a, _job_a, ids_a) = setup(&tmp.path().join("a"), &["1.jpg", "2.jpg"]);
        let (b, job_b, _) = setup(&tmp.path().join("b"), &["x.jpg", "y.jpg"]);
        let log = tmp.path().join("shared.rename-log.json");
        let plan = plan_for(&a, &ids_a, &counter_rules("n{counter}", 1, 1));
        run_sync(&mut a, &plan, &log).unwrap();
        assert!(log_refusal(&a, &log, true).is_none());
        let why = log_refusal(&b, &log, true).expect("project b must not undo a's rename");
        assert!(why.contains("another project"), "{why}");
        assert_eq!(names(&job_b), vec!["x.jpg", "y.jpg"]);
    }

    #[test]
    fn the_log_of_a_project_has_its_own_safe_file_name() {
        let root = Path::new("data");
        assert_eq!(log_path(root, "ab12-cd"), Path::new("data").join("rename").join("ab12-cd.rename-log.json"));
        assert_ne!(log_path(root, "a"), log_path(root, "b"));
        let weird = log_path(root, "../../x:y");
        assert_eq!(weird.parent().unwrap(), Path::new("data").join("rename"), "{weird:?}");
        assert!(log_path(root, "").to_string_lossy().contains("project.rename-log.json"));
        assert_eq!(log_state(&Path::new("does-not-exist").join("x.json")), (false, 0));
    }

    #[test]
    fn a_running_scan_export_or_other_job_refuses_the_rename() {
        assert!(refusal(&Activity::default()).is_none());
        assert!(refusal(&Activity { scanning: true, ..Default::default() }).unwrap().contains("scan"));
        assert!(refusal(&Activity { exporting: true, ..Default::default() }).unwrap().contains("export"));
        assert!(refusal(&Activity { other: Some("Another rename"), ..Default::default() }).unwrap().starts_with("Another rename"));
        let tmp = tempfile::tempdir().unwrap();
        let (mut p, job, ids) = setup(tmp.path(), &["a.jpg", "b.jpg"]);
        let plan = plan_for(&p, &ids, &counter_rules("N{counter}", 1, 1));
        let busy = Activity { exporting: true, ..Default::default() };
        assert!(precheck(&plan, &busy, (false, 0), None).is_err());
        assert!(precheck(&plan, &Activity::default(), (false, 1), None).unwrap_err().contains("Recover"), "an interrupted rename comes first");
        assert!(precheck(&plan, &Activity::default(), (false, 0), Some("bad json")).unwrap_err().contains("unusable"));
        assert!(precheck(&plan, &Activity::default(), (true, 0), None).is_ok());
        let none = plan_for(&p, &ids, &RuleFields::default());
        assert!(precheck(&none, &Activity::default(), (false, 0), None).is_err(), "nothing to rename");
        // A refused run leaves the folder as it was.
        let _ = &mut p;
        assert_eq!(names(&job), vec!["a.jpg", "b.jpg"]);
    }

    #[test]
    fn a_job_on_its_thread_renames_reports_progress_and_can_be_undone() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut p, job, ids) = setup(tmp.path(), &["a.jpg", "b.jpg", "c.jpg"]);
        let log = tmp.path().join("t.rename-log.json");
        let plan = plan_for(&p, &ids, &counter_rules("J{counter}", 1, 2));
        let j = RenameJob::start(Some(plan), log.clone(), "test".into());
        let result = j.rx.recv_timeout(Duration::from_secs(20)).expect("the rename thread answers");
        let (done, total) = j.progress();
        assert!(total > 0 && done == total, "progress reached its total ({done}/{total})");
        let out = finish_job(&mut p, &j, result).unwrap();
        assert_eq!((out.files, out.images), (3, 3));
        assert_eq!(names(&job), vec!["J01.jpg", "J02.jpg", "J03.jpg"]);
        let u = RenameJob::start(None, log.clone(), "undo".into());
        assert!(u.undo);
        let result = u.rx.recv_timeout(Duration::from_secs(20)).unwrap();
        finish_job(&mut p, &u, result).unwrap();
        assert_eq!(names(&job), vec!["a.jpg", "b.jpg", "c.jpg"]);
        assert_eq!(p.image(ids[1]).unwrap().file_name(), "b.jpg");
    }

    #[test]
    fn a_cancelled_job_puts_every_file_back() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut p, job, ids) = setup(tmp.path(), &["a.jpg", "b.jpg", "c.jpg", "d.jpg"]);
        let log = tmp.path().join("c.rename-log.json");
        let plan = plan_for(&p, &ids, &counter_rules("K{counter}", 1, 1));
        let control = Control::default();
        control.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        let result = rawgraph_rename::execute_with(&plan, &RealFs, Some(&log), "cancel", &control);
        assert!(result.is_err(), "a cancelled run reports it");
        assert_eq!(names(&job), vec!["a.jpg", "b.jpg", "c.jpg", "d.jpg"], "everything is back under its old name");
        assert_eq!(p.image(ids[0]).unwrap().file_name(), "a.jpg");
        let _ = &mut p;
        assert_eq!(log_state(&log).1, 0, "no interrupted run is left behind");
    }

    #[test]
    fn recover_with_nothing_interrupted_changes_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut p, job, ids) = setup(tmp.path(), &["a.jpg", "b.jpg"]);
        let log = tmp.path().join("r.rename-log.json");
        let plan = plan_for(&p, &ids, &counter_rules("R{counter}", 1, 1));
        run_sync(&mut p, &plan, &log).unwrap();
        let (text, followed) = recover(&mut p, &log, &Activity::default()).unwrap();
        assert_eq!(followed, 0, "{text}");
        assert_eq!(names(&job), vec!["R1.jpg", "R2.jpg"]);
        assert!(recover(&mut p, &log, &Activity { scanning: true, ..Default::default() }).is_err(), "no recovery while a scan runs");
    }

    #[test]
    fn a_caption_sheet_names_the_files_and_the_block_check_is_listed() {
        let tmp = tempfile::tempdir().unwrap();
        let (p, _job, ids) = setup(tmp.path(), &["Job-0075.jpg", "Job-0076.jpg", "Job-0077.jpg", "Job-0080.jpg"]);
        let csv = tmp.path().join("sheet.csv");
        std::fs::write(&csv, "75,075_Anna,Team A\n76,076_Anna,Team A\n77,077_Ben,Team B\n78,078_Ben,Team B\n").unwrap();
        let b = load_sheet(&SheetFields { path: csv.display().to_string(), col_number: "A".into(), col_name: "B".into(), col_caption: "C".into(), tab: String::new() }, "last").unwrap();
        let rules = RuleFields { template: "{sheet_name}".into(), ..Default::default() };
        let planned = make_plan(&p, &ids, &rules, Some(&b.sheet)).unwrap();
        assert!(planned.plan.blocked(), "photo 80 has no row in the sheet");
        let report = planned.blocks.expect("a sheet gives a block check");
        let text = block_lines(&planned.plan, &report);
        assert!(text.contains("Team A") && text.contains("Team B"), "{text}");
        assert!(text.contains("78"), "number 78 has no file: {text}");
        assert!(uses_sheet("{sheet_name}", true) && uses_sheet("x {caption}", true));
        assert!(!uses_sheet("{sheet_name}", false) && !uses_sheet("{stem}", true));
        assert!(load_sheet(&SheetFields { col_number: "1".into(), path: csv.display().to_string(), col_name: "B".into(), col_caption: "C".into(), tab: String::new() }, "last").is_err());
        assert!(load_sheet(&SheetFields { path: tmp.path().join("nope.csv").display().to_string(), col_number: "A".into(), col_name: "B".into(), col_caption: "C".into(), tab: String::new() }, "last").is_err());
    }

    #[test]
    fn rows_summary_and_outcome_text() {
        let tmp = tempfile::tempdir().unwrap();
        let (p, _job, ids) = setup(tmp.path(), &["a.jpg", "b.jpg"]);
        let plan = plan_for(&p, &ids, &RuleFields::default());
        let (t, bad) = summary(&plan);
        assert!(t.contains("no name changes") && !bad, "{t}");
        assert!(rows(&plan, false).iter().all(|r| r.new == "(unchanged)" && !r.changed));
        assert!(rows(&plan, true).is_empty(), "no conflicts to list");
        let plan = plan_for(&p, &ids, &counter_rules("Z{counter}", 1, 1));
        let (t, bad) = summary(&plan);
        assert!(t.contains("2 will be renamed") && t.contains("no conflicts") && !bad, "{t}");
        let ok = Ok(Outcome { files: 2, images: 2, warning: Some("log not saved".into()) });
        let (err, text) = outcome_message(false, &ok);
        assert!(err && text.contains("WARNING"), "{text}");
        let (err, text) = outcome_message(true, &Err("boom".into()));
        assert!(err && text == "Undo failed: boom");
    }
}
