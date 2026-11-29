//! MCP tool catalog definitions and JSON schemas.

use serde_json::{json, Value};

use crate::graph::copy::{DEFAULT_COPY_WAIT_SECONDS, MAX_COPY_WAIT_SECONDS};

pub fn tool_definitions() -> Vec<Value> {
    let update_block = json!({
        "name": "update_block",
        "description": "Replace a block with Markdown, edit a block text substring, or update page title/body. Call get_page(fields: [\"blocks\"]) for current Graph element_ids without pulling full raw_xhtml.",
        "inputSchema": {
            "type": "object",
            "required": ["page"],
            "properties": {
                "page": { "type": "string", "description": "Page ID, page_key, or exact title from list_pages" },
                "section": { "type": "string", "description": "Optional section name, Notebook/Section path, ID, or scoped key to narrow title lookup" },
                "block_id": { "type": "string", "description": "Graph element_id from get_page(fields: [\"blocks\"]) (e.g. `p:{...}`)" },
                "title": { "type": "string", "description": "New page title when renaming the page" },
                "markdown": { "type": "string", "description": "Replacement Markdown for block_id or full page body" },
                "replace_text": { "type": "string", "description": "Exact text to replace in block_id; provide with_text and omit markdown" },
                "with_text": { "type": "string", "description": "New text for replace_text" },
                "expected_content": { "type": "string", "description": "Baseline block/page content from prior read; aborts with conflict if remote changed" },
                "force": { "type": "boolean", "description": "Override conflict check when true" },
                "compact": { "type": "boolean", "default": true, "description": "Default true. Set false to include the full page object in the response." }
            }
        }
    });
    let mut update_page = update_block.clone();
    update_page["name"] = json!("update_page");
    update_page["description"] = json!("Alias for update_block. Update a page title/body, replace a block, or edit block text; use get_page(fields: [\"blocks\"]) for current element_ids without pulling full raw_xhtml.");
    vec![
        json!({
            "name": "whoami",
            "description": "Return the currently signed-in Microsoft 365 user profile and the active auth mode.",
            "inputSchema": { "type": "object", "properties": {} }
        }),
        json!({
            "name": "list_notebooks",
            "description": "List accessible Microsoft OneNote notebooks (personal + optional Teams/Group shared notebooks). Calls Microsoft Graph unless offline:true (a recent cached answer is reused only when ONENOTE_CLI_CACHE_SECS is set). include_teams adds one Graph request per joined Team, up to ONENOTE_MAX_TEAMS (default 100), and can take several seconds.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "include_teams": { "type": "boolean", "description": "Include Microsoft Teams/Group shared notebooks (one extra Graph request per joined Team)" },
                    "limit": { "type": "integer", "default": 50, "minimum": 1, "maximum": 1000, "description": "Maximum notebooks to return per page (1-1000, default 50)" },
                    "cursor": { "type": "string", "description": "next_cursor from the previous response" },
                    "refresh": { "type": "boolean", "description": "Ignore any cached answer and refetch from Microsoft Graph. Costs extra Graph requests; use only when results look stale." },
                    "offline": { "type": "boolean", "description": "Read the local SQLite cache only: no network, may be stale." }
                }
            }
        }),
        json!({
            "name": "list_sections",
            "description": "List OneNote sections across all notebooks or within a specific notebook. Calls Microsoft Graph unless offline:true. Without notebook it first lists every notebook, including Teams notebooks, then each notebook's sections: many requests on large accounts, so pass notebook when you can.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "notebook": { "type": "string", "description": "Optional notebook key, ID, or display name" },
                    "limit": { "type": "integer", "default": 50, "minimum": 1, "maximum": 1000, "description": "Maximum sections to return per page (1-1000, default 50)" },
                    "cursor": { "type": "string", "description": "next_cursor from the previous response" },
                    "refresh": { "type": "boolean", "description": "Ignore any cached answer and refetch from Microsoft Graph. Costs extra Graph requests; use only when results look stale." },
                    "offline": { "type": "boolean", "description": "Read the local SQLite cache only: no network, may be stale." }
                }
            }
        }),
        json!({
            "name": "list_pages",
            "description": "List OneNote pages inside a section (supports `Notebook/Section`, section name, or ID). Calls Microsoft Graph unless offline:true; the request size grows with cursor + limit.",
            "inputSchema": {
                "type": "object",
                "required": ["section"],
                "properties": {
                    "section": { "type": "string", "description": "Notebook/Section path, section name, ID, or scoped key from list_sections" },
                    "limit": { "type": "integer", "default": 50, "minimum": 1, "maximum": 1000, "description": "Maximum pages to return per page (1-1000, default 50)" },
                    "cursor": { "type": "string", "description": "next_cursor from the previous response" },
                    "refresh": { "type": "boolean", "description": "Ignore any cached answer and refetch from Microsoft Graph. Costs extra Graph requests; use only when results look stale." },
                    "offline": { "type": "boolean", "description": "Read the local SQLite cache only: no network, may be stale." }
                }
            }
        }),
        json!({
            "name": "get_page",
            "description": "Read a OneNote page. Returns compact Markdown by default; pass fields (e.g. [\"blocks\",\"resources\"]) to fetch specific fields without full raw_xhtml, or compact:false for everything. Fetches from Microsoft Graph unless offline:true; compact:false can be large.",
            "inputSchema": {
                "type": "object",
                "required": ["page"],
                "properties": {
                    "page": { "type": "string", "description": "Page key, ID, or title" },
                    "section": { "type": "string", "description": "Optional section name, Notebook/Section path, ID, or scoped key to narrow title lookup" },
                    "offline": { "type": "boolean", "description": "Return the cached copy of the page without contacting Microsoft Graph." },
                    "compact": { "type": "boolean", "default": true, "description": "Default true. Set false for blocks[].element_id, raw_xhtml and resources." },
                    "fields": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional list of specific page fields to return (e.g. blocks, resources, body_markdown, body_plain, raw_xhtml, primary_div_id, web_url, created_at, content_url, summary). Always includes id, page_key, and title; unknown names are returned in missing_fields."
                    }
                }
            }
        }),
        json!({
            "name": "create_notebook",
            "description": "Create a new OneNote notebook under /me by default, or in a Microsoft 365 Group or SharePoint site when group_id or site_id is set.",
            "inputSchema": {
                "type": "object",
                "required": ["name"],
                "properties": {
                    "name": { "type": "string", "description": "Display name for the new notebook" },
                    "group_id": { "type": "string", "description": "Optional Microsoft 365 Group/Team ID for a shared notebook (exclusive with site_id)" },
                    "site_id": { "type": "string", "description": "Optional SharePoint site ID for a site notebook (exclusive with group_id)" }
                }
            }
        }),
        json!({
            "name": "rename_notebook",
            "description": "Rename an existing OneDrive or SharePoint OneNote package by explicit storage IDs. Supply a token with file write permission. The returned ID is the drive item's ID.",
            "inputSchema": {
                "type": "object",
                "required": ["drive_id", "item_id", "name"],
                "properties": {
                    "drive_id": { "type": "string", "description": "OneDrive or SharePoint drive ID hosting the notebook" },
                    "item_id": { "type": "string", "description": "DriveItem ID with package.type oneNote" },
                    "name": { "type": "string", "description": "New display name for the notebook" }
                }
            }
        }),
        json!({
            "name": "create_section",
            "description": "Create a new OneNote section inside an existing notebook (pass a notebook ID, key, or display name from list_notebooks).",
            "inputSchema": {
                "type": "object",
                "required": ["notebook", "name"],
                "properties": {
                    "notebook": { "type": "string", "description": "Target notebook ID, key, or display name from list_notebooks" },
                    "name": { "type": "string", "description": "Display name for the new section" }
                }
            }
        }),
        json!({
            "name": "rename_section",
            "description": "Rename an existing section under /me/onenote and verify its ID and parent after the write.",
            "inputSchema": {
                "type": "object",
                "required": ["section", "name"],
                "properties": {
                    "section": { "type": "string", "description": "Section ID or me|ID from list_sections" },
                    "name": { "type": "string", "description": "New section display name" }
                }
            }
        }),
        #[cfg(windows)]
        json!({
            "name": "desktop_set_page_level",
            "description": "Set the indentation of an existing page in OneNote for Windows using its full desktop ID. The notebook must be open in the desktop app.",
            "inputSchema": {
                "type": "object",
                "required": ["page_id", "level"],
                "properties": {
                    "page_id": { "type": "string", "description": "Full Page ID from desktop GetHierarchy" },
                    "level": { "type": "integer", "minimum": 0, "maximum": 2, "description": "Target subpage indentation level (0=top-level, 1=subpage, 2=sub-subpage)" }
                }
            }
        }),
        #[cfg(windows)]
        json!({
            "name": "desktop_rename_section",
            "description": "Rename an existing section in OneNote for Windows using its full desktop ID. The notebook must be open in the desktop app.",
            "inputSchema": {
                "type": "object",
                "required": ["section_id", "name"],
                "properties": {
                    "section_id": { "type": "string", "description": "Full Section ID from desktop GetHierarchy" },
                    "name": { "type": "string", "description": "New display name for the section" }
                }
            }
        }),
        json!({
            "name": "create_page",
            "description": "Create a new OneNote page from Markdown and optional local images inside a target section (from list_sections).",
            "inputSchema": {
                "type": "object",
                "required": ["section", "title"],
                "properties": {
                    "section": { "type": "string", "description": "Target Notebook/Section path, section name, ID, or key from list_sections" },
                    "title": { "type": "string", "description": "Display title for the new page" },
                    "markdown": { "type": "string", "description": "Optional Markdown body content for the new page" },
                    "image_paths": { "type": "array", "items": { "type": "string" }, "description": "Optional local file paths of images to embed inline" },
                    "level": { "type": "integer", "minimum": 0, "maximum": 0, "description": "Top-level page (0 or omitted)" }
                }
            }
        }),
        json!({
            "name": "copy_page",
            "description": "Copy a page via Microsoft Graph and verify its new ID and section. The original page and its links stay in place. The copy runs asynchronously on the server and wait_seconds polls it. To check a pending or interrupted copy, pass its operation_url with the original page and section.",
            "inputSchema": {
                "type": "object",
                "required": ["page", "section"],
                "properties": {
                    "page": { "type": "string", "description": "Source page ID or scoped page key" },
                    "section": { "type": "string", "description": "Destination section ID or scoped section key" },
                    "operation_url": { "type": "string", "description": "Existing Graph operation URL to poll instead of submitting a new copy" },
                    "wait_seconds": { "type": "integer", "minimum": 0, "maximum": MAX_COPY_WAIT_SECONDS, "default": DEFAULT_COPY_WAIT_SECONDS, "description": "Seconds to poll; the call blocks for up to this long. 0 returns the operation handle immediately" }
                }
            }
        }),
        json!({
            "name": "append_page",
            "description": "Append Markdown and optional local images to the bottom of an existing page (target by page ID, page_key, or title from list_pages) without overwriting existing content.",
            "inputSchema": {
                "type": "object",
                "required": ["page", "markdown"],
                "properties": {
                    "page": { "type": "string", "description": "Page ID, page_key, or exact title from list_pages" },
                    "section": { "type": "string", "description": "Optional section name, Notebook/Section path, ID, or scoped key to narrow title lookup" },
                    "markdown": { "type": "string", "description": "Markdown content appended to the bottom of the page" },
                    "image_paths": { "type": "array", "items": { "type": "string" }, "description": "Optional local file paths of images to append inline" },
                    "compact": { "type": "boolean", "default": true, "description": "Default true. Set false to include the full page object in the response." }
                }
            }
        }),
        update_block,
        update_page,
        json!({
            "name": "toggle_todo",
            "description": "Set or toggle a OneNote checkbox by block_id or zero-based todo_index from get_page(fields: [\"blocks\"]).",
            "inputSchema": {
                "type": "object",
                "required": ["page"],
                "properties": {
                    "page": { "type": "string", "description": "Page ID, page_key, or exact title from list_pages" },
                    "section": { "type": "string", "description": "Optional section name, Notebook/Section path, ID, or scoped key to narrow title lookup" },
                    "block_id": { "type": "string", "description": "Graph element_id of the to-do block from get_page" },
                    "todo_index": { "type": "integer", "minimum": 0, "description": "Zero-based index of the to-do item from get_page" },
                    "completed": { "type": "boolean", "description": "Set this state; omit to toggle" },
                    "expected_content": { "type": "string", "description": "Baseline to-do block content from prior read; aborts with conflict if remote changed" },
                    "force": { "type": "boolean", "description": "Override conflict check when true" },
                    "compact": { "type": "boolean", "default": true, "description": "Default true. Set false to include the full page object in the response." }
                }
            }
        }),
        json!({
            "name": "delete_page",
            "description": "Permanently delete a page in OneNote. Irreversible; requires confirm: true to prevent accidental deletion.",
            "inputSchema": {
                "type": "object",
                "required": ["page", "confirm"],
                "properties": {
                    "page": { "type": "string", "description": "Page ID, page_key, or exact title from list_pages" },
                    "section": { "type": "string", "description": "Optional section name, Notebook/Section path, ID, or scoped key to narrow title lookup" },
                    "confirm": { "type": "boolean", "description": "Must be true to permanently delete the page" }
                }
            }
        }),
        json!({
            "name": "search_pages",
            "description": "Search cached OneNote pages via local SQLite FTS5 (`onenote_fts`); no network by default. refresh:true first runs a full account sync (many Graph requests, slow on large accounts), so avoid it in loops.",
            "inputSchema": {
                "type": "object",
                "required": ["query"],
                "properties": {
                    "query": { "type": "string", "description": "Full-text search query using local SQLite FTS5 syntax" },
                    "section": { "type": "string", "description": "Optional section name or Notebook/Section path to filter results" },
                    "refresh": { "type": "boolean", "description": "Run a full account sync before searching. Expensive: many Graph requests." },
                    "limit": { "type": "integer", "default": 30, "minimum": 1, "maximum": 1000, "description": "Maximum search hits to return per page (1-1000, default 30)" },
                    "cursor": { "type": "string", "description": "next_cursor from the previous response" }
                }
            }
        }),
        json!({
            "name": "download_resource",
            "description": "Download an embedded image or file attachment from a OneNote page and return `{ ok, path, file_name, mime_type, size_bytes, is_image }`. Downloads the full binary to disk.",
            "inputSchema": {
                "type": "object",
                "required": ["page"],
                "properties": {
                    "page": { "type": "string", "description": "Page ID, page_key, or exact title from list_pages" },
                    "index": { "type": "integer", "minimum": 0, "description": "Zero-based resource index from get_page(fields: [\"resources\"]) (default 0)" },
                    "out_dir": { "type": "string", "description": "Optional destination directory" }
                }
            }
        }),
    ]
}
