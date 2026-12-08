//! Local multi-project store used by the application's project manager.
//!
//! Keep this database on a local disk, not a network share or synchronised folder.
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};

use crate::{history::HistoryLog, ids, ImageEntry, Project, ProjectError, SourceFolder};

fn db(e: impl std::fmt::Display) -> ProjectError { ProjectError::Database(e.to_string()) }

#[derive(Serialize, Deserialize)]
struct Snapshot {
    graph: String,
    #[serde(default)]
    resume_node: Option<rawgraph_core::NodeId>,
    #[serde(default)]
    resume_image: Option<rawgraph_core::ImageId>,
    images: Vec<ImageEntry>,
    next_image_id: u64,
    folders: Vec<SourceFolder>,
    history: Vec<(crate::HistoryEntry, Option<String>)>,
}

impl Snapshot {
    fn capture(p: &Project) -> Self {
        Self {
            graph: p.graph.to_json(), images: p.images.clone(), next_image_id: p.next_image_id,
            resume_node: p.resume_node, resume_image: p.resume_image,
            folders: p.folders.clone(),
            history: p.history.entries.iter().cloned().zip(p.history.snapshots.iter().map(|s| s.as_deref().map(str::to_owned))).collect(),
        }
    }
    fn into_project(self, uuid: String, revision: u64) -> Result<Project, ProjectError> {
        let mut p = Project::new();
        p.saved_format = crate::graph_format(&self.graph);
        (p.graph, p.migration_notes) = rawgraph_core::Graph::from_json_repaired(&self.graph).map_err(crate::graph_error)?;
        p.resume_node = self.resume_node;
        p.resume_image = self.resume_image;
        p.uuid = uuid;
        p.revision = revision;
        p.images = self.images;
        p.next_image_id = self.next_image_id;
        p.folders = self.folders;
        let (entries, snapshots): (Vec<_>, Vec<_>) = self.history.into_iter().unzip();
        p.history = HistoryLog::from_parts(entries, snapshots.into_iter().map(|s| s.map(Arc::from)).collect());
        Ok(p)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectInfo { pub id: String, pub name: String, pub revision: u64 }

/// An isolated local library; all mutations are SQLite transactions.
pub struct Library { conn: Connection }
impl Library {
    pub fn open(path: &Path) -> Result<Self, ProjectError> {
        let parent = path.parent().ok_or_else(|| db("Library path has no parent"))?;
        let existing = parent.ancestors().find(|p| p.is_dir()).ok_or_else(|| db("Library parent does not exist"))?;
        let choice = crate::writemode::detect(existing, &crate::writemode::onedrive_roots());
        if choice.mode != crate::WriteMode::InPlace {
            return Err(db(format!("Library must be on a local, unsynchronised disk ({}); no database was opened", choice.reason)));
        }
        std::fs::create_dir_all(parent).map_err(db)?;
        let conn = Connection::open(path).map_err(db)?;
        conn.busy_timeout(Duration::from_secs(2)).map_err(db)?;
        let version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0)).map_err(db)?;
        if version == 0 {
            let existing: i64 = conn.query_row("SELECT count(*) FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'", [], |r| r.get(0)).map_err(db)?;
            if existing != 0 { return Err(ProjectError::Database("Not an empty RawGraph library; original was not changed".into())); }
            conn.execute_batch("BEGIN IMMEDIATE; CREATE TABLE projects (id TEXT PRIMARY KEY NOT NULL, name TEXT NOT NULL, revision INTEGER NOT NULL, snapshot TEXT NOT NULL); PRAGMA user_version=1; COMMIT;").map_err(db)?;
        } else if version != 1 { return Err(ProjectError::Database(format!("Unsupported library version {version}"))); }
        conn.execute_batch("CREATE TABLE IF NOT EXISTS library_settings (key TEXT PRIMARY KEY NOT NULL, value TEXT NOT NULL); CREATE TABLE IF NOT EXISTS upgrade_backups (id INTEGER PRIMARY KEY, project_id TEXT NOT NULL, name TEXT NOT NULL, revision INTEGER NOT NULL, format_version INTEGER NOT NULL, snapshot TEXT NOT NULL)").map_err(db)?;
        Ok(Self { conn })
    }
    pub fn last_opened(&self) -> Result<Option<String>, ProjectError> {
        self.conn.query_row("SELECT value FROM library_settings WHERE key='last_opened'", [], |r| r.get(0)).optional().map_err(db)
    }
    pub fn set_last_opened(&mut self, id: &str) -> Result<(), ProjectError> {
        let count = self.conn.execute("INSERT INTO library_settings (key,value) SELECT 'last_opened',id FROM projects WHERE id=?1 ON CONFLICT(key) DO UPDATE SET value=excluded.value", [id]).map_err(db)?;
        if count != 1 { return Err(db("Project no longer exists")); }
        Ok(())
    }
    pub fn list(&self) -> Result<Vec<ProjectInfo>, ProjectError> {
        let mut stmt = self.conn.prepare("SELECT id,name,revision FROM projects ORDER BY name,id").map_err(db)?;
        let rows = stmt.query_map([], |r| Ok(ProjectInfo { id: r.get(0)?, name: r.get(1)?, revision: u64::try_from(r.get::<_, i64>(2)?).map_err(|e| rusqlite::Error::FromSqlConversionFailure(2, rusqlite::types::Type::Integer, Box::new(e)))? })).map_err(db)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(db)
    }
    pub fn create(&mut self, name: &str) -> Result<Project, ProjectError> {
        let p = Project::new();
        self.insert(name, &p)?;
        Ok(p)
    }
    /// Stores `p` as a new project with a fresh id and revision 0 (e.g. a starter graph).
    pub fn create_from(&mut self, name: &str, mut p: Project) -> Result<Project, ProjectError> {
        p.uuid = ids::new_uuid();
        p.revision = 0;
        p.history = HistoryLog::default();
        self.insert(name, &p)?;
        Ok(p)
    }
    fn insert(&mut self, name: &str, p: &Project) -> Result<(), ProjectError> {
        if name.trim().is_empty() { return Err(ProjectError::Database("Project name cannot be empty".into())); }
        let data = serde_json::to_string(&Snapshot::capture(p)).map_err(db)?;
        self.conn.execute("INSERT INTO projects VALUES (?1,?2,?3,?4)", params![p.uuid, name.trim(), i64::try_from(p.revision).map_err(db)?, data]).map_err(db)?;
        Ok(())
    }
    pub fn load(&self, id: &str) -> Result<Project, ProjectError> {
        let (revision, data): (i64, String) = self.conn.query_row("SELECT revision,snapshot FROM projects WHERE id=?1", [id], |r| Ok((r.get(0)?, r.get(1)?))).map_err(db)?;
        serde_json::from_str::<Snapshot>(&data).map_err(db)?.into_project(id.to_owned(), u64::try_from(revision).map_err(db)?)
    }
    pub fn save(&mut self, p: &mut Project, summary: &str) -> Result<u64, ProjectError> {
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(db)?;
        let current: Option<i64> = tx.query_row("SELECT revision FROM projects WHERE id=?1", [&p.uuid], |r| r.get(0)).optional().map_err(db)?;
        let current = u64::try_from(current.ok_or_else(|| ProjectError::Database("Project no longer exists".into()))?).map_err(db)?;
        if current != p.revision { return Err(ProjectError::Conflict { disk_revision: current, loaded_revision: p.revision }); }
        if p.needs_upgrade() {
            tx.execute("INSERT INTO upgrade_backups (project_id,name,revision,format_version,snapshot) SELECT id,name,revision,?1,snapshot FROM projects WHERE id=?2", params![p.saved_format, p.uuid]).map_err(db)?;
        }
        let revision = current.checked_add(1).ok_or_else(|| db("revision overflow"))?;
        let mut copy = p.clone();
        copy.history = p.log_with_commit(revision, summary);
        copy.revision = revision;
        let data = serde_json::to_string(&Snapshot::capture(&copy)).map_err(db)?;
        tx.execute("UPDATE projects SET revision=?1,snapshot=?2 WHERE id=?3", params![i64::try_from(revision).map_err(db)?, data, p.uuid]).map_err(db)?;
        tx.commit().map_err(db)?;
        copy.saved_format = rawgraph_core::GRAPH_FORMAT_VERSION;
        copy.migration_notes.clear();
        *p = copy;
        Ok(revision)
    }
    /// Stores only the resume selection of `id`: no new revision, no history entry and no
    /// revision conflict (a selection is not a document edit).
    pub fn set_resume(&mut self, id: &str, node: Option<rawgraph_core::NodeId>, image: Option<rawgraph_core::ImageId>) -> Result<(), ProjectError> {
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(db)?;
        let data: String = tx.query_row("SELECT snapshot FROM projects WHERE id=?1", [id], |r| r.get(0)).optional().map_err(db)?
            .ok_or_else(|| db("Project no longer exists"))?;
        let mut snap: Snapshot = serde_json::from_str(&data).map_err(db)?;
        snap.resume_node = node;
        snap.resume_image = image;
        let data = serde_json::to_string(&snap).map_err(db)?;
        tx.execute("UPDATE projects SET snapshot=?1 WHERE id=?2", params![data, id]).map_err(db)?;
        tx.commit().map_err(db)
    }
    pub fn rename(&mut self, id: &str, name: &str) -> Result<(), ProjectError> {
        if name.trim().is_empty() { return Err(db("Project name cannot be empty")); }
        if self.conn.execute("UPDATE projects SET name=?1 WHERE id=?2", params![name.trim(), id]).map_err(db)? != 1 { return Err(db("Project no longer exists")); }
        Ok(())
    }
    pub fn duplicate(&mut self, id: &str, name: &str) -> Result<Project, ProjectError> {
        let mut p = self.load(id)?;
        p.uuid = ids::new_uuid();
        p.revision = 0;
        p.history = HistoryLog::default();
        self.insert(name, &p)?;
        Ok(p)
    }
    pub fn delete(&mut self, id: &str) -> Result<(), ProjectError> {
        if self.conn.execute("DELETE FROM projects WHERE id=?1", [id]).map_err(db)? != 1 { return Err(db("Project no longer exists")); }
        Ok(())
    }
}

