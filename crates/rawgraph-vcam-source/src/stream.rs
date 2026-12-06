//! The single video stream (`IMFMediaStream2`). Follows SimpleMediaStream.cpp of the Microsoft
//! virtual camera sample: stream/descriptor attributes, NV12 + RGB32 media types, allocator
//! provided by the Frame Server (`IMFSampleAllocatorControl` on the source), samples queued as
//! `MEMediaSample` events carrying the request token.
//!
//! Deviation from the sample: requests are paced. `RequestSample` only queues the token; a worker
//! thread answers at the negotiated frame rate, so the Frame Server cannot drain us at CPU speed.

use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use rawgraph_vcam_proto::{Format, CONSUMER_TIMEOUT_MS};
use windows::core::{implement, Error, IUnknown, Interface, Ref, Result, Weak, GUID};
use windows::Win32::Foundation::{E_POINTER, E_UNEXPECTED, S_OK};
use windows::Win32::Media::KernelStreaming::PINNAME_VIDEO_CAPTURE;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;

use crate::frames::{blit_strided, FrameSelector, Key};
use crate::modes::{fps_from_ratio, mode_list, pack_pair, unpack_pair, ModeSpec};
use crate::shm::Mapping;
use crate::util::{guard, lock, tick_ms, trace, Live};

/// Frames the allocator hands out at once (as in the sample).
const ALLOCATOR_FRAMES: u32 = 10;

/// How often a missing mapping is tried again while streaming.
const MAPPING_RETRY: Duration = Duration::from_secs(1);

/// Minimum distance between two re-assertions of the request (see `should_reassert`).
const REASSERT_EVERY: Duration = Duration::from_secs(1);

/// Whether a streaming instance should write its request into the shared mapping again: only if
/// the request is empty (another instance stopped and cleared it) or the request still there is
/// stale (its consumer heartbeat is older than the timeout), and at most once per second. Two
/// instances streaming different modes therefore do not overwrite each other every frame.
fn should_reassert(request_empty: bool, consumer_heartbeat_ms: u64, now_ms: u64, since_last: Duration) -> bool {
    let stale = now_ms.saturating_sub(consumer_heartbeat_ms) > CONSUMER_TIMEOUT_MS;
    (request_empty || stale) && since_last >= REASSERT_EVERY
}

/// What is running right now: negotiated type plus the open mapping. The mapping is optional:
/// if it cannot be created (e.g. a security descriptor problem) the camera still opens and shows
/// the grey "no signal" frame; creation is retried now and then.
struct Run {
    key: Key,
    fps: u32,
    period: Duration,
    next_due: Instant,
    mapping: Option<Mapping>,
    retry_at: Instant,
    /// When this instance last wrote its request (start or re-assertion).
    asserted_at: Instant,
    selector: FrameSelector,
}

impl Drop for Run {
    fn drop(&mut self) {
        // "No client streaming" -> RawGraph stops rendering. (A second source instance sharing
        // the mapping may clear the request of the one that still streams; `produce` re-asserts.)
        if let Some(m) = &self.mapping {
            m.shared().set_request(None);
        }
    }
}

/// Open the shared mapping and announce what the client asked for; `None` (traced) on failure.
fn open_mapping(name: &str, key: Key, fps: u32) -> Option<Mapping> {
    match Mapping::create_or_open(name) {
        Ok(m) => {
            m.shared().set_request(Some((key.width, key.height, fps, key.format)));
            Some(m)
        }
        Err(e) => {
            trace(&format!("rawgraph-vcam-source: cannot open mapping {name}: {e}"));
            None
        }
    }
}

struct State {
    shut: bool,
    /// Weak: a strong reference would form a cycle with the source (which holds the stream), so a
    /// release without `Shutdown` would never free either of them.
    parent: Option<Weak<IMFMediaSource>>,
    queue: Option<IMFMediaEventQueue>,
    attrs: Option<IMFAttributes>,
    desc: Option<IMFStreamDescriptor>,
    allocator: Option<IMFVideoSampleAllocator>,
    media_type: Option<IMFMediaType>,
    stream_state: MF_STREAM_STATE,
    tokens: VecDeque<Option<IUnknown>>,
    run: Option<Run>,
    worker: Option<JoinHandle<()>>,
    /// Workers of earlier runs that were told to exit but are not joined yet.
    retired: Vec<JoinHandle<()>>,
    /// COM objects taken out of the state; released by `join_all` after the lock is gone.
    trash: Vec<IUnknown>,
    generation: u64,
}

