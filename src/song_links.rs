//! Resolves streaming-platform links for a song.
//!
//! Apple Music and Deezer have free, key-less search APIs, so we verify a real
//! track match there and build direct Apple/Deezer links plus a song.link
//! universal link from the matched track id. Spotify, YouTube Music and Yandex
//! have no key-less lookup, so they keep an honestly-labelled search link.
//! When neither catalogue matches, there is no universal link and the verified
//! rows read "Not available" instead of pointing at a dead page.

use std::time::Duration;

use serde_json::Value;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PlatformLink {
    pub url: String,
    pub is_search: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResolvedLinks {
    pub page_url: Option<String>,
    pub spotify: Option<PlatformLink>,
    pub apple_music: Option<PlatformLink>,
    pub youtube_music: Option<PlatformLink>,
    pub deezer: Option<PlatformLink>,
    pub yandex: Option<PlatformLink>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShareKind {
    Song,
    Album,
    Artist,
}

impl ShareKind {
    fn prefix(self) -> &'static str {
        match self {
            Self::Song => "song",
            Self::Album => "album",
            Self::Artist => "artist",
        }
    }
}

struct CatalogueMatch {
    url: String,
    track_id: i64,
}

pub fn cache_key(kind: ShareKind, title: &str, artist: &str) -> String {
    format!(
        "{}|{}|{}",
        kind.prefix(),
        title.trim().to_lowercase(),
        artist.trim().to_lowercase()
    )
}

fn system_country() -> String {
    for key in ["LC_ALL", "LC_MESSAGES", "LANG"] {
        let Ok(raw) = std::env::var(key) else { continue };
        let value = raw.trim();
        if value.is_empty() || value.eq_ignore_ascii_case("C") || value.eq_ignore_ascii_case("POSIX") {
            continue;
        }
        let base = value.split(['.', '@']).next().unwrap_or(value);
        if let Some((_, region)) = base.split_once(['_', '-']) {
            let region = region.trim();
            if region.len() == 2 && region.chars().all(|c| c.is_ascii_alphabetic()) {
                return region.to_ascii_uppercase();
            }
        }
    }
    "US".into()
}

fn http_client() -> Option<reqwest::blocking::Client> {
    reqwest::blocking::Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(10))
        .user_agent(format!("Aurora/{}", env!("CARGO_PKG_VERSION")))
        .build()
        .ok()
}

fn search_itunes(
    client: &reqwest::blocking::Client,
    title: &str,
    artist: &str,
    country: &str,
) -> Option<CatalogueMatch> {
    let search_query = format!("{} {}", primary_artist(artist), clean_title(title));
    let url = format!(
        "https://itunes.apple.com/search?term={}&media=music&entity=song&country={}&limit=10",
        encode_query(&search_query),
        encode_query(country),
    );
    let response = client.get(&url).send().ok()?;
    if !response.status().is_success() {
        return None;
    }
    let payload: Value = response.json().ok()?;
    let results = payload.get("results")?.as_array()?;
    let target = clean_title(title);
    let mut best: Option<(i32, bool, String, i64)> = None;
    for item in results {
        let Some(artist_name) = item.get("artistName").and_then(Value::as_str) else { continue };
        if !artist_matches(Some(artist_name), artist) {
            continue;
        }
        let Some(track_name) = item.get("trackName").and_then(Value::as_str) else { continue };
        let score = title_score(Some(track_name), &target);
        if score <= 0 {
            continue;
        }
        let Some(track_id) = item.get("trackId").and_then(Value::as_i64) else { continue };
        let Some(view_url) = item.get("trackViewUrl").and_then(Value::as_str) else { continue };
        let exact = is_exact_artist(Some(artist_name), artist);
        let replace = match &best {
            None => true,
            Some((best_score, best_exact, _, _)) => {
                score > *best_score || (score == *best_score && exact && !*best_exact)
            }
        };
        if replace {
            best = Some((score, exact, clean_store_url(view_url), track_id));
        }
    }
    let (_, _, url, track_id) = best?;
    Some(CatalogueMatch { url, track_id })
}

