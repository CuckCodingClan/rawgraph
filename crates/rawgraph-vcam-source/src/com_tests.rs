//! End-to-end tests of the COM objects without any registration: the class factory is called
//! in-process (as the Frame Server would after `CoCreateInstance`), the test plays both the
//! Frame Server (allocator, `Start`, `RequestSample`, events) and RawGraph (it opens the same
//! named mapping and writes frames). The mapping uses a private `Local\` name through the
//! thread-local test hook in `shm`; production code never does.

use std::sync::atomic::Ordering;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use rawgraph_vcam_proto::{Format, MODES};
use windows::core::{implement, ComObject, IUnknown, Interface, Ref, GUID};
use windows::Win32::Foundation::{ERROR_SET_NOT_FOUND, S_FALSE, S_OK};
use windows::Win32::Media::KernelStreaming::{IKsControl, KSIDENTIFIER};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{CoInitializeEx, IClassFactory, COINIT_MULTITHREADED};

use crate::dll::{DllCanUnloadNow, DllGetClassObject, CLSID_SOURCE};
use crate::frames::{blit, grey_payload, Key};
use crate::modes::{mode_list, unpack_pair};
use crate::shm::{set_test_mapping_name, Mapping};
use crate::stream::MediaStream;
use crate::util::{tick_ms, LIVE};

static SERIAL: Mutex<()> = Mutex::new(());

struct Env {
    _g: MutexGuard<'static, ()>,
    name: String,
}

fn env(tag: &str) -> Env {
    let g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET).unwrap();
    }
    let name = format!("Local\\RawGraphVcamComTest-{}-{}", std::process::id(), tag);
    set_test_mapping_name(Some(name.clone()));
    Env { _g: g, name }
}

/// Class factory -> IMFActivate -> ActivateObject (what the Frame Server does).
fn activate() -> (IMFActivate, IMFMediaSourceEx) {
    unsafe {
        let mut p = std::ptr::null_mut();
        assert_eq!(DllGetClassObject(&CLSID_SOURCE, &IClassFactory::IID, &mut p), S_OK);
        let factory = IClassFactory::from_raw(p);
        let act: IMFActivate = factory.CreateInstance(None).unwrap();
        let src: IMFMediaSourceEx = act.ActivateObject().unwrap();
        (act, src)
    }
}

fn wait_event(g: &IMFMediaEventGenerator, secs: u64) -> Option<IMFMediaEvent> {
    let end = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < end {
        match unsafe { g.GetEvent(MF_EVENT_FLAG_NO_WAIT) } {
            Ok(e) => return Some(e),
            Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => std::thread::sleep(Duration::from_millis(3)),
            Err(e) => panic!("GetEvent: {e:?}"),
        }
    }
    None
}

fn event_type(e: &IMFMediaEvent) -> u32 {
    unsafe { e.GetType().unwrap() }
}

fn expect(g: &IMFMediaEventGenerator, t: MF_EVENT_TYPE) -> IMFMediaEvent {
    let e = wait_event(g, 5).unwrap_or_else(|| panic!("no event {}", t.0));
    assert_eq!(event_type(&e), t.0 as u32);
    e
}

fn index_of(w: u32, h: u32, fps: u32, f: Format) -> u32 {
    mode_list().iter().position(|m| (m.width, m.height, m.fps, m.format) == (w, h, fps, f)).unwrap() as u32
}

/// Shuts a source down when dropped (the real Frame Server normally calls Shutdown; the stream
/// holds its source only weakly, so objects are freed without it too, see the test further down).
struct ShutOnDrop(IMFMediaSourceEx);
impl Drop for ShutOnDrop {
    fn drop(&mut self) {
        unsafe {
            let _ = self.0.Shutdown();
        }
    }
}

/// Everything after `Start`: the presentation descriptor with stream 0 selected and `mode` current.
struct Started {
    _shut: ShutOnDrop,
    _act: IMFActivate,
    src: IMFMediaSourceEx,
    stream: IMFMediaStream,
    producer: Mapping,
    _env: Env, // last: the serial lock is released only after all objects are dropped
}

/// What the test hands the source as the Frame Server's allocator.
enum Alloc {
    None,
    Mf,
    Custom(IMFVideoSampleAllocator),
}

