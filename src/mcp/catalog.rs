//! MCP tool catalog definitions and JSON schemas.

use serde_json::{json, Value};

use crate::graph::copy::{DEFAULT_COPY_WAIT_SECONDS, MAX_COPY_WAIT_SECONDS};

pub fn tool_definitions() -> Vec<Value> {
    let update_block = json!({
        "name": "update_block",
        "description": "Replace a block with Markdown, edit a text substring, or update page title/body via Microsoft Graph PATCH and refresh the local cache. Call get_page(fields: [\"blocks\"]) first for current Graph element_ids without pulling raw_xhtml. Pass expected_content for conflict checks. Returns { ok, page_key, title, last_modified_at, block_id? }.",
        "annotations": {
            "title": "Update Block or Page",
            "readOnlyHint": false,
            "destructiveHint": false,
            "idempotentHint": true,
            "openWorldHint": true
        },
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
            },
            "additionalProperties": false
        }
    });
    let mut update_page = update_block.clone();
    update_page["name"] = json!("update_page");
    update_page["description"] = json!("Alias for update_block. Update a page title/body, replace a block, or edit block text via Microsoft Graph PATCH and refresh the local cache. Call get_page(fields: [\"blocks\"]) first for current Graph element_ids without pulling raw_xhtml. Returns { ok, page_key, title, last_modified_at, block_id? }.");
    update_page["annotations"]["title"] = json!("Update Page");
    vec![
        json!({
            "name": "whoami",
            "description": "Fetch the currently signed-in Microsoft 365 user profile and active auth mode from Microsoft Graph. Call this first when verifying authentication or recording an opaque token identity before offline/search calls. Returns { ok, user, auth_mode }.",
            "annotations": {
                "title": "Get Signed-In User",
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": true
            },
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        }),
        json!({
            "name": "list_notebooks",
            "description": "List OneNote notebooks (personal + optional Teams/Group). Call first for notebook IDs for list_sections/create_section. Queries Graph unless offline:true (cached only when ONENOTE_CLI_CACHE_SECS is set); include_teams adds one Graph request per joined Team (up to ONENOTE_MAX_TEAMS, default 100). Returns { ok, notebooks, returned, has_more, next_cursor }.",
            "annotations": {
                "title": "List Notebooks",
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": true
            },
            "inputSchema": {
                "type": "object",
                "properties": {
                    "include_teams": { "type": "boolean", "description": "Include Microsoft Teams/Group shared notebooks (one extra Graph request per joined Team)" },
                    "limit": { "type": "integer", "default": 50, "minimum": 1, "maximum": 1000, "description": "Maximum notebooks to return per page (1-1000, default 50)" },
                    "cursor": { "type": "string", "description": "next_cursor from the previous response" },
                    "refresh": { "type": "boolean", "description": "Ignore any cached answer and refetch from Microsoft Graph. Costs extra Graph requests; use only when results look stale." },
                    "offline": { "type": "boolean", "description": "Read the local SQLite cache only: no network, may be stale." }
                },
                "additionalProperties": false
            }
        }),
        json!({
            "name": "list_sections",
            "description": "List OneNote sections in a notebook or across all notebooks. Call list_notebooks first and pass notebook to avoid scanning every personal and Teams notebook via Microsoft Graph (set offline:true for local SQLite cache only). Use returned section keys with list_pages or create_page. Returns { ok, notebook, sections, returned, has_more, next_cursor }.",
            "annotations": {
                "title": "List Sections",
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": true
            },
            "inputSchema": {
                "type": "object",
                "properties": {
                    "notebook": { "type": "string", "description": "Optional notebook key, ID, or display name" },
                    "limit": { "type": "integer", "default": 50, "minimum": 1, "maximum": 1000, "description": "Maximum sections to return per page (1-1000, default 50)" },
                    "cursor": { "type": "string", "description": "next_cursor from the previous response" },
                    "refresh": { "type": "boolean", "description": "Ignore any cached answer and refetch from Microsoft Graph. Costs extra Graph requests; use only when results look stale." },
                    "offline": { "type": "boolean", "description": "Read the local SQLite cache only: no network, may be stale." }
                },
                "additionalProperties": false
            }
        }),
        json!({
            "name": "list_pages",
            "description": "List OneNote pages in a section (use list_sections first for section keys or Notebook/Section paths). Queries Microsoft Graph unless offline:true; Graph fetch size grows with cursor + limit. Pass returned page_key values to get_page, update_block, or copy_page. Returns { ok, section, pages, returned, has_more, next_cursor }.",
            "annotations": {
                "title": "List Pages",
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": true
            },
            "inputSchema": {
                "type": "object",
                "required": ["section"],
                "properties": {
                    "section": { "type": "string", "description": "Notebook/Section path, section name, ID, or scoped key from list_sections" },
                    "limit": { "type": "integer", "default": 50, "minimum": 1, "maximum": 1000, "description": "Maximum pages to return per page (1-1000, default 50)" },
                    "cursor": { "type": "string", "description": "next_cursor from the previous response" },
                    "refresh": { "type": "boolean", "description": "Ignore any cached answer and refetch from Microsoft Graph. Costs extra Graph requests; use only when results look stale." },
                    "offline": { "type": "boolean", "description": "Read the local SQLite cache only: no network, may be stale." }
                },
                "additionalProperties": false
            }
        }),
        json!({
            "name": "get_page",
            "description": "Read a OneNote page (use list_pages or search_pages first for page_key). Queries Microsoft Graph unless offline:true. Returns compact Markdown by default; pass fields (e.g. [\"blocks\",\"resources\"]) for block element_ids or resource indices without full raw_xhtml, or compact:false for everything (can be large). Returns { ok, page }.",
            "annotations": {
                "title": "Get Page",
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": true
            },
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
                },
                "additionalProperties": false
            }
        }),
        json!({
            "name": "create_notebook",
            "description": "Create a new OneNote notebook under /me by default, or in a Microsoft 365 Group (group_id) or SharePoint site (site_id; mutually exclusive). Writes to Microsoft Graph and caches the new notebook locally. Call create_section next to add sections. Returns { ok, notebook }.",
            "annotations": {
                "title": "Create Notebook",
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": false,
                "openWorldHint": true
            },
            "inputSchema": {
                "type": "object",
                "required": ["name"],
                "properties": {
                    "name": { "type": "string", "description": "Display name for the new notebook" },
                    "group_id": { "type": "string", "description": "Optional Microsoft 365 Group/Team ID for a shared notebook (exclusive with site_id)" },
                    "site_id": { "type": "string", "description": "Optional SharePoint site ID for a site notebook (exclusive with group_id)" }
                },
                "additionalProperties": false
            }
        }),
        json!({
            "name": "rename_notebook",
            "description": "Rename an existing OneDrive or SharePoint OneNote notebook package in Microsoft Graph using explicit storage drive_id and item_id (requires file write permission; does not accept OneNote notebook IDs). The returned ID is the drive item's ID. Returns { ok, drive_item }.",
            "annotations": {
                "title": "Rename Notebook",
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": true
            },
            "inputSchema": {
                "type": "object",
                "required": ["drive_id", "item_id", "name"],
                "properties": {
                    "drive_id": { "type": "string", "description": "OneDrive or SharePoint drive ID hosting the notebook" },
                    "item_id": { "type": "string", "description": "DriveItem ID with package.type oneNote" },
                    "name": { "type": "string", "description": "New display name for the notebook" }
                },
                "additionalProperties": false
            }
        }),
        json!({
            "name": "create_section",
            "description": "Create a new OneNote section inside an existing notebook. Call list_notebooks first to obtain the notebook ID, key, or display name. Writes to Microsoft Graph and updates the local SQLite cache. Returns { ok, notebook, section }.",
            "annotations": {
                "title": "Create Section",
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": false,
                "openWorldHint": true
            },
            "inputSchema": {
                "type": "object",
                "required": ["notebook", "name"],
                "properties": {
                    "notebook": { "type": "string", "description": "Target notebook ID, key, or display name from list_notebooks" },
                    "name": { "type": "string", "description": "Display name for the new section" }
                },
                "additionalProperties": false
            }
        }),
        json!({
            "name": "rename_section",
            "description": "Rename an existing personal section under /me/onenote in Microsoft Graph, verify its ID and parent, and refresh the local cache. Call list_sections first to obtain the section ID or me|ID. Returns { ok, section }.",
            "annotations": {
                "title": "Rename Section",
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": true
            },
            "inputSchema": {
                "type": "object",
                "required": ["section", "name"],
                "properties": {
                    "section": { "type": "string", "description": "Section ID or me|ID from list_sections" },
                    "name": { "type": "string", "description": "New section display name" }
                },
                "additionalProperties": false
            }
        }),
        #[cfg(windows)]
        json!({
            "name": "desktop_set_page_level",
            "description": "Set subpage indentation level (0-2) of an existing page via OneNote for Windows COM and verify via read-back. Requires the notebook open in the desktop app and a full desktop Page ID from GetHierarchy (not a Graph ID). Returns { ok, page_id, section_id, level, changed }.",
            "annotations": {
                "title": "Set Desktop Page Level",
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": true
            },
            "inputSchema": {
                "type": "object",
                "required": ["page_id", "level"],
                "properties": {
                    "page_id": { "type": "string", "description": "Full Page ID from desktop GetHierarchy" },
                    "level": { "type": "integer", "minimum": 0, "maximum": 2, "description": "Target subpage indentation level (0=top-level, 1=subpage, 2=sub-subpage)" }
                },
                "additionalProperties": false
            }
        }),
        #[cfg(windows)]
        json!({
            "name": "desktop_rename_section",
            "description": "Rename an existing section via OneNote for Windows COM and verify its name and parent via read-back. Requires the notebook open in the desktop app and a full desktop Section ID from GetHierarchy (not a Graph ID). Returns { ok, section_id, parent_id, name, changed }.",
            "annotations": {
                "title": "Rename Desktop Section",
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": true
            },
            "inputSchema": {
                "type": "object",
                "required": ["section_id", "name"],
                "properties": {
                    "section_id": { "type": "string", "description": "Full Section ID from desktop GetHierarchy" },
                    "name": { "type": "string", "description": "New display name for the section" }
                },
                "additionalProperties": false
            }
        }),
        json!({
            "name": "create_page",
            "description": "Create a new OneNote page from Markdown and optional inline local images in Microsoft Graph, updating the local cache. Call list_sections first for the target section key, ID, or Notebook/Section path. Returns { ok, section, page }.",
            "annotations": {
                "title": "Create Page",
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": false,
                "openWorldHint": true
            },
            "inputSchema": {
                "type": "object",
                "required": ["section", "title"],
                "properties": {
                    "section": { "type": "string", "description": "Target Notebook/Section path, section name, ID, or key from list_sections" },
                    "title": { "type": "string", "description": "Display title for the new page" },
                    "markdown": { "type": "string", "description": "Optional Markdown body content for the new page" },
                    "image_paths": { "type": "array", "items": { "type": "string" }, "description": "Optional local file paths of images to embed inline" },
                    "level": { "type": "integer", "minimum": 0, "maximum": 0, "description": "Top-level page (0 or omitted)" }
                },
                "additionalProperties": false
            }
        }),
        json!({
            "name": "copy_page",
            "description": "Copy a page to another section via Microsoft Graph async operation (leaves original intact). Call list_pages and list_sections for IDs/keys; pass operation_url to poll a pending copy (blocks up to wait_seconds). Returns { ok, status, operation_url, new_page_id, new_page_key }.",
            "annotations": {
                "title": "Copy Page",
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": false,
                "openWorldHint": true
            },
            "inputSchema": {
                "type": "object",
                "required": ["page", "section"],
                "properties": {
                    "page": { "type": "string", "description": "Source page ID or scoped page key" },
                    "section": { "type": "string", "description": "Destination section ID or scoped section key" },
                    "operation_url": { "type": "string", "description": "Existing Graph operation URL to poll instead of submitting a new copy" },
                    "wait_seconds": { "type": "integer", "minimum": 0, "maximum": MAX_COPY_WAIT_SECONDS, "default": DEFAULT_COPY_WAIT_SECONDS, "description": "Seconds to poll; the call blocks for up to this long. 0 returns the operation handle immediately" }
                },
                "additionalProperties": false
            }
        }),
        json!({
            "name": "append_page",
            "description": "Append Markdown and optional inline local images to the bottom of an existing OneNote page via Microsoft Graph without overwriting content, updating the local cache. Call list_pages or search_pages first for page_key. Returns { ok, page_key, title, last_modified_at } (plus page if compact:false).",
            "annotations": {
                "title": "Append to Page",
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": false,
                "openWorldHint": true
            },
            "inputSchema": {
                "type": "object",
                "required": ["page", "markdown"],
                "properties": {
                    "page": { "type": "string", "description": "Page ID, page_key, or exact title from list_pages" },
                    "section": { "type": "string", "description": "Optional section name, Notebook/Section path, ID, or scoped key to narrow title lookup" },
                    "markdown": { "type": "string", "description": "Markdown content appended to the bottom of the page" },
                    "image_paths": { "type": "array", "items": { "type": "string" }, "description": "Optional local file paths of images to append inline" },
                    "compact": { "type": "boolean", "default": true, "description": "Default true. Set false to include the full page object in the response." }
                },
                "additionalProperties": false
            }
        }),
        update_block,
        update_page,
        json!({
            "name": "toggle_todo",
            "description": "Set or toggle a OneNote checkbox via Microsoft Graph PATCH and refresh the local cache. Call get_page(fields: [\"blocks\"]) first for block_id or zero-based todo_index; pass completed to set an explicit state (omit to toggle) and expected_content for conflict checks. Returns { ok, page_key, title, last_modified_at, block_id, completed }.",
            "annotations": {
                "title": "Toggle To-Do Checkbox",
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": false,
                "openWorldHint": true
            },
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
                },
                "additionalProperties": false
            }
        }),
        json!({
            "name": "delete_page",
            "description": "Permanently delete a OneNote page via Microsoft Graph and remove it from the local cache. Irreversible; requires confirm:true. Call list_pages or search_pages first to verify the target page_key (and optional section). Returns { ok, deleted }.",
            "annotations": {
                "title": "Delete Page",
                "readOnlyHint": false,
                "destructiveHint": true,
                "idempotentHint": true,
                "openWorldHint": true
            },
            "inputSchema": {
                "type": "object",
                "required": ["page", "confirm"],
                "properties": {
                    "page": { "type": "string", "description": "Page ID, page_key, or exact title from list_pages" },
                    "section": { "type": "string", "description": "Optional section name, Notebook/Section path, ID, or scoped key to narrow title lookup" },
                    "confirm": { "type": "boolean", "description": "Must be true to permanently delete the page" }
                },
                "additionalProperties": false
            }
        }),
        json!({
            "name": "search_pages",
            "description": "Search cached OneNote pages locally via SQLite FTS5 (no network by default; only covers pages previously read or synced). Setting refresh:true runs a full account sync via Microsoft Graph (slow on large accounts; avoid in loops). Returns { ok, query, hits, returned, has_more, next_cursor, cache }.",
            "annotations": {
                "title": "Search Cached Pages",
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": true
            },
            "inputSchema": {
                "type": "object",
                "required": ["query"],
                "properties": {
                    "query": { "type": "string", "description": "Full-text search query using local SQLite FTS5 syntax" },
                    "section": { "type": "string", "description": "Optional section name or Notebook/Section path to filter results" },
                    "refresh": { "type": "boolean", "description": "Run a full account sync before searching. Expensive: many Graph requests." },
                    "limit": { "type": "integer", "default": 30, "minimum": 1, "maximum": 1000, "description": "Maximum search hits to return per page (1-1000, default 30)" },
                    "cursor": { "type": "string", "description": "next_cursor from the previous response" }
                },
                "additionalProperties": false
            }
        }),
        json!({
            "name": "download_resource",
            "description": "Download an embedded image or file attachment from a OneNote page via Microsoft Graph to local disk (downloads the full binary to out_dir or the default downloads folder). Call get_page(fields: [\"resources\"]) first to inspect resource indices. Returns { ok, path, file_name, mime_type, size_bytes, is_image }.",
            "annotations": {
                "title": "Download Page Resource",
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": true
            },
            "inputSchema": {
                "type": "object",
                "required": ["page"],
                "properties": {
                    "page": { "type": "string", "description": "Page ID, page_key, or exact title from list_pages" },
                    "index": { "type": "integer", "minimum": 0, "description": "Zero-based resource index from get_page(fields: [\"resources\"]) (default 0)" },
                    "out_dir": { "type": "string", "description": "Optional destination directory" }
                },
                "additionalProperties": false
            }
        }),
    ]
}
