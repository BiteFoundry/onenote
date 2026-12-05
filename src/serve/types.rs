//! Request query and body schemas for `onenote serve`.

use serde::Deserialize;

#[derive(Debug, Default, Deserialize)]
pub struct NotebooksQuery {
    #[serde(default)]
    pub include_teams: bool,
    #[serde(default)]
    pub refresh: bool,
    #[serde(default)]
    pub offline: bool,
}

#[derive(Debug, Deserialize)]
pub struct CreateNotebookBody {
    pub name: String,
    #[serde(default)]
    pub group_id: Option<String>,
    #[serde(default)]
    pub site_id: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct SectionsQuery {
    #[serde(default)]
    pub notebook: Option<String>,
    #[serde(default)]
    pub refresh: bool,
    #[serde(default)]
    pub offline: bool,
}

#[derive(Debug, Deserialize)]
pub struct CreateSectionBody {
    pub notebook: String,
    pub name: String,
}

#[derive(Debug, Deserialize)]
pub struct PagesQuery {
    pub section: String,
    #[serde(default = "default_page_limit")]
    pub limit: usize,
    /// `next_cursor` from the previous response (an offset into the section).
    #[serde(default)]
    pub cursor: Option<String>,
    #[serde(default)]
    pub refresh: bool,
    #[serde(default)]
    pub offline: bool,
}

fn default_page_limit() -> usize {
    50
}

#[derive(Debug, Default, Deserialize)]
pub struct GetPageQuery {
    #[serde(default)]
    pub section: Option<String>,
    #[serde(default)]
    pub offline: bool,
}

#[derive(Debug, Deserialize)]
pub struct CreatePageBody {
    pub section: String,
    pub title: String,
    #[serde(default)]
    pub markdown: String,
    #[serde(default)]
    pub image_paths: Vec<String>,
    #[serde(default)]
    pub level: Option<i32>,
}

#[derive(Debug, Default, Deserialize)]
pub struct DeletePageQuery {
    #[serde(default)]
    pub section: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct PatchPageBody {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub markdown: Option<String>,
    #[serde(default)]
    pub block_id: Option<String>,
    /// With `with_text` and `block_id`: replace this text inside the block, keeping its formatting.
    #[serde(default)]
    pub replace_text: Option<String>,
    #[serde(default)]
    pub with_text: Option<String>,
    #[serde(default, alias = "base_content")]
    pub expected_content: Option<String>,
    #[serde(default)]
    pub force: bool,
    #[serde(default)]
    pub section: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct AppendPageBody {
    #[serde(default)]
    pub markdown: String,
    #[serde(default)]
    pub image_paths: Option<Vec<String>>,
    #[serde(default)]
    pub images: Option<Vec<String>>,
    #[serde(default)]
    pub section: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct ToggleTodoBody {
    #[serde(default)]
    pub block_id: Option<String>,
    #[serde(default)]
    pub index: Option<usize>,
    #[serde(default)]
    pub completed: Option<bool>,
    #[serde(default, alias = "base_content")]
    pub expected_content: Option<String>,
    #[serde(default)]
    pub force: bool,
    #[serde(default)]
    pub section: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct DownloadResourceBody {
    #[serde(default)]
    pub index: Option<usize>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub out_dir: Option<String>,
    #[serde(default)]
    pub out: Option<String>,
    #[serde(default)]
    pub section: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct DownloadResourceByBody {
    #[serde(default)]
    pub page: String,
    #[serde(default)]
    pub section: Option<String>,
    #[serde(default)]
    pub index: Option<usize>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub out_dir: Option<String>,
    #[serde(default)]
    pub out: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct SearchQuery {
    pub q: String,
    #[serde(default)]
    pub section: Option<String>,
    #[serde(default)]
    pub refresh: bool,
    #[serde(default = "default_search_limit")]
    pub limit: usize,
}

fn default_search_limit() -> usize {
    30
}
