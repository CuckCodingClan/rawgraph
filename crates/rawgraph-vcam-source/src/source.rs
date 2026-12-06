//! The media source (`IMFMediaSourceEx` + `IMFGetService` + `IKsControl` +
//! `IMFSampleAllocatorControl`), after SimpleMediaSource.cpp of the Microsoft virtual camera
//! sample: one stream, live source, Legacy and HighFrameRate sensor profiles, no custom controls.

use std::sync::Mutex;

use windows::core::{implement, Error, IUnknown, Interface, Ref, Result, GUID, PCWSTR};
use windows::Win32::Foundation::{ERROR_SET_NOT_FOUND, E_INVALIDARG, E_POINTER, E_UNEXPECTED, S_OK};
use windows::Win32::Media::KernelStreaming::{IKsControl, IKsControl_Impl, KSCAMERAPROFILE_HighFrameRate, KSCAMERAPROFILE_Legacy, KSIDENTIFIER};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;

use crate::stream::MediaStream;
use crate::util::{guard, lock, Live};
use windows::core::ComObject;

#[derive(Clone, Copy, PartialEq, Eq)]
enum SourceState {
    Invalid,
    Stopped,
    Started,
    Shutdown,
}

struct State {
    state: SourceState,
    queue: Option<IMFMediaEventQueue>,
    pd: Option<IMFPresentationDescriptor>,
    attrs: Option<IMFAttributes>,
    streams: Vec<ComObject<MediaStream>>,
}

// See stream.rs: MF objects are free-threaded, access is serialised by the mutex.
unsafe impl Send for State {}

#[implement(IMFMediaSourceEx, IMFGetService, IKsControl, IMFSampleAllocatorControl)]
pub(crate) struct MediaSource {
    st: Mutex<State>,
    mapping_name: String,
    _live: Live,
}

/// Number of streams (sample: NUM_STREAMS = 1).
const NUM_STREAMS: u32 = 1;

impl MediaSource {
    pub(crate) fn new(mapping_name: String) -> Self {
        MediaSource {
            st: Mutex::new(State { state: SourceState::Invalid, queue: None, pd: None, attrs: None, streams: Vec::new() }),
            mapping_name,
            _live: Live::new(),
        }
    }

    /// Sample's `SimpleMediaSource::Initialize`: source attributes (copy of the activate's),
    /// event queue, streams, presentation descriptor. `me` is this object as `IMFMediaSource`.
    pub(crate) fn initialize(&self, me: &IMFMediaSource, activate_attrs: Option<&IMFAttributes>) -> Result<()> {
        let mut g = lock(&self.st);
        if g.state != SourceState::Invalid {
            return Err(Error::from(MF_E_ALREADY_INITIALIZED));
        }
        // SAFETY: MF object creation and configuration.
        unsafe {
            let mut a = None;
            MFCreateAttributes(&mut a, 1)?;
            let attrs = a.ok_or_else(|| Error::from(E_UNEXPECTED))?;
            if let Some(src) = activate_attrs {
                src.CopyAllItems(&attrs)?;
            }
            // Sensor profiles (sample: "Legacy profile is mandatory"). The Legacy profile admits
            // frame rates up to 30, HighFrameRate only >= 60.
            let coll = MFCreateSensorProfileCollection()?;
            // As in the sample: create the profile without constraints, then add the filter for
            // stream 0 with AddProfileFilter.
            let legacy = MFCreateSensorProfile(&KSCAMERAPROFILE_Legacy, 0, PCWSTR::null())?;
            legacy.AddProfileFilter(0, windows::core::w!("((RES==;FRT<=30,1;SUT==))"))?;
            coll.AddProfile(&legacy)?;
            let hfr = MFCreateSensorProfile(&KSCAMERAPROFILE_HighFrameRate, 0, PCWSTR::null())?;
            hfr.AddProfileFilter(0, windows::core::w!("((RES==;FRT>=60,1;SUT==))"))?;
            coll.AddProfile(&hfr)?;
            attrs.SetUnknown(&MF_DEVICEMFT_SENSORPROFILE_COLLECTION, &coll)?;
            g.attrs = Some(attrs);
            g.queue = Some(MFCreateEventQueue()?);
        }
        let mut descs = Vec::new();
        for i in 0..NUM_STREAMS {
            let s = ComObject::new(MediaStream::new(i, self.mapping_name.clone()));
            let iface: IMFMediaStream2 = s.to_interface();
            let _ = iface;
            s.initialize(me)?;
            descs.push(Some(s.descriptor()?));
            g.streams.push(s);
        }
        // SAFETY: descriptors were just created.
        g.pd = Some(unsafe { MFCreatePresentationDescriptor(Some(&descs))? });
        g.state = SourceState::Stopped;
        Ok(())
    }
}

