//! `--bench-gallery <folder>`: how fast the gallery fills, without a window. Port of the egui app's
//! `gallery_benchmark` test, run against a real folder: per image the thumbnail decode with the
//! disk cache empty (decode, JPEG encode, write), the same with the cache full (read, JPEG
//! decode), and the render of the edited tile (Source -> Exposure at thumbnail size, CPU).
//! Prints a table (stdout) and, with `--bench-out`, the per-image CSV.

use std::fmt::Write as _;
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use rawgraph_core::{ImageId, Mode, NodeKind};
use rawgraph_project::{Project, ThumbCache};

use super::first_frame::{csv_field, median, percentile, sorted};
use crate::provider::Provider;
use crate::thumbs;

/// Timings in ms of one measured stage, one value per image.
pub struct Stage {
    pub label: &'static str,
    pub ms: Vec<f32>,
}

/// Wall-clock time of the whole stage and the number of images, for the throughput column.
pub struct Timed {
    pub stage: Stage,
    pub wall_ms: f32,
}

/// Fixed-width table: images, median, p95 and total per stage, plus images per second.
pub fn table(stages: &[Timed]) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "{:<44} {:>5} {:>9} {:>9} {:>10} {:>9}", "stage", "n", "median ms", "p95 ms", "wall ms", "images/s");
    for t in stages {
        let v = sorted(t.stage.ms.clone());
        let rate = if t.wall_ms > 0.0 { v.len() as f32 * 1000.0 / t.wall_ms } else { f32::NAN };
        let _ = writeln!(out, "{:<44} {:>5} {:>9.1} {:>9.1} {:>10.0} {:>9.1}", t.stage.label, v.len(), median(&v), percentile(&v, 95.0), t.wall_ms, rate);
    }
    out
}

/// One CSV row per image: file name, then one column per stage (empty where an image has none).
pub fn csv(files: &[String], stages: &[Timed]) -> String {
    let mut out = String::from("file");
    for t in stages {
        let _ = write!(out, ",{}", csv_field(&format!("{}_ms", t.stage.label.replace(' ', "_"))));
    }
    out.push('\n');
    for (i, file) in files.iter().enumerate() {
        out.push_str(&csv_field(file));
        for t in stages {
            match t.stage.ms.get(i) {
                Some(v) => {
                    let _ = write!(out, ",{v:.2}");
                }
                None => out.push(','),
            }
        }
        out.push('\n');
    }
    out
}

fn ms_since(t: Instant) -> f32 {
    t.elapsed().as_secs_f32() * 1000.0
}

/// Runs the benchmark; the exit code (0 ok, 1 nothing to measure, 2 setup, 5 CSV not written).
pub fn run(folder: &Path, out: Option<&Path>) -> i32 {
    let mut project = Project::new();
    project.scan_folder(folder, true, &rawgraph_io::is_supported, &|_| None);
    let images: Vec<(ImageId, std::path::PathBuf)> = project.images().iter().map(|e| (e.id, e.path.clone())).collect();
    if images.is_empty() {
        eprintln!("BENCH failed: no images found in {}", folder.display());
        return 2;
    }
    let dir = std::env::temp_dir().join(format!("rawgraph-gallery-bench-{}", std::process::id()));
    let cache = match ThumbCache::new(&dir, thumbs::CACHE_BUDGET) {
        Ok(c) => Arc::new(c),
        Err(e) => {
            eprintln!("BENCH failed: thumbnail cache {}: {e}", dir.display());
            return 2;
        }
    };
    eprintln!("BENCH gallery: {} images in {}, {} worker threads, tile {} px", images.len(), folder.display(), thumbs::worker_count(), thumbs::SIZE);
    let decode = |path: &Path| rawgraph_io::load_thumbnail_in(path, thumbs::SIZE, thumbs::THUMB_SPACE).map_err(|e| e.to_string());
    let (mut cold, mut warm, mut failed) = (Vec::new(), Vec::new(), 0usize);
    let start = Instant::now();
    for (i, (_, path)) in images.iter().enumerate() {
        let hash = format!("{:x}", i + 1);
        let t = Instant::now();
        match thumbs::fetch(Some(cache.as_ref()), &hash, || decode(path)) {
            Ok(_) => cold.push(ms_since(t)),
            Err(e) => {
                failed += 1;
                eprintln!("BENCH {}: {e}", path.display());
            }
        }
    }
    let cold_wall = ms_since(start);
    let start = Instant::now();
    for (i, (_, path)) in images.iter().enumerate() {
        let hash = format!("{:x}", i + 1);
        let t = Instant::now();
        if thumbs::fetch(Some(cache.as_ref()), &hash, || decode(path)).is_ok() {
            warm.push(ms_since(t));
        }
    }
    let warm_wall = ms_since(start);
    let (edited, edited_wall) = edited_pass(&mut project, &images);
    let stages = [
        Timed { stage: Stage { label: "thumbnail, cache empty (decode+store)", ms: cold }, wall_ms: cold_wall },
        Timed { stage: Stage { label: "thumbnail, cache full (read)", ms: warm }, wall_ms: warm_wall },
        Timed { stage: Stage { label: "edited tile (Source -> Exposure, CPU)", ms: edited }, wall_ms: edited_wall },
    ];
    print!("{}", table(&stages));
    let _ = std::fs::remove_dir_all(&dir);
    let mut code = 0;
    if failed > 0 {
        eprintln!("BENCH {failed} image(s) could not be decoded (left out of the statistics)");
    }
    if let Some(out) = out {
        let files: Vec<String> = images.iter().map(|(_, p)| p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()).collect();
        match std::fs::write(out, csv(&files, &stages)) {
            Ok(()) => eprintln!("BENCH wrote {}", out.display()),
            Err(e) => {
                eprintln!("BENCH cannot write {}: {e}", out.display());
                code = 5;
            }
        }
    }
    code
}

