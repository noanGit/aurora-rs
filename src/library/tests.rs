use super::*;
use crate::model::{ArtistRef, DetailKind, DetailState};
use crate::state::{LibraryCache, SuggestionKind};
use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};
use store::Store;

#[test]
fn detail_pages_use_catalog_order_and_only_refresh_missing_content() {
    let fixture = Fixture::new();
    let mut store = fixture.open();
    let album = Album {
        id: "al0".into(),
        name: "Record".into(),
        artist_id: "ar1".into(),
        song_count: 3,
        ..Default::default()
    };
    store
        .artists(&[Artist {
            id: "ar1".into(),
            album_count: 1,
            ..Default::default()
        }])
        .unwrap();
    let tracks = [
        Song {
            disc_number: 2,
            track: 1,
            ..song(2)
        },
        Song {
            disc_number: 1,
            track: 2,
            ..song(1)
        },
        Song {
            disc_number: 1,
            track: 1,
            ..song(0)
        },
    ];
    store.page(&[album], &tracks[..2], false).unwrap();
    let view = store.view().unwrap();
    let artist = DetailState::local(&view, &DetailKind::Artist, "ar1");
    assert!(!artist.loading);
    assert_eq!(artist.artist.unwrap().albums[0].name, "Record");

    let mut partial = DetailState::local(&view, &DetailKind::Album, "al0");
    assert!(partial.loading && !partial.waiting_for_content());
    partial.finish(Err("offline".into())).unwrap();
    assert!(!partial.error.is_empty() && !partial.loading);
    assert_eq!(partial.album.as_ref().unwrap().songs.len(), 2);
    let route = crate::model::Route::Detail(DetailKind::Album, "al0".into());
    assert!(!partial.update_from_library(&view, &route));
    assert!(!partial.loading);

    store.page(&[], &tracks[2..], false).unwrap();
    assert!(partial.update_from_library(&view, &route));
    assert!(!partial.loading && partial.error.is_empty());
    let album = partial.album.unwrap();
    let ids: Vec<_> = album.songs.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(ids, ["s0", "s1", "s2"]);
}

#[test]
fn missing_details_wait_for_the_api_and_surface_failures() {
    let library = Library::default();
    for kind in [DetailKind::Album, DetailKind::Artist, DetailKind::Playlist] {
        let mut state = DetailState::local(&library, &kind, "missing");
        assert!(state.waiting_for_content());
        assert!(state.finish(Err("not found".into())).is_err());
        assert!(!state.loading && !state.error.is_empty());
    }
}

#[test]
fn radar_checks_titles_beyond_the_first_fifty_thousand_positions() {
    let fixture = Fixture::new();
    let mut store = fixture.open();
    store.page(&[], &[song(1)], false).unwrap();
    let path = fixture.path().with_extension("sqlite3");
    Connection::open(path)
        .unwrap()
        .execute("UPDATE songs SET pos=50001", [])
        .unwrap();
    let mut titles = Vec::new();
    store
        .view()
        .unwrap()
        .visit_titles(|album, artist| titles.push(format!("{album} by {artist}")));
    assert_eq!(titles, ["Record 0 by Singer 1"]);
}

pub(super) struct Fixture {
    root: PathBuf,
    session: Arc<()>,
}

impl Fixture {
    pub(super) fn new() -> Self {
        static ID: AtomicUsize = AtomicUsize::new(0);
        let root = PathBuf::from(format!(
            "target/sql-test-{}-{}",
            std::process::id(),
            ID.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all("target").unwrap();
        fs::create_dir(&root).unwrap();
        Self {
            root,
            session: Arc::default(),
        }
    }
    fn path(&self) -> PathBuf {
        self.root.join("library-test.json")
    }
    pub(super) fn open(&self) -> Store {
        Store::open(
            &self.path(),
            "endpoint\0user",
            Arc::downgrade(&self.session),
        )
        .unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.root).unwrap();
    }
}

fn song(i: usize) -> Song {
    Song {
        id: format!("s{i}"),
        title: format!("Track {}", i % 23),
        album: format!("Record {}", i / 7),
        album_id: format!("al{}", i / 7),
        artist: format!("Singer {}", i % 101),
        artist_id: format!("ar{}", i % 101),
        duration: (i % 10) as i32,
        user_rating: (i % 6) as i32,
        ..Default::default()
    }
}

#[test]
fn cached_startup_converts_wal_to_delete_and_preserves_songs() {
    let fixture = Fixture::new();
    let mut store = fixture.open();
    store.page(&[], &[song(0)], false).unwrap();
    store.finish().unwrap();
    drop(store);
    let path = fixture.path().with_extension("sqlite3");
    let mode: String = Connection::open(&path)
        .unwrap()
        .query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))
        .unwrap();
    assert_eq!(mode, "wal");

    let cached = Library::cached(&fixture.path(), "endpoint\0user").unwrap();
    let mut store = fixture.open();
    store.page(&[], &[song(1)], true).unwrap();
    assert_eq!(cached.song("s0").unwrap().title, "Track 0");
    assert_eq!(cached.song("s1").unwrap().title, "Track 1");

    let mode: String = Connection::open(path)
        .unwrap()
        .query_row("PRAGMA journal_mode", [], |row| row.get(0))
        .unwrap();
    assert_eq!(mode, "delete");
}

