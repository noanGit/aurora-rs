use super::*;
use crate::chrome::suggestion_match_score;
use crate::model::SearchResult3;
use std::collections::BTreeMap;

// Keep the familiar search3 section sizes, with another page for overflow.
pub(crate) const ARTISTS: usize = 10;
pub(crate) const ALBUMS: usize = 20;
pub(crate) const SONGS: usize = 50;

struct Matches<T> {
    rows: Vec<T>,
    found: bool,
    more: bool,
}

fn section<T: Record>(
    db: &Connection,
    query: &str,
    page: usize,
    size: usize,
    scan: &str,
    lookup: &str,
) -> rusqlite::Result<Matches<T>> {
    // Keep only positions within each relevance tier. Equal scores retain
    // catalog order, and even a very broad query decodes only one page.
    let mut ranked = BTreeMap::<i32, Vec<i64>>::new();
    let mut stmt = db.prepare(scan)?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let field = |i: usize| {
            let value = row.get_ref(i)?;
            value.as_str().map_err(|error| {
                rusqlite::Error::FromSqlConversionFailure(i, value.data_type(), Box::new(error))
            })
        };
        let score = suggestion_match_score(field(1)?, &[field(2)?, field(3)?], query);
        if score > 0 {
            ranked.entry(score).or_default().push(row.get(0)?);
        }
    }
    let found = !ranked.is_empty();
    let mut positions = ranked
        .into_values()
        .rev()
        .flatten()
        .skip(page.saturating_mul(size));
    let mut get = db.prepare(lookup)?;
    let rows = positions
        .by_ref()
        .take(size)
        .map(|pos| get.query_row([pos], |row| T::read(db, row, "main")))
        .collect::<rusqlite::Result<_>>()?;
    Ok(Matches {
        rows,
        found,
        more: positions.next().is_some(),
    })
}

impl Library {
    /// None signals a catalog miss (or unavailable reader), not an exhausted
    /// page. A sync may change the result count between page requests.
    pub(crate) fn search(&self, query: &str, page: usize) -> Option<SearchResult3> {
        let query = query.trim().to_lowercase();
        if query.is_empty() {
            return None;
        }
        self.background_read(|db| {
            let artists = section(
                db,
                &query,
                page,
                ARTISTS,
                "SELECT pos, name, '', '' FROM artists ORDER BY pos",
                "SELECT * FROM artists WHERE pos = ?",
            )?;
            let albums = section(
                db,
                &query,
                page,
                ALBUMS,
                "SELECT pos, name, artist, '' FROM albums ORDER BY pos",
                "SELECT * FROM albums WHERE pos = ?",
            )?;
            let songs = section(
                db,
                &query,
                page,
                SONGS,
                "SELECT pos, title, artist, album FROM songs ORDER BY pos",
                "SELECT * FROM songs WHERE pos = ?",
            )?;
            Ok(
                (artists.found || albums.found || songs.found).then_some(SearchResult3 {
                    artists: artists.rows,
                    albums: albums.rows,
                    songs: songs.rows,
                    has_more: artists.more || albums.more || songs.more,
                    remote: false,
                }),
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::tests::Fixture;

    #[test]
    fn full_search_matches_credits_across_fields_and_signals_misses() {
        let fixture = Fixture::new();
        let mut store = fixture.open();
        let artist = Artist {
            id: "a".into(),
            name: "Björk".into(),
            ..Default::default()
        };
        let album = Album {
            id: "b".into(),
            artist: artist.name.clone(),
            name: "Debut".into(),
            ..Default::default()
        };
        let song = Song {
            id: "c".into(),
            title: "Venus".into(),
            artist: artist.name.clone(),
            album: album.name.clone(),
            ..Default::default()
        };
        store.artists(&[artist]).unwrap();
        store.page(&[album], &[song], false).unwrap();
        let library = store.view().unwrap();
        let all = library.search(" BJÖRK ", 0).unwrap();
        assert_eq!(all.artists[0].id, "a");
        assert_eq!(all.albums[0].id, "b");
        assert_eq!(all.songs[0].id, "c");
        let track = library.search("debut venus björk", 0).unwrap();
        assert!(track.artists.is_empty() && track.albums.is_empty());
        assert_eq!(track.songs[0].id, "c");
        assert!(library.search("venus missing", 0).is_none());
    }

    #[test]
    fn broad_search_pages_all_matches_and_ranks_late_exact_hits_first() {
        let fixture = Fixture::new();
        let mut store = fixture.open();
        let songs: Vec<_> = (0..=SONGS)
            .map(|i| Song {
                id: i.to_string(),
                title: if i == SONGS { "Track" } else { "Track A" }.into(),
                ..Default::default()
            })
            .collect();
        store.page(&[], &songs, false).unwrap();
        let library = store.view().unwrap();
        let first = library.search("track", 0).unwrap();
        assert!(first.has_more);
        assert_eq!(first.songs.len(), SONGS);
        assert_eq!(first.songs[0].id, SONGS.to_string());
        let last = library.search("track", 1).unwrap();
        assert!(!last.has_more);
        let ids: Vec<_> = first
            .songs
            .iter()
            .skip(1)
            .chain(&last.songs)
            .map(|s| s.id.clone())
            .collect();
        assert_eq!(ids, (0..SONGS).map(|i| i.to_string()).collect::<Vec<_>>());
    }
}
