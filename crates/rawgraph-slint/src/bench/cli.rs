//! Command line of the automated runs: `--bench-first-frame`, `--bench-gallery`, `--dump-frame` and
//! the few flags they share. Every other argument is left to `main` (`--data-dir`, `--workspace`,
//! `--screenshot`), so unknown flags are ignored here.

use std::ffi::OsString;
use std::path::PathBuf;

/// `--renderer auto|cpu|gpu`: which path makes the viewer picture.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Backend {
    /// The GPU when there is one, else the CPU.
    #[default]
    Auto,
    Cpu,
    /// The GPU; `--dump-frame` fails when the picture was made on the CPU.
    Gpu,
}

impl Backend {
    fn parse(v: &str) -> Option<Self> {
        match v.to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "cpu" => Some(Self::Cpu),
            "gpu" => Some(Self::Gpu),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Args {
    /// `--bench-first-frame <folder>`: selection -> first visible picture / final frame per image.
    pub bench_first_frame: Option<PathBuf>,
    /// `--bench-gallery <folder>`: thumbnail decode and edited-tile render timings, no viewer.
    pub bench_gallery: Option<PathBuf>,
    /// `--dump-frame <path.png>`: writes the viewer picture (CPU or GPU frame), then exits.
    pub dump_frame: Option<PathBuf>,
    /// `--runs N`: rounds over the folder (1..=100, default 1).
    pub runs: Option<u32>,
    /// `--uncached`: only the uncached passes.
    pub uncached: bool,
    /// `--bench-out <file.csv>`: per-image CSV (a `<file>-summary.csv` follows).
    pub bench_out: Option<PathBuf>,
    /// `--open-folder <folder>`: a new project whose Source reads this folder (implied by
    /// `--bench-first-frame`; the way to give `--dump-frame` a picture).
    pub open_folder: Option<PathBuf>,
    /// `--select-image <n>`: gallery row (0-based) shown by `--dump-frame`.
    pub select_image: Option<usize>,
    pub renderer: Backend,
    /// `--preview-size <n>`: long edge of the decoded proxies (256..=8192, snapped to the allowed sizes).
    pub preview_size: Option<u32>,
    /// Set by `bench::prepare`: the data directory of an automated run.
    pub data_dir: Option<PathBuf>,
    /// Set by `bench::prepare`: `data_dir` is a temporary folder that is removed at the end.
    pub temp_data_dir: bool,
}

impl Args {
    /// A run that measures or captures something and exits by itself (no splash, no saved settings).
    pub fn automated(&self) -> bool {
        self.bench_first_frame.is_some() || self.bench_gallery.is_some() || self.dump_frame.is_some()
    }
}

/// The value after `flag`; a following flag is not a value.
fn value(flag: &str, it: &mut impl Iterator<Item = OsString>, what: &str) -> Result<OsString, String> {
    match it.next() {
        Some(v) if !v.to_string_lossy().starts_with("--") => Ok(v),
        _ => Err(format!("{flag} needs {what}")),
    }
}

fn number<T: std::str::FromStr + PartialOrd + std::fmt::Display>(flag: &str, it: &mut impl Iterator<Item = OsString>, range: (T, T)) -> Result<T, String> {
    let v = value(flag, it, "a number")?.to_string_lossy().into_owned();
    let n = v.trim().parse::<T>().map_err(|_| format!("{flag}: \"{v}\" is not a whole number"))?;
    if n < range.0 || n > range.1 {
        return Err(format!("{flag}: {n} is outside {}..{}", range.0, range.1));
    }
    Ok(n)
}

/// Parses the arguments after the program name. Unknown arguments are skipped.
pub fn parse<I: IntoIterator<Item = OsString>>(args: I) -> Result<Args, String> {
    let mut out = Args::default();
    let mut it = args.into_iter();
    while let Some(arg) = it.next() {
        let Some(flag) = arg.to_str() else { continue };
        match flag {
            "--bench-first-frame" => {
                let folder = PathBuf::from(value(flag, &mut it, "a folder")?);
                out.open_folder = Some(folder.clone());
                out.bench_first_frame = Some(folder);
            }
            "--bench-gallery" => out.bench_gallery = Some(PathBuf::from(value(flag, &mut it, "a folder")?)),
            "--dump-frame" => out.dump_frame = Some(PathBuf::from(value(flag, &mut it, "a .png path")?)),
            "--bench-out" => out.bench_out = Some(PathBuf::from(value(flag, &mut it, "a file path")?)),
            "--open-folder" => out.open_folder = Some(PathBuf::from(value(flag, &mut it, "a folder")?)),
            "--runs" => out.runs = Some(number(flag, &mut it, (1, 100))?),
            "--uncached" => out.uncached = true,
            "--select-image" => out.select_image = Some(number(flag, &mut it, (0, 1_000_000))?),
            "--preview-size" => out.preview_size = Some(number(flag, &mut it, (256, 8192))?),
            "--renderer" => {
                let v = value(flag, &mut it, "auto, cpu or gpu")?.to_string_lossy().into_owned();
                out.renderer = Backend::parse(&v).ok_or_else(|| format!("--renderer: \"{v}\" is not auto, cpu or gpu"))?;
            }
            _ => {}
        }
    }
    let modes = [out.bench_first_frame.is_some(), out.bench_gallery.is_some(), out.dump_frame.is_some()];
    if modes.iter().filter(|m| **m).count() > 1 {
        return Err("--bench-first-frame, --bench-gallery and --dump-frame cannot be combined".into());
    }
    if out.dump_frame.is_some() && out.open_folder.is_none() {
        return Err("--dump-frame needs --open-folder <folder> (the pictures to take the frame from)".into());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_str(s: &str) -> Result<Args, String> {
        parse(s.split_whitespace().map(OsString::from))
    }

    #[test]
    fn no_bench_flags_is_not_automated() {
        let a = parse_str("--data-dir x --workspace dual --screenshot a.png").unwrap();
        assert_eq!(a, Args::default());
        assert!(!a.automated());
    }

    #[test]
    fn first_frame_flags() {
        let a = parse_str("--bench-first-frame /photos --runs 3 --uncached --bench-out out.csv --preview-size 2560").unwrap();
        assert_eq!(a.bench_first_frame, Some(PathBuf::from("/photos")));
        assert_eq!(a.open_folder, Some(PathBuf::from("/photos")), "the folder is opened like --open-folder");
        assert_eq!((a.runs, a.uncached, a.bench_out), (Some(3), true, Some(PathBuf::from("out.csv"))));
        assert_eq!(a.preview_size, Some(2560));
        assert!(a.automated());
    }

    #[test]
    fn gallery_and_dump_flags() {
        assert_eq!(parse_str("--bench-gallery /p").unwrap().bench_gallery, Some(PathBuf::from("/p")));
        let d = parse_str("--dump-frame a/b.png --open-folder /p --select-image 2 --renderer GPU").unwrap();
        assert_eq!((d.dump_frame, d.open_folder, d.select_image, d.renderer), (Some(PathBuf::from("a/b.png")), Some(PathBuf::from("/p")), Some(2), Backend::Gpu));
        assert_eq!(parse_str("--renderer cpu").unwrap().renderer, Backend::Cpu);
        assert_eq!(parse_str("").unwrap().renderer, Backend::Auto);
    }

    #[test]
    fn errors_name_the_flag() {
        for (line, flag) in [
            ("--bench-first-frame", "--bench-first-frame"),
            ("--bench-first-frame --runs 2", "--bench-first-frame"),
            ("--bench-gallery", "--bench-gallery"),
            ("--dump-frame", "--dump-frame"),
            ("--bench-out", "--bench-out"),
            ("--runs 0", "--runs"),
            ("--runs 101", "--runs"),
            ("--runs x", "--runs"),
            ("--runs", "--runs"),
            ("--preview-size 100", "--preview-size"),
            ("--select-image -1", "--select-image"),
            ("--renderer metal", "--renderer"),
            ("--renderer", "--renderer"),
        ] {
            let e = parse_str(line).unwrap_err();
            assert!(e.contains(flag), "{line}: {e}");
        }
    }

    #[test]
    fn modes_exclude_each_other() {
        assert!(parse_str("--bench-first-frame /a --dump-frame b.png").is_err());
        assert!(parse_str("--bench-gallery /a --bench-first-frame /b").is_err());
        assert!(parse_str("--dump-frame b.png --bench-gallery /a").is_err());
    }
}
