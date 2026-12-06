//! The publisher thread (camera lifetime + frame pump) and [`Vcam`], the one-camera manager the
//! frontends hold. Nothing starts by itself: only [`Vcam::start`] creates the camera.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use rawgraph_core::{Graph, ImageId, NodeId, NodeKind};
use rawgraph_engine::ImageProvider;

use crate::convert::Fit;
use crate::platform::{self, driver_offers, Clock, DriverState, Link, Platform, NOT_INSTALLED};
use crate::source::{pick_image, GraphSource, PickCache, VcamSource};
use crate::stream::{Phase, Settings, Streamer};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Stopped,
    Stopping,
    Starting,
    /// Camera exists, no client app streams.
    Waiting,
    Streaming { width: u32, height: u32, fps: u32 },
    Error(String),
}

impl Status {
    /// The line the UI shows.
    pub fn text(&self, bypassed: bool) -> String {
        match self {
            Status::Stopped => "Stopped. Nothing is published.".to_owned(),
            Status::Stopping => "Stopping...".to_owned(),
            Status::Starting => "Starting the camera...".to_owned(),
            Status::Waiting if bypassed => "Bypassed: the last picture is repeated.".to_owned(),
            Status::Waiting => "Waiting for an app: choose the \"RawGraph\" camera in Teams, Zoom, OBS or the browser".to_owned(),
            Status::Streaming { width, height, fps } => format!("Streaming {width} x {height} @ {fps} fps"),
            Status::Error(e) => e.clone(),
        }
    }

    pub fn is_active(&self) -> bool {
        matches!(self, Status::Starting | Status::Waiting | Status::Streaming { .. })
    }
}

/// How often the heartbeat thread writes (the consumer times out after 2 s).
const BEAT_EVERY: Duration = Duration::from_millis(250);