fn check(g: &State) -> Result<()> {
    if g.state == SourceState::Shutdown {
        return Err(Error::from(MF_E_SHUTDOWN));
    }
    if g.queue.is_none() || g.streams.is_empty() {
        return Err(Error::from(E_UNEXPECTED));
    }
    Ok(())
}

fn stream_by_id(g: &State, id: u32) -> Result<ComObject<MediaStream>> {
    g.streams.iter().find(|s| s.id() == id).cloned().ok_or_else(|| Error::from(MF_E_NOT_FOUND))
}

fn now_var() -> PROPVARIANT {
    // SAFETY: plain system call.
    PROPVARIANT::from(unsafe { MFGetSystemTime() })
}

impl IMFMediaEventGenerator_Impl for MediaSource_Impl {
    fn GetEvent(&self, flags: MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS) -> Result<IMFMediaEvent> {
        guard(|| {
            let q = {
                let g = lock(&self.st);
                check(&g)?;
                g.queue.clone().ok_or_else(|| Error::from(E_UNEXPECTED))?
            };
            unsafe { q.GetEvent(flags.0) }
        })
    }
    fn BeginGetEvent(&self, cb: Ref<IMFAsyncCallback>, state: Ref<IUnknown>) -> Result<()> {
        guard(|| {
            let g = lock(&self.st);
            check(&g)?;
            unsafe { g.queue.as_ref().ok_or_else(|| Error::from(E_UNEXPECTED))?.BeginGetEvent(cb.as_ref(), state.as_ref()) }
        })
    }
    fn EndGetEvent(&self, result: Ref<IMFAsyncResult>) -> Result<IMFMediaEvent> {
        guard(|| {
            let g = lock(&self.st);
            check(&g)?;
            unsafe { g.queue.as_ref().ok_or_else(|| Error::from(E_UNEXPECTED))?.EndGetEvent(result.as_ref()) }
        })
    }
    fn QueueEvent(&self, met: u32, guid: *const GUID, hr: windows::core::HRESULT, value: *const PROPVARIANT) -> Result<()> {
        guard(|| {
            let g = lock(&self.st);
            check(&g)?;
            unsafe { g.queue.as_ref().ok_or_else(|| Error::from(E_UNEXPECTED))?.QueueEventParamVar(met, guid, hr, value) }
        })
    }
}

impl IMFMediaSource_Impl for MediaSource_Impl {
    fn GetCharacteristics(&self) -> Result<u32> {
        guard(|| {
            let g = lock(&self.st);
            check(&g)?;
            Ok(MFMEDIASOURCE_IS_LIVE.0 as u32)
        })
    }

    fn CreatePresentationDescriptor(&self) -> Result<IMFPresentationDescriptor> {
        guard(|| {
            let g = lock(&self.st);
            check(&g)?;
            unsafe { g.pd.as_ref().ok_or_else(|| Error::from(E_UNEXPECTED))?.Clone() }
        })
    }

