use super::library::Library;
use super::{ImageEntry, ProjectError, SourceFolder};
use rawgraph_core::{CaptureInfo, ImageId, NodeKind};
use std::path::PathBuf;

fn add_image(p: &mut super::Project, name: &str) {
    p.images.push(ImageEntry { id: ImageId(1), uuid: format!("{name}-uuid"), path: PathBuf::from(format!("/{name}/image.raw")), content_hash: name.into(), file_size: 7, modified_unix_ms: None, capture: CaptureInfo::default(), rating: 1, flag: super::Flag::None, color_label: None, keywords: vec![name.into()], missing: false });
    p.next_image_id = 2;
    p.folders.push(SourceFolder { path: PathBuf::from(format!("/{name}")), recursive: true });
}

#[test]
fn library_roundtrip_isolation_duplicate_conflict_and_delete() {
    let root = std::env::var_os("TMPDIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    let path = root.join(format!("rawgraph-library-test-{}.db", super::ids::new_uuid()));
    let mut lib = Library::open(&path).unwrap();
    let mut a = lib.create("A").unwrap();
    let mut b = lib.create("B").unwrap();
    add_image(&mut a, "a"); add_image(&mut b, "b");
    a.graph.add_node(NodeKind::Develop, [42.0, 3.0]);
    lib.save(&mut a, "A edit").unwrap();
    lib.save(&mut b, "B edit").unwrap();
    let a_id = a.uuid().to_owned(); let b_id = b.uuid().to_owned();
    drop(lib);
    let mut lib = Library::open(&path).unwrap();
    assert_eq!(lib.load(&a_id).unwrap(), a);
    assert_eq!(lib.load(&b_id).unwrap(), b);
    let mut stale = lib.load(&a_id).unwrap();
    let mut duplicate = lib.duplicate(&a_id, "A copy").unwrap();
    assert_ne!(duplicate.uuid(), a.uuid());
    duplicate.images[0].rating = 5;
    lib.save(&mut duplicate, "copy edit").unwrap();
    assert_eq!(lib.load(&a_id).unwrap().images[0].rating, 1);
    lib.save(&mut a, "another edit").unwrap();
    assert!(matches!(lib.save(&mut stale, "stale"), Err(ProjectError::Conflict { .. })));
    lib.rename(&b_id, "Renamed").unwrap();
    assert_eq!(lib.list().unwrap().len(), 3);
    lib.delete(&b_id).unwrap();
    assert!(lib.load(&b_id).is_err());
    assert_eq!(lib.load(&a_id).unwrap(), a);
    drop(lib);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn last_opened_persists_and_must_reference_an_existing_project() {
    let root = std::env::var_os("TMPDIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    let dir = root.join(format!("rawgraph-library-last-{}", super::ids::new_uuid()));
    let path = dir.join("nested").join("projects.sqlite3");
    let mut lib = Library::open(&path).unwrap();
    assert_eq!(lib.last_opened().unwrap(), None);
    let a = lib.create("A").unwrap();
    assert!(lib.set_last_opened("missing").is_err());
    lib.set_last_opened(&a.uuid).unwrap();
    drop(lib);
    let lib = Library::open(&path).unwrap();
    assert_eq!(lib.last_opened().unwrap().as_deref(), Some(a.uuid.as_str()));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn set_resume_keeps_revision_and_history() {
    let root = std::env::var_os("TMPDIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    let path = root.join(format!("rawgraph-library-resume-{}.db", super::ids::new_uuid()));
    let mut lib = Library::open(&path).unwrap();
    let mut p = lib.create("R").unwrap();
    add_image(&mut p, "r");
    let node = p.graph.add_node(NodeKind::Develop, [1.0, 1.0]);
    lib.save(&mut p, "edit").unwrap();
    let id = p.uuid().to_owned();
    lib.set_resume(&id, Some(node), Some(ImageId(1))).unwrap();
    let loaded = lib.load(&id).unwrap();
    assert_eq!((loaded.resume_node, loaded.resume_image), (Some(node), Some(ImageId(1))));
    assert_eq!(loaded.revision(), p.revision());
    assert_eq!(loaded.history().len(), p.history().len());
    lib.save(&mut p, "again").unwrap();
    assert!(lib.set_resume("missing", None, None).is_err());
    drop(lib);
    std::fs::remove_file(path).unwrap();
}
