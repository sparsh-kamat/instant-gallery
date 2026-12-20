//! SQLite cache of the library, so the second launch shows the grid instantly.
//!
//! Paths are stored as UTF-8 text (`to_string_lossy`). [`crate::scan::scan_roots`]
//! never reports non-Unicode paths, so in practice every stored path round-trips
//! exactly.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};
use rusqlite::{params, Connection, ErrorCode, OptionalExtension};

use crate::scan::FileEntry;
use crate::{MediaItem, MediaKind, Metadata};

/// Current schema version, stored in `PRAGMA user_version`.
const SCHEMA_VERSION: i32 = 3;

const SELECT_ALL: &str = "SELECT id, path, kind, size, modified, created, taken, width, height, duration_ms, favorite FROM media";

const UPSERT: &str = "INSERT INTO media (path, kind, size, modified, created, taken, width, height, duration_ms)
     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
     ON CONFLICT(path) DO UPDATE SET
         kind = excluded.kind, size = excluded.size, modified = excluded.modified,
         created = excluded.created, taken = excluded.taken, width = excluded.width,
         height = excluded.height, duration_ms = excluded.duration_ms
     RETURNING id, favorite";

/// The on-disk index. Not `Sync`; owned by the library thread.
pub struct Index {
    conn: Connection,
    /// `None` for in-memory indexes.
    path: Option<PathBuf>,
}

