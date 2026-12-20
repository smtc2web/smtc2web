# AGENTS.md — smtc2web

Tauri 2 desktop app that reads Windows SMTC / Linux MPRIS2 now-playing media and serves it
over a local HTTP endpoint for OBS browser sources. Vue 3 frontend at repo root, Rust backend
in `src-tauri/`. No macOS media source.

## Setup (do this before anything else)

- Node `26.15.1` (26 LTS) and pnpm `12.16.1` are pinned in `.mise.toml` — run `mise install`. Rust is
  rustup **stable**, not managed by mise.
- `git submodule update --init --recursive` is required. `src-tauri/frontend` is the embedded
  default (Spotify) theme; `.agents/skills/note-skill` is another submodule. Fresh clones that
  skip this will fail typecheck/build or embed an empty theme.
- Linux build needs `libwebkit2gtk-4.1-dev`, `libayatana-appindicator3-dev`, `librsvg2-dev`,
  `libxdo-dev`, `libssl-dev`; Windows needs MSVC tools + WebView2 runtime.
- Installers build requires `cargo-about` (`cargo-about@0.9.3`) because `beforeBuildCommand` is
  `pnpm licenses:generate && pnpm build`.

## Commands

- Frontend only: `pnpm dev` (Vite on 5173, `strictPort`), `pnpm build`, `pnpm typecheck`.
- Full app: `pnpm tauri dev` (alias `pnpm tauri:dev`), `pnpm tauri build` (`pnpm tauri:build`).
- Flatpak: `pnpm flatpak:build` packages the already-built Linux binary via `flatpak-builder`
  into `flatpak/output/*.flatpak` (needs `org.gnome.Platform`/`org.gnome.Sdk` 51).
- Rust (always inside `src-tauri/`): `cargo check`, `cargo clippy -- -D warnings`,
  `cargo test --lib`, `cargo fmt`. Benchmarks via criterion (`cargo bench`).
- Tests are Rust-only (`#[cfg(test)]` modules in `web_server.rs`, `updater.rs`,
  `theme_manager.rs`, `media/collector.rs`, `font.rs`, `dispatch.rs`, `i18n.rs`, `commands.rs`);
  there is no JS test runner.
- CI order is `pnpm install` → `pnpm build` → `cargo check` / `cargo clippy` across 4 targets
  (x86_64/aarch64 × Linux/Windows). Keep the frontend buildable before Rust checks.
- After changing dependencies, run `pnpm licenses:generate` and commit
  `src-tauri/third-party-licenses/` — CI fails on a diff there.

## Where things live

- Rust entrypoints: `src-tauri/src/main.rs` → `smtc2web_lib::run()` → `bootstrap.rs`;
  `lib.rs` owns shared state (`APP_STATE`, `Song`) and module declarations. `commands.rs` holds
  frontend `invoke` commands, merged through `dispatch.rs`.
- Media collection goes through `mediacollector` in `media/collector.rs` (single cross-platform
  poll loop); `media/mod.rs` only keeps the album-art cache and song-id helper.
  `web_server.rs` runs warp on `127.0.0.1:3030` with `/api/now` and theme-switch SSE.
- Frontend entrypoints: `index.html` → `src/boot.ts` (pre-Vue Tauri show handshake) →
  `src/main.ts` → `App.vue` / router / Pinia stores. Window starts hidden (`visible: false`)
  and is shown only after the boot shell is ready.
- Two separate locale systems: frontend `src/i18n/locales/*.json` (vue-i18n, lazy-loaded, only
  `zh-CN` bundled statically) and tray `src-tauri/locales/*.toml` (embedded via `include_str!`
  in `i18n.rs`). Editing tray TOMLs requires a Rust rebuild. Supported codes include both
  `ko-KR` and `ko-KP`, and `en` (not `en-US`).

## Gotchas

- Default theme files in `src-tauri/frontend` are embedded at compile time via `rust_embed`
  (`#[folder = "frontend"]` in `theme.rs`); user-installed themes under
  `<config_dir>/smtc2web/theme/` take precedence. Theme changes need a rebuild to affect the
  embedded copy.
- Flatpak files live in `flatpak/` (manifest, `.desktop`, AppStream metainfo) and are driven by
  `scripts/build-flatpak.mjs`. The manifest runtime version (`51`) is duplicated in the release,
  beta, and snapshot workflows. Flatpak bundles reuse the Tauri-built binary instead of compiling
  inside `flatpak-builder`.
- `app.enableGTKAppId` is enabled in `tauri.conf.json` so the GTK app id equals the identifier
  `com.smtc2web.smtc2web`; `linux_desktop.rs` self-installs a desktop entry with the same name.
  Keep `APP_IDENTIFIER` in `lib.rs`, the Tauri identifier, and the Flatpak app id in sync.
- Inside Flatpak (`FLATPAK_ID`), the in-app updater is disabled (Flatpak manages updates) and Git
  theme installation reports a sandbox-specific error because the runtime has no `git`.
- Release codename has one source of truth: `src-tauri/release-codename.json`, edited with
  `pnpm codename "<name>"`. `build.rs` injects it as `SMTC2WEB_RELEASE_CODENAME`; frontend reads
  it at runtime via the `get_release_codename` command. Never write codenames into locale files
  (an older approach did and caused stale release builds). CI can override via env var.
- Version `1.0.0+beta.4` is duplicated in `package.json`, `tauri.conf.json`, and
  `src-tauri/Cargo.toml` — update all three together. Tags containing `+` or `-` go to
  `beta.yml`; plain `vX.Y.Z` tags go to `release.yml`.
- Linux tray clicks silently fail unless `tray-icon` 0.27 with the `ksni` feature stays aligned
  with Tauri's `tray-icon`; don't bump/duplicate it casually.
- `pnpm-workspace.yaml` pins security-sensitive transitive versions via `overrides`
  (`nanoid@3`, `picomatch@2`, `postcss@8`, `source-map-js`) — don't drop these when updating deps.
- `.agents/skills/README/SKILL.md` says `yarn` — stale; this repo is pnpm-only.
- `opencode.jsonc` enables the `rust-analyzer-mcp` local MCP server.
