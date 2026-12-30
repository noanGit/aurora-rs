//! Per-account snapshots. The empty ID holds the list (including a known-empty
//! list); every other row can be fetched independently, in playlist order.
use crate::model::{Playlist, PlaylistWithSongs};
use rusqlite::{Connection, OpenFlags, Result, params};
use std::path::{Path, PathBuf};

static WRITER: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[derive(Clone)]
pub(super) struct Cache {
    path: PathBuf,
    key: String,
}

impl Cache {
    pub(super) fn new(legacy: &Path, key: &str) -> Self {
        Self {
            path: legacy.with_extension("playlists.sqlite3"),
            key: key.to_owned(),
        }
    }

    pub(super) fn publish(
        &self,
        active: &std::sync::Weak<()>,
        write: impl FnOnce(&Self) -> Result<()>,
    ) {
        let _guard = WRITER.lock().unwrap();
        if active.strong_count() > 0 {
            let _ = write(self);
        }
    }

    fn read<T: serde::de::DeserializeOwned>(&self, id: &str) -> Option<T> {
        let db = Connection::open_with_flags(&self.path, OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
        db.execute_batch("PRAGMA trusted_schema=OFF;").ok()?;
        let mut stmt = db
            .prepare("SELECT data FROM snapshots WHERE server_key=? AND id=?")
            .ok()?;
        let mut rows = stmt.query(params![self.key, id]).ok()?;
        let row = rows.next().ok()??;
        serde_json::from_slice(row.get_ref(0).ok()?.as_bytes().ok()?).ok()
    }

    pub(super) fn list(&self) -> Option<Vec<Playlist>> {
        self.read("")
    }

    pub(super) fn detail(&self, id: &str) -> Option<PlaylistWithSongs> {
        self.read::<PlaylistWithSongs>(id)
            .filter(|item| !id.is_empty() && item.playlist.id == id)
    }

    fn writer(&self) -> Result<Connection> {
        let db = Connection::open(&self.path)?;
        db.execute_batch(
            "PRAGMA trusted_schema=OFF;
             CREATE TABLE IF NOT EXISTS snapshots (
                server_key TEXT NOT NULL, id TEXT NOT NULL,
                changed TEXT NOT NULL, song_count INTEGER NOT NULL,
                data TEXT NOT NULL, PRIMARY KEY(server_key, id)
             );",
        )?;
        Ok(db)
    }

    pub(super) fn save_list(&self, items: &[Playlist]) -> Result<()> {
        let data = encode(items)?;
        let mut db = self.writer()?;
        let tx = db.transaction()?;
        tx.execute(
            "INSERT OR REPLACE INTO snapshots(server_key,id,changed,song_count,data)
             VALUES (?, '', '', 0, ?)",
            params![self.key, data],
        )?;
        // Compare only summary fields, without decoding any song vectors.
        tx.execute(
            "DELETE FROM snapshots WHERE server_key=? AND id<>'' AND
             (id, changed, song_count) NOT IN (
                SELECT value->>'id', value->>'changed', value->>'songCount' FROM json_each(?)
             )",
            params![self.key, data],
        )?;
        tx.commit()
    }

    pub(super) fn save_detail(&self, item: &PlaylistWithSongs) -> Result<()> {
        let p = &item.playlist;
        if p.id.is_empty() {
            return Err(rusqlite::Error::InvalidQuery);
        }
        self.writer()?.execute(
            "INSERT OR REPLACE INTO snapshots(server_key,id,changed,song_count,data)
             VALUES (?, ?, ?, ?, ?)",
            params![self.key, p.id, p.changed, p.song_count, encode(item)?],
        )?;
        Ok(())
    }

    pub(super) fn invalidate(&self, id: Option<&str>) -> Result<()> {
        let _guard = WRITER.lock().unwrap();
        self.writer()?.execute(
            "DELETE FROM snapshots WHERE server_key=? AND (id='' OR id=?)",
            params![self.key, id],
        )?;
        Ok(())
    }
}

fn encode<T: serde::Serialize + ?Sized>(value: &T) -> Result<String> {
    serde_json::to_string(value).map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))
}

pub(super) fn clear(path: &Path) -> Result<()> {
    let _guard = WRITER.lock().unwrap();
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    db.execute_batch("PRAGMA trusted_schema=OFF; DROP TABLE IF EXISTS snapshots; VACUUM;")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Song;

    fn fixture(name: &str) -> Cache {
        let path = PathBuf::from("target").join(format!("aurora-{name}-{}", std::process::id()));
        let cache = Cache::new(&path, "server/alice");
        let _ = std::fs::remove_file(&cache.path);
        cache
    }

    fn detail(id: &str) -> PlaylistWithSongs {
        PlaylistWithSongs {
            playlist: Playlist {
                id: id.into(),
                changed: "v1".into(),
                song_count: 3,
                ..Default::default()
            },
            entries: ["b", "a", "b"]
                .map(|id| Song {
                    id: id.into(),
                    ..Default::default()
                })
                .into(),
        }
    }

    #[test]
    fn snapshots_survive_reopen_and_preserve_duplicates_only_for_their_account() {
        let cache = fixture("playlist-reopen");
        let item = detail("mix");
        assert!(cache.list().is_none());
        cache
            .save_list(std::slice::from_ref(&item.playlist))
            .unwrap();
        cache.save_detail(&item).unwrap();
        let other = Cache {
            key: "server/bob".into(),
            ..cache.clone()
        };
        assert!(other.list().is_none());
        assert!(other.detail("mix").is_none());
        other.save_list(&[]).unwrap();
        assert!(other.list().unwrap().is_empty());
        assert_eq!(cache.list().unwrap()[0].id, "mix");
        let saved = cache.detail("mix").unwrap();
        let ids: Vec<_> = saved.entries.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, ["b", "a", "b"]);
        clear(&cache.path).unwrap();
        assert!(cache.list().is_none());
        assert!(cache.detail("mix").is_none());
        std::fs::remove_file(cache.path).unwrap();
    }

    #[test]
    fn list_refresh_and_mutation_evict_only_affected_details() {
        let cache = fixture("playlist-refresh");
        for id in ["removed", "changed", "resized", "edited", "stable"] {
            cache.save_detail(&detail(id)).unwrap();
        }
        let mut list = ["changed", "resized", "edited", "stable"].map(|id| detail(id).playlist);
        list[0].changed = "v2".into();
        list[1].song_count += 1;
        cache.save_list(&list).unwrap();
        for id in ["removed", "changed", "resized"] {
            assert!(cache.detail(id).is_none());
        }
        assert!(cache.detail("edited").is_some());
        cache.invalidate(Some("edited")).unwrap();
        assert!(cache.list().is_none());
        assert!(cache.detail("edited").is_none());
        assert!(cache.detail("stable").is_some());
        std::fs::remove_file(cache.path).unwrap();
    }
}
