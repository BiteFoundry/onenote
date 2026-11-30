//! 1:1 cross-verification tests preventing drift between Rust code, TUI `?` Help,
//! `README.md`, `docs/MCP.md`, `docs/API.md`, `docs/openapi.yaml`, and `docs/design.md`.

use std::collections::BTreeSet;
use std::path::PathBuf;

use clap::CommandFactory;
use ratatui::{backend::TestBackend, layout::Rect, Terminal};

use onenote_cli::{
    cli::Cli,
    config::{AppConfig, DEFAULT_SERVE_PORT},
    mcp,
    ui::{
        action::{registry::ONENOTE_ACTION_DESCRIPTORS, ONENOTE_ACTIONS},
        app::UiState,
        hitmap::HitMap,
        overlays::HelpOverlay,
    },
};

/// Windows-only OneNote COM MCP tools that are conditionally compiled under `#[cfg(windows)]`
/// in `src/mcp/catalog.rs`, while always documented in `docs/MCP.md` and `README.md`.
const WINDOWS_ONLY_MCP_TOOLS: &[&str] = &["desktop_rename_section", "desktop_set_page_level"];

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn read_doc(rel_path: &str) -> String {
    let path = repo_root().join(rel_path);
    std::fs::read_to_string(&path)
        .unwrap_or_else(|err| panic!("failed to read {}: {err}", path.display()))
}

/// Extracts the first backticked token (`\`name\``) from every Markdown table row
/// under a section heading until the next `## ` or `### ` heading.
fn parse_markdown_table_first_column(doc: &str, heading_prefix: &str) -> BTreeSet<String> {
    let mut in_section = false;
    let mut names = BTreeSet::new();
    for line in doc.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with(heading_prefix) {
            in_section = true;
            continue;
        }
        if in_section && (trimmed.starts_with("## ") || trimmed.starts_with("### ")) {
            break;
        }
        if !in_section || !trimmed.starts_with('|') {
            continue;
        }
        let Some(first_cell) = trimmed.split('|').nth(1) else {
            continue;
        };
        let cell = first_cell.trim();
        if let Some(stripped) = cell.strip_prefix('`').and_then(|s| s.strip_suffix('`')) {
            if !stripped.is_empty() {
                names.insert(stripped.to_string());
            }
        }
    }
    names
}

/// Extracts all backticked snake_case tool names from the `Exposes ...` line in the
/// `### Model Context Protocol` section of `README.md`.
fn parse_readme_mcp_tools(readme: &str) -> BTreeSet<String> {
    let mut in_section = false;
    let mut names = BTreeSet::new();
    for line in readme.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("### Model Context Protocol") {
            in_section = true;
            continue;
        }
        if in_section && (trimmed.starts_with("## ") || trimmed.starts_with("### ")) {
            break;
        }
        if !in_section {
            continue;
        }
        if trimmed.starts_with("Exposes ") {
            let mut rest = trimmed;
            while let Some(start) = rest.find('`') {
                let after = &rest[start + 1..];
                let Some(end) = after.find('`') else {
                    break;
                };
                let token = &after[..end];
                if !token.is_empty()
                    && token
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b == b'_' || b.is_ascii_digit())
                {
                    names.insert(token.to_string());
                }
                rest = &after[end + 1..];
            }
            break;
        }
    }
    names
}

// ---------------------------------------------------------------------------
// Invariant 1: clap CLI <-> README.md
// ---------------------------------------------------------------------------

#[test]
fn cli_subcommands_and_flags_are_documented_in_readme() {
    let readme = read_doc("README.md");
    let mut cmd = Cli::command();
    cmd.build();

    let mut missing_subcommands = Vec::new();
    let mut subcommand_count = 0usize;
    for sub in cmd.get_subcommands() {
        if sub.is_hide_set() {
            continue;
        }
        let name = sub.get_name();
        if name == "help" {
            continue;
        }
        subcommand_count += 1;
        let backticked = format!("`{name}`");
        let invoked = format!("onenote {name}");
        if !readme.contains(&backticked) && !readme.contains(&invoked) {
            missing_subcommands.push(name.to_string());
        }
    }
    assert!(
        subcommand_count >= 25,
        "expected >= 25 top-level CLI subcommands, found {subcommand_count}"
    );
    assert!(
        missing_subcommands.is_empty(),
        "CLI subcommands missing from README.md: {missing_subcommands:?}"
    );

    // Every non-hidden global flag on Cli must appear in README.md.
    let mut missing_global_flags = Vec::new();
    for arg in cmd.get_arguments() {
        if !arg.is_global_set() || arg.is_hide_set() {
            continue;
        }
        if let Some(long) = arg.get_long() {
            let flag = format!("--{long}");
            if !readme.contains(&flag) {
                missing_global_flags.push(flag);
            }
        }
    }
    assert!(
        missing_global_flags.is_empty(),
        "Global CLI flags missing from README.md: {missing_global_flags:?}"
    );

    // Key cross-command output flags must also be documented in README.md.
    for flag in [
        "--no-nerd-fonts",
        "--theme",
        "--json",
        "-p",
        "--print",
        "--pager",
    ] {
        assert!(
            readme.contains(flag),
            "expected key CLI flag `{flag}` to be documented in README.md"
        );
    }
}

