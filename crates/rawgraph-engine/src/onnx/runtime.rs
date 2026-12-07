//! ONNX Runtime backed part of [`crate::onnx`] (only built with the `depth-model` feature).

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, TryLockError};
use std::time::{Duration, Instant};

use ort::session::{RunOptions, Session};
use sha2::{Digest, Sha256};

use super::{fail, model_path, set_status, ModelError, ModelSpec, ModelStatus};
use crate::CancelToken;

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Streams `path` through SHA-256. `Ok(None)` when it does not exist.
fn hash_file(path: &Path, cancel: &CancelToken) -> Result<Option<(u64, String)>, ModelError> {
    let mut file = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(fail(format!("cannot read {}: {e}", path.display()))),
    };
    let mut hasher = Sha256::new();
    let mut buf = vec![0_u8; 1 << 20];
    let mut total = 0_u64;
    loop {
        if cancel.is_cancelled() {
            return Err(ModelError::Cancelled);
        }
        let n = file.read(&mut buf).map_err(|e| fail(format!("cannot read {}: {e}", path.display())))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    Ok(Some((total, hex(&hasher.finalize()))))
}

/// Makes sure the verified model file exists in [`model_dir`], downloading it when it is missing or
/// does not match. Returns its path.
pub fn ensure_model(spec: &ModelSpec, cancel: &CancelToken) -> Result<PathBuf, ModelError> {
    let result = ensure_model_inner(spec, cancel);
    match &result {
        Err(ModelError::Failed(m)) => set_status(ModelStatus::Failed { name: spec.name, message: m.clone() }),
        Err(ModelError::Cancelled) => set_status(ModelStatus::Idle),
        Ok(_) => {}
    }
    result
}

fn ensure_model_inner(spec: &ModelSpec, cancel: &CancelToken) -> Result<PathBuf, ModelError> {
    let path = model_path(spec);
    set_status(ModelStatus::Verifying { name: spec.name });
    if let Some((size, digest)) = hash_file(&path, cancel)? {
        if size == spec.size && digest == spec.sha256 {
            return Ok(path);
        }
        // A damaged, truncated or foreign file is never used; it is replaced by a fresh download.
    }
    download(spec, &path, cancel)?;
    Ok(path)
}

fn download(spec: &ModelSpec, dest: &Path, cancel: &CancelToken) -> Result<(), ModelError> {
    let dir = dest.parent().ok_or_else(|| fail("invalid model folder"))?;
    let hint = format!("Download {} (about {:.0} MB) manually from {} and save it as {} (SHA-256 {}).", spec.name, spec.size as f64 / 1_048_576.0, spec.url, dest.display(), spec.sha256);
    std::fs::create_dir_all(dir).map_err(|e| fail(format!("cannot create the model folder {}: {e}. {hint}", dir.display())))?;
    let part = dest.with_extension("onnx.part");
    let result = download_to(spec, &part, cancel, &hint);
    if result.is_err() {
        // Only our own partial file, never the verified model.
        let _ = std::fs::remove_file(&part);
    }
    result?;
    std::fs::rename(&part, dest).map_err(|e| fail(format!("cannot save the model to {}: {e}", dest.display())))
}

fn download_to(spec: &ModelSpec, part: &Path, cancel: &CancelToken, hint: &str) -> Result<(), ModelError> {
    let name = spec.name;
    set_status(ModelStatus::Downloading { name, done: 0, total: spec.size });
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(20)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        .timeout_recv_body(Some(Duration::from_secs(60)))
        .build()
        .into();
    let response = agent.get(spec.url).call().map_err(|e| fail(format!("Model: cannot download the model {name} from {}: {e}. {hint}", spec.url)))?;
    if let Some(len) = response.body().content_length() {
        if len != spec.size {
            return Err(fail(format!("Model: the server announced {len} bytes for the model {name}, expected {}. {hint}", spec.size)));
        }
    }
    let mut reader = response.into_body().into_reader();
    let mut file = std::fs::File::create(part).map_err(|e| fail(format!("cannot write {}: {e}", part.display())))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0_u8; 1 << 18];
    let mut done = 0_u64;
    let mut last = Instant::now();
    loop {
        if cancel.is_cancelled() {
            return Err(ModelError::Cancelled);
        }
        let n = reader.read(&mut buf).map_err(|e| fail(format!("Model: the download of the model {name} failed after {done} bytes: {e}. {hint}")))?;
        if n == 0 {
            break;
        }
        done += n as u64;
        if done > spec.size {
            return Err(fail(format!("Model: the download of the model {name} is larger than the expected {} bytes. {hint}", spec.size)));
        }
        hasher.update(&buf[..n]);
        file.write_all(&buf[..n]).map_err(|e| fail(format!("cannot write {}: {e}", part.display())))?;
        if last.elapsed() >= Duration::from_millis(100) {
            last = Instant::now();
            set_status(ModelStatus::Downloading { name, done, total: spec.size });
        }
    }
    file.flush().map_err(|e| fail(format!("cannot write {}: {e}", part.display())))?;
    drop(file);
    set_status(ModelStatus::Verifying { name });
    let digest = hex(&hasher.finalize());
    if done != spec.size || digest != spec.sha256 {
        return Err(fail(format!(
            "Model: the downloaded model {name} failed verification (got {done} bytes, SHA-256 {digest}; expected {} bytes, {}). It was discarded. {hint}",
            spec.size, spec.sha256
        )));
    }
    Ok(())
}

