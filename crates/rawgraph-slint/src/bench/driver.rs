//! `--bench-first-frame`: selects the images of a folder one after another like a user (the same
//! `select_row` the gallery click calls) and measures, per image, the time from the selection
//! request until (a) the first picture of any kind is handed to the window and (b) the final graph
//! render is. The pictures are noticed through the renderer's observer hook (`render::Observed`),
//! at the moment `set_photo` is called, so a time ends before the frame is presented (by up to one
//! frame interval, vsync included). The photo folder is only read; everything RawGraph writes
//! (thumbnail cache, recovery copies) goes to the data folder.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rawgraph_core::ImageId;
use rawgraph_project::ThumbCache;
use slint::{ComponentHandle, Model};

use super::cli::Args;
use super::first_frame::{self as report, Pass, Sample};
use super::select::{self, Item, Selection};
use super::{safety, setup};
use crate::render::{self, Observed};
use crate::{thumbs, Ctx, MainWindow, Shared};

/// Idle time after a final frame before the next selection (background work of the previous
/// image should not be charged to the next one).
const SETTLE: Duration = Duration::from_millis(300);
/// Quiet time after the folder is scanned and its first picture rendered, before measuring.
const START_QUIET: Duration = Duration::from_millis(1500);
/// The folder must be scanned and shown within this time, else the run fails.
const START_TIMEOUT: Duration = Duration::from_secs(180);
/// A selection without a final frame after this long counts as failed.
const STEP_TIMEOUT: Duration = Duration::from_secs(120);
/// How long to wait for a busy renderer before going on anyway.
const PENDING_CAP: Duration = Duration::from_secs(30);
/// A scan that ended with no image at all after this long: the folder holds nothing to measure.
const EMPTY_AFTER: Duration = Duration::from_secs(5);

type Events = Rc<RefCell<Vec<(Instant, Observed)>>>;

struct Driver {
    plan: Vec<Item>,
    plan_pos: usize,
    index: usize,
    started: bool,
    finished: bool,
    ready_since: Option<Instant>,
    empty_since: Option<Instant>,
    pending_since: Option<Instant>,
    sel: Option<Selection>,
    settle_until: Option<Instant>,
    failure: Option<String>,
    samples: Vec<Sample>,
    folder: std::path::PathBuf,
    /// Taken before the scan starts.
    before: safety::Snapshot,
    startup_error: Option<String>,
    out: Option<std::path::PathBuf>,
    created: Instant,
    run_started: Instant,
    events: Events,
    cache: Option<Arc<ThumbCache>>,
}

pub fn install(ui: &MainWindow, ctx: &Shared, args: &Args) -> slint::Timer {
    let folder = args.bench_first_frame.clone().unwrap_or_default();
    let before = safety::folder_snapshot(&folder);
    for dir in &before.unreadable {
        eprintln!("BENCH warning: cannot read {}; its files are not measured", dir.display());
    }
    let events: Events = Rc::new(RefCell::new(Vec::new()));
    render::set_observer({
        let events = events.clone();
        move |event| events.borrow_mut().push((Instant::now(), event))
    });
    let startup_error = std::fs::read_dir(&folder)
        .err()
        .map(|e| format!("cannot read {}: {e}", folder.display()))
        .or_else(|| setup::open_folder_project(ui, ctx, &folder).err());
    let cache = super::data_dir_in_use().and_then(|d| thumbs::open_cache(&crate::app::thumbs_dir(&crate::app::library_path(Some(d)))));
    let mut driver = Driver {
        plan: select::build_plan(args.runs.unwrap_or(1), args.uncached),
        plan_pos: 0,
        index: 0,
        started: false,
        finished: false,
        ready_since: None,
        empty_since: None,
        pending_since: None,
        sel: None,
        settle_until: None,
        failure: None,
        samples: Vec::new(),
        folder,
        before,
        startup_error,
        out: args.bench_out.clone(),
        created: Instant::now(),
        run_started: Instant::now(),
        events,
        cache,
    };
    let timer = slint::Timer::default();
    let (weak, ctx) = (ui.as_weak(), ctx.clone());
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(4), move || {
        let Some(ui) = weak.upgrade() else { return };
        let Ok(mut c) = ctx.try_borrow_mut() else { return };
        driver.tick(&ui, &mut c);
    });
    timer
}