// The Media Foundation objects held here are free-threaded (the Frame Server calls them from
// arbitrary MTA threads); all access is serialised by the mutex around `State`.
unsafe impl Send for State {}

struct Core {
    state: Mutex<State>,
    wake: Condvar,
    id: u32,
    mapping_name: String,
}

#[implement(IMFMediaStream2)]
pub(crate) struct MediaStream {
    core: Arc<Core>,
    _live: Live,
}

fn set_common_attributes(a: &IMFAttributes, id: u32) -> Result<()> {
    // SAFETY: plain attribute setters on a valid interface.
    unsafe {
        a.SetGUID(&MF_DEVICESTREAM_STREAM_CATEGORY, &PINNAME_VIDEO_CAPTURE)?;
        a.SetUINT32(&MF_DEVICESTREAM_STREAM_ID, id)?;
        a.SetUINT32(&MF_DEVICESTREAM_FRAMESERVER_SHARED, 1)?;
        a.SetUINT32(&MF_DEVICESTREAM_ATTRIBUTE_FRAMESOURCE_TYPES, MFFrameSourceTypes_Color.0 as u32)?;
    }
    Ok(())
}

/// Build one media type (sample: NV12 and RGB32, progressive, 1:1 pixels; plus stride, sample
/// size and BT.709 limited range for NV12, which the plan and the protocol require).
fn make_media_type(m: &ModeSpec) -> Result<IMFMediaType> {
    // SAFETY: attribute setters on a freshly created media type.
    unsafe {
        let t = MFCreateMediaType()?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        let sub = match m.format {
            Format::Nv12 => MFVideoFormat_NV12,
            Format::Bgra => MFVideoFormat_RGB32,
        };
        t.SetGUID(&MF_MT_SUBTYPE, &sub)?;
        t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        t.SetUINT32(&MF_MT_ALL_SAMPLES_INDEPENDENT, 1)?;
        t.SetUINT64(&MF_MT_FRAME_SIZE, pack_pair(m.width, m.height))?;
        t.SetUINT64(&MF_MT_FRAME_RATE, pack_pair(m.fps, 1))?;
        t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_pair(1, 1))?;
        t.SetUINT32(&MF_MT_AVG_BITRATE, m.avg_bitrate())?;
        // Positive stride = top-down, for NV12 and for RGB32.
        t.SetUINT32(&MF_MT_DEFAULT_STRIDE, m.stride())?;
        t.SetUINT32(&MF_MT_SAMPLE_SIZE, m.sample_size())?;
        if m.format == Format::Nv12 {
            t.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
            t.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
            t.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
        }
        Ok(t)
    }
}

/// Size, rate and format of a media type (must be one we can serve).
fn parse_type(t: &IMFMediaType) -> Result<Key2> {
    // SAFETY: attribute getters on a valid media type.
    unsafe {
        let sub = t.GetGUID(&MF_MT_SUBTYPE)?;
        let format = if sub == MFVideoFormat_NV12 {
            Format::Nv12
        } else if sub == MFVideoFormat_RGB32 {
            Format::Bgra
        } else {
            return Err(Error::from(MF_E_INVALIDMEDIATYPE));
        };
        let (w, h) = unpack_pair(t.GetUINT64(&MF_MT_FRAME_SIZE)?);
        let (n, d) = unpack_pair(t.GetUINT64(&MF_MT_FRAME_RATE)?);
        let fps = fps_from_ratio(n, d).ok_or_else(|| Error::from(MF_E_INVALIDMEDIATYPE))?;
        format.payload_len(w, h).ok_or_else(|| Error::from(MF_E_INVALIDMEDIATYPE))?;
        Ok(Key2 { key: Key { width: w, height: h, format }, fps })
    }
}

struct Key2 {
    key: Key,
    fps: u32,
}