#[cfg(test)]
mod upgrade_tests {
    use super::*;

    #[test]
    fn library_upgrade_keeps_original_snapshot_once() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE projects (id TEXT PRIMARY KEY, name TEXT, revision INTEGER, snapshot TEXT); CREATE TABLE upgrade_backups (id INTEGER PRIMARY KEY, project_id TEXT, name TEXT, revision INTEGER, format_version INTEGER, snapshot TEXT);").unwrap();
        let mut lib = Library { conn };
        let p = lib.create("Old").unwrap();
        let mut snap = Snapshot::capture(&p);
        let mut graph: serde_json::Value = serde_json::from_str(&snap.graph).unwrap();
        let old = rawgraph_core::GRAPH_FORMAT_VERSION - 1;
        graph["format_version"] = old.into();
        snap.graph = graph.to_string();
        let original = serde_json::to_string(&snap).unwrap();
        lib.conn.execute("UPDATE projects SET snapshot=?1 WHERE id=?2", params![original, p.uuid()]).unwrap();
        let mut loaded = lib.load(p.uuid()).unwrap();
        assert_eq!(loaded.saved_format(), old);
        assert!(loaded.needs_upgrade());
        lib.save(&mut loaded, "upgrade").unwrap();
        assert!(!loaded.needs_upgrade());
        let backup: String = lib.conn.query_row("SELECT snapshot FROM upgrade_backups", [], |r| r.get(0)).unwrap();
        assert_eq!(backup, original);
        lib.save(&mut loaded, "again").unwrap();
        let count: i64 = lib.conn.query_row("SELECT count(*) FROM upgrade_backups", [], |r| r.get(0)).unwrap();
        assert_eq!(count, 1);
    }
}