struct Loaded {
    id: &'static str,
    session: Session,
}

static SESSION: Mutex<Option<Loaded>> = Mutex::new(None);
static ENVIRONMENT: OnceLock<Result<ort::environment::Environment, String>> = OnceLock::new();

fn environment() -> Result<&'static ort::environment::Environment, ModelError> {
    ENVIRONMENT
        .get_or_init(|| ort::init().with_name("rawgraph").with_telemetry(false).build().map_err(|e| e.to_string()))
        .as_ref()
        .map_err(|e| fail(format!("Model: cannot start ONNX Runtime: {e}")))
}

/// Locks the session slot; gives up with `Cancelled` while waiting for another request.
fn lock_session(cancel: &CancelToken) -> Result<MutexGuard<'static, Option<Loaded>>, ModelError> {
    loop {
        match SESSION.try_lock() {
            Ok(g) => return Ok(g),
            Err(TryLockError::Poisoned(p)) => return Ok(p.into_inner()),
            Err(TryLockError::WouldBlock) => {
                if cancel.is_cancelled() {
                    return Err(ModelError::Cancelled);
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }
}

/// Runs `f` with the (loaded once, then reused) session of `spec`, downloading and loading the model
/// first when needed. Requests are serialised: ONNX Runtime already uses every core for one run.
pub fn with_session<R>(spec: &ModelSpec, cancel: &CancelToken, f: impl FnOnce(&mut Session) -> Result<R, ModelError>) -> Result<R, ModelError> {
    if cancel.is_cancelled() {
        return Err(ModelError::Cancelled);
    }
    let mut slot = lock_session(cancel)?;
    if slot.as_ref().is_none_or(|l| l.id != spec.id) {
        *slot = None; // free the previous model before the next one is loaded
        let path = ensure_model(spec, cancel)?;
        if cancel.is_cancelled() {
            set_status(ModelStatus::Idle);
            return Err(ModelError::Cancelled);
        }
        set_status(ModelStatus::Loading { name: spec.name });
        let loaded = environment().and_then(|env| {
            Session::builder(env)
                .and_then(|mut b| b.commit_from_file(&path))
                .map_err(|e| fail(format!("Model: cannot load the model {} from {}: {e}", spec.name, path.display())))
        });
        match loaded {
            Ok(session) => *slot = Some(Loaded { id: spec.id, session }),
            Err(e) => {
                if let ModelError::Failed(m) = &e {
                    set_status(ModelStatus::Failed { name: spec.name, message: m.clone() });
                }
                return Err(e);
            }
        }
        set_status(ModelStatus::Ready { name: spec.name });
    }
    let Some(loaded) = slot.as_mut() else { return Err(fail("Model: no model loaded")) };
    f(&mut loaded.session)
}

/// Ends the loaded session (frees its memory); the next request loads it again.
pub fn unload_models() {
    if let Ok(mut slot) = SESSION.lock() {
        *slot = None;
    }
}

/// Terminates the inference running with [`CancelGuard::options`] as soon as `cancel` fires.
pub struct CancelGuard {
    options: Arc<RunOptions>,
    done: Arc<AtomicBool>,
    watcher: Option<std::thread::JoinHandle<()>>,
}

impl CancelGuard {
    pub fn new(cancel: &CancelToken) -> Result<Self, ModelError> {
        let options = Arc::new(RunOptions::new().map_err(|e| fail(format!("Model: cannot prepare the inference: {e}")))?);
        let done = Arc::new(AtomicBool::new(false));
        let (o, d, c) = (options.clone(), done.clone(), cancel.clone());
        let watcher = std::thread::spawn(move || {
            while !d.load(Ordering::Acquire) {
                if c.is_cancelled() {
                    let _ = o.terminate();
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        });
        Ok(Self { options, done, watcher: Some(watcher) })
    }

    pub fn options(&self) -> &RunOptions {
        &self.options
    }
}

impl Drop for CancelGuard {
    fn drop(&mut self) {
        self.done.store(true, Ordering::Release);
        if let Some(w) = self.watcher.take() {
            let _ = w.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::onnx::DEPTH_ANYTHING_V2_SMALL;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    /// Serves `body` once per connection over plain HTTP on a free local port.
    fn serve(body: Vec<u8>, connections: usize) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for _ in 0..connections {
                let Ok((mut s, _)) = listener.accept() else { return };
                let mut req = [0_u8; 2048];
                let _ = s.read(&mut req);
                let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                let _ = s.write_all(head.as_bytes());
                let _ = s.write_all(&body);
            }
        });
        format!("http://127.0.0.1:{port}/model.onnx")
    }

    fn leak(s: String) -> &'static str {
        Box::leak(s.into_boxed_str())
    }

    fn spec_for(body: &[u8], url: String, sha: Option<String>, file: &str) -> ModelSpec {
        ModelSpec {
            id: "test",
            name: "Test model",
            license: "none",
            url: leak(url),
            file_name: leak(file.to_owned()),
            size: body.len() as u64,
            sha256: leak(sha.unwrap_or_else(|| hex(&Sha256::digest(body)))),
        }
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rawgraph-onnx-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn download_verifies_then_reuses_the_file() {
        let body: Vec<u8> = (0..300_000_u32).map(|i| (i % 251) as u8).collect();
        let spec = spec_for(&body, serve(body.clone(), 1), None, "ok.onnx");
        let dest = temp_dir("ok").join(spec.file_name);
        download(&spec, &dest, &CancelToken::new()).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), body);
        assert!(!dest.with_extension("onnx.part").exists());
        // A present, matching file is accepted by hashing alone (the server serves only one connection).
        let (size, digest) = hash_file(&dest, &CancelToken::new()).unwrap().unwrap();
        assert_eq!((size, digest.as_str()), (spec.size, spec.sha256));
    }

    #[test]
    fn download_with_wrong_hash_is_discarded_with_a_clear_error() {
        let body = vec![7_u8; 10_000];
        let spec = spec_for(&body, serve(body.clone(), 1), Some("0".repeat(64)), "bad.onnx");
        let dest = temp_dir("bad").join(spec.file_name);
        let err = download(&spec, &dest, &CancelToken::new()).unwrap_err().to_string();
        assert!(err.contains("failed verification") && err.contains(spec.url), "{err}");
        assert!(!dest.exists() && !dest.with_extension("onnx.part").exists());
    }

    #[test]
    fn download_size_mismatch_and_unreachable_server_are_errors() {
        let body = vec![1_u8; 5_000];
        let mut spec = spec_for(&body, serve(body.clone(), 1), None, "size.onnx");
        spec.size += 1;
        let dest = temp_dir("size").join(spec.file_name);
        let err = download(&spec, &dest, &CancelToken::new()).unwrap_err().to_string();
        assert!(err.contains("announced"), "{err}");
        // Nothing listens on port 9 (discard) of loopback in the test environment.
        let spec = spec_for(&body, "http://127.0.0.1:9/model.onnx".to_owned(), None, "none.onnx");
        let err = download(&spec, &temp_dir("none").join(spec.file_name), &CancelToken::new()).unwrap_err().to_string();
        assert!(err.contains("cannot download the model") && err.contains("manually"), "{err}");
    }

    #[test]
    fn cancelled_download_leaves_no_file() {
        let body = vec![3_u8; 20_000];
        let spec = spec_for(&body, serve(body.clone(), 1), None, "cancel.onnx");
        let dest = temp_dir("cancel").join(spec.file_name);
        let cancel = CancelToken::new();
        cancel.cancel();
        assert_eq!(download(&spec, &dest, &cancel), Err(ModelError::Cancelled));
        assert!(!dest.exists() && !dest.with_extension("onnx.part").exists());
    }

    #[test]
    fn status_text_reports_progress() {
        let s = ModelStatus::Downloading { name: "M", done: 52_428_800, total: 104_857_600 };
        assert_eq!(s.to_string(), "Downloading model M: 50.0 / 100.0 MB (50%)");
        assert!(s.is_busy() && !ModelStatus::Ready { name: "M" }.is_busy());
    }

    #[test]
    fn pinned_model_is_the_documented_revision() {
        let m = DEPTH_ANYTHING_V2_SMALL;
        assert!(m.url.contains("4472b7362082ad9968fee890ca0f1e5aca36b93d") && m.url.ends_with("onnx/model.onnx"));
        assert_eq!((m.size, m.sha256.len()), (99_060_839, 64));
    }
}
