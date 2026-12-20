pub mod ansi_dom;

use super::{DomCaptureResult, DomProvider};
use crate::compositor::WindowTarget;
use anyhow::Result;
use archura_core::Rect;
use std::collections::{HashMap, HashSet, VecDeque};
use std::process::Command;

pub struct TerminalProvider;

impl DomProvider for TerminalProvider {
    fn name(&self) -> &'static str {
        "terminal"
    }

    fn priority(&self) -> u8 {
        30
    }

    fn can_handle(&self, target: &WindowTarget) -> bool {
        target.is_terminal()
    }

    fn capture(
        &self,
        target: &WindowTarget,
        crop_in_window: Option<Rect>,
    ) -> Result<Option<DomCaptureResult>> {
        let rect = target.effective_rect();
        let theme = ansi_dom::load_terminal_theme(&target.app_class.to_lowercase());

        // 1. Try tmux attached inside this terminal's process tree (works for ANY terminal!)
        if let Some(pid) = target.pid
            && let Some(ansi) = capture_tmux_for_pid(pid)
        {
            return Ok(Some(ansi_dom::ansi_to_dom_with_grid(
                &ansi,
                "tmux",
                &theme,
                rect.width,
                rect.height,
                None,
                crop_in_window,
            )));
        }

        // 2. Try zellij session attached inside this terminal's process tree
        if let Some(pid) = target.pid
            && let Some(text) = capture_zellij_for_pid(pid)
        {
            return Ok(Some(ansi_dom::ansi_to_dom_with_grid(
                &text,
                "zellij",
                &theme,
                rect.width,
                rect.height,
                None,
                crop_in_window,
            )));
        }

        let cls = target.app_class.to_lowercase();

        // 3. Try kitty remote control socket if enabled
        if cls.contains("kitty")
            && let Some((ansi, grid)) = capture_kitty(target.pid)
        {
            return Ok(Some(ansi_dom::ansi_to_dom_with_grid(
                &ansi,
                "kitty",
                &theme,
                rect.width,
                rect.height,
                grid,
                crop_in_window,
            )));
        }

        // 4. Try wezterm CLI
        if cls.contains("wezterm")
            && let Some(ansi) = capture_wezterm()
        {
            return Ok(Some(ansi_dom::ansi_to_dom_with_grid(
                &ansi,
                "wezterm",
                &theme,
                rect.width,
                rect.height,
                None,
                crop_in_window,
            )));
        }

        // 5. Try Konsole D-Bus
        if cls.contains("konsole")
            && let Some(pid) = target.pid
            && let Some(text) = capture_konsole(pid)
        {
            return Ok(Some(ansi_dom::ansi_to_dom_with_grid(
                &text,
                "konsole",
                &theme,
                rect.width,
                rect.height,
                None,
                crop_in_window,
            )));
        }

        // 6. Try live Neovim RPC socket running inside ANY terminal (zero terminal config needed!)
        if let Some(pid) = target.pid
            && let Some(text) = capture_neovim_for_pid(pid)
        {
            return Ok(Some(ansi_dom::ansi_to_dom_with_grid(
                &text,
                "neovim",
                &theme,
                rect.width,
                rect.height,
                None,
                crop_in_window,
            )));
        }

        Ok(None)
    }
}

