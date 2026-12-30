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

impl Shelves {
    fn read(path: &Path) -> Option<Self> {
        serde_json::from_slice(&std::fs::read(path).ok()?).ok()
    }

    fn save(&self, path: &Path, active: &Weak<()>) -> std::io::Result<()> {
        // Serialize the session check and publication, not the HTTP requests.
        static WRITER: Mutex<()> = Mutex::new(());
        let bytes = serde_json::to_vec(self)?;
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
        mut fetch: impl FnMut(&str, i32) -> Result<Vec<Album>, String>,
    ) -> Option<String> {
        // A successful empty shelf is authoritative, a failed request isn't.
        let mut error = None;
        for (kind, size, shelf) in [
            ("newest", 12, &mut self.newest),
            ("recent", 8, &mut self.recent),
            ("frequent", 8, &mut self.frequent),
            ("random", 12, &mut self.random),
        ] {
            if kind == "random" && local_random {
                continue;
            }
            match fetch(kind, size) {
                Ok(albums) => *shelf = albums,
                Err(raw) if kind == "newest" => error = Some(raw),
                Err(_) => (),
            }
        }
        error
    }
}

fn random_albums(library: &Library) -> Vec<Album> {
    let count = library.album_count();
    let mut rng = SplitMix64(shuffle_seed());
    let mut positions = Vec::new();
    // Floyd's sampling algorithm: at most twelve indexed reads, even for
    // catalogs too large to materialize or shuffle in memory.
    for i in count.saturating_sub(12)..count {
        let pos = rng.next() as usize % (i + 1);
        positions.push(if positions.contains(&pos) { i } else { pos });
    }
    shuffle_indices(&mut positions, &mut rng);
    positions
        .into_iter()
        .filter_map(|pos| library.album_page(pos, pos + 1).first().cloned())
        .collect()
}

impl App {
    pub fn load_home(&mut self) {
        self.load_home_impl(false);
    }

    pub(super) fn load_home_impl(&mut self, fresh: bool) {
        let Some(server) = self.current_server() else {
            self.home.loading = false;
            self.home.loaded = true;
            self.home.error = i18n::t("Aura can't reach your server right now.").to_string();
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
            let random = random_albums(&library);
            let local_random = !random.is_empty();
            let has_local = cached.is_some() || local_random;
            let mut shelves = cached.unwrap_or_default();
            if local_random {
                shelves.random = random;
            }
            if has_local || client.is_none() {
                let error = (!has_local && !connecting)
                    .then(|| "Aura can't reach your server right now.".to_string());
                let _ = tx.send(shelves.message(seq, generation, error));
            }
            let Some(client) = client else { return };
            let error = shelves.refresh(local_random, |kind, size| {
                if active.upgrade().is_none() {
                    return Err(String::new());
                }
                if fresh || kind == "random" {
                    client.get_album_list2_fresh(kind, size, 0)
                } else {
                    client.get_album_list2(kind, size, 0)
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
                let _ = shelves.save(&path, &active);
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
        let error = shelves.refresh(true, |kind, _| match kind {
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
        shelves.save(&path, &Arc::downgrade(&session)).unwrap();
        Shelves::default().save(&path, &Weak::new()).unwrap();
        let restored = Shelves::read(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        assert_eq!(restored.newest[0].id, "b");
        assert_eq!(restored.newest[1].id, "a");
    }
}
