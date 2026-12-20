use archura_core::{Color, Rect, Role, UiNode};
use image::{Rgba, RgbaImage};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// Vectorizes native desktop UI chrome elements (GTK3/GTK4/Qt/Inkscape) on top of `__chrome__`:
/// 1. Color palette / color-picker swatches & solid color bars -> crisp `<rect>`s (+ None red `X`).
/// 2. Scrollbars (`archura_scrollbar == "1"`) -> crisp track `<rect>` + rounded pill thumb `<rect>`.
/// 3. Control chrome (separators, spinbutton frames + dividers + `−`/`+`, combobox & input frames,
///    active tab underline bars, active/depressed toggle & radio button highlights).
/// 4. Real on-disk `.svg` icon theme matching (`resvg` pixel-verified against the live screenshot,
///    `MAE <= 7.5/255`) -> clean CSS-free inline `<svg>` paths with zero potrace wobble!
///
/// Every vectorized element is cleanly erased from `chrome` in-place so zero raster ghosting
/// remains, while any unverified/complex widget stays honest 1:1 pixels on `chrome`.
pub fn vectorize_native_chrome(
    root: &UiNode,
    orig: &RgbaImage,
    chrome: &mut RgbaImage,
    scale_x: f32,
    scale_y: f32,
    app_name_hint: &str,
) -> Vec<UiNode> {
    let sx = scale_x.max(1.0);
    let sy = scale_y.max(1.0);
    let mut out = Vec::new();
    let mut next_id = 1usize;

    // Track pixel boxes already vectorized as icons/controls so overlapping AT-SPI2 nodes
    // (e.g. a `ListItem` wrapping a `Radio` tool button) are never processed twice.
    let mut claimed_boxes: Vec<(u32, u32, u32, u32)> = Vec::new();

    // Pass 1: Color palette swatches & solid color bars (e.g. Inkscape's 278 palette squares)
    vectorize_swatches_and_bars(root, orig, chrome, sx, sy, &mut out, &mut next_id, &mut claimed_boxes);

    // Pass 2: Scrollbars (track + rounded pill thumb)
    vectorize_scrollbars(root, orig, chrome, sx, sy, &mut out, &mut next_id);

    // Pass 3: Separators, SpinButtons (frame + dividers + `-`/`+`), ComboBoxes, Inputs,
    //         Active Tab underline bars, and Active/Depressed Toggle/Radio button frames.
    vectorize_control_frames(root, orig, chrome, sx, sy, &mut out, &mut next_id);

    // Pass 4: Pixel-verified real on-disk `.svg` icon theme replacement
    vectorize_icons_from_theme(
        root,
        orig,
        chrome,
        sx,
        sy,
        app_name_hint,
        &mut out,
        &mut next_id,
        &mut claimed_boxes,
    );

    out
}

fn color_dist(a: Color, b: Color) -> i32 {
    (a.r as i32 - b.r as i32).abs()
        + (a.g as i32 - b.g as i32).abs()
        + (a.b as i32 - b.b as i32).abs()
}

fn map_rect(b: Rect, sx: f32, sy: f32, img: &RgbaImage) -> Option<(u32, u32, u32, u32)> {
    let x = (b.x * sx).round().max(0.0) as u32;
    let y = (b.y * sy).round().max(0.0) as u32;
    let x2 = (b.right() * sx).round().min(img.width() as f32).max(0.0) as u32;
    let y2 = (b.bottom() * sy).round().min(img.height() as f32).max(0.0) as u32;
    if x2 <= x + 1 || y2 <= y + 1 {
        return None;
    }
    Some((x, y, x2 - x, y2 - y))
}

fn boxes_overlap_heavily(a: (u32, u32, u32, u32), b: (u32, u32, u32, u32)) -> bool {
    let ix0 = a.0.max(b.0);
    let iy0 = a.1.max(b.1);
    let ix1 = (a.0 + a.2).min(b.0 + b.2);
    let iy1 = (a.1 + a.3).min(b.1 + b.3);
    if ix1 <= ix0 || iy1 <= iy0 {
        return false;
    }
    let inter = (ix1 - ix0) * (iy1 - iy0);
    let min_area = (a.2 * a.3).min(b.2 * b.3).max(1);
    inter * 2 >= min_area
}

fn mode_color_in_rect(img: &RgbaImage, x: u32, y: u32, w: u32, h: u32) -> (Color, f32) {
    let mut counts: HashMap<(u8, u8, u8), u32> = HashMap::new();
    let mut total = 0u32;
    let x1 = (x + w).min(img.width());
    let y1 = (y + h).min(img.height());
    for py in y..y1 {
        for px in x..x1 {
            let p = img.get_pixel(px, py).0;
            *counts.entry((p[0], p[1], p[2])).or_insert(0) += 1;
            total += 1;
        }
    }
    if total == 0 {
        return (Color::rgb(40, 40, 40), 0.0);
    }
    let ((r, g, b), _) = counts.into_iter().max_by_key(|&(_, v)| v).unwrap();
    let best = Color::rgb(r, g, b);
    let mut matching = 0u32;
    for py in y..y1 {
        for px in x..x1 {
            let p = img.get_pixel(px, py).0;
            if color_dist(Color::rgb(p[0], p[1], p[2]), best) <= 8 {
                matching += 1;
            }
        }
    }
    (best, matching as f32 / total as f32)
}

fn sample_outer_bg(img: &RgbaImage, x: u32, y: u32, w: u32, h: u32) -> Color {
    let mut counts: HashMap<(u8, u8, u8), u32> = HashMap::new();
    let mut add = |px: u32, py: u32| {
        if px < img.width() && py < img.height() {
            let p = img.get_pixel(px, py).0;
            *counts.entry((p[0], p[1], p[2])).or_insert(0) += 1;
        }
    };
    if y >= 2 {
        for px in (x..(x + w).min(img.width())).step_by(3) {
            add(px, y - 2);
        }
    }
    if y + h + 1 < img.height() {
        for px in (x..(x + w).min(img.width())).step_by(3) {
            add(px, y + h + 1);
        }
    }
    if x >= 2 {
        for py in (y..(y + h).min(img.height())).step_by(3) {
            add(x - 2, py);
        }
    }
    if x + w + 1 < img.width() {
        for py in (y..(y + h).min(img.height())).step_by(3) {
            add(x + w + 1, py);
        }
    }
    counts
        .into_iter()
        .max_by_key(|&(_, v)| v)
        .map(|((r, g, b), _)| Color::rgb(r, g, b))
        .unwrap_or(Color::rgb(45, 45, 45))
}

fn fill_chrome_rect(chrome: &mut RgbaImage, x: u32, y: u32, w: u32, h: u32, col: Color) {
    let px_col = Rgba([col.r, col.g, col.b, 255]);
    let x1 = (x + w).min(chrome.width());
    let y1 = (y + h).min(chrome.height());
    for py in y..y1 {
        for px in x..x1 {
            chrome.put_pixel(px, py, px_col);
        }
    }
}

fn erase_chrome_per_row(
    orig: &RgbaImage,
    chrome: &mut RgbaImage,
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    bg: Color,
) {
    let x1 = (x + w).min(chrome.width());
    let y1 = (y + h).min(chrome.height());
    let sx0 = x.saturating_sub(2);
    let sx1 = (x1 + 2).min(orig.width());
    let mut row_counts: HashMap<(u8, u8, u8), u32> = HashMap::new();
    for py in y..y1 {
        row_counts.clear();
        for sx in sx0..sx1 {
            let p = orig.get_pixel(sx, py).0;
            if color_dist(Color::rgb(p[0], p[1], p[2]), bg) <= 18 {
                *row_counts.entry((p[0], p[1], p[2])).or_insert(0) += 1;
            }
        }
        let fill = row_counts
            .iter()
            .max_by_key(|&(_, &v)| v)
            .filter(|&(_, &v)| v >= 2)
            .map(|(&(r, g, b), _)| Rgba([r, g, b, 255]))
            .unwrap_or(Rgba([bg.r, bg.g, bg.b, 255]));
        for px in x..x1 {
            chrome.put_pixel(px, py, fill);
        }
    }
}

fn make_vec_rect(
    id: String,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    fill: Option<Color>,
    stroke: Option<Color>,
    border_width: f32,
    radius: f32,
    crisp: bool,
) -> UiNode {
    let mut n = UiNode::new(id, Role::Panel, Rect::new(x, y, w, h));
    n.style.bg_color = fill;
    n.style.border_color = stroke;
    n.style.border_width = border_width;
    n.style.border_radius = radius;
    n.raw_attrs.insert("chrome_vector".into(), "1".into());
    if crisp {
        n.raw_attrs.insert("crisp".into(), "1".into());
    }
    n
}

fn make_vec_svg(id: String, x: f32, y: f32, w: f32, h: f32, svg_xml: String) -> UiNode {
    let mut n = UiNode::new(id, Role::Svg, Rect::new(x, y, w, h));
    n.inline_svg = Some(svg_xml);
    n.raw_attrs.insert("chrome_vector".into(), "1".into());
    n
}

