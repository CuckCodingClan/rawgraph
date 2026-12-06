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

use rawgraph_vcam_proto::Format;
use windows::core::{implement, Error, IUnknown, Interface, Ref, Result, GUID};
use windows::Win32::Foundation::{E_POINTER, E_UNEXPECTED, S_OK};
use windows::Win32::Media::KernelStreaming::PINNAME_VIDEO_CAPTURE;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;

use crate::frames::{blit, FrameSelector, Key};
use crate::modes::{fps_from_ratio, mode_list, pack_pair, unpack_pair, ModeSpec};
use crate::shm::Mapping;
use crate::util::{guard, lock, tick_ms, Live};

/// Frames the allocator hands out at once (as in the sample).
const ALLOCATOR_FRAMES: u32 = 10;

/// What is running right now: negotiated type plus the open mapping.
struct Run {
    key: Key,
    period: Duration,
    next_due: Instant,
    mapping: Mapping,
    selector: FrameSelector,
}

impl Drop for Run {
    fn drop(&mut self) {
        // "No client streaming" -> RawGraph stops rendering.
        self.mapping.shared().set_request(None);
    }
}

struct State {
    shut: bool,
    parent: Option<IMFMediaSource>,
    queue: Option<IMFMediaEventQueue>,
    attrs: Option<IMFAttributes>,
    desc: Option<IMFStreamDescriptor>,
    allocator: Option<IMFVideoSampleAllocator>,
    media_type: Option<IMFMediaType>,
    stream_state: MF_STREAM_STATE,
    tokens: VecDeque<Option<IUnknown>>,
    run: Option<Run>,
    worker: Option<JoinHandle<()>>,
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
            generation: 0,
        };
        MediaStream { core: Arc::new(Core { state: Mutex::new(st), wake: Condvar::new(), id, mapping_name }), _live: Live::new() }
    }

    /// Non-interface `Initialize` of the sample: attributes, event queue, stream descriptor.
    pub(crate) fn initialize(&self, parent: &IMFMediaSource) -> Result<()> {
        let c = &self.core;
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
        g.parent = Some(parent.clone());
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
        start_locked(&self.core, &mut g, true, Some(media_type))
    }

    /// Source `Stop`/deselect: optionally sends `MEStreamStopped`.
    pub(crate) fn stop(&self, send_event: bool) -> Result<()> {
        let mut g = lock(&self.core.state);
        check_live(&g)?;
        let h = stop_locked(&self.core, &mut g, send_event)?;
        drop(g);
        join(h);
        Ok(())
    }

    pub(crate) fn shutdown(&self) {
        let mut g = lock(&self.core.state);
        g.shut = true;
        let h = stop_locked_quiet(&self.core, &mut g);
        if let Some(q) = g.queue.take() {
            // SAFETY: valid queue.
            unsafe {
                let _ = q.Shutdown();
            }
        }
        g.parent = None;
        g.attrs = None;
        g.desc = None;
        g.allocator = None;
        g.media_type = None;
        g.stream_state = MF_STREAM_STATE_STOPPED;
        drop(g);
        join(h);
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
        // New or changed type: drop the old run (set_request(None)), rebuild everything.
        let old = stop_locked_quiet(core, g);
        // The old worker may be waiting for our lock; it exits on the generation bump.
        let _ = old;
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
        let mapping = Mapping::create_or_open(&core.mapping_name)?;
        mapping.shared().set_request(Some((want.key.width, want.key.height, want.fps, want.key.format)));
        let period = Duration::from_nanos(1_000_000_000 / want.fps as u64);
        g.run = Some(Run { key: want.key, period, next_due: Instant::now(), mapping, selector: FrameSelector::new() });
        g.generation += 1;
        let gen = g.generation;
        let core = Arc::clone(core);
        g.worker = Some(std::thread::Builder::new().name("rawgraph-vcam-pacer".into()).spawn(move || worker(core, gen)).map_err(|_| Error::from(E_UNEXPECTED))?);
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

fn join(h: Option<JoinHandle<()>>) {
    if let Some(h) = h {
        if h.thread().id() != std::thread::current().id() {
            let _ = h.join();
        }
    }
}

/// Stop streaming without an event; returns the worker to join after unlocking.
fn stop_locked_quiet(core: &Core, g: &mut State) -> Option<JoinHandle<()>> {
    g.stream_state = MF_STREAM_STATE_STOPPED;
    g.run = None; // drop -> set_request(None), closes the mapping
    g.tokens.clear();
    g.generation += 1;
    core.wake.notify_all();
    g.worker.take()
}

fn stop_locked(core: &Core, g: &mut State, send_event: bool) -> Result<Option<JoinHandle<()>>> {
    let h = stop_locked_quiet(core, g);
    if send_event {
        if let Some(q) = &g.queue {
            // SAFETY: valid queue.
            unsafe { q.QueueEventParamVar(MEStreamStopped.0 as u32, &GUID::zeroed(), S_OK, std::ptr::null())? };
        }
    }
    Ok(h)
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
            let token = g.tokens.pop_front().flatten();
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| produce(&mut g, token.as_ref())));
            let ok = matches!(r, Ok(Ok(())));
            let now = Instant::now();
            if let Some(run) = g.run.as_mut() {
                if ok {
                    let next = run.next_due + run.period;
                    run.next_due = if next < now { now } else { next };
                } else {
                    // e.g. every allocator sample still in use: retry shortly
                    run.next_due = now + Duration::from_millis(10);
                    g.tokens.push_front(token);
                }
            }
            continue;
        }
        g = if g.tokens.is_empty() {
            core.wake.wait(g).unwrap_or_else(|e| e.into_inner())
        } else {
            let wait = due.saturating_duration_since(now);
            core.wake.wait_timeout(g, wait).unwrap_or_else(|e| e.into_inner()).0
        };
    }
}

