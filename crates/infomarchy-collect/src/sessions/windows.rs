//! Hyprland window ↔ session mapping (`hyprctl clients -j`, terminal pid
//! ancestry, provider-class descendant matching).

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;
use std::time::Duration;

use infomarchy_core::redact::{safe_prompt, ui_string};
use infomarchy_core::session::WindowRef;

use crate::proc_table::ProcTable;
use crate::sessions::procfs::{MAX_COLLECTION_ITEMS, ancestors, parse_json_bounded, which};
use crate::sessions::providers::{direct_children, json_ui_str};
use crate::util;

/// One Hyprland client (subset of `hyprctl clients -j`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HyprClient {
    pub address: String,
    pub pid: i32,
    pub class: String,
    pub title: String,
    pub workspace: i32,
}

/// Parse `hyprctl clients -j`, keeping only clients with integer `pid > 0` and string `address`.
pub fn parse_clients(json: &str) -> Vec<HyprClient> {
    let Some(parsed) = parse_json_bounded(json, 50_000, 16) else {
        return Vec::new();
    };
    let Some(arr) = parsed.as_array() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in arr {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let Some(pid_i64) = obj.get("pid").and_then(|v| v.as_i64()) else {
            continue;
        };
        if pid_i64 <= 0 || pid_i64 > i64::from(i32::MAX) {
            continue;
        }
        let Some(addr) = obj.get("address").and_then(|v| v.as_str()) else {
            continue;
        };
        let workspace = obj
            .get("workspace")
            .and_then(|w| w.get("id"))
            .and_then(|v| v.as_i64())
            .unwrap_or(0) as i32;
        out.push(HyprClient {
            address: ui_string(addr, 128),
            pid: pid_i64 as i32,
            class: json_ui_str(obj.get("class"), 128),
            title: json_ui_str(obj.get("title"), 512),
            workspace,
        });
    }
    out
}

/// Query live Hyprland clients via `hyprctl clients -j` (1000 ms deadline).
pub async fn fetch_hypr_clients() -> Vec<HyprClient> {
    if which("hyprctl").is_none() {
        return Vec::new();
    }
    match util::run_cmd(&["hyprctl", "clients", "-j"], Duration::from_millis(1000)).await {
        Ok(out) => parse_clients(&out),
        Err(_) => Vec::new(),
    }
}

/// True when a Hyprland window class belongs to `provider` (for descendant search).
pub fn window_matches_provider(class: &str, provider: &str) -> bool {
    let name = provider.to_lowercase();
    let cls = class.to_lowercase();
    if name.is_empty() || cls.is_empty() {
        return false;
    }
    cls == name
        || cls.starts_with(&format!("{name}."))
        || cls.starts_with(&format!("{name}-"))
}

/// Resolve a Hyprland client for `pid`: first ancestor (including `pid`), else bounded BFS over
/// descendants matching `provider` class.
pub fn client_for_pid<'a>(
    pid: i32,
    clients: &'a [HyprClient],
    procs: &ProcTable,
    provider: &str,
    proc_root: &Path,
) -> Option<&'a HyprClient> {
    if clients.is_empty() || pid <= 0 {
        return None;
    }
    let win_by_pid: HashMap<i32, &'a HyprClient> = clients.iter().map(|c| (c.pid, c)).collect();
    for anc in ancestors(pid, procs) {
        if let Some(&w) = win_by_pid.get(&anc) {
            return Some(w);
        }
    }
    if provider.is_empty() {
        return None;
    }
    let mut queue = VecDeque::new();
    let mut seen = HashSet::new();
    for c in direct_children(pid, procs, proc_root) {
        queue.push_back(c);
    }
    while let Some(child) = queue.pop_front() {
        if seen.len() >= MAX_COLLECTION_ITEMS {
            break;
        }
        if child <= 0 || !seen.insert(child) {
            continue;
        }
        if let Some(&w) = win_by_pid.get(&child)
            && window_matches_provider(&w.class, provider)
        {
            return Some(w);
        }
        for next in direct_children(child, procs, proc_root) {
            if !seen.contains(&next) {
                queue.push_back(next);
            }
        }
    }
    None
}

/// Window for an agent pid given its ancestry (sanitized `WindowRef`).
pub fn window_for_pid(pid: i32, clients: &[HyprClient], procs: &ProcTable) -> Option<WindowRef> {
    client_for_pid(pid, clients, procs, "", Path::new("/proc")).map(|w| WindowRef {
        address: ui_string(&w.address, 128),
        title: safe_prompt(&w.title),
        class: ui_string(&w.class, 128),
        workspace: w.workspace,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proc_table::Proc;

    #[test]
    fn parse_clients_filters_malformed() {
        let json = r#"[
            {"address":"0x1a","pid":100,"class":"kitty","title":"work","workspace":{"id":2}},
            {"address":"0x2b","pid":"bad","class":"kitty","title":"x"},
            {"address":123,"pid":101,"class":"kitty","title":"x"},
            null,
            {"address":"0x3c","pid":0,"class":"kitty","title":"x"}
        ]"#;
        let parsed = parse_clients(json);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].address, "0x1a");
        assert_eq!(parsed[0].pid, 100);
        assert_eq!(parsed[0].workspace, 2);
    }

    #[test]
    fn window_matches_provider_b12() {
        assert!(window_matches_provider("Hermes", "hermes"));
        assert!(window_matches_provider("hermes-desktop", "hermes"));
        assert!(window_matches_provider("grok-bot", "grok-bot"));
        assert!(!window_matches_provider("brave-browser", "claude"));
        assert!(!window_matches_provider("foot", "claude"));
        assert!(!window_matches_provider("not-hermes", "hermes"));
        assert!(!window_matches_provider("", "hermes"));
        assert!(!window_matches_provider("Hermes", ""));
    }

    #[test]
    fn client_for_pid_walks_ancestors_and_provider_descendants() {
        let mut table = ProcTable::default();
        for (pid, ppid) in [(10, 1), (20, 10), (30, 20), (40, 30), (50, 30)] {
            table.procs.insert(pid, Proc { pid, ppid, ..Default::default() });
        }
        table.index_children();
        let clients = vec![
            HyprClient { address: "0x10".into(), pid: 10, class: "kitty".into(), title: "term".into(), workspace: 1 },
            HyprClient { address: "0x40".into(), pid: 40, class: "brave-browser".into(), title: "web".into(), workspace: 2 },
            HyprClient { address: "0x50".into(), pid: 50, class: "hermes-desktop".into(), title: "Hermes".into(), workspace: 3 },
        ];
        // Ancestor match
        assert_eq!(
            client_for_pid(30, &clients, &table, "claude", Path::new("/nonexistent")).map(|c| c.address.as_str()),
            Some("0x10")
        );
        // Descendant match gated by provider class (when no ancestor window)
        let no_anc = &clients[1..];
        assert_eq!(
            client_for_pid(30, no_anc, &table, "claude", Path::new("/nonexistent")),
            None
        );
        assert_eq!(
            client_for_pid(30, no_anc, &table, "hermes", Path::new("/nonexistent")).map(|c| c.address.as_str()),
            Some("0x50")
        );
    }
}