#[test]
fn legacy_import_is_scoped_and_incremental_updates_survive_restart() {
    let fixture = Fixture::new();
    let mut legacy = LibraryCache {
        server_key: "other".into(),
        songs: vec![song(0)],
        albums: vec![Album {
            id: "al0".into(),
            name: "Old".into(),
            song_count: 1,
            ..Default::default()
        }],
    };
    let other = serde_json::to_vec(&legacy).unwrap();
    fs::write(fixture.path(), &other).unwrap();
    assert_eq!(fixture.open().view().unwrap().song_count(), 0);
    assert_eq!(fs::read(fixture.path()).unwrap(), other);
    legacy.server_key = "endpoint\0user".into();
    let original = serde_json::to_vec(&legacy).unwrap();
    fs::write(fixture.path(), &original).unwrap();
    assert!(Library::cached(&fixture.path(), "endpoint\0user").is_none());
    let mut db = fixture.open();
    assert!(!fixture.path().try_exists().unwrap());
    assert!(db.known_album(&legacy.albums[0]).unwrap());
    legacy.albums[0].name = "New".into();
    legacy.albums[0].song_count = 2;
    db.page(&legacy.albums, &[song(0), song(1)], true).unwrap();
    drop(db);
    // A completed catalog may still have JSON left by an earlier release.
    fs::write(fixture.path(), &other).unwrap();
    drop(fixture.open());
    assert_eq!(fs::read(fixture.path()).unwrap(), other);
    fs::write(fixture.path(), original).unwrap();
    drop(fixture.open());
    assert!(!fixture.path().try_exists().unwrap());
    assert!(Library::cached(&fixture.path(), "other").is_none());
    let view = Library::cached(&fixture.path(), "endpoint\0user").unwrap();
    assert_eq!(view.song_count(), 2);
    assert_eq!(view.album_count(), 1);
    assert_eq!(view.album("al0").unwrap().name, "New");
    assert_eq!(view.album_songs("al0").len(), 2);
    assert!(
        Store::open(
            &fixture.path(),
            "endpoint\0other",
            Arc::downgrade(&fixture.session)
        )
        .is_err()
    );
}

#[test]
fn failed_legacy_import_preserves_json_for_retry() {
    let fixture = Fixture::new();
    drop(fixture.open());
    let db = Connection::open(fixture.path().with_extension("sqlite3")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER fail_import BEFORE UPDATE OF complete ON catalog
         WHEN NEW.complete = 1 BEGIN SELECT RAISE(ABORT, 'import failed'); END;",
    )
    .unwrap();
    let legacy = LibraryCache {
        server_key: "endpoint\0user".into(),
        songs: vec![song(0)],
        albums: vec![],
    };
    let original = serde_json::to_vec(&legacy).unwrap();
    fs::write(fixture.path(), &original).unwrap();
    let active = Arc::downgrade(&fixture.session);
    assert!(Store::open(&fixture.path(), &legacy.server_key, active).is_err());
    assert_eq!(fs::read(fixture.path()).unwrap(), original);
    db.execute_batch("DROP TRIGGER fail_import").unwrap();
    assert_eq!(fixture.open().view().unwrap().song_count(), 1);
}