// ---------------------------------------------------------------------------
// Pass 1: Color palette / color picker swatches & solid layer color bars
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn vectorize_swatches_and_bars(
    node: &UiNode,
    orig: &RgbaImage,
    chrome: &mut RgbaImage,
    sx: f32,
    sy: f32,
    out: &mut Vec<UiNode>,
    next_id: &mut usize,
    claimed: &mut Vec<(u32, u32, u32, u32)>,
) {
    if !node.states.offscreen
        && node.display_text().is_none()
        && let Some((px, py, pw, ph)) = map_rect(node.bounds, sx, sy, orig)
    {
        let is_swatch_candidate = (matches!(node.role, Role::ListItem | Role::Generic)
            && node.children.is_empty()
            && (10..=48).contains(&pw)
            && (10..=48).contains(&ph))
            || (node.role == Role::TableCell
                && node.children.is_empty()
                && (4..=12).contains(&pw)
                && (10..=40).contains(&ph));

        if is_swatch_candidate
            && !claimed.iter().any(|&c| boxes_overlap_heavily(c, (px, py, pw, ph)))
        {
            let (full_col, full_ratio) = mode_color_in_rect(orig, px, py, pw, ph);
            let outer_bg = sample_outer_bg(orig, px, py, pw, ph);

            if full_ratio >= 0.94 {
                // Entire swatch box is a crisp uniform solid rectangle!
                let id = format!("cv-swatch-{}", *next_id);
                *next_id += 1;
                out.push(make_vec_rect(
                    id,
                    px as f32 / sx,
                    py as f32 / sy,
                    pw as f32 / sx,
                    ph as f32 / sy,
                    Some(full_col),
                    None,
                    0.0,
                    0.0,
                    true,
                ));
                fill_chrome_rect(chrome, px, py, pw, ph, outer_bg);
                claimed.push((px, py, pw, ph));
            } else if pw >= 8 && ph >= 8 {
                let (inner_col, inner_ratio) =
                    mode_color_in_rect(orig, px + 1, py + 1, pw - 2, ph - 2);
                if inner_ratio >= 0.94 {
                    // Solid interior with distinct 1px grid border (leave 1px border on chrome or emit both)
                    let id = format!("cv-swatch-{}", *next_id);
                    *next_id += 1;
                    out.push(make_vec_rect(
                        id,
                        (px + 1) as f32 / sx,
                        (py + 1) as f32 / sy,
                        (pw - 2) as f32 / sx,
                        (ph - 2) as f32 / sy,
                        Some(inner_col),
                        None,
                        0.0,
                        0.0,
                        true,
                    ));
                    fill_chrome_rect(chrome, px + 1, py + 1, pw - 2, ph - 2, outer_bg);
                    claimed.push((px, py, pw, ph));
                } else if pw >= 20 && ph >= 20 && (pw as i32 - ph as i32).abs() <= 4 {
                    // Check for "None" / transparent swatch: white square with red diagonal X!
                    if let Some((bg_col, x_col)) = detect_none_x_swatch(orig, px, py, pw, ph) {
                        let id = format!("cv-none-{}", *next_id);
                        *next_id += 1;
                        let bg_hex = bg_col.to_css();
                        let x_hex = x_col.to_css();
                        let svg_xml = format!(
                            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {pw} {ph}" overflow="hidden"><rect width="{pw}" height="{ph}" fill="{bg_hex}"/><line x1="1" y1="1" x2="{}" y2="{}" stroke="{x_hex}" stroke-width="2.4"/><line x1="{}" y1="1" x2="1" y2="{}" stroke="{x_hex}" stroke-width="2.4"/></svg>"#,
                            pw.saturating_sub(1),
                            ph.saturating_sub(1),
                            pw.saturating_sub(1),
                            ph.saturating_sub(1),
                        );
                        out.push(make_vec_svg(
                            id,
                            px as f32 / sx,
                            py as f32 / sy,
                            pw as f32 / sx,
                            ph as f32 / sy,
                            svg_xml,
                        ));
                        fill_chrome_rect(chrome, px, py, pw, ph, outer_bg);
                        claimed.push((px, py, pw, ph));
                    }
                }
            }
        }
    }

    for ch in &node.children {
        vectorize_swatches_and_bars(ch, orig, chrome, sx, sy, out, next_id, claimed);
    }
}

