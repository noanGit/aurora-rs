use super::*;

impl DetailState {
    /// Playlist snapshots are addressed separately from the music catalog.
    pub(crate) fn local(library: &Library, kind: &DetailKind, id: &str) -> Self {
        let mut state = Self::default();
        match kind {
            DetailKind::Album => {
                if let Some(album) = library.album(id) {
                    let mut songs = library.album_songs(id);
                    // search3 returns library order, not getAlbum's disc order.
                    // Keep the original order when track numbers are tied.
                    songs.sort_by_key(|s| (s.disc_number.max(1), s.track));
                    state.album = Some(Arc::new(AlbumWithSongs { album, songs }));
                }
            }
            DetailKind::Artist => state.artist = library.artist_detail(id).map(Arc::new),
            DetailKind::Playlist => {}
        }
        state.loading = state.needs_refresh();
        state
    }

    fn playable_album(&self, library: &Library, id: &str) -> Option<Arc<AlbumWithSongs>> {
        let local = Self::local(library, &DetailKind::Album, id);
        local.album.filter(|a| a.has_full_tracklist()).or_else(|| {
            // A detail request may already have filled a gap in the catalog.
            self.album
                .as_ref()
                .filter(|a| a.album.id == id && a.has_full_tracklist())
                .cloned()
        })
    }

    pub fn waiting_for_content(&self) -> bool {
        self.loading && self.album.is_none() && self.artist.is_none() && self.playlist.is_none()
    }

    // Sync may fill a gap even after the HTTP fallback failed. A complete
    // catalog page supersedes any outstanding request for this visit.
    pub(crate) fn update_from_library(&mut self, library: &Library, route: &Route) -> bool {
        let Route::Detail(kind @ (DetailKind::Album | DetailKind::Artist), id) = route else {
            return false;
        };
        if !self.needs_refresh() {
            return false;
        }
        let mut local = Self::local(library, kind, id);
        if local.waiting_for_content() {
            return false;
        }
        let complete = !local.loading;
        if !complete {
            local.loading = self.loading;
            local.error = std::mem::take(&mut self.error);
        }
        *self = local;
        complete
    }

    /// Unlike a cold sync page, a published snapshot can revise or remove
    /// already complete details. Return whether to invalidate an HTTP fallback.
    pub(crate) fn reconcile(&mut self, library: &Library, route: &Route) -> bool {
        let Route::Detail(kind @ (DetailKind::Album | DetailKind::Artist), id) = route else {
            return false;
        };
        let mut local = Self::local(library, kind, id);
        if local.waiting_for_content() {
            // A persistent cache miss isn't a deletion. Keep its API request or error.
            if self.album.is_none() && self.artist.is_none() {
                return false;
            }
            local.loading = false;
            local.error = match kind {
                DetailKind::Album => i18n::t("Album not found."),
                DetailKind::Artist => i18n::t("Artist not found."),
                DetailKind::Playlist => unreachable!(),
            }
            .to_string();
        } else if local.loading {
            // Incomplete tracklists or discographies still benefit from a pending fallback.
            local.loading = self.loading;
        }
        let superseded = self.loading && !local.loading;
        *self = local;
        superseded
    }

    fn needs_refresh(&self) -> bool {
        if let Some(a) = &self.album {
            return !a.has_full_tracklist();
        }
        if let Some(a) = &self.artist {
            let expected = a.artist.album_count;
            return a.albums.is_empty() || (expected > 0 && a.albums.len() != expected as usize);
        }
        self.playlist.is_none()
    }

    fn fetch(client: &SubsonicClient, kind: DetailKind, id: &str) -> Result<Self, String> {
        let mut state = Self::default();
        match kind {
            DetailKind::Album => {
                let album = client.get_album_fresh(id)?;
                if album.album.id != id {
                    return Err(i18n::t("Album not found.").to_string());
                }
                state.album = Some(Arc::new(album));
            }
            DetailKind::Artist => {
                let artist = client.get_artist(id)?;
                if artist.artist.id != id {
                    return Err(i18n::t("Artist not found.").to_string());
                }
                state.artist = Some(Arc::new(artist));
            }
            DetailKind::Playlist => unreachable!("playlist requests use the snapshot store"),
        }
        Ok(state)
    }

    pub(crate) fn finish(&mut self, result: Result<Self, String>) -> Result<(), String> {
        self.loading = false;
        match result {
            Ok(fresh) => *self = fresh,
            // A failed background refresh must not replace a usable local page.
            Err(raw) => {
                self.error = localize_backend_error(&raw);
                if self.album.is_none() && self.artist.is_none() && self.playlist.is_none() {
                    return Err(raw);
                }
            }
        }
        Ok(())
    }
}

impl App {
    pub fn play_album_id(&mut self, id: &str) {
        self.start_album(id, false);
    }

    pub fn play_album_shuffle(&mut self, id: &str) {
        self.start_album(id, true);
    }

    fn start_album(&mut self, id: &str, shuffle: bool) {
        if let Some(album) = self.detail.playable_album(&self.library, id) {
            self.play_list(&album.songs, 0, shuffle);
            return;
        }
        if self.cfg.offline_mode || self.offline_browsing {
            return;
        }
        let Some(client) = self.client.clone() else {
            return;
        };
        let id = id.to_string();
        let generation = self.connect_generation;
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let result = client.get_album(&id);
            let _ = tx.send(BackendMsg::PlayAlbumLoaded {
                generation,
                result,
                shuffle,
            });
        });
    }

    pub fn load_detail(&mut self, kind: DetailKind, id: String) {
        self.detail_seq = self.detail_seq.wrapping_add(1);
        self.detail = DetailState::local(&self.library, &kind, &id);
        if kind == DetailKind::Playlist {
            self.load_playlist_detail(id, false);
            return;
        }
        if !self.detail.loading {
            return;
        }
        let Some(client) = self
            .client
            .clone()
            .filter(|_| self.connected && !self.cfg.offline_mode)
        else {
            let _ = self.detail.finish(Err(offline_note()));
            return;
        };
        let generation = self.connect_generation;
        let seq = self.detail_seq;
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let result = DetailState::fetch(&client, kind, &id);
            let _ = tx.send(BackendMsg::DetailLoaded {
                generation,
                seq,
                result,
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playback_can_reuse_only_a_complete_matching_detail_on_catalog_miss() {
        let library = Library::default();
        let mut album = AlbumWithSongs::default();
        album.album.id = "a".into();
        album.album.song_count = 2;
        album.songs.push(Default::default());
        let mut detail = DetailState {
            album: Some(Arc::new(album)),
            ..Default::default()
        };
        assert!(detail.playable_album(&library, "a").is_none());
        Arc::make_mut(detail.album.as_mut().unwrap())
            .songs
            .push(Default::default());
        assert!(detail.playable_album(&library, "other").is_none());
        assert_eq!(detail.playable_album(&library, "a").unwrap().songs.len(), 2);
    }

    #[test]
    fn snapshot_removes_a_complete_album_but_preserves_a_pending_miss() {
        let library = Library::default();
        let route = Route::Detail(DetailKind::Album, "old".into());
        let mut album = AlbumWithSongs::default();
        album.album.id = "old".into();
        album.songs.push(Default::default());
        let mut state = DetailState {
            album: Some(Arc::new(album)),
            ..Default::default()
        };
        assert!(!state.reconcile(&library, &route));
        assert!(state.album.is_none() && !state.loading && !state.error.is_empty());

        let mut miss = DetailState::local(&library, &DetailKind::Album, "old");
        assert!(!miss.reconcile(&library, &route));
        assert!(miss.waiting_for_content());
    }
}