fn search_deezer_query(
    client: &reqwest::blocking::Client,
    title: &str,
    artist: &str,
    query: &str,
) -> Option<CatalogueMatch> {
    let url = format!(
        "https://api.deezer.com/search?q={}&limit=5",
        encode_query(query)
    );
    let response = client.get(&url).send().ok()?;
    if !response.status().is_success() {
        return None;
    }
    let payload: Value = response.json().ok()?;
    let results = payload.get("data")?.as_array()?;
    let target = clean_title(title);
    let mut best: Option<(i32, bool, String, i64)> = None;
    for item in results {
        let artist_name = item.get("artist").and_then(|a| a.get("name")).and_then(Value::as_str);
        if !artist_matches(artist_name, artist) {
            continue;
        }
        let track_name = item.get("title").and_then(Value::as_str);
        let score = title_score(track_name, &target);
        if score <= 0 {
            continue;
        }
        let Some(track_id) = item.get("id").and_then(Value::as_i64) else { continue };
        let Some(link) = item.get("link").and_then(Value::as_str) else { continue };
        let exact = is_exact_artist(artist_name, artist);
        let replace = match &best {
            None => true,
            Some((best_score, best_exact, _, _)) => {
                score > *best_score || (score == *best_score && exact && !*best_exact)
            }
        };
        if replace {
            best = Some((score, exact, link.to_string(), track_id));
        }
    }
    let (_, _, url, track_id) = best?;
    Some(CatalogueMatch { url, track_id })
}

fn search_deezer(
    client: &reqwest::blocking::Client,
    title: &str,
    artist: &str,
) -> Option<CatalogueMatch> {
    // The structured query is precise, but Deezer's search sometimes returns
    // nothing for it with non-Latin titles; fall back to a verified plain query.
    let escaped_artist = primary_artist(artist).replace('"', "\\\"");
    let escaped_title = clean_title(title).replace('"', "\\\"");
    let structured = format!("artist:\"{}\" track:\"{}\"", escaped_artist, escaped_title);
    search_deezer_query(client, title, artist, &structured).or_else(|| {
        let plain = format!("{} {}", primary_artist(artist), clean_title(title));
        search_deezer_query(client, title, artist, &plain)
    })
}

fn search_itunes_album(
    client: &reqwest::blocking::Client,
    album: &str,
    artist: &str,
    country: &str,
) -> Option<CatalogueMatch> {
    let search_query = format!("{} {}", primary_artist(artist), clean_title(album))
        .trim()
        .to_string();
    let url = format!(
        "https://itunes.apple.com/search?term={}&media=music&entity=album&country={}&limit=10",
        encode_query(&search_query),
        encode_query(country),
    );
    let response = client.get(&url).send().ok()?;
    if !response.status().is_success() {
        return None;
    }
    let payload: Value = response.json().ok()?;
    let results = payload.get("results")?.as_array()?;
    let target = clean_title(album);
    let mut best: Option<(i32, bool, String, i64)> = None;
    for item in results {
        let artist_name = item.get("artistName").and_then(Value::as_str);
        if !artist.trim().is_empty() && !artist_matches(artist_name, artist) {
            continue;
        }
        let collection_name = item.get("collectionName").and_then(Value::as_str);
        let score = title_score(collection_name, &target);
        if score <= 0 {
            continue;
        }
        let Some(collection_id) = item.get("collectionId").and_then(Value::as_i64) else { continue };
        if collection_id == 0 { continue; }
        let Some(view_url) = item.get("collectionViewUrl").and_then(Value::as_str) else { continue };
        if view_url.trim().is_empty() { continue; }
        let exact = is_exact_artist(artist_name, artist);
        let replace = match &best {
            None => true,
            Some((best_score, best_exact, _, _)) => {
                score > *best_score || (score == *best_score && exact && !*best_exact)
            }
        };
        if replace {
            best = Some((score, exact, clean_store_url(view_url), collection_id));
        }
    }
    let (_, _, url, id) = best?;
    Some(CatalogueMatch { url, track_id: id })
}

