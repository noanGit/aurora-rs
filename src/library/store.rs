use super::write::{Target, insert_albums, insert_artists, insert_songs};
use super::*;
use crate::state::LibraryCache;
use rusqlite::{OptionalExtension, Result, TransactionBehavior};
use std::io::BufReader;
use std::sync::Weak;

// A cold sync commits each page so it can already be browsed. Only a fully
// fetched catalog may serve as the starting point for an incremental refresh.
const RESET: &str =
    "DELETE FROM credits; DELETE FROM songs; DELETE FROM albums; DELETE FROM artists;";
const SCHEMA: &str = include_str!("schema.sql");
const INDEXES: &str = include_str!("indexes.sql");
const TABLES: [&str; 6] = [
    "albums",
    "songs",
    "artists",
    "album_credits",
    "credits",
    "song_aliases",
];

pub(super) struct AlbumMismatch {
    pub id: String,
    pub declared: i64,
    pub actual: i64,
    pub exists: bool,
}

pub(super) struct Store {
    path: PathBuf,
    db: Connection,
    // Dropped by the UI on refresh, disconnect or cache clear. Check under
    // the SQLite write lock so a late HTTP response cannot overwrite a new sync.
    active: Weak<()>,
}

// Startup and sync can race. Leave WAL before either publishes a long-lived
// reader: SQLite needs exclusive access for the one-time checkpoint and switch.
pub(super) fn open_catalog(path: &Path, flags: OpenFlags, key: Option<&str>) -> Result<Connection> {
    static OPEN: Mutex<()> = Mutex::new(());
    let _guard = OPEN.lock().unwrap();
    let mut db = Connection::open_with_flags(path, flags)?;
    db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA foreign_keys=ON; PRAGMA cache_size=-2048; PRAGMA temp_store=FILE;")?;
    let mode: String = db.query_row("PRAGMA journal_mode=DELETE", [], |r| r.get(0))?;
    if mode != "delete" {
        return Err(rusqlite::Error::InvalidQuery);
    }
    if let Some(key) = key {
        let version: i32 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        match version {
            0 | 3 => (),
            1 | 2 => migrate(&mut db, key)?,
            _ => return Err(rusqlite::Error::InvalidQuery),
        }
    }
    Ok(db)
}

// v1/v2 stored a full serialized copy of every entity. Keep the old tables
// and catalog marker in the same transaction until every record converts.
fn migrate(db: &mut Connection, key: &str) -> Result<()> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let saved: String = tx.query_row("SELECT server_key FROM catalog", [], |r| r.get(0))?;
    if saved != key {
        return Err(rusqlite::Error::InvalidQuery);
    }
    let version: i32 = tx.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if version == 3 {
        return Ok(());
    }
    if !matches!(version, 1 | 2) {
        return Err(rusqlite::Error::InvalidQuery);
    }
    tx.execute_batch(
        "DROP TABLE IF EXISTS credits;
        DROP TABLE IF EXISTS album_credits;
        ALTER TABLE albums RENAME TO old_albums;
        ALTER TABLE songs RENAME TO old_songs;
        ALTER TABLE artists RENAME TO old_artists;",
    )?;
    tx.execute_batch(SCHEMA)?;
    import_rows(&tx, "albums", insert_albums)?;
    import_rows(&tx, "songs", insert_songs)?;
    import_rows(&tx, "artists", insert_artists)?;
    tx.execute_batch(INDEXES)?;
    tx.commit()?;
    // Compaction is optional: lack of scratch space must not hide a valid upgrade.
    let _ = db.execute_batch("VACUUM");
    Ok(())
}

fn import_rows<T: serde::de::DeserializeOwned>(
    db: &Connection,
    table: &str,
    insert: fn(&Connection, &[T], Target) -> Result<()>,
) -> Result<()> {
    let mut stmt = db.prepare(&format!("SELECT data FROM old_{table} ORDER BY pos"))?;
    let rows = stmt.query_map([], |row| {
        let value: String = row.get(0)?;
        serde_json::from_str(&value).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
        })
    })?;
    write_batches(db, rows, Target::Main, insert)?;
    drop(stmt);
    db.execute_batch(&format!("DROP TABLE old_{table}"))
}