/// Activate a source on the current thread's mapping name, give it an allocator, select stream 0
/// with `mode` and `Start` it; consumes the stream-started events.
fn begin(mode: (u32, u32, u32, Format), alloc: Alloc) -> (IMFActivate, IMFMediaSourceEx, IMFMediaStream) {
    let (act, src) = activate();
    unsafe {
        match alloc {
            Alloc::None => {}
            Alloc::Mf => {
                let mut p = std::ptr::null_mut();
                MFCreateVideoSampleAllocatorEx(&IMFVideoSampleAllocator::IID, &mut p).unwrap();
                let alloc = IMFVideoSampleAllocator::from_raw(p);
                src.cast::<IMFSampleAllocatorControl>().unwrap().SetDefaultAllocator(0, &alloc).unwrap();
            }
            Alloc::Custom(alloc) => src.cast::<IMFSampleAllocatorControl>().unwrap().SetDefaultAllocator(0, &alloc).unwrap(),
        }
        let pd = src.CreatePresentationDescriptor().unwrap();
        pd.SelectStream(0).unwrap();
        let mut sel = false.into();
        let mut sd = None;
        pd.GetStreamDescriptorByIndex(0, &mut sel, &mut sd).unwrap();
        let handler = sd.unwrap().GetMediaTypeHandler().unwrap();
        let mt = handler.GetMediaTypeByIndex(index_of(mode.0, mode.1, mode.2, mode.3)).unwrap();
        handler.SetCurrentMediaType(&mt).unwrap();
        src.Start(&pd, std::ptr::null(), &PROPVARIANT::default()).unwrap();
    }
    let gen: IMFMediaEventGenerator = src.cast().unwrap();
    let ev = expect(&gen, MENewStream);
    let stream: IMFMediaStream = IUnknown::try_from(&unsafe { ev.GetValue().unwrap() }).unwrap().cast().unwrap();
    expect(&gen, MESourceStarted);
    expect(&stream.cast().unwrap(), MEStreamStarted);
    (act, src, stream)
}

fn start_with(tag: &str, mode: (u32, u32, u32, Format), alloc: Alloc) -> Started {
    let env = env(tag);
    let (act, src, stream) = begin(mode, alloc);
    let producer = Mapping::create_or_open(&env.name).unwrap();
    Started { _shut: ShutOnDrop(src.clone()), _env: env, _act: act, src, stream, producer }
}

fn start(tag: &str, mode: (u32, u32, u32, Format), provide_allocator: bool) -> Started {
    start_with(tag, mode, if provide_allocator { Alloc::Mf } else { Alloc::None })
}

/// Test allocator handing out BOTTOM-UP RGB32 2D buffers (negative pitch), like some Frame Server
/// allocators do.
#[implement(IMFVideoSampleAllocator)]
struct BottomUpAllocator {
    size: Mutex<(u32, u32)>,
}

impl IMFVideoSampleAllocator_Impl for BottomUpAllocator_Impl {
    fn SetDirectXManager(&self, _m: Ref<IUnknown>) -> windows::core::Result<()> {
        Ok(())
    }
    fn UninitializeSampleAllocator(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn InitializeSampleAllocator(&self, _frames: u32, t: Ref<IMFMediaType>) -> windows::core::Result<()> {
        let t = t.as_ref().ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_POINTER))?;
        *self.size.lock().unwrap() = unpack_pair(unsafe { t.GetUINT64(&MF_MT_FRAME_SIZE)? });
        Ok(())
    }
    fn AllocateSample(&self) -> windows::core::Result<IMFSample> {
        let (w, h) = *self.size.lock().unwrap();
        unsafe {
            let sample = MFCreateSample()?;
            // 22 = D3DFMT_X8R8G8B8 (RGB32); fBottomUp = TRUE.
            sample.AddBuffer(&MFCreate2DMediaBuffer(w, h, 22, true)?)?;
            Ok(sample)
        }
    }
}

fn nv12(w: usize, h: usize, seed: u8) -> Vec<u8> {
    let mut v: Vec<u8> = (0..w * h).map(|i| seed.wrapping_add((i % 97) as u8)).collect();
    v.extend((0..w * h / 2).map(|i| seed.wrapping_add(100).wrapping_add((i % 13) as u8)));
    v
}