/// Writes the producer heartbeat on its own small thread, so a slow render (a heavy graph, a
/// large picture) never makes the camera show its dark "no producer" frame mid-stream.
struct Beat {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Beat {
    fn start(link: Arc<Link>, clock: Clock) -> Beat {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let thread = std::thread::Builder::new()
            .name("rawgraph-vcam-beat".into())
            .spawn(move || {
                let mut next = Instant::now();
                while !flag.load(Ordering::Relaxed) {
                    if Instant::now() >= next {
                        link.shared.producer_heartbeat(clock());
                        next = Instant::now() + BEAT_EVERY;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
            })
            .ok();
        Beat { stop, thread }
    }
}

impl Drop for Beat {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

struct Shared {
    status: Mutex<Status>,
    stop: AtomicBool,
    finished: AtomicBool,
    /// Frames written per second times 10.
    rate: AtomicU32,
    settings: Mutex<Settings>,
}

/// One running camera thread.
pub struct Publisher {
    state: Arc<Shared>,
    source: Arc<dyn VcamSource>,
    thread: Option<JoinHandle<()>>,
}

fn run(mut platform: Box<dyn Platform>, source: Arc<dyn VcamSource>, state: Arc<Shared>) {
    let set = |s: Status| *state.status.lock().unwrap_or_else(PoisonError::into_inner) = s;
    set(Status::Starting);
    if !platform.driver_installed() {
        set(Status::Error(NOT_INSTALLED.to_owned()));
        return;
    }
    if let Err(e) = platform.start_camera() {
        set(Status::Error(e));
        return;
    }
    set(Status::Waiting);
    let mut link: Option<Arc<Link>> = None;
    let mut beat: Option<Beat> = None;
    let mut last_try: Option<u64> = None;
    let mut streamer = Streamer::new();
    while !state.stop.load(Ordering::Relaxed) {
        let now = platform.now_ms();
        if link.is_none() && last_try.is_none_or(|t| now.saturating_sub(t) >= 1000) {
            last_try = Some(now);
            if let Some(l) = platform.open_link() {
                let l = Arc::new(l);
                beat = Some(Beat::start(l.clone(), platform.clock()));
                link = Some(l);
            }
        }
        if let Some(l) = &link {
            let settings = *state.settings.lock().unwrap_or_else(PoisonError::into_inner);
            let phase = streamer.step(&l.shared, now, &*source, settings);
            set(match phase {
                Phase::Waiting => Status::Waiting,
                Phase::Streaming { width, height, fps } => Status::Streaming { width, height, fps },
            });
            state.rate.store((streamer.sent_per_second() * 10.0) as u32, Ordering::Relaxed);
        }
        std::thread::sleep(Duration::from_millis(4));
    }
    drop(beat);
    platform.stop_camera();
    drop(link);
    state.rate.store(0, Ordering::Relaxed);
    set(Status::Stopped);
}

impl Publisher {
    /// Starts the thread; `platform` is built inside it (COM objects stay on their thread).
    pub fn start_with(make: impl FnOnce() -> Box<dyn Platform> + Send + 'static, source: Arc<dyn VcamSource>, settings: Settings) -> Publisher {
        let state = Arc::new(Shared {
            status: Mutex::new(Status::Starting),
            stop: AtomicBool::new(false),
            finished: AtomicBool::new(false),
            rate: AtomicU32::new(0),
            settings: Mutex::new(settings),
        });
        let worker = state.clone();
        let source_for_stop = source.clone();
        let thread = std::thread::Builder::new()
            .name("rawgraph-vcam".into())
            .spawn(move || {
                let platform = make();
                let guard = worker.clone();
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(platform, source, worker)));
                if result.is_err() {
                    *guard.status.lock().unwrap_or_else(PoisonError::into_inner) = Status::Error("The virtual camera stopped unexpectedly".to_owned());
                }
                guard.finished.store(true, Ordering::SeqCst);
            })
            .ok();
        if thread.is_none() {
            *state.status.lock().unwrap_or_else(PoisonError::into_inner) = Status::Error("Could not start the camera thread".to_owned());
            state.finished.store(true, Ordering::SeqCst);
        }
        Publisher { state, source: source_for_stop, thread }
    }

    pub fn status(&self) -> Status {
        self.state.status.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    pub fn sent_per_second(&self) -> f32 {
        self.state.rate.load(Ordering::Relaxed) as f32 / 10.0
    }

    pub fn set_settings(&self, s: Settings) {
        *self.state.settings.lock().unwrap_or_else(PoisonError::into_inner) = s;
    }

    /// Asks the thread to end (does not wait). A render that is running is cancelled, so the
    /// camera is removed at once instead of after the render.
    pub fn request_stop(&self) {
        self.state.stop.store(true, Ordering::Relaxed);
        self.source.cancel();
    }

    pub fn is_finished(&self) -> bool {
        self.state.finished.load(Ordering::SeqCst)
    }

    /// Waits for the thread (it removes the camera first).
    pub fn join(&mut self) {
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for Publisher {
    fn drop(&mut self) {
        self.request_stop();
        self.join();
    }
}

struct Running {
    node: NodeId,
    publisher: Publisher,
    source: Arc<GraphSource>,
}

/// What a frontend shows for a Virtual Webcam node.
#[derive(Clone, Debug, PartialEq)]
pub struct Panel {
    /// This node's camera is running (button reads Stop).
    pub running: bool,
    /// Start may be pressed.
    pub can_start: bool,
    /// "Install camera driver" / "Update camera driver" is offered (see `install_label`).
    pub install_shown: bool,
    pub install_label: String,
    /// "Uninstall camera driver" is offered.
    pub uninstall_shown: bool,
    /// An elevated install / update / uninstall is in progress (its buttons are off).
    pub elevated_busy: bool,
    pub status: String,
    pub rate: String,
    pub error: String,
}

/// Result slot of an elevated step: empty while it runs.
type JobSlot = Mutex<Option<Result<(), String>>>;

/// The single Virtual Webcam of the session (one mapping name = one camera).
pub struct Vcam {
    running: Option<Running>,
    stopping: Vec<Publisher>,
    last: Status,
    driver: DriverState,
    installed_at: Option<Instant>,
    note: String,
    /// The elevated installer that is running on its own thread, and its result when done.
    job: Option<Arc<JobSlot>>,
    picks: PickCache,
}

impl Default for Vcam {
    fn default() -> Self {
        Vcam { running: None, stopping: Vec::new(), last: Status::Stopped, driver: DriverState::Missing, installed_at: None, note: String::new(), job: None, picks: PickCache::default() }
    }
}

/// Settings from the node's parameters.
pub fn settings_of(graph: &Graph, node: NodeId, image: ImageId) -> Settings {
    graph.node(node).map_or_else(Settings::default, |n| Settings { fit: Fit::from_index(n.choice("fit", image)), mirror: n.toggle("mirror", image) })
}

impl Vcam {
    /// The node whose camera runs.
    pub fn owner(&self) -> Option<NodeId> {
        self.running.as_ref().map(|r| r.node)
    }

    pub fn is_running(&self) -> bool {
        self.running.is_some()
    }

    /// How the driver is registered (the registry is asked at most every 2 s).
    pub fn driver(&mut self) -> DriverState {
        if self.installed_at.is_none_or(|t| t.elapsed() >= Duration::from_secs(2)) {
            self.driver = platform::driver_state();
            self.installed_at = Some(Instant::now());
        }
        self.driver
    }

    /// Whether a usable driver is registered.
    pub fn installed(&mut self) -> bool {
        self.driver().usable()
    }

    /// Installs or updates the driver: one elevated step the user confirms in the Windows
    /// prompt. It runs on its own thread; the panel shows the progress and any failure.
    pub fn install_driver(&mut self) {
        self.run_elevated(platform::install_driver);
    }

    /// Unregisters the driver and removes its copy (elevated, confirmed by the user). Refused
    /// while a camera runs.
    pub fn uninstall_driver(&mut self) {
        if self.running.is_some() || !self.stopping.is_empty() {
            self.note = "Stop the camera before removing the driver".to_owned();
            return;
        }
        self.run_elevated(platform::uninstall_driver);
    }

    /// Runs `job` (an elevated step) on a thread; one at a time.
    pub fn run_elevated(&mut self, job: impl FnOnce() -> Result<(), String> + Send + 'static) {
        self.reap();
        if self.job.is_some() {
            return;
        }
        self.note.clear();
        let slot: Arc<JobSlot> = Arc::new(Mutex::new(None));
        let out = slot.clone();
        let started = std::thread::Builder::new()
            .name("rawgraph-vcam-admin".into())
            .spawn(move || {
                let result = job();
                *out.lock().unwrap_or_else(PoisonError::into_inner) = Some(result);
            })
            .is_ok();
        if started {
            self.job = Some(slot);
        } else {
            self.note = "Could not start the installer".to_owned();
        }
    }

    /// Starts the camera for `node`. Ignored while any camera runs or still shuts down.
    pub fn start(&mut self, node: NodeId, graph: &Graph, provider: Arc<dyn ImageProvider>, selected: Option<ImageId>) {
        self.start_with(node, graph, provider, selected, platform::system_platform);
    }

    pub fn start_with(&mut self, node: NodeId, graph: &Graph, provider: Arc<dyn ImageProvider>, selected: Option<ImageId>, make: impl FnOnce() -> Box<dyn Platform> + Send + 'static) {
        self.reap();
        if self.running.is_some() || !self.stopping.is_empty() || graph.node(node).is_none_or(|n| n.kind != NodeKind::VirtualWebcam) {
            return;
        }
        self.note.clear();
        self.picks = PickCache::default();
        let image = pick_image(graph, node, selected, &*provider);
        let source = Arc::new(GraphSource::new(provider.clone(), graph, node));
        let revision = image.map_or(0, |i| provider.revision(i));
        source.update(graph, node, image, revision, false);
        let settings = settings_of(graph, node, image.unwrap_or(ImageId(0)));
        let publisher = Publisher::start_with(make, source.clone(), settings);
        self.last = Status::Starting;
        self.running = Some(Running { node, publisher, source });
    }

    /// Ends the camera without waiting (the thread removes it in the background).
    pub fn stop(&mut self) {
        if let Some(r) = self.running.take() {
            r.publisher.request_stop();
            self.last = Status::Stopping;
            self.stopping.push(r.publisher);
        }
    }

    /// App exit: ends everything and waits.
    pub fn shutdown(&mut self) {
        self.stop();
        for p in &mut self.stopping {
            p.join();
        }
        self.stopping.clear();
        self.last = Status::Stopped;
    }

    fn reap(&mut self) {
        let done = self.job.as_ref().and_then(|slot| slot.lock().unwrap_or_else(PoisonError::into_inner).take());
        if let Some(result) = done {
            self.job = None;
            self.installed_at = None;
            if let Err(e) = result {
                self.note = e;
            }
        }
        self.stopping.retain(|p| !p.is_finished());
        if let Some(r) = &self.running {
            if r.publisher.is_finished() {
                // The thread ended by itself (driver missing, no Windows 11, ...): keep its message.
                self.last = r.publisher.status();
                self.running = None;
            }
        }
        if self.running.is_none() && self.stopping.is_empty() && matches!(self.last, Status::Stopping) {
            self.last = Status::Stopped;
        }
    }

    /// Once per UI tick: ends the camera of a removed node and notices a finished thread.
    pub fn sync(&mut self, graph: &Graph) {
        self.reap();
        if let Some(node) = self.owner() {
            if graph.node(node).is_none_or(|n| n.kind != NodeKind::VirtualWebcam) {
                self.stop();
            }
        }
    }

    /// Pushes the current graph and picture to the running camera. Cheap when nothing changed:
    /// the image pick (an engine query) is only repeated when the graph or the selection changes.
    pub fn update(&mut self, graph: &Graph, selected: Option<ImageId>, provider: &dyn ImageProvider) {
        let Some(node) = self.running.as_ref().map(|r| r.node) else { return };
        let image = self.picks.pick(graph, selected, Instant::now(), || pick_image(graph, node, selected, provider));
        let Some(r) = &self.running else { return };
        let revision = image.map_or(0, |i| provider.revision(i));
        let bypassed = graph.node(r.node).is_some_and(|n| n.is_bypassed());
        r.source.update(graph, r.node, image, revision, bypassed);
        r.publisher.set_settings(settings_of(graph, r.node, image.unwrap_or(ImageId(0))));
    }

    pub fn status(&self) -> Status {
        match &self.running {
            Some(r) => r.publisher.status(),
            None => self.last.clone(),
        }
    }

    /// What the frontend shows while `node` (a Virtual Webcam) is selected.
    pub fn panel(&mut self, node: NodeId, bypassed: bool) -> Panel {
        self.reap();
        let state = self.driver();
        let installed = state.usable();
        let admin_busy = self.job.is_some();
        let mine = self.owner() == Some(node);
        let other = self.running.is_some() && !mine;
        let status = if mine {
            self.status()
        } else if other {
            Status::Stopped
        } else {
            self.last.clone()
        };
        let mut text = if other { "Another Virtual Webcam node is running: there is one camera.".to_owned() } else { status.text(bypassed) };
        let mut error = String::new();
        if let Some(r) = self.running.as_ref().filter(|_| mine) {
            if let Some(p) = r.source.problem() {
                error = p;
            }
        }
        if !self.note.is_empty() {
            error = self.note.clone();
        }
        if !mine && !installed && !matches!(status, Status::Error(_)) && !other {
            text = NOT_INSTALLED.to_owned();
        }
        if admin_busy {
            text = "Waiting for the Windows administrator confirmation...".to_owned();
        }
        let rate = match (&status, &self.running) {
            (Status::Streaming { .. }, Some(r)) if mine => format!("{:.0} frames/s sent", r.publisher.sent_per_second()),
            _ => String::new(),
        };
        let busy = !self.stopping.is_empty();
        let (install, uninstall) = driver_offers(state, cfg!(windows));
        Panel {
            running: mine,
            can_start: mine || (!other && !busy && installed && !admin_busy),
            install_shown: install.is_some(),
            install_label: install.unwrap_or_default().to_owned(),
            uninstall_shown: uninstall && self.running.is_none() && !busy,
            elevated_busy: admin_busy,
            status: text,
            rate,
            error,
        }
    }
}

impl Drop for Vcam {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::convert::Rgba;
    use rawgraph_core::graph::generated_image;
    use rawgraph_core::ImageBuf;
    use rawgraph_vcam_proto::{Format, Shared as Proto, MAPPING_SIZE};

    /// A fake system: heap memory instead of the mapping, a counter instead of the camera.
    struct Fake {
        installed: bool,
        mem: Arc<Mutex<Vec<u64>>>,
        events: Arc<Mutex<Vec<&'static str>>>,
        mapping_after: u64,
        clock: Instant,
    }

    struct Ptr(*mut u8);
    unsafe impl Send for Ptr {}
    unsafe impl Sync for Ptr {}

    impl Platform for Fake {
        fn driver_installed(&self) -> bool {
            self.installed
        }
        fn start_camera(&mut self) -> Result<(), String> {
            self.events.lock().unwrap().push("start");
            Ok(())
        }
        fn stop_camera(&mut self) {
            self.events.lock().unwrap().push("stop");
        }
        fn open_link(&mut self) -> Option<Link> {
            if self.now_ms() < self.mapping_after {
                return None;
            }
            let ptr = self.mem.lock().unwrap().as_mut_ptr() as *mut u8;
            // SAFETY: the test keeps the Arc'd memory alive until the thread is joined.
            let shared = unsafe { Proto::from_raw(ptr) };
            shared.init();
            Some(Link::new(shared, Box::new(Ptr(ptr))))
        }
        fn now_ms(&self) -> u64 {
            self.clock.elapsed().as_millis() as u64 + 10_000
        }
        fn clock(&self) -> Clock {
            let start = self.clock;
            Arc::new(move || start.elapsed().as_millis() as u64 + 10_000)
        }
    }

    struct Flat;
    impl ImageProvider for Flat {
        fn image(&self, _: ImageId) -> Result<Arc<ImageBuf>, String> {
            Ok(Arc::new(ImageBuf::new(16, 8)))
        }
    }

    fn graph() -> (Graph, NodeId, NodeId) {
        let mut g = Graph::new();
        let live = g.add_node(NodeKind::LiveCapture, [0.0; 2]);
        let cam = g.add_node(NodeKind::VirtualWebcam, [1.0; 2]);
        g.connect(live, cam, 0).unwrap();
        (g, live, cam)
    }

    fn wait(what: &str, mut f: impl FnMut() -> bool) {
        for _ in 0..1500 {
            if f() {
                return;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        panic!("timeout: {what}");
    }

    #[test]
    fn settings_come_from_the_node_parameters() {
        let (mut g, live, cam) = graph();
        let image = generated_image(live);
        assert_eq!(settings_of(&g, cam, image), Settings { fit: Fit::Fit, mirror: false });
        let n = g.node_mut(cam).unwrap();
        n.set_param("fit", image, 1.0);
        n.set_param("mirror", image, 1.0);
        assert_eq!(settings_of(&g, cam, image), Settings { fit: Fit::Fill, mirror: true });
    }

    #[test]
    fn the_whole_loop_start_wait_stream_stop() {
        let (g, _, cam) = graph();
        let mem = Arc::new(Mutex::new(vec![0u64; MAPPING_SIZE / 8]));
        let events = Arc::new(Mutex::new(Vec::new()));
        let mut vcam = Vcam::default();
        let (m, e) = (mem.clone(), events.clone());
        vcam.start_with(cam, &g, Arc::new(Flat), None, move || Box::new(Fake { installed: true, mem: m, events: e, mapping_after: 10_000, clock: Instant::now() }));
        assert_eq!(vcam.owner(), Some(cam));
        // The mapping exists at once here, but no client asks for frames: waiting.
        wait("waiting", || vcam.status() == Status::Waiting);
        // A client app asks for 640x360 NV12 at 30 fps.
        let ptr = Ptr(mem.lock().unwrap().as_mut_ptr() as *mut u8);
        let dll = unsafe { Proto::from_raw(ptr.0) };
        wait("mapping opened", || dll.producer_heartbeat_ms() > 0);
        dll.set_request(Some((640, 360, 30, Format::Nv12)));
        let t0 = Instant::now();
        let mut got = false;
        let mut out = Vec::new();
        while t0.elapsed() < Duration::from_secs(5) && !got {
            dll.consumer_heartbeat(dll.producer_heartbeat_ms());
            vcam.update(&g, None, &Flat);
            got = dll.read_frame(&mut out).is_some();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(got, "a frame arrived; status {:?}", vcam.status());
        assert_eq!(out.len(), 640 * 360 * 3 / 2);
        assert!(matches!(vcam.status(), Status::Streaming { width: 640, height: 360, fps: 30 }), "{:?}", vcam.status());
        vcam.stop();
        wait("stopped", || {
            vcam.sync(&g);
            vcam.status() == Status::Stopped
        });
        assert_eq!(*events.lock().unwrap(), vec!["start", "stop"]);
        vcam.shutdown();
    }

    #[test]
    fn a_missing_driver_is_an_error_not_a_camera() {
        let (g, _, cam) = graph();
        let mut vcam = Vcam::default();
        vcam.start_with(cam, &g, Arc::new(Flat), None, || {
            Box::new(Fake { installed: false, mem: Arc::default(), events: Arc::default(), mapping_after: 0, clock: Instant::now() })
        });
        wait("error", || {
            vcam.sync(&g);
            vcam.status() == Status::Error(NOT_INSTALLED.to_owned())
        });
        assert!(!vcam.is_running());
        // The user can try again afterwards.
        let p = vcam.panel(cam, false);
        assert!(!p.running && p.status == NOT_INSTALLED);
    }

    #[test]
    fn removing_the_node_stops_the_camera() {
        let (mut g, _, cam) = graph();
        let events: Arc<Mutex<Vec<&'static str>>> = Arc::default();
        let (mem, e) = (Arc::new(Mutex::new(vec![0u64; MAPPING_SIZE / 8])), events.clone());
        let mut vcam = Vcam::default();
        vcam.start_with(cam, &g, Arc::new(Flat), None, move || Box::new(Fake { installed: true, mem, events: e, mapping_after: 0, clock: Instant::now() }));
        wait("waiting", || vcam.status() == Status::Waiting);
        // A second start is refused while one camera runs.
        let (g2, _, cam2) = graph();
        vcam.start_with(cam2, &g2, Arc::new(Flat), None, || unreachable!("one camera only"));
        assert_eq!(vcam.owner(), Some(cam));
        g.remove_node(cam);
        vcam.sync(&g);
        assert!(!vcam.is_running());
        vcam.shutdown();
        assert_eq!(*events.lock().unwrap(), vec!["start", "stop"]);
    }

    /// A render that takes "forever" until it is cancelled.
    struct Stuck {
        entered: AtomicBool,
        cancelled: AtomicBool,
    }
    impl VcamSource for Stuck {
        fn frame(&self, _: u32, _: Option<u64>) -> Option<(u64, Rgba)> {
            self.entered.store(true, Ordering::SeqCst);
            let t0 = Instant::now();
            while !self.cancelled.load(Ordering::SeqCst) && t0.elapsed() < Duration::from_secs(20) {
                std::thread::sleep(Duration::from_millis(2));
            }
            None
        }
        fn cancel(&self) {
            self.cancelled.store(true, Ordering::SeqCst);
        }
    }

    #[test]
    fn a_long_render_keeps_the_heartbeat_alive_and_stop_cancels_it() {
        let mem = Arc::new(Mutex::new(vec![0u64; MAPPING_SIZE / 8]));
        let source = Arc::new(Stuck { entered: AtomicBool::new(false), cancelled: AtomicBool::new(false) });
        let m = mem.clone();
        let mut publisher = Publisher::start_with(
            move || Box::new(Fake { installed: true, mem: m, events: Arc::default(), mapping_after: 0, clock: Instant::now() }),
            source.clone(),
            Settings::default(),
        );
        let dll = unsafe { Proto::from_raw(Ptr(mem.lock().unwrap().as_mut_ptr() as *mut u8).0) };
        wait("mapping opened", || dll.producer_heartbeat_ms() > 0);
        dll.set_request(Some((640, 360, 30, Format::Nv12)));
        // The client heartbeats; the render starts and does not return.
        let t0 = Instant::now();
        while !source.entered.load(Ordering::SeqCst) {
            dll.consumer_heartbeat(dll.producer_heartbeat_ms());
            assert!(t0.elapsed() < Duration::from_secs(5), "render never started");
            std::thread::sleep(Duration::from_millis(2));
        }
        // The producer heartbeat still advances while the render is stuck (over 2 s would mean a dark frame).
        let before = dll.producer_heartbeat_ms();
        std::thread::sleep(Duration::from_millis(900));
        let after = dll.producer_heartbeat_ms();
        assert!(after >= before + 500, "heartbeat advanced during the render: {before} -> {after}");
        // Stop: the render is cancelled and the thread ends promptly (not after 20 s).
        let t1 = Instant::now();
        publisher.request_stop();
        publisher.join();
        assert!(t1.elapsed() < Duration::from_secs(2), "stop took {:?}", t1.elapsed());
        assert_eq!(publisher.status(), Status::Stopped);
    }

    #[test]
    fn an_elevated_step_runs_on_its_own_thread_and_reports_its_failure() {
        let mut vcam = Vcam::default();
        let (release, gate) = std::sync::mpsc::channel::<()>();
        vcam.run_elevated(move || {
            let _ = gate.recv_timeout(Duration::from_secs(5));
            Err("The administrator confirmation was cancelled".to_owned())
        });
        let (_, _, cam) = graph();
        let p = vcam.panel(cam, false);
        assert!(p.elevated_busy && !p.can_start, "busy while the step runs");
        assert!(p.status.starts_with("Waiting for the Windows administrator"));
        // A second click while it runs is ignored.
        vcam.run_elevated(|| unreachable!("one elevated step at a time"));
        release.send(()).unwrap();
        wait("step finished", || !vcam.panel(cam, false).elevated_busy);
        assert_eq!(vcam.panel(cam, false).error, "The administrator confirmation was cancelled");
        // A step that works leaves no message.
        vcam.run_elevated(|| Ok(()));
        wait("second step", || !vcam.panel(cam, false).elevated_busy);
        assert_eq!(vcam.panel(cam, false).error, "");
    }

    #[test]
    fn the_driver_cannot_be_removed_while_a_camera_runs() {
        let (g, _, cam) = graph();
        let mem = Arc::new(Mutex::new(vec![0u64; MAPPING_SIZE / 8]));
        let mut vcam = Vcam::default();
        vcam.start_with(cam, &g, Arc::new(Flat), None, move || Box::new(Fake { installed: true, mem, events: Arc::default(), mapping_after: 0, clock: Instant::now() }));
        vcam.uninstall_driver();
        assert!(vcam.panel(cam, false).error.contains("Stop the camera"));
        assert!(!vcam.panel(cam, false).uninstall_shown);
        vcam.shutdown();
    }

    #[test]
    fn status_texts_and_panel_rules() {
        assert_eq!(Status::Streaming { width: 1920, height: 1080, fps: 30 }.text(false), "Streaming 1920 x 1080 @ 30 fps");
        assert!(Status::Waiting.text(false).starts_with("Waiting for an app"));
        assert_eq!(Status::Stopped.text(false), "Stopped. Nothing is published.");
        assert!(Status::Waiting.is_active() && !Status::Stopped.is_active() && !Status::Error("x".into()).is_active());
        let (_, _, cam) = graph();
        let mut v = Vcam::default();
        let p = v.panel(cam, false);
        assert!(!p.running);
        assert_eq!(p.can_start, v.installed());
        let _ = Rgba { width: 0, height: 0, data: vec![] };
    }
}