impl MediaStream {
    pub(crate) fn new(id: u32, mapping_name: String) -> Self {
        let st = State {
            shut: false,
            parent: None,
            queue: None,
            attrs: None,
            desc: None,
            allocator: None,
            media_type: None,
            stream_state: MF_STREAM_STATE_STOPPED,
            tokens: VecDeque::new(),
            run: None,
            worker: None,
            retired: Vec::new(),
            trash: Vec::new(),
            generation: 0,
        };
        MediaStream { core: Arc::new(Core { state: Mutex::new(st), wake: Condvar::new(), id, mapping_name }), _live: Live::new() }
    }

    /// Non-interface `Initialize` of the sample: attributes, event queue, stream descriptor.
    pub(crate) fn initialize(&self, parent: &IMFMediaSource) -> Result<()> {
        self.initialize_with(Some(parent))
    }

    /// `initialize` without a parent source (tests: a stream that nothing else references).
    pub(crate) fn initialize_with(&self, parent: Option<&IMFMediaSource>) -> Result<()> {
        let c = &self.core;
        // A parent that cannot be referenced weakly is an error (a strong reference would bring the cycle back).
        let weak_parent = parent.map(|p| p.downgrade()).transpose()?;
        let mut g = lock(&c.state);
        let types: Vec<Option<IMFMediaType>> = mode_list().iter().map(|m| make_media_type(m).map(Some)).collect::<Result<_>>()?;
        // SAFETY: MF object creation and configuration.
        unsafe {
            let attrs = {
                let mut a = None;
                MFCreateAttributes(&mut a, 10)?;
                a.ok_or_else(|| Error::from(E_UNEXPECTED))?
            };
            set_common_attributes(&attrs, c.id)?;
            let queue = MFCreateEventQueue()?;
            let desc = MFCreateStreamDescriptor(c.id, &types)?;
            let handler = desc.GetMediaTypeHandler()?;
            handler.SetCurrentMediaType(types[0].as_ref())?;
            set_common_attributes(&desc.cast::<IMFAttributes>()?, c.id)?;
            g.media_type = types[0].clone();
            g.attrs = Some(attrs);
            g.queue = Some(queue);
            g.desc = Some(desc);
        }
        g.parent = weak_parent;
        Ok(())
    }

    pub(crate) fn id(&self) -> u32 {
        self.core.id
    }

    pub(crate) fn attributes(&self) -> Result<IMFAttributes> {
        let g = lock(&self.core.state);
        check_live(&g)?;
        g.attrs.clone().ok_or_else(|| Error::from(E_UNEXPECTED))
    }

    pub(crate) fn descriptor(&self) -> Result<IMFStreamDescriptor> {
        let g = lock(&self.core.state);
        check_live(&g)?;
        g.desc.clone().ok_or_else(|| Error::from(E_UNEXPECTED))
    }

    /// `IMFSampleAllocatorControl::SetDefaultAllocator`.
    pub(crate) fn set_allocator(&self, a: IMFVideoSampleAllocator) -> Result<()> {
        let mut g = lock(&self.core.state);
        check_live(&g)?;
        if g.stream_state == MF_STREAM_STATE_RUNNING {
            return Err(Error::from(MF_E_INVALIDREQUEST));
        }
        g.allocator = Some(a);
        Ok(())
    }

    /// Source `Start`: select this stream with the type the client picked; sends `MEStreamStarted`.
    pub(crate) fn start(&self, media_type: &IMFMediaType) -> Result<()> {
        let mut g = lock(&self.core.state);
        check_live(&g)?;
        let r = start_locked(&self.core, &mut g, true, Some(media_type));
        let old = take_retired(&mut g);
        drop(g);
        join_all(old);
        r
    }

    /// Source `Stop`/deselect: optionally sends `MEStreamStopped`.
    pub(crate) fn stop(&self, send_event: bool) -> Result<()> {
        let mut g = lock(&self.core.state);
        check_live(&g)?;
        let r = stop_locked(&self.core, &mut g, send_event);
        let old = take_retired(&mut g);
        drop(g);
        join_all(old);
        r
    }