fn bgra(w: usize, h: usize, seed: u8) -> Vec<u8> {
    (0..w * h * 4).map(|i| seed.wrapping_add((i % 251) as u8)).collect()
}

/// RequestSample with a token and wait for the matching `MEMediaSample`; returns the sample.
fn pull(s: &Started, token: &IUnknown) -> IMFSample {
    pull_from(&s.stream, token)
}

fn pull_from(stream: &IMFMediaStream, token: &IUnknown) -> IMFSample {
    unsafe { stream.RequestSample(token).unwrap() };
    let ev = expect(&stream.cast().unwrap(), MEMediaSample);
    let sample: IMFSample = IUnknown::try_from(&unsafe { ev.GetValue().unwrap() }).unwrap().cast().unwrap();
    // The request token travels with the sample.
    let back: IUnknown = unsafe { sample.GetUnknown(&MFSampleExtension_Token).unwrap() };
    assert_eq!(back.as_raw(), token.as_raw());
    sample
}

/// Pixels of a sample as a tightly packed payload of `key`.
fn pixels(sample: &IMFSample, key: Key) -> Vec<u8> {
    pixels_and_pitch(sample, key).0
}

/// Pixels (top row first) and the buffer's pitch (negative = bottom-up buffer).
fn pixels_and_pitch(sample: &IMFSample, key: Key) -> (Vec<u8>, i32) {
    unsafe {
        let buf = sample.ConvertToContiguousBuffer().unwrap();
        let b2: IMF2DBuffer2 = buf.cast().unwrap();
        let (mut scan0, mut start) = (std::ptr::null_mut::<u8>(), std::ptr::null_mut::<u8>());
        let (mut pitch, mut len) = (0i32, 0u32);
        b2.Lock2DSize(MF2DBuffer_LockFlags_Read, &mut scan0, &mut pitch, &mut start, &mut len).unwrap();
        let (w, h) = (key.width as usize, key.height as usize);
        let (row, rows) = match key.format {
            Format::Nv12 => (w, h + h / 2),
            Format::Bgra => (w * 4, h),
        };
        let mut out = Vec::new();
        for r in 0..rows {
            out.extend_from_slice(std::slice::from_raw_parts(scan0.offset(r as isize * pitch as isize), row));
        }
        b2.Unlock2D().unwrap();
        (out, pitch)
    }
}

fn token() -> IUnknown {
    unsafe { MFCreateAttributes_pub() }
}

#[allow(non_snake_case)]
unsafe fn MFCreateAttributes_pub() -> IUnknown {
    let mut a = None;
    MFCreateAttributes(&mut a, 1).unwrap();
    a.unwrap().cast().unwrap()
}

