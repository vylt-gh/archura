use archura_core::{Color, DomSource, Rect, Role, StyleProvenance, TextAlign, UiNode, VisualStyle};
use std::collections::BTreeMap;
use std::fmt::Write as _;

use super::super::DomCaptureResult;

#[derive(Debug, Clone)]
pub struct TerminalTheme {
    pub font_family: String,
    pub font_size: f32,
    pub pad_x: f32,
    pub pad_y: f32,
    pub bg: Color,
    pub fg: Color,
    pub palette: [Color; 16],
    pub extra_colors: BTreeMap<u8, Color>,
}

impl Default for TerminalTheme {
    fn default() -> Self {
        let (fam, sz) = crate::fonts::default_font_for_app("kitty");
        Self {
            font_family: fam,
            font_size: sz,
            pad_x: 0.0,
            pad_y: 0.0,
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
            extra_colors: BTreeMap::new(),
        }
    }
}

/// Reads real font, padding, and theme colors from `~/.config/kitty/kitty.conf`
/// (recursively following `include ...` directives such as `include themes/tokyonight_night.conf`).
pub fn load_terminal_theme(emulator: &str) -> TerminalTheme {
    let mut theme = TerminalTheme::default();
    if emulator.contains("kitty") {
        // Kitty's built-in default font_size is 11.0pt (= 14.67px at 96 DPI) and window_padding_width = 0.
        theme.font_size = 11.0 * 96.0 / 72.0;
        theme.pad_x = 0.0;
        theme.pad_y = 0.0;
        if let Some(cfg) = dirs::config_dir() {
            let kitty_dir = cfg.join("kitty");
            let mut visited = std::collections::HashSet::new();
            parse_kitty_conf_file(&kitty_dir.join("kitty.conf"), &kitty_dir, &mut visited, &mut theme);
        }
    } else {
        theme.pad_x = 12.0;
        theme.pad_y = 12.0;
    }
    theme
}