fn search_deezer_album_query(
    client: &reqwest::blocking::Client,
    album: &str,
    artist: &str,
    query: &str,
) -> Option<CatalogueMatch> {
    let url = format!(
        "https://api.deezer.com/search/album?q={}&limit=5",
        encode_query(query)
    );
    let response = client.get(&url).send().ok()?;
    if !response.status().is_success() {
        return None;
    }
    let payload: Value = response.json().ok()?;
    let results = payload.get("data")?.as_array()?;
    let target = clean_title(album);
    let mut best: Option<(i32, bool, String, i64)> = None;
    for item in results {
        let artist_name = item.get("artist").and_then(|a| a.get("name")).and_then(Value::as_str);
        if !artist.trim().is_empty() && !artist_matches(artist_name, artist) {
            continue;
        }
        let title = item.get("title").and_then(Value::as_str);
        let score = title_score(title, &target);
        if score <= 0 {
            continue;
        }
        let Some(album_id) = item.get("id").and_then(Value::as_i64) else { continue };
        if album_id == 0 { continue; }
        let Some(link) = item.get("link").and_then(Value::as_str) else { continue };
        if link.trim().is_empty() { continue; }
        let exact = is_exact_artist(artist_name, artist);
        let replace = match &best {
            None => true,
            Some((best_score, best_exact, _, _)) => {
                score > *best_score || (score == *best_score && exact && !*best_exact)
            }
        };
        if replace {
            best = Some((score, exact, link.to_string(), album_id));
        }
    }
    let (_, _, url, id) = best?;
    Some(CatalogueMatch { url, track_id: id })
}

fn search_deezer_album(
    client: &reqwest::blocking::Client,
    album: &str,
    artist: &str,
) -> Option<CatalogueMatch> {
    let escaped_artist = primary_artist(artist).replace('"', "\\\"");
    let escaped_album = clean_title(album).replace('"', "\\\"");
    let structured = if escaped_artist.trim().is_empty() {
        format!("album:\"{}\"", escaped_album)
    } else {
        format!("artist:\"{}\" album:\"{}\"", escaped_artist, escaped_album)
    };
    search_deezer_album_query(client, album, artist, &structured).or_else(|| {
        let plain = format!("{} {}", primary_artist(artist), clean_title(album));
        search_deezer_album_query(client, album, artist, plain.trim())
    })
}

fn search_itunes_artist(
    client: &reqwest::blocking::Client,
    artist: &str,
    country: &str,
) -> Option<CatalogueMatch> {
    let url = format!(
        "https://itunes.apple.com/search?term={}&media=music&entity=musicArtist&country={}&limit=5",
        encode_query(artist.trim()),
        encode_query(country),
    );
    let response = client.get(&url).send().ok()?;
    if !response.status().is_success() {
        return None;
    }
    let payload: Value = response.json().ok()?;
    let results = payload.get("results")?.as_array()?;
    let target = fold(artist);
    for item in results {
        let Some(name) = item.get("artistName").and_then(Value::as_str) else { continue };
        if fold(name) != target {
            continue;
        }
        let Some(link) = item.get("artistLinkUrl").and_then(Value::as_str) else { continue };
        if link.trim().is_empty() {
            continue;
        }
        return Some(CatalogueMatch {
            url: clean_store_url(link),
            track_id: item.get("artistId").and_then(Value::as_i64).unwrap_or(0),
        });
    }
    None
}

fn search_deezer_artist(
    client: &reqwest::blocking::Client,
    artist: &str,
) -> Option<CatalogueMatch> {
    let url = format!(
        "https://api.deezer.com/search/artist?q={}&limit=5",
        encode_query(artist.trim())
    );
    let response = client.get(&url).send().ok()?;
    if !response.status().is_success() {
        return None;
    }
    let payload: Value = response.json().ok()?;
    let results = payload.get("data")?.as_array()?;
    let target = fold(artist);
    for item in results {
        let Some(id) = item.get("id").and_then(Value::as_i64) else { continue };
        if id == 0 { continue; }
        let Some(link) = item.get("link").and_then(Value::as_str) else { continue };
        if link.trim().is_empty() { continue; }
        let Some(name) = item.get("name").and_then(Value::as_str) else { continue };
        if fold(name) == target {
            return Some(CatalogueMatch { url: link.to_string(), track_id: id });
        }
    }
    None
}

fn fallback_links(title: &str, artist: &str) -> ResolvedLinks {
    let search = |url: String| Some(PlatformLink { url, is_search: true });
    ResolvedLinks {
        page_url: None,
        spotify: search(spotify_search_url(title, artist)),
        apple_music: None,
        youtube_music: search(youtube_music_search_url(title, artist)),
        deezer: None,
        yandex: search(yandex_search_url(title, artist)),
    }
}