fn detect_none_x_swatch(
    img: &RgbaImage,
    x: u32,
    y: u32,
    w: u32,
    h: u32,
) -> Option<(Color, Color)> {
    let (bg_col, bg_ratio) = mode_color_in_rect(img, x, y, w, h);
    if bg_ratio < 0.65 || bg_col.r < 200 || bg_col.g < 200 || bg_col.b < 200 {
        return None;
    }
    // Check both diagonals for red/accent stroke pixels
    let mut diag1_hits = 0u32;
    let mut diag2_hits = 0u32;
    let mut r_sum = 0u64;
    let mut g_sum = 0u64;
    let mut b_sum = 0u64;
    let mut cnt = 0u64;
    let steps = w.min(h);
    for i in 3..steps.saturating_sub(3) {
        let p1 = img.get_pixel(x + i, y + i).0;
        let p2 = img.get_pixel(x + (w - 1 - i), y + i).0;
        if p1[0] > 140 && p1[1] < 80 && p1[2] < 80 {
            diag1_hits += 1;
            r_sum += p1[0] as u64;
            g_sum += p1[1] as u64;
            b_sum += p1[2] as u64;
            cnt += 1;
        }
        if p2[0] > 140 && p2[1] < 80 && p2[2] < 80 {
            diag2_hits += 1;
            r_sum += p2[0] as u64;
            g_sum += p2[1] as u64;
            b_sum += p2[2] as u64;
            cnt += 1;
        }
    }
    let min_hits = (steps.saturating_sub(6)) * 60 / 100;
    if diag1_hits >= min_hits && diag2_hits >= min_hits && cnt >= 6 {
        let x_col = Color::rgb((r_sum / cnt) as u8, (g_sum / cnt) as u8, (b_sum / cnt) as u8);
        Some((bg_col, x_col))
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// Pass 2: Lossless Vector Scrollbars (`archura_scrollbar == "1"`)
// ---------------------------------------------------------------------------

fn vectorize_scrollbars(
    node: &UiNode,
    orig: &RgbaImage,
    chrome: &mut RgbaImage,
    sx: f32,
    sy: f32,
    out: &mut Vec<UiNode>,
    next_id: &mut usize,
) {
    if !node.states.offscreen
        && node.raw_attrs.get("archura_scrollbar").map(String::as_str) == Some("1")
        && let Some((px, py, pw, ph)) = map_rect(node.bounds, sx, sy, orig)
        && pw >= 6
        && ph >= 6
    {
        let vertical = ph > pw;
        // Inset 1px from outer frame edges so we sample the scrollbar track cleanly
        let ix = px + 1;
        let iy = py + 1;
        let iw = pw.saturating_sub(2);
        let ih = ph.saturating_sub(2);
        if iw >= 4 && ih >= 4 {
            let (track_bg, _) = mode_color_in_rect(orig, ix, iy, iw, ih);

            // Find the tight bounding box of the scrollbar thumb (pixels differing from track_bg)
            let mut tx0 = u32::MAX;
            let mut ty0 = u32::MAX;
            let mut tx1 = 0u32;
            let mut ty1 = 0u32;
            let mut thumb_samples: Vec<(i32, u8, u8, u8)> = Vec::new();
            for y in iy..(iy + ih) {
                for x in ix..(ix + iw) {
                    let p = orig.get_pixel(x, y).0;
                    let d = color_dist(Color::rgb(p[0], p[1], p[2]), track_bg);
                    if d >= 24 {
                        tx0 = tx0.min(x);
                        ty0 = ty0.min(y);
                        tx1 = tx1.max(x);
                        ty1 = ty1.max(y);
                        thumb_samples.push((d, p[0], p[1], p[2]));
                    }
                }
            }

            if thumb_samples.len() >= 20 && tx1 > tx0 + 2 && ty1 > ty0 + 2 {
                let tw = tx1 - tx0 + 1;
                let th = ty1 - ty0 + 1;
                // Sanity check: thumb should align with scrollbar orientation
                let valid_thumb = if vertical {
                    th >= tw && tw <= iw
                } else {
                    tw >= th && th <= ih
                };
                if valid_thumb {
                    // Peak thumb color (top 30% most contrasting pixels avoid AA edge dilution)
                    thumb_samples.sort_unstable_by(|a, b| b.0.cmp(&a.0));
                    let top_n = (thumb_samples.len() * 30 / 100).clamp(8, 256).min(thumb_samples.len());
                    let (mut sr, mut sg, mut sb) = (0u64, 0u64, 0u64);
                    for &(_, r, g, b) in &thumb_samples[..top_n] {
                        sr += r as u64;
                        sg += g as u64;
                        sb += b as u64;
                    }
                    let thumb_col = Color::rgb(
                        (sr / top_n as u64) as u8,
                        (sg / top_n as u64) as u8,
                        (sb / top_n as u64) as u8,
                    );
                    // Detect pill vs square corners
                    let c_tl = orig.get_pixel(tx0, ty0).0;
                    let is_rounded = color_dist(Color::rgb(c_tl[0], c_tl[1], c_tl[2]), track_bg)
                        < color_dist(Color::rgb(c_tl[0], c_tl[1], c_tl[2]), thumb_col);
                    let r_px = if is_rounded {
                        (tw.min(th) as f32 * 0.5).min(8.0)
                    } else {
                        0.0
                    };

                    // Emit crisp vector track + rounded pill thumb
                    let track_id = format!("cv-sb-track-{}", *next_id);
                    *next_id += 1;
                    out.push(make_vec_rect(
                        track_id,
                        ix as f32 / sx,
                        iy as f32 / sy,
                        iw as f32 / sx,
                        ih as f32 / sy,
                        Some(track_bg),
                        None,
                        0.0,
                        0.0,
                        true,
                    ));
                    let thumb_id = format!("cv-sb-thumb-{}", *next_id);
                    *next_id += 1;
                    out.push(make_vec_rect(
                        thumb_id,
                        tx0 as f32 / sx,
                        ty0 as f32 / sy,
                        tw as f32 / sx,
                        th as f32 / sy,
                        Some(thumb_col),
                        None,
                        0.0,
                        r_px / sy,
                        false,
                    ));
                    fill_chrome_rect(chrome, ix, iy, iw, ih, track_bg);
                }
            }
        }
    }

    for ch in &node.children {
        vectorize_scrollbars(ch, orig, chrome, sx, sy, out, next_id);
    }
}

// ---------------------------------------------------------------------------
// Pass 3: Separators, SpinButtons, ComboBoxes, Inputs, Active Tab Bars, Active Buttons
// ---------------------------------------------------------------------------

fn vectorize_control_frames(
    node: &UiNode,
    orig: &RgbaImage,
    chrome: &mut RgbaImage,
    sx: f32,
    sy: f32,
    out: &mut Vec<UiNode>,
    next_id: &mut usize,
) {
    if !node.states.offscreen
        && let Some((px, py, pw, ph)) = map_rect(node.bounds, sx, sy, orig)
    {
        // 3A. Separators (crisp 1px-2px horizontal/vertical lines)
        if node.role == Role::Separator && (pw <= 4 || ph <= 4) && pw.max(ph) >= 8 {
            let outer_bg = sample_outer_bg(orig, px, py, pw, ph);
            let mut lx0 = u32::MAX;
            let mut ly0 = u32::MAX;
            let mut lx1 = 0u32;
            let mut ly1 = 0u32;
            let mut counts: HashMap<(u8, u8, u8), u32> = HashMap::new();
            for y in py..(py + ph) {
                for x in px..(px + pw) {
                    let p = orig.get_pixel(x, y).0;
                    if color_dist(Color::rgb(p[0], p[1], p[2]), outer_bg) >= 8 {
                        lx0 = lx0.min(x);
                        ly0 = ly0.min(y);
                        lx1 = lx1.max(x);
                        ly1 = ly1.max(y);
                        *counts.entry((p[0], p[1], p[2])).or_insert(0) += 1;
                    }
                }
            }
            if let Some(((r, g, b), _)) = counts.into_iter().max_by_key(|&(_, v)| v)
                && lx1 >= lx0
                && ly1 >= ly0
            {
                let id = format!("cv-sep-{}", *next_id);
                *next_id += 1;
                out.push(make_vec_rect(
                    id,
                    lx0 as f32 / sx,
                    ly0 as f32 / sy,
                    (lx1 - lx0 + 1) as f32 / sx,
                    (ly1 - ly0 + 1) as f32 / sy,
                    Some(Color::rgb(r, g, b)),
                    None,
                    0.0,
                    0.0,
                    true,
                ));
                fill_chrome_rect(chrome, px, py, pw, ph, outer_bg);
            }
        }

        // 3B. Framed Rounded Controls: SpinButton, ComboBox, Text Input (Search box)
        let is_spin = node.raw_attrs.get("archura_spinbutton").map(String::as_str) == Some("1");
        let is_combo = node.raw_attrs.get("archura_combobox").map(String::as_str) == Some("1");
        let is_input = node.role == Role::Input && !is_combo;
        if (is_spin || is_combo || is_input) && pw >= 36 && ph >= 20 && ph <= 48 {
            vectorize_rounded_control(
                orig, chrome, px, py, pw, ph, is_spin, sx, sy, out, next_id,
            );
        }

        // 3C. Active Tab accent underline bar (e.g. Adwaita's crisp #15539e bar under active tab)
        if node.role == Role::Tab && ph >= 20 && ph <= 44 {
            vectorize_active_tab_bar(orig, chrome, px, py, pw, ph, sx, sy, out, next_id);
        }

        // 3D. Active / Depressed Toggle or Radio button background highlight (e.g. active Selector Tool)
        let is_toggle_or_radio = node.role == Role::Radio
            || node.raw_attrs.get("archura_toggle").map(String::as_str) == Some("1");
        if is_toggle_or_radio
            && node.display_text().is_none()
            && pw >= 18
            && ph >= 18
            && pw <= 48
            && ph <= 48
        {
            let outer_bg = sample_outer_bg(orig, px, py, pw, ph);
            let (inner_bg, inner_ratio) =
                mode_color_in_rect(orig, px + 2, py + 2, pw.saturating_sub(4), ph.saturating_sub(4));
            if inner_ratio >= 0.45 && color_dist(inner_bg, outer_bg) >= 16 {
                let border_col = detect_frame_border(orig, px, py, pw, ph, inner_bg, outer_bg);
                let radius = detect_control_radius(orig, px, py, pw, ph, outer_bg, inner_bg);
                let id = format!("cv-btnbg-{}", *next_id);
                *next_id += 1;
                out.push(make_vec_rect(
                    id,
                    px as f32 / sx,
                    py as f32 / sy,
                    pw as f32 / sx,
                    ph as f32 / sy,
                    Some(inner_bg),
                    border_col,
                    if border_col.is_some() { 1.0 } else { 0.0 },
                    radius / sy,
                    false,
                ));
                // Note: do NOT erase the icon ink inside — only erase the outer frame/border ring
                // if Pass 4 doesn't match the icon; if Pass 4 matches the icon, Pass 4 erases it cleanly!
                // Wait: because `cv-btnbg` renders ON TOP of `chrome`, we MUST NOT paint an opaque
                // rect over an un-vectorized raster icon! Only emit `cv-btnbg` if we keep the
                // background-only ring or only when the icon is also vectorized!
                // -> Undo pushing an opaque fill over an un-vectorized icon: pop it now and instead
                // let Pass 4 emit the button highlight rect right under its matched vector icon!
                out.pop();
            }
        }
    }

    for ch in &node.children {
        vectorize_control_frames(ch, orig, chrome, sx, sy, out, next_id);
    }
}

#[allow(clippy::too_many_arguments)]
fn vectorize_rounded_control(
    orig: &RgbaImage,
    chrome: &mut RgbaImage,
    px: u32,
    py: u32,
    pw: u32,
    ph: u32,
    is_spinbutton: bool,
    sx: f32,
    sy: f32,
    out: &mut Vec<UiNode>,
    next_id: &mut usize,
) {
    let outer_bg = sample_outer_bg(orig, px, py, pw, ph);
    let (inner_bg, inner_ratio) =
        mode_color_in_rect(orig, px + 3, py + 3, pw.saturating_sub(6), ph.saturating_sub(6));
    if inner_ratio < 0.50 {
        return;
    }
    let Some(border_col) = detect_frame_border(orig, px, py, pw, ph, inner_bg, outer_bg) else {
        return;
    };
    let radius = detect_control_radius(orig, px, py, pw, ph, outer_bg, inner_bg);

    // For SpinButtons, we vectorize the ENTIRE widget (rounded border + fill + vertical dividers + `−` + `+`)
    // so zero raster pixels remain inside the spinbutton!
    if is_spinbutton {
        // Measure `-` and `+` steppers on the right half BEFORE erasing `chrome`!
        let steppers = detect_spinbutton_steppers(orig, px, py, pw, ph, inner_bg, border_col);
        if steppers.is_none() {
            // If we couldn't cleanly vectorize both steppers, only emit hollow border stroke
            // so we never paint an opaque fill over the raster steppers!
            return;
        }
        let (minus_rect, plus_h, plus_v, stepper_col, dividers) = steppers.unwrap();

        // Erase entire spinbutton footprint on chrome cleanly with outer_bg
        fill_chrome_rect(chrome, px, py, pw, ph, outer_bg);

        let frame_id = format!("cv-spin-{}", *next_id);
        *next_id += 1;
        out.push(make_vec_rect(
            frame_id,
            px as f32 / sx,
            py as f32 / sy,
            pw as f32 / sx,
            ph as f32 / sy,
            Some(inner_bg),
            Some(border_col),
            1.0,
            radius / sy,
            false,
        ));
        for dx in dividers {
            let did = format!("cv-spindiv-{}", *next_id);
            *next_id += 1;
            out.push(make_vec_rect(
                did,
                dx as f32 / sx,
                (py + 1) as f32 / sy,
                1.0 / sx,
                ph.saturating_sub(2) as f32 / sy,
                Some(border_col),
                None,
                0.0,
                0.0,
                true,
            ));
        }
        // Crisp vector minus bar
        let mid = format!("cv-minus-{}", *next_id);
        *next_id += 1;
        out.push(make_vec_rect(
            mid,
            minus_rect.0 as f32 / sx,
            minus_rect.1 as f32 / sy,
            minus_rect.2 as f32 / sx,
            minus_rect.3 as f32 / sy,
            Some(stepper_col),
            None,
            0.0,
            0.0,
            true,
        ));
        // Crisp vector plus cross
        let pid = format!("cv-plus-{}", *next_id);
        *next_id += 1;
        let col_hex = stepper_col.to_css();
        let bx = plus_h.0.min(plus_v.0);
        let by = plus_h.1.min(plus_v.1);
        let bw = (plus_h.0 + plus_h.2).max(plus_v.0 + plus_v.2) - bx;
        let bh = (plus_h.1 + plus_h.3).max(plus_v.1 + plus_v.3) - by;
        let svg_xml = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {bw} {bh}"><rect x="{}" y="{}" width="{}" height="{}" fill="{col_hex}"/><rect x="{}" y="{}" width="{}" height="{}" fill="{col_hex}"/></svg>"#,
            plus_h.0 - bx,
            plus_h.1 - by,
            plus_h.2,
            plus_h.3,
            plus_v.0 - bx,
            plus_v.1 - by,
            plus_v.2,
            plus_v.3
        );
        out.push(make_vec_svg(
            pid,
            bx as f32 / sx,
            by as f32 / sy,
            bw as f32 / sx,
            bh as f32 / sy,
            svg_xml,
        ));
    } else {
        // For ComboBox & Search Input: emit crisp hollow rounded border stroke (NO opaque fill,
        // so any icon inside that Pass 4 renders — or falls back to raster — stays 100% visible!),
        // and erase ONLY the 1px outer border pixels + rounded corner fringe on chrome!
        let frame_id = format!("cv-ctrl-{}", *next_id);
        *next_id += 1;
        out.push(make_vec_rect(
            frame_id,
            px as f32 / sx,
            py as f32 / sy,
            pw as f32 / sx,
            ph as f32 / sy,
            None,
            Some(border_col),
            1.0,
            radius / sy,
            false,
        ));
        // Erase the raster 1px border & corner AA ring on chrome cleanly
        let r_i = (radius.ceil() as u32 + 1).min(pw / 3).min(ph / 3);
        let out_px = Rgba([outer_bg.r, outer_bg.g, outer_bg.b, 255]);
        let in_px = Rgba([inner_bg.r, inner_bg.g, inner_bg.b, 255]);
        for y in py..(py + ph) {
            for x in px..(px + pw) {
                let dx = x - px;
                let dy = y - py;
                let on_edge = dx == 0 || dx + 1 == pw || dy == 0 || dy + 1 == ph;
                let in_corner = (dx < r_i || dx + r_i >= pw) && (dy < r_i || dy + r_i >= ph);
                if on_edge || in_corner {
                    let p = orig.get_pixel(x, y).0;
                    if color_dist(Color::rgb(p[0], p[1], p[2]), border_col) <= 28 {
                        chrome.put_pixel(x, y, if on_edge { out_px } else { in_px });
                    }
                }
            }
        }
    }
}

#[allow(clippy::type_complexity)]
fn detect_spinbutton_steppers(
    img: &RgbaImage,
    px: u32,
    py: u32,
    pw: u32,
    ph: u32,
    inner_bg: Color,
    border_col: Color,
) -> Option<((u32, u32, u32, u32), (u32, u32, u32, u32), (u32, u32, u32, u32), Color, Vec<u32>)> {
    let x0 = px + 4;
    let x1 = px + pw.saturating_sub(4);
    let y0 = py + 4;
    let y1 = py + ph.saturating_sub(4);
    if x1 <= x0 + 20 || y1 <= y0 + 6 {
        return None;
    }

    // Find 1px vertical divider lines matching border_col in the right half
    let mut dividers = Vec::new();
    for x in (px + pw * 40 / 100)..x1 {
        let mut hits = 0u32;
        for y in (py + 2)..(py + ph.saturating_sub(2)) {
            let p = img.get_pixel(x, y).0;
            if color_dist(Color::rgb(p[0], p[1], p[2]), border_col) <= 14 {
                hits += 1;
            }
        }
        if hits >= ph.saturating_sub(6) {
            dividers.push(x);
        }
    }

    // Find bright stepper runs (`-` and `+`) in the right half (excluding vertical border dividers!)
    let scan_start = px + pw * 42 / 100;
    let scan_w = x1.saturating_sub(scan_start) as usize;
    let mut active = vec![false; scan_w];
    for y in y0..y1 {
        for dx in 0..scan_w {
            let cx = scan_start + dx as u32;
            if dividers.contains(&cx) {
                continue;
            }
            let p = img.get_pixel(cx, y).0;
            let c = Color::rgb(p[0], p[1], p[2]);
            // Brighter than inner_bg (stepper glyphs are light grey/white, dividers are darker)
            let brighter = (p[0] as i32 + p[1] as i32 + p[2] as i32)
                > (inner_bg.r as i32 + inner_bg.g as i32 + inner_bg.b as i32) + 40;
            if brighter && color_dist(c, inner_bg) >= 36 {
                active[dx] = true;
            }
        }
    }

    let mut runs: Vec<(u32, u32)> = Vec::new();
    let mut cur: Option<usize> = None;
    for (i, &on) in active.iter().enumerate() {
        if on && cur.is_none() {
            cur = Some(i);
        } else if !on && let Some(s) = cur.take() {
            runs.push((scan_start + s as u32, scan_start + (i - 1) as u32));
        }
    }
    if let Some(s) = cur {
        runs.push((scan_start + s as u32, scan_start + (scan_w - 1) as u32));
    }
    if runs.len() < 2 {
        return None;
    }
    let r_plus = runs[runs.len() - 1];
    let r_minus = runs[runs.len() - 2];
    let mw = r_minus.1 - r_minus.0 + 1;
    let pw_s = r_plus.1 - r_plus.0 + 1;
    if !(6..=18).contains(&mw) || !(6..=18).contains(&pw_s) {
        return None;
    }

    // Measure exact `-` bounding box and peak color using core ink threshold (avoids 1px AA bloat)
    let mut peak_dist = 0i32;
    let mut best_samples: Vec<(i32, u8, u8, u8)> = Vec::new();
    for y in y0..y1 {
        for x in r_minus.0..=r_minus.1 {
            let p = img.get_pixel(x, y).0;
            let d = color_dist(Color::rgb(p[0], p[1], p[2]), inner_bg);
            if d >= 36 {
                peak_dist = peak_dist.max(d);
                best_samples.push((d, p[0], p[1], p[2]));
            }
        }
    }
    let core_thresh = (peak_dist * 55 / 100).max(36);
    let mut m_y0 = u32::MAX;
    let mut m_y1 = 0u32;
    for y in y0..y1 {
        for x in r_minus.0..=r_minus.1 {
            let p = img.get_pixel(x, y).0;
            if color_dist(Color::rgb(p[0], p[1], p[2]), inner_bg) >= core_thresh {
                m_y0 = m_y0.min(y);
                m_y1 = m_y1.max(y);
            }
        }
    }
    if m_y1 < m_y0 || m_y1 - m_y0 + 1 > 4 {
        return None;
    }
    let mh = m_y1 - m_y0 + 1;

    // Measure exact `+` vertical bar and horizontal bar at the same core contrast threshold
    let mut p_y0 = u32::MAX;
    let mut p_y1 = 0u32;
    let mut col_counts = vec![0u32; pw_s as usize];
    for y in y0..y1 {
        for x in r_plus.0..=r_plus.1 {
            let p = img.get_pixel(x, y).0;
            let d = color_dist(Color::rgb(p[0], p[1], p[2]), inner_bg);
            if d >= core_thresh {
                p_y0 = p_y0.min(y);
                p_y1 = p_y1.max(y);
                col_counts[(x - r_plus.0) as usize] += 1;
            }
            if d >= 36 {
                best_samples.push((d, p[0], p[1], p[2]));
            }
        }
    }
    if p_y1 <= p_y0 + 4 {
        return None;
    }
    let max_col = *col_counts.iter().max().unwrap_or(&0);
    let mut vx0 = u32::MAX;
    let mut vx1 = 0u32;
    for (i, &c) in col_counts.iter().enumerate() {
        if c * 2 >= max_col && max_col >= 5 {
            vx0 = vx0.min(r_plus.0 + i as u32);
            vx1 = vx1.max(r_plus.0 + i as u32);
        }
    }
    if vx1 < vx0 || vx1 - vx0 + 1 > 4 {
        return None;
    }

    best_samples.sort_unstable_by(|a, b| b.0.cmp(&a.0));
    let top_n = (best_samples.len() * 35 / 100).clamp(4, 64).min(best_samples.len());
    let (mut sr, mut sg, mut sb) = (0u64, 0u64, 0u64);
    for &(_, r, g, b) in &best_samples[..top_n] {
        sr += r as u64;
        sg += g as u64;
        sb += b as u64;
    }
    let stepper_col = Color::rgb(
        (sr / top_n as u64) as u8,
        (sg / top_n as u64) as u8,
        (sb / top_n as u64) as u8,
    );

    let minus_rect = (r_minus.0, m_y0, mw, mh);
    let plus_h = (r_plus.0, m_y0, pw_s, mh);
    let plus_v = (vx0, p_y0, vx1 - vx0 + 1, p_y1 - p_y0 + 1);
    Some((minus_rect, plus_h, plus_v, stepper_col, dividers))
}

fn detect_frame_border(
    img: &RgbaImage,
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    inner_bg: Color,
    outer_bg: Color,
) -> Option<Color> {
    let mid_x = (x + w / 2).min(img.width() - 1);
    let mid_y = (y + h / 2).min(img.height() - 1);
    let rx = (x + w - 1).min(img.width() - 1);
    let by = (y + h - 1).min(img.height() - 1);
    let samples = [
        img.get_pixel(mid_x, y).0,
        img.get_pixel(mid_x, by).0,
        img.get_pixel(x, mid_y).0,
        img.get_pixel(rx, mid_y).0,
    ];
    let mut hits = Vec::new();
    for s in samples {
        let c = Color::rgb(s[0], s[1], s[2]);
        if color_dist(c, inner_bg) >= 12 && color_dist(c, outer_bg) >= 10 {
            hits.push(c);
        }
    }
    if hits.len() >= 3 {
        let r = hits.iter().map(|c| c.r as u32).sum::<u32>() / hits.len() as u32;
        let g = hits.iter().map(|c| c.g as u32).sum::<u32>() / hits.len() as u32;
        let b = hits.iter().map(|c| c.b as u32).sum::<u32>() / hits.len() as u32;
        Some(Color::rgb(r as u8, g as u8, b as u8))
    } else {
        None
    }
}

fn detect_control_radius(
    img: &RgbaImage,
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    outer_bg: Color,
    inner_bg: Color,
) -> f32 {
    let max_r = (w.min(h) / 2).min(12);
    for d in 0..max_r {
        let p = img.get_pixel(x + d, y).0;
        let c = Color::rgb(p[0], p[1], p[2]);
        if color_dist(c, outer_bg) >= 10 && color_dist(c, inner_bg) <= 60 {
            return if d <= 1 { 0.0 } else { (d as f32 + 1.0).min(10.0) };
        }
    }
    0.0
}

#[allow(clippy::too_many_arguments)]
fn vectorize_active_tab_bar(
    orig: &RgbaImage,
    chrome: &mut RgbaImage,
    px: u32,
    py: u32,
    pw: u32,
    ph: u32,
    sx: f32,
    sy: f32,
    out: &mut Vec<UiNode>,
    next_id: &mut usize,
) {
    // Check bottom 5 rows of the tab header for a saturated accent underline bar (e.g. #15539e)
    let y_start = (py + ph.saturating_sub(4)).min(orig.height());
    let y_end = (py + ph + 3).min(orig.height());
    let mid_x = (px + pw / 2).min(orig.width() - 1);
    let mut accent_y = None;
    let mut accent_col = Color::rgb(0, 0, 0);
    for y in y_start..y_end {
        let p = orig.get_pixel(mid_x, y).0;
        let sat = p[0].max(p[1]).max(p[2]) - p[0].min(p[1]).min(p[2]);
        if sat >= 45 {
            accent_y = Some(y);
            accent_col = Color::rgb(p[0], p[1], p[2]);
            break;
        }
    }
    let Some(ay) = accent_y else {
        return;
    };
    // Measure exact vertical thickness (typically 2-4px)
    let mut by0 = ay;
    while by0 > py && color_dist(rgb_at(orig, mid_x, by0 - 1), accent_col) <= 20 {
        by0 -= 1;
    }
    let mut by1 = ay;
    while by1 + 1 < orig.height() && color_dist(rgb_at(orig, mid_x, by1 + 1), accent_col) <= 20 {
        by1 += 1;
    }
    let bh = by1 - by0 + 1;
    if !(2..=6).contains(&bh) {
        return;
    }
    // Expand horizontally to capture full tab width (including icon on left & close button on right!)
    let mut bx0 = mid_x;
    while bx0 > px.saturating_sub(50) && color_dist(rgb_at(orig, bx0 - 1, ay), accent_col) <= 20 {
        bx0 -= 1;
    }
    let mut bx1 = mid_x;
    while bx1 + 1 < (px + pw + 50).min(orig.width())
        && color_dist(rgb_at(orig, bx1 + 1, ay), accent_col) <= 20
    {
        bx1 += 1;
    }
    let bw = bx1 - bx0 + 1;
    if bw < 40 {
        return;
    }

    let id = format!("cv-tabbar-{}", *next_id);
    *next_id += 1;
    out.push(make_vec_rect(
        id,
        bx0 as f32 / sx,
        by0 as f32 / sy,
        bw as f32 / sx,
        bh as f32 / sy,
        Some(accent_col),
        None,
        0.0,
        0.0,
        true,
    ));
    let tab_bg = rgb_at(orig, mid_x, by0.saturating_sub(2));
    fill_chrome_rect(chrome, bx0, by0, bw, bh, tab_bg);
}

fn rgb_at(img: &RgbaImage, x: u32, y: u32) -> Color {
    let p = img.get_pixel(x.min(img.width() - 1), y.min(img.height() - 1)).0;
    Color::rgb(p[0], p[1], p[2])
}

// ---------------------------------------------------------------------------
// Pass 4: Pixel-Verified Real On-Disk `.svg` Icon Theme Replacement
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub(crate) struct SymbolicPalette {
    base: Color,
    success: Color,
    warning: Color,
    error: Color,
    icon_theme: Option<String>,
}

impl Default for SymbolicPalette {
    fn default() -> Self {
        Self {
            base: Color::rgb(0xeb, 0xeb, 0xeb),
            success: Color::rgb(0x0a, 0xbf, 0x15),
            warning: Color::rgb(0xff, 0x19, 0x90),
            error: Color::rgb(0x00, 0x99, 0xe6),
            icon_theme: None,
        }
    }
}

struct CachedSvgIcon {
    path: PathBuf,
    stem: String,
    alpha_16: [u8; 256],
}

fn icon_index_cache() -> &'static std::sync::Mutex<HashMap<String, Vec<CachedSvgIcon>>> {
    static CACHE: OnceLock<std::sync::Mutex<HashMap<String, Vec<CachedSvgIcon>>>> = OnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(HashMap::new()))
}