impl Driver {
    fn tick(&mut self, ui: &MainWindow, c: &mut Ctx) {
        if self.finished {
            return;
        }
        let events = std::mem::take(&mut *self.events.borrow_mut());
        if let Some(sel) = self.sel.as_mut() {
            for (at, event) in events {
                let ms = at.saturating_duration_since(sel.at).as_secs_f32() * 1000.0;
                if let Some(text) = select::apply_event(sel, event, ms) {
                    self.failure.get_or_insert(text);
                }
            }
            if sel.is_done() || self.failure.is_some() || sel.at.elapsed() > STEP_TIMEOUT {
                self.complete(c);
            }
            return;
        }
        if !self.started && !self.start_ready(c) {
            return;
        }
        if self.settle_until.is_some_and(|t| Instant::now() < t) {
            return;
        }
        if c.renderer.pending() {
            // Never wait forever for a renderer that does not answer.
            if self.pending_since.get_or_insert_with(Instant::now).elapsed() < PENDING_CAP {
                return;
            }
        }
        self.pending_since = None;
        if self.index >= c.rows.len() {
            self.index = 0;
            self.plan_pos += 1;
        }
        let Some(&item) = self.plan.get(self.plan_pos) else {
            self.finish(c);
            return;
        };
        let Some(&image) = c.rows.get(self.index) else { return };
        self.select(ui, c, item, image);
    }

    /// Waits for the folder to be scanned and shown; true once measuring may start.
    fn start_ready(&mut self, c: &Ctx) -> bool {
        if let Some(e) = self.startup_error.take() {
            self.abort(&e);
            return false;
        }
        if self.created.elapsed() > START_TIMEOUT {
            self.abort(&format!("the folder was not scanned and shown within {} s", START_TIMEOUT.as_secs()));
            return false;
        }
        if setup::empty_for(c, &mut self.empty_since) > EMPTY_AFTER {
            self.abort(&format!("no images found in {}", self.folder.display()));
            return false;
        }
        if !setup::ready(c, &mut self.ready_since, START_QUIET) {
            return false;
        }
        self.started = true;
        self.run_started = Instant::now();
        eprintln!("BENCH first-frame: {} images in {}, {} pass(es), renderer {}, preview size {}", c.rows.len(), self.folder.display(), self.plan.len(), renderer_label(), c.provider.preview_size());
        true
    }

    fn select(&mut self, ui: &MainWindow, c: &mut Ctx, item: Item, image: ImageId) {
        let cold = matches!(item, Item::Uncached(_));
        // The uncached passes do not prefetch neighbours or warm previews.
        render::set_warm_enabled(!cold);
        if cold {
            self.drop_caches(ui, c, image);
        }
        if c.app.image == Some(image) {
            // Selecting the shown image again would change nothing: start from an empty viewer.
            c.renderer.clear_target();
        }
        self.failure = None;
        self.events.borrow_mut().clear();
        self.sel = Some(Selection::new(image, item, self.index));
        crate::select_row(ui, c, self.index);
    }

    /// Empties what RawGraph itself keeps for `image` on the way to a first picture: decoded
    /// proxies, the warmed viewer pictures, the render worker's evaluators and GPU base image,
    /// the image's thumbnail (tile, entry in the disk cache) and its edited gallery picture. The
    /// rest of the gallery keeps its thumbnails. The operating system's file cache cannot be flushed.
    fn drop_caches(&self, ui: &MainWindow, c: &mut Ctx, image: ImageId) {
        c.provider.clear_cache();
        c.renderer.forget_warm();
        render::drop_caches();
        thumbs::invalidate_tiles(&[image]);
        let gallery = ui.get_gallery();
        if let Some(index) = c.rows.iter().position(|r| *r == image) {
            if let Some(mut row) = gallery.row_data(index) {
                row.thumb = slint::Image::default();
                row.has_thumb = false;
                gallery.set_row_data(index, row);
            }
        }
        if let (Some(cache), Some(entry)) = (&self.cache, c.app.project.as_ref().and_then(|p| p.image(image))) {
            cache.remove(&entry.content_hash, None);
        }
        c.edited.reset();
    }