    /// Idempotent; also runs when the stream is released without `Shutdown`.
    pub(crate) fn shutdown(&self) {
        let mut g = lock(&self.core.state);
        g.shut = true;
        stop_locked_quiet(&self.core, &mut g);
        if let Some(q) = g.queue.take() {
            // SAFETY: valid queue.
            unsafe {
                let _ = q.Shutdown();
            }
            bin(&mut g, Some(q));
        }
        g.parent = None;
        let (attrs, desc, allocator) = (g.attrs.take(), g.desc.take(), g.allocator.take());
        bin(&mut g, attrs);
        bin(&mut g, desc);
        bin(&mut g, allocator);
        g.media_type = None;
        g.stream_state = MF_STREAM_STATE_STOPPED;
        let old = take_retired(&mut g);
        drop(g);
        join_all(old);
    }
}

impl Drop for MediaStream {
    fn drop(&mut self) {
        // The Frame Server may release the stream without calling Shutdown: stop the worker and
        // close the mapping (clears the request) anyway.
        self.shutdown();
    }
}

fn start_locked(core: &Arc<Core>, g: &mut MutexGuard<'_, State>, send_event: bool, new_type: Option<&IMFMediaType>) -> Result<()> {
    if let Some(t) = new_type {
        g.media_type = Some(t.clone());
    }
    let mt = g.media_type.clone().ok_or_else(|| Error::from(E_UNEXPECTED))?;
    let want = parse_type(&mt)?;
    let same = g.run.as_ref().is_some_and(|r| r.key == want.key && r.period == Duration::from_nanos(1_000_000_000 / want.fps as u64));
    if !(g.stream_state == MF_STREAM_STATE_RUNNING && same) {
        // New or changed type: drop the old run (set_request(None)), rebuild everything. The old
        // worker may be waiting for our lock; it exits on the generation bump and is joined by
        // the caller after unlocking (`take_retired`).
        stop_locked_quiet(core, g);
        // SAFETY: allocator creation/initialisation.
        unsafe {
            if g.allocator.is_none() {
                // Source did not get an allocator from the Frame Server: use our own.
                let mut p: *mut core::ffi::c_void = std::ptr::null_mut();
                MFCreateVideoSampleAllocatorEx(&IMFVideoSampleAllocator::IID, &mut p)?;
                g.allocator = Some(IMFVideoSampleAllocator::from_raw(p));
            }
            g.allocator.as_ref().ok_or_else(|| Error::from(E_POINTER))?.InitializeSampleAllocator(ALLOCATOR_FRAMES, &mt)?;
        }
        let mapping = open_mapping(&core.mapping_name, want.key, want.fps);
        let period = Duration::from_nanos(1_000_000_000 / want.fps as u64);
        let now = Instant::now();
        g.run = Some(Run { key: want.key, fps: want.fps, period, next_due: now, mapping, retry_at: now + MAPPING_RETRY, asserted_at: now, selector: FrameSelector::new() });
        g.generation += 1;
        let gen = g.generation;
        let core = Arc::clone(core);
        // The worker counts as a live object: the DLL must not unload while it runs DLL code.
        let live = Live::new();
        let spawned = std::thread::Builder::new().name("rawgraph-vcam-pacer".into()).spawn(move || {
            let _live = live;
            worker(core, gen)
        });
        match spawned {
            Ok(h) => g.worker = Some(h),
            Err(_) => {
                g.run = None;
                return Err(Error::from(E_UNEXPECTED));
            }
        }
    }
    if send_event {
        if let Some(q) = &g.queue {
            // SAFETY: valid queue; null PROPVARIANT value is allowed.
            unsafe { q.QueueEventParamVar(MEStreamStarted.0 as u32, &GUID::zeroed(), S_OK, std::ptr::null())? };
        }
    }
    g.stream_state = MF_STREAM_STATE_RUNNING;
    Ok(())
}


fn check_live(g: &State) -> Result<()> {
    if g.shut {
        return Err(Error::from(MF_E_SHUTDOWN));
    }
    if g.queue.is_none() {
        return Err(Error::from(E_UNEXPECTED));
    }
    Ok(())
}

/// Moves a COM object into the trash (released after unlocking).
fn bin<T: Interface>(g: &mut State, o: Option<T>) {
    if let Some(Ok(u)) = o.map(|x| x.cast::<IUnknown>()) {
        g.trash.push(u);
    }
}

/// Releases the collected COM objects, then joins the retired workers (call after unlocking).
fn join_all(v: (Vec<JoinHandle<()>>, Vec<IUnknown>)) {
    drop(v.1);
    for h in v.0 {
        if h.thread().id() != std::thread::current().id() {
            let _ = h.join();
        }
    }
}