/// Renders every image through Source -> Exposure at thumbnail size, one at a time (the per-image
/// time) and returns the times and the wall-clock time of the pass.
fn edited_pass(project: &mut Project, images: &[(ImageId, std::path::PathBuf)]) -> (Vec<f32>, f32) {
    let provider = Arc::new(Provider::default());
    provider.set_images(project.images());
    let ids = project.graph.children(None);
    let Some(source) = ids.first().copied() else { return (Vec::new(), 0.0) };
    let exposure = project.graph.add_node(NodeKind::Exposure, [260.0, 0.0]);
    if project.graph.connect(source, exposure, 0).is_err() {
        return (Vec::new(), 0.0);
    }
    let image = ImageId(0);
    if let Some(n) = project.graph.node_mut(exposure) {
        n.mode = Mode::All;
        let _ = n.set_param("ev", image, 0.5);
    }
    let (mut times, start) = (Vec::new(), Instant::now());
    for (id, path) in images {
        let t = Instant::now();
        let mut ok = false;
        thumbs::render_graph_thumbs(&project.graph, exposure, &[*id], provider.clone(), &|| false, &mut |_, r| match r {
            Ok(_) => ok = true,
            Err(e) => eprintln!("BENCH {}: {e}", path.display()),
        });
        if ok {
            times.push(ms_since(t));
        }
    }
    (times, ms_since(start))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stage(label: &'static str, ms: &[f32], wall: f32) -> Timed {
        Timed { stage: Stage { label, ms: ms.to_vec() }, wall_ms: wall }
    }

    #[test]
    fn the_table_has_a_row_per_stage_with_median_p95_and_rate() {
        let t = table(&[stage("a", &[10.0, 30.0, 20.0, 40.0], 100.0), stage("empty", &[], 0.0)]);
        let lines: Vec<&str> = t.lines().collect();
        assert_eq!(lines.len(), 3, "{t}");
        assert!(lines[0].starts_with("stage"));
        assert!(lines[1].contains("25.0") && lines[1].contains("40.0"), "median 25, p95 40, 40 images/s: {t}");
        assert!(lines[2].contains("NaN"), "no samples: {t}");
    }

    #[test]
    fn the_csv_has_one_row_per_image_and_escapes_names() {
        let stages = [stage("cold start", &[1.0, 2.0], 3.0), stage("warm", &[0.5], 0.5)];
        let c = csv(&["a,b.arw".to_owned(), "c.arw".to_owned()], &stages);
        let lines: Vec<&str> = c.lines().collect();
        assert_eq!(lines[0], "file,cold_start_ms,warm_ms");
        assert_eq!(lines[1], "\"a,b.arw\",1.00,0.50");
        assert_eq!(lines[2], "c.arw,2.00,", "an image without a value leaves the column empty");
    }

    #[test]
    fn an_empty_folder_is_a_setup_error() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(run(dir.path(), None), 2);
    }
}