fn direct_link(hit: Option<CatalogueMatch>) -> Option<PlatformLink> {
    hit.map(|h| PlatformLink { url: h.url, is_search: false })
}

pub fn fetch_links(title: &str, artist: &str) -> ResolvedLinks {
    let (apple, deezer) = if let Some(client) = http_client() {
        let country = system_country();
        let title1 = title.to_string();
        let artist1 = artist.to_string();
        let title2 = title.to_string();
        let artist2 = artist.to_string();
        std::thread::scope(|scope| {
            let c1 = client.clone();
            let c2 = client.clone();
            let apple = scope.spawn(move || search_itunes(&c1, &title1, &artist1, &country));
            let deezer = scope.spawn(move || search_deezer(&c2, &title2, &artist2));
            (
                apple.join().unwrap_or(None),
                deezer.join().unwrap_or(None),
            )
        })
    } else {
        (None, None)
    };

    let page_url = if let Some(hit) = &apple {
        Some(format!("https://song.link/i/{}", hit.track_id))
    } else if let Some(hit) = &deezer {
        Some(format!("https://song.link/d/{}", hit.track_id))
    } else {
        None
    };

    ResolvedLinks {
        page_url,
        apple_music: direct_link(apple),
        deezer: direct_link(deezer),
        ..fallback_links(title, artist)
    }
}

pub fn fetch_album_links(album: &str, artist: &str) -> ResolvedLinks {
    let album = album.trim();
    if album.is_empty() {
        return ResolvedLinks::default();
    }
    let (apple, deezer) = if let Some(client) = http_client() {
        let country = system_country();
        let album1 = album.to_string();
        let artist1 = artist.to_string();
        let album2 = album.to_string();
        let artist2 = artist.to_string();
        std::thread::scope(|scope| {
            let c1 = client.clone();
            let c2 = client.clone();
            let apple = scope.spawn(move || search_itunes_album(&c1, &album1, &artist1, &country));
            let deezer = scope.spawn(move || search_deezer_album(&c2, &album2, &artist2));
            (
                apple.join().unwrap_or(None),
                deezer.join().unwrap_or(None),
            )
        })
    } else {
        (None, None)
    };
    ResolvedLinks {
        apple_music: direct_link(apple),
        deezer: direct_link(deezer),
        ..fallback_links(album, artist)
    }
}

pub fn fetch_artist_links(artist: &str) -> ResolvedLinks {
    let artist = artist.trim();
    if artist.is_empty() {
        return ResolvedLinks::default();
    }
    let (apple, deezer) = if let Some(client) = http_client() {
        let country = system_country();
        let artist1 = artist.to_string();
        let artist2 = artist.to_string();
        std::thread::scope(|scope| {
            let c1 = client.clone();
            let c2 = client.clone();
            let apple = scope.spawn(move || search_itunes_artist(&c1, &artist1, &country));
            let deezer = scope.spawn(move || search_deezer_artist(&c2, &artist2));
            (
                apple.join().unwrap_or(None),
                deezer.join().unwrap_or(None),
            )
        })
    } else {
        (None, None)
    };
    ResolvedLinks {
        apple_music: direct_link(apple),
        deezer: direct_link(deezer),
        ..fallback_links("", artist)
    }
}

pub fn fetch_for_kind(kind: ShareKind, title: &str, artist: &str) -> ResolvedLinks {
    match kind {
        ShareKind::Song => fetch_links(title, artist),
        ShareKind::Album => fetch_album_links(title, artist),
        ShareKind::Artist => fetch_artist_links(title),
    }
}

// ---------------------------------------------------------------------------
// Query normalisation and matching
// ---------------------------------------------------------------------------

fn fold_char(c: char) -> char {
    match c {
        '’' | '‘' | 'ʼ' | '`' => '\'',
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' => 'a',
        'æ' => 'a',
        'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' => 'c',
        'ď' | 'đ' => 'd',
        'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' => 'e',
        'ğ' | 'ĝ' | 'ġ' | 'ģ' => 'g',
        'ì' | 'í' | 'î' | 'ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' | 'ı' => 'i',
        'ł' => 'l',
        'ñ' | 'ń' | 'ņ' | 'ň' => 'n',
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'ŏ' | 'ő' => 'o',
        'œ' => 'o',
        'ř' | 'ŕ' => 'r',
        'ś' | 'ŝ' | 'ş' | 'š' => 's',
        'ß' => 's',
        'ţ' | 'ť' | 'ŧ' => 't',
        'ù' | 'ú' | 'û' | 'ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' => 'u',
        'ý' | 'ÿ' | 'ŷ' => 'y',
        'ź' | 'ż' | 'ž' => 'z',
        other => other,
    }
}

