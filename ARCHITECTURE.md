# Infomarchy (Rust) — Architecture

Rust rewrite of the `nixfred.infomarchy` Omarchy plugin (QML + Bun/TypeScript) as one standalone
binary: **collector + desk/overlay UI + IPC** on `iced 0.14` / `iced_layershell 0.19.1` / `wgpu`
(Vulkan). Static wallpapers only. Live Omarchy dark theme. Full parity with upstream **plus Nathan's
local customizations** (SWARM BOARD, headless lanes, PROCESSES · BTOP + NVTOP, UPSTAIRS MACHINE,
dual-GPU MACHINE, `sessionsSnapshot` with `swarms`).

| | |
|---|---|
| Branch / worktree | `rust-rewrite` @ `/home/nathan/Projects/infomarchy-rust` (worktree of the plugin repo) |
| Reference code | commit `1c80f70` *"Capture current Infomarchy baseline with local customizations"* — the TS/QML sources at the repo root are the parity reference; **never edit them** |
| Live plugin | `/home/nathan/.config/omarchy/plugins/nixfred.infomarchy` — **do not touch** (running on Nathan's desk) |
| Specs | `BACKEND_SPEC.md`, `UI_SPEC.md` (+ `spec_*.md`) in `~/.gemini/antigravity-cli/brain/96dc8c81-bfd1-4dac-8f46-dbac2bed5015/scratch/` — the parity contract; read the section for your files before coding |
| Golden screenshot | `…/96dc8c81-…/.user_uploaded/uploaded_media_1798493897045.jpg` (Nathan's live desk, DP-3 2560×1440) |

---

## 1. Toolchain & verified dependencies

Rust **1.100.0**, edition **2024**, resolver 3. Verified 2026-12-28 with `cargo check` *and* a full
`cargo build` of an `iced_layershell` daemon using Background + Overlay surfaces, `Canvas`, `image`,
transparent style and every crate below (`Cargo.lock` committed).

| Crate | Version | Features / notes |
|---|---|---|
| `iced` | 0.14.0 | `default-features=false`, `wgpu tiny-skia crisp wayland web-colors canvas image svg tokio advanced lazy` (cosmic-text 0.15 via iced_graphics) |
| `iced_layershell` | 0.19.1 | waycrate/exwlshelleventloop; `build_pattern::daemon` + `#[to_layer_message(multi)]` |
| `tokio` | 1.55 | rt-multi-thread, macros, sync, time, process, fs, net, io-util, signal |
| `serde` / `serde_json` | 1.0.230 / 1.0.157 | json `preserve_order` (dashboard.json key order matters) |
| `indexmap` | 2 | serde |
| `toml` | 1.2 | shell.toml |
| `chrono` | 0.4.46 | std, clock, serde (DST-safe local-day math) |
| `rusqlite` | 0.44 | `bundled` (opencode DB, history) |
| `reqwest` | 0.13 | `default-features=false`, `json rustls` (GitHub/Gitea/Ollama/ext-IP) |
| `notify` | 9 | theme/wallpaper/dashboard.json watching |
| `procfs` | 0.18 | /proc |
| `nix` | 0.32 | signal process user fs socket |
| `image` | 0.25.10 | png jpeg webp gif bmp (wallpaper decode + cover crop, preview blur) |
| `zbus` / `notify-rust` | 5.19 / 4.19 | tokio / `z` — zbus 5 so it is shared with notify-rust (no duplicate zbus) |
| `clap` | 4.6 | derive |
| `regex`, `anyhow`, `thiserror`, `tracing`, `tracing-subscriber`, `futures`, `tempfile` | latest | |

### Dependency pins (important)

* **`winit-core` and `winit-common` must stay at `0.31.0-beta.2` in `Cargo.lock`.** `0.31.0-beta.5`
  (what `cargo update` picks) breaks `iced_exdevtools 0.19.1` (`NativeKeyCode` became
  `#[non_exhaustive]` → E0004). If `cargo update` ever bumps them:
  `cargo update -p winit-core --precise 0.31.0-beta.2 && cargo update -p winit-common --precise 0.31.0-beta.2`.
* Do not run a bare `cargo update` in Wave 2. Add deps only via `[workspace.dependencies]` (post on the board first).
* `[workspace.lints.cargo] unused_dependencies = "allow"` is temporary: every crate declares its full
  dependency set now so Wave 2 never edits a shared `Cargo.toml`. Remove it at integration.

---

## 2. Workspace layout & crate boundaries

```
Cargo.toml                    workspace (deps, lints, profiles)        — architect
crates/
  infomarchy-core/            schema + settings + theme + IPC + redact — architect (frozen)
  infomarchy-collect/         Snapshot producer                        — Group A + Group B
  infomarchy-actions/         side effects + IPC transport             — actions worker
  infomarchy-ui/              iced_layershell desk + overlay           — ui-shell / ui-cards / ui-charts
  infomarchy/                 the `infomarchy` binary (daemon + CLI)   — architect (integration)
packaging/                    infomarchy.service, HYPRLAND.md
*.ts *.qml pricing.json …     TypeScript/QML reference (read-only)
```

Dependency graph (no cycles; cards/charts never import shell):

```mermaid
flowchart LR
  core["infomarchy-core"]
  collect["infomarchy-collect"] --> core
  actions["infomarchy-actions"] --> core
  ui["infomarchy-ui"] --> core
  ui --> actions
  bin["infomarchy (bin)"] --> collect
  bin --> actions
  bin --> ui
```

### 2.1 Runtime model

```mermaid
flowchart TB
  subgraph rt["tokio runtime thread"]
    loop["collector_loop: Engine::tick every 3 s / 16 s / paused"]
    ipc["IPC server: XDG_RUNTIME_DIR/infomarchy.sock"]
    tw["theme_watch: inotify omarchy/current"]
  end
  subgraph main["main thread: iced_layershell daemon"]
    app["shell::App (update/view)"]
  end
  loop -- "watch<Arc<Snapshot>>" --> app
  ipc -- "mpsc<IpcRequest> + oneshot reply" --> app
  tw -- "mpsc<ThemeEvent>" --> app
  app -- "mpsc<CollectorControl>" --> loop
  app -- "Task::perform(actions::execute)" --> act["infomarchy-actions"]
  cli["infomarchy msg/verbs"] -- "JSON line" --> ipc
```

* Wayland needs the main thread → the UI runs there; everything async lives on a separate tokio runtime thread
  (`crates/infomarchy/src/daemon.rs`). iced's own `tokio` executor runs `Task::perform` futures (actions).
* Channels reach iced through `shell/bridge.rs` (process-global `OnceLock`, because
  `Subscription::run` takes `fn` pointers).
* The collector is a long-lived `Engine` (in-memory baselines) but **still persists the TS-compatible
  files** (`prev-rs.json`, `swarm-board-cache.json`, `github-activity.json`, `gitea-activity.json`,
  `repostate-cache.json`) via `util::write_private_state_file` (0600, atomic, O_NOFOLLOW).
  `INFOMARCHY_STATE_DIR=/tmp/x` isolates a dev daemon from the live QML plugin's state.

### 2.2 `infomarchy-core` (frozen)

| File | Contents |
|---|---|
| `snapshot.rs` | `Snapshot { ts, hypr_lua, host, user, machine, ai, upstairs?, demo }`, `AiState` (sessions, projects, workspaces, attention, events, collisions, counts, providers, usage, usage_days, heatmap, github, gitea, recent, recent_truncated, swarms), `headless_lanes()`, `from_ts_frames()` (TS chunk protocol), `limits` (512-char strings, 1024 arrays, 1000 recent) |
| `session.rs` | `AiSession` (every TS session field), `SessionHost`/`HostKind` (herdr/boomux/tmux/background), `WindowRef`, `SessionResources`, `GitState`, `RepoChanges`, `CiState`, `HeadlessLane`, `event_id()` |
| `repo.rs` | `RepoHealth`, `AgentRef`, `WorkspaceGroup`, `RepoCollision` |
| `providers.rs` | `ProviderCount`, `ProvidersState`, `ProviderHistory`, `CodexThread`, `GrokBotState/Entry`, `LocalAiState`, `LoadedModel`, `OllamaModel` |
| `usage.rs` | `UsageLimits = IndexMap<String, ProviderUsage>`, `ModelShare`, `UsageLimit` (+forecast), `TokenUsage`, `RecentDay`, `UsageValue` |
| `heatmap.rs` | `ActivityHeatmap` + `HeatCell` (`[n,{provider:n}]`), `ForgeHeatmap` (= `GitHubHeatmap` = `GiteaHeatmap`) + `ForgeCell` (`[n,{kind:n},{repo:n}]`), 168-cell helpers |
| `machine.rs` | `MachineStats` (cpu, mem, disks, net, ping, battery, gpu, gpus, temp, uptime, external_ip, procs, gpu_procs, cpu_detail) + `PrevState` (prev-<id>.json) |
| `swarm.rs` | `SwarmBoardState { live ≤2, more }`, `Swarm`, `SwarmCounts`, `SwarmThread`, `SwarmMember`, `MemberState`, `SwarmPost` |
| `upstairs.rs` | `UpstairsState`/`UpstairsStats` (+gpu, jobStats, temps, cpuCap; unknown keys kept in `extra`), `is_stale/is_up` |
| `needs_you.rs` | `NeedsYouSignal`, `SignalKind`, `NeedsYouSummary` |
| `notification.rs` | `NotificationEvent`, `Urgency`, `TrackedSession` |
| `recent.rs` | `RecentTask` (+`pin_key()`) |
| `settings.rs` | `DashboardSettings` — `dashboard.json` v4 loaded field-by-field exactly like `InfoSettings.applyConfig()`, saved like `persist()` (prune snoozes / 200 pins / 64 seen), unknown keys preserved; `SECTION_DEFINITIONS` (14 chips, strip order), `EXTENSION_SECTIONS` (`lanes`, default **off**), `normalized_order`, `normalize_ollama_host`, `in_quiet_hours` |
| `theme.rs` | `OmarchyTheme` (colors.toml regex parse + role fallbacks, shell.toml font/spacing scale, provider colours, derived tokens `card_bg/card_border/text_dim/text_faint/...`), `Rgba`, `font`/`spacing` tokens |
| `ipc.rs` | `IpcCommand` (every verb of UI_SPEC §6.3), `IpcResponse`, `Toggle`, `parse_bool` |
| `action.rs` | `ActionRequest` (focus window/session/swarm, stop/end/resume/attach, copy, preview, ollama load/unload, open path/url, notify, wallpaper selector), `ActionResult` |
| `redact.rs` | verbatim `redactCredentials` (11 rules), `safe_prompt`, `ui_string`, `home_relative`, `privacy_prompt` |
| `paths.rs` | state dir (`INFOMARCHY_STATE_DIR` › `XDG_STATE_HOME` › `~/.local/state`)/infomarchy, socket, demo marker, `~/.local/state/omarchy/current` (hard-coded `$HOME`, not XDG — UI_SPEC §2.1), agy dir |

All snapshot structs are `#[serde(rename_all = "camelCase", default)]`, so **TS snapshots
deserialize unchanged** and `infomarchy snapshot --json` is a drop-in for `bun collector.ts`.
`tests/fixtures/demo-snapshot.json` is real `bun collector.ts --demo` output (sanitized; safe to commit).
Never commit a live capture — use `INFOMARCHY_REAL_SNAPSHOT=/path cargo test -p infomarchy-core`.

**Changing core:** post on the board (`@architect core change: …`) first. Additive fields with
`#[serde(default)]` are fine; renames/removals are not.

---

## 3. Wave 2 file-ownership map

Each worker owns **only** the files listed. Shared/frozen files: ask on the board. Everyone may add
tests inside their own files/dirs. Nobody edits the TS/QML reference files or root `Cargo.toml`.

| Worker | Owns (create/modify freely) | Reads (don't edit) | Parity source |
|---|---|---|---|
| **collect-sessions** (Group A) | `crates/infomarchy-collect/src/sessions/**`, the body of `ProcTable::scan` in `proc_table.rs` (call `sessions::procfs::scan_proc_table`) | `context.rs`, `util.rs`, `data/headless_lanes.rs` (call `is_headless_agent`) | BACKEND_SPEC §2, §2.3–2.7, §3.1–3.2, §4; spec_ctests A–G; `collector.ts` `scanProcs`…`attachStaleness` |
| **collect-data** (Group B) | `crates/infomarchy-collect/src/data/**`, `engine.rs` | `context.rs`, `util.rs`, `proc_table.rs`, `sessions/mod.rs` signatures | BACKEND_SPEC §1.1, §2.2, §2.8, §3, §5, §6, §7, §9; App. A, B; `swarm-board.ts`, `github-activity.ts`, `gitea-activity.ts`, `history-time.ts`, `ai-ops.ts`, `notification-events.ts` |
| **actions** | `crates/infomarchy-actions/src/**` except `ipc/**`, `settings_store.rs` | core | BACKEND_SPEC App. B; spec_actions.md; `herdr-focus.ts` (**with** Nathan's `[\x00-\x1f\x7f\s]` fix), `window-preview.ts`, `ollama-control.ts`, `stop-/resume-session.ts`, `copy-text.ts` |
| **ui-shell** | `crates/infomarchy-ui/src/shell/**`, `src/widgets/**` | `common.rs`, cards/charts public fns | UI_SPEC §1–4, §6–8 |
| **ui-cards** | `crates/infomarchy-ui/src/cards/**` | `common.rs`, `widgets/**` | UI_SPEC §5.1–5.3, §5.6, §5.12–5.13 |
| **ui-charts** | `crates/infomarchy-ui/src/charts/**` | `common.rs`, `widgets/**` | UI_SPEC §5.4–5.5, §5.7–5.11 |
| **architect / integrator** | root `Cargo.toml`, `Cargo.lock`, `crates/infomarchy-core/**`, `crates/infomarchy/**`, `collect/{lib,context,util}.rs`, `proc_table.rs` (struct), `actions/{ipc/**,settings_store.rs}`, `ui/{lib,common}.rs`, `ARCHITECTURE.md`, `packaging/**` | | |

Optional split if Group B is too big: **B1** = `swarm_board`, `headless_lanes`, `history/**`, `heatmap`,
`usage`, `pricing`; **B2** = `github`, `gitea`, `repo_health`, `local_ai`, `machine`, `upstairs`,
`needs_you`, `notifications`, `scheduler`, `demo`, `engine.rs`.

### 3.1 Interfaces between workers (already compiled & frozen)

**Collector pipeline** (`engine.rs`, mirrors `runCollector()`): `ProcTable::scan` → join!(
`data::machine::collect_machine`, `sessions::collect_sessions`, `data::local_ai::collect_ollama`,
`data::github::collect_github`, `data::gitea::collect_gitea`) → `data::swarm_board::collect_swarms` →
`data::history::collect_history` → `sessions::infer_session_ids_from_recent` →
`data::headless_lanes::attach_headless_activity` → clear attention on busy →
`sessions::attach_session_topics` → `sessions::staleness::attach_staleness` →
`sessions::topics::refine_session_topics` → `data::repo_health::attach_repo_state` →
`data::notifications::derive_events` → `data::history::link_recent_to_live` → `data::usage::collect_usage`
→ assemble `Snapshot`. Every stage is infallible (degrade to defaults; log with `tracing`).
Group B may reorder/extend `engine.rs`; Group A must keep the `sessions::*` signatures (or agree a change on the board).

**UI contract** (`ui/src/common.rs`): cards/charts expose `view_*(state, ViewCtx) -> Element<'_, Msg>`
and `update(state, Msg, &ViewCtx) -> Effect`. `Effect` = `Action(ActionRequest)` | `Settings(SettingsChange)`
| `ProjectFilter` | `Refresh` | `CloseOverlay` | `Batch`. The shell maps `Message::Cards(cards::Msg)` /
`Message::Charts(charts::Msg)`, applies effects, persists settings, executes actions. Shared visual
components live in `widgets/` (card, tag, meter, status_dot, elide_*; `MONO`/`MONO_BOLD` fonts).

**IPC** (`core::ipc` + `actions::ipc`): newline-delimited JSON over `$XDG_RUNTIME_DIR/infomarchy.sock`
(0600). One request → one response. The shell answers every `IpcCommand` in `shell::App::handle_ipc`.

---

## 4. iced 0.14 / iced_layershell 0.19.1 patterns (verified)

```rust
// Multi-surface daemon. Desk: StartMode::AllScreens on Layer::Background (one surface per output,
// hotplug-aware). Overlay: created on demand with NewLayerShell, removed with RemoveWindow.
daemon(move || App::boot(opts.clone()), move || namespace.clone(), App::update, App::view)
    .style(App::style)          // transparent background_color; we paint theme bg + wallpaper ourselves
    .theme(App::theme)          // fn(&App, Id) -> Option<Theme>  (Theme::custom from OmarchyTheme)
    .subscription(App::subscription)
    .settings(Settings { layer_settings: LayerShellSettings {
        anchor: Anchor::Top | Anchor::Bottom | Anchor::Left | Anchor::Right,
        layer: Layer::Background, exclusive_zone: -1,
        keyboard_interactivity: KeyboardInteractivity::None,
        start_mode: StartMode::AllScreens,
        size: Some((0, 0)),      // REQUIRED: daemon() panics without a size unless StartMode::Background
        ..Default::default() },
        default_font: widgets::MONO, ..Default::default() })
    .run()

#[to_layer_message(multi)]           // adds NewLayerShell{settings,id}, RemoveWindow(id),
#[derive(Debug, Clone)]              // KeyboardInteractivityChange{id,..}, AnchorSizeChange{..}, ...
enum Message { … }

// Overlay surface
Task::done(Message::NewLayerShell { id, settings: NewLayerShellSettings {
    layer: Layer::Overlay, anchor: all four, exclusive_zone: Some(-1),
    keyboard_interactivity: KeyboardInteractivity::Exclusive,
    output_option: OutputOption::Active,           // or OutputName(name) per output
    namespace: Some("infomarchy-overlay".into()), ..Default::default() } })
```

Gotchas:
* `daemon()` **asserts `layer_settings.size.is_some()` unless `StartMode::Background`** — use
  `size: Some((0, 0))` with all four anchors (fill the output). Verified live 2026-12-28: one desk surface
  per output (DP-1 1440×2560, DP-3 2560×1440, DP-2 640×480), overlay open/close over IPC, wgpu on
  **Vulkan / RTX 2070 SUPER** (alpha mode PreMultiplied).
* Builder callbacks must be **named fns/methods**, not closures with elided lifetimes (closures like
  `|_s, _id| …` fail "implementation of FnOnce is not general enough").
* `view(&self, id)` is called for every surface; ids not in `surfaces.overlays` are desk surfaces.
* No text ellipsis in iced 0.14 → `widgets::elide_*` (monospace char count, advance 0.6 em).
* Spaces: `iced::widget::space()`, `space::horizontal()`; images: `image(handle).content_fit(Cover).opacity(a)`.
* Heatmaps/trend: `canvas::Program` + `canvas::Cache`; clear only on data/hover/palette change.
* Animation: `iced::time::every(33ms)` subscribed **only while something animates**; ≈0 % idle CPU target.
* Channels into iced: `Subscription::run(fn() -> impl Stream)` reading the `bridge` `OnceLock`.

---

## 5. Decisions

1. **Background-layer ownership (UI_SPEC §1.1 blocker):** production = option (a). Rust owns
   `Layer::Background` (namespace `omarchy-background`) and paints theme bg + cover-cropped static wallpaper
   (opacity 0.32, 1.0 when SUPER+I hides the cards). At cutover Nathan disables the `nixfred.infomarchy`
   and stock `omarchy.background` plugins in `~/.config/omarchy/shell.json`; theme changes arrive via
   inotify on `~/.local/state/omarchy/current/` (not the omarchy-shell IPC). For development next to
   the live QML desk use `infomarchy daemon --layer bottom` (namespace `infomarchy-desk`).
2. **Headless lanes** keep QML parity (session cards, Upstairs job rows, GPU holder). The optional
   HEADLESS LANES card (UI_SPEC §5.13) ships as Rust extension section `lanes`, **default off**, so
   Nathan's layout is 1:1.
3. **`sessionsSnapshot` includes `swarms`** (fixes the failing TS test noted in BACKEND_SPEC finding 1).
4. Video/stream/audio wallpaper paths and `videoAudio` are out of scope (kept only for dashboard.json round-trip).
5. The upstairs poller stays external; Rust reads `upstairs.json` read-only.
6. Rust instance id `rs` → `prev-rs.json`; never writes the QML's `prev-bg.json` / `prev-overlay.json`.
7. Hyprland ≥ 0.56 Lua dispatch (`hyprctl dispatch 'hl.dispatch(...)'`) detected once via `hyprctl version -j`.

---

## 6. Build, test, run

```sh
cd /home/nathan/Projects/infomarchy-rust
cargo check --workspace --all-targets          # must stay clean (no errors, no warnings)
cargo test --workspace                         # all crates; UI tests are pure (no Wayland needed)
cargo clippy --workspace --all-targets         # warn-level; keep it quiet in your files
cargo test -p infomarchy-collect               # per-crate while iterating
INFOMARCHY_REAL_SNAPSHOT=/tmp/real.json cargo test -p infomarchy-core   # optional live-capture check

cargo run -p infomarchy -- snapshot --direct   # one in-process collection → JSON (no daemon)
cargo run -p infomarchy -- snapshot --demo     # demo snapshot
cargo run -p infomarchy -- daemon --layer bottom [--demo]      # dev desk next to the QML plugin
INFOMARCHY_STATE_DIR=/tmp/im cargo run -p infomarchy -- daemon --layer bottom   # isolated state
cargo run -p infomarchy -- daemon --headless   # collector + IPC only (SSH testing)
infomarchy msg overlay toggle | dashboard toggle | privacy toggle | section procs off | refresh
infomarchy toggle-overlay | toggle-visible | demo on | theme-reload | snapshot --json | sessions-snapshot | ping | quit
cargo build --release                          # thin LTO, codegen-units=1
```

Wave 2 rules of the road:
* Port the **behaviour and test invariants** (BACKEND_SPEC §11 / App. A.4 / spec_ctests / UI_SPEC),
  as Rust unit tests in your own files. Tests that grep TS source (`[SRC]`) → port the behaviour.
* Never read `/proc/<pid>/environ` beyond the whitelisted multiplexer vars; never for headless agents.
* No shell (`sh -c`) with user/derived strings; every subprocess via `util::run_cmd` (argv + deadline).
* Every pid action re-verifies `/proc/<pid>/stat` start time + argv (`actions::pidcheck`).
* State files: `util::write_private_state_file` (0600 atomic). Never commit state files, secrets, or `*.bak_*`.
* Keep `cargo check --workspace --all-targets` and `cargo test --workspace` green before posting `[done]`.
* Packaging: `packaging/infomarchy.service` (systemd user unit) and `packaging/HYPRLAND.md` (binds, cutover, rollback).
