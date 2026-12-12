//! Lens correction data from the lensfun database (<https://lensfun.github.io>).
//!
//! The XML files in `assets/lensfun/` (Canon mirrorless / SLR / compact, Sigma SLR; licence CC BY-SA
//! 3.0, data only, see `LICENSE-CC-BY-SA-3.0.txt` there) are embedded in the binary and parsed once
//! on first use ([`database`]).
//!
//! * [`model`]: the parsed data; [`parse`]: the XML reader (on top of the small tag scanner in `scan`);
//! * `matching`: camera and lens lookup by lensfun's fuzzy name rule;
//! * `convert`: the exact conversion to the engine's [`rawgraph_core::LensfunProfile`]; `resolve`: capture
//!   metadata to profile and info line;
//! * `interp`: coefficient interpolation over focal length and aperture, as lensfun does it.

pub mod convert;
mod interp;
mod matching;
pub mod model;
pub mod parse;
pub mod resolve;
mod scan;
#[cfg(test)]
mod tests;

pub use interp::{interpolate_distortion, interpolate_tca, interpolate_vignetting};
pub use matching::{find_camera, find_lens, fuzzy_score, MIN_SCORE};
pub use model::Database;
pub use resolve::{resolve, resolve_cached, LensfunResult};

use std::sync::OnceLock;

/// The bundled database files, in the order they are read.
const SOURCES: [&str; 4] = [
    include_str!("../../../../assets/lensfun/mil-canon.xml"),
    include_str!("../../../../assets/lensfun/slr-canon.xml"),
    include_str!("../../../../assets/lensfun/compact-canon.xml"),
    include_str!("../../../../assets/lensfun/slr-sigma.xml"),
];

/// The bundled lensfun database, parsed on first use.
pub fn database() -> &'static Database {
    static DB: OnceLock<Database> = OnceLock::new();
    DB.get_or_init(|| {
        let mut db = Database::default();
        for src in SOURCES {
            let part = parse::parse(src);
            db.mounts.extend(part.mounts);
            db.cameras.extend(part.cameras);
            db.lenses.extend(part.lenses);
        }
        db
    })
}