    fn Start(&self, pd: Ref<IMFPresentationDescriptor>, time_format: *const GUID, start_pos: *const PROPVARIANT) -> Result<()> {
        guard(|| {
            let mut g = lock(&self.st);
            check(&g)?;
            let pd = pd.as_ref().ok_or_else(|| Error::from(E_INVALIDARG))?;
            if start_pos.is_null() {
                return Err(Error::from(E_INVALIDARG));
            }
            // SAFETY: non-null per the contract, checked above.
            if !time_format.is_null() && unsafe { *time_format } != GUID::zeroed() {
                return Err(Error::from(MF_E_UNSUPPORTED_TIME_FORMAT));
            }
            if g.state == SourceState::Invalid {
                return Err(Error::from(MF_E_INVALID_STATE_TRANSITION));
            }
            // SAFETY: MF calls on valid objects (as in the sample's Start).
            unsafe {
                let count = pd.GetStreamDescriptorCount()?;
                if count as usize != g.streams.len() {
                    return Err(Error::from(E_INVALIDARG));
                }
                let start_time = now_var();
                let own_pd = g.pd.clone().ok_or_else(|| Error::from(E_UNEXPECTED))?;
                let queue = g.queue.clone().ok_or_else(|| Error::from(E_UNEXPECTED))?;
                for i in 0..count {
                    let mut selected = false.into();
                    let mut sd = None;
                    pd.GetStreamDescriptorByIndex(i, &mut selected, &mut sd)?;
                    let sd = sd.ok_or_else(|| Error::from(E_UNEXPECTED))?;
                    let id = sd.GetStreamIdentifier()?;
                    // Index and previous selection in our own descriptor.
                    let mut idx = None;
                    let mut was_selected = false;
                    for k in 0..own_pd.GetStreamDescriptorCount()? {
                        let mut sel = false.into();
                        let mut own_sd = None;
                        own_pd.GetStreamDescriptorByIndex(k, &mut sel, &mut own_sd)?;
                        if own_sd.ok_or_else(|| Error::from(E_UNEXPECTED))?.GetStreamIdentifier()? == id {
                            idx = Some(k);
                            was_selected = sel.as_bool();
                            break;
                        }
                    }
                    let idx = idx.ok_or_else(|| Error::from(MF_E_NOT_FOUND))?;
                    let stream = stream_by_id(&g, id)?;
                    if selected.as_bool() {
                        own_pd.SelectStream(idx)?;
                        let mt = sd.GetMediaTypeHandler()?.GetCurrentMediaType()?;
                        let iface: IMFMediaStream2 = stream.to_interface();
                        let met = if was_selected { MEUpdatedStream } else { MENewStream };
                        queue.QueueEventParamUnk(met.0 as u32, &GUID::zeroed(), S_OK, &iface)?;
                        // Starting the stream sends MEStreamStarted.
                        stream.start(&mt)?;
                    } else if was_selected {
                        own_pd.DeselectStream(idx)?;
                        stream.stop(false)?;
                    }
                }
                queue.QueueEventParamVar(MESourceStarted.0 as u32, &GUID::zeroed(), S_OK, &start_time)?;
            }
            g.state = SourceState::Started;
            Ok(())
        })
    }

    fn Stop(&self) -> Result<()> {
        guard(|| {
            let mut g = lock(&self.st);
            check(&g)?;
            if g.state != SourceState::Started {
                return Err(Error::from(MF_E_INVALID_STATE_TRANSITION));
            }
            g.state = SourceState::Stopped;
            let stop_time = now_var();
            let pd = g.pd.clone().ok_or_else(|| Error::from(E_UNEXPECTED))?;
            for (i, s) in g.streams.iter().enumerate() {
                s.stop(true)?;
                // SAFETY: valid descriptor and index.
                unsafe { pd.DeselectStream(i as u32)? };
            }
            unsafe { g.queue.as_ref().ok_or_else(|| Error::from(E_UNEXPECTED))?.QueueEventParamVar(MESourceStopped.0 as u32, &GUID::zeroed(), S_OK, &stop_time) }
        })
    }

    fn Pause(&self) -> Result<()> {
        // Sample: "Pause() not required/needed".
        Err(Error::from(MF_E_INVALID_STATE_TRANSITION))
    }

    fn Shutdown(&self) -> Result<()> {
        guard(|| {
            let mut g = lock(&self.st);
            g.state = SourceState::Shutdown;
            g.attrs = None;
            g.pd = None;
            if let Some(q) = g.queue.take() {
                // SAFETY: valid queue.
                unsafe {
                    let _ = q.Shutdown();
                }
            }
            for s in g.streams.drain(..) {
                s.shutdown();
            }
            Ok(())
        })
    }
}