fn parse_kitty_conf_file(
    path: &std::path::Path,
    base_dir: &std::path::Path,
    visited: &mut std::collections::HashSet<std::path::PathBuf>,
    theme: &mut TerminalTheme,
) {
    let canon = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if !visited.insert(canon) {
        return;
    }
    let Ok(text) = std::fs::read_to_string(path) else {
        return;
    };
    for line in text.lines() {
        let l = line.trim();
        if l.is_empty() || l.starts_with('#') {
            continue;
        }
        let mut parts = l.split_whitespace();
        let Some(key) = parts.next() else { continue };
        let rest = l[key.len()..].trim();
        match key {
            "include" if !rest.is_empty() => {
                let inc_path = if std::path::Path::new(rest).is_absolute() {
                    std::path::PathBuf::from(rest)
                } else {
                    base_dir.join(rest)
                };
                parse_kitty_conf_file(&inc_path, base_dir, visited, theme);
            }
            "font_family" if !rest.is_empty() && rest != "auto" => {
                // Strip kitty `family=...` key-value syntax if present
                let fam = rest
                    .strip_prefix("family=")
                    .map(|s| s.trim_matches('"').trim_matches('\''))
                    .unwrap_or(rest);
                theme.font_family = fam.to_string();
            }
            "font_size" => {
                if let Ok(pt) = rest.parse::<f32>()
                    && pt > 5.0
                    && pt < 64.0
                {
                    theme.font_size = pt * 96.0 / 72.0;
                }
            }
            "window_padding_width" => {
                let vals: Vec<f32> = rest
                    .split_whitespace()
                    .filter_map(|s| s.parse::<f32>().ok())
                    .collect();
                match vals.as_slice() {
                    [a] => {
                        theme.pad_x = *a;
                        theme.pad_y = *a;
                    }
                    [v, h] => {
                        theme.pad_y = *v;
                        theme.pad_x = *h;
                    }
                    [t, r, _b, l] => {
                        theme.pad_y = *t;
                        theme.pad_x = r.min(*l);
                    }
                    _ => {}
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
                if let Ok(idx) = k["color".len()..].parse::<u16>()
                    && idx < 256
                    && let Some(c) = Color::parse_css(rest)
                {
                    if idx < 16 {
                        theme.palette[idx as usize] = c;
                    } else {
                        theme.extra_colors.insert(idx as u8, c);
                    }
                }
            }
            _ => {}
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SpanStyle {
    fg: Color,
    bg: Option<Color>,
    bold: bool,
    dim: bool,
    italic: bool,
    underline: bool,
}

#[derive(Debug, Clone)]
struct StyledRun {
    col: usize,
    cols: usize,
    text: String,
    style: SpanStyle,
}

/// Converts ANSI-escaped terminal screen text into BOTH:
/// - Exact standalone zero-chrome HTML (`<pre>` + `<span>` with real configured font & colors)
/// - Exact layered vector `UiNode` tree (merged cell backgrounds + crisp box/block-drawing geometry + per-run `<text>`)
pub fn ansi_to_dom(
    raw_ansi: &str,
    emulator: &str,
    theme: &TerminalTheme,
    target_width: f32,
    target_height: f32,
) -> DomCaptureResult {
    ansi_to_dom_with_grid(raw_ansi, emulator, theme, target_width, target_height, None, None)
}

pub fn ansi_to_dom_with_grid(
    raw_ansi: &str,
    emulator: &str,
    theme: &TerminalTheme,
    target_width: f32,
    target_height: f32,
    grid_hint: Option<(usize, usize)>,
    crop_in_window: Option<Rect>,
) -> DomCaptureResult {
    let raw_lines: Vec<&str> = raw_ansi.lines().collect();
    let grid_rows = grid_hint
        .map(|(_, r)| r)
        .filter(|&r| r > 0)
        .unwrap_or_else(|| raw_lines.len().max(1));

    // Preliminary parse to determine max_cols if grid_hint wasn't provided
    let prelim_cols = grid_hint.map(|(c, _)| c).filter(|&c| c > 0);
    let mut lines: Vec<Vec<StyledRun>> = raw_lines
        .iter()
        .map(|line| parse_ansi_line(line, theme, prelim_cols.unwrap_or(0)))
        .collect();

    let grid_cols = prelim_cols.unwrap_or_else(|| {
        lines
            .iter()
            .map(|runs| runs.last().map(|r| r.col + r.cols).unwrap_or(0))
            .max()
            .unwrap_or(80)
            .max(20)
    });

    // If grid_hint wasn't provided, re-pad trailing non-default backgrounds to grid_cols
    if prelim_cols.is_none() {
        lines = raw_lines
            .iter()
            .map(|line| parse_ansi_line(line, theme, grid_cols))
            .collect();
    }

    // Measure exact OpenType glyph advance & line height from the real installed font file
    let metrics = crate::fonts::measure_font_metrics(&theme.font_family);
    let cell_w_ratio = metrics
        .as_ref()
        .map(|m| m.cell_width_ratio)
        .unwrap_or(0.6);
    let line_h_ratio = metrics
        .as_ref()
        .map(|m| m.line_height_ratio)
        .unwrap_or(1.25);

    let (w, h, cell_w, line_h, origin_x, origin_y, font_size) =
        if target_width > 40.0 && target_height > 40.0 && grid_hint.is_some() {
            // Exact terminal cell grid matched to the real pixel window geometry (e.g. kitty 142x70 in 1280x1412 -> 9x20px cells!)
            let avail_w = (target_width - 2.0 * theme.pad_x).max(1.0);
            let avail_h = (target_height - 2.0 * theme.pad_y).max(1.0);
            let cw = (avail_w / grid_cols as f32).floor().max(1.0);
            let ch = (avail_h / grid_rows as f32).floor().max(1.0);
            let ox = theme.pad_x + ((avail_w - cw * grid_cols as f32) * 0.5).floor();
            let oy = theme.pad_y + ((avail_h - ch * grid_rows as f32) * 0.5).floor();
            let fs = (cw / cell_w_ratio).clamp(8.0, 48.0);
            (target_width, target_height, cw, ch, ox, oy, fs)
        } else {
            let fs = theme.font_size.clamp(10.0, 32.0);
            let cw = fs * cell_w_ratio;
            let ch = (fs * line_h_ratio).round();
            let w = if target_width > 40.0 {
                target_width
            } else {
                (grid_cols as f32 * cw + theme.pad_x * 2.0).max(400.0)
            };
            let h = if target_height > 40.0 {
                target_height
            } else {
                (grid_rows as f32 * ch + theme.pad_y * 2.0).max(200.0)
            };
            (w, h, cw, ch, theme.pad_x, theme.pad_y, fs)
        };

    let mut root = UiNode::new("root", Role::Window, Rect::new(0.0, 0.0, w, h));
    root.name = Some(format!("Terminal ({emulator})"));
    root.style.bg_color = Some(theme.bg);
    root.style.fg_color = Some(theme.fg);
    root.style.font_family = Some(theme.font_family.clone());
    root.style.font_size = font_size;

    let mut html_lines = String::new();
    let mut seq = 0usize;
    let mut bg_nodes: Vec<UiNode> = Vec::new();
    let mut fg_nodes: Vec<UiNode> = Vec::new();

    for (row_idx, runs) in lines.iter().enumerate() {
        let y = origin_y + row_idx as f32 * line_h;
        html_lines.push_str("<div class=\"l\">");
        if runs.is_empty() {
            html_lines.push_str("&nbsp;");
        }

        // 1. Merge contiguous same-color background runs on this row into clean crisp <rect> layers
        let mut bg_span: Option<(usize, usize, Color)> = None;
        let flush_bg = |span: &mut Option<(usize, usize, Color)>,
                        seq: &mut usize,
                        bg_nodes: &mut Vec<UiNode>| {
            if let Some((start_col, end_col, bg_col)) = span.take()
                && end_col > start_col
                && bg_col != theme.bg
            {
                *seq += 1;
                let nid = format!("bg-{seq}");
                let bx = origin_x + start_col as f32 * cell_w;
                let bw = (end_col - start_col) as f32 * cell_w;
                let mut node = UiNode::new(nid, Role::Panel, Rect::new(bx, y, bw, line_h));
                node.style = VisualStyle {
                    provenance: StyleProvenance::ExactDom,
                    bg_color: Some(bg_col),
                    ..Default::default()
                };
                node.raw_attrs.insert("crisp".into(), "1".into());
                bg_nodes.push(node);
            }
        };

        for run in runs {
            if let Some(bg_col) = run.style.bg
                && bg_col != theme.bg
            {
                match bg_span {
                    Some((_, ref mut end_col, prev_col))
                        if prev_col == bg_col && *end_col == run.col =>
                    {
                        *end_col = run.col + run.cols;
                    }
                    _ => {
                        flush_bg(&mut bg_span, &mut seq, &mut bg_nodes);
                        bg_span = Some((run.col, run.col + run.cols, bg_col));
                    }
                }
            } else {
                flush_bg(&mut bg_span, &mut seq, &mut bg_nodes);
            }

            seq += 1;
            let nid = format!("t-{seq}");

            // Emit HTML span (preserving all real Unicode text for copy-paste)
            let eff_fg = if run.style.dim {
                blend_dim(run.style.fg, run.style.bg.unwrap_or(theme.bg))
            } else {
                run.style.fg
            };
            let mut css = format!("color:{};", eff_fg.to_css());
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

            // 2. Emit vector foreground nodes (splitting synthetic kitty box/block-drawing chars
            //    into seamless crisp cell geometry while keeping all real text as editable <text>!)
            if !run.text.trim().is_empty() {
                emit_run_vector_fg(
                    run,
                    y,
                    origin_x,
                    cell_w,
                    line_h,
                    font_size,
                    eff_fg,
                    &theme.font_family,
                    &mut seq,
                    &mut fg_nodes,
                );
            }
        }
        flush_bg(&mut bg_span, &mut seq, &mut bg_nodes);
        html_lines.push_str("</div>\n");
    }

    // Vertically coalesce touching background rects with identical (x, width, fill) across rows
    // (e.g. 68 sidebar rows -> 1 single crisp Inkscape-editable rect!)
    let merged_bg = coalesce_vertical_rects(bg_nodes);

    // Paint all background cell fills first, then crisp box/block primitives & editable text on top
    root.children.extend(merged_bg);
    root.children.extend(fg_nodes);

    // Apply rectangular region crop if the user dragged a sub-region over the terminal window
    let (out_w, out_h, html_body) = if let Some(crop) = crop_in_window
        && crop.width > 1.0
        && crop.height > 1.0
        && (crop.x > 0.5
            || crop.y > 0.5
            || (crop.width - w).abs() > 1.0
            || (crop.height - h).abs() > 1.0)
    {
        let cw = crop.width.min(w - crop.x.min(w)).max(1.0);
        let ch = crop.height.min(h - crop.y.min(h)).max(1.0);
        let cx2 = crop.x + cw;
        let cy2 = crop.y + ch;
        root.children.retain_mut(|n| {
            let b = n.bounds;
            if b.right() <= crop.x || b.x >= cx2 || b.bottom() <= crop.y || b.y >= cy2 {
                return false;
            }
            n.bounds.x -= crop.x;
            n.bounds.y -= crop.y;
            true
        });
        root.bounds = Rect::new(0.0, 0.0, cw, ch);
        let wrapped = format!(
            "<div style=\"position:relative;width:{cw:.0}px;height:{ch:.0}px;overflow:hidden;background:{bg};\"><div class=\"term\" style=\"position:absolute;left:{ox:.1}px;top:{oy:.1}px;\">\n{html_lines}</div></div>",
            bg = theme.bg.to_css(),
            ox = -crop.x,
            oy = -crop.y,
        );
        (cw, ch, wrapped)
    } else {
        (w, h, format!("<div class=\"term\">\n{html_lines}</div>"))
    };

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
    padding: {origin_y:.0}px {origin_x:.0}px;
    background: {bg};
    color: {fg};
    font-family: {font_css};
    font-size: {font_size:.2}px;
    line-height: {line_h:.1}px;
    white-space: pre;
    overflow: hidden;
  }}
  .l {{ height: {line_h:.1}px; }}
</style>
</head>
<body>
{html_body}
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
        width: out_w,
        height: out_h,
        scale_factor: 1.0,
        notes: Vec::new(),
        needs_pixel_enrichment: false,
    }
}

fn coalesce_vertical_rects(rects: Vec<UiNode>) -> Vec<UiNode> {
    let mut out: Vec<UiNode> = Vec::with_capacity(rects.len());
    for r in rects {
        let merged = out.iter_mut().rev().take(8).find(|prev| {
            prev.style.bg_color == r.style.bg_color
                && (prev.bounds.x - r.bounds.x).abs() < 0.05
                && (prev.bounds.width - r.bounds.width).abs() < 0.05
                && ((prev.bounds.y + prev.bounds.height) - r.bounds.y).abs() < 0.1
        });
        if let Some(prev) = merged {
            prev.bounds.height = (r.bounds.y + r.bounds.height) - prev.bounds.y;
        } else {
            out.push(r);
        }
    }
    out
}

fn blend_dim(fg: Color, bg: Color) -> Color {
    let mix = |a: u8, b: u8| ((a as f32 * 0.65) + (b as f32 * 0.35)).round().clamp(0.0, 255.0) as u8;
    Color::rgb(mix(fg.r, bg.r), mix(fg.g, bg.g), mix(fg.b, bg.b))
}

/// Returns `(rx_offset, ry_offset, rw, rh)` inside a single `(cell_w, line_h)` cell for
/// Kitty's seamless synthetic box-drawing / block-element primitives, or `None` for normal text.
fn box_block_rect(ch: char, cell_w: f32, line_h: f32) -> Option<(f32, f32, f32, f32)> {
    let half_h = (line_h * 0.5).floor();
    let bot_h = line_h - half_h;
    let half_w = (cell_w * 0.5).floor();
    let heavy_w = (cell_w / 3.0).round().clamp(2.0, 4.0);
    let heavy_x = ((cell_w - heavy_w) * 0.5).floor();
    let light_w = 1.0f32;
    let light_x = ((cell_w - light_w) * 0.5).floor();
    let heavy_hy = ((line_h - heavy_w) * 0.5).floor();
    let light_hy = ((line_h - light_w) * 0.5).floor();
    match ch {
        '▀' => Some((0.0, 0.0, cell_w, half_h)),          // U+2580 UPPER HALF BLOCK
        '▄' => Some((0.0, half_h, cell_w, bot_h)),        // U+2584 LOWER HALF BLOCK
        '█' => Some((0.0, 0.0, cell_w, line_h)),          // U+2588 FULL BLOCK
        '▌' => Some((0.0, 0.0, half_w, line_h)),          // U+258C LEFT HALF BLOCK
        '▐' => Some((half_w, 0.0, cell_w - half_w, line_h)), // U+2590 RIGHT HALF BLOCK
        '┃' => Some((heavy_x, 0.0, heavy_w, line_h)),     // U+2503 BOX DRAWINGS HEAVY VERTICAL
        '╹' => Some((heavy_x, 0.0, heavy_w, half_h)),     // U+2579 BOX DRAWINGS HEAVY UP
        '╻' => Some((heavy_x, half_h, heavy_w, bot_h)),   // U+257B BOX DRAWINGS HEAVY DOWN
        '│' => Some((light_x, 0.0, light_w, line_h)),     // U+2502 BOX DRAWINGS LIGHT VERTICAL
        '╵' => Some((light_x, 0.0, light_w, half_h)),     // U+2575 BOX DRAWINGS LIGHT UP
        '╷' => Some((light_x, half_h, light_w, bot_h)),   // U+2577 BOX DRAWINGS LIGHT DOWN
        '─' => Some((0.0, light_hy, cell_w, light_w)),    // U+2500 BOX DRAWINGS LIGHT HORIZONTAL
        '━' => Some((0.0, heavy_hy, cell_w, heavy_w)),    // U+2501 BOX DRAWINGS HEAVY HORIZONTAL
        _ => None,
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_run_vector_fg(
    run: &StyledRun,
    y: f32,
    origin_x: f32,
    cell_w: f32,
    line_h: f32,
    font_size: f32,
    eff_fg: Color,
    font_family: &str,
    seq: &mut usize,
    out: &mut Vec<UiNode>,
) {
    let mut text_buf = String::new();
    let mut text_start_col = run.col;
    let mut cur_col = run.col;
    let mut active_block: Option<(char, usize, usize)> = None;

    let flush_text = |buf: &mut String, start_col: usize, seq: &mut usize, out: &mut Vec<UiNode>| {
        if buf.trim().is_empty() {
            buf.clear();
            return;
        }
        *seq += 1;
        let nid = format!("t-{seq}");
        let x = origin_x + start_col as f32 * cell_w;
        let text_cols: usize = if buf.chars().count() == run.text.chars().count() {
            run.cols
        } else {
            buf.chars().map(char_display_width).sum()
        };
        let rw = (text_cols.max(1) as f32 * cell_w).max(cell_w);
        let mut node = UiNode::new(nid.clone(), Role::Text, Rect::new(x, y, rw, line_h));
        node.dom_id = Some(nid);
        node.tag = Some("span".into());
        node.text = Some(std::mem::take(buf));
        node.style = VisualStyle {
            provenance: StyleProvenance::ExactDom,
            bg_color: None,
            fg_color: Some(eff_fg),
            font_family: Some(font_family.to_string()),
            font_size,
            font_weight: if run.style.bold { 700 } else { 400 },
            italic: run.style.italic,
            underline: run.style.underline,
            text_align: TextAlign::Left,
            ..Default::default()
        };
        out.push(node);
    };

    let flush_block = |blk: &mut Option<(char, usize, usize)>, seq: &mut usize, out: &mut Vec<UiNode>| {
        if let Some((ch, start_col, count)) = blk.take()
            && let Some((ox, oy, rw, rh)) = box_block_rect(ch, cell_w, line_h)
        {
            // Horizontal-filling blocks (`▀`, `▄`, `█`, `─`, `━`) coalesce across repeated cells into 1 crisp rect!
            let is_horiz_full = (rw - cell_w).abs() < 0.01 && ox.abs() < 0.01;
            if is_horiz_full {
                *seq += 1;
                let nid = format!("bx-{seq}");
                let bx = origin_x + start_col as f32 * cell_w;
                let mut node = UiNode::new(
                    nid,
                    Role::Panel,
                    Rect::new(bx, y + oy, count as f32 * cell_w, rh),
                );
                node.style = VisualStyle {
                    provenance: StyleProvenance::ExactDom,
                    bg_color: Some(eff_fg),
                    ..Default::default()
                };
                node.raw_attrs.insert("crisp".into(), "1".into());
                out.push(node);
            } else {
                for k in 0..count {
                    *seq += 1;
                    let nid = format!("bx-{seq}");
                    let bx = origin_x + (start_col + k) as f32 * cell_w + ox;
                    let mut node = UiNode::new(nid, Role::Panel, Rect::new(bx, y + oy, rw, rh));
                    node.style = VisualStyle {
                        provenance: StyleProvenance::ExactDom,
                        bg_color: Some(eff_fg),
                        ..Default::default()
                    };
                    node.raw_attrs.insert("crisp".into(), "1".into());
                    out.push(node);
                }
            }
        }
    };

    let single_text_run = !run.text.chars().any(|c| box_block_rect(c, cell_w, line_h).is_some());
    for ch in run.text.chars() {
        let ch_w = if single_text_run && run.text.chars().count() == 1 {
            run.cols.max(char_display_width(ch))
        } else {
            char_display_width(ch)
        };
        if box_block_rect(ch, cell_w, line_h).is_some() {
            flush_text(&mut text_buf, text_start_col, seq, out);
            match active_block {
                Some((prev_ch, _, ref mut cnt)) if prev_ch == ch => {
                    *cnt += 1;
                }
                _ => {
                    flush_block(&mut active_block, seq, out);
                    active_block = Some((ch, cur_col, 1));
                }
            }
        } else {
            flush_block(&mut active_block, seq, out);
            if text_buf.is_empty() {
                text_start_col = cur_col;
            }
            text_buf.push(ch);
        }
        cur_col += ch_w;
    }

    flush_text(&mut text_buf, text_start_col, seq, out);
    flush_block(&mut active_block, seq, out);
}

fn parse_ansi_line(line: &str, theme: &TerminalTheme, fill_to_cols: usize) -> Vec<StyledRun> {
    let mut runs: Vec<StyledRun> = Vec::new();
    let mut fg = theme.fg;
    let mut bg: Option<Color> = None;
    let mut bold = false;
    let mut dim = false;
    let mut italic = false;
    let mut underline = false;
    let mut reverse = false;

    let mut current = String::new();
    let mut run_start_col = 0usize;
    let mut col = 0usize;

    let flush = |runs: &mut Vec<StyledRun>,
                 current: &mut String,
                 run_start_col: usize,
                 end_col: usize,
                 fg: Color,
                 bg: Option<Color>,
                 bold: bool,
                 dim: bool,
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
        let span_cols = end_col
            .saturating_sub(run_start_col)
            .max(current.chars().map(char_display_width).sum());
        runs.push(StyledRun {
            col: run_start_col,
            cols: span_cols,
            text: std::mem::take(current),
            style: SpanStyle {
                fg: eff_fg,
                bg: eff_bg,
                bold,
                dim,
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
                            col,
                            fg,
                            bg,
                            bold,
                            dim,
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
                            &mut dim,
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
                // OSC sequence terminated by BEL (`\x07`) or ST (`\x1b\\`)
                let payload_start = i + 2;
                let mut j = payload_start;
                let mut payload_end = bytes.len();
                while j < bytes.len() {
                    if bytes[j] == 0x07 {
                        payload_end = j;
                        j += 1;
                        break;
                    }
                    if bytes[j] == 0x1B && j + 1 < bytes.len() && bytes[j + 1] == b'\\' {
                        payload_end = j;
                        j += 2;
                        break;
                    }
                    j += 1;
                }
                let osc = &line[payload_start..payload_end];
                // Kitty OSC 66 Text Sizing Protocol: `\x1b]66;<meta>;<text>\x07`
                // Used by modern TUIs (OpenCode, etc.) to set exact cell widths for symbols like `—`, `•`, `▼`, `×`, `·`!
                // Flush before and after so explicit `w=N` width stays isolated on its own StyledRun.
                if let Some(rest) = osc.strip_prefix("66;")
                    && let Some((meta, text)) = rest.split_once(';')
                    && !text.is_empty()
                {
                    flush(
                        &mut runs,
                        &mut current,
                        run_start_col,
                        col,
                        fg,
                        bg,
                        bold,
                        dim,
                        italic,
                        underline,
                        reverse,
                        theme,
                    );
                    let explicit_w = meta.split(':').find_map(|kv| {
                        kv.strip_prefix("w=").and_then(|v| v.parse::<usize>().ok())
                    });
                    let w = explicit_w
                        .unwrap_or_else(|| text.chars().map(char_display_width).sum())
                        .max(1);
                    run_start_col = col;
                    current.push_str(text);
                    col += w;
                    flush(
                        &mut runs,
                        &mut current,
                        run_start_col,
                        col,
                        fg,
                        bg,
                        bold,
                        dim,
                        italic,
                        underline,
                        reverse,
                        theme,
                    );
                    run_start_col = col;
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
            col += char_display_width(ch);
        }
        i += ch.len_utf8();
    }

    flush(
        &mut runs,
        &mut current,
        run_start_col,
        col,
        fg,
        bg,
        bold,
        dim,
        italic,
        underline,
        reverse,
        theme,
    );

    // Kitty trims trailing spaces after the final SGR on a row (e.g. blank shaded sidebar rows
    // ending with `\x1b[48:2:32:34:48m`). Extend any active non-default background to `fill_to_cols`!
    let (eff_fg, eff_bg) = if reverse {
        (bg.unwrap_or(theme.bg), Some(fg))
    } else {
        (fg, bg)
    };
    if fill_to_cols > col
        && let Some(bg_col) = eff_bg
        && bg_col != theme.bg
    {
        let missing = fill_to_cols - col;
        runs.push(StyledRun {
            col,
            cols: missing,
            text: " ".repeat(missing),
            style: SpanStyle {
                fg: eff_fg,
                bg: Some(bg_col),
                bold,
                dim,
                italic,
                underline,
            },
        });
    }

    runs
}

#[allow(clippy::too_many_arguments)]
fn apply_sgr(
    params: &str,
    theme: &TerminalTheme,
    fg: &mut Color,
    bg: &mut Option<Color>,
    bold: &mut bool,
    dim: &mut bool,
    italic: &mut bool,
    underline: &mut bool,
    reverse: &mut bool,
) {
    if params.is_empty() {
        *fg = theme.fg;
        *bg = None;
        *bold = false;
        *dim = false;
        *italic = false;
        *underline = false;
        *reverse = false;
        return;
    }

    let tokens: Vec<&str> = params.split(';').collect();
    let mut idx = 0usize;
    while idx < tokens.len() {
        let tok = tokens[idx];
        // Handle ITU T.416 colon-separated subparameters (emitted by kitty `get-text --ansi`!):
        //   38:2:R:G:B  /  38:2::R:G:B  /  38:2:CS:R:G:B  /  38:5:N
        //   48:2:R:G:B  /  48:2::R:G:B  /  48:5:N
        //   4:0 (off) / 4:1..5 (underline styles), 58:... (underline color)
        if tok.contains(':') {
            let subs: Vec<Option<u16>> = tok
                .split(':')
                .map(|s| if s.is_empty() { None } else { s.parse::<u16>().ok() })
                .collect();
            match subs.first().copied().flatten() {
                Some(38) => {
                    if let Some(c) = parse_colon_color(&subs[1..], theme) {
                        *fg = c;
                    }
                }
                Some(48) => {
                    if let Some(c) = parse_colon_color(&subs[1..], theme) {
                        *bg = Some(c);
                    }
                }
                Some(4) => {
                    *underline = subs.get(1).copied().flatten().unwrap_or(1) != 0;
                }
                Some(58) => {
                    // Underline color — preserve current fg/bg without resetting
                }
                _ => {}
            }
            idx += 1;
            continue;
        }

        let code = if tok.is_empty() {
            0
        } else if let Ok(v) = tok.parse::<u16>() {
            v
        } else {
            idx += 1;
            continue;
        };

        match code {
            0 => {
                *fg = theme.fg;
                *bg = None;
                *bold = false;
                *dim = false;
                *italic = false;
                *underline = false;
                *reverse = false;
            }
            1 => *bold = true,
            2 => *dim = true,
            3 => *italic = true,
            4 => *underline = true,
            7 => *reverse = true,
            22 => {
                *bold = false;
                *dim = false;
            }
            23 => *italic = false,
            24 => *underline = false,
            27 => *reverse = false,
            30..=37 => *fg = theme.palette[(code - 30) as usize],
            39 => *fg = theme.fg,
            40..=47 => *bg = Some(theme.palette[(code - 40) as usize]),
            49 => *bg = None,
            90..=97 => *fg = theme.palette[(code - 90 + 8) as usize],
            100..=107 => *bg = Some(theme.palette[(code - 100 + 8) as usize]),
            38 => {
                if let Some((c, advance)) = parse_semicolon_color(&tokens[idx + 1..], theme) {
                    *fg = c;
                    idx += advance;
                }
            }
            48 => {
                if let Some((c, advance)) = parse_semicolon_color(&tokens[idx + 1..], theme) {
                    *bg = Some(c);
                    idx += advance;
                }
            }
            58 => {
                if let Some((_, advance)) = parse_semicolon_color(&tokens[idx + 1..], theme) {
                    idx += advance;
                }
            }
            _ => {}
        }
        idx += 1;
    }
}

fn parse_colon_color(subs: &[Option<u16>], theme: &TerminalTheme) -> Option<Color> {
    match subs.first().copied().flatten()? {
        5 => {
            let n = subs.get(1).copied().flatten()? as u8;
            Some(xterm_256(n, theme))
        }
        2 => {
            // Standard ITU form has a colorspace slot (`2::R:G:B` -> len >= 5),
            // while kitty's compact form omits it (`2:R:G:B` -> len == 4).
            if subs.len() >= 5 {
                let r = subs[2].unwrap_or(0) as u8;
                let g = subs[3].unwrap_or(0) as u8;
                let b = subs[4].unwrap_or(0) as u8;
                Some(Color::rgb(r, g, b))
            } else if subs.len() >= 4 {
                let r = subs[1].unwrap_or(0) as u8;
                let g = subs[2].unwrap_or(0) as u8;
                let b = subs[3].unwrap_or(0) as u8;
                Some(Color::rgb(r, g, b))
            } else {
                None
            }
        }
        _ => None,
    }
}

fn parse_semicolon_color(rest: &[&str], theme: &TerminalTheme) -> Option<(Color, usize)> {
    let mode = rest.first()?.parse::<u16>().ok()?;
    match mode {
        5 if rest.len() >= 2 => {
            let n = rest[1].parse::<u16>().ok()? as u8;
            Some((xterm_256(n, theme), 2))
        }
        2 if rest.len() >= 4 => {
            let r = rest[1].parse::<u16>().ok()? as u8;
            let g = rest[2].parse::<u16>().ok()? as u8;
            let b = rest[3].parse::<u16>().ok()? as u8;
            Some((Color::rgb(r, g, b), 4))
        }
        _ => None,
    }
}

fn xterm_256(n: u8, theme: &TerminalTheme) -> Color {
    if n < 16 {
        return theme.palette[n as usize];
    }
    if let Some(&c) = theme.extra_colors.get(&n) {
        return c;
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

fn char_display_width(ch: char) -> usize {
    let cp = ch as u32;
    // Zero-width combining marks, joiners, variation selectors, BOM
    if matches!(
        cp,
        0x0300..=0x036F
            | 0x1AB0..=0x1AFF
            | 0x1DC0..=0x1DFF
            | 0x200B..=0x200F
            | 0x202A..=0x202E
            | 0x2060..=0x2064
            | 0x20D0..=0x20FF
            | 0xFE00..=0xFE0F
            | 0xFE20..=0xFE2F
            | 0xFEFF
            | 0xE0100..=0xE01EF
    ) {
        return 0;
    }
    // East Asian Wide / Fullwidth + Emoji Presentation blocks (2 terminal cells)
    if matches!(
        cp,
        0x1100..=0x115F
            | 0x231A..=0x231B
            | 0x2329..=0x232A
            | 0x23E9..=0x23EC
            | 0x23F0
            | 0x23F3
            | 0x25FD..=0x25FE
            | 0x2614..=0x2615
            | 0x2648..=0x2653
            | 0x267F
            | 0x2693
            | 0x26A1
            | 0x26AA..=0x26AB
            | 0x26BD..=0x26BE
            | 0x26C4..=0x26C5
            | 0x26CE
            | 0x26D4
            | 0x26EA
            | 0x26F2..=0x26F3
            | 0x26F5
            | 0x26FA
            | 0x26FD
            | 0x2705
            | 0x270A..=0x270B
            | 0x2728
            | 0x274C
            | 0x274E
            | 0x2753..=0x2755
            | 0x2757
            | 0x2795..=0x2797
            | 0x27B0
            | 0x27BF
            | 0x2B1B..=0x2B1C
            | 0x2B50
            | 0x2B55
            | 0x2E80..=0x303E
            | 0x3040..=0x3247
            | 0x3250..=0x4DBF
            | 0x4E00..=0xA4CF
            | 0xA960..=0xA97F
            | 0xAC00..=0xD7A3
            | 0xF900..=0xFAFF
            | 0xFE10..=0xFE19
            | 0xFE30..=0xFE6F
            | 0xFF00..=0xFF60
            | 0xFFE0..=0xFFE6
            | 0x1F004
            | 0x1F0CF
            | 0x1F18E
            | 0x1F191..=0x1F19A
            | 0x1F1E6..=0x1F1FF
            | 0x1F201..=0x1F251
            | 0x1F300..=0x1FAFF
            | 0x20000..=0x323AF
    ) {
        return 2;
    }
    1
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

    #[test]
    fn kitty_colon_sgr_osc66_and_trailing_bg_parse_accurately() {
        let mut theme = TerminalTheme::default();
        theme.bg = Color::rgb(26, 27, 38);
        let raw = "\x1b[22;1;38:2:255:150:108mVerified:\x1b[22;38:2:200:211:245m checks out \x1b]66;w=1;—\x07 ok\x1b[48:2:32:34:48m";
        let res = ansi_to_dom_with_grid(raw, "kitty", &theme, 1280.0, 1412.0, Some((142, 70)), None);
        assert!(
            res.root.children.iter().any(|n| {
                n.text.as_deref() == Some("Verified:")
                    && n.style.font_weight == 700
                    && n.style.fg_color == Some(Color::rgb(255, 150, 108))
            }),
            "expected bold orange Verified: from kitty colon SGR"
        );
        assert!(
            res.root.children.iter().any(|n| {
                n.text.as_deref().is_some_and(|t| t.contains("—"))
            }),
            "expected em-dash extracted from Kitty OSC 66 sequence"
        );
        assert!(
            res.root.children.iter().any(|n| {
                n.style.bg_color == Some(Color::rgb(32, 34, 48)) && n.bounds.width > 100.0
            }),
            "expected trailing sidebar background filled to right edge of 142-col grid"
        );

        // Verify region crop translates coordinates and clips dimensions cleanly
        let cropped = ansi_to_dom_with_grid(
            raw,
            "kitty",
            &theme,
            1280.0,
            1412.0,
            Some((142, 70)),
            Some(Rect::new(20.0, 0.0, 400.0, 100.0)),
        );
        assert_eq!(cropped.width, 400.0);
        assert_eq!(cropped.height, 100.0);
        assert!(cropped.dom_html.as_deref().unwrap().contains("overflow:hidden"));
    }

    #[test]
    fn wide_unicode_and_osc66_align_subsequent_box_borders() {
        let theme = TerminalTheme::default();
        let raw = "🔥│\n日本│\n\x1b]66;w=2;—\x07│";
        let res = ansi_to_dom_with_grid(raw, "kitty", &theme, 800.0, 200.0, Some((80, 10)), None);
        // cell_w = floor(800 / 80) = 10.0, light_x = floor((10 - 1) / 2) = 4.0
        let borders: Vec<f32> = res
            .root
            .children
            .iter()
            .filter(|n| n.id.starts_with("bx-"))
            .map(|n| n.bounds.x)
            .collect();
        assert_eq!(borders.len(), 3, "expected 3 vertical border rects, got {borders:?}");
        // Row 0: 🔥 (2 cols) -> border at col 2 -> x = 24.0
        assert!((borders[0] - 24.0).abs() < 0.1, "expected 🔥 border at 24.0, got {}", borders[0]);
        // Row 1: 日本 (4 cols) -> border at col 4 -> x = 44.0
        assert!((borders[1] - 44.0).abs() < 0.1, "expected 日本 border at 44.0, got {}", borders[1]);
        // Row 2: OSC 66 w=2 -> border at col 2 -> x = 24.0
        assert!((borders[2] - 24.0).abs() < 0.1, "expected OSC 66 w=2 border at 24.0, got {}", borders[2]);
    }
}
