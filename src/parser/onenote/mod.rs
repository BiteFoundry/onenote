//! Microsoft OneNote XHTML <-> Rich AST / GFM Markdown parser and surgical Graph `PATCH` compiler.

mod compiler;
mod compiler_state;
mod html_helpers;
mod inline;
mod patch;
mod render;
mod tables;
mod tag_rewrite;
mod text_align;
mod xhtml_parser;

pub use compiler_state::{
    compile_new_page_payload, compile_new_page_xhtml, markdown_to_onenote_html_fragment,
};
pub use patch::{
    block_baseline_content, block_matches_expected, blocks_have_same_content,
    build_append_markdown_payload, build_checked_block_replacement, build_replace_block_patch,
    build_replace_block_text_patch, build_replace_title_patch, build_set_tag_patch,
    build_todo_state_patch, build_toggle_todo_patch, find_block_by_element_id,
    find_todo_block_by_element_id,
};
pub use render::{onenote_blocks_to_markdown, onenote_blocks_to_plain, spans_to_markdown};
pub use text_align::build_replace_page_body_commands;
pub use xhtml_parser::parse_onenote_page_xhtml;

#[cfg(test)]
mod tests;
