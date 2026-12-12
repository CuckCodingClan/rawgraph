//! Parser of the lensfun database XML (`<mount>`, `<camera>`, `<lens>` entries).

use super::model::{Calibration, Camera, Database, DistModel, Distortion, Lens, Mount, Tca, TcaModel, Vignetting};
use super::scan::{tokenize, Token};

type Attrs = [(String, String)];

fn attr<'a>(attrs: &'a Attrs, key: &str) -> Option<&'a str> {
    attrs.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
}

fn num(attrs: &Attrs, key: &str) -> Option<f64> {
    attr(attrs, key)?.trim().parse::<f64>().ok().filter(|v| v.is_finite())
}

fn num_or(attrs: &Attrs, key: &str, default: f64) -> f64 {
    num(attrs, key).unwrap_or(default)
}

/// `3:2` or `1.5` as width / height.
fn parse_aspect(s: &str) -> Option<f64> {
    let v = match s.split_once(':') {
        Some((a, b)) => a.trim().parse::<f64>().ok()? / b.trim().parse::<f64>().ok()?,
        None => s.trim().parse::<f64>().ok()?,
    };
    (v.is_finite() && v > 0.0).then_some(v)
}

fn distortion(a: &Attrs) -> Option<Distortion> {
    let focal = num(a, "focal").filter(|f| *f > 0.0)?;
    let model = match attr(a, "model")? {
        "poly3" => DistModel::Poly3 { k1: num(a, "k1")? },
        "poly5" => DistModel::Poly5 { k1: num(a, "k1")?, k2: num_or(a, "k2", 0.0) },
        "ptlens" => DistModel::PtLens { a: num_or(a, "a", 0.0), b: num_or(a, "b", 0.0), c: num_or(a, "c", 0.0) },
        _ => return None,
    };
    Some(Distortion { focal, real_focal: num(a, "real-focal").filter(|f| *f > 0.0), model })
}

fn tca(a: &Attrs) -> Option<Tca> {
    let focal = num(a, "focal").filter(|f| *f > 0.0)?;
    let model = match attr(a, "model")? {
        "linear" => TcaModel::Linear { kr: num_or(a, "kr", 1.0), kb: num_or(a, "kb", 1.0) },
        "poly3" => TcaModel::Poly3 {
            vr: num_or(a, "vr", 1.0),
            vb: num_or(a, "vb", 1.0),
            cr: num_or(a, "cr", 0.0),
            cb: num_or(a, "cb", 0.0),
            br: num_or(a, "br", 0.0),
            bb: num_or(a, "bb", 0.0),
        },
        _ => return None,
    };
    Some(Tca { focal, model })
}

fn vignetting(a: &Attrs) -> Option<Vignetting> {
    if attr(a, "model")? != "pa" {
        return None;
    }
    Some(Vignetting {
        focal: num(a, "focal").filter(|f| *f > 0.0)?,
        aperture: num(a, "aperture").filter(|f| *f > 0.0)?,
        distance: num_or(a, "distance", 1000.0),
        k: [num_or(a, "k1", 0.0), num_or(a, "k2", 0.0), num_or(a, "k3", 0.0)],
    })
}

/// The entry being read.
enum Entry {
    None,
    Mount(Mount),
    Camera(Camera),
    Lens(Lens),
}

/// Pushes a `<model>` text: the lang-less one first, language variants after it.
fn add_model(models: &mut Vec<String>, text: String, lang: bool) {
    if lang {
        models.push(text);
    } else {
        models.insert(0, text);
    }
}

