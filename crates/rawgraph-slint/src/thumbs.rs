//! Gallery thumbnails: decoded on one background thread from the file's embedded
//! preview (or a small proxy), delivered to the UI as raw RGBA.
//! The egui app's JPEG disk cache is not shared yet (needs a JPEG decoder dependency).

use std::path::PathBuf;

pub const SIZE: u32 = 256;

pub struct Job {
    pub index: usize,
    pub path: PathBuf,
}

/// Runs the jobs in order; `done` gets (index, width, height, rgba) per photo.
/// `stale` is polled before each job so a project switch stops the old queue.
pub fn load(jobs: Vec<Job>, stale: impl Fn() -> bool + Send + 'static, done: impl Fn(usize, u32, u32, Vec<u8>) + Send + 'static) {
    std::thread::Builder::new()
        .name("rawgraph-thumbs".into())
        .spawn(move || {
            for job in jobs {
                if stale() {
                    return;
                }
                if let Ok((w, h, rgba)) = rawgraph_io::load_thumbnail(&job.path, SIZE) {
                    done(job.index, w, h, rgba);
                }
            }
        })
        .expect("spawn thumbnail thread");
}