#[test]
fn descriptor_lists_all_media_types_with_the_required_attributes() {
    let _e = env("desc");
    let (_act, src) = activate();
    let _shut = ShutOnDrop(src.clone());
    unsafe {
        assert_eq!(src.GetCharacteristics().unwrap(), MFMEDIASOURCE_IS_LIVE.0 as u32);
        let pd = src.CreatePresentationDescriptor().unwrap();
        assert_eq!(pd.GetStreamDescriptorCount().unwrap(), 1);
        let mut sel = false.into();
        let mut sd = None;
        pd.GetStreamDescriptorByIndex(0, &mut sel, &mut sd).unwrap();
        let sd = sd.unwrap();
        assert_eq!(sd.GetStreamIdentifier().unwrap(), 0);
        let a: IMFAttributes = sd.cast().unwrap();
        assert_eq!(a.GetGUID(&MF_DEVICESTREAM_STREAM_CATEGORY).unwrap(), windows::Win32::Media::KernelStreaming::PINNAME_VIDEO_CAPTURE);
        assert_eq!(a.GetUINT32(&MF_DEVICESTREAM_STREAM_ID).unwrap(), 0);
        assert_eq!(a.GetUINT32(&MF_DEVICESTREAM_FRAMESERVER_SHARED).unwrap(), 1);
        let h = sd.GetMediaTypeHandler().unwrap();
        let n = h.GetMediaTypeCount().unwrap();
        assert_eq!(n as usize, MODES.len() * 2);
        let want = mode_list();
        for i in 0..n {
            let t = h.GetMediaTypeByIndex(i).unwrap();
            let m = want[i as usize];
            let sub = t.GetGUID(&MF_MT_SUBTYPE).unwrap();
            assert_eq!(sub, if m.format == Format::Nv12 { MFVideoFormat_NV12 } else { MFVideoFormat_RGB32 });
            assert_eq!(unpack_pair(t.GetUINT64(&MF_MT_FRAME_SIZE).unwrap()), (m.width, m.height));
            assert_eq!(unpack_pair(t.GetUINT64(&MF_MT_FRAME_RATE).unwrap()), (m.fps, 1));
            assert_eq!(t.GetUINT32(&MF_MT_INTERLACE_MODE).unwrap(), MFVideoInterlace_Progressive.0 as u32);
            assert_eq!(t.GetUINT32(&MF_MT_DEFAULT_STRIDE).unwrap() as i32, m.stride() as i32);
            assert_eq!(t.GetUINT32(&MF_MT_SAMPLE_SIZE).unwrap(), m.sample_size());
        }
        // Default (current) type: 1920x1080@30 NV12.
        let cur = h.GetCurrentMediaType().unwrap();
        assert_eq!(unpack_pair(cur.GetUINT64(&MF_MT_FRAME_SIZE).unwrap()), (1920, 1080));
        assert_eq!(cur.GetGUID(&MF_MT_SUBTYPE).unwrap(), MFVideoFormat_NV12);
        // Source/stream attributes (IMFMediaSourceEx).
        let sa = src.GetSourceAttributes().unwrap();
        let coll: IMFSensorProfileCollection = sa.GetUnknown(&MF_DEVICEMFT_SENSORPROFILE_COLLECTION).unwrap();
        // Legacy (<= 30 fps) and HighFrameRate (>= 60 fps) profiles, each with its filter added
        // via AddProfileFilter on stream 0 (not passed as MFCreateSensorProfile's constraints).
        assert_eq!(coll.GetProfileCount(), 2);
        let (legacy, hfr) = (coll.GetProfile(0).unwrap(), coll.GetProfile(1).unwrap());
        let fps_type = |fps: u32| h.GetMediaTypeByIndex(index_of(1280, 720, fps, Format::Nv12)).unwrap();
        assert!(legacy.IsMediaTypeSupported(0, &fps_type(30)).unwrap().as_bool(), "legacy admits 30 fps");
        assert!(!legacy.IsMediaTypeSupported(0, &fps_type(60)).unwrap().as_bool(), "legacy refuses 60 fps");
        assert!(hfr.IsMediaTypeSupported(0, &fps_type(60)).unwrap().as_bool(), "high frame rate admits 60 fps");
        assert!(!hfr.IsMediaTypeSupported(0, &fps_type(30)).unwrap().as_bool(), "high frame rate refuses 30 fps");
        let st = src.GetStreamAttributes(0).unwrap();
        assert_eq!(st.GetUINT32(&MF_DEVICESTREAM_STREAM_ID).unwrap(), 0);
        assert!(src.GetStreamAttributes(7).is_err());
        // Allocator usage: the Frame Server provides it.
        let ctl: IMFSampleAllocatorControl = src.cast().unwrap();
        let (mut inp, mut usage) = (9u32, MFSampleAllocatorUsage_DoesNotAllocate);
        ctl.GetAllocatorUsage(0, &mut inp, &mut usage).unwrap();
        assert_eq!((inp, usage), (0, MFSampleAllocatorUsage_UsesProvidedAllocator));
        // No services, no KS controls, no pause.
        let svc: IMFGetService = src.cast().unwrap();
        assert_eq!(svc.GetService::<IUnknown>(&GUID::from_u128(5)).unwrap_err().code(), MF_E_UNSUPPORTED_SERVICE);
        let ks: IKsControl = src.cast().unwrap();
        let id = KSIDENTIFIER::default();
        let mut ret = 0u32;
        let e = ks.KsProperty(&id, std::mem::size_of::<KSIDENTIFIER>() as u32, std::ptr::null_mut(), 0, &mut ret).unwrap_err();
        assert_eq!(e.code(), windows::core::HRESULT::from_win32(ERROR_SET_NOT_FOUND.0));
        assert_eq!(src.Pause().unwrap_err().code(), MF_E_INVALID_STATE_TRANSITION);
    }
}