fn load_app_symbolic_palette(app_name_hint: &str) -> SymbolicPalette {
    let mut pal = SymbolicPalette::default();
    if app_name_hint.to_ascii_lowercase().contains("inkscape")
        && let Some(cfg) = dirs::config_dir()
    {
        let prefs_path = cfg.join("inkscape/preferences.xml");
        if let Ok(xml) = std::fs::read_to_string(prefs_path) {
            if let Some(theme) = extract_xml_attr(&xml, "iconTheme") {
                pal.icon_theme = Some(theme);
            }
            if let Some(c) = extract_xml_attr(&xml, "symbolicBaseColor").and_then(parse_rgba_u32_decimal) {
                pal.base = c;
            }
            if let Some(c) = extract_xml_attr(&xml, "symbolicSuccessColor").and_then(parse_rgba_u32_decimal) {
                pal.success = c;
            }
            if let Some(c) = extract_xml_attr(&xml, "symbolicWarningColor").and_then(parse_rgba_u32_decimal) {
                pal.warning = c;
            }
            if let Some(c) = extract_xml_attr(&xml, "symbolicErrorColor").and_then(parse_rgba_u32_decimal) {
                pal.error = c;
            }
        }
    }
    pal
}

fn extract_xml_attr(xml: &str, attr: &str) -> Option<String> {
    let needle = format!(r#"{attr}=""#);
    let pos = xml.find(&needle)?;
    let rest = &xml[pos + needle.len()..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

fn parse_rgba_u32_decimal(s: String) -> Option<Color> {
    let v: u32 = s.trim().parse().ok()?;
    Some(Color::rgb(((v >> 24) & 0xff) as u8, ((v >> 16) & 0xff) as u8, ((v >> 8) & 0xff) as u8))
}

fn collect_icon_dirs(app_name_hint: &str, pal: &SymbolicPalette) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let app_l = app_name_hint.to_ascii_lowercase();
    if app_l.contains("inkscape") {
        if let Some(ref theme) = pal.icon_theme {
            dirs.push(PathBuf::from(format!("/usr/share/inkscape/icons/{theme}/symbolic/actions")));
            dirs.push(PathBuf::from(format!("/usr/share/inkscape/icons/{theme}/scalable/actions")));
        }
        dirs.push(PathBuf::from("/usr/share/inkscape/icons/multicolor/symbolic/actions"));
        dirs.push(PathBuf::from("/usr/share/inkscape/icons/hicolor/symbolic/actions"));
    } else if !app_l.is_empty() {
        let short = app_l.split('.').next_back().unwrap_or(&app_l);
        dirs.push(PathBuf::from(format!("/usr/share/{short}/icons")));
    }
    // Universal Linux desktop icon themes (Adwaita & Breeze, including legacy symbolic icons like emblem-system)
    for sub in ["actions", "ui", "places", "status", "categories", "devices", "legacy"] {
        dirs.push(PathBuf::from(format!("/usr/share/icons/Adwaita/symbolic/{sub}")));
    }
    for sub in ["actions/16", "actions/22", "status/16", "places/16"] {
        dirs.push(PathBuf::from(format!("/usr/share/icons/breeze-dark/{sub}")));
    }
    dirs.into_iter().filter(|d| d.is_dir()).collect()
}

fn get_or_build_icon_index(app_name_hint: &str, pal: &SymbolicPalette) -> Vec<CachedSvgIcon> {
    let dirs = collect_icon_dirs(app_name_hint, pal);
    if dirs.is_empty() {
        return Vec::new();
    }
    let key = dirs
        .iter()
        .map(|d| d.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("|");

    if let Ok(guard) = icon_index_cache().lock()
        && let Some(cached) = guard.get(&key)
    {
        return cached
            .iter()
            .map(|c| CachedSvgIcon {
                path: c.path.clone(),
                stem: c.stem.clone(),
                alpha_16: c.alpha_16,
            })
            .collect();
    }

    // Try fast disk cache (`~/.cache/archura/svg-icons-v2-{hash}.bin` — centered silhouettes)
    let mut h: u64 = 0xcbf29ce484222325;
    for b in key.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    let cache_path = dirs::cache_dir().map(|c| c.join(format!("archura/svg-icons-v2-{h:016x}.bin")));
    if let Some(ref cp) = cache_path
        && let Some(loaded) = read_icon_index_cache(cp)
    {
        if let Ok(mut guard) = icon_index_cache().lock() {
            guard.insert(
                key,
                loaded
                    .iter()
                    .map(|c| CachedSvgIcon {
                        path: c.path.clone(),
                        stem: c.stem.clone(),
                        alpha_16: c.alpha_16,
                    })
                    .collect(),
            );
        }
        return loaded;
    }

    // Collect unique `.svg` files across priority-ordered icon directories
    let mut seen_stems = HashSet::new();
    let mut svg_files = Vec::new();
    for dir in &dirs {
        collect_svg_files_recursive(dir, &mut seen_stems, &mut svg_files);
    }

    // Build 16x16 alpha silhouette fingerprints in parallel across all CPU cores!
    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .min(12);
    let chunk_size = (svg_files.len() / threads).max(1);
    let mut built: Vec<CachedSvgIcon> = Vec::with_capacity(svg_files.len());
    std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for chunk in svg_files.chunks(chunk_size) {
            handles.push(scope.spawn(move || {
                let mut local = Vec::with_capacity(chunk.len());
                let default_pal = SymbolicPalette::default();
                for (path, stem) in chunk {
                    if let Ok(raw) = std::fs::read_to_string(path)
                        && let Some(clean) = prepare_symbolic_svg(&raw, &default_pal, default_pal.base)
                        && let Some(alpha_16) = render_svg_alpha_16(&clean)
                    {
                        local.push(CachedSvgIcon {
                            path: path.clone(),
                            stem: stem.clone(),
                            alpha_16,
                        });
                    }
                }
                local
            }));
        }
        for handle in handles {
            if let Ok(part) = handle.join() {
                built.extend(part);
            }
        }
    });

    if let Some(ref cp) = cache_path {
        write_icon_index_cache(cp, &built);
    }
    if let Ok(mut guard) = icon_index_cache().lock() {
        guard.insert(
            key,
            built
                .iter()
                .map(|c| CachedSvgIcon {
                    path: c.path.clone(),
                    stem: c.stem.clone(),
                    alpha_16: c.alpha_16,
                })
                .collect(),
        );
    }
    built
}

fn collect_svg_files_recursive(
    dir: &Path,
    seen_stems: &mut HashSet<String>,
    out: &mut Vec<(PathBuf, String)>,
) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|x| x.path())).collect();
    paths.sort();
    for p in paths {
        if p.is_dir() {
            collect_svg_files_recursive(&p, seen_stems, out);
        } else if p.extension().and_then(|e| e.to_str()) == Some("svg")
            && let Some(stem) = p.file_stem().and_then(|s| s.to_str())
        {
            let sl = stem.to_ascii_lowercase();
            if seen_stems.insert(sl.clone()) {
                out.push((p, sl));
            }
        }
    }
}