pub fn fold(s: &str) -> String {
    s.chars()
        .flat_map(|c| c.to_lowercase())
        .map(fold_char)
        .collect()
}

fn has_word_prefix(s: &str, prefix: &str) -> bool {
    let Some(rest) = s.strip_prefix(prefix) else { return false };
    match rest.chars().next() {
        None => true,
        Some(c) => !c.is_alphanumeric(),
    }
}

fn find_ci(haystack: &str, needle: &str) -> Option<(usize, usize)> {
    if needle.is_empty() {
        return Some((0, 0));
    }
    let chars: Vec<(usize, char)> = haystack.char_indices().collect();
    let h_fold: Vec<char> = chars
        .iter()
        .map(|&(_, c)| fold_char(c.to_lowercase().next().unwrap_or(c)))
        .collect();
    let n_fold: Vec<char> = needle
        .chars()
        .map(|c| fold_char(c.to_lowercase().next().unwrap_or(c)))
        .collect();
    if n_fold.len() > h_fold.len() {
        return None;
    }
    for start in 0..=(h_fold.len() - n_fold.len()) {
        if h_fold[start..start + n_fold.len()] == n_fold[..] {
            let start_byte = chars[start].0;
            let end_index = start + n_fold.len();
            let end_byte = if end_index < chars.len() {
                chars[end_index].0
            } else {
                haystack.len()
            };
            return Some((start_byte, end_byte));
        }
    }
    None
}

pub fn primary_artist(artist: &str) -> String {
    const SEPARATORS: [&str; 17] = [
        " • ", " •", "• ", "•", " feat.", " feat ", " featuring", " ft.", " ft ",
        " & ", ", ", " x ", " vs. ", " vs ", " with ", " / ", ";",
    ];
    let mut result = artist.to_string();
    for sep in SEPARATORS {
        let Some((byte, rest_at)) = find_ci(&result, sep) else { continue };
        let head = result[..byte].trim();
        if head.is_empty() {
            result = result[rest_at..].to_string();
        } else {
            result = head.to_string();
        }
    }
    result.trim().to_string()
}

fn starts_with_credit_keyword(raw: &str) -> bool {
    let lower: String = raw.chars().flat_map(|c| c.to_lowercase()).collect();
    let trimmed = lower.trim_start();
    for keyword in ["feat", "ft"] {
        if let Some(rest) = trimmed.strip_prefix(keyword) {
            let rest = rest.strip_prefix('.').unwrap_or(rest);
            if rest.chars().next().is_some_and(char::is_whitespace) {
                return true;
            }
        }
    }
    for keyword in ["featuring", "with"] {
        if let Some(rest) = trimmed.strip_prefix(keyword) {
            if rest.chars().next().is_some_and(char::is_whitespace) {
                return true;
            }
        }
    }
    false
}

fn bracket_is_credit(inner: &str) -> bool {
    starts_with_credit_keyword(inner)
}

fn remove_bracket_credits(title: &str) -> String {
    let mut chars: Vec<char> = title.chars().collect();
    loop {
        let mut removed = false;
        let mut i = 0usize;
        while i < chars.len() {
            let open = chars[i];
            if open == '(' || open == '[' {
                let close = if open == '(' { ')' } else { ']' };
                let mut depth = 0usize;
                let mut j = i;
                while j < chars.len() {
                    if chars[j] == open {
                        depth += 1;
                    } else if chars[j] == close {
                        depth = depth.saturating_sub(1);
                        if depth == 0 {
                            break;
                        }
                    }
                    j += 1;
                }
                if j < chars.len() {
                    let inner: String = chars[i + 1..j].iter().collect();
                    if bracket_is_credit(&inner) {
                        chars.drain(i..=j);
                        removed = true;
                        break;
                    }
                }
            }
            i += 1;
        }
        if !removed {
            break;
        }
    }
    chars.into_iter().collect()
}