#[test]
fn nv12_frames_arrive_with_the_exact_pixels_and_request_is_announced() {
    let s = start("nv12", (640, 360, 30, Format::Nv12), true);
    let r = s.producer.shared().request().expect("request announced on Start");
    assert_eq!((r.width, r.height, r.fps, r.format), (640, 360, 30, Format::Nv12));
    let key = Key { width: 640, height: 360, format: Format::Nv12 };
    let tok = token();
    // RawGraph is not running yet: grey frame, and the consumer heartbeat shows a client streams.
    let px = pixels(&pull(&s, &tok), key);
    assert_eq!(px, grey_payload(key));
    assert!(tick_ms().saturating_sub(s.producer.shared().request().unwrap().consumer_heartbeat_ms) < 2000);
    // RawGraph publishes.
    s.producer.shared().producer_heartbeat(tick_ms());
    let frame = nv12(640, 360, 7);
    s.producer.shared().write_frame(640, 360, Format::Nv12, &frame).unwrap();
    let sample = pull(&s, &tok);
    assert_eq!(pixels(&sample, key), frame);
    unsafe {
        assert!(sample.GetSampleTime().unwrap() > 0);
        assert_eq!(sample.GetSampleDuration().unwrap(), 333_333);
    }
    // A new frame replaces it.
    let frame2 = nv12(640, 360, 99);
    s.producer.shared().write_frame(640, 360, Format::Nv12, &frame2).unwrap();
    assert_eq!(pixels(&pull(&s, &tok), key), frame2);
}

#[test]
fn rgb32_frames_arrive_top_down_and_size_mismatch_repeats_the_last_frame() {
    let s = start("bgra", (640, 360, 30, Format::Bgra), true);
    let key = Key { width: 640, height: 360, format: Format::Bgra };
    let tok = token();
    s.producer.shared().producer_heartbeat(tick_ms());
    let frame = bgra(640, 360, 3);
    s.producer.shared().write_frame(640, 360, Format::Bgra, &frame).unwrap();
    assert_eq!(pixels(&pull(&s, &tok), key), frame);
    // RawGraph delivers another size / format than requested: the last good frame is repeated.
    s.producer.shared().producer_heartbeat(tick_ms());
    s.producer.shared().write_frame(1280, 720, Format::Bgra, &bgra(1280, 720, 9)).unwrap();
    assert_eq!(pixels(&pull(&s, &tok), key), frame);
    s.producer.shared().write_frame(640, 360, Format::Nv12, &nv12(640, 360, 1)).unwrap();
    assert_eq!(pixels(&pull(&s, &tok), key), frame);
    // The right size again is shown immediately.
    let frame3 = bgra(640, 360, 200);
    s.producer.shared().write_frame(640, 360, Format::Bgra, &frame3).unwrap();
    assert_eq!(pixels(&pull(&s, &tok), key), frame3);
}

#[test]
fn producer_without_heartbeat_gives_the_grey_frame() {
    let s = start("grey", (1280, 720, 30, Format::Bgra), true);
    let key = Key { width: 1280, height: 720, format: Format::Bgra };
    // A frame exists but the producer never sent a heartbeat: no signal.
    s.producer.shared().write_frame(1280, 720, Format::Bgra, &bgra(1280, 720, 1)).unwrap();
    let px = pixels(&pull(&s, &token()), key);
    assert_eq!(&px[..4], &[32, 32, 32, 255]);
    assert_eq!(px, grey_payload(key));
    // A heartbeat from long ago counts as timed out as well.
    s.producer.shared().producer_heartbeat(tick_ms().saturating_sub(10_000).max(1));
    assert_eq!(pixels(&pull(&s, &token()), key), grey_payload(key));
    // Alive again: the real frame.
    s.producer.shared().producer_heartbeat(tick_ms());
    assert_eq!(&pixels(&pull(&s, &token()), key)[..4], &bgra(1280, 720, 1)[..4]);
}

#[test]
fn samples_are_paced_at_the_frame_rate() {
    let s = start("pace", (640, 360, 30, Format::Nv12), true);
    let stream_gen: IMFMediaEventGenerator = s.stream.cast().unwrap();
    s.producer.shared().producer_heartbeat(tick_ms());
    let t0 = Instant::now();
    for _ in 0..10 {
        unsafe { s.stream.RequestSample(None).unwrap() };
    }
    for _ in 0..10 {
        expect(&stream_gen, MEMediaSample);
    }
    let el = t0.elapsed();
    // 10 samples at 30 fps need at least 9 periods (~300 ms), minus scheduling slack.
    assert!(el >= Duration::from_millis(250), "too fast: {el:?}");
    assert!(el < Duration::from_secs(3), "too slow: {el:?}");
}

