# `onenote` Engineering Design

This document describes the architecture, verified runtime invariants, design tradeoffs, explicit non-goals, security model, and terminal compatibility contract of `BiteFoundry/onenote`.

---

## 1. Architecture Overview

`onenote` compiles into a single native binary (`onenote`, crate `onenote-cli`) that shares one OAuth/broker authentication layer, one budgeted Microsoft Graph client, one bidirectional XHTML ↔ Markdown parser & surgical `PATCH` compiler, one bundled SQLite WAL + 4-reader pool + FTS5 local cache, and one adaptive two-lane sync engine (plus optional IPC background daemon) across four user/agent interfaces: interactive TUI, scriptable CLI, local Axum HTTP JSON API (`127.0.0.1:8793`), and stdio MCP server.

```mermaid
flowchart LR
    subgraph Auth["Auth & Credentials (src/auth/)"]
        KR["OS Keychain (keyring)<br/>Windows / macOS / Linux<br/>+ credentials.json fallback"]
        EXT["External Token Brokers<br/>ONENOTE_ACCESS_TOKEN /<br/>ONENOTE_TOKEN_FILE / REFRESH_CMD"]
        OAUTH["OAuth 2.0 PKCE /<br/>Device Code / Shared M365"]
    end

    subgraph Cloud["Microsoft Cloud & Local Desktop"]
        GRAPH["Microsoft Graph v1.0<br/>(Notebooks, Sections, Pages,<br/>XHTML PATCH, copyToSection, Files)"]
        COM["Windows OneNote COM (Optional)<br/>src/desktop.rs (Windows only)"]
    end

    subgraph Core["Local Core (Single Binary)"]
        HTTP["reqwest + rustls (src/http.rs)<br/>Mozilla + OS Roots /<br/>ONENOTE_EXTRA_CA_PEM"]
        PARSER["XHTML <-> Markdown & PATCH<br/>(src/parser/onenote/)"]
        SYNC["2-Lane Adaptive Sync (src/sync.rs)<br/>+ Optional IPC Daemon (src/daemon.rs)<br/>Hourly Budget & 4-Req Semaphore"]
        DB["SQLite WAL + 4-Reader Pool + FTS5<br/>(src/storage/)<br/>trigram / unicode61 + LIKE fallback<br/>Monotonic MutationTracker epochs"]
    end

    subgraph Surfaces["4-in-1 Interfaces"]
        TUI["Interactive TUI (src/tui.rs, src/ui/)<br/>Ratatui 0.30 + bitefoundry-tui-chrome"]
        CLI["Scriptable CLI (src/cli/)<br/>--json / -p --print / --pager"]
        API["Local HTTP API (src/serve.rs)<br/>Axum on 127.0.0.1:8793"]
        MCP["MCP Server (src/mcp/)<br/>stdio JSON-RPC 2.0 (20 tools)"]
    end

    KR --> HTTP
    EXT --> HTTP
    OAUTH --> KR
    HTTP <--> GRAPH
    HTTP <--> SYNC
    GRAPH <--> PARSER
    SYNC <--> DB
    PARSER <--> DB
    DB <--> TUI
    DB <--> CLI
    DB <--> API
    DB <--> MCP
    SYNC --> TUI
    SYNC --> API
    COM -.-> CLI
    COM -.-> MCP
```

---

## 2. Measured Footprint & Performance Characteristics

All claims below separate **code-verified invariants** (enforced in unit tests) from **reproducible local measurements** (no fabricated benchmark numbers).

### Verified Runtime & Rendering Invariants

- **Zero-wakeup idle loop (`0.0%` steady-state idle UI CPU)**:
  - Terminal input is read on a dedicated OS-blocking `EventReader` (`bitefoundry_tui_chrome::EventReader`, `src/tui.rs`) instead of polling crossterm on a fixed timer.
  - `next_ui_deadline(app, ui, now)` returns `None` whenever no transient spinner, toast expiry, or `which-key` leader popup timeout is active, allowing `tokio::select!` to sleep indefinitely until the next input or sync event. Verified by `tui::tests::next_ui_deadline_returns_none_when_idle_and_earliest_when_active`.
