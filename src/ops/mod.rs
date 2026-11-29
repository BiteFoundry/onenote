//! Shared OneNote domain operations (read, write, conflict-guarded edits, search, resources)
//! consumed downward by CLI, HTTP API (`serve`), MCP (`mcp`), and TUI (`ui`).

pub(crate) mod cursor;
pub mod read;
pub mod write;

pub use read::{
    list_onenote_pages_helper, list_onenote_pages_with_cache, load_onenote_notebooks,
    load_onenote_notebooks_with_cache, load_onenote_notebooks_with_warnings,
    load_onenote_page_detail, load_onenote_page_detail_with_cache, load_onenote_sections,
    load_onenote_sections_with_cache, load_onenote_sections_with_warnings,
    resolve_onenote_section_query, resolve_onenote_section_query_with_refresh,
};
pub use write::{
    append_onenote_page_helper, change_onenote_todo_helper_with_guard, create_onenote_page_helper,
    delete_onenote_page_helper, download_onenote_resource_helper,
    download_onenote_resource_helper_with_options, load_inline_images_from_paths,
    rename_onenote_section_helper, resolve_page_query_in_section, search_onenote_helper,
    search_onenote_with_offset, select_onenote_resource, select_onenote_resource_by_index_or_url,
    toggle_onenote_todo_guarded, toggle_onenote_todo_helper, toggle_onenote_todo_helper_with_guard,
    update_onenote_content_helper_with_guard, update_onenote_page_guarded,
    update_onenote_page_helper, update_onenote_page_helper_with_guard, GuardedTodoResult,
    GuardedUpdateResult,
};
