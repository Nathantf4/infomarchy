//! CLI surface. Every verb except `daemon` and `snapshot --direct` talks to
//! the running daemon over `$XDG_RUNTIME_DIR/infomarchy.sock`.

use clap::{Args, Parser, Subcommand, ValueEnum};
use infomarchy_core::ipc::{parse_bool, IpcCommand, Toggle};

#[derive(Debug, Parser)]
#[command(name = "infomarchy", version, about = "AI operations desk for Omarchy")]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Debug, Clone, Copy, Default, ValueEnum, PartialEq, Eq)]
pub enum LayerArg {
    /// Own the wallpaper layer (production; disable omarchy-shell's background plugin).
    #[default]
    Background,
    /// Above omarchy-shell's wallpaper (development next to the QML plugin).
    Bottom,
}

#[derive(Debug, Clone, Default, Args)]
pub struct DaemonArgs {
    /// Desk layer.
    #[arg(long, value_enum, default_value_t = LayerArg::Background)]
    pub layer: LayerArg,
    /// Layer-shell namespace for desk surfaces.
    #[arg(long)]
    pub namespace: Option<String>,
    /// Start with demo data.
    #[arg(long)]
    pub demo: bool,
    /// Run the collector + IPC only (no UI; for testing over SSH).
    #[arg(long)]
    pub headless: bool,
}

/// `toggle|on|off|get` operand.
#[derive(Debug, Clone, Copy, Default, ValueEnum, PartialEq, Eq)]
pub enum Op {
    #[default]
    Toggle,
    #[value(alias = "open")]
    On,
    #[value(alias = "close")]
    Off,
    Get,
}

impl From<Op> for Toggle {
    fn from(o: Op) -> Self {
        match o {
            Op::Toggle => Toggle::Toggle,
            Op::On => Toggle::Set(true),
            Op::Off => Toggle::Set(false),
            Op::Get => Toggle::Get,
        }
    }
}

