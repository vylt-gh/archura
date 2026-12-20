#[cfg(target_os = "linux")]
pub mod linux;

use archura_core::Rect;
use serde::{Deserialize, Serialize};

/// Exact window metadata resolved from the OS compositor / window manager.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WindowTarget {
    pub pid: Option<u32>,
    pub app_class: String,
    pub title: String,
    pub frame_rect: Rect,
    pub client_rect: Rect,
    pub active: bool,
    /// Higher z_index = closer to top of stacking order.
    pub z_index: usize,
}

impl WindowTarget {
    pub fn effective_rect(&self) -> Rect {
        if !self.client_rect.is_empty() {
            self.client_rect
        } else {
            self.frame_rect
        }
    }

    pub fn is_desktop_shell(&self) -> bool {
        let cls = self.app_class.to_lowercase();
        let t = self.title.to_lowercase();
        cls == "plasmashell"
            || cls == "krunner"
            || cls == "kwin_wayland"
            || cls.contains("archura")
            || cls.contains("spectacle")
            || t.starts_with("desktop @")
    }

    pub fn is_browser(&self) -> bool {
        let cls = self.app_class.to_lowercase();
        [
            "helium",
            "chrome",
            "chromium",
            "brave",
            "vivaldi",
            "edge",
            "msedge",
            "opera",
            "firefox",
            "zen",
            "librewolf",
            "floorp",
            "thorium",
            "waterfox",
            "epiphany",
            "falkon",
            "qutebrowser",
        ]
        .iter()
        .any(|b| cls.contains(b))
    }

    pub fn is_terminal(&self) -> bool {
        let cls = self.app_class.to_lowercase();
        let exact = ["st", "st-256color", "rio", "org.raphamorim.rio"];
        if exact.iter().any(|t| cls == *t) {
            return true;
        }
        [
            "kitty",
            "alacritty",
            "wezterm",
            "ghostty",
            "konsole",
            "foot",
            "gnome-terminal",
            "ptyxis",
            "tilix",
            "xfce4-terminal",
            "xterm",
            "urxvt",
        ]
        .iter()
        .any(|t| cls.contains(t))
    }
}

/// Returns the z-ordered list of visible desktop windows (top-most LAST, or sorted by z_index).
pub fn query_window_stack() -> Vec<WindowTarget> {
    #[cfg(target_os = "linux")]
    {
        let stack = linux::query_window_stack();
        if !stack.is_empty() {
            return stack;
        }
    }
    fallback_xcap_windows()
}

/// Returns the currently focused non-Archura application window.
pub fn query_active_window() -> Option<WindowTarget> {
    let stack = query_window_stack();
    if let Some(active) = stack
        .iter()
        .rev()
        .find(|w| w.active && !w.is_desktop_shell())
    {
        return Some(active.clone());
    }
    stack
        .into_iter()
        .rev()
        .find(|w| !w.is_desktop_shell() && !w.effective_rect().is_empty())
}

/// Finds the top-most window overlapping the majority of `region` (in screen logical coords).
pub fn window_at_region(region: Rect) -> Option<WindowTarget> {
    let stack = query_window_stack();
    let mut best: Option<(f32, WindowTarget)> = None;
    for win in stack.into_iter().rev() {
        if win.is_desktop_shell() {
            continue;
        }
        let r = win.effective_rect();
        if let Some(inter) = r.intersection(region) {
            let coverage = inter.area() / region.area().max(1.0);
            if coverage >= 0.45 {
                return Some(win);
            }
            if best.as_ref().map(|(c, _)| coverage > *c).unwrap_or(true) {
                best = Some((coverage, win));
            }
        }
    }
    best.and_then(|(cov, w)| if cov >= 0.15 { Some(w) } else { None })
}

/// Matches a window by title or app class substring.
pub fn find_window_by_query(needle: &str) -> Option<WindowTarget> {
    let q = needle.to_lowercase();
    let stack = query_window_stack();
    stack.into_iter().rev().find(|w| {
        !w.is_desktop_shell()
            && (w.title.to_lowercase().contains(&q) || w.app_class.to_lowercase().contains(&q))
    })
}

fn fallback_xcap_windows() -> Vec<WindowTarget> {
    let Ok(wins) = xcap::Window::all() else {
        return Vec::new();
    };
    wins.into_iter()
        .enumerate()
        .filter_map(|(idx, w)| {
            let app_class = w.app_name().unwrap_or_default();
            let title = w.title().unwrap_or_default();
            let x = w.x().ok()? as f32;
            let y = w.y().ok()? as f32;
            let width = w.width().ok()? as f32;
            let height = w.height().ok()? as f32;
            if width <= 1.0 || height <= 1.0 {
                return None;
            }
            let rect = Rect::new(x, y, width, height);
            Some(WindowTarget {
                pid: w.pid().ok(),
                app_class,
                title,
                frame_rect: rect,
                client_rect: rect,
                active: w.is_focused().unwrap_or(false),
                z_index: idx,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk(app_class: &str) -> WindowTarget {
        WindowTarget {
            pid: Some(1),
            app_class: app_class.into(),
            title: String::new(),
            frame_rect: Rect::new(0.0, 0.0, 800.0, 600.0),
            client_rect: Rect::new(0.0, 0.0, 800.0, 600.0),
            active: false,
            z_index: 0,
        }
    }

    #[test]
    fn is_terminal_avoids_substring_false_positives() {
        assert!(mk("kitty").is_terminal());
        assert!(mk("st").is_terminal());
        assert!(mk("st-256color").is_terminal());
        assert!(mk("rio").is_terminal());
        assert!(!mk("steam").is_terminal());
        assert!(!mk("systemsettings").is_terminal());
        assert!(!mk("obs-studio").is_terminal());
        assert!(!mk("rustrover").is_terminal());
    }
}