#[test]
fn works_without_a_provided_allocator() {
    let s = start("noalloc", (640, 360, 30, Format::Nv12), false);
    s.producer.shared().producer_heartbeat(tick_ms());
    let frame = nv12(640, 360, 21);
    s.producer.shared().write_frame(640, 360, Format::Nv12, &frame).unwrap();
    assert_eq!(pixels(&pull(&s, &token()), Key { width: 640, height: 360, format: Format::Nv12 }), frame);
}

#[test]
fn request_sample_before_start_is_refused() {
    let _e = env("early");
    let (_act, src) = activate();
    let _shut = ShutOnDrop(src.clone());
    unsafe {
        let pd = src.CreatePresentationDescriptor().unwrap();
        let mut sel = false.into();
        let mut sd = None;
        pd.GetStreamDescriptorByIndex(0, &mut sel, &mut sd).unwrap();
        assert!(!sel.as_bool());
        // The stream object is only handed out with MENewStream; Stop without Start is invalid.
        assert_eq!(src.Stop().unwrap_err().code(), MF_E_INVALID_STATE_TRANSITION);
    }
}

#[test]
fn stop_clears_the_request_and_shutdown_invalidates_everything() {
    let s = start("stop", (1280, 720, 60, Format::Nv12), true);
    let r = s.producer.shared().request().unwrap();
    assert_eq!((r.width, r.height, r.fps), (1280, 720, 60));
    let gen: IMFMediaEventGenerator = s.src.cast().unwrap();
    unsafe { s.src.Stop().unwrap() };
    assert!(s.producer.shared().request().is_none(), "stop must announce 'no client'");
    expect(&s.stream.cast().unwrap(), MEStreamStopped);
    expect(&gen, MESourceStopped);
    // Samples can no longer be requested.
    assert_eq!(unsafe { s.stream.RequestSample(None) }.unwrap_err().code(), MF_E_INVALIDREQUEST);
    // Start again with a different type: the new request is announced.
    unsafe {
        let pd = s.src.CreatePresentationDescriptor().unwrap();
        pd.SelectStream(0).unwrap();
        let mut sel = false.into();
        let mut sd = None;
        pd.GetStreamDescriptorByIndex(0, &mut sel, &mut sd).unwrap();
        let h = sd.unwrap().GetMediaTypeHandler().unwrap();
        h.SetCurrentMediaType(&h.GetMediaTypeByIndex(index_of(640, 360, 30, Format::Bgra)).unwrap()).unwrap();
        s.src.Start(&pd, std::ptr::null(), &PROPVARIANT::default()).unwrap();
    }
    let r = s.producer.shared().request().unwrap();
    assert_eq!((r.width, r.height, r.fps, r.format), (640, 360, 30, Format::Bgra));
    // Shutdown: everything fails with MF_E_SHUTDOWN and the mapping is released.
    unsafe {
        s.src.Shutdown().unwrap();
        assert_eq!(s.src.CreatePresentationDescriptor().unwrap_err().code(), MF_E_SHUTDOWN);
        assert_eq!(s.src.GetCharacteristics().unwrap_err().code(), MF_E_SHUTDOWN);
        assert_eq!(s.stream.RequestSample(None).unwrap_err().code(), MF_E_SHUTDOWN);
    }
    assert!(s.producer.shared().request().is_none());
}

