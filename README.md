<div align="center">

# `@bitefoundry/onenote`

**Read and edit OneNote pages, search cached notebooks, and update checklists from the terminal.**

[![npm version](https://img.shields.io/npm/v/%40bitefoundry%2Fonenote?style=flat-square&color=7719AA&label=npm)](https://www.npmjs.com/package/@bitefoundry/onenote)
[![Platforms](https://img.shields.io/badge/platforms-Windows%20%7C%20macOS%20%7C%20Linux-2b3137?style=flat-square)](https://github.com/BiteFoundry/onenote/blob/master/docs/NPM.md)
[![Built with Rust & Ratatui](https://img.shields.io/badge/built%20with-Rust%20%2B%20Ratatui-dea584?style=flat-square)](https://github.com/BiteFoundry/onenote/blob/master/Cargo.toml)
[![License: MIT](https://img.shields.io/badge/license-MIT-3fb950?style=flat-square)](https://github.com/BiteFoundry/onenote/blob/master/LICENSE)
[![BiteFoundry/onenote MCP server](https://glama.ai/mcp/servers/BiteFoundry/onenote/badges/score.svg)](https://glama.ai/mcp/servers/BiteFoundry/onenote)

[BiteFoundry](https://bitefoundry.dev/#app-onenote) · [Engineering Design](https://github.com/BiteFoundry/onenote/blob/master/docs/design.md) · [Latest release notes](https://github.com/BiteFoundry/onenote/releases/latest)

<br />

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="https://bitefoundry.dev/assets/demos/onenote-dark.avif?v=20261221-4" type="image/avif">
  <source media="(prefers-color-scheme: light)" srcset="https://bitefoundry.dev/assets/demos/onenote-light.avif?v=20261221-4" type="image/avif">
  <img alt="OneNote TUI Demo" src="https://bitefoundry.dev/assets/demos/onenote.gif?v=20261221-4">
</picture>

</div>

---

## Highlights

| Capability | Details |
| --- | --- |
| **Minimal-Chrome 3-Pane TUI** | Personal and Teams/Group notebooks, colored section ribbon, nested subpages (`level 0/1/2`), bidirectional XHTML ↔ Markdown canvas, surgical `data-id` `PATCH` edits, optimistic to-do toggles, Link Extractor (`u`), File Picker with `zoxide` (`Ctrl+F`), and a **Live-Preview Theme Picker (`Ctrl+T` / `T`)** across **14 built-in themes** (including Terminal Inherit `default`) plus drop-in custom `.toml` themes. |
| **High-Res Terminal Images** | Inline thumbnails & fullscreen HD previews (`v` / `Alt+v`) with 80ms protocol probing for **Kitty**, **iTerm2**, **Sixel** (Floyd-Steinberg dithering), and **24-bit Unicode Half-Blocks** + `Ctrl+V` clipboard PNG upload. |
| **Local SQLite FTS5 + IPC Daemon** | WAL-mode SQLite cache with 4-reader pool, trigram full-text search (`/`), persistent `DraftStore`, and a shared background sync daemon (`onenote daemon start`). |
| **4-in-1 Agent Interface** | Interactive **TUI** (`onenote`), scriptable `--json` / `-p` (`--print`) / `--pager` **CLI**, local **HTTP JSON API** (`onenote serve`, `127.0.0.1:8793`), and stdio **MCP Server** (`onenote mcp`, 20 tools: 18 cross-platform + 2 Windows). |

---

## Quick Start

Install the precompiled native binary (Windows / macOS / Linux) with no Node.js required, or via npm — see [bitefoundry.dev/onenote](https://bitefoundry.dev/onenote):

```sh
# Homebrew (macOS / Linux)
brew install bitefoundry/tap/onenote

# Zero-Node shell installer (macOS / Linux)
curl -fsSL https://bitefoundry.dev/i | sh -s onenote

# Zero-Node PowerShell installer (Windows)
& ([scriptblock]::Create((irm https://bitefoundry.dev/w))) onenote

# npm (win32 / darwin / linux)
npm i -g @bitefoundry/onenote
```

```sh
# Authenticate with Microsoft 365 (PKCE loopback, --device-code, or --token-file)
onenote login

# Launch the interactive TUI
onenote
```

```sh
onenote read "Meeting notes" --json
```

Read a page with its key and notebook scope. Local search uses the identified account’s cache. If you use an opaque access token, run `onenote whoami` once online first. For full detail, add `--full` in the CLI or pass `compact: false` to `get_page` in MCP.

Build from source with `cargo build --release`. See [installation and migration](https://github.com/BiteFoundry/onenote/blob/master/docs/NPM.md) for updating scripts, MCP configurations, and local HTTP clients.

### Company-managed Microsoft Entra sign-in

`onenote login` uses the public Microsoft Graph Command Line Tools client by default. To use a company-owned app, register it as a public client and configure the `http://localhost` redirect URI. Enable public client flows for headless `--device-code` sign-in. [Company app registration guide](https://github.com/BiteFoundry/teams/blob/master/docs/ENTERPRISE.md)

Add the Microsoft Graph delegated permissions your users need and have your Entra administrator grant consent where required.

| Feature | Delegated scopes |
| --- | --- |
| Profile and session refresh | `User.Read`, `offline_access` |
| Read, create, and edit the user's OneNote content | `Notes.Read`, `Notes.Create`, `Notes.ReadWrite` |
| Discover joined Teams and read or edit organizational notebooks the user can access | `Team.ReadBasic.All`, `Notes.Read.All`, `Notes.ReadWrite.All` |

The default sign-in adds the organizational scopes when you specify your company's tenant ID. Set `scopes` in `config.toml` to request a narrower set that matches your workflow.

```sh
onenote login --client-id YOUR_APP_ID --tenant-id YOUR_TENANT_ID
onenote whoami --json
```

For persistent environment configuration, set `ONENOTE_CLIENT_ID` and `ONENOTE_TENANT_ID`.

When supplying a token without an embedded user ID (for example an opaque `ONENOTE_ACCESS_TOKEN` or `ONENOTE_TOKEN_FILE`), run `onenote whoami` once while online to record only the token fingerprint and user ID under `identity-map/`. Running local `search` (without `--refresh`) or `--offline` with an unrecorded token returns an `Unknown identity` error instead of falling back to an empty `default` cache. Running `onenote search <query> --refresh` also records the identity binding. Whenever the token rotates or changes, run `onenote whoami` once again for the new token.

### Enterprise networks / custom CA

HTTPS connections trust the bundled Mozilla roots and the operating system's trust store. If your network inspects HTTPS with a private root CA that is not in either, export that root as PEM and point the CLI at it:

| Variable | Behaviour |
| --- | --- |
| `ONENOTE_EXTRA_CA_PEM` | PEM file (one certificate or a bundle) added to the trusted roots. If it cannot be read or parsed, the command fails with an error naming the file. |
| `SSL_CERT_FILE` | Also loaded as extra roots. An unusable file is reported on stderr and skipped. When set, it replaces the OS trust store for the native-roots lookup; the bundled roots still apply. |
| `NODE_EXTRA_CA_CERTS` | Also loaded as extra roots, so an existing Node.js setup works unchanged. An unusable file is reported on stderr and skipped. |

```sh
export ONENOTE_EXTRA_CA_PEM=/path/to/corporate-root.pem
onenote doctor --online
```

A certificate from an unknown issuer produces a `TLS certificate was not trusted (unknown issuer)` hint naming these variables. Certificate verification cannot be turned off. Warnings go to stderr only, so `onenote mcp` stdio output is unaffected.

---

## Keybindings Cheat Sheet

Press `?` inside the TUI to open the live Keyboard Shortcuts overlay (generated from the same `ONENOTE_ACTIONS` registry as `which-key` leader popups and the Command Palette).

### Navigation & Go (`g` `which-key` leader)

| Key | Action |
| --- | --- |
| `Ctrl+P / Ctrl+K` | Command Palette & Omni-Switcher |
| `1-3 / Tab` / `Shift+Tab` | Switch pane focus (Notebooks → Pages → Note Canvas) |
| `g n` / `g p` / `g r` | Go to Notebooks sidebar / Pages list / Note Canvas (`which-key` `g` leader) |
| `g g` / `G` | Jump to top / bottom |
| `j` / `k` · `↑` / `↓` | Navigate notebooks, pages, subpages, or blocks |
| `[` / `]` | Previous / next section tab |
| `/` | Instant full-text search across cached pages (SQLite FTS5) |

### Preview Scroll & Yank (`y` `which-key` leader)

| Key | Action |
| --- | --- |
| `y m` / `y y` | Copy page Markdown (`which-key` `y` leader) |
| `y l` / `y i` | Copy web link URL / copy page ID |
| `J` / `K` | Scroll page preview down / up 3 lines from list panes |
| `Ctrl+D` / `Ctrl+U` | Scroll page preview half-page down / up (`Ctrl+D` toggles Cozy/Compact density on Canvas) |

### Authoring, Reader & Workspace

| Key | Action |
| --- | --- |
| `n` / `a` / `e / i` | New OneNote page / append Markdown block / edit selected block inline |
| `Space / x` | Toggle selected To-Do checkbox (`data-tag="to-do:completed"`) |
| `B` / `S` / `D / Del` | New notebook / new section / delete active page (`Shift+Y` destructive confirm) |
| `o` / `Ctrl+E` | Open active page in browser / open external `$EDITOR` |
| `u` / `h` / `H` | Extract links modal / toggle inline `href` URLs / inspect interactive page HTML |
| `v / Alt+v` / `A` | Preview embedded images (HD) / open Page Resources & Attachments |
| `Ctrl+F` / `.` | Interactive File Picker (`zoxide` jump) / Context Menu (or Right-click) |
| `z` / `Ctrl+B` | Toggle pane zoom / toggle left sidebar |
| `Ctrl+T / T` | **Live-Preview Theme Picker** (14 built-in + custom `.toml` themes, `/` filter, `Esc` revert) |
| `r / F5` / `, Ctrl+,` / `?` / `Ctrl+Q` | Sync & refresh all / Settings / Keyboard shortcuts help / Quit OneNote |

### Themes & Customization

Press `Ctrl+T / T` inside the TUI to browse **14 built-in themes** with live preview (`default` Terminal Inherit, `midnight-dark`, `obsidian-dark`, `daylight-light`, `warm-paper`, `catppuccin-mocha`, `catppuccin-latte`, `tokyo-night`, `gruvbox-dark`, `gruvbox-light`, `nord`, `dracula`, `everforest-dark`, `rose-pine`), plus `ANSI 256/16` and `NO_COLOR`.

```sh
# Override theme for a single session, or force pure 7-bit ASCII glyphs
onenote --theme catppuccin-mocha
onenote --theme default         # inherit terminal background & foreground
onenote --no-nerd-fonts         # pure ASCII icons (also BITEFOUNDRY_ASCII=1 or TERM=dumb)
```

Drop custom `.toml` theme files into `~/.config/onenote-cli/themes/*.toml` (or `~/.config/bitefoundry/themes/*.toml` to share across all BiteFoundry apps) — they appear automatically in the Theme Picker with a `[User]` badge.

---

## CLI, HTTP API & MCP

### CLI

```sh
onenote notebooks --json
onenote sections "Acme Engineering" --json
onenote create-section "Acme Engineering" "Architecture" --json
onenote pages "Acme Engineering/Architecture" --json
onenote rename-section 'me|SECTION_ID' --name 'Architecture Notes' --json
onenote rename-notebook --drive-id DRIVE_ID --item-id ITEM_ID --name 'Engineering Notes' --json
onenote read "Q4 Architecture RFC" --json
onenote read "Q4 Architecture RFC" --json --full
onenote read "Q4 Architecture RFC" -p          # styled ANSI output (--print; 0 ESC bytes with NO_COLOR=1)
onenote read "Q4 Architecture RFC" --pager     # pipe styled ANSI output through $PAGER
onenote copy-page 'me|PAGE_ID' --section 'me|SECTION_ID' --json
onenote create "Architecture" --title "Release Notes" '## Shipped
- [x] WAL pool' --json
onenote check "Migration Cutover" --block-id 'p:m3' --done --json
onenote search "canary" --json
onenote resource "Q4 Architecture RFC" --index 0 --out ./downloads --json
onenote preview-file ./diagram.png
onenote sync --json
```

Additional top-level commands: `login`, `logout`, `whoami`, `doctor`, `append`, `update`, `self-update`, `delete`, `daemon` (`start` / `status` / `stop` / `restart`), `tui`, `serve`, and `mcp` (plus `desktop-set-page-level` and `desktop-rename-section` on Windows). Global flags `--theme <THEME>` and `--no-nerd-fonts` apply across commands.

`onenote read PAGE --json` returns compact Markdown and identifiers by default; pass `--full` for parsed blocks, raw XHTML, and resources. Passing an explicit `--format <fmt> --json` returns the full JSON page, and adding `--compact` selects the compact shape. Write commands (`append`, `update`, `check`) with `--json` return a compact summary (`ok`, `page_key`, `title`, `last_modified_at`, plus `block_id` / `completed` where applicable) by default; pass `--full` to include the full `page` object.

Page commands (`read`, `append`, `update`, `check`, `delete`) accept an optional `--section` (name, `Notebook/Section`, ID, or scoped key) to narrow title lookup to one section.

When a `--json` command fails at runtime, it exits 1 and writes a single JSON object (`{"ok":false,"error":{"code","message"}}`, plus top-level operation fields for non-completed `copy-page`) to stdout alongside the stderr error line. Successful read/list `--json` responses omit `ok` and signal success with exit 0; CLI argument/usage errors exit 2 on stderr without JSON.

`onenote notebooks --json` and `onenote sections --json` return 50 items by default (text output stays unbounded unless `--limit` is passed); `pages` defaults to 50 and `search` defaults to 30. All four JSON list responses include `returned`, `has_more`, and `next_cursor`, which can be passed back with `--limit` and `--cursor` to page through results. Full-text body search in `onenote search` covers pages that have been read or synced (`cache.pages_with_body`).

Use `onenote read PAGE --format blocks` to find a checkbox or text block's current element ID. Use `--done` or `--undone` to set a checkbox state. Omit both flags to toggle it.

`onenote notebooks` lists your personal notebooks, plus the notebooks of your joined Teams/Groups with `--include-teams`. SharePoint site notebooks are not auto-discovered; you can create one with `onenote create-notebook NAME --site SITE_ID`.

`copy-page` uses Microsoft Graph to create a new page in the destination section and preserves the original page and its links. If the copy is still pending, pass its `operation_url` with `--operation` to check the same copy. [Copy a page](https://github.com/BiteFoundry/onenote/blob/master/docs/API.md#copy-a-page)

On Windows, `desktop-set-page-level` and `desktop-rename-section` work on existing objects in an open notebook. Use the OneNote app's **Move** command to move a page between sections. [Hierarchy operations and permissions](https://github.com/BiteFoundry/onenote/blob/master/docs/API.md#hierarchy-operations)

### Local HTTP API (`onenote serve`)

```sh
# Start local Axum JSON server (default 127.0.0.1:8793) with your own API key
onenote serve --token dev-secret

# Query pages & FTS5 search from scripts or agents
curl -H "Authorization: Bearer dev-secret" \
  "http://127.0.0.1:8793/v1/onenote/search?q=canary&limit=10"
```

The API key is required on every route except `/health`. Without `--token` (alias of `--api-key`) or `ONENOTE_API_KEY`, a loopback server generates a random key and prints it once on stderr; pass `--allow-keyless` to run a loopback server without one. A non-loopback `--bind` always needs a key. Browser pages cannot call the API unless their exact origin is listed with `--cors-origin`, and requests whose `Host` is not a loopback name, the bind address or an `--allowed-host` are refused. [Authentication and access control](https://github.com/BiteFoundry/onenote/blob/master/docs/API.md#authentication-and-access-control)

Full route reference & OpenAPI 3.1 spec: [docs/API.md](https://github.com/BiteFoundry/onenote/blob/master/docs/API.md) · [docs/openapi.yaml](https://github.com/BiteFoundry/onenote/blob/master/docs/openapi.yaml).

### Model Context Protocol (`onenote mcp`)

Add to Claude Desktop, Claude Code, Cursor, or Codex over stdio JSON-RPC 2.0.

Exposes 20 Microsoft OneNote tools (18 cross-platform + 2 Windows): `whoami`, `list_notebooks`, `list_sections`, `list_pages`, `get_page`, `create_notebook`, `rename_notebook`, `create_section`, `rename_section`, `desktop_set_page_level`, `desktop_rename_section`, `create_page`, `copy_page`, `append_page`, `update_block`, `update_page`, `toggle_todo`, `delete_page`, `search_pages`, `download_resource`.

```json
{
  "mcpServers": {
    "onenote": {
      "command": "onenote",
      "args": ["mcp"]
    }
  }
}
```

Full tool catalog & schemas: [docs/MCP.md](https://github.com/BiteFoundry/onenote/blob/master/docs/MCP.md).

## Security & Privacy

- OneNote authenticates with Microsoft Graph. Local sign-in can store tokens in the OS keyring and in `credentials.json`. The SQLite cache and `drafts.json` can contain page content and unsent edits. Run `onenote doctor` to locate the credentials and cache files.
- Run `onenote mcp --read-only` to hide and reject tools marked as writes. Set `--max-output-chars <CHARS>` to adjust the tool output budget before truncation. The default is 32,000 characters.
- The HTTP API binds to loopback by default and requires an API key for data routes unless you explicitly enable keyless loopback access.

### Verifying Release Binaries

Download the release asset and its matching `SHA256SUMS.txt` from the same GitHub Release. Current releases publish `SHA256SUMS.txt` and GitHub build-provenance attestations for release archives (`.tar.gz`/`.zip`), standalone Windows x64 `onenote.exe`, and `SHA256SUMS.txt` itself (npm packages also publish with `--provenance`):

```sh
# Verify build provenance for a downloaded archive or onenote.exe (and optionally SHA256SUMS.txt)
gh attestation verify onenote.exe --repo BiteFoundry/onenote
gh attestation verify SHA256SUMS.txt --repo BiteFoundry/onenote

# Verify SHA-256 checksum (confirm your downloaded filename prints "OK")
sha256sum -c SHA256SUMS.txt --ignore-missing
```

Windows executables are not yet Authenticode-signed; verify downloaded binaries with `gh attestation verify` or `SHA256SUMS.txt` before running.

---

## `@bitefoundry` Enterprise Terminal Suite

| Package | Commands | Workspace Coverage |
| --- | --- | --- |
| [`@bitefoundry/teams`](https://github.com/BiteFoundry/teams) | `teams` | Microsoft Teams chats, channels, threads & meetings |
| [`@bitefoundry/outlook`](https://github.com/BiteFoundry/outlook) | `outlook` | Microsoft Outlook mail, calendar & contacts |
| **`@bitefoundry/onenote`** *(this repo)* | `onenote` | Microsoft OneNote notebooks, sections, pages & XHTML/Markdown |
| [`@bitefoundry/sharepoint`](https://github.com/BiteFoundry/sharepoint) | `sharepoint`, `bitefoundry-onedrive` | Microsoft SharePoint sites, document libraries & OneDrive files |
| [`@bitefoundry/atlassian`](https://github.com/BiteFoundry/atlassian) | `atlassian`, `confluence`, `conf` | Atlassian Jira issues, boards, sprints & Confluence pages |
| [`@bitefoundry/notion`](https://github.com/BiteFoundry/notion) | `notion` | Notion pages, databases, blocks & Markdown sync |
| [`@bitefoundry/gdocs`](https://github.com/BiteFoundry/google) | `gdocs` | Google Docs documents & editing |
| [`@bitefoundry/linear`](https://github.com/BiteFoundry/linear) | `linear` | Linear issues, projects & teams |
| [`@bitefoundry/obsidian`](https://github.com/BiteFoundry/obsidian) | `bitefoundry-obsidian` | Obsidian local vaults, backlinks & knowledge graph |

---

## License & Disclaimer

Licensed under the **MIT License**.

> Unofficial terminal client for Microsoft OneNote. Not affiliated with, endorsed by, or sponsored by Microsoft Corporation.