/// Parses database XML. Entries without the data the matcher needs (a lens without a model or a
/// mount, a camera without a mount) are dropped; unknown elements and models are skipped.
pub fn parse(src: &str) -> Database {
    let mut db = Database::default();
    let mut entry = Entry::None;
    // The element whose text comes next: (name, lang attribute present)
    let mut pending: Option<(String, bool)> = None;
    for token in tokenize(src) {
        match token {
            Token::Open { name, attrs, empty } => {
                if let Entry::Lens(l) = &mut entry {
                    match name.as_str() {
                        "distortion" => l.calib.distortion.extend(distortion(&attrs)),
                        "tca" => l.calib.tca.extend(tca(&attrs)),
                        "vignetting" => l.calib.vignetting.extend(vignetting(&attrs)),
                        _ => {}
                    }
                } else if matches!(entry, Entry::None) {
                    entry = match name.as_str() {
                        "mount" => Entry::Mount(Mount { name: String::new(), compat: Vec::new() }),
                        "camera" => Entry::Camera(Camera { maker: String::new(), models: Vec::new(), mount: String::new(), crop: 0.0 }),
                        "lens" => Entry::Lens(Lens {
                            maker: String::new(),
                            models: Vec::new(),
                            mounts: Vec::new(),
                            crop: 0.0,
                            aspect: 1.5,
                            calib: Calibration::default(),
                        }),
                        _ => Entry::None,
                    };
                }
                pending = (!empty).then(|| (name, attr(&attrs, "lang").is_some()));
            }
            Token::Text(text) => {
                let Some((name, lang)) = pending.take() else { continue };
                match (&mut entry, name.as_str()) {
                    (Entry::Mount(m), "name") => m.name = text,
                    (Entry::Mount(m), "compat") => m.compat.push(text),
                    (Entry::Camera(c), "maker") => c.maker = text,
                    (Entry::Camera(c), "model") => add_model(&mut c.models, text, lang),
                    (Entry::Camera(c), "mount") => c.mount = text,
                    (Entry::Camera(c), "cropfactor") => c.crop = text.trim().parse().unwrap_or(0.0),
                    (Entry::Lens(l), "maker") => l.maker = text,
                    (Entry::Lens(l), "model") => add_model(&mut l.models, text, lang),
                    (Entry::Lens(l), "mount") => l.mounts.push(text),
                    (Entry::Lens(l), "cropfactor") => l.crop = text.trim().parse().unwrap_or(0.0),
                    (Entry::Lens(l), "aspect-ratio") => l.aspect = parse_aspect(&text).unwrap_or(1.5),
                    _ => {}
                }
            }
            Token::Close(name) => {
                pending = None;
                let done = matches!(
                    (&entry, name.as_str()),
                    (Entry::Mount(_), "mount") | (Entry::Camera(_), "camera") | (Entry::Lens(_), "lens")
                );
                if !done {
                    continue;
                }
                match std::mem::replace(&mut entry, Entry::None) {
                    Entry::Mount(m) if !m.name.is_empty() => db.mounts.push(m),
                    Entry::Camera(c) if !c.models.is_empty() && !c.mount.is_empty() && c.crop > 0.0 => db.cameras.push(c),
                    Entry::Lens(l) if !l.models.is_empty() && !l.mounts.is_empty() && l.crop > 0.0 => db.lenses.push(l),
                    _ => {}
                }
            }
        }
    }
    db
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"<lensdatabase version="2">
    <mount><name>Canon RF</name><compat>Canon EF</compat></mount>
    <camera><maker>Canon</maker><model>Canon EOS R5</model><model lang="en">EOS R5</model>
        <mount>Canon RF</mount><cropfactor>1</cropfactor></camera>
    <lens><maker>Canon</maker><model>Canon X</model><model lang="de">X de</model>
        <mount>Canon RF</mount><mount>Canon EF</mount><cropfactor>1.0</cropfactor>
        <aspect-ratio>4:3</aspect-ratio>
        <calibration>
            <distortion model="ptlens" focal="28" a="0.1" b="-0.2" c="0.3" real-focal="27.5"/>
            <distortion model="poly3" focal="35" k1="0.01"/>
            <distortion model="poly9" focal="35" k1="0.01"/>
            <tca model="poly3" focal="28" vr="1.0001" vb="0.9999" br="0.5"/>
            <tca model="linear" focal="35" kr="1.001" kb="0.999"/>
            <vignetting model="pa" focal="28" aperture="2" distance="10" k1="-0.5" k2="0.1" k3="-0.2"/>
        </calibration></lens>
    <lens><maker>No mount</maker><model>Broken</model><cropfactor>1</cropfactor></lens>
    </lensdatabase>"#;

    #[test]
    fn parses_every_entry_kind() {
        let db = parse(SAMPLE);
        assert_eq!(db.mounts.len(), 1);
        assert_eq!(db.mounts[0].compat, vec!["Canon EF"]);
        assert_eq!(db.cameras.len(), 1);
        assert_eq!(db.cameras[0].models, vec!["Canon EOS R5", "EOS R5"]);
        assert_eq!(db.lenses.len(), 1, "the lens without a mount is dropped");
        let l = &db.lenses[0];
        assert_eq!(l.models, vec!["Canon X", "X de"]);
        assert_eq!(l.mounts, vec!["Canon RF", "Canon EF"]);
        assert!((l.aspect - 4.0 / 3.0).abs() < 1e-12);
        assert_eq!(l.calib.distortion.len(), 2, "unknown model skipped");
        assert_eq!(l.calib.distortion[0].real_focal, Some(27.5));
        assert_eq!(l.calib.distortion[1].model, DistModel::Poly3 { k1: 0.01 });
        assert_eq!(l.calib.tca[0].model, TcaModel::Poly3 { vr: 1.0001, vb: 0.9999, cr: 0.0, cb: 0.0, br: 0.5, bb: 0.0 });
        assert_eq!(l.calib.tca[1].model, TcaModel::Linear { kr: 1.001, kb: 0.999 });
        assert_eq!(l.calib.vignetting[0].k, [-0.5, 0.1, -0.2]);
    }

    #[test]
    fn mount_compatibility_is_directional() {
        let db = parse(SAMPLE);
        assert!(db.mount_fits("Canon RF", "Canon EF"));
        assert!(db.mount_fits("canon rf", "Canon RF"));
        assert!(!db.mount_fits("Canon EF", "Canon RF"));
    }
}
