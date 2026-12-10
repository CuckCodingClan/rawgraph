//! `--bench-first-frame`: samples, statistics, table and CSV of the "selection to first visible
//! frame" measurement. The driver that selects images and takes the times is `driver.rs`;
//! everything here is plain data and easy to test.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

/// Whether RawGraph's own caches were bypassed for the selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Pass {
    Uncached,
    Cached,
}

/// One selection of one image.
#[derive(Clone, Debug)]
pub struct Sample {
    pub run: u32,
    pub pass: Pass,
    pub index: usize,
    pub file: String,
    /// Upper-case extension ("ARW", "CR3", "DNG", ...).
    pub format: String,
    pub camera: String,
    pub file_bytes: u64,
    /// Decoded proxy at the time the final frame arrived.
    pub proxy: Option<(u32, u32)>,
    /// "GPU" or "CPU".
    pub path: &'static str,
    /// Selection request until the first picture of any kind was shown.
    pub first_ms: f32,
    /// What that first picture was: "proxy cache", "thumbnail", "preview" (the fast first render) or "final frame".
    pub first_source: &'static str,
    /// Selection request until the final graph render was shown.
    pub final_ms: f32,
    /// Worker-side time of the final frame: from the render worker taking the request until the frame
    /// was ready (the fast preview stage included), in ms.
    pub eval_ms: f32,
    /// No final frame arrived (timeout or render error); excluded from the statistics.
    pub failed: bool,
}

/// Label of the statistics group a sample belongs to. Run 1 of the uncached pass is the first
/// look at the folder; later runs find the files in the operating system's file cache.
pub fn pass_label(sample: &Sample) -> &'static str {
    match (sample.pass, sample.run) {
        (Pass::Cached, _) => "cached",
        (Pass::Uncached, 1) => "uncached (first pass)",
        (Pass::Uncached, _) => "uncached (repeat)",
    }
}

/// Nearest-rank percentile of an ascending list; `p` in 0..=100. NaN for an empty list.
pub fn percentile(sorted: &[f32], p: f32) -> f32 {
    if sorted.is_empty() {
        return f32::NAN;
    }
    let rank = ((p / 100.0 * sorted.len() as f32).ceil() as usize).clamp(1, sorted.len());
    sorted[rank - 1]
}

/// Median (mean of the two middle values for an even count). NaN for an empty list.
pub fn median(sorted: &[f32]) -> f32 {
    match sorted.len() {
        0 => f32::NAN,
        n if n % 2 == 1 => sorted[n / 2],
        n => (sorted[n / 2 - 1] + sorted[n / 2]) / 2.0,
    }
}

pub fn sorted(mut v: Vec<f32>) -> Vec<f32> {
    v.sort_by(f32::total_cmp);
    v
}

/// Statistics of one group of samples (a pass label, optionally one camera format).
#[derive(Clone, Debug, PartialEq)]
pub struct Summary {
    pub label: &'static str,
    /// Camera format, or "all".
    pub format: String,
    pub n: usize,
    pub failed: usize,
    pub file_mb_median: f32,
    /// Most common proxy size ("2560x1707"), or "-".
    pub proxy: String,
    /// "GPU", "CPU" or "CPU+GPU".
    pub path: String,
    pub first_median: f32,
    pub first_p95: f32,
    pub final_median: f32,
    pub final_p95: f32,
}

fn summarize_group(label: &'static str, format: &str, group: &[&Sample]) -> Summary {
    let ok: Vec<&Sample> = group.iter().copied().filter(|s| !s.failed).collect();
    let first = sorted(ok.iter().map(|s| s.first_ms).collect());
    let last = sorted(ok.iter().map(|s| s.final_ms).collect());
    let sizes = sorted(group.iter().map(|s| s.file_bytes as f32 / (1024.0 * 1024.0)).collect());
    let mut proxies: BTreeMap<(u32, u32), usize> = BTreeMap::new();
    for p in group.iter().filter_map(|s| s.proxy) {
        *proxies.entry(p).or_default() += 1;
    }
    let proxy = proxies.into_iter().max_by_key(|(_, n)| *n).map_or_else(|| "-".to_owned(), |((w, h), _)| format!("{w}x{h}"));
    let mut paths: Vec<&str> = group.iter().map(|s| s.path).collect();
    paths.sort_unstable();
    paths.dedup();
    Summary {
        label,
        format: format.to_owned(),
        n: ok.len(),
        failed: group.len() - ok.len(),
        file_mb_median: median(&sizes),
        proxy,
        path: if paths.is_empty() { "-".to_owned() } else { paths.join("+") },
        first_median: median(&first),
        first_p95: percentile(&first, 95.0),
        final_median: median(&last),
        final_p95: percentile(&last, 95.0),
    }
}