- **Incremental per-block canvas render cache (`1/12` edit, `0/12` hover/scroll/search)**:
  - `src/ui/onenote_view.rs` maintains a thread-local `BlockRenderCache` backed by `FxHashMap<BlockRenderKey, (u64, u64, Arc<[RenderedLine]>)>` (`BLOCK_RENDER_CACHE_MAX = 1024` with LRU half-eviction to `512`).
  - Assembled pages are cached in `CanvasRenderCache { segments: Arc<[CanvasSegment]>, prefix_sums: Arc<[usize]>, block_line_ranges, total_lines }` so visible viewport slicing runs in `O(log S)` via `prefix_sums.partition_point(...)` without flattening or cloning non-visible segments, and inline click targets use `SmallVec<[(u16, u16, HitTarget); 2]>`.
  - Verified by `ui::onenote_view::tests::incremental_canvas_cache_skips_rebuilds_on_hover_scroll_search_and_reuses_unchanged_blocks`: hover, scroll, and search updates perform **0** block renders while preserving `Arc::ptr_eq` on `segments`; mutating 1 block out of 12 (such as toggling a to-do checkbox) re-renders **1/12** blocks while reusing the other 11 cached blocks, and matches uncached rendering cell-for-cell.
- **Bounded frame pacing & allocation-free layout invalidation**:
  - `FramePacer` (`bitefoundry_tui_chrome::FramePacer`) batches bursts using dual-bounded draining (`BATCH_EVENT_CAP = 4096`, `BATCH_TIME_CAP = 16ms`) with scroll/resize coalescing (`coalesce_pushed_event`).
  - `LayoutSnapshot` is `Copy` (verified by `tui::tests::layout_snapshot_is_copy_and_tracks_active_selection_epoch` and `tui::tests::layout_snapshot_tracks_zoom_and_leader_state`), so per-event layout invalidation checks perform zero heap allocations.
- **Minimal CLI runtime overhead**:
  - `try_fast_help_or_version()` in `src/main.rs` handles `--help` and `--version` before constructing a Tokio runtime or installing a TLS crypto provider.
  - `needs_multi_thread_runtime()` selects `tokio::runtime::Builder::new_current_thread()` for one-shot CLI commands and spawns a multi-thread runtime only for long-lived interactive/server commands (`tui`, `serve`/`api`, `mcp`/`mcp-server`, `daemon run`).

### Reproducible Local Measurement Commands

```sh
# 1. Verify zero-wakeup idle deadline, Copy LayoutSnapshot, and incremental canvas render cache invariants
cargo nextest run --all-targets -E 'test(next_ui_deadline) | test(layout_snapshot) | test(incremental_canvas_cache)'

# 2. Measure stripped release binary size (opt-level="s", lto="fat", codegen-units=1, panic="abort")
cargo build --release --locked
ls -lh target/release/onenote   # or: (Get-Item target\release\onenote.exe).Length

# 3. Observe steady-state idle CPU & RSS of the TUI
# Launch `onenote`, wait ~5s for initial sync to settle, then inspect with `ps -o pid,%cpu,rss,comm` or `Get-Process onenote`.
```

Qualitatively, `onenote` eliminates the Chromium/Electron webview and heavy desktop office runtime overhead by running directly on native Rust, Ratatui cell diffs, bundled SQLite, and streaming Graph XHTML parsing.

---

## 3. Core Design Tradeoffs

