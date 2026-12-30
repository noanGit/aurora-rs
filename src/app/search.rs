use super::*;
use crate::library::search::{ALBUMS, ARTISTS, SONGS};

impl App {
    pub fn start_search(&mut self, query: &str) {
        let query = query.trim();
        self.ui.search_query = query.to_owned();
        self.search.query = query.to_owned();
        self.select_route(Route::Search);
        if !query.is_empty() {
            self.record_search_history(query);
        }
        self.search_page(0);
    }

    pub fn search_page(&mut self, page: usize) {
        self.search_seq += 1;
        let seq = self.search_seq;
        let query = self.search.query.clone();
        // Never apply an offset from the server's ranking to a local page.
        let remote = page > 0 && self.search.result.remote;
        self.search = SearchState {
            query: query.clone(),
            page,
            result: Arc::new(SearchResult3 {
                remote,
                ..Default::default()
            }),
            loading: !query.is_empty(),
            ..Default::default()
        };
        if query.is_empty() {
            return;
        }
        let generation = self.connect_generation;
        let library = self.library.clone();
        let client = self
            .client
            .clone()
            .filter(|_| self.connected && !self.cfg.offline_mode);
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let result = if !remote && let Some(local) = library.search(&query, page) {
                Ok(local)
            } else if let Some(client) = client {
                remote_page(&client, &query, page)
            } else if library.artist_count() + library.album_count() + library.song_count() > 0 {
                Ok(SearchResult3::default())
            } else {
                Err("not connected".into())
            };
            let _ = tx.send(BackendMsg::SearchDone {
                seq,
                generation,
                query,
                result,
            });
        });
    }
}

fn remote_page(client: &SubsonicClient, query: &str, page: usize) -> Result<SearchResult3, String> {
    let offset =
        |size| i32::try_from(page.saturating_mul(size)).map_err(|_| "Search offset too large");
    let mut result = client.search3_offset(
        query,
        ARTISTS as i32 + 1,
        ALBUMS as i32 + 1,
        SONGS as i32 + 1,
        offset(ARTISTS)?,
        offset(ALBUMS)?,
        offset(SONGS)?,
    )?;
    result.remote = true;
    result.has_more = result.artists.len() > ARTISTS
        || result.albums.len() > ALBUMS
        || result.songs.len() > SONGS;
    result.artists.truncate(ARTISTS);
    result.albums.truncate(ALBUMS);
    result.songs.truncate(SONGS);
    Ok(result)
}