fn write_icon_index_cache(path: &Path, items: &[CachedSvgIcon]) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut buf = Vec::with_capacity(items.len() * 320);
    buf.extend_from_slice(b"ARIC0002");
    buf.extend_from_slice(&(items.len() as u32).to_le_bytes());
    for it in items {
        let p_bytes = it.path.to_string_lossy().into_owned().into_bytes();
        let s_bytes = it.stem.as_bytes();
        buf.extend_from_slice(&(p_bytes.len() as u16).to_le_bytes());
        buf.extend_from_slice(&p_bytes);
        buf.extend_from_slice(&(s_bytes.len() as u16).to_le_bytes());
        buf.extend_from_slice(s_bytes);
        buf.extend_from_slice(&it.alpha_16);
    }
    let _ = std::fs::write(path, buf);
}

fn read_icon_index_cache(path: &Path) -> Option<Vec<CachedSvgIcon>> {
    let data = std::fs::read(path).ok()?;
    if data.len() < 12 || &data[0..8] != b"ARIC0002" {
        return None;
    }
    let count = u32::from_le_bytes(data[8..12].try_into().ok()?) as usize;
    let mut pos = 12usize;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        if pos + 2 > data.len() {
            return None;
        }
        let plen = u16::from_le_bytes(data[pos..pos + 2].try_into().ok()?) as usize;
        pos += 2;
        if pos + plen + 2 > data.len() {
            return None;
        }
        let pstr = std::str::from_utf8(&data[pos..pos + plen]).ok()?;
        pos += plen;
        let slen = u16::from_le_bytes(data[pos..pos + 2].try_into().ok()?) as usize;
        pos += 2;
        if pos + slen + 256 > data.len() {
            return None;
        }
        let stem = std::str::from_utf8(&data[pos..pos + slen]).ok()?.to_string();
        pos += slen;
        let mut alpha_16 = [0u8; 256];
        alpha_16.copy_from_slice(&data[pos..pos + 256]);
        pos += 256;
        out.push(CachedSvgIcon {
            path: PathBuf::from(pstr),
            stem,
            alpha_16,
        });
    }
    Some(out)
}

struct IconSlot {
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    inset: u32,
    hint_name: String,
    hint_desc: String,
    /// Optional rounded active-button highlight background (emitted right under the matched icon!)
    highlight_box: Option<(u32, u32, u32, u32)>,
}

