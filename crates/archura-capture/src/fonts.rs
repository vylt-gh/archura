use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;

#[derive(Debug, Clone)]
pub struct SystemFonts {
    pub ui_family: String,
    pub ui_size_px: f32,
    pub mono_family: String,
    pub mono_size_px: f32,
}

impl Default for SystemFonts {
    fn default() -> Self {
        Self {
            ui_family: "Noto Sans".into(),
            ui_size_px: 13.5,
            mono_family: "Noto Sans Mono".into(),
            mono_size_px: 13.5,
        }
    }
}

/// Detects the user's real configured UI and monospace fonts (cached once per process).
pub fn system_fonts() -> &'static SystemFonts {
    static FONTS: OnceLock<SystemFonts> = OnceLock::new();
    FONTS.get_or_init(detect_system_fonts)
}

fn detect_system_fonts() -> SystemFonts {
    #[cfg(target_os = "linux")]
    {
        let mut fonts = SystemFonts::default();

        // 1. Fontconfig system defaults (guaranteed to be installed!)
        if let Some(sans) = fc_match_family("sans-serif") {
            fonts.ui_family = sans;
        }
        if let Some(mono) = fc_match_family("monospace") {
            fonts.mono_family = mono;
        }

        // 2. KDE Plasma `~/.config/kdeglobals` (`font=Adwaita Sans,10,...`)
        if let Some((fam, pt)) = read_kde_font() {
            fonts.ui_family = fam;
            if pt > 6.0 && pt < 36.0 {
                fonts.ui_size_px = pt * 1.333;
            }
        } else if let Some((fam, pt)) = read_gtk_font() {
            fonts.ui_family = fam;
            if pt > 6.0 && pt < 36.0 {
                fonts.ui_size_px = pt * 1.333;
            }
        }

        // 3. Kitty `~/.config/kitty/kitty.conf` (`font_family JetBrainsMono Nerd Font`)
        if let Some((fam, pt)) = read_kitty_font() {
            fonts.mono_family = fam;
            if let Some(pt) = pt
                && pt > 6.0
                && pt < 36.0
            {
                fonts.mono_size_px = pt * 1.333;
            }
        }

        fonts
    }
    #[cfg(target_os = "macos")]
    {
        SystemFonts {
            ui_family: "SF Pro Text".into(),
            ui_size_px: 13.0,
            mono_family: "SF Mono".into(),
            mono_size_px: 13.0,
        }
    }
    #[cfg(target_os = "windows")]
    {
        SystemFonts {
            ui_family: "Segoe UI".into(),
            ui_size_px: 13.0,
            mono_family: "Cascadia Mono".into(),
            mono_size_px: 13.0,
        }
    }
}

#[cfg(target_os = "linux")]
fn fc_match_family(pattern: &str) -> Option<String> {
    let out = Command::new("fc-match")
        .args(["-f", "%{family}", pattern])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let raw = String::from_utf8_lossy(&out.stdout);
    let fam = raw.split(',').next()?.trim();
    if fam.is_empty() {
        None
    } else {
        Some(fam.to_string())
    }
}

#[cfg(target_os = "linux")]
fn config_path(rel: &str) -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join(rel))
}

#[cfg(target_os = "linux")]
fn read_kde_font() -> Option<(String, f32)> {
    let content = std::fs::read_to_string(config_path("kdeglobals")?).ok()?;
    for line in content.lines() {
        if let Some(rest) = line.trim().strip_prefix("font=") {
            let parts: Vec<&str> = rest.split(',').collect();
            let fam = parts.first()?.trim();
            let pt = parts.get(1).and_then(|s| s.trim().parse::<f32>().ok()).unwrap_or(10.0);
            if !fam.is_empty() {
                return Some((fam.to_string(), pt));
            }
        }
    }
    None
}

