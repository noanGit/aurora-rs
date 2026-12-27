use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::model::*;

fn canonical_server_url(raw: &str) -> String {
    let mut url = raw.trim().to_ascii_lowercase();
    if url.is_empty() {
        return url;
    }
    if !url.starts_with("http://") && !url.starts_with("https://") {
        url = format!("http://{}", url);
    }
    while url.ends_with('/') {
        url.pop();
    }
    url
}

fn server_matches(a: &Server, b: &Server) -> bool {
    if a.username.trim() != b.username.trim() {
        return false;
    }
    let a_urls = [canonical_server_url(&a.url), canonical_server_url(&a.local_url)];
    let b_urls = [canonical_server_url(&b.url), canonical_server_url(&b.local_url)];
    a_urls
        .iter()
        .any(|au| !au.is_empty() && b_urls.iter().any(|bu| au == bu))
}

fn is_placeholder_friendly(name: &str) -> bool {
    let name = name.trim();
    name.is_empty() || name.eq_ignore_ascii_case("Server")
}

fn fresh_server_id(base: &str, used: &mut HashSet<String>) -> String {
    let mut n = 1usize;
    loop {
        let candidate = format!("{}-{}", base, n);
        if used.insert(candidate.clone()) {
            return candidate;
        }
        n += 1;
    }
}

fn merge_secret(dst: &mut Secret, src: &Secret) {
    if dst.password.is_empty() {
        dst.password = src.password.clone();
    }
    if dst.api_key.is_empty() {
        dst.api_key = src.api_key.clone();
    }
    for (key, value) in &src.headers {
        dst.headers
            .entry(key.clone())
            .or_insert_with(|| value.clone());
    }
    if dst.lastfm_api_key.is_empty() {
        dst.lastfm_api_key = src.lastfm_api_key.clone();
    }
    if dst.gemini_api_key.is_empty() {
        dst.gemini_api_key = src.gemini_api_key.clone();
    }
    if dst.slskd_password.is_empty() {
        dst.slskd_password = src.slskd_password.clone();
    }
    if dst.lyrics_server_password.is_empty() {
        dst.lyrics_server_password = src.lyrics_server_password.clone();
    }
}

fn merge_server_into(dst: &mut Server, src: &Server) {
    if dst.url.trim().is_empty() && !src.url.trim().is_empty() {
        dst.url = src.url.clone();
    }
    if dst.local_url.trim().is_empty() && !src.local_url.trim().is_empty() {
        dst.local_url = src.local_url.clone();
    }
    if dst.username.trim().is_empty() && !src.username.trim().is_empty() {
        dst.username = src.username.clone();
    }
    if is_placeholder_friendly(&dst.friendly_name)
        && !is_placeholder_friendly(&src.friendly_name)
    {
        dst.friendly_name = src.friendly_name.clone();
    }
}

fn server_can_merge(a: &Server, b: &Server) -> bool {
    if server_matches(a, b) {
        return true;
    }
    !a.id.trim().is_empty()
        && a.id == b.id
        && (!server_has_url(a) || !server_has_url(b))
}

fn server_has_url(server: &Server) -> bool {
    !canonical_server_url(&server.url).is_empty() || !canonical_server_url(&server.local_url).is_empty()
}