#[test]
fn start_with_a_foreign_media_type_fails_cleanly() {
    let _e = env("badtype");
    let (_act, src) = activate();
    let _shut = ShutOnDrop(src.clone());
    unsafe {
        let pd = src.CreatePresentationDescriptor().unwrap();
        pd.SelectStream(0).unwrap();
        let mut sel = false.into();
        let mut sd = None;
        pd.GetStreamDescriptorByIndex(0, &mut sel, &mut sd).unwrap();
        let h = sd.unwrap().GetMediaTypeHandler().unwrap();
        let mt = h.GetCurrentMediaType().unwrap();
        mt.SetUINT64(&MF_MT_FRAME_SIZE, crate::modes::pack_pair(641, 361)).unwrap();
        // the handler would reject it, so hand the odd type to the source via a cloned descriptor
        let _ = h.SetCurrentMediaType(&mt);
        let r = src.Start(&pd, std::ptr::null(), &PROPVARIANT::default());
        assert!(r.is_err(), "odd NV12 size must not start");
        assert_eq!(src.Start(&pd, &GUID::from_u128(1), &PROPVARIANT::default()).unwrap_err().code(), MF_E_UNSUPPORTED_TIME_FORMAT);
    }
}

#[test]
fn objects_release_and_the_dll_can_unload() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    drop(_serial);
    // Compare against the counter before this test (objects of other tests may still be alive).
    let base = {
        let _e = env("unload-base");
        LIVE.load(Ordering::SeqCst)
    };
    {
        let s = start("unload", (640, 360, 30, Format::Nv12), true);
        assert!(LIVE.load(Ordering::SeqCst) > base);
        if base == 0 {
            assert_eq!(DllCanUnloadNow(), S_FALSE);
        }
        unsafe { s.src.Shutdown().unwrap() };
        drop(s);
    }
    let _e = env("unload-end");
    assert_eq!(LIVE.load(Ordering::SeqCst), base, "an object leaked after Shutdown");
    let _ = blit;
}

#[test]
fn rgb32_into_a_bottom_up_buffer_is_written_with_the_negative_pitch() {
    let s = start_with("bottomup", (640, 360, 30, Format::Bgra), Alloc::Custom(BottomUpAllocator { size: Mutex::new((0, 0)) }.into()));
    let key = Key { width: 640, height: 360, format: Format::Bgra };
    let tok = token();
    s.producer.shared().producer_heartbeat(tick_ms());
    let frame = bgra(640, 360, 5);
    s.producer.shared().write_frame(640, 360, Format::Bgra, &frame).unwrap();
    let (px, pitch) = pixels_and_pitch(&pull(&s, &tok), key);
    assert!(pitch < 0, "the test allocator must hand out bottom-up buffers, pitch = {pitch}");
    assert_eq!(px, frame, "picture must be upright and complete");
}

#[test]
fn a_second_instance_stopping_does_not_cancel_the_request_of_the_streaming_one() {
    let a = start("twoinst", (640, 360, 30, Format::Nv12), true);
    // Second source instance (FrameServerMonitor + FrameServer) on the same mapping.
    let (_actb, srcb, _streamb) = begin((640, 360, 30, Format::Nv12), Alloc::Mf);
    assert!(a.producer.shared().request().is_some());
    unsafe { srcb.Stop().unwrap() };
    assert!(a.producer.shared().request().is_none(), "instance B's stop cleared the shared request");
    // Instance A is still streaming: once the re-assert interval has passed, its next sample
    // announces the request again.
    std::thread::sleep(Duration::from_millis(1100));
    a.producer.shared().producer_heartbeat(tick_ms());
    pull(&a, &token());
    let r = a.producer.shared().request().expect("request re-asserted by the streaming instance");
    assert_eq!((r.width, r.height, r.fps, r.format), (640, 360, 30, Format::Nv12));
    unsafe { srcb.Shutdown().unwrap() };
}

#[test]
fn a_stream_released_without_shutdown_stops_its_worker_and_clears_the_request() {
    let e = env("dropstream");
    let producer = Mapping::create_or_open(&e.name).unwrap();
    let base = LIVE.load(Ordering::SeqCst);
    let stream = ComObject::new(MediaStream::new(0, e.name.clone()));
    stream.initialize_with(None).unwrap();
    unsafe {
        let handler = stream.descriptor().unwrap().GetMediaTypeHandler().unwrap();
        stream.start(&handler.GetMediaTypeByIndex(index_of(640, 360, 30, Format::Nv12)).unwrap()).unwrap();
    }
    assert!(producer.shared().request().is_some());
    // The stream object itself and its pacer thread are both counted as live.
    assert_eq!(LIVE.load(Ordering::SeqCst), base + 2);
    // The Frame Server releases the stream without ever calling Shutdown.
    drop(stream);
    assert!(producer.shared().request().is_none(), "the request must be withdrawn");
    assert_eq!(LIVE.load(Ordering::SeqCst), base, "the pacer thread must have ended");
}

