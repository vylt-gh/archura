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

/// Returns all visible non-shell windows intersecting `region`, ordered **bottom-to-top**
/// (exact compositor paint order). Uses a lightweight coverage grid (accounting for KDE rounded
/// corners) so windows completely occluded by one or more higher windows are skipped.
pub fn visible_windows_in_region(region: Rect) -> Vec<WindowTarget> {
    let stack = query_window_stack();
    prune_occluded_windows(region, stack)
}

fn prune_occluded_windows(region: Rect, stack: Vec<WindowTarget>) -> Vec<WindowTarget> {
    if region.is_empty() {
        return Vec::new();
    }
    const GW: usize = 160;
    const GH: usize = 90;
    let cw = region.width / GW as f32;
    let ch = region.height / GH as f32;
    let mut covered = vec![false; GW * GH];
    let mut kept_top_down: Vec<WindowTarget> = Vec::new();

    for win in stack.into_iter().rev() {
        if win.is_desktop_shell() {
            continue;
        }
        let frame = if !win.frame_rect.is_empty() {
            win.frame_rect
        } else {
            win.effective_rect()
        };
        let Some(inter) = frame.intersection(region) else {
            continue;
        };
        if inter.width < 2.0 || inter.height < 2.0 {
            continue;
        }

        let x0 = (((inter.x - region.x) / cw).floor().max(0.0) as usize).min(GW.saturating_sub(1));
        let y0 = (((inter.y - region.y) / ch).floor().max(0.0) as usize).min(GH.saturating_sub(1));
        let x1 = (((inter.right() - region.x) / cw).ceil().max(0.0) as usize).min(GW);
        let y1 = (((inter.bottom() - region.y) / ch).ceil().max(0.0) as usize).min(GH);

        let mut any_visible = false;
        'scan: for gy in y0..y1 {
            let row = gy * GW;
            for gx in x0..x1 {
                if !covered[row + gx] {
                    any_visible = true;
                    break 'scan;
                }
            }
        }
        if !any_visible {
            continue;
        }

        // Conservatively mark ONLY cells strictly inside this window's frame_rect (ceil left/top,
        // floor right/bottom), and for maximized full-region windows mark all covered cells.
        let fills_region = inter.x <= region.x + 1.0
            && inter.y <= region.y + 1.0
            && inter.right() >= region.right() - 1.0
            && inter.bottom() >= region.bottom() - 1.0;
        let (mx0, my0, mx1, my1) = if fills_region {
            (0, 0, GW, GH)
        } else {
            (
                (((inter.x - region.x) / cw).ceil().max(0.0) as usize).min(GW),
                (((inter.y - region.y) / ch).ceil().max(0.0) as usize).min(GH),
                (((inter.right() - region.x) / cw).floor().max(0.0) as usize).min(GW),
                (((inter.bottom() - region.y) / ch).floor().max(0.0) as usize).min(GH),
            )
        };
        for gy in my0..my1 {
            let row = gy * GW;
            for gx in mx0..mx1 {
                covered[row + gx] = true;
            }
        }
        kept_top_down.push(win);
    }

    kept_top_down.reverse();
    kept_top_down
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

    #[test]
    fn occlusion_prunes_hidden_maximized_window_but_keeps_visible_split() {
        let screen = Rect::new(0.0, 0.0, 2560.0, 1440.0);
        let mk_win = |cls: &str, r: Rect, z: usize| WindowTarget {
            pid: Some(z as u32 + 1),
            app_class: cls.into(),
            title: cls.into(),
            frame_rect: r,
            client_rect: r,
            active: false,
            z_index: z,
        };
        let stack = vec![
            mk_win("discord", screen, 0),
            mk_win("inkscape", screen, 1), // fully covers discord
            mk_win("kitty", Rect::new(0.0, 0.0, 1280.0, 1440.0), 2), // covers left half only
            mk_win("wave", Rect::new(2078.0, 621.0, 281.0, 150.0), 3),
        ];
        let vis = prune_occluded_windows(screen, stack);
        let names: Vec<&str> = vis.iter().map(|w| w.app_class.as_str()).collect();
        // discord is fully covered by maximized inkscape
        assert_eq!(names, vec!["inkscape", "kitty", "wave"]);

        // Now test strictly interior hidden window (no rounded-corner overlap)
        let stack2 = vec![
            mk_win("hidden_mid", Rect::new(200.0, 200.0, 800.0, 600.0), 0),
            mk_win("inkscape", screen, 1),
            mk_win("kitty", Rect::new(0.0, 0.0, 1280.0, 1440.0), 2),
        ];
        let vis2 = prune_occluded_windows(screen, stack2);
        let names2: Vec<&str> = vis2.iter().map(|w| w.app_class.as_str()).collect();
        assert_eq!(names2, vec!["inkscape", "kitty"]);
    }
}
