use super::*;
use std::path::Path;
use std::sync::Weak;

// Catalog order isn't server ranking order. Keep the last successful small
// shelves independently of the short-lived HTTP cache (including stale data).
#[derive(Default, serde::Serialize, serde::Deserialize)]
struct Shelves {
    newest: Vec<Album>,
    recent: Vec<Album>,
    frequent: Vec<Album>,
    random: Vec<Album>,
}

// Publish only while the matching Home refresh or mix job is current.
fn save_snapshot(
    path: &Path,
    snapshot: &impl serde::Serialize,
    active: &Weak<()>,
) -> std::io::Result<()> {
    // Serialize the session check and publication, not the HTTP requests.
    static WRITER: Mutex<()> = Mutex::new(());
    let bytes = serde_json::to_vec(snapshot)?;
    let _guard = WRITER.lock().unwrap();
    if active.upgrade().is_none() {
        return Ok(());
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension(format!("{}.tmp", make_id()));
    let result = std::fs::write(&tmp, bytes).and_then(|_| std::fs::rename(&tmp, path));
    if result.is_err() {
        let _ = std::fs::remove_file(tmp);
    }
    result
}

pub(super) fn save_mixes(
    path: &Path,
    prefs: &MixPreferences,
    mixes: &[Mix],
    active: &Weak<()>,
) -> std::io::Result<()> {
    save_snapshot(path, &(prefs, mixes), active)
}

pub(super) fn read_mixes(path: &Path, prefs: &MixPreferences) -> Option<Vec<Mix>> {
    let (saved, mixes): (MixPreferences, Vec<Mix>) =
        serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    if saved != *prefs {
        return None;
    }
    // Mixes are refreshed every eight hours, when the time-of-day bucket
    // changes, or when the library changes. Restarting the app alone must
    // keep the persisted mixes (and their cover images) in place.
    let fresh = std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|age| age < Duration::from_secs(8 * 60 * 60));
    if !fresh {
        return None;
    }
    if prefs.time_of_day {
        let current = format!("time_{}", crate::discover::current_time_bucket_key());
        let has_time_mix = mixes.iter().any(|m| m.id.starts_with("time_"));
        if has_time_mix && !mixes.iter().any(|m| m.id == current) {
            return None;
        }
    }
    Some(mixes)
}

impl Shelves {
    fn read(path: &Path) -> Option<Self> {
        serde_json::from_slice(&std::fs::read(path).ok()?).ok()
    }
    fn message(&self, seq: u64, generation: u64, error: Option<String>) -> BackendMsg {
        BackendMsg::HomeLoaded {
            seq,
            generation,
            newest: self.newest.clone(),
            recent: self.recent.clone(),
            frequent: self.frequent.clone(),
            random: self.random.clone(),
            error,
        }
    }

    fn refresh(
        &mut self,
        local_random: bool,
        excluded_artists: &[crate::model::ArtistRef],
        mut fetch: impl FnMut(&str, i32) -> Result<Vec<Album>, String>,
    ) -> Option<String> {
        // A successful empty shelf is authoritative, a failed request isn't.
        let mut error = None;
        for (kind, size, shelf) in [
            ("newest", 12, &mut self.newest),
            ("recent", 30, &mut self.recent),
            ("frequent", 30, &mut self.frequent),
            ("random", 20, &mut self.random),
        ] {
            if kind == "random" && local_random {
                continue;
            }
            match fetch(kind, size) {
                Ok(mut albums) => {
                    albums.retain(|a| !a.matches_suggested_less(excluded_artists));
                    albums.truncate(size as usize);
                    *shelf = albums;
                }
                Err(raw) if kind == "newest" => error = Some(raw),
                Err(_) => (),
            }
        }
        error
    }
}

fn random_albums(library: &Library, excluded: &[crate::model::ArtistRef]) -> Vec<Album> {
    let count = library.album_count();
    if count == 0 {
        return Vec::new();
    }
    let mut rng = SplitMix64(shuffle_seed());
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    while out.len() < 20 && seen.len() < count {
        let pos = rng.next() as usize % count;
        if !seen.insert(pos) {
            continue;
        }
        if let Some(album) = library.album_page(pos, pos + 1).first() {
            if !album.matches_suggested_less(excluded) {
                out.push(album.clone());
            }
        }
    }
    out
}

impl App {
    pub(super) fn mix_cache_path(&self) -> Option<PathBuf> {
        let key = library_cache_key(&self.current_server()?);
        Some(
            self.paths
                .cache_dir
                .join("api")
                .join(format!("mixes-{:x}.json", md5::compute(key.as_bytes()))),
        )
    }

    // Start decoding the first row while the startup connection is pending.
    pub(super) fn warm_mix_covers(&mut self, ctx: &egui::Context) {
        let size = self.cover_size().shelf_dp();
        let visible = (ctx.content_rect().width() / size).ceil() as usize;
        for mix in self.mixes.iter().take(visible) {
            let id = crate::mix_cover::cover_id(&self.library, mix);
            if !id.is_empty() {
                self.images.cover(ctx, &id, size);
            }
        }
    }

    pub fn load_home(&mut self) {
        self.load_home_impl(false);
    }

