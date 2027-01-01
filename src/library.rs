//! Disk-backed music catalog. The sync worker owns writes. A published view
//! holds counts and at most one decoded page per list, not a Vec of every song.
mod queries;
mod records;
pub(crate) mod search;
mod store;
mod sync;
#[cfg(test)]
mod tests;
mod write;

use crate::model::{Album, Artist, Song};
use crate::state::{SongSort, SongSortColumn, SongSortDir};
use records::Record;
use rusqlite::{Connection, OpenFlags, params};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
pub use store::clear;
pub use sync::{Schedule, Sync as Prefetch};

fn items<T: Record>(
    db: &Connection,
    sql: &str,
    params: impl rusqlite::Params,
) -> rusqlite::Result<Vec<T>> {
    db.prepare_cached(sql)?
        .query_map(params, |row| T::read(db, row, "main"))?
        .collect()
}

fn reader(path: &Path) -> rusqlite::Result<Connection> {
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.execute_batch("PRAGMA trusted_schema = OFF; PRAGMA cache_size = -1024;")?;
    Ok(db)
}

type Page<K, T> = Mutex<Option<(K, Arc<Vec<T>>)>>;
type SongKey = (usize, usize, Option<SongSort>, u64);

#[derive(Default)]
pub struct Library {
    path: PathBuf,
    db: Option<Mutex<Connection>>,
    counts: [usize; 3],
    complete: bool,
    songs: Page<SongKey, Song>,
    rated_rev: Mutex<Option<u64>>,
    albums: Page<(usize, usize), Album>,
    artists: Page<(usize, usize), Artist>,
    genres: OnceLock<Vec<(String, i32)>>,
}

impl Library {
    /// Before the ping returns, publish only a finished, matching catalog.
    /// Upgrade the schema and journal without creating a DB or resetting a partial sync.
    pub(crate) fn cached(legacy: &Path, key: &str) -> Option<Arc<Self>> {
        let path = legacy.with_extension("sqlite3");
        drop(store::open_catalog(&path, OpenFlags::SQLITE_OPEN_READ_WRITE, Some(key)).ok()?);
        let view = Self::open(&path).ok()?;
        let ready = view.complete && view.read(|db| {
            db.query_row(
                "SELECT server_key=? AND (SELECT user_version FROM pragma_user_version)=3 FROM catalog",
                [key],
                |r| r.get::<_, bool>(0),
            )
        });
        ready.then(|| Arc::new(view))
    }

    fn open(path: &Path) -> rusqlite::Result<Self> {
        let db = reader(path)?;
        let (counts, complete) = db.query_row(
            "SELECT (SELECT count(*) FROM songs), (SELECT count(*) FROM albums),
                    (SELECT count(*) FROM artists), complete=1 FROM catalog",
            [],
            |r| {
                Ok((
                    [
                        r.get::<_, i64>(0)? as usize,
                        r.get::<_, i64>(1)? as usize,
                        r.get::<_, i64>(2)? as usize,
                    ],
                    r.get(3)?,
                ))
            },
        )?;
        Ok(Self {
            path: path.into(),
            db: Some(Mutex::new(db)),
            complete,
            counts,
            ..Self::default()
        })
    }
    pub fn complete(&self) -> bool {
        self.complete
    }

    pub fn song_count(&self) -> usize {
        self.counts[0]
    }
    pub fn album_count(&self) -> usize {
        self.counts[1]
    }
    pub fn artist_count(&self) -> usize {
        self.counts[2]
    }

    pub fn genres(&self) -> Vec<(String, i32)> {
        self.genres.get_or_init(|| self.query_genres()).clone()
    }

    // No DB until a server-scoped view has arrived. Long scans never lock
    // the UI connection or evict its hot pages and prepared statements.
    fn read<T: Default>(&self, f: impl FnOnce(&Connection) -> rusqlite::Result<T>) -> T {
        let Some(db) = &self.db else {
            return T::default();
        };
        f(&db.lock().unwrap()).unwrap_or_else(read_error)
    }

