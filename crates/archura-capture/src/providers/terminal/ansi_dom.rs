use archura_core::{Color, DomSource, Rect, Role, StyleProvenance, TextAlign, UiNode, VisualStyle};
use std::collections::BTreeMap;
use std::fmt::Write as _;

use super::super::DomCaptureResult;

#[derive(Debug, Clone)]
pub struct TerminalTheme {
    pub font_family: String,
    pub font_size: f32,
    pub bg: Color,
    pub fg: Color,
    pub palette: [Color; 16],
}

impl Default for TerminalTheme {
    fn default() -> Self {
        let (fam, sz) = crate::fonts::default_font_for_app("kitty");
        Self {
            font_family: fam,
            font_size: sz,
            bg: Color::rgb(18, 19, 24),
            fg: Color::rgb(232, 234, 242),
            palette: [
                Color::rgb(30, 32, 42),    // 0 black
                Color::rgb(243, 139, 168), // 1 red
                Color::rgb(166, 227, 161), // 2 green
                Color::rgb(249, 226, 175), // 3 yellow
                Color::rgb(137, 180, 250), // 4 blue
                Color::rgb(203, 166, 247), // 5 magenta
                Color::rgb(148, 226, 213), // 6 cyan
                Color::rgb(205, 214, 244), // 7 white
                Color::rgb(88, 91, 112),   // 8 bright black
                Color::rgb(255, 117, 151), // 9 bright red
                Color::rgb(166, 227, 161), // 10 bright green
                Color::rgb(255, 233, 178), // 11 bright yellow
                Color::rgb(137, 180, 250), // 12 bright blue
                Color::rgb(218, 184, 255), // 13 bright magenta
                Color::rgb(148, 226, 213), // 14 bright cyan
                Color::rgb(255, 255, 255), // 15 bright white
            ],
        }
    }
}