impl Index {
    /// Open (creating if needed) the index at `path`. Runs schema migrations,
    /// enables WAL. A corrupt database is deleted and recreated, never fatal.
    ///
    /// The parent folder is created if missing. Errors that are not corruption
    /// (e.g. the folder is not writable, or another process holds a lock for
    /// longer than the busy timeout) are returned and nothing is deleted.
    pub fn open(path: &Path) -> Result<Index> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .with_context(|| format!("creating {}", parent.display()))?;
            }
        }
        match Self::try_open(path) {
            Ok(index) => Ok(index),
            Err(e) if is_corruption(&e) => {
                log::warn!("index: {} is corrupt ({e}); recreating", path.display());
                Self::recreate(path)
            }
            Err(e) => Err(e).with_context(|| format!("opening index {}", path.display())),
        }
    }

    pub fn open_in_memory() -> Result<Index> {
        let conn = Connection::open_in_memory()?;
        migrate(&conn)?;
        Ok(Index { conn, path: None })
    }

    /// Delete the database file (and its `-wal` / `-shm` / `-journal`
    /// companions) and create an empty index in its place.
    pub(crate) fn recreate(path: &Path) -> Result<Index> {
        delete_db_files(path);
        Self::try_open(path).with_context(|| format!("recreating index {}", path.display()))
    }

    /// Replace this index with an empty one (used when corruption is only
    /// detected after opening). In-memory indexes are simply cleared.
    pub(crate) fn reset(&mut self) -> Result<()> {
        let fresh = match &self.path {
            Some(p) => {
                let p = p.clone();
                // Close our connection before deleting the files.
                let placeholder = Index::open_in_memory()?;
                drop(std::mem::replace(self, placeholder));
                Self::recreate(&p)?
            }
            None => Index::open_in_memory()?,
        };
        *self = fresh;
        Ok(())
    }

    fn try_open(path: &Path) -> rusqlite::Result<Index> {
        let conn = Connection::open(path)?;
        conn.busy_timeout(Duration::from_secs(5))?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA temp_store = MEMORY;",
        )?;
        migrate(&conn)?;
        Ok(Index { conn, path: Some(path.to_path_buf()) })
    }

    /// Every item in the index. Must be fast: 50k rows in well under 100 ms.
    pub fn load_all(&self) -> Result<Vec<MediaItem>> {
        let mut stmt = self.conn.prepare_cached(SELECT_ALL)?;
        let rows = stmt.query_map([], |r| {
            let path: String = r.get(1)?;
            let kind: i64 = r.get(2)?;
            let size: i64 = r.get(3)?;
            let duration: Option<i64> = r.get(9)?;
            Ok(MediaItem {
                id: r.get(0)?,
                path: PathBuf::from(path),
                kind: kind_from_sql(kind),
                size: size.max(0) as u64,
                modified: r.get(4)?,
                created: r.get(5)?,
                favorite: r.get::<_, i64>(10)? != 0,
                meta: Metadata {
                    taken: r.get(6)?,
                    width: r.get(7)?,
                    height: r.get(8)?,
                    duration_ms: duration.map(|d| d.max(0) as u64),
                },
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Insert or update by path, in one transaction. Returns the stored items
    /// (with ids; an existing path keeps its id).
    pub fn upsert(&mut self, entries: &[(FileEntry, Metadata)]) -> Result<Vec<MediaItem>> {
        let mut out = Vec::with_capacity(entries.len());
        let tx = self.conn.transaction()?;
        {
            let mut stmt = tx.prepare_cached(UPSERT)?;
            for (e, m) in entries {
                let path = e.path.to_string_lossy();
                let (id, favorite): (i64, i64) = stmt.query_row(
                    params![
                        path.as_ref(),
                        kind_to_sql(e.kind),
                        clamp_u64(e.size),
                        e.modified,
                        e.created,
                        m.taken,
                        m.width,
                        m.height,
                        m.duration_ms.map(clamp_u64),
                    ],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?;
                out.push(MediaItem {
                    id,
                    path: e.path.clone(),
                    kind: e.kind,
                    size: e.size,
                    modified: e.modified,
                    created: e.created,
                    favorite: favorite != 0,
                    meta: *m,
                });
            }
        }
        tx.commit()?;
        Ok(out)
    }

    /// Delete these paths, in one transaction. Unknown paths are ignored.
    pub fn remove_paths(&mut self, paths: &[PathBuf]) -> Result<()> {
        if paths.is_empty() {
            return Ok(());
        }
        let tx = self.conn.transaction()?;
        {
            let mut stmt = tx.prepare_cached("DELETE FROM media WHERE path = ?1")?;
            for p in paths {
                stmt.execute([p.to_string_lossy().as_ref()])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Set or clear the favorite flag of `path`. Unknown paths are ignored.
    /// Rescans never touch the flag (see `UPSERT`).
    pub fn set_favorite(&mut self, path: &Path, favorite: bool) -> Result<()> {
        let mut stmt = self.conn.prepare_cached("UPDATE media SET favorite = ?2 WHERE path = ?1")?;
        stmt.execute(params![path.to_string_lossy().as_ref(), favorite as i64])?;
        Ok(())
    }

    /// Small key/value store for app settings (roots, sort key, tile size...).
    pub fn get_setting(&self, key: &str) -> Result<Option<String>> {
        let mut stmt = self.conn.prepare_cached("SELECT value FROM settings WHERE key = ?1")?;
        Ok(stmt.query_row([key], |r| r.get(0)).optional()?)
    }

    pub fn set_setting(&mut self, key: &str, value: &str) -> Result<()> {
        let mut stmt = self.conn.prepare_cached(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        )?;
        stmt.execute([key, value])?;
        Ok(())
    }
}

/// True if `err` (anywhere in its chain) says the database file is damaged
/// or not a database at all.
pub(crate) fn is_corruption(err: &(dyn std::error::Error + 'static)) -> bool {
    let mut cur: Option<&(dyn std::error::Error + 'static)> = Some(err);
    while let Some(e) = cur {
        if let Some(sql) = e.downcast_ref::<rusqlite::Error>() {
            if matches!(
                sql.sqlite_error_code(),
                Some(ErrorCode::NotADatabase) | Some(ErrorCode::DatabaseCorrupt)
            ) {
                return true;
            }
        }
        cur = e.source();
    }
    false
}

fn migrate(conn: &Connection) -> rusqlite::Result<()> {
    let version: i32 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if version > SCHEMA_VERSION {
        log::warn!("index: schema version {version} is newer than {SCHEMA_VERSION}; using it as is");
        return Ok(());
    }
    if version < 1 {
        conn.execute_batch(
            "BEGIN;
             CREATE TABLE IF NOT EXISTS media (
                 id          INTEGER PRIMARY KEY,
                 path        TEXT NOT NULL UNIQUE,
                 kind        INTEGER NOT NULL,
                 size        INTEGER NOT NULL,
                 modified    INTEGER NOT NULL,
                 created     INTEGER NOT NULL,
                 taken       INTEGER,
                 width       INTEGER,
                 height      INTEGER,
                 duration_ms INTEGER
             );
             CREATE TABLE IF NOT EXISTS settings (
                 key   TEXT PRIMARY KEY NOT NULL,
                 value TEXT NOT NULL
             ) WITHOUT ROWID;
             PRAGMA user_version = 1;
             COMMIT;",
        )?;
    }
    if version < 2 {
        // Version 2: ids are never handed out again (AUTOINCREMENT). They key
        // the app's thumbnail cache, so a reused id showed a removed file's
        // picture on a new file. Rebuild the table, keeping every id.
        conn.execute_batch(
            "BEGIN;
             CREATE TABLE media_v2 (
                 id          INTEGER PRIMARY KEY AUTOINCREMENT,
                 path        TEXT NOT NULL UNIQUE,
                 kind        INTEGER NOT NULL,
                 size        INTEGER NOT NULL,
                 modified    INTEGER NOT NULL,
                 created     INTEGER NOT NULL,
                 taken       INTEGER,
                 width       INTEGER,
                 height      INTEGER,
                 duration_ms INTEGER
             );
             INSERT INTO media_v2 (id, path, kind, size, modified, created, taken, width, height, duration_ms)
                 SELECT id, path, kind, size, modified, created, taken, width, height, duration_ms FROM media;
             DROP TABLE media;
             ALTER TABLE media_v2 RENAME TO media;
             PRAGMA user_version = 2;
             COMMIT;",
        )?;
    }
    if version < 3 {
        // Version 3: favorites. Every row and id stays; nothing is a favorite yet.
        conn.execute_batch(
            "BEGIN;
             ALTER TABLE media ADD COLUMN favorite INTEGER NOT NULL DEFAULT 0;
             PRAGMA user_version = 3;
             COMMIT;",
        )?;
    }
    // Future migrations: `if version < 4 { ... PRAGMA user_version = 4; }`
    Ok(())
}

fn delete_db_files(path: &Path) {
    let mut candidates = vec![path.to_path_buf()];
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut s = path.as_os_str().to_os_string();
        s.push(suffix);
        candidates.push(PathBuf::from(s));
    }
    for p in candidates {
        match std::fs::remove_file(&p) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => log::warn!("index: cannot delete {}: {e}", p.display()),
        }
    }
}

fn kind_to_sql(kind: MediaKind) -> i64 {
    match kind {
        MediaKind::Photo => 0,
        MediaKind::Video => 1,
    }
}

fn kind_from_sql(v: i64) -> MediaKind {
    if v == 1 {
        MediaKind::Video
    } else {
        MediaKind::Photo
    }
}

fn clamp_u64(v: u64) -> i64 {
    v.min(i64::MAX as u64) as i64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(path: &str, kind: MediaKind, size: u64, modified: i64) -> FileEntry {
        FileEntry { path: PathBuf::from(path), kind, size, modified, created: modified - 10 }
    }

    fn meta(taken: i64) -> Metadata {
        Metadata { taken: Some(taken), width: Some(4032), height: Some(3024), duration_ms: None }
    }

    #[test]
    fn round_trip() {
        let mut ix = Index::open_in_memory().unwrap();
        assert!(ix.load_all().unwrap().is_empty());
        let video_meta = Metadata { taken: None, width: Some(1920), height: Some(1080), duration_ms: Some(61_500) };
        let stored = ix
            .upsert(&[
                (entry(r"C:\p\a.jpg", MediaKind::Photo, 100, 1_700_000_000), meta(1_600_000_000)),
                (entry(r"C:\p\b.mp4", MediaKind::Video, 5_000_000_000, 1_700_000_100), video_meta),
            ])
            .unwrap();
        assert_eq!(stored.len(), 2);
        assert_ne!(stored[0].id, stored[1].id);
        let mut all = ix.load_all().unwrap();
        all.sort_by_key(|i| i.id);
        assert_eq!(all, stored);
        assert_eq!(all[1].kind, MediaKind::Video);
        assert_eq!(all[1].size, 5_000_000_000);
        assert_eq!(all[1].meta.duration_ms, Some(61_500));
        assert_eq!(all[0].meta.taken, Some(1_600_000_000));
        assert_eq!(all[0].created, 1_700_000_000 - 10);
    }

    #[test]
    fn upsert_keeps_id_and_updates_fields() {
        let mut ix = Index::open_in_memory().unwrap();
        let first = ix.upsert(&[(entry("a.jpg", MediaKind::Photo, 1, 10), Metadata::default())]).unwrap();
        let other = ix.upsert(&[(entry("b.jpg", MediaKind::Photo, 1, 10), Metadata::default())]).unwrap();
        let second = ix.upsert(&[(entry("a.jpg", MediaKind::Photo, 2, 20), meta(5))]).unwrap();
        assert_eq!(first[0].id, second[0].id);
        assert_ne!(first[0].id, other[0].id);
        let all = ix.load_all().unwrap();
        assert_eq!(all.len(), 2);
        let a = all.iter().find(|i| i.path == Path::new("a.jpg")).unwrap();
        assert_eq!((a.size, a.modified, a.meta.taken), (2, 20, Some(5)));
    }

    /// Ids key the app's thumbnail cache: an id handed out again would show a
    /// removed file's picture on a new file (a removed folder's photo
    /// "coming back" until the app restarts).
    #[test]
    fn ids_of_removed_files_are_never_reused() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("library.db");
        let mut ix = Index::open(&db).unwrap();
        ix.upsert(&[(entry("keep.jpg", MediaKind::Photo, 1, 10), Metadata::default())]).unwrap();
        let gone = ix.upsert(&[(entry(r"D:\Downloads\x.jpg", MediaKind::Photo, 1, 10), Metadata::default())]).unwrap();
        ix.remove_paths(&[PathBuf::from(r"D:\Downloads\x.jpg")]).unwrap();
        let new = ix.upsert(&[(entry("screenshot.png", MediaKind::Photo, 1, 10), Metadata::default())]).unwrap();
        assert!(new[0].id > gone[0].id, "id {} handed out again", gone[0].id);
        // Also after the newest row is removed and the file is reopened.
        ix.remove_paths(&[PathBuf::from("screenshot.png")]).unwrap();
        drop(ix);
        let mut ix = Index::open(&db).unwrap();
        let again = ix.upsert(&[(entry("later.png", MediaKind::Photo, 1, 10), Metadata::default())]).unwrap();
        assert!(again[0].id > new[0].id, "id {} handed out again after reopening", new[0].id);
    }

    /// A version 1 database (ids could be reused) keeps its rows and ids and
    /// stops reusing them once upgraded.
    #[test]
    fn upgrades_a_version_1_database() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("library.db");
        {
            let conn = Connection::open(&db).unwrap();
            conn.execute_batch(
                "CREATE TABLE media (
                     id INTEGER PRIMARY KEY, path TEXT NOT NULL UNIQUE, kind INTEGER NOT NULL,
                     size INTEGER NOT NULL, modified INTEGER NOT NULL, created INTEGER NOT NULL,
                     taken INTEGER, width INTEGER, height INTEGER, duration_ms INTEGER);
                 CREATE TABLE settings (key TEXT PRIMARY KEY NOT NULL, value TEXT NOT NULL) WITHOUT ROWID;
                 INSERT INTO media (id, path, kind, size, modified, created) VALUES (7, 'a.jpg', 0, 1, 10, 0);
                 INSERT INTO media (id, path, kind, size, modified, created) VALUES (9, 'b.jpg', 0, 1, 10, 0);
                 INSERT INTO settings VALUES ('roots', 'C:\\x');
                 PRAGMA user_version = 1;",
            )
            .unwrap();
        }
        let mut ix = Index::open(&db).unwrap();
        let mut ids: Vec<_> = ix.load_all().unwrap().iter().map(|i| (i.path.clone(), i.id)).collect();
        ids.sort();
        assert_eq!(ids, vec![(PathBuf::from("a.jpg"), 7), (PathBuf::from("b.jpg"), 9)]);
        assert_eq!(ix.get_setting("roots").unwrap().as_deref(), Some(r"C:\x"));
        ix.remove_paths(&[PathBuf::from("b.jpg")]).unwrap();
        let new = ix.upsert(&[(entry("c.jpg", MediaKind::Photo, 1, 10), Metadata::default())]).unwrap();
        assert!(new[0].id > 9, "got id {}", new[0].id);
        // Still unique by path.
        let same = ix.upsert(&[(entry("a.jpg", MediaKind::Photo, 2, 20), Metadata::default())]).unwrap();
        assert_eq!(same[0].id, 7);
    }

    /// A version 2 database keeps its rows and ids when upgraded to 3, and
    /// nothing is a favorite afterwards.
    #[test]
    fn upgrades_a_version_2_database() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("library.db");
        {
            let conn = Connection::open(&db).unwrap();
            conn.execute_batch(
                "CREATE TABLE media (
                     id INTEGER PRIMARY KEY AUTOINCREMENT, path TEXT NOT NULL UNIQUE, kind INTEGER NOT NULL,
                     size INTEGER NOT NULL, modified INTEGER NOT NULL, created INTEGER NOT NULL,
                     taken INTEGER, width INTEGER, height INTEGER, duration_ms INTEGER);
                 CREATE TABLE settings (key TEXT PRIMARY KEY NOT NULL, value TEXT NOT NULL) WITHOUT ROWID;
                 INSERT INTO media (id, path, kind, size, modified, created) VALUES (7, 'a.jpg', 0, 1, 10, 0);
                 INSERT INTO media (id, path, kind, size, modified, created) VALUES (9, 'b.mp4', 1, 2, 11, 0);
                 INSERT INTO settings VALUES ('sort', 'modified');
                 PRAGMA user_version = 2;",
            )
            .unwrap();
        }
        let mut ix = Index::open(&db).unwrap();
        let items = ix.load_all().unwrap();
        let rows: Vec<(i64, String, bool)> =
            items.iter().map(|i| (i.id, i.path.to_string_lossy().into_owned(), i.favorite)).collect();
        assert_eq!(rows, vec![(7, "a.jpg".into(), false), (9, "b.mp4".into(), false)]);
        assert_eq!(ix.get_setting("sort").unwrap().as_deref(), Some("modified"));
        let version: i32 = ix.conn.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        assert_eq!(version, SCHEMA_VERSION);
        ix.set_favorite(Path::new("b.mp4"), true).unwrap();
        assert!(ix.load_all().unwrap().iter().any(|i| i.id == 9 && i.favorite));
    }

    #[test]
    fn favorite_persists_across_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("library.db");
        let mut ix = Index::open(&db).unwrap();
        ix.upsert(&[
            (entry("a.jpg", MediaKind::Photo, 1, 10), meta(5)),
            (entry("b.jpg", MediaKind::Photo, 1, 10), meta(6)),
        ])
        .unwrap();
        ix.set_favorite(Path::new("a.jpg"), true).unwrap();
        ix.set_favorite(Path::new("missing.jpg"), true).unwrap(); // ignored
        drop(ix);
        let mut ix = Index::open(&db).unwrap();
        let fav = |ix: &Index| -> Vec<bool> { ix.load_all().unwrap().iter().map(|i| i.favorite).collect() };
        assert_eq!(fav(&ix), vec![true, false]);
        ix.set_favorite(Path::new("a.jpg"), false).unwrap();
        assert_eq!(fav(&ix), vec![false, false]);
    }

    #[test]
    fn upsert_keeps_the_favorite_flag() {
        let mut ix = Index::open_in_memory().unwrap();
        ix.upsert(&[(entry("a.jpg", MediaKind::Photo, 1, 10), meta(5))]).unwrap();
        ix.set_favorite(Path::new("a.jpg"), true).unwrap();
        // The file changed on disk and was rescanned.
        let again = ix.upsert(&[(entry("a.jpg", MediaKind::Photo, 99, 20), meta(7))]).unwrap();
        assert!(again[0].favorite, "the upsert result carries the flag");
        let all = ix.load_all().unwrap();
        assert_eq!(all[0].size, 99);
        assert!(all[0].favorite);
    }

    #[test]
    fn remove_paths_ignores_unknown() {
        let mut ix = Index::open_in_memory().unwrap();
        ix.upsert(&[
            (entry("a.jpg", MediaKind::Photo, 1, 10), Metadata::default()),
            (entry("b.jpg", MediaKind::Photo, 1, 10), Metadata::default()),
        ])
        .unwrap();
        ix.remove_paths(&[PathBuf::from("a.jpg"), PathBuf::from("nope.jpg")]).unwrap();
        ix.remove_paths(&[]).unwrap();
        let all = ix.load_all().unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].path, PathBuf::from("b.jpg"));
    }

    #[test]
    fn settings() {
        let mut ix = Index::open_in_memory().unwrap();
        assert_eq!(ix.get_setting("sort").unwrap(), None);
        ix.set_setting("sort", "taken").unwrap();
        ix.set_setting("sort", "modified").unwrap();
        ix.set_setting("tile", "").unwrap();
        assert_eq!(ix.get_setting("sort").unwrap().as_deref(), Some("modified"));
        assert_eq!(ix.get_setting("tile").unwrap().as_deref(), Some(""));
    }

    #[test]
    fn persists_across_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("nested").join("library.db");
        let id = {
            let mut ix = Index::open(&db).unwrap();
            ix.set_setting("roots", "x").unwrap();
            ix.upsert(&[(entry("a.jpg", MediaKind::Photo, 1, 10), meta(3))]).unwrap()[0].id
        };
        let ix = Index::open(&db).unwrap();
        let all = ix.load_all().unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].id, id);
        assert_eq!(ix.get_setting("roots").unwrap().as_deref(), Some("x"));
    }

    #[test]
    fn corrupt_file_is_recreated() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("library.db");
        std::fs::write(&db, b"this is definitely not a sqlite database, just some junk bytes ....").unwrap();
        std::fs::write(dir.path().join("library.db-wal"), b"junk").unwrap();
        let mut ix = Index::open(&db).unwrap();
        assert!(ix.load_all().unwrap().is_empty());
        ix.upsert(&[(entry("a.jpg", MediaKind::Photo, 1, 10), Metadata::default())]).unwrap();
        drop(ix);
        assert_eq!(Index::open(&db).unwrap().load_all().unwrap().len(), 1);
    }

    #[test]
    fn reset_empties_index() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("library.db");
        let mut ix = Index::open(&db).unwrap();
        ix.upsert(&[(entry("a.jpg", MediaKind::Photo, 1, 10), Metadata::default())]).unwrap();
        ix.reset().unwrap();
        assert!(ix.load_all().unwrap().is_empty());
        let mut mem = Index::open_in_memory().unwrap();
        mem.set_setting("k", "v").unwrap();
        mem.reset().unwrap();
        assert_eq!(mem.get_setting("k").unwrap(), None);
    }

    #[test]
    fn load_all_is_fast() {
        let mut ix = Index::open_in_memory().unwrap();
        let entries: Vec<_> = (0..50_000)
            .map(|i| {
                (
                    entry(&format!(r"C:\Users\someone\Pictures\Camera Roll\2024\IMG_{i:06}.jpg"), MediaKind::Photo, 3_000_000, 1_700_000_000 + i),
                    meta(1_600_000_000 + i),
                )
            })
            .collect();
        ix.upsert(&entries).unwrap();
        let t = std::time::Instant::now();
        let all = ix.load_all().unwrap();
        let elapsed = t.elapsed();
        assert_eq!(all.len(), 50_000);
        // Generous bound so debug builds on slow CI pass; release is ~10x faster.
        assert!(elapsed < Duration::from_millis(1500), "load_all took {elapsed:?}");
    }
}