fn strip_trailing_credit(title: &str) -> String {
    let lower: Vec<char> = title.chars().flat_map(|c| c.to_lowercase()).collect();
    let original: Vec<char> = title.chars().collect();
    let mut i = 0usize;
    while i < lower.len() {
        if lower[i].is_whitespace() {
            let rest: String = lower[i + 1..].iter().collect();
            let keyword_match = {
                let trimmed = rest.trim_start();
                if trimmed.starts_with("featuring") {
                    let remaining = &trimmed["featuring".len()..];
                    trimmed.starts_with("featuring")
                        && remaining.chars().next().is_some_and(char::is_whitespace)
                } else {
                    let mut matched = false;
                    for keyword in ["feat", "ft"] {
                        if let Some(after) = trimmed.strip_prefix(keyword) {
                            let after = after.strip_prefix('.').unwrap_or(after);
                            if after.chars().next().is_some_and(char::is_whitespace) {
                                matched = true;
                                break;
                            }
                        }
                    }
                    matched
                }
            };
            if keyword_match {
                return original[..i].iter().collect();
            }
        }
        i += 1;
    }
    title.to_string()
}

pub fn clean_title(title: &str) -> String {
    let mut cleaned = remove_bracket_credits(title);
    cleaned = strip_trailing_credit(&cleaned);
    // Drop an unbalanced closing bracket left behind by nested credits.
    loop {
        let mut chars: Vec<char> = cleaned.chars().collect();
        while let Some(&last) = chars.last() {
            if last == ')' || last == ']' {
                let open = if last == ')' { '(' } else { '[' };
                let closes = chars.iter().filter(|&&c| c == last).count();
                let opens = chars.iter().filter(|&&c| c == open).count();
                if closes > opens {
                    chars.pop();
                    continue;
                }
            }
            break;
        }
        let next: String = chars.into_iter().collect();
        let trimmed = next.trim().to_string();
        if trimmed == cleaned {
            break;
        }
        cleaned = trimmed;
    }
    let cleaned = cleaned.trim().to_string();
    if cleaned.is_empty() {
        title.trim().to_string()
    } else {
        cleaned
    }
}

pub fn artist_matches(candidate: Option<&str>, query: &str) -> bool {
    let Some(candidate) = candidate else { return false };
    let c = fold(candidate);
    let q = fold(&primary_artist(query));
    if c.chars().count() < 2 || q.chars().count() < 2 {
        return false;
    }
    if c == q {
        return true;
    }
    has_word_prefix(&c, &q) || has_word_prefix(&q, &c)
}

pub fn is_exact_artist(candidate: Option<&str>, query: &str) -> bool {
    let Some(candidate) = candidate else { return false };
    let c = fold(candidate);
    c == fold(query) || c == fold(&primary_artist(query))
}