#[allow(clippy::too_many_arguments)]
fn vectorize_icons_from_theme(
    root: &UiNode,
    orig: &RgbaImage,
    chrome: &mut RgbaImage,
    sx: f32,
    sy: f32,
    app_name_hint: &str,
    out: &mut Vec<UiNode>,
    next_id: &mut usize,
    claimed: &mut Vec<(u32, u32, u32, u32)>,
) {
    let pal = load_app_symbolic_palette(app_name_hint);
    let index = get_or_build_icon_index(app_name_hint, &pal);
    if index.is_empty() {
        return;
    }

    let mut slots: Vec<IconSlot> = Vec::new();
    collect_icon_slots(root, orig, sx, sy, &mut slots);

    // Deduplicate overlapping icon slots
    let mut unique_slots: Vec<IconSlot> = Vec::new();
    for slot in slots {
        let bx = (slot.x, slot.y, slot.w, slot.h);
        if claimed.iter().any(|&c| boxes_overlap_heavily(c, bx))
            || unique_slots
                .iter()
                .any(|u| boxes_overlap_heavily((u.x, u.y, u.w, u.h), bx))
        {
            continue;
        }
        unique_slots.push(slot);
    }

    // Match each slot against the SVG icon index with exact `resvg` pixel verification!
    for slot in unique_slots {
        let Some((best_svg, ix, iy, isize, bg_col)) = match_icon_slot(&slot, orig, &index, &pal) else {
            continue;
        };

        // If this is an active/depressed toggle or radio button, also vectorize its rounded
        // button highlight right beneath the matched vector icon!
        if let Some((bx, by, bw, bh)) = slot.highlight_box {
            let outer_bg = sample_outer_bg(orig, bx, by, bw, bh);
            if color_dist(bg_col, outer_bg) >= 16 {
                let border_col = detect_frame_border(orig, bx, by, bw, bh, bg_col, outer_bg);
                let radius = detect_control_radius(orig, bx, by, bw, bh, outer_bg, bg_col);
                let bid = format!("cv-btnbg-{}", *next_id);
                *next_id += 1;
                out.push(make_vec_rect(
                    bid,
                    bx as f32 / sx,
                    by as f32 / sy,
                    bw as f32 / sx,
                    bh as f32 / sy,
                    Some(bg_col),
                    border_col,
                    if border_col.is_some() { 1.0 } else { 0.0 },
                    radius / sy,
                    false,
                ));
                fill_chrome_rect(chrome, bx, by, bw, bh, outer_bg);
            } else {
                erase_chrome_per_row(orig, chrome, ix, iy, isize, isize, bg_col);
            }
        } else {
            erase_chrome_per_row(orig, chrome, ix, iy, isize, isize, bg_col);
        }

        let id = format!("cv-icon-{}", *next_id);
        *next_id += 1;
        out.push(make_vec_svg(
            id,
            ix as f32 / sx,
            iy as f32 / sy,
            isize as f32 / sx,
            isize as f32 / sy,
            best_svg,
        ));
        claimed.push((ix, iy, isize, isize));
    }
}

fn collect_icon_slots(
    node: &UiNode,
    orig: &RgbaImage,
    sx: f32,
    sy: f32,
    out: &mut Vec<IconSlot>,
) {
    if !node.states.offscreen
        && let Some((px, py, pw, ph)) = map_rect(node.bounds, sx, sy, orig)
    {
        let hint_name = node.name.clone().unwrap_or_default();
        let hint_desc = node.raw_attrs.get("a11y_desc").cloned().unwrap_or_default();

        // 1) Explicit Image / Icon (e.g. `edit-find-symbolic` in search bar)
        if matches!(node.role, Role::Image | Role::Icon)
            && (10..=48).contains(&pw)
            && (10..=48).contains(&ph)
        {
            out.push(IconSlot {
                x: px,
                y: py,
                w: pw,
                h: ph,
                inset: 0,
                hint_name: hint_name.clone(),
                hint_desc: hint_desc.clone(),
                highlight_box: None,
            });
        }
        // 2) Icon-only Buttons & Radio tool buttons (left toolbox, top toolbar, Layers toolbar, statusbar eye/lock)
        //    Use 6px inset on >=32px buttons so 1px button borders & active blue bevels never look like icon ink!
        else if matches!(node.role, Role::Button | Role::Radio)
            && (node.display_text().is_none()
                || node.raw_attrs.get("archura_icon_button").map(String::as_str) == Some("true"))
            && (14..=56).contains(&pw)
            && (14..=56).contains(&ph)
        {
            out.push(IconSlot {
                x: px,
                y: py,
                w: pw,
                h: ph,
                inset: if pw >= 32 && ph >= 28 {
                    6
                } else if pw >= 24 && ph >= 24 {
                    4
                } else {
                    1
                },
                hint_name: hint_name.clone(),
                hint_desc: hint_desc.clone(),
                highlight_box: Some((px, py, pw, ph)),
            });
        }
        // 3) ComboBox dropdown chevron `v` in right half
        else if node.raw_attrs.get("archura_combobox").map(String::as_str) == Some("1")
            && pw >= 40
            && ph >= 20
        {
            let rx = px + pw / 2;
            let rw = (px + pw).saturating_sub(rx + 2);
            if rw >= 12 {
                out.push(IconSlot {
                    x: rx,
                    y: py + 2,
                    w: rw,
                    h: ph.saturating_sub(4),
                    inset: 1,
                    hint_name: "pan-down-symbolic".into(),
                    hint_desc: "down chevron arrow".into(),
                    highlight_box: None,
                });
            }
        }
        // 4) Tab header icons (left of tab text) & `×` close buttons (right of tab text)
        else if node.role == Role::Tab && pw >= 30 && ph >= 18 && ph <= 44 {
            // Left icon slot (28px left of tab text box)
            if px >= 28 {
                out.push(IconSlot {
                    x: px - 28,
                    y: py,
                    w: 26,
                    h: ph,
                    inset: 1,
                    hint_name: format!("dialog {hint_name}"),
                    hint_desc: hint_desc.clone(),
                    highlight_box: None,
                });
            }
            // Right `×` close button slot (28px right of tab text box)
            if px + pw + 28 <= orig.width() {
                out.push(IconSlot {
                    x: px + pw + 2,
                    y: py,
                    w: 26,
                    h: ph,
                    inset: 1,
                    hint_name: "window-close-symbolic close-button-symbolic".into(),
                    hint_desc: "close".into(),
                    highlight_box: None,
                });
            }
        }
        // 5) TreeView icon cells (e.g. folder / rect icon + expander `>` to the left of `dom-layers`)
        else if node.role == Role::TableCell
            && node.display_text().is_none()
            && node.children.is_empty()
            && (14..=36).contains(&pw)
            && (14..=36).contains(&ph)
        {
            // GTK3 TreeView cells are shifted ~14px right just like their text siblings; shift slot
            // left by 14px so it centers right on the folder/rect icon!
            let shifted_x = px.saturating_sub(14);
            out.push(IconSlot {
                x: shifted_x,
                y: py,
                w: 22.min(orig.width().saturating_sub(shifted_x)),
                h: ph,
                inset: 0,
                hint_name: "layer shape folder".into(),
                hint_desc: String::new(),
                highlight_box: None,
            });
            // Expander chevron `>` immediately to the left of the folder icon
            if shifted_x >= 16 {
                out.push(IconSlot {
                    x: shifted_x - 16,
                    y: py,
                    w: 16,
                    h: ph,
                    inset: 0,
                    hint_name: "pan-end-symbolic go-next-symbolic".into(),
                    hint_desc: "expander arrow right".into(),
                    highlight_box: None,
                });
            }
        }
    }

    for ch in &node.children {
        collect_icon_slots(ch, orig, sx, sy, out);
    }
}

fn match_icon_slot(
    slot: &IconSlot,
    orig: &RgbaImage,
    index: &[CachedSvgIcon],
    pal: &SymbolicPalette,
) -> Option<(String, u32, u32, u32, Color)> {
    let x0 = (slot.x + slot.inset).min(orig.width().saturating_sub(1));
    let y0 = (slot.y + slot.inset).min(orig.height().saturating_sub(1));
    let x1 = (slot.x + slot.w.saturating_sub(slot.inset)).min(orig.width());
    let y1 = (slot.y + slot.h.saturating_sub(slot.inset)).min(orig.height());
    if x1 <= x0 + 6 || y1 <= y0 + 6 {
        return None;
    }

    let (bg, bg_ratio) = mode_color_in_rect(orig, x0, y0, x1 - x0, y1 - y0);
    if bg_ratio < 0.25 {
        return None;
    }

    // Measure tight ink bounding box and peak neutral foreground ink color.
    // On saturated/gradient active buttons (like Adwaita's blue toggle/radio buttons `#255894`->`#183d6b`),
    // use a higher threshold so the button's own gradient never counts as icon ink!
    let bg_sat = bg.r.max(bg.g).max(bg.b) - bg.r.min(bg.g).min(bg.b);
    let ink_thresh = if bg_sat >= 30 { 95 } else { 56 };
    let mut ix0 = u32::MAX;
    let mut iy0 = u32::MAX;
    let mut ix1 = 0u32;
    let mut iy1 = 0u32;
    let mut ink_cnt = 0u32;
    let mut neutral_samples: Vec<(i32, u8, u8, u8)> = Vec::new();
    for y in y0..y1 {
        for x in x0..x1 {
            let p = orig.get_pixel(x, y).0;
            let d = color_dist(Color::rgb(p[0], p[1], p[2]), bg);
            if d >= ink_thresh {
                ix0 = ix0.min(x);
                iy0 = iy0.min(y);
                ix1 = ix1.max(x);
                iy1 = iy1.max(y);
                ink_cnt += 1;
                let sat = p[0].max(p[1]).max(p[2]) - p[0].min(p[1]).min(p[2]);
                if sat <= 28 {
                    neutral_samples.push((d, p[0], p[1], p[2]));
                }
            }
        }
    }
    if ink_cnt < 6 || ix1 <= ix0 + 2 || iy1 <= iy0 + 2 {
        return None;
    }
    let iw = ix1 - ix0 + 1;
    let ih = iy1 - iy0 + 1;
    if iw > 32 || ih > 32 {
        return None;
    }

    // Determine primary monochrome foreground color (top 25% highest-contrast neutral pixels)
    let base_fg = if neutral_samples.len() >= 4 {
        neutral_samples.sort_unstable_by(|a, b| b.0.cmp(&a.0));
        let top_n = (neutral_samples.len() * 25 / 100).clamp(4, 64).min(neutral_samples.len());
        let (mut sr, mut sg, mut sb) = (0u64, 0u64, 0u64);
        for &(_, r, g, b) in &neutral_samples[..top_n] {
            sr += r as u64;
            sg += g as u64;
            sb += b as u64;
        }
        Color::rgb((sr / top_n as u64) as u8, (sg / top_n as u64) as u8, (sb / top_n as u64) as u8)
    } else {
        pal.base
    };

    // Determine candidate icon size (GTK/Inkscape toolbar icons are 16px, occasionally 20/22/24px)
    let max_dim = iw.max(ih);
    let target_size: u32 = if max_dim <= 18 || (bg_sat >= 30 && max_dim <= 22) {
        16
    } else if max_dim <= 21 {
        20
    } else if max_dim <= 23 {
        22
    } else {
        24
    };

    // Build 16x16 contrast silhouette centered on the measured ink box AND normalized by the
    // crop's own peak contrast so dimmed/muted icons (e.g. statusbar eye/lock) match at full 0..255!
    let cx = ix0 + iw / 2;
    let cy = iy0 + ih / 2;
    let half = target_size / 2;
    let crop_x0 = cx.saturating_sub(half).min(orig.width().saturating_sub(target_size));
    let crop_y0 = cy.saturating_sub(half).min(orig.height().saturating_sub(target_size));
    let mut raw_d = [0i32; 256];
    let mut max_d = 120i32;
    for sy_i in 0..16u32 {
        for sx_i in 0..16u32 {
            let px = (crop_x0 + sx_i * target_size / 16).min(orig.width() - 1);
            let py = (crop_y0 + sy_i * target_size / 16).min(orig.height() - 1);
            let p = orig.get_pixel(px, py).0;
            let d = color_dist(Color::rgb(p[0], p[1], p[2]), bg);
            raw_d[(sy_i * 16 + sx_i) as usize] = d;
            if d > max_d {
                max_d = d;
            }
        }
    }
    let mut raw_sil = [0u8; 256];
    for k in 0..256 {
        raw_sil[k] = (raw_d[k] * 255 / max_d).clamp(0, 255) as u8;
    }
    let live_sil = center_silhouette_16(&raw_sil);

    // Shortlist candidate indices:
    // 1) Exact name matches
    // 2) Keyword matches from hint_name + hint_desc
    // 3) Top 12 silhouette nearest neighbors across the entire icon index!
    let mut shortlist: Vec<usize> = Vec::with_capacity(24);
    let hint_lower = format!("{} {}", slot.hint_name, slot.hint_desc).to_ascii_lowercase();
    let name_lower = slot.hint_name.trim().to_ascii_lowercase();
    if !name_lower.is_empty() {
        for (i, ic) in index.iter().enumerate() {
            if ic.stem == name_lower || name_lower.split_whitespace().any(|w| ic.stem == w) {
                shortlist.push(i);
            }
        }
    }

    let keywords: Vec<&str> = hint_lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| w.len() >= 3 && !matches!(*w, "the" | "and" | "for" | "with" | "tool" | "from" | "all" | "toggle"))
        .take(6)
        .collect();

    let mut scored: Vec<(u32, usize)> = Vec::with_capacity(index.len());
    for (i, ic) in index.iter().enumerate() {
        let mut l1 = 0u32;
        for k in 0..256 {
            l1 += (live_sil[k] as i32 - ic.alpha_16[k] as i32).unsigned_abs();
        }
        // Slight priority boost for keyword matches
        if !keywords.is_empty() && keywords.iter().any(|kw| ic.stem.contains(kw)) {
            l1 = l1 * 75 / 100;
        }
        scored.push((l1, i));
    }
    scored.sort_unstable_by_key(|&(d, _)| d);
    for &(_, idx) in scored.iter().take(20) {
        if !shortlist.contains(&idx) {
            shortlist.push(idx);
        }
    }

    // Also try standard Inkscape dark highlights palette if preferences.xml had a different success/error tint
    let alt_pal = SymbolicPalette::default();

    // Exact pixel verification with `resvg` over a [-2..=2] slide window!
    let mut best: Option<(f32, String, u32, u32)> = None;
    for idx in shortlist {
        let ic = &index[idx];
        let Ok(raw_svg) = std::fs::read_to_string(&ic.path) else {
            continue;
        };
        for cur_pal in [pal, &alt_pal] {
            let Some(clean_svg) = prepare_symbolic_svg(&raw_svg, cur_pal, base_fg) else {
                continue;
            };
            let Some(rendered) = render_svg_on_bg(&clean_svg, target_size, target_size, bg) else {
                continue;
            };
            for dy in -2i32..=2 {
                for dx in -2i32..=2 {
                    let rx = (crop_x0 as i32 + dx).max(0) as u32;
                    let ry = (crop_y0 as i32 + dy).max(0) as u32;
                    if rx + target_size > orig.width() || ry + target_size > orig.height() {
                        continue;
                    }
                    let (mae, ink_mae) =
                        compute_rgb_and_ink_mae(&rendered, orig, rx, ry, target_size, target_size, bg);
                    // Require strong agreement specifically on ink pixels so tiny icons (e.g. a 4x7
                    // TreeView expander `>`) can NEVER falsely match an unrelated small dot `•`!
                    if ink_mae <= 32.0 && best.as_ref().map(|b| mae < b.0).unwrap_or(true) {
                        best = Some((mae, clean_svg.clone(), rx, ry));
                    }
                }
            }
            // Don't bother trying alt_pal if already near-exact or icon has no symbolic accent classes
            if best.as_ref().map(|b| b.0 <= 2.0).unwrap_or(false)
                || (!raw_svg.contains("success")
                    && !raw_svg.contains("warning")
                    && !raw_svg.contains("error"))
            {
                break;
            }
        }
        if best.as_ref().map(|b| b.0 <= 1.2).unwrap_or(false) {
            break;
        }
    }

    let (mae, svg_xml, rx, ry) = best?;
    if mae <= 6.2 {
        Some((svg_xml, rx, ry, target_size, bg))
    } else {
        None
    }
}