// Older versions left the JSON behind. Check its owner without allocating
// another library's worth of songs and albums on the sync thread.
fn legacy_matches(legacy: &Path, key: &str) -> bool {
    #[derive(serde::Deserialize)]
    struct Owner {
        server_key: String,
    }
    let Ok(file) = std::fs::File::open(legacy) else {
        return false;
    };
    serde_json::from_reader::<_, Owner>(BufReader::new(file))
        .is_ok_and(|owner| !key.is_empty() && owner.server_key == key)
}

impl Store {
    pub fn open(legacy: &Path, key: &str, active: Weak<()>) -> Result<Self> {
        let path = legacy.with_extension("sqlite3");
        let db = open_catalog(&path, OpenFlags::default(), Some(key))?;
        let mut store = Self { path, db, active };
        let imported = store.write(|db| {
            let version: i32 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
            if version == 0 {
                db.execute_batch(SCHEMA)?;
                db.execute_batch(INDEXES)?;
            } else if version != 3 {
                return Err(rusqlite::Error::InvalidQuery);
            }
            let meta = db
                .query_row("SELECT server_key, complete FROM catalog", [], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, i32>(1)?))
                })
                .optional()?;
            if let Some((saved, complete)) = meta {
                if saved != key {
                    return Err(rusqlite::Error::InvalidQuery);
                }
                if complete == 1 {
                    return Ok(false);
                }
                db.execute_batch(RESET)?;
                // An explicit clear also invalidates any leftover legacy file.
                if complete == -1 {
                    return Ok(false);
                }
            } else {
                db.execute("INSERT INTO catalog VALUES (?,0)", [key])?;
            }
            if let Ok(file) = std::fs::File::open(legacy)
                && let Ok(cache) = serde_json::from_reader::<_, LibraryCache>(BufReader::new(file))
                && cache.matches_server(key)
                && !cache.songs.is_empty()
            {
                insert_albums(db, &cache.albums, Target::Main)?;
                insert_songs(db, &cache.songs, Target::Main)?;
                db.execute("UPDATE catalog SET complete=1", [])?;
                return Ok(true);
            }
            Ok(false)
        })?;
        // Never unlink the source before commit. Failed cleanup is retried
        // on the next sync, including for previously migrated catalogs.
        if imported || (legacy.is_file() && store.complete()? && legacy_matches(legacy, key)) {
            let _ = std::fs::remove_file(legacy);
        }
        Ok(store)
    }

    fn write<T>(&mut self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if self.active.strong_count() == 0 {
            return Err(rusqlite::Error::InvalidQuery);
        }
        let value = f(&tx)?;
        if self.active.strong_count() == 0 {
            return Err(rusqlite::Error::InvalidQuery);
        }
        tx.commit()?;
        Ok(value)
    }

    pub fn view(&self) -> Result<Arc<Library>> {
        Library::open(&self.path).map(Arc::new)
    }

    pub fn artists(&mut self, artists: &[Artist]) -> Result<()> {
        self.write(|db| {
            db.execute("DELETE FROM artists", [])?;
            insert_artists(db, artists, Target::Main)
        })
    }

    pub fn complete(&self) -> Result<bool> {
        self.db
            .query_row("SELECT complete=1 FROM catalog", [], |r| r.get(0))
    }

    // Keep network waits outside the main database's write transaction. An
    // abandoned snapshot disappears with this connection or the next scan.
    pub fn begin_snapshot(&mut self) -> Result<()> {
        // An empty filename gives this connection a private temporary file.
        // Reuse the catalog schema, without its secondary search indexes.
        if self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_database_list WHERE name='stage')",
            [],
            |r| r.get::<_, bool>(0),
        )? {
            self.db.execute_batch("DETACH stage")?;
        }
        self.db.execute_batch("ATTACH '' AS stage")?;
        self.db.execute_batch(&SCHEMA.replace("main.", "stage."))?;
        self.db.execute_batch(
            "CREATE UNIQUE INDEX stage.album_id ON albums(id);
            CREATE UNIQUE INDEX stage.song_id ON songs(id);
            CREATE UNIQUE INDEX stage.artist_id ON artists(id);",
        )
    }

    pub fn stage(&mut self, albums: &[Album], songs: &[Song]) -> Result<()> {
        let tx = self.db.transaction()?;
        insert_albums(&tx, albums, Target::Stage)?;
        insert_songs(&tx, songs, Target::Stage)?;
        tx.commit()
    }

    // search3 can return a successful but incomplete result, for example
    // when an empty query isn't supported. Do not interpret that as deletion.
    pub fn snapshot_consistent(&self) -> Result<bool> {
        self.db.query_row(
            // Balance each album's declared count against its actual tracks in
            // one disk-backed grouping, not a scan of all tracks per album.
            "WITH counts(album_id, delta) AS (
                 SELECT id, -song_count FROM stage.albums
                 UNION ALL
                 SELECT album_id, 1 FROM stage.songs
             ) SELECT NOT EXISTS (
                 SELECT 1 FROM counts WHERE album_id <> ''
                 GROUP BY album_id HAVING sum(delta) <> 0
             )",
            [],
            |r| r.get(0),
        )
    }

    // Some servers report a stale album song count in getAlbumList2 while
    // search3 still returns the actual available tracks. Surface what differs
    // so the sync worker can verify those albums through getAlbum instead of
    // rejecting the whole scan or deleting songs blindly.
    pub fn snapshot_mismatches(&self) -> Result<Vec<AlbumMismatch>> {
        let mut stmt = self.db.prepare_cached(
            "SELECT a.id, a.song_count,
                    (SELECT COUNT(*) FROM stage.songs s WHERE s.album_id = a.id), 1
             FROM stage.albums a
             WHERE a.song_count <> (
                 SELECT COUNT(*) FROM stage.songs s WHERE s.album_id = a.id
             )
             UNION ALL
             SELECT s.album_id, 0, COUNT(*), 0
             FROM stage.songs s
             WHERE s.album_id <> ''
               AND NOT EXISTS (SELECT 1 FROM stage.albums a WHERE a.id = s.album_id)
             GROUP BY s.album_id",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(AlbumMismatch {
                id: row.get(0)?,
                declared: row.get(1)?,
                actual: row.get(2)?,
                exists: row.get::<_, i64>(3)? != 0,
            })
        })?;
        rows.collect()
    }

    pub fn replace_staged_album(&mut self, album: &Album, songs: &[Song]) -> Result<()> {
        let mut album = album.clone();
        album.song_count = songs.len() as i32;
        self.write(|db| {
            let id = album.id.as_str();
            db.execute(
                "DELETE FROM stage.song_aliases
                 WHERE song_pos IN (SELECT pos FROM stage.songs WHERE album_id = ?1)",
                [id],
            )?;
            db.execute(
                "DELETE FROM stage.credits
                 WHERE song_pos IN (SELECT pos FROM stage.songs WHERE album_id = ?1)",
                [id],
            )?;
            db.execute("DELETE FROM stage.songs WHERE album_id = ?1", [id])?;
            db.execute(
                "DELETE FROM stage.album_credits
                 WHERE album_pos IN (SELECT pos FROM stage.albums WHERE id = ?1)",
                [id],
            )?;
            db.execute("DELETE FROM stage.albums WHERE id = ?1", [id])?;
            insert_albums(db, std::slice::from_ref(&album), Target::Stage)?;
            insert_songs(db, songs, Target::Stage)
        })
    }

    /// Trust the songs already staged for this album and update its count.
    /// If the album was missing from the list fetch, recreate it from its songs.
    pub fn normalize_staged_album(&mut self, id: &str) -> Result<()> {
        self.write(|db| {
            let changed = db.execute(
                "UPDATE stage.albums
                 SET song_count = (SELECT COUNT(*) FROM stage.songs WHERE album_id = ?1)
                 WHERE id = ?1",
                [id],
            )?;
            if changed == 0 {
                db.execute(
                    "INSERT INTO stage.albums(
                         id, name, artist, name_key, song_count, artist_id, cover_art,
                         duration, year, release_date, original_release_date, genre,
                         starred, created, play_count)
                     SELECT album_id,
                            CASE WHEN trim(album) <> '' THEN album ELSE 'Unknown Album' END,
                            MIN(artist), lower(trim(CASE WHEN trim(album) <> '' THEN album ELSE 'Unknown Album' END)),
                            COUNT(*), MIN(artist_id), MIN(cover_art),
                            SUM(duration), MAX(year), '', '', MIN(genre),
                            MIN(starred), MIN(created), 0
                     FROM stage.songs
                     WHERE album_id = ?1
                     GROUP BY album_id",
                    [id],
                )?;
            }
            Ok(())
        })
    }

    pub fn commit_additions(&mut self, artists: &[Artist]) -> Result<()> {
        self.write(|db| {
            merge(db, "albums", insert_albums)?;
            merge(db, "songs", insert_songs)?;
            insert_artists(db, artists, Target::Merge)
        })
    }

    pub fn commit_snapshot(&mut self, artists: &[Artist]) -> Result<bool> {
        self.write(|db| {
            insert_artists(db, artists, Target::Stage)?;
            let mut changed = false;
            for table in TABLES {
                if differs(db, table)? {
                    changed = true;
                    break;
                }
            }
            if changed {
                db.execute_batch(RESET)?;
                for table in TABLES {
                    db.execute_batch(&format!(
                        "INSERT INTO main.{table} SELECT * FROM stage.{table}"
                    ))?;
                }
            }
            // Unlike a partial cold load, a verified empty snapshot is final.
            db.execute("UPDATE catalog SET complete=1 WHERE complete<>1", [])?;
            Ok(changed)
        })
    }

    pub fn known_album(&self, album: &Album) -> Result<bool> {
        if album.id.is_empty() {
            return Ok(false);
        }
        // Compare identity fields only. Servers can keep reporting a stale
        // songCount for an album whose tracks were already reconciled; treating
        // that as a new album would refetch it on every incremental check.
        self.db
            .prepare_cached("SELECT EXISTS(SELECT 1 FROM albums WHERE id=? AND name=? AND artist=?)")?
            .query_row(params![album.id, album.name, album.artist], |r| r.get(0))
    }

    pub fn page(&mut self, albums: &[Album], songs: &[Song], incremental: bool) -> Result<()> {
        self.write(|db| {
            let target = if incremental {
                Target::Merge
            } else {
                Target::Main
            };
            insert_albums(db, albums, target)?;
            insert_songs(db, songs, target)
        })
    }

    #[cfg(test)]
    pub fn finish(&mut self) -> Result<()> {
        // Some servers list albums but return no tracks from search3. The next
        // full sync must reset those albums instead of appending duplicates.
        self.write(|db| {
            db.execute(
                "UPDATE catalog SET complete=1 WHERE EXISTS(SELECT 1 FROM songs)",
                [],
            )?;
            Ok(())
        })
    }
}