/// Reads real font & theme colors from `~/.config/kitty/kitty.conf` when available.
pub fn load_terminal_theme(emulator: &str) -> TerminalTheme {
    let mut theme = TerminalTheme::default();
    if emulator.contains("kitty")
        && let Some(cfg) = dirs::config_dir()
        && let Ok(text) = std::fs::read_to_string(cfg.join("kitty/kitty.conf"))
    {
        for line in text.lines() {
            let l = line.trim();
            if l.is_empty() || l.starts_with('#') {
                continue;
            }
            let mut parts = l.split_whitespace();
            let Some(key) = parts.next() else { continue };
            let rest = l[key.len()..].trim();
            match key {
                "font_family" if !rest.is_empty() && rest != "auto" => {
                    theme.font_family = rest.to_string();
                }
                "font_size" => {
                    if let Ok(pt) = rest.parse::<f32>()
                        && pt > 5.0
                        && pt < 48.0
                    {
                        theme.font_size = pt * 1.333;
                    }
                }
                "background" => {
                    if let Some(c) = Color::parse_css(rest) {
                        theme.bg = c;
                    }
                }
                "foreground" => {
                    if let Some(c) = Color::parse_css(rest) {
                        theme.fg = c;
                    }
                }
                k if k.starts_with("color") => {
                    if let Ok(idx) = k["color".len()..].parse::<usize>()
                        && idx < 16
                        && let Some(c) = Color::parse_css(rest)
                    {
                        theme.palette[idx] = c;
                    }
                }
                _ => {}
            }
        }
    }
    theme
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SpanStyle {
    fg: Color,
    bg: Option<Color>,
    bold: bool,
    italic: bool,
    underline: bool,
}

#[derive(Debug, Clone)]
struct StyledRun {
    col: usize,
    text: String,
    style: SpanStyle,
}

/// Converts ANSI-escaped terminal screen text into BOTH:
/// - Exact standalone zero-chrome HTML (`<pre>` + `<span>` with real configured font & colors)
/// - Exact layered vector `UiNode` tree (background + cell highlights + per-run `<text>`)
pub fn ansi_to_dom(
    raw_ansi: &str,
    emulator: &str,
    theme: &TerminalTheme,
    target_width: f32,
    target_height: f32,
) -> DomCaptureResult {
    let lines: Vec<Vec<StyledRun>> = raw_ansi
        .lines()
        .map(|line| parse_ansi_line(line, theme))
        .collect();

    let pad = 12.0f32;
    let font_size = theme.font_size.clamp(10.0, 28.0);
    // Measure exact OpenType glyph advance & line height from the real installed font file!
    let metrics = crate::fonts::measure_font_metrics(&theme.font_family);
    let cell_w = font_size
        * metrics
            .as_ref()
            .map(|m| m.cell_width_ratio)
            .unwrap_or(0.6);
    let line_h = (font_size
        * metrics
            .as_ref()
            .map(|m| m.line_height_ratio)
            .unwrap_or(1.25))
    .round();

    let max_cols = lines
        .iter()
        .map(|runs| {
            runs.last()
                .map(|r| r.col + r.text.chars().count())
                .unwrap_or(0)
        })
        .max()
        .unwrap_or(80)
        .max(20);

    let w = if target_width > 40.0 {
        target_width
    } else {
        (max_cols as f32 * cell_w + pad * 2.0).max(400.0)
    };
    let h = if target_height > 40.0 {
        target_height
    } else {
        (lines.len().max(1) as f32 * line_h + pad * 2.0).max(200.0)
    };

    let mut root = UiNode::new("root", Role::Window, Rect::new(0.0, 0.0, w, h));
    root.name = Some(format!("Terminal ({emulator})"));
    root.style.bg_color = Some(theme.bg);
    root.style.fg_color = Some(theme.fg);
    root.style.font_family = Some(theme.font_family.clone());
    root.style.font_size = font_size;

    let mut html_lines = String::new();
    let mut seq = 0usize;

    for (row_idx, runs) in lines.iter().enumerate() {
        let y = pad + row_idx as f32 * line_h;
        html_lines.push_str("<div class=\"l\">");
        if runs.is_empty() {
            html_lines.push_str("&nbsp;");
        }
        for run in runs {
            seq += 1;
            let nid = format!("t-{seq}");
            let x = pad + run.col as f32 * cell_w;
            let rw = (run.text.chars().count() as f32 * cell_w).max(cell_w);

            // Emit HTML span
            let mut css = format!("color:{};", run.style.fg.to_css());
            if let Some(bg) = run.style.bg {
                let _ = write!(css, "background:{};", bg.to_css());
            }
            if run.style.bold {
                css.push_str("font-weight:700;");
            }
            if run.style.italic {
                css.push_str("font-style:italic;");
            }
            if run.style.underline {
                css.push_str("text-decoration:underline;");
            }
            let _ = write!(
                html_lines,
                "<span data-archura-id=\"{nid}\" style=\"{css}\">{}</span>",
                escape_html(&run.text)
            );

            // Emit vector UiNode for Inkscape SVG & hit-testing (skip whitespace-only unless it has bg)
            if !run.text.trim().is_empty() || run.style.bg.is_some() {
                let mut node = UiNode::new(nid.clone(), Role::Text, Rect::new(x, y, rw, line_h));
                node.dom_id = Some(nid);
                node.tag = Some("span".into());
                if !run.text.trim().is_empty() {
                    node.text = Some(run.text.clone());
                }
                node.style = VisualStyle {
                    provenance: StyleProvenance::ExactDom,
                    bg_color: run.style.bg,
                    fg_color: Some(run.style.fg),
                    font_family: Some(theme.font_family.clone()),
                    font_size,
                    font_weight: if run.style.bold { 700 } else { 400 },
                    italic: run.style.italic,
                    underline: run.style.underline,
                    text_align: TextAlign::Left,
                    ..Default::default()
                };
                root.children.push(node);
            }
        }
        html_lines.push_str("</div>\n");
    }

    let font_css = format!("'{}', monospace", theme.font_family.replace('\'', ""));
    let dom_html = format!(
        r#"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8"/>
<meta name="viewport" content="width=device-width, initial-scale=1"/>
<title>Terminal ({emulator})</title>
<style>
  * {{ box-sizing: border-box; margin: 0; padding: 0; }}
  html, body {{ background: {bg}; }}
  .term {{
    width: {w:.0}px;
    min-height: {h:.0}px;
    padding: {pad:.0}px;
    background: {bg};
    color: {fg};
    font-family: {font_css};
    font-size: {font_size:.1}px;
    line-height: {line_h:.1}px;
    white-space: pre;
    overflow: hidden;
  }}
  .l {{ min-height: {line_h:.1}px; }}
</style>
</head>
<body>
<div class="term">
{html_lines}</div>
</body>
</html>
"#,
        bg = theme.bg.to_css(),
        fg = theme.fg.to_css(),
    );

    DomCaptureResult {
        dom_source: DomSource::Terminal {
            emulator: emulator.to_string(),
        },
        root,
        dom_html: Some(dom_html),
        font_face_css: None,
        assets: BTreeMap::new(),
        width: w,
        height: h,
        scale_factor: 1.0,
        notes: Vec::new(),
        needs_pixel_enrichment: false,
    }
}

fn parse_ansi_line(line: &str, theme: &TerminalTheme) -> Vec<StyledRun> {
    let mut runs: Vec<StyledRun> = Vec::new();
    let mut fg = theme.fg;
    let mut bg: Option<Color> = None;
    let mut bold = false;
    let mut italic = false;
    let mut underline = false;
    let mut reverse = false;

    let mut current = String::new();
    let mut run_start_col = 0usize;
    let mut col = 0usize;

    let flush = |runs: &mut Vec<StyledRun>,
                 current: &mut String,
                 run_start_col: usize,
                 fg: Color,
                 bg: Option<Color>,
                 bold: bool,
                 italic: bool,
                 underline: bool,
                 reverse: bool,
                 theme: &TerminalTheme| {
        if current.is_empty() {
            return;
        }
        let (eff_fg, eff_bg) = if reverse {
            (bg.unwrap_or(theme.bg), Some(fg))
        } else {
            (fg, bg)
        };
        runs.push(StyledRun {
            col: run_start_col,
            text: std::mem::take(current),
            style: SpanStyle {
                fg: eff_fg,
                bg: eff_bg,
                bold,
                italic,
                underline,
            },
        });
    };

    let bytes = line.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == 0x1B && i + 1 < bytes.len() {
            if bytes[i + 1] == b'[' {
                // CSI sequence
                let start = i + 2;
                let mut j = start;
                while j < bytes.len() && !(0x40..=0x7E).contains(&bytes[j]) {
                    j += 1;
                }
                if j < bytes.len() {
                    let final_byte = bytes[j];
                    let params = &line[start..j];
                    if final_byte == b'm' {
                        flush(
                            &mut runs,
                            &mut current,
                            run_start_col,
                            fg,
                            bg,
                            bold,
                            italic,
                            underline,
                            reverse,
                            theme,
                        );
                        apply_sgr(
                            params,
                            theme,
                            &mut fg,
                            &mut bg,
                            &mut bold,
                            &mut italic,
                            &mut underline,
                            &mut reverse,
                        );
                        run_start_col = col;
                    }
                    i = j + 1;
                    continue;
                }
            } else if bytes[i + 1] == b']' {
                // OSC sequence terminated by BEL or ST (`\x1b\\`)
                let mut j = i + 2;
                while j < bytes.len() {
                    if bytes[j] == 0x07 {
                        j += 1;
                        break;
                    }
                    if bytes[j] == 0x1B && j + 1 < bytes.len() && bytes[j + 1] == b'\\' {
                        j += 2;
                        break;
                    }
                    j += 1;
                }
                i = j;
                continue;
            }
        }

        // Decode next UTF-8 char
        let ch = line[i..].chars().next().unwrap();
        if current.is_empty() {
            run_start_col = col;
        }
        if ch == '\t' {
            let spaces = 4 - (col % 4);
            for _ in 0..spaces {
                current.push(' ');
            }
            col += spaces;
        } else if !ch.is_control() {
            current.push(ch);
            col += 1;
        }
        i += ch.len_utf8();
    }

    flush(
        &mut runs,
        &mut current,
        run_start_col,
        fg,
        bg,
        bold,
        italic,
        underline,
        reverse,
        theme,
    );
    runs
}