| Decision | Chosen Design | Alternative Rejected | Rationale |
| --- | --- | --- | --- |
| **Bidirectional XHTML ↔ Markdown + surgical `PATCH`** | Parse Graph OneNote XHTML (`includeIDs=true`) into structured `OnenoteBlock`s with preserved `element_id` / `raw_html`, and compile checkbox toggles, block edits, and aligned text replacements into targeted `data-id` `PATCH` commands (`src/parser/onenote/`) | Re-uploading full-page HTML on every edit | Preserves OneNote outlines, styles, attachments, and untouched regions on multi-region pages while supporting optimistic conflict checks (`expected_content`). |
| **Local SQLite WAL + 4-reader pool + FTS5** | Bundled SQLite WAL (`PRAGMA journal_mode = WAL`, `synchronous = NORMAL`, `mmap_size = 64 MiB`, `cache_size = -8000`) with a 4-connection reader pool, `onenote_fts` (`trigram` with `unicode61` + `LIKE` fallback), and monotonic `MutationTracker` epochs (`src/storage/`) | External search sidecar or online-only Graph queries | Zero-dependency single binary, instant offline/CJK substring search, concurrent TUI/CLI reads without writer stalls, and protection against stale sync fetches resurrecting deleted pages or reverting local edits. |
| **Incremental canvas render cache** | Thread-local `BlockRenderCache` (`FxHashMap`, LRU half-eviction `1024 → 512`) + `CanvasRenderCache` (`Arc<[CanvasSegment]>` + `prefix_sums` binary search) in `src/ui/onenote_view.rs` | Re-wrapping and re-rendering the entire page `Vec<Line>` on every frame | Keeps scroll, hover, selection changes, and single-block checklist toggles `O(1)` / `O(log S)` while bounding memory across large notebooks. |
| **Budgeted Graph transport & two-lane sync** | Global 4-request concurrency semaphore (`MAX_CONCURRENT_GRAPH_REQUESTS = 4`, below OneNote's 5-request Graph cap), hourly `AutomaticRequestBudget` (340/hr soft, 350/hr hard cap, 40 startup budget), adaptive 2-lane sync (`src/sync.rs`), and optional single-instance IPC daemon (`src/daemon.rs`) | Unbounded parallel polling per notebook/section | Prevents Microsoft Graph OneNote `429` throttling while keeping active page/section navigation responsive and letting multiple TUI instances share one background sync loop. |
| **Crash/size profile & single action registry** | Release profile `opt-level = "s"` + `lto = "fat"` + `strip = "symbols"` + `panic = "abort"`, paired with `TerminalGuard` + panic hook terminal/Kitty cleanup (`src/tui.rs`); static `ONENOTE_ACTIONS` (`ActionRegistry` in `src/ui/action/registry.rs`) cross-checked by `tests/docs_sync.rs` | Unwinding release panics and separate hand-maintained keymaps/docs | Minimizes binary size without leaving terminals stuck in raw/mouse mode on crashes, and eliminates keybinding/CLI/MCP/port documentation drift. |

---

## 4. Explicit Non-Goals

- **No freeform 2D ink, stylus handwriting, or absolute canvas drag-layout**: `onenote` targets structured text, headings, lists, checklists, tables, links, code blocks, and embedded images/attachments rather than freeform vector ink authoring.
- **No Electron or browser engine embedding**: OneNote XHTML is parsed into terminal-native `OnenoteBlock`s (with an interactive `H` HTML inspector for inspecting raw structure) instead of shipping Chromium.
- **No cross-platform desktop COM automation**: Microsoft Graph OneNote v1.0 exposes page `level` as read-only and offers no cross-section move endpoint; `desktop-set-page-level` and `desktop-rename-section` bridge OneNote for Windows COM (`src/desktop.rs`) and are intentionally compiled on Windows only.
- **No forced background auto-updater or telemetry**: `onenote` never silently replaces its own binary in the background and contains no analytics SDKs, crash-report uploads, or phone-home beacons.

---

## 5. Security & Privacy Model

- **Zero telemetry & strict origin boundaries**:
  - Outbound network connections go exclusively to Microsoft Entra ID and Microsoft Graph endpoints (plus GitHub Releases only when the user explicitly runs `onenote update` or `onenote self-update`).
  - `copy-page` / `copy_page` refuses foreign or redirected `Operation-Location` URLs outside the configured Graph origin, and non-idempotent page-creation/copy submissions are never blindly replayed after ambiguous gateway timeouts (`tests/mock_graph_e2e/`).
- **Credential storage & isolated per-account caches (`src/auth/`)**:
  - OAuth tokens are stored in the native OS keychain via `keyring` (Windows Credential Manager, macOS Keychain, Linux Secret Service) with `credentials.json` fallback and explicit external broker opt-ins (`ONENOTE_ACCESS_TOKEN`, `ONENOTE_TOKEN_FILE`, `ONENOTE_TOKEN_REFRESH_CMD`, `ONENOTE_DISABLE_KEYRING=1`).
  - SQLite caches are partitioned per authenticated user identity. For opaque tokens without embedded JWT identity claims, `onenote whoami` records only a token fingerprint → user ID binding under `identity-map/`; local `search` or `--offline` with an unrecorded opaque token fails explicitly with `Unknown identity` rather than silently falling back to an empty shared cache.
- **Enterprise TLS (`src/http.rs`)**:
  - All outbound clients trust bundled Mozilla roots plus the OS native trust store and load corporate inspection CAs from `ONENOTE_EXTRA_CA_PEM` (strict error if unreadable/invalid), `SSL_CERT_FILE`, and `NODE_EXTRA_CA_CERTS` (warnings printed to stderr only so `onenote mcp` stdout stays clean). Certificate verification cannot be disabled.
- **Hardened local HTTP API (`onenote serve`, default `127.0.0.1:8793`, `src/serve.rs`)**:
  - Binds to loopback `127.0.0.1:8793` by default. Non-loopback binds strictly require an API key (`--allow-keyless` is rejected on non-loopback binds).
  - Every route under `/v1/*` and `/onenote/*` requires `Authorization: Bearer <key>` or `x-api-key: <key>`; loopback binds without `--api-key`/`--token` or `ONENOTE_API_KEY` generate a random 32-byte key per run and print it once on stderr.
  - The outermost `guard_request` middleware covers every route (including `/health`): requests whose `Host` header is not a loopback name, the `--bind` value, or an `--allowed-host` receive `421 Misdirected Request` (blocking DNS rebinding); requests carrying an `Origin` header not explicitly listed via `--cors-origin` receive `403 Forbidden` with no wildcard CORS.
- **Safe agent boundaries & intentional destructive confirmation**:
  - Offline reads (`--offline`, `--cached`), MCP `readOnlyHint` annotations, compact-by-default payloads, and optimistic conflict checks (`--expected-content` / `expected_content`) constrain agent blast radius.
  - Irreversible remote page deletion requires intentional friction on every surface: TUI delete (`D` / `Del`) uses `ConfirmFriction::DestructiveUppercaseY` (`Shift+Y` or Korean `Shift+ㅛ`, ignoring `Enter` and lowercase `y`) with structured blast-radius metadata (`src/ui/overlays/confirm.rs`); MCP `delete_page` requires literal `"confirm": true`; CLI `delete` requires `--yes` with `--json` or non-interactive execution.
- **Supply-chain & CI hardening**:
  - Release binaries are built with `cargo auditable` (Linux targets compiled against GLIBC 2.28 via `cargo-zigbuild`) and published with `SHA256SUMS.txt`, GitHub SLSA Build Provenance (`actions/attest-build-provenance`), and npm `--provenance`.
  - Dependencies are audited with `cargo deny` (`.github/workflows/audit.yml`) and pruned with `cargo machete` (`.github/workflows/ci.yml`).
  - All GitHub Actions are pinned to 40-character commit SHAs with minimal `permissions`, enforced by `actionlint`, `pinact`, and `zizmor` (`persona: "pedantic"`) in `.github/workflows/workflow-security.yml`.

---

## 6. Terminal Compatibility Contract

- **Theme & color degradation (`src/ui/theme.rs`)**:
  - Resolution precedence: `NO_COLOR` (non-empty) > `--theme <name>` > persisted `config.theme_name` > `ThemePreset::Auto` (OSC 11 background luminance detection via `bitefoundry-theme`).
  - Supports **14 built-in themes** plus custom `.toml` themes from `~/.config/onenote-cli/themes/` and `~/.config/bitefoundry/themes/`, degrading cleanly across **TrueColor (24-bit)** → **ANSI 256** → **ANSI 16** → **`NO_COLOR`** while preserving OneNote Purple `ONENOTE_BRAND` (`#7719AA` light / `#B565E8` dark) on neutral presets.
- **Synchronized frames**:
  - Frame rendering wraps terminal writes in DEC Mode 2026 (`SyncGuard` from `bitefoundry-tui-chrome`) to prevent partial-frame tearing.
- **Pure ASCII & headless/pipe modes**:
  - `--no-nerd-fonts`, `BITEFOUNDRY_ASCII=1`, or `TERM=dumb` switches chrome icons to pure 7-bit ASCII glyphs.
  - `onenote read -p` (`--print`) and `--pager` render styled ANSI output outside alternate-screen raw mode (emitting 0 ESC bytes when `NO_COLOR=1`).
- **Inline terminal graphics (`src/tui.rs`, `src/img_preview.rs`)**:
  - Probes within an 80ms budget and degrades cleanly across **Kitty** → **iTerm2 (`OSC 1337`)** → **Sixel (`DCS q`)** → **24-bit Unicode Half-Blocks (`▀`)**, with `PixelLayerTracker` erasing stale pixel regions on scroll/resize/overlay transitions and supporting flicker-free in-place Sixel crop updates.
- **Windows ConPTY & mouse reporting**:
  - `ChromeTerminalGuard` snapshots and restores the original Windows console mode before probing graphics capabilities or enabling mouse capture.
  - `is_actionable_key` filters duplicate `KeyEventKind::Release` events emitted by Windows ConPTY.
  - VT SGR mouse reporting (`bitefoundry-tui-mouse`) and focus change reporting (`?1004h`/`?1004l`) provide consistent hover, drag, wheel, and click handling on Windows Terminal, ConPTY, xterm.js, and Unix terminals.
- **Korean 2-beolsik IME normalization**:
  - In non-text command modes, `which-key` leader sequences (`g`, `y`), and confirmation dialogs (`Shift+ㅛ` → `Shift+Y`), Hangul 2-beolsik jamo are normalized to their corresponding ASCII keystrokes (`src/ui/event.rs`, `src/ui/overlays/confirm.rs`), while text-input modes pass Hangul through unmodified.
