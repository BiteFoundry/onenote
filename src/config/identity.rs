use std::{
    fs,
    path::{Path, PathBuf},
};

use anyhow::Result;
use bitefoundry_auth::write_atomic_0600;
use serde::{Deserialize, Serialize};

use super::paths::data_dir;

const MAX_IDENTITY_MAP_ENTRIES: usize = 64;

#[derive(Debug, Serialize, Deserialize)]
struct IdentityMapRecord {
    version: u32,
    user_id: String,
    recorded_at: String,
}

pub fn identity_map_dir() -> PathBuf {
    data_dir().join("identity-map")
}

pub(super) fn token_fingerprint(access_token: &str) -> String {
    use sha2::{Digest, Sha256};
    crate::hex_encode(Sha256::digest(access_token.trim().as_bytes()))
}

pub fn lookup_identity(access_token: &str) -> Option<String> {
    lookup_identity_in(&identity_map_dir(), access_token)
}

pub fn record_identity(access_token: &str, user_id: &str) -> Result<()> {
    record_identity_in(&identity_map_dir(), access_token, user_id)
}

pub(super) fn lookup_identity_in(dir: &Path, access_token: &str) -> Option<String> {
    if access_token.trim().is_empty() {
        return None;
    }
    let path = dir.join(format!("{}.json", token_fingerprint(access_token)));
    let raw = fs::read_to_string(&path).ok()?;
    let rec: IdentityMapRecord = serde_json::from_str(&raw).ok()?;
    if rec.version != 1 {
        return None;
    }
    let uid = rec.user_id.trim();
    if uid.is_empty() {
        return None;
    }
    Some(uid.to_string())
}

fn prune_identity_map(dir: &Path, keep_path: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(bool, std::time::SystemTime, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        let Some(name) = p.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.starts_with('.') || !name.ends_with(".json") {
            continue;
        }
        let mtime = entry
            .metadata()
            .and_then(|m| m.modified())
            .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
        let is_current = p == keep_path;
        files.push((is_current, mtime, p));
    }
    if files.len() <= MAX_IDENTITY_MAP_ENTRIES {
        return;
    }
    files.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.cmp(&b.2))
    });
    let excess = files.len() - MAX_IDENTITY_MAP_ENTRIES;
    for (_, _, p) in files.into_iter().take(excess) {
        let _ = fs::remove_file(p);
    }
}

pub(super) fn record_identity_in(dir: &Path, access_token: &str, user_id: &str) -> Result<()> {
    let trimmed_uid = user_id.trim();
    if trimmed_uid.is_empty() {
        anyhow::bail!("Cannot record empty user_id for token identity");
    }
    let path = dir.join(format!("{}.json", token_fingerprint(access_token)));
    let record = IdentityMapRecord {
        version: 1,
        user_id: trimmed_uid.to_string(),
        recorded_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
    };
    let bytes = serde_json::to_vec_pretty(&record)?;
    let mut last_err = None;
    for attempt in 0..5 {
        match write_atomic_0600(&path, &bytes) {
            Ok(()) => {
                prune_identity_map(dir, &path);
                return Ok(());
            }
            Err(err) => {
                if lookup_identity_in(dir, access_token).as_deref() == Some(trimmed_uid) {
                    prune_identity_map(dir, &path);
                    return Ok(());
                }
                last_err = Some(err);
                if attempt < 4 {
                    std::thread::sleep(std::time::Duration::from_millis(2));
                }
            }
        }
    }
    if lookup_identity_in(dir, access_token).as_deref() == Some(trimmed_uid) {
        prune_identity_map(dir, &path);
        return Ok(());
    }
    Err(last_err.unwrap_or_else(|| {
        anyhow::anyhow!("Failed to record token identity map at {}", path.display())
    }))
}