fn strip_brackets_for_score(s: &str) -> String {
    let mut out = String::new();
    let mut depth = 0usize;
    for c in s.chars() {
        match c {
            '[' | '(' => {
                depth += 1;
            }
            ']' | ')' => {
                depth = depth.saturating_sub(1);
            }
            _ if depth == 0 => out.push(c),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn title_score(track_name: Option<&str>, target: &str) -> i32 {
    let Some(track_name) = track_name else { return 0 };
    let n = fold(track_name);
    let t = fold(target);
    if n.is_empty() || t.is_empty() {
        return 0;
    }
    if n == t {
        return 1000;
    }
    let stripped = strip_brackets_for_score(&n);
    if stripped == t {
        return 700 - n.chars().count().min(99) as i32;
    }
    if n.contains(&t) || t.contains(&n) {
        let n_len = n.chars().count().max(1);
        let t_len = t.chars().count().max(1);
        let overlap = (100 * n_len.min(t_len)) / n_len.max(t_len);
        return 200 + overlap as i32;
    }
    0
}

pub fn fallback_query(title: &str, artist: &str) -> String {
    let cleaned_artist = artist.replace('•', " ").replace(';', " ");
    format!("{} {}", cleaned_artist, title)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn encode_query(s: &str) -> String {
    let mut out = String::new();
    for b in s.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(*b as char)
            }
            other => out.push_str(&format!("%{:02X}", other)),
        }
    }
    out
}

pub fn spotify_search_url(title: &str, artist: &str) -> String {
    format!(
        "https://open.spotify.com/search/{}",
        encode_query(&fallback_query(title, artist))
    )
}

pub fn youtube_music_search_url(title: &str, artist: &str) -> String {
    format!(
        "https://music.youtube.com/search?q={}",
        encode_query(&fallback_query(title, artist))
    )
}

pub fn yandex_search_url(title: &str, artist: &str) -> String {
    format!(
        "https://music.yandex.com/search?text={}",
        encode_query(&fallback_query(title, artist))
    )
}

pub fn clean_store_url(url: &str) -> String {
    let Ok(mut parsed) = reqwest::Url::parse(url) else {
        return url.to_string();
    };
    let kept: Vec<(String, String)> = parsed
        .query_pairs()
        .filter(|(key, _)| key != "uo")
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect();
    if kept.is_empty() {
        parsed.set_query(None);
    } else {
        let mut pairs = parsed.query_pairs_mut();
        pairs.clear();
        pairs.extend_pairs(kept.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    }
    parsed.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn primary_artist_extracts_lead_credit() {
        assert_eq!(primary_artist("Alesso"), "Alesso");
        assert_eq!(primary_artist("Armand van Helden • KAREN HARDING"), "Armand van Helden");
        assert_eq!(primary_artist("Calvin Harris feat. Rihanna"), "Calvin Harris");
        assert_eq!(primary_artist("Jax Jones ft. Demi Lovato"), "Jax Jones");
        assert_eq!(primary_artist("Alesso featuring Tove Lo"), "Alesso");
        assert_eq!(primary_artist("Kygo with Selena Gomez"), "Kygo");
        assert_eq!(primary_artist("Martin Garrix vs. Tiësto"), "Martin Garrix");
        assert_eq!(primary_artist("Jax Jones x Martin Solveig"), "Jax Jones");
        assert_eq!(primary_artist("AC/DC"), "AC/DC");
        assert_eq!(primary_artist("Sunday Service / Choir"), "Sunday Service");
        assert_eq!(primary_artist("• Madonna"), "Madonna");
        assert_eq!(primary_artist("; DJ Snake"), "DJ Snake");
        assert_eq!(primary_artist("Tyler, The Creator"), "Tyler");
        assert_eq!(primary_artist("whitek3d; litk3d"), "whitek3d");
        assert_eq!(primary_artist("   "), "");
    }

    #[test]
    fn clean_title_strips_featured_credits_only() {
        assert_eq!(clean_title("Titanium (feat. Sia)"), "Titanium");
        assert_eq!(clean_title("Instruction (ft. Demi Lovato)"), "Instruction");
        assert_eq!(clean_title("Wild (featuring Troye Sivan)"), "Wild");
        assert_eq!(clean_title("Stay (with Justin Bieber)"), "Stay");
        assert_eq!(clean_title("I Won't Let You Down (Extended Mix)"), "I Won't Let You Down (Extended Mix)");
        assert_eq!(clean_title("Icarus (Feathers)"), "Icarus (Feathers)");
        assert_eq!(clean_title("Alive (Ftercare)"), "Alive (Ftercare)");
        assert_eq!(clean_title("Titanium feat. Sia"), "Titanium");
        assert_eq!(clean_title("Titanium [feat. Sia]"), "Titanium");
        assert_eq!(clean_title("Wild featuring Troye Sivan"), "Wild");
        assert_eq!(clean_title("Song (feat. A (Live))"), "Song");
        assert!(!clean_title("(feat. Nobody)").is_empty());
        assert_eq!(clean_title("Sunrise (Won't Get Lost)"), "Sunrise (Won't Get Lost)");
    }

    #[test]
    fn artist_matching_requires_word_boundaries_and_both_names() {
        assert!(artist_matches(Some("Alesso"), "Alesso"));
        assert!(artist_matches(Some("Alesso"), "Alesso • Zara Larsson"));
        assert!(artist_matches(Some("Alesso & Zara Larsson"), "Alesso"));
        assert!(artist_matches(Some("ALESSO"), "alesso"));
        assert!(artist_matches(Some("whitek3d"), "whitek3d; litk3d"));
        assert!(artist_matches(Some("Sinead O'Connor"), "Sinéad O’Connor"));
        assert!(artist_matches(Some("Beyoncé"), "Beyonce"));
        assert!(artist_matches(Some("Tyler, The Creator"), "Tyler, The Creator"));
        assert!(!artist_matches(Some("Rihanna"), "Calvin Harris"));
        assert!(!artist_matches(None, "Alesso"));
        assert!(!artist_matches(Some(""), "Alesso"));
        assert!(!artist_matches(Some("Alesso"), ""));
        assert!(!artist_matches(Some("Paul Simon"), "Simon & Garfunkel"));
        assert!(!artist_matches(Some("Sacred Reich"), "AC/DC"));
        assert!(!artist_matches(Some("Xavier"), "X"));
    }

    #[test]
    fn title_scoring_rejects_unrelated_titles_and_prefers_exact_matches() {
        let target = "destinations";
        let exact = title_score(Some("Destinations"), target);
        let mixed = title_score(Some("Destinations [Mixed]"), target);
        let longer = title_score(Some("Destinations Reprise"), target);
        assert_eq!(exact, 1000);
        assert!(exact > mixed && mixed > longer);
        assert_eq!(title_score(Some("Destinations"), "destinations"), 1000);
        assert_eq!(title_score(Some("Don’t Stop Me Now"), "Don't Stop Me Now"), 1000);
        assert_eq!(title_score(Some("Hello"), target), 0);
        assert_eq!(title_score(None, target), 0);
        let real = title_score(Some("Everybody's Free (To Feel Good)"), "Everybody's Free (To Feel Good) [Mixed]");
        let decoy = title_score(Some("Free"), "Everybody's Free (To Feel Good) [Mixed]");
        assert!(real > decoy && decoy > 0);
        assert_eq!(title_score(Some("Surf Nicaragua"), "Thunderstruck"), 0);
    }

    #[test]
    fn query_encoding_and_fallback_urls_escape_dangerous_characters() {
        assert_eq!(encode_query("Simon & Garfunkel"), "Simon%20%26%20Garfunkel");
        assert_eq!(encode_query("Feu! Chatterton"), "Feu%21%20Chatterton");
        assert_eq!(encode_query("Ce qu’on devient"), "Ce%20qu%E2%80%99on%20devient");
        assert_eq!(encode_query("久石譲"), "%E4%B9%85%E7%9F%B3%E8%AD%B2");
        assert_eq!(fallback_query("Destinations", "Alesso"), "Alesso Destinations");
        let q = fallback_query("Turn It Around", "Alesso • Zara Larsson");
        assert_eq!(q, "Alesso Zara Larsson Turn It Around");
        assert!(!q.contains("  "));
        assert_eq!(
            fallback_query("Игрушка", "whitek3d; litk3d"),
            "whitek3d litk3d Игрушка"
        );
        for url in [
            spotify_search_url("Ce qu’on devient", "Feu! Chatterton"),
            youtube_music_search_url("Ce qu’on devient", "Feu! Chatterton"),
            yandex_search_url("Ce qu’on devient", "Feu! Chatterton"),
        ] {
            assert!(url.contains("Chatterton"), "{url}");
        }
    }


    #[test]
    fn cache_keys_include_the_share_kind() {
        assert_eq!(
            cache_key(ShareKind::Song, " Song ", "Artist"),
            "song|song|artist"
        );
        assert_eq!(
            cache_key(ShareKind::Album, "Album", "Artist"),
            "album|album|artist"
        );
        assert_eq!(
            cache_key(ShareKind::Artist, "Artist", ""),
            "artist|artist|"
        );
        assert_ne!(
            cache_key(ShareKind::Song, "Same", "Artist"),
            cache_key(ShareKind::Album, "Same", "Artist")
        );
    }

    #[test]
    fn store_urls_drop_apple_tracking_parameter() {
        assert_eq!(
            clean_store_url("https://music.apple.com/fr/album/destinations/1440859007?i=1440859023&uo=4"),
            "https://music.apple.com/fr/album/destinations/1440859007?i=1440859023"
        );
        assert_eq!(
            clean_store_url("https://music.apple.com/fr/album/x/1?uo=4"),
            "https://music.apple.com/fr/album/x/1"
        );
        assert_eq!(
            clean_store_url("https://www.deezer.com/track/100068948"),
            "https://www.deezer.com/track/100068948"
        );
    }
}