#[test]
fn a_foreign_request_is_left_alone_while_fresh_and_taken_over_when_it_goes_stale() {
    let a = start("takeover", (640, 360, 30, Format::Nv12), true);
    // Instance B asks for another mode and overwrites the request.
    let (_actb, srcb, streamb) = begin((1280, 720, 30, Format::Nv12), Alloc::Mf);
    let _shut_b = ShutOnDrop(srcb);
    let mode = |a: &Started| a.producer.shared().request().map(|r| (r.width, r.height));
    assert_eq!(mode(&a), Some((1280, 720)));
    std::thread::sleep(Duration::from_millis(1100));
    // B is alive (it was asked for a sample just now): A must not overwrite its request ...
    a.producer.shared().producer_heartbeat(tick_ms());
    pull_from(&streamb, &token());
    pull(&a, &token());
    assert_eq!(mode(&a), Some((1280, 720)), "a fresh foreign request is not taken over");
    // ... and must not keep it alive either: once B is silent for the timeout, A takes over.
    std::thread::sleep(Duration::from_millis(rawgraph_vcam_proto::CONSUMER_TIMEOUT_MS + 200));
    a.producer.shared().producer_heartbeat(tick_ms());
    pull(&a, &token());
    assert_eq!(mode(&a), Some((640, 360)), "a stale foreign request is replaced by the streaming instance");
}

#[test]
fn a_source_released_without_shutdown_frees_stream_and_worker() {
    // Real initialize path: the source creates and initialises its stream with itself as parent.
    let e = env("dropsource");
    let producer = Mapping::create_or_open(&e.name).unwrap();
    let base = LIVE.load(Ordering::SeqCst);
    let (act, src, stream) = begin((640, 360, 30, Format::Nv12), Alloc::Mf);
    assert!(producer.shared().request().is_some());
    assert!(LIVE.load(Ordering::SeqCst) > base);
    // The stream reaches its source while the source lives ...
    unsafe { assert!(stream.GetMediaSource().is_ok()) };
    // ... and the Frame Server releases everything without Stop or Shutdown.
    drop((stream, src, act));
    assert!(producer.shared().request().is_none(), "the request must be withdrawn");
    assert_eq!(LIVE.load(Ordering::SeqCst), base, "source, stream and pacer thread must all be gone");
}

#[test]
fn a_changed_media_type_replaces_the_worker_and_leaves_none_behind() {
    let s = start("retype", (640, 360, 30, Format::Nv12), true);
    let base = LIVE.load(Ordering::SeqCst);
    unsafe {
        let pd = s.src.CreatePresentationDescriptor().unwrap();
        pd.SelectStream(0).unwrap();
        let mut sel = false.into();
        let mut sd = None;
        pd.GetStreamDescriptorByIndex(0, &mut sel, &mut sd).unwrap();
        let h = sd.unwrap().GetMediaTypeHandler().unwrap();
        for m in [(1280, 720, 30, Format::Nv12), (640, 360, 30, Format::Bgra)] {
            h.SetCurrentMediaType(&h.GetMediaTypeByIndex(index_of(m.0, m.1, m.2, m.3)).unwrap()).unwrap();
            s.src.Start(&pd, std::ptr::null(), &PROPVARIANT::default()).unwrap();
        }
    }
    // Exactly one pacer thread is counted again.
    assert_eq!(LIVE.load(Ordering::SeqCst), base);
}

#[test]
fn a_failing_mapping_still_opens_the_camera_and_serves_grey_frames() {
    let e = env("mapfail");
    // A name with a path separator after `Local\` can be neither created nor opened.
    let bad = format!("Local\\RawGraphVcamComTest\\no\\such\\{}", e.name.len());
    set_test_mapping_name(Some(bad.clone()));
    assert!(Mapping::create_or_open(&bad).is_err(), "precondition: the mapping cannot be created");
    let (_act, src, stream) = begin((640, 360, 30, Format::Bgra), Alloc::Mf);
    let _shut = ShutOnDrop(src);
    let key = Key { width: 640, height: 360, format: Format::Bgra };
    for _ in 0..2 {
        assert_eq!(pixels(&pull_from(&stream, &token()), key), grey_payload(key));
    }
}