fn legacy_catalog(
    fixture: &Fixture,
    version: i32,
    track: &Song,
    album: &Album,
    artists: &[Artist],
) {
    let db = Connection::open(fixture.path().with_extension("sqlite3")).unwrap();
    db.execute_batch(
        "CREATE TABLE catalog(server_key TEXT, complete INTEGER);
         CREATE TABLE songs(pos INTEGER PRIMARY KEY, id TEXT, data TEXT);
         CREATE TABLE albums(pos INTEGER PRIMARY KEY, id TEXT, data TEXT);
         CREATE TABLE artists(pos INTEGER PRIMARY KEY, id TEXT, data TEXT);",
    )
    .unwrap();
    if version == 2 {
        db.execute_batch("CREATE INDEX song_id ON songs(id);
            CREATE TABLE credits(song_pos INTEGER, artist_id TEXT, name TEXT);
            CREATE INDEX credit_id ON credits(artist_id, song_pos);
            CREATE TABLE album_credits(artist_id TEXT, album_pos INTEGER REFERENCES albums(pos) ON DELETE CASCADE,
                PRIMARY KEY (artist_id, album_pos)) WITHOUT ROWID;").unwrap();
    }
    db.pragma_update(None, "user_version", version).unwrap();
    db.execute("INSERT INTO catalog VALUES (?,1)", ["endpoint\0user"])
        .unwrap();
    db.execute(
        "INSERT INTO songs VALUES (1,?,?)",
        [&track.id, &serde_json::to_string(track).unwrap()],
    )
    .unwrap();
    db.execute(
        "INSERT INTO albums VALUES (1,?,?)",
        [&album.id, &serde_json::to_string(album).unwrap()],
    )
    .unwrap();
    for artist in artists {
        db.execute(
            "INSERT INTO artists(id,data) VALUES (?,?)",
            [&artist.id, &serde_json::to_string(artist).unwrap()],
        )
        .unwrap();
    }
}

#[test]
fn malformed_json_rolls_back_catalog_upgrade() {
    let fixture = Fixture::new();
    let track = song(0);
    legacy_catalog(&fixture, 2, &track, &Album::default(), &[]);
    let path = fixture.path().with_extension("sqlite3");
    Connection::open(&path)
        .unwrap()
        .execute("INSERT INTO songs VALUES (2,'s1','{')", [])
        .unwrap();
    assert!(Library::cached(&fixture.path(), "endpoint\0user").is_none());
    assert!(
        Store::open(
            &fixture.path(),
            "endpoint\0user",
            Arc::downgrade(&fixture.session),
        )
        .is_err()
    );

    let db = Connection::open(path).unwrap();
    let version: i32 = db
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(version, 2);
    let mut stmt = db.prepare("SELECT data FROM songs ORDER BY pos").unwrap();
    let rows = stmt
        .query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(rows, [serde_json::to_string(&track).unwrap(), "{".into()]);
}

#[test]
fn cached_upgrade_preserves_metadata_and_ordered_credits() {
    let credit = |id: &str| ArtistRef {
        id: id.into(),
        name: format!("Guest {id}"),
    };
    let track = Song {
        artists: ["z", "a", "z", "m"].map(credit).into(),
        track: 9,
        disc_number: 2,
        year: 1998,
        genre: " Rock ".into(),
        cover_art: "track-art".into(),
        bit_rate: 320,
        suffix: "mp3".into(),
        content_type: "audio/mpeg".into(),
        size: 5_000_000_000,
        path: "album/track.mp3".into(),
        play_count: 81,
        starred: "2021-06-07".into(),
        created: "2020-03-04".into(),
        replay_gain: Some(crate::model::ReplayGainInfo {
            track_gain: -3.25,
            album_gain: 0.5,
        }),
        ..song(4)
    };
    let album = Album {
        id: track.album_id.clone(),
        name: track.album.clone(),
        artist: "Band".into(),
        artist_id: "band".into(),
        artists: ["x", "x", "b"].map(credit).into(),
        cover_art: "album-art".into(),
        song_count: 12,
        duration: 1234,
        year: 2001,
        release_date: "2001-02-03".into(),
        original_release_date: "1998-01-02".into(),
        genre: "Jazz".into(),
        starred: "2022-01-02".into(),
        created: "2017-05-06".into(),
        play_count: 13,
    };
    let artist = Artist {
        id: album.artist_id.clone(),
        name: album.artist.clone(),
        cover_art: "artist-art".into(),
        album_count: 3,
        starred: "2023-02-03".into(),
        play_count: 27,
    };
    for version in [1, 2] {
        let fixture = Fixture::new();
        legacy_catalog(
            &fixture,
            version,
            &track,
            &album,
            std::slice::from_ref(&artist),
        );
        let cached = Library::cached(&fixture.path(), "endpoint\0user").unwrap();
        let reopened = fixture.open().view().unwrap();
        for view in [&*cached, &*reopened] {
            assert_eq!(
                serde_json::to_value(view.song(&track.id).unwrap()).unwrap(),
                serde_json::to_value(&track).unwrap()
            );
            assert_eq!(
                serde_json::to_value(view.album(&album.id).unwrap()).unwrap(),
                serde_json::to_value(&album).unwrap()
            );
            assert_eq!(
                serde_json::to_value(view.artist(&artist.id).unwrap()).unwrap(),
                serde_json::to_value(&artist).unwrap()
            );
        }
        let db = Connection::open(fixture.path().with_extension("sqlite3")).unwrap();
        let upgraded: i32 = db
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(upgraded, 3);
        for table in ["songs", "albums", "artists"] {
            let stmt = db.prepare(&format!("SELECT * FROM {table}")).unwrap();
            assert!(!stmt.column_names().contains(&"data"), "{table}");
        }
    }
}

#[test]
fn artist_detail_uses_only_album_credits_across_upgrade_and_refresh() {
    let fixture = Fixture::new();
    let artists = ["ar0", "ar1", "ar10"].map(|id| Artist {
        id: id.into(),
        name: "Same name".into(),
        ..Default::default()
    });
    let mut album = Album {
        id: "al0".into(),
        artist: "Same name".into(),
        artist_id: "ar10".into(),
        artists: ["ar10", "ar1"]
            .map(|id| ArtistRef {
                id: id.into(),
                name: "Same name".into(),
            })
            .into(),
        ..Default::default()
    };
    legacy_catalog(&fixture, 1, &song(0), &album, &artists);
    let mut store = fixture.open();
    let view = store.view().unwrap();
    assert!(view.artist_detail("missing").is_none());
    assert!(view.artist_detail("ar0").unwrap().albums.is_empty());
    for id in ["ar1", "ar10"] {
        let detail = view.artist_detail(id).unwrap();
        assert_eq!(detail.artist.id, id);
        assert_eq!(detail.albums.len(), 1);
        assert_eq!(detail.albums[0].id, "al0");
    }

    album.artists.clear();
    store.page(&[album], &[], true).unwrap();
    assert!(view.artist_detail("ar1").unwrap().albums.is_empty());
    assert_eq!(view.artist_detail("ar10").unwrap().albums.len(), 1);
}

#[test]
fn full_retry_does_not_duplicate_albums_when_the_server_returned_no_tracks() {
    let fixture = Fixture::new();
    let albums = [Album {
        id: "al0".into(),
        ..Default::default()
    }];
    let mut store = fixture.open();
    store.page(&albums, &[], false).unwrap();
    store.finish().unwrap();
    drop(store);
    let mut retry = fixture.open();
    retry.page(&albums, &[song(0)], false).unwrap();
    retry.finish().unwrap();
    let view = fixture.open().view().unwrap();
    assert_eq!(view.album_count(), 1);
    assert_eq!(view.song_count(), 1);
}

#[test]
fn interrupted_sync_is_browsable_but_not_reused_and_stale_writes_are_rejected() {
    let mut fixture = Fixture::new();
    let mut old = fixture.open();
    old.page(&[], &[song(0)], false).unwrap();
    assert_eq!(old.view().unwrap().song_count(), 1);
    fixture.session = Arc::default();
    let mut db = fixture.open();
    assert_eq!(db.view().unwrap().song_count(), 0);
    db.page(&[], &[song(1)], false).unwrap();
    db.finish().unwrap();
    assert!(old.page(&[], &[song(2)], false).is_err());
    let view = db.view().unwrap();
    assert_eq!(view.song_count(), 1);
    assert_eq!(view.song("s1").unwrap().title, "Track 1");
    clear(&fixture.path().with_extension("sqlite3")).unwrap();
    assert_eq!(fixture.open().view().unwrap().song_count(), 0);
}

#[test]
fn pages_match_stable_library_sort_including_rating_changes() {
    let fixture = Fixture::new();
    let mut db = fixture.open();
    let mut songs: Vec<_> = (0..135).map(song).collect();
    songs[4].title = "  Écho".into();
    songs[6].title = "écho  ".into();
    db.page(&[], &songs, false).unwrap();
    let view = db.view().unwrap();
    let ids = |songs: &[Song]| songs.iter().map(|s| s.id.clone()).collect::<Vec<_>>();
    let mut ratings = HashMap::new();
    for revision in 0..2 {
        if revision == 1 {
            ratings.insert("s39".to_owned(), 5);
        }
        for column in [
            SongSortColumn::Rating,
            SongSortColumn::Album,
            SongSortColumn::Title,
            SongSortColumn::Artist,
            SongSortColumn::Duration,
        ] {
            for dir in [SongSortDir::Asc, SongSortDir::Desc] {
                let mut expected = songs.clone();
                let sort = SongSort { column, dir };
                crate::pages_library::sort_songs(&mut expected, sort, &ratings);
                for start in [0, 50, 100] {
                    let page = view.song_page(start, start + 50, Some(sort), revision, &ratings);
                    assert_eq!(
                        ids(&page),
                        ids(&expected[start..(start + 50).min(expected.len())]),
                        "{sort:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn secondary_credits_genres_and_suggestion_fields_are_searchable() {
    let fixture = Fixture::new();
    let mut db = fixture.open();
    let guest = Artist {
        id: "guest".into(),
        name: "Étoile".into(),
        ..Default::default()
    };
    db.artists(std::slice::from_ref(&guest)).unwrap();
    let mut a = song(1);
    a.artists.push(ArtistRef {
        id: guest.id.clone(),
        name: guest.name.clone(),
    });
    a.genre = " Rock ".into();
    let mut b = song(2);
    b.artist = "Other;\tÉtoile".into();
    b.genre = "rock".into();
    let mut c = song(3);
    c.artists.push(ArtistRef {
        id: format!("\t{}", guest.id),
        name: "Different display name".into(),
    });
    db.page(&[], &[a, b, c, song(4)], false).unwrap();
    let view = db.view().unwrap();
    assert_eq!(view.artist_id(" étoile "), "guest");
    assert_eq!(view.artist_songs(&guest).len(), 3);
    assert_eq!(view.genres(), vec![("Rock".to_owned(), 2)]);
    assert_eq!(view.genre_songs("ROCK").len(), 2);
    let mut found = false;
    view.visit_suggestions(|title, extras, kind, id| {
        if matches!(kind, SuggestionKind::Song) && id == "s1" {
            found = title == "Track 1" && extras == ["Singer 1", "Record 0"];
        }
    });
    assert!(found);
}

#[test]
#[ignore = "manual release benchmark using a synthetic disk catalog"]
fn browse_catalog() {
    use std::time::Instant;
    let fixture = Fixture::new();
    let t = Instant::now();
    let mut db = fixture.open();
    for start in (0..22906).step_by(500) {
        let songs: Vec<_> = (start..(start + 500).min(22906)).map(song).collect();
        db.page(&[], &songs, false).unwrap();
    }
    db.finish().unwrap();
    drop(db);
    let built = t.elapsed();
    let t = Instant::now();
    let view = fixture.open().view().unwrap();
    let opened = t.elapsed();
    assert_eq!(view.song_count(), 22906);
    let ratings = HashMap::new();
    let t = Instant::now();
    for start in (0..22500).step_by(50) {
        assert_eq!(
            view.song_page(start, start + 50, None, 0, &ratings).len(),
            50
        );
    }
    let paging = t.elapsed() / 450;
    let t = Instant::now();
    for _ in 0..10000 {
        std::hint::black_box(view.song_page(22450, 22500, None, 0, &ratings));
    }
    let repaint = t.elapsed() / 10000;
    let t = Instant::now();
    let sort = SongSort {
        column: SongSortColumn::Title,
        dir: SongSortDir::Asc,
    };
    assert_eq!(
        view.song_page(22000, 22050, Some(sort), 0, &ratings).len(),
        50
    );
    let sorted = t.elapsed();
    let t = Instant::now();
    let mut hits = 0;
    view.visit_suggestions(|name, _, _, _| {
        if name.contains("Track 3") {
            hits += 1;
        }
    });
    assert!(hits > 0);
    println!(
        "insert {built:?}, reopen {opened:?}, 50-row page mean {paging:?}, cache hit mean {repaint:?}, title sort page 441 {sorted:?}, scan {:?}",
        t.elapsed()
    );
    // Exercise the post-sync worker with the catalog and its decoded page
    // still live.
    let mixes = view
        .generate_mixes(&Default::default(), &[], &[], &[], "benchmark", None, &[])
        .unwrap();
    assert!(!mixes.is_empty());
    assert!(
        mixes
            .iter()
            .flat_map(|m| &m.songs)
            .all(|s| !s.id.is_empty())
    );
}

#[test]
fn snapshot_publishes_changes_once_and_rejects_bad_pages() {
    let fixture = Fixture::new();
    let mut store = fixture.open();
    store.page(&[], &[song(0), song(1)], false).unwrap();
    store.finish().unwrap();
    store.begin_snapshot().unwrap();
    store.stage(&[], &[song(2)]).unwrap();
    assert!(store.stage(&[], &[song(2)]).is_err());
    assert!(store.stage(&[Album::default()], &[]).is_err());
    assert!(store.view().unwrap().song("s0").is_some());

    let mut songs: Vec<_> = (1..301).map(song).collect();
    for (plays, guest, changed) in [
        (1, false, true),
        (1, false, false),
        (2, false, true),
        (2, true, true),
        (2, true, false),
    ] {
        songs[0].artists = if guest {
            vec![ArtistRef {
                id: "extra".into(),
                name: "Guest".into(),
            }]
        } else {
            vec![]
        };
        songs[0].play_count = plays;
        store.begin_snapshot().unwrap();
        for page in songs.chunks(100) {
            store.stage(&[], page).unwrap();
        }
        assert_eq!(store.commit_snapshot(&[]).unwrap(), changed);
    }
    let view = fixture.open().view().unwrap();
    assert_eq!(view.song_count(), 300);
    assert!(view.song("s0").is_none());
    assert_eq!(view.song("s1").unwrap().artists[0].id, "extra");
    assert_eq!(view.song("s1").unwrap().play_count, 2);
    assert!(view.song("s300").is_some());
}

#[test]
fn snapshot_repairs_stale_album_counts_and_missing_album_rows() {
    let fixture = Fixture::new();
    let mut store = fixture.open();
    let album = Album {
        id: "al0".into(),
        name: "Record".into(),
        song_count: 3,
        ..Default::default()
    };
    store.begin_snapshot().unwrap();
    store.stage(&[album.clone()], &[song(0)]).unwrap();
    assert!(!store.snapshot_consistent().unwrap());
    let mismatches = store.snapshot_mismatches().unwrap();
    assert_eq!(mismatches.len(), 1);
    assert!(mismatches[0].exists);
    assert_eq!((mismatches[0].declared, mismatches[0].actual), (3, 1));

    let mut fixed = album.clone();
    fixed.song_count = 1;
    store.replace_staged_album(&fixed, &[song(0)]).unwrap();
    assert!(store.snapshot_consistent().unwrap());
    store.commit_snapshot(&[]).unwrap();
    assert_eq!(store.view().unwrap().album("al0").unwrap().song_count, 1);

    // A song pointing at an album omitted from the album listing keeps its
    // track and gets a synthetic album row instead of invalidating the scan.
    store.begin_snapshot().unwrap();
    let orphan = Song {
        album_id: "missing-album".into(),
        album: "Missing Album".into(),
        ..song(2)
    };
    store.stage(&[], &[orphan]).unwrap();
    let mismatches = store.snapshot_mismatches().unwrap();
    assert_eq!(mismatches.len(), 1);
    assert!(!mismatches[0].exists);
    store.normalize_staged_album("missing-album").unwrap();
    assert!(store.snapshot_consistent().unwrap());
}

#[test]
fn sync_repairs_stale_album_counts_from_getalbum() {
    use crate::api::SubsonicClient;
    use crate::model::Server;
    use crate::state::BackendMsg;
    use serde_json::json;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::sync::mpsc;

    let fixture = Fixture::new();
    let mut store = fixture.open();
    store
        .page(
            &[Album {
                id: "al0".into(),
                name: "Record".into(),
                song_count: 3,
                ..Default::default()
            }],
            &[song(0)],
            false,
        )
        .unwrap();
    store.finish().unwrap();
    drop(store);

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = SubsonicClient::new(
        Server {
            url: format!("http://{}", listener.local_addr().unwrap()),
            ..Default::default()
        },
        Some(fixture.root.clone()),
    );
    let server = std::thread::spawn(move || {
        let pages = vec![
            (
                "getArtists",
                json!({"artists":{"index":[{"artist":[{"id":"ar0","name":"Singer"}]}]}}),
            ),
            (
                "getAlbumList2",
                json!({"albumList2":{"album":[{"id":"al0","name":"Record","songCount":3}]}}),
            ),
            ("offset=1", json!({"albumList2":{}})),
            (
                "songOffset=0",
                json!({"searchResult3":{"song":[{"id":"s0","title":"Fixed","albumId":"al0"}]}}),
            ),
            ("search3", json!({"searchResult3":{}})),
            (
                "getAlbum?",
                json!({"album":{"id":"al0","name":"Record","songCount":3,
                    "song":[{"id":"s0","title":"Fixed","albumId":"al0"}]}}),
            ),
        ];
        for (request, mut body) in pages {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(&stream);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert!(line.contains(request), "expected {request}, got {line}");
            while {
                line.clear();
                reader.read_line(&mut line).unwrap() > 0 && line != "\r\n"
            } {}
            body["status"] = json!("ok");
            let payload = json!({"subsonic-response":body}).to_string();
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                payload.len()
            )
            .unwrap();
        }
    });
    let (tx, rx) = mpsc::channel();
    Prefetch {
        client: &client,
        tx: &tx,
        seq: 1,
        generation: 1,
        active: Arc::downgrade(&fixture.session),
    }
    .run(&fixture.path(), "endpoint\0user".into(), true, false);
    let msgs: Vec<_> = rx.try_iter().collect();
    server.join().unwrap();
    assert!(matches!(
        msgs.as_slice(),
        [
            BackendMsg::LibraryPage { changed: true, .. },
            BackendMsg::PrefetchSongsDone { error: None, reconciled: true, .. }
        ]
    ));
    let view = fixture.open().view().unwrap();
    assert_eq!(view.album("al0").unwrap().song_count, 1);
    assert_eq!(view.song("s0").unwrap().title, "Fixed");
}

#[test]
fn failed_snapshot_replacement_rolls_back_the_previous_catalog() {
    let fixture = Fixture::new();
    let mut store = fixture.open();
    store.page(&[], &[song(0)], false).unwrap();
    store.finish().unwrap();
    Connection::open(fixture.path().with_extension("sqlite3"))
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER fail_insert BEFORE INSERT ON songs
             BEGIN SELECT RAISE(ABORT, 'insert failed'); END;",
        )
        .unwrap();
    store.begin_snapshot().unwrap();
    store.stage(&[], &[song(1)]).unwrap();
    assert!(store.commit_snapshot(&[]).is_err());
    let view = fixture.open().view().unwrap();
    assert_eq!(view.song_count(), 1);
    assert!(view.song("s0").is_some());
}

#[test]
fn empty_snapshot_and_clear_never_resurrect_legacy_songs() {
    let fixture = Fixture::new();
    let legacy = LibraryCache {
        server_key: "endpoint\0user".into(),
        songs: vec![song(0)],
        albums: vec![],
    };
    let original = serde_json::to_vec(&legacy).unwrap();
    fs::write(fixture.path(), &original).unwrap();
    let mut store = fixture.open();
    assert_eq!(store.view().unwrap().song_count(), 1);
    store.begin_snapshot().unwrap();
    assert!(store.commit_snapshot(&[]).unwrap());
    drop(store);
    fs::write(fixture.path(), &original).unwrap();
    assert!(fixture.open().complete().unwrap());
    assert_eq!(fixture.open().view().unwrap().song_count(), 0);
    fs::write(fixture.path(), original).unwrap();
    clear(&fixture.path().with_extension("sqlite3")).unwrap();
    assert!(!fixture.open().complete().unwrap());
    assert_eq!(fixture.open().view().unwrap().song_count(), 0);
}

#[test]
fn sync_keeps_cached_rows_until_all_live_pages_agree() {
    use crate::api::SubsonicClient;
    use crate::model::{Route, Server};
    use crate::state::BackendMsg;
    use serde_json::json;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::sync::mpsc;

    let fixture = Fixture::new();
    let mut store = fixture.open();
    let old = Album {
        id: "al0".into(),
        name: "Old".into(),
        song_count: 2,
        ..Default::default()
    };
    store.page(&[old], &[song(0), song(1)], false).unwrap();
    store.finish().unwrap();
    let mut detail = DetailState::local(&store.view().unwrap(), &DetailKind::Album, "al0");
    drop(store);

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = SubsonicClient::new(
        Server {
            url: format!("http://{}", listener.local_addr().unwrap()),
            ..Default::default()
        },
        Some(fixture.root.clone()),
    );
    let server = std::thread::spawn(move || {
        let artists = json!({"artists":{"index":[{"artist":[{"id":"ar0","name":"Singer"}]}]}});
        let albums = json!({"albumList2":{"album":[{"id":"al0","name":"New","songCount":2,"artistId":"ar0"}]}});
        let first = json!({"searchResult3":{"song":[{"id":"s0","title":"Fixed","albumId":"al0","playCount":27}]}});
        let second =
            json!({"searchResult3":{"song":[{"id":"s2","title":"Added","albumId":"al0"}]}});
        let mut pages = Vec::new();
        for truncated in [true, false] {
            pages.push(("getArtists", artists.clone()));
            pages.push(("getAlbumList2", albums.clone()));
            pages.push(("offset=1", json!({"albumList2":{}})));
            pages.push(("songOffset=0", first.clone()));
            if !truncated {
                pages.push(("songOffset=1", second.clone()));
            }
            pages.push(("search3", json!({"searchResult3":{}})));
            if truncated {
                // Repair verification cannot confirm the missing track, so
                // the incomplete snapshot must still be rejected.
                pages.push(("getAlbum?", json!({"album": {}})));
            }
        }
        pages.push((
            "newest",
            json!({"albumList2":{"album":[{"id":"al1","name":"Recent","songCount":1}]}}),
        ));
        pages.push((
            "getAlbum?",
            json!({"album":{"id":"al1","name":"Recent","songCount":1,
            "song":[{"id":"s3","title":"Fresh","albumId":"al1"}]}}),
        ));
        pages.push(("offset=1", albums));
        pages.push(("getArtists", artists));
        for (request, mut body) in pages {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(&stream);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert!(line.contains(request), "expected {request}");
            while {
                line.clear();
                reader.read_line(&mut line).unwrap() > 0 && line != "\r\n"
            } {}
            body["status"] = json!("ok");
            let payload = json!({"subsonic-response":body}).to_string();
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                payload.len()
            )
            .unwrap();
        }
    });
    let run = |full, initial| {
        let (tx, rx) = mpsc::channel();
        Prefetch {
            client: &client,
            tx: &tx,
            seq: 1,
            generation: 1,
            active: Arc::downgrade(&fixture.session),
        }
        .run(&fixture.path(), "endpoint\0user".into(), full, initial);
        rx.try_iter().collect::<Vec<_>>()
    };
    let failed = run(true, true);
    assert!(matches!(
        failed.as_slice(),
        [
            BackendMsg::LibraryPage { changed: false, .. },
            BackendMsg::PrefetchSongsDone {
                error: Some(_),
                reconciled: false,
                ..
            }
        ]
    ));
    let view = fixture.open().view().unwrap();
    assert_eq!(view.album("al0").unwrap().name, "Old");
    assert_eq!(view.song("s0").unwrap().title, "Track 0");
    assert!(view.song("s1").is_some());

    let success = run(true, false);
    let [
        BackendMsg::LibraryPage {
            library,
            changed: true,
            ..
        },
        BackendMsg::PrefetchSongsDone {
            reconciled: true, ..
        },
    ] = success.as_slice()
    else {
        panic!("expected a committed refresh")
    };
    assert_eq!(library.song_count(), 2);
    assert_eq!(library.song("s0").unwrap().play_count, 27);
    assert!(library.song("s1").is_none());
    assert_eq!(library.song("s2").unwrap().title, "Added");
    detail.reconcile(library, &Route::Detail(DetailKind::Album, "al0".into()));
    let updated = detail.album.unwrap();
    assert_eq!(updated.album.name, "New");
    assert_eq!(updated.songs[0].title, "Fixed");
    assert_eq!(library.artist_detail("ar0").unwrap().albums.len(), 1);

    let delta = run(false, false);
    assert!(matches!(
        delta.as_slice(),
        [
            BackendMsg::LibraryPage { changed: true, .. },
            BackendMsg::PrefetchSongsDone {
                reconciled: false,
                error: None,
                db_error: None,
                ..
            }
        ]
    ));
    let persisted = fixture.open().view().unwrap();
    assert_eq!(persisted.song_count(), 3);
    assert_eq!(persisted.album_songs("al1")[0].title, "Fresh");
    server.join().unwrap();
}

#[test]
fn quick_polls_do_not_postpone_full_sync_or_spin_on_failure() {
    use std::time::{Duration, Instant};
    let mut schedule = Schedule::default();
    let start = Instant::now();
    schedule.finished(start, true);
    assert_eq!(schedule.due(start), Err(Duration::from_secs(300)));
    for i in 1..12 {
        let now = start + Duration::from_secs(300 * i);
        assert_eq!(schedule.due(now), Ok(false));
        schedule.finished(now, false);
    }
    let hour = start + Duration::from_secs(3600);
    assert_eq!(schedule.due(hour), Ok(true));
    schedule.finished(hour, false);
    assert!(schedule.due(hour).is_err());
    assert_eq!(schedule.due(hour + Duration::from_secs(300)), Ok(true));
}