/// Workers that were told to exit; join them after releasing the state lock.
fn take_retired(g: &mut State) -> (Vec<JoinHandle<()>>, Vec<IUnknown>) {
    (std::mem::take(&mut g.retired), std::mem::take(&mut g.trash))
}

/// Stop streaming without an event; the worker moves to `retired` (join after unlocking).
fn stop_locked_quiet(core: &Core, g: &mut State) {
    g.stream_state = MF_STREAM_STATE_STOPPED;
    g.run = None; // drop -> set_request(None), closes the mapping
    let tokens: Vec<IUnknown> = g.tokens.drain(..).flatten().collect();
    g.trash.extend(tokens);
    g.generation += 1;
    core.wake.notify_all();
    if let Some(h) = g.worker.take() {
        g.retired.push(h);
    }
}

fn stop_locked(core: &Core, g: &mut State, send_event: bool) -> Result<()> {
    stop_locked_quiet(core, g);
    if send_event {
        if let Some(q) = &g.queue {
            // SAFETY: valid queue.
            unsafe { q.QueueEventParamVar(MEStreamStopped.0 as u32, &GUID::zeroed(), S_OK, std::ptr::null())? };
        }
    }
    Ok(())
}

/// Pacer: answers queued sample requests at the negotiated frame rate.
fn worker(core: Arc<Core>, gen: u64) {
    let mut g = lock(&core.state);
    loop {
        if g.shut || g.generation != gen || g.run.is_none() {
            return;
        }
        let now = Instant::now();
        let due = g.run.as_ref().map(|r| r.next_due).unwrap_or(now);
        if !g.tokens.is_empty() && now >= due && g.stream_state == MF_STREAM_STATE_RUNNING {
            let mut token = g.tokens.pop_front().flatten();
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| produce(&mut g, &core.mapping_name, token.as_ref())));
            let sample = match r {
                Ok(Ok(s)) => Some(s),
                _ => None,
            };
            let now = Instant::now();
            if let Some(run) = g.run.as_mut() {
                if sample.is_some() {
                    let next = run.next_due + run.period;
                    run.next_due = if next < now { now } else { next };
                } else {
                    // e.g. every allocator sample still in use: retry shortly
                    run.next_due = now + Duration::from_millis(10);
                    g.tokens.push_front(token.take());
                }
            }
            // Release the COM objects after unlocking: dropping one may run arbitrary code (in the
            // worst case the last reference to this stream, whose `Drop` takes the state lock).
            drop(g);
            drop(token);
            drop(sample);
            g = lock(&core.state);
            continue;
        }
        // Nothing to answer, or paused: sleep until a request or a state change wakes us (a
        // timed wait here would spin while paused with queued requests).
        g = if g.tokens.is_empty() || g.stream_state != MF_STREAM_STATE_RUNNING {
            core.wake.wait(g).unwrap_or_else(|e| e.into_inner())
        } else {
            let wait = due.saturating_duration_since(now);
            core.wake.wait_timeout(g, wait).unwrap_or_else(|e| e.into_inner()).0
        };
    }
}

