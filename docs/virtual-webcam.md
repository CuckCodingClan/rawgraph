# Virtual Webcam

The **Virtual Webcam** node publishes the result of a graph as a Windows camera named "RawGraph", for example a Live Capture
source graded through the graph, selectable in Teams, Zoom, OBS and browsers. Two halves talk through a named shared memory
(`Global\RawGraphVirtualCamera1`, layout in `crates/rawgraph-vcam-proto`):

- the media source DLL (`rawgraph_vcam_source.dll`, crate `rawgraph-vcam-source`), loaded by the Windows Frame Server, which
  creates the mapping when a client app opens the camera and asks for frames;
- the publisher in RawGraph (crate `rawgraph-vcam`), which creates the session camera, renders frames and writes them.

## Node

Add a Virtual Webcam node (Input/Output) behind the picture you want to publish and select it.

1. **Install camera driver** (only shown while the DLL is not registered): runs `regsvr32 /s rawgraph_vcam_source.dll`
   elevated; Windows asks you to confirm. The DLL must sit next to the RawGraph executable. RawGraph never elevates silently.
2. **Start** creates the camera (`MFCreateVirtualCamera`, session lifetime, current user: no admin rights needed). **Stop**
   removes it. It also ends on project switch, node removal and app exit.
3. In the video app, choose the camera "RawGraph".

Settings: **Fit** (whole picture with black bars, or Fill that crops the overhang) and **Mirror** (left-right flip).

How it works: while started, a thread writes a producer heartbeat once a second and opens the mapping when it appears (it
appears only when a client app opens the camera). While a client streams, frames are rendered from a snapshot of the graph
(the node's input with the viewer's ACES display transform), scaled, converted to NV12 (BT.709, limited range) or BGRA as
requested, and written at the requested rate. No client means no rendering. If no new picture exists nothing is written and the
camera repeats the last frame; without a producer heartbeat for 2 s the camera shows a dark frame. The render runs on the
publisher thread, never on the UI thread; only the newest state is rendered.

Limits: Windows 11 (build 22000+; `mfsensorgroup.dll` is loaded dynamically, older systems get a message instead of a crash),
one camera per session, SDR, at most 1920 x 1080, sizes 1920x1080@30, 1280x720@30/60, 640x360@30. The picture is the
evaluator's preview-size image of the node (a photo is not rendered at full resolution). The monitor's colour profile is not
applied. macOS and Linux: Start reports "Virtual Webcam is only implemented on Windows 11".

Status texts: Stopped, Starting the camera, Waiting for an app, Streaming WxH @ fps (plus frames/s actually sent), or an
error such as "RawGraph camera driver not installed".