/// Normalize persisted servers in place: assign missing ids, merge duplicate
/// entries (same endpoint/user or duplicate id), combine their secrets, and
/// keep `current_server` pointing at the surviving entry. Returns true when
/// anything changed and should be written back to disk.
pub fn normalize_servers(
    cfg: &mut Config,
    secrets: &mut HashMap<String, Secret>,
) -> bool {
    let mut changed = false;
    let original_len = cfg.servers.len();
    let mut used_ids: HashSet<String> = cfg
        .servers
        .iter()
        .filter(|s| !s.id.trim().is_empty())
        .map(|s| s.id.clone())
        .collect();
    for server in &mut cfg.servers {
        if server.id.trim().is_empty() {
            let id = fresh_server_id("server", &mut used_ids);
            if let Some(secret) = secrets.remove("") {
                secrets.insert(id.clone(), secret);
            }
            server.id = id;
            changed = true;
        }
    }

    let n = cfg.servers.len();
    let mut parent: Vec<usize> = (0..n).collect();
    fn find(parent: &mut [usize], i: usize) -> usize {
        if parent[i] != i {
            let root = find(parent, parent[i]);
            parent[i] = root;
        }
        parent[i]
    }
    for i in 0..n {
        for j in 0..i {
            if server_can_merge(&cfg.servers[i], &cfg.servers[j]) {
                let a = find(&mut parent, i);
                let b = find(&mut parent, j);
                if a != b {
                    parent[a] = b;
                }
            }
        }
    }

    let mut emitted = vec![false; n];
    let mut out: Vec<Server> = Vec::with_capacity(n);
    let mut aliases: HashMap<String, String> = HashMap::new();
    for i in 0..n {
        let root = find(&mut parent, i);
        if emitted[root] {
            continue;
        }
        emitted[root] = true;
        let members: Vec<usize> = (0..n).filter(|j| find(&mut parent, *j) == root).collect();
        let keeper = members
            .iter()
            .copied()
            .find(|j| cfg.servers[*j].id == cfg.current_server)
            .unwrap_or(members[0]);
        let mut merged = cfg.servers[keeper].clone();
        let canonical_id = merged.id.clone();
        for &member_idx in &members {
            if member_idx == keeper {
                continue;
            }
            changed = true;
            let member = &cfg.servers[member_idx];
            merge_server_into(&mut merged, member);
            if member.id != canonical_id {
                if let Some(secret) = secrets.remove(&member.id) {
                    merge_secret(secrets.entry(canonical_id.clone()).or_default(), &secret);
                }
                aliases.insert(member.id.clone(), canonical_id.clone());
            }
        }
        out.push(merged);
    }
    if out.len() != original_len {
        changed = true;
    }

    let mut seen_ids: HashSet<String> = HashSet::new();
    for server in &mut out {
        if seen_ids.insert(server.id.clone()) {
            continue;
        }
        let old_id = server.id.clone();
        let base = format!("{}-", old_id);
        let mut n = 2usize;
        let new_id = loop {
            let candidate = format!("{}{}", base, n);
            if seen_ids.insert(candidate.clone()) {
                break candidate;
            }
            n += 1;
        };
        server.id = new_id;
        changed = true;
    }

    if !cfg.current_server.is_empty() {
        if let Some(canonical) = aliases.get(&cfg.current_server).cloned() {
            cfg.current_server = canonical;
            changed = true;
        } else if !out.iter().any(|s| s.id == cfg.current_server) {
            cfg.current_server = out
                .first()
                .map(|s| s.id.clone())
                .unwrap_or_default();
            changed = true;
        }
    }
    cfg.servers = out;
    changed
}

/// Switch the active server without ever mutating the server list. Existing
/// duplicate config entries are normalized first so stale ids still resolve.
pub fn activate_server(
    cfg: &mut Config,
    secrets: &mut HashMap<String, Secret>,
    id: &str,
) -> Option<Server> {
    let requested = cfg.servers.iter().find(|s| s.id == id).cloned()?;
    normalize_servers(cfg, secrets);
    let server = cfg
        .servers
        .iter()
        .find(|s| server_matches(s, &requested) || s.id == id)
        .cloned()?;
    cfg.current_server = server.id.clone();
    Some(server)
}

fn normalize_input_url(raw: &str) -> String {
    let url = raw.trim();
    if url.starts_with("http://") || url.starts_with("https://") {
        url.to_string()
    } else {
        format!("http://{}", url)
    }
}

