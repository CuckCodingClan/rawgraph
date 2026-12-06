# Virtual Webcam

The **Virtual Webcam** node publishes the result of a graph as a Windows camera named "RawGraph", for example a Live Capture
source graded through the graph, selectable in Teams, Zoom, OBS and browsers. Two halves talk through a named shared memory
(`Global\RawGraphVirtualCamera1`, layout in `crates/rawgraph-vcam-proto`):

- the media source DLL (`rawgraph_vcam_source.dll`, crate `rawgraph-vcam-source`), loaded by the Windows Frame Server, which
  creates the mapping when a client app opens the camera and asks for frames;
- the publisher in RawGraph (crate `rawgraph-vcam`), which creates the session camera, renders frames and writes them.

## Node

Add a Virtual Webcam node (Input/Output) behind the picture you want to publish and select it.

1. **Install camera driver** (shown while no driver is registered; **Update camera driver** when the registered one is not the
   current copy; **Uninstall camera driver** when one is registered). Install is one elevated step that Windows asks you to
   confirm (RawGraph never elevates silently): it copies `rawgraph_vcam_source.dll` (which must sit next to the RawGraph
   executable) to `%ProgramFiles%\RawGraph\VirtualCamera\` under a versioned name
   `rawgraph_vcam_source-<version>-<hash of the file>.dll` and registers that copy with `regsvr32`. The Frame Server (a
   service) loads the DLL, so it must not stay in a user-writable folder; it also keeps the registered DLL loaded for minutes
   after the last app closed, so an update never overwrites it: the new file gets a new name, and older `rawgraph_vcam_source*.dll`
   files are deleted afterwards (best effort; one that is still loaded is removed by a later install or uninstall). The step is
   `%SystemRoot%\System32\cmd.exe /c` with the full paths of `regsvr32.exe` and the DLLs, all quoted (no bare program names);
   RawGraph waits for its exit code and shows a failure. Uninstall deletes the registry key with `reg.exe` (no DLL is loaded
   as administrator), then deletes every `rawgraph_vcam_source*.dll` in that folder (best effort) and the empty folders. The
   driver counts as installed only when `InProcServer32` points at the versioned copy of the shipped DLL and the file exists;
   any other registration (an older build, the unversioned name, next to the executable) is shown as outdated and keeps
   working until updated.
2. **Start** creates the camera (`MFCreateVirtualCamera`, session lifetime, current user: no admin rights needed). **Stop**
   removes it (`Remove`, then `Shutdown`). It also ends on project switch, node removal and app exit. Only one RawGraph process
   publishes (a named mutex `Local\RawGraphVirtualCameraProducer`); a second one reports that another RawGraph window already
   publishes the camera.
3. In the video app, choose the camera "RawGraph".

Settings: **Fit** (whole picture with black bars, or Fill that crops the overhang) and **Mirror** (left-right flip).

How it works: while started, a thread opens the mapping when it appears and a separate small thread writes the producer heartbeat
(every 250 ms, independent of rendering, so a slow render never turns the picture dark mid-stream). The mapping
appears only when a client app opens the camera. While a client streams, frames are rendered from a snapshot of the graph
(the node's input with the viewer's ACES display transform), scaled, converted to NV12 (BT.709, limited range) or BGRA as
requested, and written at the requested rate. No client means no rendering. If no new picture exists nothing is written and the
camera repeats the last frame; without a producer heartbeat for 2 s the camera shows a dark frame. The render runs on the
publisher thread, never on the UI thread; only the newest state is rendered. A render that fails is not repeated for every camera
frame: the failed snapshot waits until the graph or the live picture changes. Stop cancels a render that is running, so the camera
is removed at once. The UI pushes the graph every tick but the engine query for the shown image only reruns when the graph or the
selection changes (and once a second).

Limits: Windows 11 (build 22000+). `mfsensorgroup.dll` also exists on Windows 10; only `MFCreateVirtualCamera` is missing there. It
is looked up dynamically in System32, so older systems get the message "Virtual Webcam needs Windows 11 (build 22000)" instead of a crash;
one camera per session, SDR, at most 1920 x 1080, sizes 1920x1080@30, 1280x720@30/60, 640x360@30. The picture is the
evaluator's preview-size image of the node (a photo is not rendered at full resolution). The monitor's colour profile is not
applied. macOS and Linux: Start reports "Virtual Webcam is only implemented on Windows 11".

Status texts: Stopped, Starting the camera, Waiting for an app, Streaming WxH @ fps (plus frames/s actually sent), or an
error such as "RawGraph camera driver not installed". Media Foundation and COM are started once per camera and shut down again when
it ends.

The saved graph format is unchanged (no version bump for the `VirtualWebcam` kind; older builds cannot open graphs containing it).
