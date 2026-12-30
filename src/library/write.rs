//! The catalog, staged snapshots and legacy import all use the same bindings.
use super::*;
use crate::model::ArtistRef;
use rusqlite::{CachedStatement, Result};

#[derive(Clone, Copy)]
pub(super) enum Target {
    Main,
    Stage,
    Merge,
}

impl Target {
    fn schema(self) -> &'static str {
        match self {
            Self::Stage => "stage",
            _ => "main",
        }
    }

    fn validate(self, id: &str) -> Result<()> {
        if matches!(self, Self::Stage) && id.trim().is_empty() {
            return Err(rusqlite::Error::InvalidQuery);
        }
        Ok(())
    }

    // Only incremental changes reuse a position. REPLACE cascades to
    // delete the old credit list before we write the new ordered one.
    fn insert<'a>(
        self,
        db: &'a Connection,
        table: &str,
        columns: &str,
    ) -> Result<CachedStatement<'a>> {
        let values = (1..=columns.split(',').count())
            .map(|i| format!("?{i}"))
            .collect::<Vec<_>>()
            .join(",");
        let sql = match self {
            Self::Merge => format!(
                "INSERT OR REPLACE INTO main.{table}(pos,{columns})
                VALUES((SELECT pos FROM main.{table} WHERE id=?1 AND id<>'' LIMIT 1),{values})"
            ),
            _ => format!(
                "INSERT INTO {}.{table}({columns}) VALUES({values})",
                self.schema()
            ),
        };
        db.prepare_cached(&sql)
    }
}

fn fold(s: &str) -> String {
    s.trim().to_lowercase()
}

fn credits(stmt: &mut CachedStatement<'_>, pos: i64, artists: &[ArtistRef]) -> Result<()> {
    for (ordinal, a) in artists.iter().enumerate() {
        stmt.execute(params![pos, ordinal as i64, a.id, a.name])?;
    }
    Ok(())
}

pub(super) fn insert_artists(db: &Connection, artists: &[Artist], target: Target) -> Result<()> {
    let mut add = target.insert(
        db,
        "artists",
        "id,name,name_key,cover_art,album_count,starred,play_count",
    )?;
    for a in artists {
        target.validate(&a.id)?;
        add.execute(params![
            a.id,
            a.name,
            fold(&a.name),
            a.cover_art,
            a.album_count,
            a.starred,
            a.play_count
        ])?;
    }
    Ok(())
}

pub(super) fn insert_albums(db: &Connection, albums: &[Album], target: Target) -> Result<()> {
    let mut add = target.insert(
        db,
        "albums",
        "id,name,artist,name_key,song_count,artist_id,cover_art,duration,year,
        release_date,original_release_date,genre,starred,created,play_count",
    )?;
    let mut refs = db.prepare_cached(&format!(
        "INSERT INTO {}.album_credits(album_pos,ordinal,artist_id,name) VALUES(?,?,?,?)",
        target.schema()
    ))?;
    for a in albums {
        target.validate(&a.id)?;
        let pos = add.insert(params![
            a.id,
            a.name,
            a.artist,
            fold(&a.name),
            a.song_count,
            a.artist_id,
            a.cover_art,
            a.duration,
            a.year,
            a.release_date,
            a.original_release_date,
            a.genre,
            a.starred,
            a.created,
            a.play_count
        ])?;
        credits(&mut refs, pos, &a.artists)?;
    }
    Ok(())
}

pub(super) fn insert_songs(db: &Connection, songs: &[Song], target: Target) -> Result<()> {
    let mut add = target.insert(db, "songs", "id,title,album,album_id,artist,artist_id,genre,genre_key,duration,rating,plays,
        title_key,album_key,artist_key,track,disc_number,year,cover_art,bit_rate,suffix,content_type,
        size,path,starred,created,track_gain,album_gain")?;
    let mut refs = db.prepare_cached(&format!(
        "INSERT INTO {}.credits(song_pos,ordinal,artist_id,name) VALUES(?,?,?,?)",
        target.schema()
    ))?;
    let mut alias = db.prepare_cached(&format!(
        "INSERT OR IGNORE INTO {}.song_aliases(song_pos,artist_id,name) VALUES(?,?,?)",
        target.schema()
    ))?;
    for s in songs {
        target.validate(&s.id)?;
        let gain = s.replay_gain.as_ref();
        let pos = add.insert(params![
            s.id,
            s.title,
            s.album,
            s.album_id,
            s.artist,
            s.artist_id,
            s.genre,
            fold(&s.genre),
            s.duration,
            s.user_rating,
            s.play_count,
            fold(&s.title),
            fold(&s.album),
            fold(&s.artist),
            s.track,
            s.disc_number,
            s.year,
            s.cover_art,
            s.bit_rate,
            s.suffix,
            s.content_type,
            s.size,
            s.path,
            s.starred,
            s.created,
            gain.map(|g| g.track_gain),
            gain.map(|g| g.album_gain)
        ])?;
        credits(&mut refs, pos, &s.artists)?;
        // Split and trim once, not on every artist lookup. SQLite's trim()
        // doesn't handle tabs or Unicode whitespace like Rust's trim().
        for (id, name) in std::iter::once((&s.artist_id, &s.artist))
            .chain(s.artists.iter().map(|a| (&a.id, &a.name)))
        {
            if id.trim() != id || name.trim() != name {
                alias.execute(params![pos, id.trim(), name.trim()])?;
            }
        }
        if s.artist.contains(';') {
            for name in s.artist.split(';').map(str::trim).filter(|n| !n.is_empty()) {
                alias.execute(params![pos, "", name])?;
            }
        }
    }
    Ok(())
}