/// One sample: heartbeat, pick the frame, copy it into an allocator sample, queue it.
fn produce(g: &mut State, token: Option<&IUnknown>) -> Result<()> {
    let st = &mut *g;
    let run = st.run.as_mut().ok_or_else(|| Error::from(E_UNEXPECTED))?;
    let alloc = st.allocator.as_ref().ok_or_else(|| Error::from(E_UNEXPECTED))?;
    let queue = st.queue.as_ref().ok_or_else(|| Error::from(E_UNEXPECTED))?;
    let now = tick_ms();
    // A sample was requested, so a client is streaming.
    run.mapping.shared().consumer_heartbeat(now);
    // SAFETY: MF sample/buffer calls; the locked region is only touched between Lock2DSize and Unlock2D.
    unsafe {
        let sample = alloc.AllocateSample()?;
        let buffer = sample.GetBufferByIndex(0)?;
        let (px, _origin) = run.selector.select(run.mapping.shared(), run.key, now);
        match buffer.cast::<IMF2DBuffer2>() {
            Ok(b2) => {
                let (mut scan0, mut start) = (std::ptr::null_mut::<u8>(), std::ptr::null_mut::<u8>());
                let (mut pitch, mut len) = (0i32, 0u32);
                b2.Lock2DSize(MF2DBuffer_LockFlags_Write, &mut scan0, &mut pitch, &mut start, &mut len)?;
                let res = if pitch > 0 && scan0 == start && !scan0.is_null() {
                    blit(px, run.key, std::slice::from_raw_parts_mut(scan0, len as usize), pitch as usize).map_err(|_| Error::from(MF_E_BUFFERTOOSMALL))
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
                let res = blit(px, run.key, std::slice::from_raw_parts_mut(p, max as usize), pitch).map_err(|_| Error::from(MF_E_BUFFERTOOSMALL));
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
    }
    Ok(())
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
            g.parent.clone().ok_or_else(|| Error::from(MF_E_SHUTDOWN))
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
                start_locked(&self.core, &mut g, false, None)
            } else if state == MF_STREAM_STATE_STOPPED {
                let h = stop_locked(&self.core, &mut g, false)?;
                drop(g);
                join(h);
                Ok(())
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