/// One sample: heartbeat, pick the frame, copy it into an allocator sample, queue it.
fn produce(g: &mut State, mapping_name: &str, token: Option<&IUnknown>) -> Result<IMFSample> {
    let st = &mut *g;
    let run = st.run.as_mut().ok_or_else(|| Error::from(E_UNEXPECTED))?;
    let alloc = st.allocator.as_ref().ok_or_else(|| Error::from(E_UNEXPECTED))?;
    let queue = st.queue.as_ref().ok_or_else(|| Error::from(E_UNEXPECTED))?;
    let now = tick_ms();
    if run.mapping.is_none() && Instant::now() >= run.retry_at {
        run.retry_at = Instant::now() + MAPPING_RETRY;
        run.mapping = open_mapping(mapping_name, run.key, run.fps);
        run.asserted_at = Instant::now();
    }
    let px: &[u8] = match &run.mapping {
        Some(m) => {
            let shared = m.shared();
            // Another source instance (FrameServerMonitor + FrameServer) sharing the mapping may
            // have cleared our request when it stopped: announce it again.
            let own = (run.key.width, run.key.height, run.fps, run.key.format);
            let req = shared.request();
            let (empty, hb) = req.as_ref().map_or((true, 0), |r| (false, r.consumer_heartbeat_ms));
            let reasserted = should_reassert(empty, hb, now, run.asserted_at.elapsed());
            if reasserted {
                shared.set_request(Some(own));
                run.asserted_at = Instant::now();
            }
            // A sample was requested, so a client is streaming: refresh the heartbeat, but only for
            // our own request. Another instance's request (other mode) must go stale on its own, so
            // that we take over when that instance is gone.
            if reasserted || req.is_some_and(|r| (r.width, r.height, r.fps, r.format) == own) {
                shared.consumer_heartbeat(now);
            }
            run.selector.select(shared, run.key, now).0
        }
        // No mapping (could not be created): grey "no signal" frames.
        None => run.selector.grey(run.key),
    };
    // SAFETY: MF sample/buffer calls; the locked region is only touched between Lock2DSize and Unlock2D.
    unsafe {
        let sample = alloc.AllocateSample()?;
        let buffer = sample.GetBufferByIndex(0)?;
        match buffer.cast::<IMF2DBuffer2>() {
            Ok(b2) => {
                let (mut scan0, mut start) = (std::ptr::null_mut::<u8>(), std::ptr::null_mut::<u8>());
                let (mut pitch, mut len) = (0i32, 0u32);
                b2.Lock2DSize(MF2DBuffer_LockFlags_Write, &mut scan0, &mut pitch, &mut start, &mut len)?;
                // `scan0` is the top row; with a negative pitch (bottom-up buffer) it lies at the
                // high end of [start, start + len). Rows are written with the signed pitch.
                let res = if pitch != 0 && !scan0.is_null() && !start.is_null() {
                    let off = (scan0 as isize).wrapping_sub(start as isize);
                    blit_strided(px, run.key, std::slice::from_raw_parts_mut(start, len as usize), off, pitch as isize).map_err(|_| Error::from(MF_E_BUFFERTOOSMALL))
                } else {
                    Err(Error::from(MF_E_UNEXPECTED))
                };
                b2.Unlock2D()?;
                res?;
            }
            Err(_) => {
                // Plain buffer: tightly packed.
                let (mut p, mut max, mut cur) = (std::ptr::null_mut::<u8>(), 0u32, 0u32);
                buffer.Lock(&mut p, Some(&mut max), Some(&mut cur))?;
                let pitch = run.key.format.stride(run.key.width) as usize;
                let res = blit_strided(px, run.key, std::slice::from_raw_parts_mut(p, max as usize), 0, pitch as isize).map_err(|_| Error::from(MF_E_BUFFERTOOSMALL));
                buffer.Unlock()?;
                res?;
                buffer.SetCurrentLength(px.len() as u32)?;
            }
        }
        sample.SetSampleTime(MFGetSystemTime())?;
        sample.SetSampleDuration(10_000_000 / (1_000_000_000 / run.period.as_nanos().max(1) as i64).max(1))?;
        if let Some(t) = token {
            sample.SetUnknown(&MFSampleExtension_Token, t)?;
        }
        queue.QueueEventParamUnk(MEMediaSample.0 as u32, &GUID::zeroed(), S_OK, &sample)?;
        Ok(sample)
    }
}

// IMFMediaEventGenerator ---------------------------------------------------------------

impl IMFMediaEventGenerator_Impl for MediaStream_Impl {
    fn GetEvent(&self, flags: MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS) -> Result<IMFMediaEvent> {
        guard(|| {
            // GetEvent may block: do not hold the lock while waiting.
            let q = {
                let g = lock(&self.core.state);
                check_live(&g)?;
                g.queue.clone().ok_or_else(|| Error::from(E_UNEXPECTED))?
            };
            unsafe { q.GetEvent(flags.0) }
        })
    }
    fn BeginGetEvent(&self, cb: Ref<IMFAsyncCallback>, state: Ref<IUnknown>) -> Result<()> {
        guard(|| {
            let g = lock(&self.core.state);
            check_live(&g)?;
            unsafe { g.queue.as_ref().ok_or_else(|| Error::from(E_UNEXPECTED))?.BeginGetEvent(cb.as_ref(), state.as_ref()) }
        })
    }
    fn EndGetEvent(&self, result: Ref<IMFAsyncResult>) -> Result<IMFMediaEvent> {
        guard(|| {
            let g = lock(&self.core.state);
            check_live(&g)?;
            unsafe { g.queue.as_ref().ok_or_else(|| Error::from(E_UNEXPECTED))?.EndGetEvent(result.as_ref()) }
        })
    }
    fn QueueEvent(&self, met: u32, guid: *const GUID, hr: windows::core::HRESULT, value: *const PROPVARIANT) -> Result<()> {
        guard(|| {
            let g = lock(&self.core.state);
            check_live(&g)?;
            unsafe { g.queue.as_ref().ok_or_else(|| Error::from(E_UNEXPECTED))?.QueueEventParamVar(met, guid, hr, value) }
        })
    }
}