#[allow(clippy::too_many_arguments)]
fn apply_sgr(
    params: &str,
    theme: &TerminalTheme,
    fg: &mut Color,
    bg: &mut Option<Color>,
    bold: &mut bool,
    italic: &mut bool,
    underline: &mut bool,
    reverse: &mut bool,
) {
    if params.is_empty() {
        *fg = theme.fg;
        *bg = None;
        *bold = false;
        *italic = false;
        *underline = false;
        *reverse = false;
        return;
    }
    let nums: Vec<u16> = params
        .split(';')
        .map(|s| s.parse::<u16>().unwrap_or(0))
        .collect();
    let mut idx = 0usize;
    while idx < nums.len() {
        match nums[idx] {
            0 => {
                *fg = theme.fg;
                *bg = None;
                *bold = false;
                *italic = false;
                *underline = false;
                *reverse = false;
            }
            1 => *bold = true,
            3 => *italic = true,
            4 => *underline = true,
            7 => *reverse = true,
            22 => *bold = false,
            23 => *italic = false,
            24 => *underline = false,
            27 => *reverse = false,
            30..=37 => *fg = theme.palette[(nums[idx] - 30) as usize],
            39 => *fg = theme.fg,
            40..=47 => *bg = Some(theme.palette[(nums[idx] - 40) as usize]),
            49 => *bg = None,
            90..=97 => *fg = theme.palette[(nums[idx] - 90 + 8) as usize],
            100..=107 => *bg = Some(theme.palette[(nums[idx] - 100 + 8) as usize]),
            38 => {
                if let Some((c, advance)) = parse_extended_color(&nums[idx + 1..], theme) {
                    *fg = c;
                    idx += advance;
                }
            }
            48 => {
                if let Some((c, advance)) = parse_extended_color(&nums[idx + 1..], theme) {
                    *bg = Some(c);
                    idx += advance;
                }
            }
            _ => {}
        }
        idx += 1;
    }
}