impl IMFMediaSourceEx_Impl for MediaSource_Impl {
    fn GetSourceAttributes(&self) -> Result<IMFAttributes> {
        guard(|| {
            let g = lock(&self.st);
            check(&g)?;
            g.attrs.clone().ok_or_else(|| Error::from(E_UNEXPECTED))
        })
    }
    fn GetStreamAttributes(&self, id: u32) -> Result<IMFAttributes> {
        guard(|| {
            let g = lock(&self.st);
            check(&g)?;
            stream_by_id(&g, id)?.attributes()
        })
    }
    fn SetD3DManager(&self, _manager: Ref<IUnknown>) -> Result<()> {
        // Sample: best effort only, the return code is ignored by the framework.
        Err(Error::from(windows::Win32::Foundation::E_NOTIMPL))
    }
}

impl IMFGetService_Impl for MediaSource_Impl {
    fn GetService(&self, _service: *const GUID, _riid: *const GUID, ppv: *mut *mut core::ffi::c_void) -> Result<()> {
        guard(|| {
            let g = lock(&self.st);
            check(&g)?;
            if ppv.is_null() {
                return Err(Error::from(E_POINTER));
            }
            // SAFETY: non-null out pointer.
            unsafe { *ppv = std::ptr::null_mut() };
            // Sample: no supported service.
            Err(Error::from(MF_E_UNSUPPORTED_SERVICE))
        })
    }
}

/// Size of KSPROPERTY / KSMETHOD / KSEVENT (all `KSIDENTIFIER`).
const KS_IDENTIFIER_SIZE: u32 = std::mem::size_of::<KSIDENTIFIER>() as u32;

fn no_controls(len: u32) -> Result<()> {
    if len < KS_IDENTIFIER_SIZE {
        return Err(Error::from(E_INVALIDARG));
    }
    // Sample: mimic the AV stream driver framework for unsupported sets.
    Err(Error::from(windows::core::HRESULT::from_win32(ERROR_SET_NOT_FOUND.0)))
}

impl IKsControl_Impl for MediaSource_Impl {
    fn KsProperty(&self, _p: *const KSIDENTIFIER, len: u32, _d: *mut core::ffi::c_void, _dl: u32, _ret: *mut u32) -> Result<()> {
        guard(|| no_controls(len))
    }
    fn KsMethod(&self, _m: *const KSIDENTIFIER, _len: u32, _d: *mut core::ffi::c_void, _dl: u32, _ret: *mut u32) -> Result<()> {
        guard(|| Err(Error::from(windows::core::HRESULT::from_win32(ERROR_SET_NOT_FOUND.0))))
    }
    fn KsEvent(&self, _e: *const KSIDENTIFIER, _len: u32, _d: *mut core::ffi::c_void, _dl: u32, _ret: *mut u32) -> Result<()> {
        guard(|| Err(Error::from(windows::core::HRESULT::from_win32(ERROR_SET_NOT_FOUND.0))))
    }
}

impl IMFSampleAllocatorControl_Impl for MediaSource_Impl {
    fn SetDefaultAllocator(&self, stream_id: u32, allocator: Ref<IUnknown>) -> Result<()> {
        guard(|| {
            let g = lock(&self.st);
            check(&g)?;
            let a: IMFVideoSampleAllocator = allocator.as_ref().ok_or_else(|| Error::from(E_POINTER))?.cast()?;
            stream_by_id(&g, stream_id)?.set_allocator(a)
        })
    }
    fn GetAllocatorUsage(&self, stream_id: u32, input_id: *mut u32, usage: *mut MFSampleAllocatorUsage) -> Result<()> {
        guard(|| {
            let g = lock(&self.st);
            check(&g)?;
            if input_id.is_null() || usage.is_null() {
                return Err(Error::from(E_POINTER));
            }
            stream_by_id(&g, stream_id)?;
            // SAFETY: non-null out pointers. Sample: the Frame Server provides the allocator.
            unsafe {
                *usage = MFSampleAllocatorUsage_UsesProvidedAllocator;
                *input_id = stream_id;
            }
            Ok(())
        })
    }
}
