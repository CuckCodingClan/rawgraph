# rawgraph-vcam-source: virtual camera media source DLL

In-proc COM DLL (`rawgraph_vcam_source.dll`, Windows 11 build 22000+). The Windows **Frame Server**
loads it when an app (Teams, Zoom, OBS, a browser) opens the "RawGraph" camera, and it serves the
frames RawGraph publishes through the shared mapping `Global\RawGraphVirtualCamera1`
(protocol: `crates/rawgraph-vcam-proto`). On other platforms the crate is empty.

## What it implements

Follows Microsoft's sample (microsoft/Windows-Camera, `Samples/VirtualCamera/VirtualCameraMediaSource`,
MIT): `SimpleMediaSource.cpp`, `SimpleMediaStream.cpp`, `VirtualCameraMediaSourceActivate.cpp`, `dllmain.cpp`.

| Object | Interfaces | Module |
|---|---|---|
| class factory | `IClassFactory` (CLSID `{6E0B6B3A-8F3C-4C59-9D7B-52A4C0F3B7E1}`) | `activate.rs` |
| activate | `IMFActivate` (+ `IMFAttributes` forwarded to an inner store); `ActivateObject` creates the source | `activate.rs` |
| media source | `IMFMediaSourceEx` (-> `IMFMediaSource`, `IMFMediaEventGenerator`), `IMFGetService`, `IKsControl`, `IMFSampleAllocatorControl` | `source.rs` |
| stream | `IMFMediaStream2` (-> `IMFMediaStream`, `IMFMediaEventGenerator`) | `stream.rs` |
| exports | `DllGetClassObject`, `DllCanUnloadNow`, `DllRegisterServer`, `DllUnregisterServer` | `dll.rs` |

Attributes as in the sample: live source, stream category `PINNAME_VIDEO_CAPTURE`, stream id 0,
`MF_DEVICESTREAM_FRAMESERVER_SHARED = 1`, frame source type Color, Legacy (<= 30 fps) and
HighFrameRate (>= 60 fps) sensor profiles in `MF_DEVICEMFT_SENSORPROFILE_COLLECTION`, allocator
provided by the Frame Server (`SetDefaultAllocator`), samples delivered as `MEMediaSample` events with
`MFSampleExtension_Token`, `IKsControl` answers `ERROR_SET_NOT_FOUND` (no custom controls).
Media types: every mode of `proto::MODES` as NV12 then RGB32, first = 1920x1080@30 NV12, progressive,
positive `MF_MT_DEFAULT_STRIDE`, `MF_MT_SAMPLE_SIZE`, NV12 tagged BT.709 / 16-235.

Deviations from the sample: sample requests are **paced** at the negotiated frame rate by a worker
thread (the sample answers immediately); no `MF_VIRTUALCAMERA_PROVIDE_ASSOCIATED_CAMERA_SOURCES` and no
camera-wrapping kinds (RawGraph is a synthetic camera); no `AppInfo` package family name (not a packaged app).

## Behaviour

* `Start` (client picked a type): creates/opens the mapping with the DACL
  `D:P(A;;GA;;;SY)(A;;GA;;;LS)(A;;GA;;;NS)(A;;GA;;;BA)(A;;GRGW;;;IU)` (`IU` = every interactively logged-on user of the
  machine, not only the one running RawGraph; no AppContainer entry), writes magic/version if needed and
  `set_request(width, height, fps, format)`. If the mapping cannot be created the camera still opens and serves the
  grey frame (error via `OutputDebugStringW`, creation retried every second).
* Every answered sample request writes the consumer heartbeat. Pixels: a fresh complete frame that matches
  the requested size/format; else the last good frame (repeat); else, if the producer heartbeat is older than
  `PRODUCER_TIMEOUT_MS` (or never written), a dark grey frame. Logic in `frames.rs` (portable, unit tested).
* `Stop` / deselect / `Shutdown`: `set_request(None)`, mapping closed, worker joined. A stream released by the Frame Server
  without `Shutdown` runs the same path in `Drop`. The pacer thread counts as a live object (`DllCanUnloadNow`); workers of
  a replaced media type are joined after the state lock is released.