fn parse_extended_color(rest: &[u16], theme: &TerminalTheme) -> Option<(Color, usize)> {
    match rest.first().copied()? {
        5 if rest.len() >= 2 => Some((xterm_256(rest[1] as u8, theme), 2)),
        2 if rest.len() >= 4 => Some((
            Color::rgb(rest[1] as u8, rest[2] as u8, rest[3] as u8),
            4,
        )),
        _ => None,
    }
}

fn xterm_256(n: u8, theme: &TerminalTheme) -> Color {
    if n < 16 {
        return theme.palette[n as usize];
    }
    if n >= 232 {
        let g = 8 + (n - 232) * 10;
        return Color::rgb(g, g, g);
    }
    let idx = n - 16;
    let r = idx / 36;
    let g = (idx % 36) / 6;
    let b = idx % 6;
    let map = |v: u8| if v == 0 { 0 } else { 55 + v * 40 };
    Color::rgb(map(r), map(g), map(b))
}

fn escape_html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ansi_24bit_and_bold_convert_to_html_and_vector_nodes() {
        let raw = "\x1b[1;38;2;255;0;79mArchura\x1b[0m ready\n\x1b[32mOK\x1b[0m";
        let theme = TerminalTheme::default();
        let res = ansi_to_dom(raw, "tmux", &theme, 640.0, 320.0);
        assert!(res.dom_html.as_deref().unwrap().contains("#ff004f"));
        assert!(res.dom_html.as_deref().unwrap().contains("Archura"));
        assert!(res.root.children.iter().any(|n| n.text.as_deref() == Some("Archura") && n.style.font_weight == 700));
    }
}
