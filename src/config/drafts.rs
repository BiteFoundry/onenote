use std::{collections::HashMap, fs, path::Path};

use anyhow::Result;
use bitefoundry_auth::write_atomic_0600;
use serde::{Deserialize, Serialize};

use super::paths::drafts_path;

/// Structured draft entry for creating or editing a OneNote page or block.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NoteDraftEntry {
    pub title: String,
    pub body: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inline_images: Vec<crate::models::InlineImageUpload>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_content: Option<String>,
}

impl NoteDraftEntry {
    pub fn is_empty(&self) -> bool {
        self.title.trim().is_empty() && self.body.trim().is_empty() && self.inline_images.is_empty()
    }
}

/// Persistent draft store backed by `drafts.json` (`0600` permissions on Unix).
/// Supports structured `NoteDraftEntry` records alongside simple string entries.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DraftStore {
    pub notes: HashMap<String, NoteDraftEntry>,
    pub text: HashMap<String, String>,
}

impl DraftStore {
    pub fn load() -> Self {
        Self::load_from(&drafts_path()).unwrap_or_default()
    }

    pub fn load_from(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(path)?;
        if raw.trim().is_empty() {
            return Ok(Self::default());
        }
        if let Ok(store) = serde_json::from_str::<Self>(&raw) {
            if !store.notes.is_empty() || !store.text.is_empty() {
                return Ok(store);
            }
        }
        if let Ok(note_map) = serde_json::from_str::<HashMap<String, NoteDraftEntry>>(&raw) {
            return Ok(Self {
                notes: note_map,
                text: HashMap::new(),
            });
        }
        if let Ok(text_map) = serde_json::from_str::<HashMap<String, String>>(&raw) {
            return Ok(Self {
                notes: HashMap::new(),
                text: text_map,
            });
        }
        Ok(serde_json::from_str::<Self>(&raw)?)
    }

    pub fn save(&self) -> Result<()> {
        #[cfg(test)]
        if std::env::var_os("ONENOTE_CONFIG_DIR").is_none() {
            return Ok(());
        }
        self.save_to(&drafts_path())
    }

    pub fn save_to(&self, path: &Path) -> Result<()> {
        let bytes = serde_json::to_vec_pretty(self)?;
        write_atomic_0600(path, &bytes)
    }

    pub fn get_note(&self, key: &str) -> Option<&NoteDraftEntry> {
        self.notes.get(key)
    }

    pub fn set_note(&mut self, key: impl Into<String>, draft: NoteDraftEntry) {
        let key = key.into();
        if draft.is_empty() {
            self.notes.remove(&key);
        } else {
            self.notes.insert(key, draft);
        }
    }

    pub fn remove_note(&mut self, key: &str) -> Option<NoteDraftEntry> {
        self.notes.remove(key)
    }

    pub fn get_text(&self, key: &str) -> Option<&str> {
        self.text.get(key).map(String::as_str)
    }

    pub fn set_text(&mut self, key: impl Into<String>, value: impl Into<String>) {
        let key = key.into();
        let value = value.into();
        if value.trim().is_empty() {
            self.text.remove(&key);
        } else {
            self.text.insert(key, value);
        }
    }
}

pub fn load_drafts_from(path: &Path) -> Result<HashMap<String, String>> {
    if !path.exists() {
        return Ok(HashMap::new());
    }
    let raw = fs::read_to_string(path)?;
    if raw.trim().is_empty() {
        return Ok(HashMap::new());
    }
    if let Ok(map) = serde_json::from_str::<HashMap<String, String>>(&raw) {
        return Ok(map);
    }
    Ok(DraftStore::load_from(path)?.text)
}

pub fn save_drafts_to(drafts: &HashMap<String, String>, path: &Path) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(drafts)?;
    write_atomic_0600(path, &bytes)
}