    fn complete(&mut self, c: &mut Ctx) {
        let Some(sel) = self.sel.take() else { return };
        let failed = self.failure.is_some() || sel.final_ms.is_none();
        let final_ms = sel.final_ms.unwrap_or_else(|| sel.at.elapsed().as_secs_f32() * 1000.0);
        let (first_ms, first_source) = sel.first.map_or((final_ms, "final frame"), |(ms, src)| (ms.min(final_ms), src));
        if let Some(why) = &self.failure {
            eprintln!("BENCH image {} failed: {why}", sel.index);
        } else if failed {
            eprintln!("BENCH image {} failed: no final frame within {} s", sel.index, STEP_TIMEOUT.as_secs());
        }
        if !matches!(sel.item, Item::Warm) {
            let entry = c.app.project.as_ref().and_then(|p| p.image(sel.image));
            let (run, pass) = match sel.item {
                Item::Uncached(r) => (r, Pass::Uncached),
                Item::Cached(r) => (r, Pass::Cached),
                // Excluded by the `matches!` above.
                Item::Warm => (0, Pass::Cached),
            };
            self.samples.push(Sample {
                run,
                pass,
                index: sel.index,
                file: entry.and_then(|e| e.path.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                format: entry.and_then(|e| e.path.extension()).map(|x| x.to_string_lossy().to_uppercase()).unwrap_or_default(),
                camera: entry.and_then(|e| e.capture.model.clone()).unwrap_or_default(),
                file_bytes: entry.map_or(0, |e| e.file_size),
                proxy: c.provider.cached_proxy(sel.image).map(|p| (p.width(), p.height())),
                path: sel.path.unwrap_or("-"),
                first_ms,
                first_source,
                final_ms,
                eval_ms: sel.worker_ms,
                failed,
            });
        }
        self.failure = None;
        self.index += 1;
        // The tile this selection dropped is decoded again during the settle time (it is in the disk cache by now).
        crate::queue_missing_tiles(c);
        self.settle_until = Some(Instant::now() + SETTLE);
    }

    fn abort(&mut self, message: &str) {
        eprintln!("BENCH failed: {message}");
        super::set_exit_code(2);
        self.finished = true;
        super::quit();
    }

    fn finish(&mut self, c: &Ctx) {
        self.finished = true;
        render::set_warm_enabled(true);
        let summaries = report::summarize(&self.samples);
        eprintln!("BENCH first-frame results (ms; selection request until the picture was handed to the window):");
        print!("{}", report::table(&summaries));
        eprintln!(
            "BENCH first picture = proxy cache / thumbnail / fast preview render / final frame of any kind; final = graph render. \
             RawGraph's own caches for the selected image (proxy, warmed picture, evaluator, GPU base image, its thumbnail in memory and on disk, its edited gallery picture) were emptied before every uncached selection \
             and neighbours were not prefetched; the operating system's file cache could not be emptied, so only the first uncached pass over a folder is cold for the files."
        );
        let mut code = 0;
        if let Some(out) = &self.out {
            let mut write = |path: &std::path::Path, text: String| match std::fs::write(path, text) {
                Ok(()) => eprintln!("BENCH wrote {}", path.display()),
                Err(e) => {
                    eprintln!("BENCH cannot write {}: {e}", path.display());
                    code = 5;
                }
            };
            write(out, report::samples_csv(&self.samples));
            write(&report::summary_path(out), report::summary_csv(&summaries));
        }
        let after = safety::folder_snapshot(&self.folder);
        let unchanged = after == self.before;
        eprintln!("BENCH folder {} {} (the run only reads it)", self.folder.display(), if unchanged { "unchanged" } else { "CHANGED" });
        for dir in &after.unreadable {
            eprintln!("BENCH folder part not readable: {}", dir.display());
        }
        let failed = self.samples.iter().filter(|s| s.failed).count();
        if failed > 0 {
            eprintln!("BENCH {failed} selection(s) failed (listed in the CSV, left out of the statistics)");
            code = code.max(4);
        }
        if !unchanged {
            code = 3;
        }
        super::set_exit_code(code);
        eprintln!("BENCH total run {:.1} s ({} images)", self.run_started.elapsed().as_secs_f32(), c.rows.len());
        super::quit();
    }
}

fn renderer_label() -> &'static str {
    if render::gpu_present() && !render::cpu_only() { "GPU" } else { "CPU" }
}
