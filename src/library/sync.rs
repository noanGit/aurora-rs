//! Read the last successful catalog first. Network waits never hold a main
//! database transaction. Only a complete, validated scan can delete entries.
use super::store::Store;
use crate::api::SubsonicClient;
use crate::state::BackendMsg;
use std::path::Path;
use std::sync::{Weak, mpsc::Sender};
use std::time::{Duration, Instant};

const PAGE: i32 = 500;
const CHECK_INTERVAL: Duration = Duration::from_secs(5 * 60);
const FULL_INTERVAL: Duration = Duration::from_secs(60 * 60);

#[derive(Default)]
pub struct Schedule {
    next: Option<Instant>,
    full: Option<Instant>,
}

impl Schedule {
    pub fn due(&self, now: Instant) -> Result<bool, Duration> {
        let full = self.full.unwrap_or(now);
        let next = self.next.unwrap_or(now);
        if now < next {
            Err(next - now)
        } else {
            Ok(now >= full)
        }
    }

    pub fn finished(&mut self, now: Instant, reconciled: bool) {
        self.next = Some(now + CHECK_INTERVAL);
        if reconciled {
            self.full = Some(now + FULL_INTERVAL);
        }
    }
}

pub struct Sync<'a> {
    pub client: &'a SubsonicClient,
    pub tx: &'a Sender<BackendMsg>,
    pub seq: u64,
    pub generation: u64,
    pub active: Weak<()>,
}

enum Failure {
    Server(String),
    Database(rusqlite::Error),
}
impl From<String> for Failure {
    fn from(e: String) -> Self {
        Self::Server(e)
    }
}
impl From<rusqlite::Error> for Failure {
    fn from(e: rusqlite::Error) -> Self {
        Self::Database(e)
    }
}

impl Sync<'_> {
    pub fn run(self, legacy: &Path, server_key: String, full: bool, initial: bool) {
        let result = self.refresh(legacy, &server_key, full, initial);
        if self.active.strong_count() == 0 {
            return;
        }
        let (reconciled, error, db_error) = match result {
            Ok(full) => (full, None, None),
            Err(Failure::Server(e)) => (false, Some(e), None),
            Err(Failure::Database(e)) => (false, None, Some(e.to_string())),
        };
        let _ = self.tx.send(BackendMsg::PrefetchSongsDone {
            seq: self.seq,
            generation: self.generation,
            server_key,
            reconciled,
            error,
            db_error,
        });
    }

    fn refresh(
        &self,
        legacy: &Path,
        key: &str,
        full: bool,
        initial: bool,
    ) -> Result<bool, Failure> {
        let mut store = Store::open(legacy, key, self.active.clone())?;
        let cold = !store.complete()?;
        if initial || cold {
            self.publish(&store, false, !cold)?;
        }
        self.check_active()?;
        store.begin_snapshot()?;
        let changed = if full || cold {
            self.full(&mut store, cold)?
        } else {
            self.incremental(&mut store)?
        };
        if cold || changed {
            self.publish(&store, true, true)?;
        }
        Ok(full || cold)
    }

    fn check_active(&self) -> Result<(), Failure> {
        if self.active.strong_count() == 0 {
            return Err(Failure::Server("cancelled".into()));
        }
        Ok(())
    }

    fn publish(&self, store: &Store, changed: bool, complete: bool) -> rusqlite::Result<()> {
        let _ = self.tx.send(BackendMsg::LibraryPage {
            seq: self.seq,
            generation: self.generation,
            library: store.view()?,
            changed,
            complete,
        });
        Ok(())
    }

    fn incremental(&self, store: &mut Store) -> Result<bool, Failure> {
        let mut offset = 0;
        let mut changed = false;
        loop {
            self.check_active()?;
            let albums = self.client.catalog_albums("newest", PAGE, offset)?;
            let n = albums.len();
            let mut found = false;
            for album in albums {
                if store.known_album(&album)? {
                    continue;
                }
                self.check_active()?;
                let detail = self.client.catalog_album_for_repair(&album.id)?;
                store.stage(&[detail.album], &detail.songs)?;
                found = true;
                changed = true;
            }
            // Only a fast path for recent additions. The scheduled scan never
            // assumes unchanged IDs, counts or an unchanged page imply freshness.
            if !found {
                break;
            }
            offset = offset
                .checked_add(n as i32)
                .ok_or_else(|| "catalog offset overflow".to_string())?;
        }
        if changed {
            self.check_active()?;
            store.commit_additions(&self.client.catalog_artists()?)?;
        }
        Ok(changed)
    }

    fn full(&self, store: &mut Store, cold: bool) -> Result<bool, Failure> {
        let artists = self.client.catalog_artists()?;
        if cold {
            store.artists(&artists)?;
        }
        for albums in [true, false] {
            let mut offset = 0i32;
            let mut last_update = Instant::now();
            // Some servers silently cap pages below the requested size.
            // Advance by the actual response length until an explicit empty page.
            loop {
                self.check_active()?;
                let (a, s) = if albums {
                    (
                        self.client
                            .catalog_albums("alphabeticalByName", PAGE, offset)?,
                        Vec::new(),
                    )
                } else {
                    (Vec::new(), self.client.catalog_songs(PAGE, offset)?)
                };
                let n = a.len() + s.len();
                if n == 0 {
                    break;
                }
                store.stage(&a, &s)?;
                if cold {
                    store.page(&a, &s, false)?;
                    if offset == 0 || last_update.elapsed() >= Duration::from_millis(250) {
                        self.publish(store, false, false)?;
                        last_update = Instant::now();
                    }
                }
                offset = offset
                    .checked_add(n as i32)
                    .ok_or_else(|| "catalog offset overflow".to_string())?;
            }
        }
        if !store.snapshot_consistent()? {
            self.repair_snapshot(store)?;
            if !store.snapshot_consistent()? {
                return Err(Failure::Server(
                    "Incomplete library scan: album and song listings disagree".into(),
                ));
            }
        }
        Ok(store.commit_snapshot(&artists)?)
    }

    fn repair_snapshot(&self, store: &mut Store) -> Result<(), Failure> {
        const MAX_REPAIR_FETCHES: usize = 200;
        let mismatches = store.snapshot_mismatches()?;
        let need_fetch = mismatches
            .iter()
            .filter(|m| m.exists && m.actual < m.declared)
            .count();
        if need_fetch > MAX_REPAIR_FETCHES {
            return Err(Failure::Server(
                "Incomplete library scan: album and song listings disagree".into(),
            ));
        }
        for m in mismatches {
            self.check_active()?;
            if !m.exists || m.actual >= m.declared {
                // No tracks are missing from the staged list; either the
                // server's count is stale/high or the album row is absent.
                store.normalize_staged_album(&m.id)?;
                continue;
            }
            // An existing album claims more tracks than search3 returned.
            // Verify through getAlbum so a genuinely truncated listing adds
            // the missing songs while stale count metadata is corrected.
            match self.client.catalog_album_for_repair(&m.id) {
                Ok(detail) if detail.songs.len() as i64 >= m.actual => {
                    store.replace_staged_album(&detail.album, &detail.songs)?;
                }
                Ok(_) => store.normalize_staged_album(&m.id)?,
                Err(_) => {
                    return Err(Failure::Server(
                        "Incomplete library scan: album and song listings disagree".into(),
                    ));
                }
            }
        }
        Ok(())
    }
}