/// Recenters a 16x16 silhouette onto its tight ink bounding box so off-center SVGs (like
/// `layer-new-symbolic.svg` sitting at y=1..13 inside 0..16) match live crops shift-invariantly!
fn center_silhouette_16(src: &[u8; 256]) -> [u8; 256] {
    let mut x0 = 16i32;
    let mut y0 = 16i32;
    let mut x1 = -1i32;
    let mut y1 = -1i32;
    for y in 0..16i32 {
        for x in 0..16i32 {
            if src[(y * 16 + x) as usize] >= 48 {
                x0 = x0.min(x);
                y0 = y0.min(y);
                x1 = x1.max(x);
                y1 = y1.max(y);
            }
        }
    }
    if x1 < x0 || y1 < y0 {
        return *src;
    }
    let dx = 8 - (x0 + x1 + 1) / 2;
    let dy = 8 - (y0 + y1 + 1) / 2;
    if dx == 0 && dy == 0 {
        return *src;
    }
    let mut dst = [0u8; 256];
    for y in 0..16i32 {
        let sy = y - dy;
        if !(0..16).contains(&sy) {
            continue;
        }
        for x in 0..16i32 {
            let sx = x - dx;
            if (0..16).contains(&sx) {
                dst[(y * 16 + x) as usize] = src[(sy * 16 + sx) as usize];
            }
        }
    }
    dst
}

fn compute_rgb_and_ink_mae(
    rendered: &[(u8, u8, u8)],
    orig: &RgbaImage,
    rx: u32,
    ry: u32,
    w: u32,
    h: u32,
    bg: Color,
) -> (f32, f32) {
    let mut sum = 0u64;
    let mut ink_sum = 0u64;
    let mut ink_cnt = 0u64;
    let mut i = 0usize;
    for dy in 0..h {
        for dx in 0..w {
            let p = orig.get_pixel(rx + dx, ry + dy).0;
            let (r, g, b) = rendered[i];
            let err = (p[0] as i32 - r as i32).unsigned_abs() as u64
                + (p[1] as i32 - g as i32).unsigned_abs() as u64
                + (p[2] as i32 - b as i32).unsigned_abs() as u64;
            sum += err;
            if color_dist(Color::rgb(p[0], p[1], p[2]), bg) >= 42
                || color_dist(Color::rgb(r, g, b), bg) >= 42
            {
                ink_sum += err;
                ink_cnt += 1;
            }
            i += 1;
        }
    }
    let full_mae = sum as f32 / (w as f32 * h as f32 * 3.0);
    let ink_mae = if ink_cnt >= 4 {
        ink_sum as f32 / (ink_cnt as f32 * 3.0)
    } else {
        255.0
    };
    (full_mae, ink_mae)
}

fn render_svg_alpha_16(svg_str: &str) -> Option<[u8; 256]> {
    let opts = resvg::usvg::Options::default();
    let resolvers = resvg::usvg::Resolvers::default();
    let tree = resvg::usvg::Tree::from_str(svg_str, &opts, &resolvers).ok()?;
    let mut pixmap = resvg::tiny_skia::Pixmap::new(16, 16)?;
    let size = tree.size();
    if size.width() <= 0.0 || size.height() <= 0.0 {
        return None;
    }
    let ts = resvg::usvg::Transform::from_scale(16.0 / size.width(), 16.0 / size.height());
    resvg::render(&tree, ts, &mut pixmap.as_mut());
    let data = pixmap.data();
    let mut alpha = [0u8; 256];
    for i in 0..256 {
        alpha[i] = data[i * 4 + 3];
    }
    Some(center_silhouette_16(&alpha))
}

fn render_svg_on_bg(svg_str: &str, w: u32, h: u32, bg: Color) -> Option<Vec<(u8, u8, u8)>> {
    let opts = resvg::usvg::Options::default();
    let resolvers = resvg::usvg::Resolvers::default();
    let tree = resvg::usvg::Tree::from_str(svg_str, &opts, &resolvers).ok()?;
    let mut pixmap = resvg::tiny_skia::Pixmap::new(w, h)?;
    let size = tree.size();
    if size.width() <= 0.0 || size.height() <= 0.0 {
        return None;
    }
    let ts = resvg::usvg::Transform::from_scale(w as f32 / size.width(), h as f32 / size.height());
    resvg::render(&tree, ts, &mut pixmap.as_mut());
    let data = pixmap.data();
    let mut out = Vec::with_capacity((w * h) as usize);
    for px in data.chunks_exact(4) {
        // tiny-skia Pixmap uses premultiplied RGBA
        let a = px[3] as u32;
        let inv = 255 - a;
        let r = (px[0] as u32 + (bg.r as u32 * inv + 127) / 255).min(255) as u8;
        let g = (px[1] as u32 + (bg.g as u32 * inv + 127) / 255).min(255) as u8;
        let b = (px[2] as u32 + (bg.b as u32 * inv + 127) / 255).min(255) as u8;
        out.push((r, g, b));
    }
    Some(out)
}

/// Sanitizes an on-disk GTK/Inkscape/Adwaita/Breeze symbolic `.svg` into a tiny, CSS-free,
/// self-contained `<svg xmlns="http://www.w3.org/2000/svg" viewBox="..." fill="...">...</svg>`
/// with `.success`/`.warning`/`.error` classes inlined as explicit `fill="#..."` attributes so
/// multiple embedded icons can never collide via global CSS rules.
pub(crate) fn prepare_symbolic_svg(
    raw: &str,
    pal: &SymbolicPalette,
    base_fg: Color,
) -> Option<String> {
    let mut s = raw.to_string();
    // Strip XML decl, comments, metadata, namedview, defs/path-effects, style blocks
    strip_tag_block(&mut s, "<?", "?>");
    strip_tag_block(&mut s, "<!--", "-->");
    strip_tag_block(&mut s, "<metadata", "</metadata>");
    strip_tag_block(&mut s, "<sodipodi:namedview", "</sodipodi:namedview>");
    strip_self_closing(&mut s, "<sodipodi:namedview");
    strip_tag_block(&mut s, "<style", "</style>");
    strip_self_closing(&mut s, "<inkscape:path-effect");

    let svg_start = s.find("<svg")?;
    let open_end = svg_start + s[svg_start..].find('>')?;
    let open_tag = &s[svg_start..=open_end];
    let close_pos = s.rfind("</svg>")?;
    let mut inner = s[open_end + 1..close_pos].to_string();

    let viewbox = extract_attr_value(open_tag, "viewBox").unwrap_or_else(|| {
        let w = extract_attr_value(open_tag, "width")
            .and_then(|v| v.trim_end_matches("px").parse::<f32>().ok())
            .unwrap_or(16.0);
        let h = extract_attr_value(open_tag, "height")
            .and_then(|v| v.trim_end_matches("px").parse::<f32>().ok())
            .unwrap_or(16.0);
        format!("0 0 {w} {h}")
    });

    let base_hex = base_fg.to_css();
    let succ_hex = pal.success.to_css();
    let warn_hex = pal.warning.to_css();
    let err_hex = pal.error.to_css();

    // Inline Inkscape/GTK symbolic classes (`class="success"` etc.) into explicit `fill="#..."`
    // and replace hardcoded Adwaita/Breeze dark-theme placeholder fills with `base_hex`.
    inner = rewrite_svg_symbolic_fills(&inner, &base_hex, &succ_hex, &warn_hex, &err_hex);

    Some(format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="{viewbox}" fill="{base_hex}">{inner}</svg>"#
    ))
}

