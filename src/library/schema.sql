CREATE TABLE IF NOT EXISTS main.catalog (
    server_key TEXT NOT NULL,
    complete INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS main.songs (
    pos INTEGER PRIMARY KEY, id TEXT NOT NULL, title TEXT NOT NULL,
    album TEXT NOT NULL, album_id TEXT NOT NULL, artist TEXT NOT NULL,
    artist_id TEXT NOT NULL, genre TEXT NOT NULL, genre_key TEXT NOT NULL,
    duration INTEGER NOT NULL, rating INTEGER NOT NULL, plays INTEGER NOT NULL,
    title_key TEXT NOT NULL, album_key TEXT NOT NULL, artist_key TEXT NOT NULL,
    track INTEGER NOT NULL, disc_number INTEGER NOT NULL, year INTEGER NOT NULL,
    cover_art TEXT NOT NULL, bit_rate INTEGER NOT NULL, suffix TEXT NOT NULL,
    content_type TEXT NOT NULL, size INTEGER NOT NULL, path TEXT NOT NULL,
    starred TEXT NOT NULL, created TEXT NOT NULL, track_gain REAL, album_gain REAL
);
CREATE TABLE IF NOT EXISTS main.credits (
    song_pos INTEGER NOT NULL REFERENCES songs(pos) ON DELETE CASCADE,
    ordinal INTEGER NOT NULL, artist_id TEXT NOT NULL, name TEXT NOT NULL,
    PRIMARY KEY (song_pos, ordinal)
) WITHOUT ROWID;
-- Extra lookup spellings only. Keep the original display credits intact.
CREATE TABLE IF NOT EXISTS main.song_aliases (
    song_pos INTEGER NOT NULL REFERENCES songs(pos) ON DELETE CASCADE,
    artist_id TEXT NOT NULL, name TEXT NOT NULL,
    PRIMARY KEY (song_pos, artist_id, name)
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS main.albums (
    pos INTEGER PRIMARY KEY, id TEXT NOT NULL, name TEXT NOT NULL,
    artist TEXT NOT NULL, name_key TEXT NOT NULL, song_count INTEGER NOT NULL,
    artist_id TEXT NOT NULL, cover_art TEXT NOT NULL, duration INTEGER NOT NULL,
    year INTEGER NOT NULL, release_date TEXT NOT NULL, original_release_date TEXT NOT NULL,
    genre TEXT NOT NULL, starred TEXT NOT NULL, created TEXT NOT NULL, play_count INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS main.album_credits (
    album_pos INTEGER NOT NULL REFERENCES albums(pos) ON DELETE CASCADE,
    ordinal INTEGER NOT NULL, artist_id TEXT NOT NULL, name TEXT NOT NULL,
    PRIMARY KEY (album_pos, ordinal)
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS main.artists (
    pos INTEGER PRIMARY KEY, id TEXT NOT NULL, name TEXT NOT NULL, name_key TEXT NOT NULL,
    cover_art TEXT NOT NULL, album_count INTEGER NOT NULL, starred TEXT NOT NULL, play_count INTEGER NOT NULL
);
PRAGMA main.user_version=3;