* Two source instances (FrameServerMonitor + FrameServer) share the mapping: a stopping instance clears the request, so a
  streaming one re-announces its request with every sample if the mapping no longer shows it.
* Sample buffers: 2D buffers are written row by row with the signed pitch (bottom-up RGB32 from the allocator works);
  plain buffers are tightly packed.
* Sensor profiles are created like the sample: `MFCreateSensorProfile(type, 0, null)` + `AddProfileFilter(0, filter)`.
* Every COM entry and export catches panics and returns `E_FAIL`; locks ignore poisoning.
* Production always uses `Global\RawGraphVirtualCamera1`. Only `cfg(test)` can redirect to a private
  `Local\` name (thread-local hook in `shm.rs`).

## Build

```
cargo build --release -p rawgraph-vcam-source        # target\release\rawgraph_vcam_source.dll
```
`packaging\package.ps1` builds it with the static CRT (so the service needs no VC runtime), checks the
imports and exports with dumpbin and copies it next to `RawGraph.exe`.
`mfsensorgroup.dll` exists on Windows 10 as well; only `MFCreateVirtualCamera` is missing there, so the camera needs
Windows 11 (build 22000). RawGraph itself never loads the DLL.

## Register / unregister (administrator, once)

```
regsvr32 "C:\path\to\rawgraph_vcam_source.dll"
regsvr32 /u "C:\path\to\rawgraph_vcam_source.dll"
```
This writes `HKLM\Software\Classes\CLSID\{6E0B6B3A-8F3C-4C59-9D7B-52A4C0F3B7E1}\InProcServer32`
(default = DLL path, `ThreadingModel` = `Both`). The DLL must stay at that path and be readable by
LocalService and SYSTEM (not in a user profile with restricted ACLs, e.g. put it under `C:\Program Files`).
Moving the file means registering again. The camera itself is created by RawGraph with
`MFCreateVirtualCamera(... Session, CurrentUser, "RawGraph", CLSID)`; without that call nothing shows up
in the camera list, registering alone is invisible.

## Debugging

* The DLL runs in `svchost` (service **Windows Camera Frame Server**, `FrameServer`; creation in
  `FrameServerMonitor`), session 0, account LocalService. It cannot see the user's files or session.
* A changed DLL is only picked up after both services released it: close every app using the camera,
  `net stop FrameServer` / `net stop FrameServerMonitor` (admin), copy, start again; if the file is locked
  stop RawGraph's camera (`IMFVirtualCamera::Shutdown`) first.
* Check the mapping from an elevated PowerShell/Process Explorer: handle `\BaseNamedObjects\RawGraphVirtualCamera1`
  inside the `FrameServer` svchost.
* Event Viewer: `Applications and Services Logs > Microsoft > Windows > MediaFoundation-Performance` /
  `Kernel-PnP`; Frame Server failures show as the camera opening with a black frame or `0xC00D...` errors in
  the client. No logging is built in (a service must not write files by itself); to trace, add
  `OutputDebugStringW` calls and watch with DebugView (Capture Global Win32).
* `DllRegisterServer` errors are returned as HRESULT to `regsvr32` ("0x80070005" = not elevated).

## Tests (no registration, no HKLM, no MFCreateVirtualCamera)

`cargo test -p rawgraph-vcam-source`: pure logic on every OS (`modes`, `frames`); on Windows the COM
objects end to end through the class factory in-process (`com_tests.rs`), the registry code against a scratch
key in HKCU (not the CLSID location), the mapping with its SDDL, and `tests/dll_exports.rs`, which loads the
built DLL (after `cargo build -p rawgraph-vcam-source`) with `LoadLibrary` and walks factory -> activate -> source.

Cannot be checked without registration and the real Frame Server: that `MFCreateVirtualCamera` accepts the
source, that the Frame Server's allocator/D3D manager and descriptor negotiation work with these attributes
(sensor profiles, `FRAMESERVER_SHARED`), that LocalService can create the `Global\` mapping with this DACL and the
interactive user can open it, real clients (Teams, Zoom, OBS, Chrome) and the pacing under their request patterns.