/// Add a server, or update and select the existing entry when the same
/// endpoint/username already exists. This keeps repeated Connect clicks,
/// welcome-screen saves and duplicate submissions idempotent.
pub fn add_or_update_server(
    cfg: &mut Config,
    secrets: &mut HashMap<String, Secret>,
    url: &str,
    user: &str,
    pass: &str,
    friendly: &str,
    new_id: impl FnOnce() -> String,
) -> Server {
    normalize_servers(cfg, secrets);
    let url = normalize_input_url(url);
    let user = user.trim().to_string();
    let friendly = friendly.trim().to_string();
    let existing = {
        let probe = Server {
            url: url.clone(),
            username: user.clone(),
            ..Default::default()
        };
        cfg.servers.iter().position(|s| server_matches(s, &probe))
    };
    if let Some(idx) = existing {
        let id = cfg.servers[idx].id.clone();
        cfg.servers[idx].url = url;
        cfg.servers[idx].username = user;
        if !friendly.is_empty() {
            cfg.servers[idx].friendly_name = friendly;
        }
        if !pass.is_empty() {
            secrets.entry(id.clone()).or_default().password = pass.to_string();
        }
        cfg.current_server = id;
        return cfg.servers[idx].clone();
    }

    let mut used_ids: HashSet<String> = cfg.servers.iter().map(|s| s.id.clone()).collect();
    let mut id = new_id();
    if id.trim().is_empty() {
        id = fresh_server_id("server", &mut used_ids);
    } else if !used_ids.insert(id.clone()) {
        let base = format!("{}-", id);
        let mut n = 2usize;
        id = loop {
            let candidate = format!("{}{}", base, n);
            if used_ids.insert(candidate.clone()) {
                break candidate;
            }
            n += 1;
        };
    }
    let srv = Server {
        id: id.clone(),
        url,
        local_url: String::new(),
        username: user,
        friendly_name: friendly,
        password: String::new(),
        api_key: String::new(),
        headers: HashMap::new(),
    };
    cfg.servers.push(srv.clone());
    cfg.current_server = id.clone();
    secrets.insert(
        id,
        Secret {
            password: pass.to_string(),
            ..Default::default()
        },
    );
    srv
}

/// Edit a saved server in place. If the edited endpoint now matches another
/// entry, the duplicates are merged instead of leaving two rows behind.
pub fn update_saved_server(
    cfg: &mut Config,
    secrets: &mut HashMap<String, Secret>,
    id: &str,
    friendly: &str,
    url: &str,
    user: &str,
    pass: Option<&str>,
) -> Result<(), String> {
    let url = url.trim();
    let user = user.trim();
    if url.is_empty() || user.is_empty() {
        return Err(crate::i18n::t("Server URL and username are required.").into());
    }
    normalize_servers(cfg, secrets);
    let Some(idx) = cfg.servers.iter().position(|s| s.id == id) else {
        return Err(crate::i18n::t("Server not found.").into());
    };
    cfg.servers[idx].friendly_name = friendly.trim().to_string();
    cfg.servers[idx].url = normalize_input_url(url);
    cfg.servers[idx].username = user.to_string();
    if let Some(password) = pass {
        secrets.entry(id.to_string()).or_default().password = password.to_string();
    }
    normalize_servers(cfg, secrets);
    Ok(())
}