/// Checks if a `tmux` client is running as a descendant of `root_pid` and captures its active pane with ANSI colors!
fn capture_tmux_for_pid(root_pid: u32) -> Option<String> {
    let descendants = collect_descendant_pids(root_pid);
    if descendants.is_empty() {
        return None;
    }

    let out = Command::new("tmux")
        .args(["list-clients", "-F", "#{client_pid} #{pane_id}"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }

    let stdout = String::from_utf8_lossy(&out.stdout);
    let pane_id = stdout.lines().find_map(|line| {
        let mut parts = line.split_whitespace();
        let cpid = parts.next()?.parse::<u32>().ok()?;
        let pane = parts.next()?;
        if descendants.contains(&cpid) {
            Some(pane.to_string())
        } else {
            None
        }
    })?;

    let cap = Command::new("tmux")
        .args(["capture-pane", "-e", "-p", "-t", &pane_id])
        .output()
        .ok()?;
    if cap.status.success() {
        let text = String::from_utf8_lossy(&cap.stdout).to_string();
        if !text.trim().is_empty() {
            return Some(text);
        }
    }
    None
}

fn collect_descendant_pids(root_pid: u32) -> HashSet<u32> {
    let mut result = HashSet::new();
    #[cfg(target_os = "linux")]
    {
        let mut children_map: HashMap<u32, Vec<u32>> = HashMap::new();
        if let Ok(entries) = std::fs::read_dir("/proc") {
            for entry in entries.flatten() {
                let Some(pid) = entry
                    .file_name()
                    .to_str()
                    .and_then(|s| s.parse::<u32>().ok())
                else {
                    continue;
                };
                if let Ok(stat) = std::fs::read_to_string(entry.path().join("stat"))
                    && let Some(rparen) = stat.rfind(')')
                {
                    let fields: Vec<&str> = stat[rparen + 2..].split_whitespace().collect();
                    if let Some(ppid) = fields.get(1).and_then(|s| s.parse::<u32>().ok()) {
                        children_map.entry(ppid).or_default().push(pid);
                    }
                }
            }
        }
        let mut q = VecDeque::new();
        q.push_back(root_pid);
        while let Some(p) = q.pop_front() {
            if result.insert(p)
                && let Some(kids) = children_map.get(&p)
            {
                for &k in kids {
                    q.push_back(k);
                }
            }
        }
    }
    result
}

fn query_kitty_grid(sock: Option<&str>) -> Option<(usize, usize)> {
    let mut cmd = Command::new("kitty");
    cmd.arg("@");
    if let Some(s) = sock {
        cmd.args(["--to", s]);
    }
    cmd.arg("ls");
    let out = cmd.output().ok()?;
    if !out.status.success() {
        return None;
    }
    let val: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    let mut fallback: Option<(usize, usize)> = None;
    for os_win in val.as_array()? {
        for tab in os_win.get("tabs")?.as_array()? {
            let tab_active = tab.get("is_active").and_then(|v| v.as_bool()).unwrap_or(false);
            for win in tab.get("windows")?.as_array()? {
                let cols = win.get("columns").and_then(|v| v.as_u64())? as usize;
                let lines = win.get("lines").and_then(|v| v.as_u64())? as usize;
                if cols == 0 || lines == 0 {
                    continue;
                }
                let win_active = win.get("is_active").and_then(|v| v.as_bool()).unwrap_or(false);
                if tab_active && win_active {
                    return Some((cols, lines));
                }
                if fallback.is_none() {
                    fallback = Some((cols, lines));
                }
            }
        }
    }
    fallback
}

fn capture_kitty(pid: Option<u32>) -> Option<(String, Option<(usize, usize)>)> {
    let mut sockets = Vec::new();
    #[cfg(target_os = "linux")]
    if let Some(p) = pid {
        // Check --listen-on in cmdline
        if let Ok(raw) = std::fs::read(format!("/proc/{p}/cmdline")) {
            let args: Vec<String> = raw
                .split(|&b| b == 0)
                .filter(|s| !s.is_empty())
                .map(|s| String::from_utf8_lossy(s).to_string())
                .collect();
            for (i, a) in args.iter().enumerate() {
                if let Some(val) = a.strip_prefix("--listen-on=") {
                    sockets.push(val.to_string());
                } else if a == "--listen-on"
                    && let Some(val) = args.get(i + 1)
                {
                    sockets.push(val.clone());
                }
            }
        }
        // Check KITTY_LISTEN_ON in environ
        if let Ok(raw) = std::fs::read(format!("/proc/{p}/environ")) {
            for entry in raw.split(|&b| b == 0) {
                let s = String::from_utf8_lossy(entry);
                if let Some(val) = s.strip_prefix("KITTY_LISTEN_ON=")
                    && !val.is_empty()
                {
                    sockets.push(val.to_string());
                }
            }
        }
        // Check standard archura/kitty unix sockets
        for candidate in [
            format!("unix:/tmp/archura-kitty-{p}"),
            "unix:/tmp/archura-kitty".to_string(),
            format!("unix:/tmp/kitty-{p}"),
            "unix:/tmp/kitty".to_string(),
        ] {
            let path = candidate.trim_start_matches("unix:");
            if std::path::Path::new(path).exists() {
                sockets.push(candidate);
            }
        }
    }

    for sock in sockets {
        if let Ok(out) = Command::new("kitty")
            .args(["@", "--to", &sock, "get-text", "--ansi", "--extent=screen"])
            .output()
            && out.status.success()
        {
            let text = String::from_utf8_lossy(&out.stdout).to_string();
            if !text.trim().is_empty() {
                let grid = query_kitty_grid(Some(&sock));
                return Some((text, grid));
            }
        }
    }

    // Also try default `kitty @` if KITTY_LISTEN_ON is set in current env
    if std::env::var("KITTY_LISTEN_ON").is_ok()
        && let Ok(out) = Command::new("kitty")
            .args(["@", "get-text", "--ansi", "--extent=screen"])
            .output()
        && out.status.success()
    {
        let text = String::from_utf8_lossy(&out.stdout).to_string();
        if !text.trim().is_empty() {
            let grid = query_kitty_grid(None);
            return Some((text, grid));
        }
    }
    None
}

fn capture_wezterm() -> Option<String> {
    let out = Command::new("wezterm")
        .args(["cli", "get-text", "--escapes"])
        .output()
        .ok()?;
    if out.status.success() {
        let text = String::from_utf8_lossy(&out.stdout).to_string();
        if !text.trim().is_empty() {
            return Some(text);
        }
    }
    None
}

fn capture_konsole(pid: u32) -> Option<String> {
    let dest = format!("org.kde.konsole-{pid}");
    let out = Command::new("qdbus6")
        .args([&dest, "/Windows/1", "currentSession"])
        .output()
        .or_else(|_| {
            Command::new("qdbus")
                .args([&dest, "/Windows/1", "currentSession"])
                .output()
        })
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let session_id = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if session_id.is_empty() {
        return None;
    }
    let path = format!("/Sessions/{session_id}");
    // Konsole exposes foreground text via AT-SPI or D-Bus sendText/title; try readHistory if available
    let hist = Command::new("qdbus6")
        .args([&dest, &path, "org.kde.konsole.Session.getAllDisplayedText"])
        .output()
        .or_else(|_| {
            Command::new("qdbus")
                .args([&dest, &path, "org.kde.konsole.Session.getAllDisplayedText"])
                .output()
        })
        .ok()?;
    if hist.status.success() {
        let txt = String::from_utf8_lossy(&hist.stdout).to_string();
        if !txt.trim().is_empty() {
            return Some(txt);
        }
    }
    None
}

/// Checks if a `zellij` process is running inside this terminal's PID tree and dumps the active screen.
fn capture_zellij_for_pid(root_pid: u32) -> Option<String> {
    let descendants = collect_descendant_pids(root_pid);
    let mut session_name: Option<String> = None;

    #[cfg(target_os = "linux")]
    for pid in descendants {
        let comm = std::fs::read_to_string(format!("/proc/{pid}/comm"))
            .unwrap_or_default()
            .trim()
            .to_lowercase();
        if comm != "zellij" {
            continue;
        }
        if let Ok(env_raw) = std::fs::read(format!("/proc/{pid}/environ")) {
            for item in env_raw.split(|&b| b == 0) {
                let s = String::from_utf8_lossy(item);
                if let Some(val) = s.strip_prefix("ZELLIJ_SESSION_NAME=")
                    && !val.is_empty()
                {
                    session_name = Some(val.to_string());
                    break;
                }
            }
        }
        if session_name.is_some() {
            break;
        }
    }

    let sess = session_name?;
    let seq = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    let tmp = std::env::temp_dir().join(format!("archura-zellij-{}-{seq}.txt", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    let status = Command::new("zellij")
        .args(["--session", &sess, "action", "dump-screen"])
        .arg(&tmp)
        .status()
        .ok()?;
    let result = if status.success() {
        std::fs::read_to_string(&tmp).ok().filter(|s| !s.trim().is_empty())
    } else {
        None
    };
    let _ = std::fs::remove_file(&tmp);
    result
}

/// Detects a live Neovim RPC socket (`$XDG_RUNTIME_DIR/nvim.<pid>.0`) inside any terminal's
/// child process tree and reads the exact visible viewport lines!
fn capture_neovim_for_pid(root_pid: u32) -> Option<String> {
    let xdg = std::env::var("XDG_RUNTIME_DIR").ok()?;
    let descendants = collect_descendant_pids(root_pid);
    for pid in descendants {
        let sock = format!("{xdg}/nvim.{pid}.0");
        if !std::path::Path::new(&sock).exists() {
            continue;
        }
        let out = Command::new("nvim")
            .args([
                "--server",
                &sock,
                "--remote-expr",
                "join(getline(line('w0'), line('w$')), \"\\n\")",
            ])
            .output()
            .ok()?;
        if out.status.success() {
            let txt = String::from_utf8_lossy(&out.stdout).to_string();
            if !txt.trim().is_empty() {
                return Some(txt);
            }
        }
    }
    None
}