impl IMFMediaStream_Impl for MediaStream_Impl {
    fn GetMediaSource(&self) -> Result<IMFMediaSource> {
        guard(|| {
            let g = lock(&self.core.state);
            check_live(&g)?;
            g.parent.as_ref().and_then(|w| w.upgrade()).ok_or_else(|| Error::from(MF_E_SHUTDOWN))
        })
    }
    fn GetStreamDescriptor(&self) -> Result<IMFStreamDescriptor> {
        guard(|| self.descriptor())
    }
    fn RequestSample(&self, token: Ref<IUnknown>) -> Result<()> {
        guard(|| {
            let mut g = lock(&self.core.state);
            check_live(&g)?;
            if g.stream_state != MF_STREAM_STATE_RUNNING {
                return Err(Error::from(MF_E_INVALIDREQUEST));
            }
            g.tokens.push_back(token.as_ref().cloned());
            self.core.wake.notify_all();
            Ok(())
        })
    }
}

impl IMFMediaStream2_Impl for MediaStream_Impl {
    fn SetStreamState(&self, state: MF_STREAM_STATE) -> Result<()> {
        guard(|| {
            let mut g = lock(&self.core.state);
            check_live(&g)?;
            if g.stream_state == state {
                return Ok(());
            }
            if state == MF_STREAM_STATE_PAUSED {
                if g.stream_state != MF_STREAM_STATE_RUNNING {
                    return Err(Error::from(MF_E_INVALID_STATE_TRANSITION));
                }
                g.stream_state = MF_STREAM_STATE_PAUSED;
                Ok(())
            } else if state == MF_STREAM_STATE_RUNNING {
                let r = start_locked(&self.core, &mut g, false, None);
                let old = take_retired(&mut g);
                drop(g);
                join_all(old);
                r
            } else if state == MF_STREAM_STATE_STOPPED {
                let r = stop_locked(&self.core, &mut g, false);
                let old = take_retired(&mut g);
                drop(g);
                join_all(old);
                r
            } else {
                Err(Error::from(MF_E_INVALID_STATE_TRANSITION))
            }
        })
    }
    fn GetStreamState(&self) -> Result<MF_STREAM_STATE> {
        guard(|| {
            let g = lock(&self.core.state);
            check_live(&g)?;
            Ok(g.stream_state)
        })
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reassert_only_when_the_request_is_empty_or_stale_and_at_most_once_a_second() {
        let long = Duration::from_secs(5);
        let short = Duration::from_millis(200);
        // Another instance's live request (fresh heartbeat) is left alone, however long ago.
        assert!(!should_reassert(false, 10_000, 10_100, long));
        // Empty request: re-assert, but not more than once per second.
        assert!(should_reassert(true, 0, 10_000, long));
        assert!(!should_reassert(true, 0, 10_000, short));
        assert!(should_reassert(true, 0, 10_000, REASSERT_EVERY));
        // Stale heartbeat: re-assert (rate limited as well).
        assert!(should_reassert(false, 1_000, 1_000 + CONSUMER_TIMEOUT_MS + 1, long));
        assert!(!should_reassert(false, 1_000, 1_000 + CONSUMER_TIMEOUT_MS, long));
        assert!(!should_reassert(false, 1_000, 1_000 + CONSUMER_TIMEOUT_MS + 1, short));
        // Clock before the heartbeat does not underflow.
        assert!(!should_reassert(false, 5_000, 4_000, long));
    }
}