fn strip_tag_block(s: &mut String, start_pat: &str, end_pat: &str) {
    while let Some(a) = s.find(start_pat) {
        if let Some(rel_b) = s[a + start_pat.len()..].find(end_pat) {
            let b = a + start_pat.len() + rel_b + end_pat.len();
            s.replace_range(a..b, "");
        } else {
            break;
        }
    }
}

fn strip_self_closing(s: &mut String, start_pat: &str) {
    while let Some(a) = s.find(start_pat) {
        if let Some(rel_b) = s[a..].find("/>") {
            s.replace_range(a..a + rel_b + 2, "");
        } else {
            break;
        }
    }
}

fn extract_attr_value(tag: &str, attr: &str) -> Option<String> {
    for q in ['"', '\''] {
        let pat = format!("{attr}={q}");
        if let Some(pos) = tag.find(&pat) {
            let rest = &tag[pos + pat.len()..];
            if let Some(end) = rest.find(q) {
                return Some(rest[..end].to_string());
            }
        }
    }
    None
}

fn rewrite_svg_symbolic_fills(
    inner: &str,
    base_hex: &str,
    succ_hex: &str,
    warn_hex: &str,
    err_hex: &str,
) -> String {
    // Walk element tags `<...>` cleanly so we never touch text outside tags
    let mut out = String::with_capacity(inner.len());
    let mut pos = 0usize;
    let bytes = inner.as_bytes();
    while pos < bytes.len() {
        let Some(rel_lt) = inner[pos..].find('<') else {
            out.push_str(&inner[pos..]);
            break;
        };
        out.push_str(&inner[pos..pos + rel_lt]);
        let tag_start = pos + rel_lt;
        let Some(rel_gt) = inner[tag_start..].find('>') else {
            out.push_str(&inner[tag_start..]);
            break;
        };
        let tag_end = tag_start + rel_gt;
        let tag = &inner[tag_start..=tag_end];
        pos = tag_end + 1;

        if tag.starts_with("</") || tag.starts_with("<!") || tag.starts_with("<?") {
            out.push_str(tag);
            continue;
        }

        // Replace symbolic placeholder colors inside tag attributes & inline styles
        let mut t = tag.to_string();
        for placeholder in [
            "#2e3436", "#2E3436", "#222222", "#474747", "#bebebe", "#BEBEBE", "#000000",
            "#232629", "#eff0f1", "#EFF0F1", "#fcfcfc", "#FCFCFC", "currentColor",
        ] {
            if t.contains(placeholder) {
                t = t.replace(placeholder, base_hex);
            }
        }
        // Short hex #000 / #222 (only when followed by quote, semicolon, or whitespace)
        for short in ["#000", "#222"] {
            for delim in ["\"", "'", ";", " "] {
                let pat = format!("{short}{delim}");
                if t.contains(&pat) {
                    t = t.replace(&pat, &format!("{base_hex}{delim}"));
                }
            }
        }

        // Inline symbolic accent CSS class into explicit `fill="..."` attribute
        let class_val = extract_attr_value(&t, "class").unwrap_or_default();
        let class_color = if class_val.split_whitespace().any(|c| c == "success") {
            Some(succ_hex)
        } else if class_val.split_whitespace().any(|c| c == "warning") {
            Some(warn_hex)
        } else if class_val.split_whitespace().any(|c| c == "error") {
            Some(err_hex)
        } else if class_val.split_whitespace().any(|c| c == "base") {
            Some(base_hex)
        } else {
            None
        };

        // Strip inkscape:*/sodipodi:* attributes cleanly and inject class fill if present
        if let Some(hex) = class_color {
            // Remove `class="..."` and inject `fill="{hex}"` right before closing `>` or `/>`
            if let Some(c_pos) = t.find("class=\"")
                && let Some(c_end) = t[c_pos + 7..].find('"')
            {
                t.replace_range(c_pos..c_pos + 7 + c_end + 1, &format!(r#"fill="{hex}""#));
            } else if let Some(c_pos) = t.find("class='")
                && let Some(c_end) = t[c_pos + 7..].find('\'')
            {
                t.replace_range(c_pos..c_pos + 7 + c_end + 1, &format!(r#"fill="{hex}""#));
            }
        }
        // Strip non-standard `inkscape:*` and `sodipodi:*` attributes so SVG stays clean & valid
        t = strip_ns_attrs(&t, "inkscape:");
        t = strip_ns_attrs(&t, "sodipodi:");

        out.push_str(&t);
    }
    out
}

fn strip_ns_attrs(tag: &str, prefix: &str) -> String {
    let mut s = tag.to_string();
    loop {
        let Some(pos) = s.find(prefix) else {
            break;
        };
        let mut start = pos;
        while start > 0 && s.as_bytes()[start - 1].is_ascii_whitespace() {
            start -= 1;
        }
        let Some(eq) = s[pos..].find('=') else {
            break;
        };
        let after_eq = pos + eq + 1;
        if after_eq >= s.len() {
            break;
        }
        let q = s.as_bytes()[after_eq] as char;
        if q != '"' && q != '\'' {
            break;
        }
        let Some(rel_end) = s[after_eq + 1..].find(q) else {
            break;
        };
        let end = after_eq + 1 + rel_end + 1;
        s.replace_range(start..end, "");
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prepare_symbolic_svg_inlines_classes_and_strips_global_styles() {
        let raw = r##"<?xml version="1.0"?>
<svg xmlns="http://www.w3.org/2000/svg" xmlns:inkscape="http://www.inkscape.org/namespaces/inkscape" viewBox="0 0 16 16">
  <style>.success { fill:#009909; } .error { fill:#00AAFF; }</style>
  <metadata><rdf:RDF/></metadata>
  <g id="g0">
    <path class="error" inkscape:label="tip" d="M 1,1 L 5,5 Z"/>
    <path class="success" d="M 6,6 L 10,10 Z"/>
    <path fill="#2e3436" d="M 2,2 L 4,4 Z"/>
  </g>
</svg>"##;
        let pal = SymbolicPalette::default();
        let cleaned = prepare_symbolic_svg(raw, &pal, Color::rgb(0xeb, 0xeb, 0xeb)).unwrap();
        assert!(!cleaned.contains("<style"), "must strip global <style> blocks to prevent cross-icon CSS leakage");
        assert!(!cleaned.contains("<metadata"), "must strip <metadata>");
        assert!(!cleaned.contains("inkscape:"), "must strip inkscape:* attrs");
        assert!(cleaned.contains(r##"fill="#0099e6""##), "expected .error class inlined:\n{cleaned}");
        assert!(cleaned.contains(r##"fill="#0abf15""##), "expected .success class inlined:\n{cleaned}");
        assert!(cleaned.contains(r##"fill="#ebebeb""##), "expected Adwaita #2e3436 rewritten to base fg:\n{cleaned}");
    }

    #[test]
    fn vectorizes_color_swatches_none_x_and_scrollbar_pill_losslessly() {
        let mut img = RgbaImage::from_pixel(120, 100, Rgba([40, 40, 40, 255]));
        // 1) Solid crimson color swatch at (10, 10, 17, 16)
        for y in 10..26 {
            for x in 10..27 {
                img.put_pixel(x, y, Rgba([220, 30, 40, 255]));
            }
        }
        // 2) White "None" swatch with red diagonal X at (34, 10, 24, 24)
        for y in 10..34 {
            for x in 34..58 {
                img.put_pixel(x, y, Rgba([255, 255, 255, 255]));
            }
        }
        for i in 0..24 {
            img.put_pixel(34 + i, 10 + i, Rgba([210, 30, 30, 255]));
            img.put_pixel(57 - i, 10 + i, Rgba([210, 30, 30, 255]));
        }
        // 3) Vertical scrollbar at (90, 10, 14, 80) with track [36,36,36] and rounded pill thumb [140,140,140]
        for y in 10..90 {
            for x in 90..104 {
                img.put_pixel(x, y, Rgba([36, 36, 36, 255]));
            }
        }
        for y in 24..64 {
            for x in 93..101 {
                let in_corner = (x == 93 || x == 100) && (y == 24 || y == 63);
                if !in_corner {
                    img.put_pixel(x, y, Rgba([140, 140, 140, 255]));
                }
            }
        }

        let mut root = UiNode::new("root", Role::Window, Rect::new(0.0, 0.0, 120.0, 100.0));
        let swatch = UiNode::new("sw1", Role::Generic, Rect::new(10.0, 10.0, 17.0, 16.0));
        let none_sw = UiNode::new("sw2", Role::Generic, Rect::new(34.0, 10.0, 24.0, 24.0));
        let mut sb = UiNode::new("sb1", Role::Slider, Rect::new(90.0, 10.0, 14.0, 80.0));
        sb.raw_attrs.insert("archura_scrollbar".into(), "1".into());
        root.children.extend([swatch, none_sw, sb]);

        let mut chrome = img.clone();
        let vecs = vectorize_native_chrome(&root, &img, &mut chrome, 1.0, 1.0, "test");

        assert!(vecs.iter().any(|n| n.id.starts_with("cv-swatch-") && n.style.bg_color == Some(Color::rgb(220, 30, 40))));
        assert!(vecs.iter().any(|n| n.id.starts_with("cv-none-") && n.inline_svg.as_deref().unwrap_or("").contains("<line")));
        assert!(vecs.iter().any(|n| n.id.starts_with("cv-sb-track-")));
        assert!(vecs.iter().any(|n| n.id.starts_with("cv-sb-thumb-") && n.style.border_radius > 1.0));
        // Verify swatch & scrollbar thumb were cleanly erased from chrome
        assert_eq!(chrome.get_pixel(18, 18).0[0], 40);
        assert_eq!(chrome.get_pixel(97, 40).0[0], 36);
    }
}
