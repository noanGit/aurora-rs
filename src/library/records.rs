use crate::model::{Album, Artist, ArtistRef, ReplayGainInfo, Song};
use rusqlite::{Connection, Result, Row};

pub(super) trait Record: Sized {
    fn read(db: &Connection, row: &Row<'_>, schema: &str) -> Result<Self>;
}

fn credits(db: &Connection, sql: &str, pos: i64) -> Result<Vec<ArtistRef>> {
    let mut stmt = db.prepare_cached(sql)?;
    let refs = stmt.query_map([pos], |row| {
        Ok(ArtistRef {
            id: row.get(0)?,
            name: row.get(1)?,
        })
    })?;
    refs.collect()
}

impl Record for Song {
    fn read(db: &Connection, row: &Row<'_>, schema: &str) -> Result<Self> {
        let sql = format!(
            "SELECT artist_id, name FROM {schema}.credits WHERE song_pos = ? ORDER BY ordinal"
        );
        let track_gain: Option<f64> = row.get("track_gain")?;
        let album_gain: Option<f64> = row.get("album_gain")?;
        Ok(Self {
            id: row.get("id")?,
            title: row.get("title")?,
            album: row.get("album")?,
            album_id: row.get("album_id")?,
            artist: row.get("artist")?,
            artist_id: row.get("artist_id")?,
            artists: credits(db, &sql, row.get("pos")?)?,
            track: row.get("track")?,
            disc_number: row.get("disc_number")?,
            year: row.get("year")?,
            genre: row.get("genre")?,
            cover_art: row.get("cover_art")?,
            duration: row.get("duration")?,
            bit_rate: row.get("bit_rate")?,
            suffix: row.get("suffix")?,
            content_type: row.get("content_type")?,
            size: row.get("size")?,
            path: row.get("path")?,
            play_count: row.get("plays")?,
            user_rating: row.get("rating")?,
            starred: row.get("starred")?,
            created: row.get("created")?,
            replay_gain: track_gain.zip(album_gain).map(|(track_gain, album_gain)| {
                ReplayGainInfo {
                    track_gain,
                    album_gain,
                }
            }),
            preview_url: String::new(),
        })
    }
}

impl Record for Album {
    fn read(db: &Connection, row: &Row<'_>, schema: &str) -> Result<Self> {
        let sql = format!(
            "SELECT artist_id, name FROM {schema}.album_credits WHERE album_pos = ? ORDER BY ordinal"
        );
        Ok(Self {
            id: row.get("id")?,
            name: row.get("name")?,
            artist: row.get("artist")?,
            artist_id: row.get("artist_id")?,
            artists: credits(db, &sql, row.get("pos")?)?,
            cover_art: row.get("cover_art")?,
            song_count: row.get("song_count")?,
            duration: row.get("duration")?,
            year: row.get("year")?,
            release_date: row.get("release_date")?,
            original_release_date: row.get("original_release_date")?,
            genre: row.get("genre")?,
            starred: row.get("starred")?,
            created: row.get("created")?,
            play_count: row.get("play_count")?,
        })
    }
}

impl Record for Artist {
    fn read(_db: &Connection, row: &Row<'_>, _schema: &str) -> Result<Self> {
        Ok(Self {
            id: row.get("id")?,
            name: row.get("name")?,
            cover_art: row.get("cover_art")?,
            album_count: row.get("album_count")?,
            starred: row.get("starred")?,
            play_count: row.get("play_count")?,
        })
    }
}
