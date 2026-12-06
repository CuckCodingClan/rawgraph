//! RawGraph virtual camera: Media Foundation media source.
//!
//! An in-proc COM DLL (`rawgraph_vcam_source.dll`) that the Windows Frame Server loads when an
//! app opens the "RawGraph" camera (created by `MFCreateVirtualCamera` in RawGraph). It owns the
//! named file mapping of `rawgraph-vcam-proto`, announces what the client asked for and serves
//! the frames RawGraph publishes there. Structure and attributes follow Microsoft's sample
//! (microsoft/Windows-Camera, Samples/VirtualCamera/VirtualCameraMediaSource, MIT).
//!
//! `modes` and `frames` are platform independent; everything else is Windows only.

#![allow(linker_messages)] // standard COM export names trigger LNK4104 (harmless)

pub mod frames;
pub mod modes;

#[cfg(windows)]
mod activate;
#[cfg(windows)]
mod dll;
#[cfg(windows)]
mod shm;
#[cfg(windows)]
mod source;
#[cfg(windows)]
mod stream;
#[cfg(windows)]
mod util;

#[cfg(all(windows, test))]
mod com_tests;