    pub(super) fn load_home_impl(&mut self, fresh: bool) {
        let Some(server) = self.current_server() else {
            self.home.loading = false;
            self.home.loaded = true;
            self.home.error = i18n::t("Aurora can't reach your server right now.").to_string();
            return;
        };
        let key = library_cache_key(&server);
        let path = self
            .paths
            .cache_dir
            .join("api")
            .join(format!("home-{:x}.json", md5::compute(key.as_bytes())));
        let client = self.client.clone().filter(|client| {
            self.connected && !self.cfg.offline_mode && library_cache_key(client.server()) == key
        });
        let library = self.library.clone();
        let excluded_artists = self.cfg.suggested_less_artists.clone();
        let connecting = self.connecting;
        self.home_session = Arc::default();
        let active = Arc::downgrade(&self.home_session);
        self.home_seq = self.home_seq.wrapping_add(1);
        let seq = self.home_seq;
        let generation = self.connect_generation;
        self.home.loading = true;
        self.home.error.clear();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let cached = Shelves::read(&path);
            let random = random_albums(&library, &excluded_artists);
            let local_random = !random.is_empty();
            let has_local = cached.is_some() || local_random;
            let mut shelves = cached.unwrap_or_default();
            shelves.newest.retain(|a| !a.matches_suggested_less(&excluded_artists));
            shelves.recent.retain(|a| !a.matches_suggested_less(&excluded_artists));
            shelves.frequent.retain(|a| !a.matches_suggested_less(&excluded_artists));
            shelves.random.retain(|a| !a.matches_suggested_less(&excluded_artists));
            if local_random {
                shelves.random = random;
            }
            if has_local || client.is_none() {
                let error = (!has_local && !connecting)
                    .then(|| "Aurora can't reach your server right now.".to_string());
                let _ = tx.send(shelves.message(seq, generation, error));
            }
            let Some(client) = client else { return };
            let error = shelves.refresh(local_random, &excluded_artists, |kind, size| {
                if active.upgrade().is_none() {
                    return Err(String::new());
                }
                let request_size = if kind == "random" { 100 } else { (size * 4).max(40) };
                if kind == "random" || fresh {
                    let mut albums = client.get_album_list2_fresh(kind, request_size, 0)?;
                    albums.retain(|a| !a.matches_suggested_less(&excluded_artists));
                    albums.truncate(size as usize);
                    Ok(albums)
                } else {
                    let mut albums = client.get_album_list2(kind, request_size, 0)?;
                    albums.retain(|a| !a.matches_suggested_less(&excluded_artists));
                    albums.truncate(size as usize);
                    Ok(albums)
                }
            });
            if active.upgrade().is_none() {
                return;
            }
            if error.is_none()
                || has_local
                || !shelves.recent.is_empty()
                || !shelves.frequent.is_empty()
                || !shelves.random.is_empty()
            {
                let _ = save_snapshot(&path, &shelves, &active);
            }
            let _ = tx.send(shelves.message(seq, generation, error));
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn album(id: &str) -> Album {
        Album {
            id: id.into(),
            ..Default::default()
        }
    }

    #[test]
    fn partial_refresh_keeps_failed_ranking_and_local_random_but_accepts_empty() {
        let mut shelves = Shelves {
            newest: vec![album("cached")],
            frequent: vec![album("obsolete")],
            random: vec![album("local")],
            ..Default::default()
        };
        let error = shelves.refresh(true, &[], |kind, _| match kind {
            "newest" => Err("unavailable".into()),
            "recent" => Ok(vec![album("played")]),
            "frequent" => Ok(vec![]),
            _ => panic!("unexpected server shelf: {kind}"),
        });
        assert_eq!(error.as_deref(), Some("unavailable"));
        assert_eq!(shelves.newest[0].id, "cached");
        assert_eq!(shelves.recent[0].id, "played");
        assert!(shelves.frequent.is_empty());
        assert_eq!(shelves.random[0].id, "local");
    }

    #[test]
    fn retired_refresh_cannot_replace_persisted_server_order() {
        let path = PathBuf::from("target").join(format!("home-{}.json", make_id()));
        let session = Arc::new(());
        let shelves = Shelves {
            newest: vec![album("b"), album("a")],
            ..Default::default()
        };
        save_snapshot(&path, &shelves, &Arc::downgrade(&session)).unwrap();
        save_snapshot(&path, &Shelves::default(), &Weak::new()).unwrap();
        let restored = Shelves::read(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        assert_eq!(restored.newest[0].id, "b");
        assert_eq!(restored.newest[1].id, "a");
    }

    #[test]
    fn startup_restores_playable_mixes_only_for_matching_preferences() {
        let path = PathBuf::from("target").join(format!("mixes-{}.json", make_id()));
        let session = Arc::new(());
        let mut prefs = MixPreferences::default();
        let songs = ["b", "a"].map(|id| Song {
            id: id.into(),
            cover_art: format!("art-{id}"),
            ..Default::default()
        });
        let mixes = [Mix {
            id: "morning".into(),
            cover_ids: songs.iter().map(Song::cover_id).collect(),
            songs: songs.into(),
            ..Default::default()
        }];
        save_mixes(&path, &prefs, &mixes, &Arc::downgrade(&session)).unwrap();
        let restored = read_mixes(&path, &prefs).unwrap();
        assert_eq!(restored[0].cover_ids, ["art-b", "art-a"]);
        assert_eq!(
            restored[0]
                .songs
                .iter()
                .map(|s| s.id.as_str())
                .collect::<Vec<_>>(),
            ["b", "a"]
        );
        prefs.time_of_day = false;
        assert!(read_mixes(&path, &prefs).is_none());
        std::fs::remove_file(path).unwrap();
    }
}