#[derive(Debug, Clone, Subcommand)]
pub enum Command {
    /// Run the desk + overlay daemon (default).
    Daemon(DaemonArgs),
    /// SUPER+D: overlay toggle|on|off|get.
    Overlay { #[arg(value_enum, default_value_t = Op::Toggle)] op: Op },
    /// Alias: overlay toggle.
    ToggleOverlay,
    /// SUPER+I: cards on/off (dashboard toggle|on|off|get).
    Dashboard { #[arg(value_enum, default_value_t = Op::Toggle)] op: Op },
    /// Alias: dashboard toggle.
    ToggleVisible,
    /// Privacy mode toggle|on|off|get.
    Privacy { #[arg(value_enum, default_value_t = Op::Toggle)] op: Op },
    /// Collect now.
    Refresh,
    /// Demo data toggle|on|off|get.
    Demo { #[arg(value_enum, default_value_t = Op::Toggle)] op: Op },
    /// Re-read theme + wallpaper.
    ThemeReload,
    /// Section chip: `section <id> [toggle|on|off|get]`.
    Section { id: String, #[arg(value_enum, default_value_t = Op::Toggle)] op: Op },
    /// Wallpaper opacity under the cards (0..1, runtime only).
    WallpaperOpacity { value: f32 },
    /// Background: `refresh`, `selector`, or `set <path>`.
    Background { verb: String, path: Option<String> },
    /// Desktop notifications toggle|on|off|get.
    Notifications { #[arg(value_enum, default_value_t = Op::Toggle)] op: Op },
    /// Quiet hours toggle|on|off|get.
    QuietHours { #[arg(value_enum, default_value_t = Op::Toggle)] op: Op },
    /// Print the current snapshot (`--direct`/`--demo` collects in-process, no daemon).
    Snapshot {
        #[arg(long, default_value_t = true)]
        json: bool,
        #[arg(long)]
        demo: bool,
        #[arg(long)]
        direct: bool,
    },
    /// Nathan's sessions snapshot `{ts, sessions, visibleSessions, swarms, quietMinutes, upstairs}`.
    SessionsSnapshot,
    /// Is the daemon alive?
    Ping,
    /// Stop the daemon.
    Quit,
    /// Raw verb form (`infomarchy msg overlay toggle`), for Hyprland binds.
    Msg { words: Vec<String> },
}

fn to_ipc(cmd: Command) -> anyhow::Result<IpcCommand> {
    Ok(match cmd {
        Command::Overlay { op } => IpcCommand::Overlay { op: op.into() },
        Command::ToggleOverlay => IpcCommand::Overlay { op: Toggle::Toggle },
        Command::Dashboard { op } => IpcCommand::Dashboard { op: op.into() },
        Command::ToggleVisible => IpcCommand::Dashboard { op: Toggle::Toggle },
        Command::Privacy { op } => IpcCommand::Privacy { op: op.into() },
        Command::Refresh => IpcCommand::Refresh,
        Command::Demo { op } => IpcCommand::Demo { op: op.into() },
        Command::ThemeReload => IpcCommand::ThemeReload,
        Command::Section { id, op } => IpcCommand::Section { id, op: op.into() },
        Command::WallpaperOpacity { value } => IpcCommand::WallpaperOpacity { value },
        Command::Background { verb, path } => match (verb.as_str(), path) {
            ("refresh", _) => IpcCommand::BackgroundRefresh,
            ("selector", _) => IpcCommand::BackgroundSelector,
            ("set", Some(p)) => IpcCommand::BackgroundSet { path: p },
            _ => anyhow::bail!("usage: background refresh|selector|set <path>"),
        },
        Command::Notifications { op } => IpcCommand::Notifications { op: op.into() },
        Command::QuietHours { op } => IpcCommand::QuietHours { op: op.into() },
        Command::Snapshot { .. } => IpcCommand::Snapshot,
        Command::SessionsSnapshot => IpcCommand::SessionsSnapshot,
        Command::Ping => IpcCommand::Ping,
        Command::Quit => IpcCommand::Quit,
        Command::Msg { words } => parse_msg(&words)?,
        Command::Daemon(_) => anyhow::bail!("daemon is not an IPC verb"),
    })
}

fn op_word(w: Option<&String>) -> Toggle {
    match w.map(String::as_str) {
        None | Some("toggle") => Toggle::Toggle,
        Some("get") => Toggle::Get,
        Some("open") => Toggle::Set(true),
        Some("close") => Toggle::Set(false),
        Some(v) => Toggle::Set(parse_bool(v.strip_prefix("set ").unwrap_or(v))),
    }
}

/// UI_SPEC §6.3 verb table.
pub fn parse_msg(words: &[String]) -> anyhow::Result<IpcCommand> {
    let w0 = words.first().map(String::as_str).unwrap_or("");
    let rest = &words[words.len().min(1)..];
    let op = || op_word(rest.iter().find(|w| *w != "set"));
    Ok(match w0 {
        "overlay" => IpcCommand::Overlay { op: op() },
        "dashboard" => IpcCommand::Dashboard { op: op() },
        "privacy" => IpcCommand::Privacy { op: op() },
        "refresh" => IpcCommand::Refresh,
        "demo" => IpcCommand::Demo { op: op() },
        "theme-reload" => IpcCommand::ThemeReload,
        "notifications" => IpcCommand::Notifications { op: op() },
        "quiet-hours" => IpcCommand::QuietHours { op: op() },
        "hide-quiet" => IpcCommand::HideQuiet { op: op() },
        "quiet-minutes" => IpcCommand::QuietMinutes { value: rest.iter().find_map(|w| w.parse().ok()) },
        "ollama-host" => IpcCommand::OllamaHost { value: rest.iter().find(|w| *w != "set" && *w != "get").cloned() },
        "wallpaper-opacity" => {
            let value = rest
                .first()
                .and_then(|v| v.parse::<f32>().ok())
                .filter(|v| v.is_finite())
                .ok_or_else(|| anyhow::anyhow!("usage: wallpaper-opacity <0..1>"))?;
            IpcCommand::WallpaperOpacity { value }
        }
        "background" => match rest.first().map(String::as_str) {
            Some("set") => IpcCommand::BackgroundSet { path: rest.get(1).cloned().unwrap_or_default() },
            Some("selector") => IpcCommand::BackgroundSelector,
            _ => IpcCommand::BackgroundRefresh,
        },
        "section" => {
            // section <id> [toggle|on|off|get] · section set <id> <bool> · section toggle <id>
            let verbs = ["set", "toggle", "get"];
            let lead = rest.first().filter(|w| verbs.contains(&w.as_str()));
            let args: Vec<&String> = rest.iter().skip(usize::from(lead.is_some())).collect();
            let id = args.first().map(|s| (*s).clone()).unwrap_or_default();
            let op = match (lead.map(String::as_str), args.get(1)) {
                (Some("toggle"), _) => Toggle::Toggle,
                (Some("get"), _) => Toggle::Get,
                (_, Some(v)) => op_word(Some(v)),
                (Some("set"), None) => Toggle::Set(true),
                _ => Toggle::Toggle,
            };
            IpcCommand::Section { id, op }
        }
        "geometry" => IpcCommand::Geometry,
        "sessions-snapshot" => IpcCommand::SessionsSnapshot,
        "snapshot" => IpcCommand::Snapshot,
        "ping" => IpcCommand::Ping,
        "quit" => IpcCommand::Quit,
        other => anyhow::bail!("unknown verb `{other}`"),
    })
}

/// Send one command to the daemon and print the response.
pub fn client(cmd: Command) -> anyhow::Result<()> {
    let ipc = to_ipc(cmd)?;
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let resp = rt
        .block_on(infomarchy_actions::ipc::send(&infomarchy_core::paths::socket_path(), &ipc))
        .map_err(|e| anyhow::anyhow!("infomarchy daemon not reachable ({e}); start it with `infomarchy daemon`"))?;
    if !resp.ok {
        anyhow::bail!(resp.error.unwrap_or_else(|| "failed".into()));
    }
    if let Some(data) = resp.data {
        println!("{}", if data.is_string() { data.as_str().unwrap_or_default().to_owned() } else { data.to_string() });
    }
    Ok(())
}

/// `snapshot --direct`: collect once in-process (replacement for `bun collector.ts`).
pub fn snapshot_direct(demo: bool) -> anyhow::Result<()> {
    let snap = if demo {
        infomarchy_collect::data::demo::demo_snapshot(infomarchy_core::now_ms())
    } else {
        let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
        let settings = std::sync::Arc::new(infomarchy_actions::settings_store::SettingsStore::default().load());
        rt.block_on(infomarchy_collect::Engine::new().tick_user(settings))
    };
    println!("{}", snap.to_json());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(s: &str) -> Vec<String> {
        s.split_whitespace().map(str::to_owned).collect()
    }

    #[test]
    fn msg_verbs() {
        assert_eq!(parse_msg(&w("overlay toggle")).unwrap(), IpcCommand::Overlay { op: Toggle::Toggle });
        assert_eq!(parse_msg(&w("overlay open")).unwrap(), IpcCommand::Overlay { op: Toggle::Set(true) });
        assert_eq!(parse_msg(&w("dashboard set on")).unwrap(), IpcCommand::Dashboard { op: Toggle::Set(true) });
        assert_eq!(parse_msg(&w("privacy get")).unwrap(), IpcCommand::Privacy { op: Toggle::Get });
        assert_eq!(parse_msg(&w("section procs off")).unwrap(), IpcCommand::Section { id: "procs".into(), op: Toggle::Set(false) });
        assert_eq!(parse_msg(&w("section set procs yes")).unwrap(), IpcCommand::Section { id: "procs".into(), op: Toggle::Set(true) });
        assert_eq!(parse_msg(&w("section toggle procs")).unwrap(), IpcCommand::Section { id: "procs".into(), op: Toggle::Toggle });
        assert_eq!(parse_msg(&w("wallpaper-opacity 0.5")).unwrap(), IpcCommand::WallpaperOpacity { value: 0.5 });
        assert!(parse_msg(&w("wallpaper-opacity bad")).is_err());
        assert_eq!(parse_msg(&w("sessions-snapshot")).unwrap(), IpcCommand::SessionsSnapshot);
        assert!(parse_msg(&w("bogus")).is_err());
    }

    #[test]
    fn cli_subcommands_parse() {
        assert!(Cli::try_parse_from(["infomarchy", "toggle-overlay"]).is_ok());
        assert!(Cli::try_parse_from(["infomarchy", "toggle-visible"]).is_ok());
        assert!(Cli::try_parse_from(["infomarchy", "refresh"]).is_ok());
        assert!(Cli::try_parse_from(["infomarchy", "demo", "on"]).is_ok());
        assert!(Cli::try_parse_from(["infomarchy", "theme-reload"]).is_ok());
        assert!(Cli::try_parse_from(["infomarchy", "snapshot", "--json"]).is_ok());
        assert!(Cli::try_parse_from(["infomarchy", "snapshot", "--direct"]).is_ok());
        assert!(Cli::try_parse_from(["infomarchy", "snapshot", "--demo"]).is_ok());
        assert!(Cli::try_parse_from(["infomarchy", "sessions-snapshot"]).is_ok());
        assert!(Cli::try_parse_from(["infomarchy", "daemon", "--layer", "bottom", "--demo"]).is_ok());
        assert!(Cli::try_parse_from(["infomarchy", "msg", "overlay", "toggle"]).is_ok());
    }
}