#[cfg(target_os = "linux")]
fn read_gtk_font() -> Option<(String, f32)> {
    for rel in ["gtk-4.0/settings.ini", "gtk-3.0/settings.ini"] {
        if let Some(path) = config_path(rel)
            && let Ok(content) = std::fs::read_to_string(path)
        {
            for line in content.lines() {
                if let Some(rest) = line.trim().strip_prefix("gtk-font-name=") {
                    let trimmed = rest.trim().trim_matches('"');
                    let (fam, pt) = if let Some((f, s)) = trimmed.rsplit_once(',') {
                        (f.trim(), s.trim().parse::<f32>().unwrap_or(10.0))
                    } else if let Some((f, s)) = trimmed.rsplit_once(' ') {
                        (f.trim(), s.trim().parse::<f32>().unwrap_or(10.0))
                    } else {
                        (trimmed, 10.0)
                    };
                    if !fam.is_empty() {
                        return Some((fam.to_string(), pt));
                    }
                }
            }
        }
    }
    None
}

#[cfg(target_os = "linux")]
fn read_kitty_font() -> Option<(String, Option<f32>)> {
    let content = std::fs::read_to_string(config_path("kitty/kitty.conf")?).ok()?;
    let mut family = None;
    let mut size = None;
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('#') || trimmed.is_empty() {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("font_family") {
            let val = rest.trim();
            if !val.is_empty() && val != "auto" {
                family = Some(val.to_string());
            }
        } else if let Some(rest) = trimmed.strip_prefix("font_size") {
            size = rest.trim().parse::<f32>().ok();
        }
    }
    family.map(|f| (f, size))
}

/// Exact OpenType typographic metrics measured directly from the installed font binary via `ttf-parser`.
#[derive(Debug, Clone)]
pub struct FontMetrics {
    /// Glyph `'0'` horizontal advance / `units_per_em` (exact monospace cell width ratio).
    pub cell_width_ratio: f32,
    /// `(ascender - descender + line_gap) / units_per_em` (exact typographic line height ratio).
    pub line_height_ratio: f32,
    /// `ascender / (ascender - descender)` (exact baseline offset inside line box).
    pub ascender_ratio: f32,
    /// Resolved font file path on disk (for embedding).
    pub file_path: Option<PathBuf>,
}

/// Resolves the actual font file for `family` via `fc-match` and measures exact OpenType metrics.
pub fn measure_font_metrics(family: &str) -> Option<FontMetrics> {
    #[cfg(target_os = "linux")]
    {
        let out = Command::new("fc-match")
            .args(["-f", "%{file}", family])
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let path_str = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if path_str.is_empty() {
            return None;
        }
        let path = PathBuf::from(&path_str);
        let bytes = std::fs::read(&path).ok()?;
        let face = ttf_parser::Face::parse(&bytes, 0).ok()?;
        let upem = face.units_per_em() as f32;
        if upem <= 0.0 {
            return None;
        }
        let asc = face.ascender() as f32;
        let desc = face.descender() as f32; // negative
        let gap = face.line_gap() as f32;
        let total_h = (asc - desc + gap).max(upem * 0.8);
        let line_height_ratio = (total_h / upem).clamp(1.0, 2.0);
        let ascender_ratio = (asc / (asc - desc).max(1.0)).clamp(0.55, 0.92);

        let adv = face
            .glyph_index('0')
            .or_else(|| face.glyph_index('M'))
            .and_then(|gid| face.glyph_hor_advance(gid))
            .map(|a| a as f32 / upem)
            .filter(|r| *r > 0.25 && *r < 1.5)
            .unwrap_or(0.6);

        Some(FontMetrics {
            cell_width_ratio: adv,
            line_height_ratio,
            ascender_ratio,
            file_path: Some(path),
        })
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = family;
        None
    }
}

/// Returns the best default font family & size for a given application name.
pub fn default_font_for_app(app_name: &str) -> (String, f32) {
    let sf = system_fonts();
    let app = app_name.to_lowercase();
    if matches!(
        app.as_str(),
        "kitty" | "alacritty" | "ghostty" | "wezterm" | "foot" | "konsole" | "xterm"
    ) || app.contains("terminal")
    {
        (sf.mono_family.clone(), sf.mono_size_px)
    } else {
        (sf.ui_family.clone(), sf.ui_size_px)
    }
}
