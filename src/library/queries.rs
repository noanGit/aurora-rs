use super::*;
use crate::state::SuggestionKind;
use rusqlite::OptionalExtension;

impl Library {
    fn lookup<T: Record>(&self, sql: &str, key: &str) -> Option<T> {
        self.read(|db| Ok(items(db, sql, [key])?.pop()))
    }

    pub fn song(&self, id: &str) -> Option<Song> {
        self.lookup("SELECT * FROM songs WHERE id = ? ORDER BY pos LIMIT 1", id)
    }

    pub fn album(&self, id: &str) -> Option<Album> {
        self.lookup("SELECT * FROM albums WHERE id = ? ORDER BY pos LIMIT 1", id)
    }

    pub fn artist(&self, id: &str) -> Option<Artist> {
        self.lookup(
            "SELECT * FROM artists WHERE id = ? ORDER BY pos LIMIT 1",
            id,
        )
    }

    pub fn artist_detail(&self, id: &str) -> Option<crate::model::ArtistWithAlbums> {
        let artist = self.artist(id)?;
        let albums = self.read(|db| {
            items(
                db,
                "SELECT * FROM albums WHERE artist_id = NULLIF(?1, '') OR pos IN (
                    SELECT album_pos FROM album_credits WHERE artist_id = NULLIF(?1, '')
                 ) ORDER BY pos",
                [id],
            )
        });
        Some(crate::model::ArtistWithAlbums { artist, albums })
    }

    pub fn song_named(&self, title: &str) -> Option<Song> {
        self.lookup(
            "SELECT * FROM songs WHERE title_key = ? ORDER BY pos LIMIT 1",
            &title.trim().to_lowercase(),
        )
    }

    pub fn artist_named(&self, name: &str) -> Option<Artist> {
        self.lookup(
            "SELECT * FROM artists WHERE name_key = ? ORDER BY pos LIMIT 1",
            &name.trim().to_lowercase(),
        )
    }

    pub fn album_named(&self, name: &str, artist: &str) -> Option<Album> {
        let artist = artist.trim().to_lowercase();
        self.read(|db| {
            let albums: Vec<Album> = items(
                db,
                "SELECT * FROM albums WHERE name_key = ? ORDER BY pos",
                [name.trim().to_lowercase()],
            )?;
            let mut first = None;
            for album in albums {
                let credit = album.artist.trim().to_lowercase();
                if artist.contains(&credit) || credit.contains(&artist) {
                    return Ok(Some(album));
                }
                first.get_or_insert(album);
            }
            Ok(first)
        })
    }

    pub fn artist_id(&self, name: &str) -> String {
        self.read(|db| {
            db.prepare_cached("SELECT id FROM artists WHERE name_key = ? ORDER BY pos LIMIT 1")?
                .query_row([name.trim().to_lowercase()], |row| row.get(0))
                .optional()
        })
        .unwrap_or_default()
    }

    pub fn album_songs(&self, album_id: &str) -> Vec<Song> {
        if album_id.is_empty() {
            return Vec::new();
        }
        self.read(|db| {
            items(
                db,
                "SELECT * FROM songs WHERE album_id = ? ORDER BY pos",
                [album_id],
            )
        })
    }

    pub fn artist_songs(&self, artist: &Artist) -> Vec<Song> {
        self.background_read(|db| {
            // A song can match multiple credits. Select its position only once.
            items(
                db,
                "SELECT * FROM songs WHERE pos IN (
                    SELECT pos FROM songs WHERE artist_id = NULLIF(?1, '')
                    UNION ALL SELECT pos FROM songs WHERE artist = NULLIF(?2, '') COLLATE NOCASE
                    UNION ALL SELECT song_pos FROM credits WHERE artist_id = NULLIF(?1, '')
                    UNION ALL SELECT song_pos FROM credits WHERE name = NULLIF(?2, '') COLLATE NOCASE
                    UNION ALL SELECT song_pos FROM song_aliases WHERE artist_id = NULLIF(?1, '')
                    UNION ALL SELECT song_pos FROM song_aliases WHERE name = NULLIF(?2, '') COLLATE NOCASE
                 ) ORDER BY pos",
                params![artist.id.trim(), artist.name.trim()],
            )
        })
    }

    pub fn radio(&self, song: &Song) -> Vec<Song> {
        self.read(|db| {
            items(
                db,
                "SELECT * FROM songs WHERE id <> ?1 AND id <> '' AND (
                    artist_id = NULLIF(?2, '') OR artist = NULLIF(?3, '') COLLATE NOCASE
                    OR genre = NULLIF(?4, '') COLLATE NOCASE
                 ) ORDER BY pos LIMIT 24",
                params![song.id, song.artist_id, song.artist, song.genre],
            )
        })
    }

    pub fn album_seed(&self, album: &Album) -> Option<Song> {
        self.read(|db| {
            Ok(items(
                db,
                "SELECT * FROM songs WHERE album_id = ?1 OR album = NULLIF(?2, '')
                 ORDER BY pos LIMIT 1",
                params![album.id, album.name],
            )?
            .pop())
        })
    }

    pub(super) fn query_genres(&self) -> Vec<(String, i32)> {
        self.read(|db| {
            // Keep the first spelling in library order for each folded genre.
            let mut stmt = db.prepare_cached(
                "SELECT s.genre, g.total FROM (
                    SELECT genre_key, MIN(pos) AS first_pos, COUNT(*) AS total
                    FROM songs WHERE genre_key <> '' GROUP BY genre_key
                 ) g JOIN songs s ON s.pos = g.first_pos ORDER BY g.genre_key",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok((row.get::<_, String>(0)?.trim().to_owned(), row.get(1)?))
            })?;
            rows.collect()
        })
    }

    pub fn genre_songs(&self, genre: &str) -> Vec<Song> {
        self.background_read(|db| {
            items(
                db,
                "SELECT * FROM songs WHERE genre_key = ? ORDER BY pos",
                [genre.trim().to_lowercase()],
            )
        })
    }

    pub fn visit_suggestions(&self, mut add: impl FnMut(&str, &[&str], SuggestionKind, &str)) {
        // Borrow text directly from SQLite while the row is current.
        fn field<'a>(row: &'a rusqlite::Row<'_>, i: usize) -> rusqlite::Result<&'a str> {
            let value = row.get_ref(i)?;
            value.as_str().map_err(|error| {
                rusqlite::Error::FromSqlConversionFailure(i, value.data_type(), Box::new(error))
            })
        }

        self.background_read(|db| {
            let mut artists = db.prepare_cached("SELECT name, id FROM artists ORDER BY pos")?;
            let mut rows = artists.query([])?;
            while let Some(row) = rows.next()? {
                add(field(row, 0)?, &[], SuggestionKind::Artist, field(row, 1)?);
            }
            let mut albums =
                db.prepare_cached("SELECT name, artist, id FROM albums ORDER BY pos")?;
            let mut rows = albums.query([])?;
            while let Some(row) = rows.next()? {
                add(
                    field(row, 0)?,
                    &[field(row, 1)?],
                    SuggestionKind::Album,
                    field(row, 2)?,
                );
            }
            let mut songs =
                db.prepare_cached("SELECT title, artist, album, id FROM songs ORDER BY pos")?;
            let mut rows = songs.query([])?;
            while let Some(row) = rows.next()? {
                add(
                    field(row, 0)?,
                    &[field(row, 1)?, field(row, 2)?],
                    SuggestionKind::Song,
                    field(row, 3)?,
                );
            }
            Ok(())
        });
    }
}
