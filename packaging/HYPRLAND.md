# Hyprland / Omarchy integration

## Keybinds (`~/.config/hypr/bindings.lua`)

Replace the two QML-plugin binds (today L32-33) **only at cutover**:

```lua
o.bind("SUPER + D",   "Infomarchy: AI info desk",               "infomarchy msg overlay toggle")
o.rebind("SUPER + I", "Infomarchy: toggle wallpaper dashboard", "infomarchy msg dashboard toggle")
-- optional (new): privacy toggle from anywhere
o.bind("SUPER + SHIFT + I", "Infomarchy: privacy", "infomarchy msg privacy toggle")
```

## Cutover from the QML plugin (Nathan runs this; nothing here is automatic)

1. `cargo install --path crates/infomarchy` (or `cargo build --release` and copy `target/release/infomarchy` to `~/.cargo/bin`).
2. In `~/.config/omarchy/shell.json` disable the `nixfred.infomarchy` plugin **and** the stock
   `omarchy.background` plugin — the Rust desk owns `Layer::Background` and paints the static wallpaper
   itself (UI_SPEC §1.1 option (a)). `omarchy-theme-set`'s `background themeTransition` IPC then reaches
   nobody; the Rust daemon file-watches `~/.local/state/omarchy/current/` instead.
3. `cp packaging/infomarchy.service ~/.config/systemd/user/ && systemctl --user enable --now infomarchy`.
4. Swap the binds above; `hyprctl reload`.
5. Update `~/.local/bin/game-mode-watch` (lines 36–45) so Steam game-mode still pauses/restores the
   Rust desk after disabling the QML plugin:
   - `was=$(omarchy-shell infomarchy getDashboardVisible 2>/dev/null)` → `was=$(infomarchy msg dashboard get 2>/dev/null)`
   - `omarchy-shell -q infomarchy setDashboardVisible false` → `infomarchy msg dashboard set off >/dev/null 2>&1`
   - `omarchy-shell -q infomarchy setDashboardVisible true` → `infomarchy msg dashboard set on >/dev/null 2>&1`

Rollback: `systemctl --user disable --now infomarchy`, re-enable the plugins in `shell.json`, restore binds and `game-mode-watch`.

## Development next to the live QML desk

```sh
cargo run -p infomarchy -- daemon --layer bottom      # draws above omarchy-shell's wallpaper
cargo run -p infomarchy -- daemon --demo --layer bottom
infomarchy msg overlay toggle                         # or: infomarchy toggle-overlay
infomarchy snapshot --direct | jq .ai.swarms          # one in-process collection, no daemon
```

The Rust daemon writes rate baselines to `prev-rs.json` and never touches the QML instance's
`prev-bg.json` / `prev-overlay.json`. It shares `dashboard.json` (same v4 schema, same pruning rules).
