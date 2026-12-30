use super::*;
use playlist_cache::Cache;

impl App {
    fn playlist_cache(&self) -> Option<Cache> {
        let key = library_cache_key(&self.current_server()?);
        Some(Cache::new(&self.library_cache_path_for_key(&key), &key))
    }

    pub(super) fn playlist_client(&self) -> Option<Arc<SubsonicClient>> {
        self.client
            .clone()
            .filter(|_| self.connected && !self.cfg.offline_mode)
    }

    pub fn load_playlists(&mut self) {
        self.refresh_playlists(None);
    }

    fn refresh_playlists(&mut self, edit: Option<String>) {
        if self.clearing_cache {
            return;
        }
        let Some(cache) = self.playlist_cache() else {
            return;
        };
        let client = self.playlist_client();
        self.playlist_session = Arc::default();
        let generation = self.connect_generation;
        self.playlists_seq += 1;
        let seq = self.playlists_seq;
        self.playlists_loading = true;
        self.playlists_error.clear();
        let restore = !self.playlists_loaded && edit.is_none();
        let active = Arc::downgrade(&self.playlist_session);
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            if let Some(id) = &edit {
                let _ = cache.invalidate(Some(id));
            }
            let publish = |result| {
                let _ = tx.send(BackendMsg::PlaylistsLoaded {
                    generation,
                    seq,
                    result,
                    edited: edit.clone(),
                });
            };
            if restore && let Some(local) = cache.list() {
                publish(Ok(local));
                if client.is_none() {
                    return;
                }
            }
            let Some(client) = client else {
                publish(Err(offline_note()));
                return;
            };
            let result = client.get_playlists();
            if let Ok(items) = &result {
                cache.publish(&active, |db| db.save_list(items));
            }
            publish(result);
        });
    }

    pub(super) fn finish_playlists(
        &mut self,
        result: Result<Vec<Playlist>, String>,
        edited: Option<String>,
    ) {
        self.playlists_loading = false;
        match result {
            Ok(items) => {
                // A list refresh can beat a disk read of an older detail. Compare
                // against the previous summary even while that read is pending.
                if let Route::Detail(DetailKind::Playlist, id) = &self.route {
                    let old = self
                        .detail
                        .playlist
                        .as_ref()
                        .map(|p| &p.playlist)
                        .or_else(|| self.playlists.iter().find(|p| &p.id == id));
                    let new = items.iter().find(|p| &p.id == id);
                    match (old, new) {
                        (Some(_), None) => self.select_route(Route::Playlists),
                        (Some(a), Some(b))
                            if edited.as_ref() == Some(id)
                                || a.changed != b.changed
                                || a.song_count != b.song_count =>
                        {
                            self.detail_seq += 1;
                            self.detail.loading = true;
                            self.load_playlist_detail(id.clone(), true);
                        }
                        (None, Some(_)) if !self.detail.error.is_empty() => {
                            self.load_detail(DetailKind::Playlist, id.clone());
                        }
                        _ => {}
                    }
                }
                self.playlists = items;
                self.playlists_loaded = true;
                self.playlists_error.clear();
            }
            Err(raw) if !self.playlists_loaded => {
                self.playlists_error = localize_backend_error(&raw);
                if self.connected && !self.cfg.offline_mode {
                    self.handle_background_failure(&raw);
                }
            }
            Err(_) => {} // A failed refresh must not obscure the saved list.
        }
    }

    // Opening, playing and downloading a playlist all use the same ordered
    // snapshot. Fetch only on a miss or after an explicit server mutation.
    fn request_playlist(
        &self,
        id: String,
        fresh: bool,
        reply: impl FnOnce(Result<PlaylistWithSongs, String>) -> BackendMsg + Send + 'static,
    ) {
        let cache = self.playlist_cache();
        let client = self.playlist_client();
        let tx = self.tx.clone();
        let active = Arc::downgrade(&self.playlist_session);
        std::thread::spawn(move || {
            let result = (|| {
                if !fresh && let Some(saved) = cache.as_ref().and_then(|db| db.detail(&id)) {
                    return Ok(saved);
                }
                let item = client.ok_or_else(offline_note)?.get_playlist(&id)?;
                if let Some(cache) = cache {
                    cache.publish(&active, |db| db.save_detail(&item));
                }
                Ok(item)
            })();
            let _ = tx.send(reply(result));
        });
    }

    pub(super) fn load_playlist_detail(&mut self, id: String, fresh: bool) {
        let generation = self.connect_generation;
        let seq = self.detail_seq;
        self.request_playlist(id, fresh, move |result| BackendMsg::DetailLoaded {
            generation,
            seq,
            result: result.map(|item| DetailState {
                playlist: Some(Arc::new(item)),
                ..Default::default()
            }),
        });
    }

    pub fn play_playlist_by_id(&self, id: &str) {
        if id.is_empty() {
            return;
        }
        let generation = self.connect_generation;
        self.request_playlist(id.into(), false, move |result| {
            BackendMsg::PlayAlbumLoaded {
                generation,
                shuffle: false,
                result: result.map(|item| AlbumWithSongs {
                    songs: item.entries,
                    ..Default::default()
                }),
            }
        });
    }

    pub fn download_playlist(&self, playlist: &Playlist) {
        let generation = self.connect_generation;
        self.request_playlist(playlist.id.clone(), false, move |result| {
            BackendMsg::DownloadSongs {
                generation,
                songs: result.map(|item| item.entries).unwrap_or_default(),
            }
        });
    }

    // updatePlaylist removes positions, not IDs. Recheck the selected slot
    // against the server before writing from a potentially stale snapshot.
    pub fn remove_playlist_entry(&mut self, id: &str, position: usize, song: &str) {
        let Some(client) = self.playlist_client() else {
            return;
        };
        let Some(expected) = self.detail.playlist.clone() else {
            return;
        };
        if expected.playlist.id != id || expected.entries.get(position).is_none_or(|s| s.id != song)
        {
            return;
        }
        let id = id.to_owned();
        let generation = self.connect_generation;
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            // Serialize read + positional update, including rapid successive clicks.
            static REMOVE: Mutex<()> = Mutex::new(());
            let _guard = REMOVE.lock().unwrap();
            let result = client.get_playlist(&id).and_then(|current| {
                if !same_order(&current, &expected) {
                    return Err("Playlist changed. Try again.".into());
                }
                client.update_playlist(&id, None, None, None, &[], &[position as i32])
            });
            let note = match result {
                Ok(_) => StatusNote::success(i18n::t("Removed from playlist.")),
                Err(err) => StatusNote::error(i18n::tf("Playlist error: {}", &[&err])),
            };
            let _ = tx.send(BackendMsg::PlaylistMutation {
                generation,
                note,
                id: Some(id),
            });
        });
    }

    pub(super) fn finish_playlist_mutation(&mut self, note: StatusNote, id: Option<String>) {
        let success = note.level == NoteLevel::Success;
        self.apply_status_note(note);
        if success {
            // An empty ID represents the list itself when creating a playlist.
            self.refresh_playlists(Some(id.clone().unwrap_or_default()));
        } else if let Route::Detail(DetailKind::Playlist, current) = &self.route
            && id.as_ref() == Some(current)
        {
            self.detail_seq += 1;
            self.detail.loading = true;
            self.load_playlist_detail(current.clone(), true);
        }
    }
}

fn same_order(current: &PlaylistWithSongs, expected: &PlaylistWithSongs) -> bool {
    current
        .entries
        .iter()
        .map(|s| &s.id)
        .eq(expected.entries.iter().map(|s| &s.id))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn positional_removal_rejects_reorders_even_if_selected_id_still_matches() {
        let mut current = PlaylistWithSongs::default();
        current.entries = ["a", "b", "a", "c"]
            .map(|id| Song {
                id: id.into(),
                ..Default::default()
            })
            .into();
        let original = current.clone();
        current.entries[0].title = "updated".into();
        assert!(same_order(&current, &original));
        current.entries.swap(1, 3);
        assert!(!same_order(&current, &original));
        current.entries.remove(0);
        assert!(!same_order(&current, &original));
    }
}