// ---------------------------------------------------------------------------
// Invariant 2: ONENOTE_ACTIONS (ActionRegistry) <-> ? Help <-> README.md
// ---------------------------------------------------------------------------

#[test]
fn action_registry_matches_help_overlay_and_readme() {
    let readme = read_doc("README.md");

    // 1. Every descriptor in ONENOTE_ACTION_DESCRIPTORS must appear in ONENOTE_ACTIONS.help_groups().
    let help_groups = ONENOTE_ACTIONS.help_groups();
    let grouped_count: usize = help_groups.iter().map(|(_, entries)| entries.len()).sum();
    assert_eq!(
        grouped_count,
        ONENOTE_ACTION_DESCRIPTORS.len(),
        "ONENOTE_ACTIONS.help_groups() count must match ONENOTE_ACTION_DESCRIPTORS"
    );

    // 2. Smoke-render the `?` Help overlay onto a TestBackend (top + scrolled bottom)
    //    and collect all rendered text so we verify every group header AND every keyed action.
    let ui = UiState::from_config(&AppConfig::default());
    let backend = TestBackend::new(120, 36);
    let mut terminal = Terminal::new(backend).expect("create test terminal");
    let mut hitmap = HitMap::default();
    let mut help = HelpOverlay::default();
    let mut rendered = String::new();
    for scroll_y in [0u16, 20u16] {
        help.scroll_y = scroll_y;
        terminal
            .draw(|frame| {
                help.draw(frame, Rect::new(0, 0, 120, 36), &ui, &mut hitmap);
            })
            .expect("render help overlay");
        let buf = terminal.backend().buffer();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                rendered.push_str(buf[(x, y)].symbol());
            }
            rendered.push('\n');
        }
    }

    for (group_title, _) in &help_groups {
        assert!(
            rendered.contains(group_title),
            "? Help TestBackend frame missing group header `{group_title}`"
        );
    }

    // 3. Every keyed action in ONENOTE_ACTIONS must appear in the rendered ? Help overlay
    //    AND be documented in README.md.
    let mut missing_in_help = Vec::new();
    let mut missing_in_readme = Vec::new();
    for desc in ONENOTE_ACTION_DESCRIPTORS {
        if desc.keys.is_empty() {
            continue;
        }
        let key_str = desc.keys.join(" ");
        if !rendered.contains(&key_str) {
            missing_in_help.push(format!("{:?} ({key_str})", desc.id));
        }
        let backticked = format!("`{key_str}`");
        if !readme.contains(&backticked) {
            missing_in_readme.push(format!("{:?} ({backticked})", desc.id));
        }
    }
    assert!(
        missing_in_help.is_empty(),
        "ONENOTE_ACTIONS entries missing from ? Help render output: {missing_in_help:?}"
    );
    assert!(
        missing_in_readme.is_empty(),
        "ONENOTE_ACTIONS keybindings missing from README.md: {missing_in_readme:?}"
    );

    // 4. Wave S2 UX craft features must be documented in README.md.
    for token in [
        "`z`",
        "`J`",
        "`K`",
        "`Ctrl+D`",
        "`Ctrl+U`",
        "`which-key`",
        "`Shift+Y`",
        "`g n`",
        "`y m`",
    ] {
        assert!(
            readme.contains(token),
            "Wave S2 UX feature {token} missing from README.md"
        );
    }
}

// ---------------------------------------------------------------------------
// Invariant 3: MCP tool definitions <-> docs/MCP.md & README.md
// ---------------------------------------------------------------------------