    fn background_read<T: Default>(&self, f: impl FnOnce(&Connection) -> rusqlite::Result<T>) -> T {
        if self.db.is_none() {
            return T::default();
        }
        reader(&self.path)
            .and_then(|db| {
                let tx = db.unchecked_transaction()?;
                f(&tx)
            })
            .unwrap_or_else(read_error)
    }

    fn page<K: Eq, T>(
        &self,
        cache: &Page<K, T>,
        key: K,
        load: impl FnOnce(&Connection) -> rusqlite::Result<Vec<T>>,
    ) -> Arc<Vec<T>> {
        let mut slot = cache.lock().unwrap();
        if let Some((old, rows)) = &*slot
            && old == &key
        {
            return rows.clone();
        }
        let Some(rows) = self.read(|db| load(db).map(Some)) else {
            return Arc::default();
        };
        let rows = Arc::new(rows);
        *slot = Some((key, rows.clone()));
        rows
    }

    pub fn album_page(&self, start: usize, end: usize) -> Arc<Vec<Album>> {
        self.page(&self.albums, (start, end), |db| {
            items(
                db,
                "SELECT * FROM albums WHERE pos > ? AND pos <= ? ORDER BY pos",
                [start as i64, end as i64],
            )
        })
    }

    pub fn artist_page(&self, start: usize, end: usize) -> Arc<Vec<Artist>> {
        self.page(&self.artists, (start, end), |db| {
            items(
                db,
                "SELECT * FROM artists WHERE pos > ? AND pos <= ? ORDER BY pos",
                [start as i64, end as i64],
            )
        })
    }

    pub fn song_page(
        &self,
        start: usize,
        end: usize,
        sort: Option<SongSort>,
        ratings_rev: u64,
        ratings: &HashMap<String, i32>,
    ) -> Arc<Vec<Song>> {
        self.page(&self.songs, (start, end, sort, ratings_rev), |db| {
            let Some(sort) = sort else {
                return items(
                    db,
                    "SELECT * FROM songs WHERE pos > ? AND pos <= ? ORDER BY pos",
                    [start as i64, end as i64],
                );
            };
            let mut source = "songs";
            let column = match sort.column {
                SongSortColumn::Title => "title_key",
                SongSortColumn::Album => "album_key",
                SongSortColumn::Artist => "artist_key",
                SongSortColumn::Duration => "duration",
                SongSortColumn::Rating if ratings.is_empty() => "rating",
                SongSortColumn::Rating => {
                    // Build an indexed projection only once per local rating change.
                    // TEMP is private to this UI connection and never alters the catalog.
                    let mut revision = self.rated_rev.lock().unwrap();
                    if *revision != Some(ratings_rev) {
                        let tx = db.unchecked_transaction()?;
                        tx.execute_batch(
                            "DROP TABLE IF EXISTS temp.rated;
                             CREATE TEMP TABLE rated(pos INTEGER PRIMARY KEY, rating INTEGER);
                             INSERT INTO rated SELECT pos, rating FROM songs;"
                        )?;
                        {
                            let mut update = tx.prepare(
                                "UPDATE rated SET rating = ? WHERE pos IN (SELECT pos FROM songs WHERE id = ?)"
                            )?;
                            for (id, rating) in ratings { update.execute(params![rating, id])?; }
                        }
                        tx.execute_batch("CREATE INDEX temp.rated_order ON rated(rating)")?;
                        tx.commit()?;
                        *revision = Some(ratings_rev);
                    }
                    source = "temp.rated";
                    "rating"
                }
            };
            // Sort positions only, then fetch the selected payloads. Equal
            // keys retain catalog order in both directions, just like stable sort.
            let dir = if sort.dir == SongSortDir::Asc { "ASC" } else { "DESC" };
            let sql = format!("SELECT songs.* FROM (
                SELECT pos, {column} AS sort_key FROM {source}
                ORDER BY sort_key {dir}, pos LIMIT ? OFFSET ?
            ) page JOIN songs USING(pos) ORDER BY page.sort_key {dir}, page.pos");
            items(db, &sql, [end.saturating_sub(start) as i64, start as i64])
        })
    }