pub fn load_config(paths: &Paths) -> Config {
    let Ok(raw) = fs::read(&paths.config_file) else {
        return Config::default();
    };
    let Ok(mut value) = serde_json::from_slice::<serde_json::Value>(&raw) else {
        return Config::default();
    };
    if let Some(obj) = value.as_object_mut() {
        // Go's zero config can encode a nil server slice as `null`.
        if obj.get("servers").is_some_and(|v| v.is_null()) {
            obj.insert("servers".into(), serde_json::Value::Array(Vec::new()));
        }
    }
    let mut cfg = serde_json::from_value::<Config>(value).unwrap_or_default();
    let mut secrets = load_secrets(paths);
    if normalize_servers(&mut cfg, &mut secrets) {
        let _ = save_config(paths, &cfg);
        let _ = save_secrets(paths, &secrets);
    }
    let (stream_q, stream_br) = normalize_stream_quality(&cfg.stream_quality);
    cfg.stream_quality = stream_q.to_string();
    cfg.max_bitrate = stream_br;
    cfg.download_quality = normalize_download_quality(&cfg.download_quality).to_string();
    cfg.pitch_algorithm = PitchAlgorithm::from_setting(&cfg.pitch_algorithm).as_setting().to_string();
    cfg.language = crate::i18n::normalize_language_setting(&cfg.language).to_string();
    if !cfg.zoom_factor.is_finite() {
        cfg.zoom_factor = 1.0;
    }
    cfg.zoom_factor = cfg.zoom_factor.clamp(0.2, 5.0);
    cfg.window_mode = crate::window_geometry::normalize_window_mode(&cfg.window_mode).to_string();
    let geometry = crate::window_geometry::clamp_geometry(
        crate::window_geometry::WindowGeometry::from_config(&cfg),
        &[],
    );
    geometry.apply_to_config(&mut cfg);
    cfg
}

pub fn save_config(paths: &Paths, cfg: &Config) -> Result<(), String> {
    let data = serde_json::to_vec_pretty(cfg)
        .map_err(|e| format!("encode config: {}", e))?;
    atomic_write(&paths.config_file, &data)
}

pub fn load_secrets(paths: &Paths) -> HashMap<String, Secret> {
    let Ok(raw) = fs::read(&paths.secrets_file) else {
        return HashMap::new();
    };
    serde_json::from_slice::<HashMap<String, Secret>>(&raw).unwrap_or_default()
}

pub fn save_secrets(paths: &Paths, secrets: &HashMap<String, Secret>) -> Result<(), String> {
    let data = serde_json::to_vec_pretty(secrets)
        .map_err(|e| format!("encode secrets: {}", e))?;
    atomic_write(&paths.secrets_file, &data)
}

pub fn apply_secret(server: &mut Server, sec: &Secret) {
    server.password = sec.password.clone();
    server.api_key = sec.api_key.clone();
    server.headers = sec.headers.clone();
}

fn temp_path_for(path: &Path) -> PathBuf {
    static CTR: AtomicU64 = AtomicU64::new(0);
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let n = CTR.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    parent.join(format!(".tmp-aurora-{}-{}-{}.json", pid, n, nanos))
}