#[test]
fn mcp_tool_catalog_matches_docs_mcp_and_readme() {
    let mcp_md = read_doc("docs/MCP.md");
    let readme = read_doc("README.md");

    let rust_tools: BTreeSet<String> = mcp::tool_definitions()
        .into_iter()
        .map(|tool| {
            tool.get("name")
                .and_then(|v| v.as_str())
                .expect("MCP tool definition must have string name")
                .to_string()
        })
        .collect();
    assert!(!rust_tools.is_empty(), "MCP tool catalog must not be empty");

    // Reconcile Windows-only COM tools (`#[cfg(windows)]` in `src/mcp/catalog.rs`) so
    // bidirectional BTreeSet equality stays 100% strict on Windows, macOS, and Linux.
    let mut expected_doc_tools = rust_tools.clone();
    if cfg!(windows) {
        for win_tool in WINDOWS_ONLY_MCP_TOOLS {
            assert!(
                rust_tools.contains(*win_tool),
                "expected Windows-only MCP tool `{win_tool}` in Windows build catalog"
            );
        }
    } else {
        for win_tool in WINDOWS_ONLY_MCP_TOOLS {
            assert!(
                !rust_tools.contains(*win_tool),
                "Windows-only MCP tool `{win_tool}` must not be exposed on non-Windows targets"
            );
            expected_doc_tools.insert((*win_tool).to_string());
        }
    }

    let total_count = expected_doc_tools.len();
    let cross_platform_count = total_count - WINDOWS_ONLY_MCP_TOOLS.len();
    let win_count = WINDOWS_ONLY_MCP_TOOLS.len();

    // Bidirectional equality: Rust MCP catalog <-> docs/MCP.md table.
    let doc_tools = parse_markdown_table_first_column(&mcp_md, "## Available Tools");
    assert_eq!(
        expected_doc_tools, doc_tools,
        "MCP tool names drifted between src/mcp/catalog.rs and docs/MCP.md"
    );

    // Exact count in docs/MCP.md heading.
    let expected_heading = format!("## Available Tools ({total_count})");
    assert!(
        mcp_md.contains(&expected_heading),
        "docs/MCP.md missing exact count heading `{expected_heading}`"
    );

    // Exact counts & bidirectional tool list in README.md.
    let expected_highlight_count =
        format!("{total_count} tools: {cross_platform_count} cross-platform + {win_count} Windows");
    let expected_section_count = format!(
        "Exposes {total_count} Microsoft OneNote tools ({cross_platform_count} cross-platform + {win_count} Windows)"
    );
    assert!(
        readme.contains(&expected_highlight_count),
        "README.md missing exact MCP tool count `{expected_highlight_count}`"
    );
    assert!(
        readme.contains(&expected_section_count),
        "README.md missing exact MCP section count `{expected_section_count}`"
    );
    let readme_tools = parse_readme_mcp_tools(&readme);
    assert_eq!(
        expected_doc_tools, readme_tools,
        "MCP tool names drifted between src/mcp/catalog.rs and README.md"
    );
}

// ---------------------------------------------------------------------------
// Invariant 4: Default HTTP API port consistency across code & docs
// ---------------------------------------------------------------------------

#[test]
fn default_http_port_is_consistent_across_code_and_docs() {
    // Rust constant <-> clap `serve --port` default.
    let mut cmd = Cli::command();
    cmd.build();
    let serve_cmd = cmd
        .get_subcommands()
        .find(|sc| sc.get_name() == "serve")
        .expect("clap must define `serve` subcommand");
    let port_arg = serve_cmd
        .get_arguments()
        .find(|arg| arg.get_long() == Some("port"))
        .expect("`serve` subcommand must define `--port`");
    let clap_default = port_arg
        .get_default_values()
        .first()
        .and_then(|v| v.to_str())
        .expect("`serve --port` must have a default value");
    assert_eq!(
        clap_default,
        DEFAULT_SERVE_PORT.to_string(),
        "clap `serve --port` default drifted from config::DEFAULT_SERVE_PORT"
    );

    // Docs consistency across README.md, docs/API.md, docs/openapi.yaml, and docs/design.md.
    let expected_loopback = format!("127.0.0.1:{DEFAULT_SERVE_PORT}");
    for rel_path in [
        "README.md",
        "docs/API.md",
        "docs/openapi.yaml",
        "docs/design.md",
    ] {
        let content = read_doc(rel_path);
        assert!(
            content.contains(&expected_loopback),
            "{rel_path} must document default loopback address `{expected_loopback}`"
        );
    }
}