    pub fn visit_plays(&self, mut add: impl FnMut(&str, i32)) {
        self.background_read(|db| {
            let mut stmt = db.prepare("SELECT artist, plays FROM songs ORDER BY pos")?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                add(&row.get::<_, String>(0)?, row.get(1)?);
            }
            Ok(())
        });
    }

    pub fn visit_titles(&self, mut add: impl FnMut(&str, &str)) {
        self.background_read(|db| {
            let mut stmt = db.prepare(
                "SELECT name,artist FROM albums UNION ALL SELECT album,artist FROM songs",
            )?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                add(&row.get::<_, String>(0)?, &row.get::<_, String>(1)?);
            }
            Ok(())
        });
    }

    pub fn generate_mixes(
        &self,
        prefs: &crate::model::MixPreferences,
        newest: &[Album],
        recent: &[Album],
        frequent: &[Album],
        seed: &str,
        favorites: Option<&std::collections::HashSet<String>>,
        excluded_artists: &[crate::model::ArtistRef],
    ) -> Option<Vec<crate::state::Mix>> {
        let mixes = self.background_read(|db| {
            let mut mixes = crate::discover::generate_from_catalog(
                Self::mix_candidates(db, favorites, excluded_artists)?,
                |pos| Self::song_at(db, pos),
                prefs,
                newest,
                recent,
                frequent,
                seed,
            );
            for mix in &mut mixes {
                let mut cover = String::new();
                for artist in &mix.cover_candidates {
                    if artist.id.trim().is_empty() {
                        continue;
                    }
                    let row: Option<String> = db
                        .query_row(
                            "SELECT cover_art FROM artists WHERE id = ?1 LIMIT 1",
                            [artist.id.trim()],
                            |r| r.get(0),
                        )
                        .ok();
                    if let Some(c) = row {
                        if !c.trim().is_empty() {
                            cover = c;
                            break;
                        }
                    }
                }
                if cover.is_empty() {
                    cover = mix.songs.first().map(|s| s.cover_id()).unwrap_or_default();
                }
                mix.cover_artist_cover = cover;
            }
            Ok(Some(mixes))
        });
        // Release startup allocations promptly, even if playback prevents idle.
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        {
            static TRIM: std::sync::Once = std::sync::Once::new();
            TRIM.call_once(crate::idle_memory::trim);
        }
        mixes
    }

    fn mix_candidates(
        db: &Connection,
        favorites: Option<&std::collections::HashSet<String>>,
        excluded_artists: &[crate::model::ArtistRef],
    ) -> rusqlite::Result<Vec<crate::discover::Candidate>> {
        // Ranking uses only the primary artist. Don't hydrate every credit
        // list and playback field during the full-library scan.
        let mut stmt = db.prepare("SELECT pos,id,title,album,album_id,artist,artist_id,genre,plays,rating,starred,path FROM songs ORDER BY pos")?;
        let rows = stmt.query_map([], |row| {
            let song=Song {
                id:row.get(1)?,title:row.get(2)?,album:row.get(3)?,album_id:row.get(4)?,artist:row.get(5)?,artist_id:row.get(6)?,genre:row.get(7)?,play_count:row.get(8)?,user_rating:row.get(9)?,starred:row.get(10)?,path:row.get(11)?,..Default::default()
            };
            Ok((row.get::<_, i64>(0)?, song))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (pos, song) = row?;
            if song.matches_suggested_less(excluded_artists) {
                continue;
            }
            let mut candidate = crate::discover::Candidate::new(pos, &song);
            if let Some(set) = favorites {
                candidate.set_starred(set.contains(&song.id));
            }
            out.push(candidate);
        }
        Ok(out)
    }

    fn song_at(db: &Connection, pos: i64) -> Option<Song> {
        db.prepare_cached("SELECT * FROM songs WHERE pos=?")
            .and_then(|mut s| s.query_row([pos], |row| Song::read(db, row, "main")))
            .ok()
    }
}

fn read_error<T: Default>(error: rusqlite::Error) -> T {
    eprintln!("Library read failed: {error}");
    T::default()
}