fn atomic_write(path: &Path, data: &[u8]) -> Result<(), String> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)
        .map_err(|e| format!("create dir {}: {}", parent.display(), e))?;

    let tmp = temp_path_for(path);
    let write_result = (|| -> std::io::Result<()> {
        let mut file = fs::File::create(&tmp)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = file.set_permissions(fs::Permissions::from_mode(0o600));
        }
        file.write_all(data)?;
        let _ = file.sync_all();
        file.flush()?;
        Ok(())
    })();

    if write_result.is_ok() {
        let renamed = match fs::rename(&tmp, path) {
            Ok(()) => true,
            Err(_) => {
                let _ = fs::remove_file(path);
                fs::rename(&tmp, path).is_ok()
            }
        };
        if renamed {
            return Ok(());
        }
    }
    let _ = fs::remove_file(&tmp);

    // Fallback to a direct write if temp+rename was unavailable.
    fs::write(path, data).map_err(|e| format!("write {}: {}", path.display(), e))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    #[test]
    fn load_config_normalizes_language() {
        static CTR: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "aurora-config-test-{}-{}",
            std::process::id(),
            CTR.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        let paths = Paths {
            config_dir: dir.clone(),
            data_dir: dir.clone(),
            cache_dir: dir.clone(),
            downloads_dir: dir.clone(),
            lyrics_dir: dir.clone(),
            cover_dir: dir.clone(),
            config_file: dir.join("config.json"),
            secrets_file: dir.join("secrets.json"),
        };
        for (raw, expected) in [
            ("russian", "ru"),
            ("English", "en"),
            ("auto", "system"),
            ("", "system"),
            ("fr", "system"),
        ] {
            fs::write(&paths.config_file, format!("{{\"language\":\"{raw}\"}}")).unwrap();
            assert_eq!(load_config(&paths).language, expected, "{raw:?}");
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_config_normalizes_window_geometry_and_mode() {
        static CTR: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "aurora-window-config-test-{}-{}",
            std::process::id(),
            CTR.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        let paths = Paths {
            config_dir: dir.clone(),
            data_dir: dir.clone(),
            cache_dir: dir.clone(),
            downloads_dir: dir.clone(),
            lyrics_dir: dir.clone(),
            cover_dir: dir.clone(),
            config_file: dir.join("config.json"),
            secrets_file: dir.join("secrets.json"),
        };
        fs::write(
            &paths.config_file,
            r#"{"window_width":-5,"window_height":999999,"window_mode":"Minimized","window_x":120,"window_y":80}"#,
        )
        .unwrap();
        let cfg = load_config(&paths);
        assert_eq!(cfg.window_mode, "windowed");
        assert_eq!(cfg.window_width, crate::window_geometry::DEFAULT_WINDOW_WIDTH);
        assert_eq!(cfg.window_height, crate::window_geometry::MAX_WINDOW_DIMENSION);
        assert_eq!(cfg.window_x, Some(120));
        assert_eq!(cfg.window_y, Some(80));

        fs::write(&paths.config_file, r#"{"window_width":1200,"window_height":800}"#).unwrap();
        let cfg = load_config(&paths);
        assert_eq!(cfg.window_x, None);
        assert_eq!(cfg.window_y, None);
        assert_eq!(cfg.window_width, 1200);
        assert_eq!(cfg.window_height, 800);
        let _ = fs::remove_dir_all(&dir);
    }

    fn temp_paths(name: &str) -> Paths {
        static CTR: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "aurora-{}-{}-{}",
            name,
            std::process::id(),
            CTR.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        Paths {
            config_dir: dir.clone(),
            data_dir: dir.clone(),
            cache_dir: dir.clone(),
            downloads_dir: dir.clone(),
            lyrics_dir: dir.clone(),
            cover_dir: dir.clone(),
            config_file: dir.join("config.json"),
            secrets_file: dir.join("secrets.json"),
        }
    }

    fn test_server(id: &str, url: &str, user: &str, friendly: &str) -> Server {
        Server {
            id: id.into(),
            url: url.into(),
            local_url: String::new(),
            username: user.into(),
            friendly_name: friendly.into(),
            password: String::new(),
            api_key: String::new(),
            headers: HashMap::new(),
        }
    }

    #[test]
    fn load_config_dedupes_servers_and_migrates_secrets() {
        let paths = temp_paths("dedupe-load");
        let mut cfg = Config::default();
        cfg.current_server = "b".into();
        cfg.servers = vec![
            test_server("a", "https://music.example.com/", "alice", "Server"),
            test_server("b", "https://music.example.com", "alice", "Home"),
            test_server("c", "https://other.example.com", "bob", "Other"),
        ];
        let mut secrets = HashMap::new();
        secrets.insert("a".into(), Secret {
            password: "old-pass-a".into(),
            api_key: "key-a".into(),
            headers: [("X-Dup".into(), "1".into())].into_iter().collect(),
            ..Default::default()
        });
        secrets.insert("b".into(), Secret {
            password: String::new(),
            api_key: "key-b".into(),
            headers: [("X-Keep".into(), "2".into())].into_iter().collect(),
            ..Default::default()
        });
        secrets.insert("c".into(), Secret {
            password: "bob-pass".into(),
            ..Default::default()
        });
        save_config(&paths, &cfg).unwrap();
        save_secrets(&paths, &secrets).unwrap();

        let cfg = load_config(&paths);
        assert_eq!(cfg.servers.len(), 2);
        assert_eq!(cfg.current_server, "b");
        assert_eq!(cfg.servers[0].id, "b");
        assert_eq!(cfg.servers[0].friendly_name, "Home");
        assert!(cfg.servers.iter().any(|s| s.id == "c" && s.friendly_name == "Other"));
        assert!(!cfg.servers.iter().any(|s| s.id == "a"));

        let secrets = load_secrets(&paths);
        assert!(!secrets.contains_key("a"));
        let merged = secrets.get("b").expect("canonical secret");
        assert_eq!(merged.password, "old-pass-a");
        assert_eq!(merged.api_key, "key-b");
        assert_eq!(merged.headers.get("X-Dup").map(String::as_str), Some("1"));
        assert_eq!(merged.headers.get("X-Keep").map(String::as_str), Some("2"));
        assert_eq!(secrets.get("c").unwrap().password, "bob-pass");

        // Reloading the normalized files is stable.
        let cfg = load_config(&paths);
        assert_eq!(cfg.servers.len(), 2);
        assert_eq!(cfg.current_server, "b");
        let _ = fs::remove_dir_all(&paths.config_dir);
    }

    #[test]
    fn use_server_switch_is_idempotent_and_preserves_entries() {
        let mut cfg = Config::default();
        cfg.current_server = "a".into();
        let a = test_server("a", "https://one.example.com", "alice", "One");
        let mut a_dup = test_server("a-dup", "https://one.example.com/", "alice", "");
        a_dup.friendly_name = "One copy".into();
        cfg.servers = vec![
            test_server("a", "https://one.example.com", "alice", "One"),
            test_server("b", "https://two.example.com", "bob", "Two"),
            a_dup,
        ];
        let mut secrets = HashMap::new();
        secrets.insert("a".into(), Secret { password: "pw-a".into(), ..Default::default() });
        secrets.insert("a-dup".into(), Secret { api_key: "key-a".into(), ..Default::default() });
        secrets.insert("b".into(), Secret { password: "pw-b".into(), ..Default::default() });

        let selected = activate_server(&mut cfg, &mut secrets, "b").expect("b exists");
        assert_eq!(selected.id, "b");
        assert_eq!(cfg.current_server, "b");
        assert_eq!(cfg.servers.len(), 2);
        assert_eq!(cfg.servers.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), vec!["a", "b"]);
        assert_eq!(secrets.get("a").unwrap().password, "pw-a");
        assert_eq!(secrets.get("a").unwrap().api_key, "key-a");
        assert!(!secrets.contains_key("a-dup"));

        let before_b = cfg.servers.iter().find(|s| s.id == "b").cloned().unwrap();
        let selected = activate_server(&mut cfg, &mut secrets, "b").expect("b exists");
        assert_eq!(selected.id, "b");
        assert_eq!(cfg.current_server, "b");
        assert_eq!(cfg.servers.len(), 2);
        assert_eq!(cfg.servers.iter().find(|s| s.id == "b").unwrap().friendly_name, before_b.friendly_name);
        assert_eq!(secrets.get("b").unwrap().password, "pw-b");

        let selected = activate_server(&mut cfg, &mut secrets, "a").expect("a exists");
        assert_eq!(selected.id, "a");
        assert_eq!(cfg.current_server, "a");
        assert_eq!(cfg.servers.len(), 2);
        assert_eq!(secrets.get("a").unwrap().password, "pw-a");

        assert!(activate_server(&mut cfg, &mut secrets, "missing").is_none());
        assert_eq!(cfg.current_server, "a");
        assert_eq!(cfg.servers.len(), 2);
    }

    #[test]
    fn duplicate_ids_with_different_endpoints_are_rekeyed() {
        let mut cfg = Config::default();
        cfg.current_server = "dup".into();
        cfg.servers = vec![
            test_server("dup", "https://one.example.com", "alice", "One"),
            test_server("dup", "https://two.example.com", "bob", "Two"),
        ];
        let mut secrets = HashMap::new();
        secrets.insert("dup".into(), Secret { password: "pw".into(), ..Default::default() });
        assert!(normalize_servers(&mut cfg, &mut secrets));
        assert_eq!(cfg.servers.len(), 2);
        assert_ne!(cfg.servers[0].id, cfg.servers[1].id);
        assert_eq!(cfg.current_server, "dup");
        assert!(cfg.servers.iter().any(|s| s.id == "dup" && s.friendly_name == "One"));
        assert!(cfg.servers.iter().any(|s| s.friendly_name == "Two"));
    }

    #[test]
    fn add_reuses_endpoint_and_edit_updates_in_place() {
        let mut cfg = Config::default();
        let mut secrets = HashMap::new();

        let first = add_or_update_server(
            &mut cfg,
            &mut secrets,
            "music.example.com",
            "alice",
            "pw1",
            "Home",
            || "id-1".into(),
        );
        assert_eq!(first.id, "id-1");
        assert_eq!(first.url, "http://music.example.com");
        assert_eq!(cfg.servers.len(), 1);
        assert_eq!(cfg.current_server, "id-1");
        assert_eq!(secrets.get("id-1").unwrap().password, "pw1");

        let again = add_or_update_server(
            &mut cfg,
            &mut secrets,
            "music.example.com/",
            "alice",
            "pw2",
            "Home Renamed",
            || panic!("existing endpoint must not allocate a new id"),
        );
        assert_eq!(again.id, "id-1");
        assert_eq!(cfg.servers.len(), 1);
        assert_eq!(cfg.servers[0].friendly_name, "Home Renamed");
        assert_eq!(secrets.get("id-1").unwrap().password, "pw2");

        let mut cfg = Config::default();
        let mut secrets = HashMap::new();
        let first = add_or_update_server(
            &mut cfg,
            &mut secrets,
            "music.example.com",
            "alice",
            "pw1",
            "Home",
            || "id-1".into(),
        );
        assert_eq!(first.id, "id-1");
        let second = add_or_update_server(
            &mut cfg,
            &mut secrets,
            "music.example.com",
            "bob",
            "bobpw",
            "Second",
            || "id-2".into(),
        );
        assert_eq!(second.id, "id-2");
        assert_eq!(cfg.servers.len(), 2);

        update_saved_server(
            &mut cfg,
            &mut secrets,
            "id-2",
            "Edited",
            "other.example.com",
            "bob",
            Some("bobpw2"),
        )
        .unwrap();
        assert_eq!(cfg.servers.len(), 2);
        assert_eq!(cfg.servers.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), vec!["id-1", "id-2"]);
        let edited = cfg.servers.iter().find(|s| s.id == "id-2").unwrap();
        assert_eq!(edited.friendly_name, "Edited");
        assert_eq!(edited.url, "http://other.example.com");
        assert_eq!(secrets.get("id-2").unwrap().password, "bobpw2");

        // Editing a server onto another saved endpoint merges instead of duplicating.
        // The active edited entry survives, keeping its name and credentials.
        update_saved_server(
            &mut cfg,
            &mut secrets,
            "id-2",
            "Edited",
            "music.example.com",
            "alice",
            None,
        )
        .unwrap();
        assert_eq!(cfg.servers.len(), 1);
        assert_eq!(cfg.servers[0].id, "id-2");
        assert_eq!(cfg.current_server, "id-2");
        assert_eq!(cfg.servers[0].friendly_name, "Edited");
        assert_eq!(secrets.get("id-2").unwrap().password, "bobpw2");
        assert!(!secrets.contains_key("id-1"));
    }
}