/// One summary per pass label (all formats), followed by one per pass label and camera format
/// when the folder holds more than one format.
pub fn summarize(samples: &[Sample]) -> Vec<Summary> {
    let mut labels: Vec<&'static str> = Vec::new();
    for s in samples {
        let l = pass_label(s);
        if !labels.contains(&l) {
            labels.push(l);
        }
    }
    labels.sort_by_key(|l| match *l {
        "uncached (first pass)" => 0,
        "uncached (repeat)" => 1,
        _ => 2,
    });
    let mut out = Vec::new();
    for label in labels {
        let group: Vec<&Sample> = samples.iter().filter(|s| pass_label(s) == label).collect();
        out.push(summarize_group(label, "all", &group));
        let mut formats: Vec<&str> = group.iter().map(|s| s.format.as_str()).collect();
        formats.sort_unstable();
        formats.dedup();
        if formats.len() > 1 {
            for f in formats {
                let sub: Vec<&Sample> = group.iter().copied().filter(|s| s.format == f).collect();
                out.push(summarize_group(label, f, &sub));
            }
        }
    }
    out
}

fn ms(v: f32) -> String {
    if v.is_nan() { "n/a".to_owned() } else { format!("{v:.0}") }
}

/// Fixed-width table of the summaries (all times in ms).
pub fn table(summaries: &[Summary]) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{:<22} {:<8} {:>3} {:>4} {:>8} {:>10} {:>8} | {:>9} {:>8} | {:>9} {:>8}",
        "views", "format", "n", "fail", "file MB", "proxy", "path", "1st med", "1st p95", "final med", "fin p95"
    );
    for s in summaries {
        let _ = writeln!(
            out,
            "{:<22} {:<8} {:>3} {:>4} {:>8.1} {:>10} {:>8} | {:>9} {:>8} | {:>9} {:>8}",
            s.label, s.format, s.n, s.failed, s.file_mb_median, s.proxy, s.path, ms(s.first_median), ms(s.first_p95), ms(s.final_median), ms(s.final_p95)
        );
    }
    out
}

pub fn csv_field(v: &str) -> String {
    if v.contains([',', '"', '\n', '\r']) { format!("\"{}\"", v.replace('"', "\"\"")) } else { v.to_owned() }
}

pub const SAMPLE_HEADER: &str = "run,pass,views,index,file,format,camera,file_bytes,proxy_w,proxy_h,path,first_picture_ms,first_picture_source,final_frame_ms,eval_ms,failed";

/// One row per selection.
pub fn samples_csv(samples: &[Sample]) -> String {
    let mut out = format!("{SAMPLE_HEADER}\n");
    for s in samples {
        let (pw, ph) = s.proxy.map_or((String::new(), String::new()), |(w, h)| (w.to_string(), h.to_string()));
        let _ = writeln!(
            out,
            "{},{},{},{},{},{},{},{},{},{},{},{:.1},{},{:.1},{:.1},{}",
            s.run,
            if s.pass == Pass::Uncached { "uncached" } else { "cached" },
            pass_label(s),
            s.index,
            csv_field(&s.file),
            csv_field(&s.format),
            csv_field(&s.camera),
            s.file_bytes,
            pw,
            ph,
            s.path,
            s.first_ms,
            s.first_source,
            s.final_ms,
            s.eval_ms,
            s.failed
        );
    }
    out
}

pub const SUMMARY_HEADER: &str = "views,format,n,failed,file_mb_median,proxy,path,first_median_ms,first_p95_ms,final_median_ms,final_p95_ms";

pub fn summary_csv(summaries: &[Summary]) -> String {
    let mut out = format!("{SUMMARY_HEADER}\n");
    for s in summaries {
        let _ = writeln!(
            out,
            "{},{},{},{},{:.2},{},{},{:.1},{:.1},{:.1},{:.1}",
            csv_field(s.label), csv_field(&s.format), s.n, s.failed, s.file_mb_median, s.proxy, s.path, s.first_median, s.first_p95, s.final_median, s.final_p95
        );
    }
    out
}

/// `<stem>-summary.csv` next to the per-image CSV.
pub fn summary_path(out: &Path) -> PathBuf {
    let stem = out.file_stem().map_or_else(|| "bench".into(), |s| s.to_string_lossy().into_owned());
    out.with_file_name(format!("{stem}-summary.csv"))
}

#[cfg(test)]
mod tests;
