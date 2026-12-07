//! In-process ONNX model support shared by the model-backed nodes (today Depth Map).
//!
//! * [`ModelSpec`] pins a model: URL (a fixed revision), size and SHA-256. Another model is added by
//!   writing another `ModelSpec` and its own pre/post-processing; nothing here knows about depth.
//! * The file is downloaded on first use into [`model_dir`] (the application's data directory),
//!   verified by size and SHA-256, and only then moved to its final name. The progress is published
//!   through [`model_status`] (the application shows it in its status bar); nothing is fetched
//!   silently and a failed or blocked download is a clear error, never a hang.
//! * One loaded session is kept and reused ([`with_session`]); loading another model replaces it.
//!   A running inference is terminated through ONNX Runtime's run options when the [`CancelToken`]
//!   fires ([`CancelGuard`]).
//!
//! ONNX Runtime itself is linked statically by the `ort` crate (its build script fetches a prebuilt,
//! hash-checked library), so no DLL has to be installed next to the executable.

use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

#[cfg(feature = "depth-model")]
mod runtime;
#[cfg(feature = "depth-model")]
pub use runtime::{ensure_model, with_session, unload_models, CancelGuard};

/// Without the `depth-model` feature there is no ONNX Runtime and nothing is ever loaded.
#[cfg(not(feature = "depth-model"))]
pub fn unload_models() {}

/// Error text of the model-backed nodes in a build without the `depth-model` feature.
#[cfg(not(feature = "depth-model"))]
pub(crate) const UNAVAILABLE: &str = "Depth model not available in this build";

/// One pinned ONNX model file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ModelSpec {
    /// Stable identifier (also the cache key of the loaded session).
    pub id: &'static str,
    /// Name shown to the user.
    pub name: &'static str,
    pub license: &'static str,
    /// Download URL; must point at a fixed revision so the hash below stays valid.
    pub url: &'static str,
    /// File name inside [`model_dir`].
    pub file_name: &'static str,
    /// Exact size in bytes.
    pub size: u64,
    /// Lower-case hex SHA-256 of the file.
    pub sha256: &'static str,
}

/// Depth Anything V2 Small (Apache-2.0), ONNX export of the pinned `onnx-community` revision.
pub const DEPTH_ANYTHING_V2_SMALL: ModelSpec = ModelSpec {
    id: "depth-anything-v2-small",
    name: "Depth Anything V2 Small",
    license: "Apache-2.0",
    url: "https://huggingface.co/onnx-community/depth-anything-v2-small/resolve/4472b7362082ad9968fee890ca0f1e5aca36b93d/onnx/model.onnx",
    file_name: "depth-anything-v2-small-4472b73.onnx",
    size: 99_060_839,
    sha256: "afb6a5c28f3b6bf1618c6e43f02073ef9dfdc70e937502d51603e57b0a1df10c",
};

/// MoGe-2 ViT-B normal model, pinned official ONNX export (MIT).
pub const MOGE_2_VITB_NORMAL: ModelSpec = ModelSpec {
    id: "moge-2-vitb-normal",
    name: "MoGe-2 ViT-B Normal",
    license: "MIT",
    url: "https://huggingface.co/Ruicheng/moge-2-vitb-normal-onnx/resolve/2d247a122ada42ce700fe59273cd62e076da1f32/model.onnx",
    file_name: "moge-2-vitb-normal-2d247a1.onnx",
    size: 419_411_850,
    sha256: "bbf14e07a30f11e69d36ab861590123f5598ababcbc8946a063eb4a966f35a21",
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelError {
    Cancelled,
    Failed(String),
}

impl std::fmt::Display for ModelError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ModelError::Cancelled => f.write_str("cancelled"),
            ModelError::Failed(m) => f.write_str(m),
        }
    }
}

#[cfg_attr(not(feature = "depth-model"), allow(dead_code))]
pub(crate) fn fail(msg: impl Into<String>) -> ModelError {
    ModelError::Failed(msg.into())
}

/// What the model machinery is doing right now; shown in the status bar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelStatus {
    Idle,
    Downloading { name: &'static str, done: u64, total: u64 },
    Verifying { name: &'static str },
    Loading { name: &'static str },
    Ready { name: &'static str },
    Failed { name: &'static str, message: String },
}

impl ModelStatus {
    /// Something is in progress (the status bar should keep refreshing).
    pub fn is_busy(&self) -> bool {
        matches!(self, ModelStatus::Downloading { .. } | ModelStatus::Verifying { .. } | ModelStatus::Loading { .. })
    }
}

impl std::fmt::Display for ModelStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        const MB: f64 = 1_048_576.0;
        match self {
            ModelStatus::Idle => Ok(()),
            ModelStatus::Downloading { name, done, total } => {
                let pct = if *total > 0 { format!(" ({:.0}%)", (*done as f64 / *total as f64 * 100.0).min(100.0)) } else { String::new() };
                write!(f, "Downloading model {name}: {:.1} / {:.1} MB{pct}", *done as f64 / MB, *total as f64 / MB)
            }
            ModelStatus::Verifying { name } => write!(f, "Verifying model {name}"),
            ModelStatus::Loading { name } => write!(f, "Loading model {name}"),
            ModelStatus::Ready { name } => write!(f, "Model {name} ready"),
            ModelStatus::Failed { name, message } => write!(f, "Model {name} failed: {message}"),
        }
    }
}

static STATUS: Mutex<ModelStatus> = Mutex::new(ModelStatus::Idle);
static NOTIFY: OnceLock<Box<dyn Fn() + Send + Sync>> = OnceLock::new();

/// The current model status.
pub fn model_status() -> ModelStatus {
    STATUS.lock().unwrap_or_else(|p| p.into_inner()).clone()
}

/// Registers a callback run whenever the status changes (the application requests a repaint). Only
/// the first registration takes effect.
pub fn set_status_notifier(f: impl Fn() + Send + Sync + 'static) {
    let _ = NOTIFY.set(Box::new(f));
}

#[cfg_attr(not(feature = "depth-model"), allow(dead_code))]
fn set_status(status: ModelStatus) {
    *STATUS.lock().unwrap_or_else(|p| p.into_inner()) = status;
    if let Some(n) = NOTIFY.get() {
        n();
    }
}

static MODEL_DIR: Mutex<Option<PathBuf>> = Mutex::new(None);

/// Sets the folder that holds downloaded models (the application passes its data directory).
pub fn set_model_dir(dir: impl Into<PathBuf>) {
    *MODEL_DIR.lock().unwrap_or_else(|p| p.into_inner()) = Some(dir.into());
}

/// `RAWGRAPH_MODEL_DIR` if set, else the folder given to [`set_model_dir`], else
/// `%LOCALAPPDATA%\rawgraph\models` (`$XDG_DATA_HOME`/`~/.local/share` on other systems).
pub fn model_dir() -> PathBuf {
    let nonempty = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    if let Some(dir) = nonempty("RAWGRAPH_MODEL_DIR") {
        return dir;
    }
    if let Some(dir) = MODEL_DIR.lock().unwrap_or_else(|p| p.into_inner()).clone() {
        return dir;
    }
    let base = nonempty("LOCALAPPDATA")
        .or_else(|| nonempty("XDG_DATA_HOME"))
        .or_else(|| nonempty("HOME").map(|h| h.join(".local").join("share")))
        .unwrap_or_else(std::env::temp_dir);
    base.join("rawgraph").join("models")
}

/// Path of `spec` inside [`model_dir`].
pub fn model_path(spec: &ModelSpec) -> PathBuf {
    model_dir().join(spec.file_name)
}
