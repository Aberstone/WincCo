# AGENTS.md

Engineering rules and architecture reference for coding agents working in WincCo.

## Workspace Architecture

WincCo is a multi-crate Rust workspace with strict layer boundaries enforced by `xtask` (`cargo test -p xtask`):

- `crates/winc-app/src/app/`: Application state, lifecycle, input, Git/LSP/terminal/pair controllers, and layout orchestration. **Never import `crate::view` from `app`** (`app_logic_does_not_reference_the_view`). Write `scroll_line` only through `crate::app::scroll`, and write `focus` only through `App::set_focus`.
- `crates/winc-app/src/layout/`: Pure geometry types and layout math (`Layout`, `layout/pair.rs`). Single source of truth shared by rendering, hit-testing, and window drag exclusion.
- `crates/winc-app/src/view/`: Stateless CPUI rendering (`view/controls.rs`, `view/workspace/`, `view/pair/`). Draws from `App::layout` and records frame hit regions.
- `crates/wincco-pair/`: Dual-agent pair programming kernel — isolated single-worktree three-directory sandbox (`dev-worktree/`, `agent-a/`, `agent-b/`), deterministic RGA CRDT sync engine (`sync.rs`, `crdt.rs`), and dual-agent coordinator (`coordinator.rs`).
- `crates/wincco-agent/`: Cross-platform CLI discovery, process-group / job-object lifecycle management, workspace path confinement, ACP/JSON-RPC transports, and usage telemetry for Codex and Antigravity.
- `crates/winc-i18n/`: Fluent localization bundles. Every user-visible string MUST be added in both `locales/en-US/` and `locales/zh-CN/`.

## UI & Layout Rules

Prefer Winc's proven native layout and control patterns; avoid hardcoded `px` layouts:

1. **`Layout` as the single source of truth**:
   - Compute control rectangles once in `App` layout passes and store them on `crate::layout::Layout` (shared by `view` rendering, mouse hit-testing, and `App::tab_bar_controls()` / `App::caption_controls()` title-bar drag exclusion).
   - Never recompute layout coordinates independently inside `view` draw functions.
2. **Two-stage top-bar placement**:
   - Place window-level chrome (window controls, `pair_button`, left traffic-light / CSD spacing via `traffic_lights_end` and `left_controls_end`) in `App::place_window_controls` (`app/lifecycle/title_bar.rs`).
   - Place per-pane tab-bar controls (`terminal_return`, `preview`, `browser`, `run_file`, `pair_pills`) right-to-left out of `self.layout.tabs` in `App::place_editor_parts` / `take_tab_button` (`app/lifecycle/window.rs`), guarding front-focused-pane-only controls with `self.panes.front.is_none_or(|f| f == self.editor.panes.focused) && !self.panes.drawing_background`.
   - Register every interactive tab-bar control in `App::tab_bar_controls()` (`app/input/mouse/target.rs`) so macOS, Windows, and Linux title-bar dragging never hijacks clicks on it.
3. **Theme tokens, real glyph measurement, and native controls**:
   - Reuse constants from `crate::theme` (`BUTTON`, `TAB_GAP`, `TOP_BAR`, `RADIUS_TAB`, `RADIUS_ROW`, `SETTINGS_GLYPH_PAD`, etc.) instead of ad-hoc magic pixel offsets or arbitrary width clamps.
   - Measure text with real font metrics (`renderer.font_system().measure(Font::ui(...), text)` in `app` or `frame.measure(Font::ui(...), text)` in `view`), falling back to estimation only when `renderer.is_none()` in headless tests — never rely on `chars().count() * factor` heuristics in production.
   - Reuse native controls in `view/controls.rs` (`controls::popup_value` paired with the `start.rs::draw_dropdown` sizing formula `padding = 10.0 + 16.0 + SETTINGS_GLYPH_PAD` + `truncate_end` measured in `app.fonts.ui`; `controls::segment_track` for segmented toggles).
   - When drawing a tinted fill inside an opaque bordered rounded rect, composite an opaque color with `crate::view::workspace::panel::over(bg, tint)` instead of drawing a translucent alpha rect directly over the border fill.

## Coding, Comment & Commit Standards

- Follow `.github/CONTRIBUTING.md`: formal Chinese comments and rustdoc wrapped at 100 columns; keep files within the 1500-line limit enforced by `xtask`.
- Respect workspace lints (`unsafe_code = "deny"` unless narrowly `#[allow(unsafe_code, reason = "...")]` with `// SAFETY:` comments; `clippy::disallowed_methods` for local-only fs access in `winc-app`).
- Commit subjects and PR titles MUST be printable ASCII in `type: subject` format (lowercase `type`, no `(scope)` parentheses, imperative mood; body wrapped at 72 columns; link the issue with `Fixes #N` or `Closes #N`).

## Downstream Trunk & Upstream Rebase Workflow

WincCo maintains a clean, layered downstream fork on top of upstream Winc release tags:

- **Repository & Branch Topology**:
  - `upstream` (`https://github.com/DEEIX-AI/Winc.git`): read-only upstream source. Stable release tags (`v<version>`, e.g. `v0.3.539`) live on `upstream/main`, while `upstream/dev` is upstream's daily trunk.
  - `origin` (`https://github.com/Aberstone/WincCo.git`): WincCo fork repository, with **`co-main`** configured as the GitHub Default Branch (upstream release tag + WincCo layered feature stack). Never use GitHub Web UI "Sync fork" onto `co-main`.
  - **Daily development (`feat/*`, `fix/*`, `perf/*`, `docs/*`)**: cut short-lived topic branches from `co-main` and squash-merge them back into `co-main` via PR (triggering native GitHub `Closes #N` / `Fixes #N` issue closure, with zero force-push during in-cycle iterations).
- **Pluginized Boundary Rule**:
  - Keep custom WincCo logic isolated inside `crates/wincco-agent`, `crates/wincco-pair`, `crates/winc-app/src/{app,view,layout}/pair/`, `crates/winc-app/src/view/settings/pair.rs`, and `crates/winc-i18n/locales/*/pair.ftl`, keeping edits to upstream host files thin and surgical.
- **Upstream Release Rebase SOP (`v<old>` -> `v<new>`)**:
  1. Tag and push an immutable annotated archive tag on current `co-main` (`wincco-v<old>`) before rebasing, preserving full historical PR commits.
  2. Fetch `upstream main --tags` and rebase/fold WincCo's delta onto `v<new>^{}` as a clean 3-layer commit stack (`wincco-agent` -> `wincco-pair` -> `winc-app`/`winc-config`/`winc-i18n` pair integration), avoiding replaying obsolete intermediate commits across large upstream jumps.
  3. Pass all verification commands (`cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test`, `cargo test -p xtask`, `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps`).
  4. Update `origin/co-main` via `git push --force-with-lease origin co-main` (performed ONLY at upstream release upgrade milestones) and sync multi-platform release builds.

### Thin Host Hook Rules

- Upstream `winc-*` host files may only contain 1–3 line delegation hooks into `app/pair/*` (e.g. `app/pair/hooks.rs`), `view/pair/*`, or `view/settings/pair.rs` — never multi-line inline feature bodies.
- Host structs and enums (`Layout`, `Hover`, `Target`, etc.) must aggregate Pair state behind a single wrapper field or variant (`Layout::pair`, `Hover::Pair(PairHover)`, `Target::Pair(PairHover)`) placed at the tail of the declaration to minimize upstream rebase conflicts.

## Required Verification Commands

Run all of the following cleanly before committing or opening a PR:

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo xtask test
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps
```