// Include positions and the ordered credit rows, not just remote IDs. Every
// table has a primary key, so equal counts plus one set difference suffice.
fn differs(db: &Connection, table: &str) -> Result<bool> {
    db.query_row(
        &format!(
            "SELECT (SELECT count(*) FROM stage.{table}) <> (SELECT count(*) FROM main.{table})
             OR EXISTS (SELECT * FROM stage.{table} EXCEPT SELECT * FROM main.{table} ORDER BY 1)"
        ),
        [],
        |r| r.get(0),
    )
}

fn merge<T: Record>(
    db: &Connection,
    table: &str,
    insert: fn(&Connection, &[T], Target) -> Result<()>,
) -> Result<()> {
    let mut stmt = db.prepare(&format!("SELECT * FROM stage.{table} ORDER BY pos"))?;
    let rows = stmt.query_map([], |r| T::read(db, r, "stage"))?;
    write_batches(db, rows, Target::Merge, insert)
}

// Keep a bounded working set while reusing the same prepared statements per batch.
fn write_batches<T>(
    db: &Connection,
    mut rows: impl Iterator<Item = Result<T>>,
    target: Target,
    insert: fn(&Connection, &[T], Target) -> Result<()>,
) -> Result<()> {
    loop {
        let batch = rows.by_ref().take(256).collect::<Result<Vec<_>>>()?;
        if batch.is_empty() {
            return Ok(());
        }
        insert(db, &batch, target)?;
    }
}

// Never unlink an open database or its journal. Keep the identity row
// but return its payload pages to the filesystem on explicit cache clear.
pub fn clear(path: &Path) -> Result<()> {
    let mut db = open_catalog(path, OpenFlags::SQLITE_OPEN_READ_WRITE, None)?;
    let tx = db.transaction()?;
    tx.execute_batch(RESET)?;
    tx.execute("UPDATE catalog SET complete=-1", [])?;
    tx.commit()?;
    db.execute_batch("VACUUM")
}
