use archura_core::{Color, Rect, Role, UiNode};
use image::{Rgba, RgbaImage};

/// Measured geometry of a browser's rounded content viewport frame (e.g. Helium's 8px rounded
/// `#353737` hairline border separating the native chrome from the webpage).
#[derive(Debug, Clone, Copy)]
pub struct ViewportFrameInfo {
    pub radius_px: f32,
    pub border_color: Color,
    pub chrome_bg: Color,
}

/// Detects whether the browser's native chrome wraps the webpage viewport `(vx, vy, vw, vh)` with
/// rounded corners and/or a 1px hairline border by inspecting the live pixels around the top-left
/// corner. Returns `None` for square, borderless viewports.
pub fn detect_viewport_frame(
    img: &RgbaImage,
    vx: u32,
    vy: u32,
    vw: u32,
    vh: u32,
) -> Option<ViewportFrameInfo> {
    if vx < 2 || vy < 2 || vw < 40 || vh < 40 || vx + vw > img.width() || vy + vh > img.height() {
        return None;
    }
    // Sample chrome background just outside the top/left border (2px away) and border at 1px outside
    let chrome_bg = sample_median_col(img, vx.saturating_sub(4), vy.saturating_sub(4));
    let top_border_y = vy.saturating_sub(1);
    let left_border_x = vx.saturating_sub(1);

    // Measure border color along the straight portion away from the corner (offset +30..+80)
    let mut b_r = 0u64;
    let mut b_g = 0u64;
    let mut b_b = 0u64;
    let mut b_cnt = 0u64;
    for off in (24..80).step_by(4) {
        if vx + off < img.width() {
            let p = img.get_pixel(vx + off, top_border_y).0;
            b_r += p[0] as u64;
            b_g += p[1] as u64;
            b_b += p[2] as u64;
            b_cnt += 1;
        }
        if vy + off < img.height() {
            let p = img.get_pixel(left_border_x, vy + off).0;
            b_r += p[0] as u64;
            b_g += p[1] as u64;
            b_b += p[2] as u64;
            b_cnt += 1;
        }
    }
    if b_cnt == 0 {
        return None;
    }
    let border_color = Color::rgb((b_r / b_cnt) as u8, (b_g / b_cnt) as u8, (b_b / b_cnt) as u8);

    // Scan inward from (vx, vy) along the top edge (y = top_border_y) to find where the border
    // stroke starts! On a square viewport, the border is already present at x = vx (radius = 0).
    // On Helium's 8px rounded viewport, (vx..vx+5, top_border_y) is still chrome_bg, and the
    // border starts around dx = 6..8.
    let border_dist = color_dist(border_color, chrome_bg);
    if border_dist < 10 {
        return None;
    }

    let mut top_start = 0u32;
    for dx in 0..20u32 {
        let px = vx + dx;
        if px >= img.width() {
            break;
        }
        let p = img.get_pixel(px, top_border_y).0;
        let c = Color::rgb(p[0], p[1], p[2]);
        if color_dist(c, border_color) <= (border_dist / 2).max(8) {
            top_start = dx;
            break;
        }
    }

    let mut left_start = 0u32;
    for dy in 0..20u32 {
        let py = vy + dy;
        if py >= img.height() {
            break;
        }
        let p = img.get_pixel(left_border_x, py).0;
        let c = Color::rgb(p[0], p[1], p[2]);
        if color_dist(c, border_color) <= (border_dist / 2).max(8) {
            left_start = dy;
            break;
        }
    }

    let r = if top_start >= 2 && left_start >= 2 && top_start.abs_diff(left_start) <= 4 {
        ((top_start + left_start) as f32 * 0.5 + 1.5).clamp(2.0, 20.0)
    } else {
        0.0
    };

    Some(ViewportFrameInfo {
        radius_px: r,
        border_color,
        chrome_bg,
    })
}

/// Emits exact mathematical Chromium 2023 Material Refresh SVG vector icons for monochrome
/// AT-SPI2 toolbar/chrome UI icons (Back, Forward, Reload, Collapse tabs, Tune, Install, Bookmark
/// Star, Extensions, Media, 3-dot Menu, Min/Restore/Close, `+` in New Tab), plus 1px hairline
/// border boxes (e.g. pinned tabs frame) and rounded URL bar pill!
///
/// Erases vectorized shapes cleanly from `chrome_img` in-place so zero raster ghosting remains,
/// while leaving multi-color icons (extension badges, tab favicons) untouched as lossless 1:1 pixels!
#[allow(clippy::too_many_arguments)]
pub fn vectorize_chrome_strip(
    a11y_root: &UiNode,
    origin_x: f32,
    origin_y: f32,
    strip_rect_css: Rect,
    sx: f32,
    sy: f32,
    chrome_img: &mut RgbaImage,
    out_nodes: &mut Vec<UiNode>,
    out_html: &mut String,
) {
    let strip_w = chrome_img.width() as f32;
    let strip_h = chrome_img.height() as f32;

    // 1. Vectorize URL bar rounded pill background (if an AT-SPI2 Role::Input lives in this strip)
    let mut input_rects = Vec::new();
    collect_nodes_by_role(a11y_root, Role::Input, origin_x, origin_y, strip_w, strip_h, &mut input_rects);
    let mut url_pill_rect_px: Option<(u32, u32, u32, u32, Color)> = None;
    if let Some(in_r) = input_rects.first()
        && let Some((px, py, pw, ph, pill_bg, pill_r, outer_bg)) =
            detect_enclosing_pill(chrome_img, *in_r)
    {
        url_pill_rect_px = Some((px, py, pw, ph, pill_bg));
        // Fill the entire pill footprint in chrome_img with outer toolbar bg ONLY for the outer border/fill
        // (Wait: icons inside the pill will be vectorized next using the original pixels BEFORE erasing!)
        let mut pill_node = UiNode::new(
            "chrome-url-pill",
            Role::Panel,
            Rect::new(
                strip_rect_css.x + px as f32 / sx,
                strip_rect_css.y + py as f32 / sy,
                pw as f32 / sx,
                ph as f32 / sy,
            ),
        );
        pill_node.style.bg_color = Some(pill_bg);
        pill_node.style.border_radius = pill_r / sy.max(1.0);
        pill_node.raw_attrs.insert("chrome_layer".into(), "1".into());
        out_nodes.push(pill_node);

        let bg_css = pill_bg.to_css();
        out_html.push_str(&format!(
            "<div style=\"position:absolute;left:{:.1}px;top:{:.1}px;width:{:.1}px;height:{:.1}px;background:{bg_css};border-radius:{:.1}px;pointer-events:none;\"></div>",
            px as f32 / sx,
            py as f32 / sy,
            pw as f32 / sx,
            ph as f32 / sy,
            pill_r / sy.max(1.0)
        ));
        let _ = outer_bg;
    }

    // 2. Vectorize 1px hairline outline containers (e.g. Helium's pinned-tabs rounded outline box):
    //    detect directly around any cluster of small pinned Role::Tab nodes in this strip!
    let mut pinned_tabs: Vec<Rect> = Vec::new();
    collect_pinned_tabs(a11y_root, origin_x, origin_y, strip_w, strip_h, &mut pinned_tabs);
    let mut hairline_box_idx = 0usize;
    if !pinned_tabs.is_empty() {
        let mut ux1 = f32::MAX;
        let mut uy1 = f32::MAX;
        let mut ux2 = f32::MIN;
        let mut uy2 = f32::MIN;
        for t in &pinned_tabs {
            ux1 = ux1.min(t.x);
            uy1 = uy1.min(t.y);
            ux2 = ux2.max(t.right());
            uy2 = uy2.max(t.bottom());
        }
        if let Some((bx, by, bw, bh, stroke_col, r_px, outer_bg)) =
            detect_enclosing_hairline_box(chrome_img, Rect::new(ux1, uy1, ux2 - ux1, uy2 - uy1))
        {
            erase_rounded_border_ring(chrome_img, bx, by, bw, bh, r_px, outer_bg, stroke_col);
            hairline_box_idx += 1;
            let mut box_node = UiNode::new(
                format!("chrome-box-{hairline_box_idx}"),
                Role::Panel,
                Rect::new(
                    strip_rect_css.x + (bx as f32 + 0.5) / sx,
                    strip_rect_css.y + (by as f32 + 0.5) / sy,
                    (bw as f32 - 1.0) / sx,
                    (bh as f32 - 1.0) / sy,
                ),
            );
            box_node.style.border_color = Some(stroke_col);
            box_node.style.border_width = 1.0;
            box_node.style.border_radius = r_px / sy.max(1.0);
            box_node.raw_attrs.insert("chrome_layer".into(), "1".into());
            out_nodes.push(box_node);

            let sc_css = stroke_col.to_css();
            out_html.push_str(&format!(
                "<div style=\"position:absolute;left:{:.1}px;top:{:.1}px;width:{:.1}px;height:{:.1}px;border:1px solid {sc_css};border-radius:{:.1}px;box-sizing:border-box;pointer-events:none;\"></div>",
                bx as f32 / sx,
                by as f32 / sy,
                bw as f32 / sx,
                bh as f32 / sy,
                r_px / sy.max(1.0)
            ));
        }
    }

    // 3. Emit exact mathematical Chromium/Helium vector SVG icons for known standard chrome controls
    //    (NEVER wobbly potrace bitmap tracing!). Unknown/multi-color icons remain honest 1:1 raster.
    {
        let mut icon_candidates: Vec<(String, Rect)> = Vec::new();
        collect_chrome_icon_candidates(
            a11y_root,
            origin_x,
            origin_y,
            strip_w,
            strip_h,
            &mut icon_candidates,
        );

        let mut icon_idx = 0usize;
        for (label, r) in icon_candidates {
            let Some(kind) = classify_chromium_icon(&label) else {
                continue;
            };
            let x0 = r.x.floor().max(0.0) as u32;
            let y0 = r.y.floor().max(0.0) as u32;
            let x1 = r.right().ceil().min(chrome_img.width() as f32) as u32;
            let y1 = r.bottom().ceil().min(chrome_img.height() as f32) as u32;
            if x1 <= x0 + 6 || y1 <= y0 + 6 {
                continue;
            }
            if let Some((svg_xml, bg_col, ink_box, erase_box)) =
                render_chromium_vector_icon(chrome_img, x0, y0, x1 - x0, y1 - y0, kind)
            {
                // Erase raster icon pixels cleanly with its local background color
                let bg_px = Rgba([bg_col.r, bg_col.g, bg_col.b, 255]);
                for py in erase_box.1..erase_box.3.min(chrome_img.height()) {
                    for px in erase_box.0..erase_box.2.min(chrome_img.width()) {
                        chrome_img.put_pixel(px, py, bg_px);
                    }
                }
                icon_idx += 1;
                let css_x = strip_rect_css.x + ink_box.x / sx;
                let css_y = strip_rect_css.y + ink_box.y / sy;
                let css_w = ink_box.width / sx;
                let css_h = ink_box.height / sy;
                let mut icon_node = UiNode::new(
                    format!("chrome-icon-{icon_idx}"),
                    Role::Svg,
                    Rect::new(css_x, css_y, css_w, css_h),
                );
                icon_node.name = Some(label);
                icon_node.inline_svg = Some(svg_xml.clone());
                icon_node.raw_attrs.insert("chrome_layer".into(), "1".into());
                out_nodes.push(icon_node);

                out_html.push_str(&format!(
                    "<div style=\"position:absolute;left:{:.1}px;top:{:.1}px;width:{:.1}px;height:{:.1}px;display:flex;align-items:center;justify-content:center;line-height:0;pointer-events:none;\">{svg_xml}</div>",
                    ink_box.x / sx,
                    ink_box.y / sy,
                    css_w,
                    css_h
                ));
            }
        }
    }

    // 4. Now that icons inside the URL pill have been vectorized, erase only the raster pill
    //    background & anti-aliased rounded corner fringe (leaving any unknown greyscale icons intact!).
    if let Some((px, py, pw, ph, pill_bg)) = url_pill_rect_px {
        let outer_x = if px >= 4 { px - 4 } else { (px + pw + 3).min(chrome_img.width().saturating_sub(1)) };
        let outer_bg = sample_median_col(chrome_img, outer_x, py + ph / 2);
        let fill_px = Rgba([outer_bg.r, outer_bg.g, outer_bg.b, 255]);
        let r_corner = (ph as f32 * 0.5).ceil() as u32 + 2;
        for y in py..(py + ph).min(chrome_img.height()) {
            let dy = y - py;
            for x in px..(px + pw).min(chrome_img.width()) {
                let dx = x - px;
                let in_corner = (dx < r_corner || dx + r_corner >= pw)
                    && (dy < r_corner || dy + r_corner >= ph);
                let p = chrome_img.get_pixel(x, y).0;
                let chroma = p[0].max(p[1]).max(p[2]) - p[0].min(p[1]).min(p[2]);
                if chroma > 12 {
                    continue;
                }
                let c = Color::rgb(p[0], p[1], p[2]);
                if color_dist(c, pill_bg) <= 18
                    || (in_corner && color_dist(c, outer_bg) <= color_dist(pill_bg, outer_bg) + 18)
                {
                    chrome_img.put_pixel(x, y, fill_px);
                }
            }
        }
    }
}

/// Samples the brighter domain color and dimmer path color of a Chromium/Helium URL bar string
/// directly from `strip_img` so SVG & HTML reproduce the authentic two-tone omnibox styling!
pub fn detect_url_two_tone(
    strip_img: &RgbaImage,
    url_rect_px: Rect,
    text: &str,
) -> Option<(usize, Color, Color)> {
    // Split at the first '/' after the host (e.g. `youtube.com` + `/watch?v=...`)
    let split_idx = if let Some(after_scheme) = text.find("://") {
        let host_start = after_scheme + 3;
        text[host_start..].find('/').map(|i| host_start + i)
    } else {
        text.find('/')
    }?;
    if split_idx == 0 || split_idx >= text.len() {
        return None;
    }

    let x0 = url_rect_px.x.max(0.0) as u32;
    let y0 = url_rect_px.y.max(0.0) as u32;
    let w = (url_rect_px.width as u32).min(strip_img.width().saturating_sub(x0));
    let h = (url_rect_px.height as u32).min(strip_img.height().saturating_sub(y0));
    if w < 40 || h < 8 {
        return None;
    }

    let bg = sample_median_col(strip_img, x0 + w - 4, y0 + 1);
    // Estimate pixel width of the visible text span in strip_img
    let mut max_ix = 0u32;
    for py in y0..(y0 + h) {
        for px in x0..(x0 + w) {
            let p = strip_img.get_pixel(px, py).0;
            if color_dist(Color::rgb(p[0], p[1], p[2]), bg) >= 40 {
                max_ix = max_ix.max(px - x0);
            }
        }
    }
    if max_ix < 30 {
        return None;
    }
    let split_chars = text[..split_idx].chars().count();
    let total_chars = text.chars().count().max(1);
    let frac = (split_chars as f32 / total_chars as f32).clamp(0.1, 0.85);
    let split_px = (max_ix as f32 * frac) as u32;
    let dom_col = brightest_ink_in_span(strip_img, x0, y0, split_px.saturating_sub(2), h, bg)?;
    let path_col = brightest_ink_in_span(
        strip_img,
        x0 + split_px + 4,
        y0,
        max_ix.saturating_sub(split_px + 4),
        h,
        bg,
    )?;
    if color_dist(dom_col, path_col) >= 18 {
        Some((split_idx, dom_col, path_col))
    } else {
        None
    }
}

fn brightest_ink_in_span(
    img: &RgbaImage,
    x0: u32,
    y0: u32,
    w: u32,
    h: u32,
    bg: Color,
) -> Option<Color> {
    if w < 4 || h < 4 || x0 + w > img.width() || y0 + h > img.height() {
        return None;
    }
    let mut vals: Vec<(u32, u8, u8, u8)> = Vec::new();
    for py in y0..(y0 + h) {
        for px in x0..(x0 + w) {
            let p = img.get_pixel(px, py).0;
            let d = color_dist(Color::rgb(p[0], p[1], p[2]), bg);
            if d >= 40 {
                vals.push((d, p[0], p[1], p[2]));
            }
        }
    }
    if vals.len() < 8 {
        return None;
    }
    vals.sort_unstable_by_key(|v| v.0);
    // Average top 20% strongest ink pixels (centers of glyph stems, unaffected by AA)
    let start = (vals.len() * 80) / 100;
    let slice = &vals[start..];
    let n = slice.len() as u64;
    let r = (slice.iter().map(|v| v.1 as u64).sum::<u64>() / n) as u8;
    let g = (slice.iter().map(|v| v.2 as u64).sum::<u64>() / n) as u8;
    let b = (slice.iter().map(|v| v.3 as u64).sum::<u64>() / n) as u8;
    Some(Color::rgb(r, g, b))
}

#[derive(Debug, Clone, Copy)]
enum ChromiumIconKind {
    CollapseTabs,
    Back,
    Forward,
    Reload,
    SiteInfoTune,
    InstallDesktop,
    BookmarkStar,
    ExtensionsPuzzle,
    MediaControl,
    MenuDots,
    Minimize,
    Restore,
    Close,
    NewTabPlus,
}

fn classify_chromium_icon(label: &str) -> Option<ChromiumIconKind> {
    let l = label.trim().to_ascii_lowercase();
    if l == "collapse tabs"
        || l == "expand tabs"
        || l == "toggle sidebar"
        || l == "sidebars"
        || l == "side panel"
    {
        Some(ChromiumIconKind::CollapseTabs)
    } else if l == "back" || l.starts_with("click to go back") || l == "go back one page" {
        Some(ChromiumIconKind::Back)
    } else if l == "forward" || l.starts_with("click to go forward") || l == "go forward one page" {
        Some(ChromiumIconKind::Forward)
    } else if l == "reload" || l == "reload this page" || l == "reload current page" {
        Some(ChromiumIconKind::Reload)
    } else if l == "view site information" {
        Some(ChromiumIconKind::SiteInfoTune)
    } else if l.starts_with("install ") {
        Some(ChromiumIconKind::InstallDesktop)
    } else if l == "bookmark this tab"
        || l == "edit bookmark for this tab"
        || l == "bookmark this page"
    {
        Some(ChromiumIconKind::BookmarkStar)
    } else if l == "extensions" {
        Some(ChromiumIconKind::ExtensionsPuzzle)
    } else if l.starts_with("control your music") {
        Some(ChromiumIconKind::MediaControl)
    } else if l == "helium"
        || l == "chrome"
        || l == "chromium"
        || l == "brave"
        || l == "customize and control"
        || l == "open application menu"
    {
        Some(ChromiumIconKind::MenuDots)
    } else if l == "minimize" {
        Some(ChromiumIconKind::Minimize)
    } else if l == "restore" || l == "unmaximize" {
        Some(ChromiumIconKind::Restore)
    } else if l == "close" {
        Some(ChromiumIconKind::Close)
    } else if l == "new tab icon" || l == "open a new tab" {
        Some(ChromiumIconKind::NewTabPlus)
    } else {
        None
    }
}

/// Measures the exact monochrome ink bounding box & true un-antialiased stroke color of a known
/// Chromium/Helium chrome button, and emits its exact mathematical geometric SVG vector markup
/// aligned 1:1 onto the measured ink bounds!
fn render_chromium_vector_icon(
    img: &RgbaImage,
    x0: u32,
    y0: u32,
    w: u32,
    h: u32,
    kind: ChromiumIconKind,
) -> Option<(String, Color, Rect, (u32, u32, u32, u32))> {
    if w < 10 || h < 10 || w > 64 || h > 56 {
        return None;
    }
    let bg = perimeter_median_color(img, x0, y0, w, h);

    let mut fg_pixels: Vec<(f32, u8, u8, u8)> = Vec::new();
    let mut min_fx = w;
    let mut max_fx = 0u32;
    let mut min_fy = h;
    let mut max_fy = 0u32;

    for dy in 1..h.saturating_sub(1) {
        for dx in 1..w.saturating_sub(1) {
            let p = img.get_pixel(x0 + dx, y0 + dy).0;
            let dr = p[0] as f32 - bg.r as f32;
            let dg = p[1] as f32 - bg.g as f32;
            let db = p[2] as f32 - bg.b as f32;
            let d = (dr * dr + dg * dg + db * db).sqrt();
            if d >= 28.0 {
                fg_pixels.push((d, p[0], p[1], p[2]));
                min_fx = min_fx.min(dx);
                max_fx = max_fx.max(dx);
                min_fy = min_fy.min(dy);
                max_fy = max_fy.max(dy);
            }
        }
    }

    if fg_pixels.len() < 8 || max_fx < min_fx || max_fy < min_fy {
        return None;
    }
    // Monochrome check so we never overwrite a custom multi-color icon/badge
    for &(_, r, g, b) in &fg_pixels {
        if r.max(g).max(b) - r.min(g).min(b) > 26 {
            return None;
        }
    }

    // Sample true un-antialiased foreground stroke color from top 25% highest-contrast pixels
    fg_pixels.sort_by(|a, b| a.0.total_cmp(&b.0));
    let top_start = (fg_pixels.len() * 75) / 100;
    let strong = &fg_pixels[top_start..];
    let n = strong.len() as u64;
    let col = Color::rgb(
        (strong.iter().map(|v| v.1 as u64).sum::<u64>() / n) as u8,
        (strong.iter().map(|v| v.2 as u64).sum::<u64>() / n) as u8,
        (strong.iter().map(|v| v.3 as u64).sum::<u64>() / n) as u8,
    );
    let c = format!("#{:02x}{:02x}{:02x}", col.r, col.g, col.b);

    let iw = (max_fx - min_fx + 1) as f32;
    let ih = (max_fy - min_fy + 1) as f32;
    let ink_rect = Rect::new((x0 + min_fx) as f32, (y0 + min_fy) as f32, iw, ih);

    // Exact mathematical Chromium 2023 Material Refresh vector icon geometry (crisp at infinite zoom!)
    let (vb, inner) = match kind {
        ChromiumIconKind::CollapseTabs => (
            "0 0 16 14",
            format!(
                r#"<rect x="0.75" y="0.75" width="14.5" height="12.5" rx="1.6" fill="none" stroke="{c}" stroke-width="1.5"/><line x1="5.25" y1="0.75" x2="5.25" y2="13.25" stroke="{c}" stroke-width="1.5"/>"#
            ),
        ),
        ChromiumIconKind::Back => (
            "0 0 13 12",
            format!(
                r#"<path d="M 12.25 6 H 2.1 M 6.6 1.1 L 1.7 6 L 6.6 10.9" fill="none" stroke="{c}" stroke-width="1.55" stroke-linecap="butt" stroke-linejoin="miter"/>"#
            ),
        ),
        ChromiumIconKind::Forward => (
            "0 0 13 12",
            format!(
                r#"<path d="M 0.75 6 H 10.9 M 6.4 1.1 L 11.3 6 L 6.4 10.9" fill="none" stroke="{c}" stroke-width="1.55" stroke-linecap="butt" stroke-linejoin="miter"/>"#
            ),
        ),
        ChromiumIconKind::Reload => (
            // Exact Chromium Refresh circular arc flowing seamlessly into crisp right-angled arrowhead
            "0 0 14 14",
            format!(
                r#"<path d="M 11.9 9.1 A 5.4 5.4 0 1 1 12.1 5.2" fill="none" stroke="{c}" stroke-width="1.55" stroke-linecap="butt"/><path d="M 12.6 1.2 V 5.5 H 8.3" fill="none" stroke="{c}" stroke-width="1.55" stroke-linecap="butt" stroke-linejoin="miter"/>"#
            ),
        ),
        ChromiumIconKind::SiteInfoTune => (
            "0 0 14 12",
            format!(
                r#"<circle cx="3.1" cy="3.1" r="2.25" fill="none" stroke="{c}" stroke-width="1.5"/><line x1="7.0" y1="3.1" x2="13.5" y2="3.1" stroke="{c}" stroke-width="1.5" stroke-linecap="round"/><line x1="0.5" y1="8.9" x2="7.0" y2="8.9" stroke="{c}" stroke-width="1.5" stroke-linecap="round"/><circle cx="10.9" cy="8.9" r="2.25" fill="none" stroke="{c}" stroke-width="1.5"/>"#
            ),
        ),
        ChromiumIconKind::InstallDesktop => (
            "0 0 16 14",
            format!(
                r#"<path d="M 9.0 1.0 H 2.0 A 1.25 1.25 0 0 0 0.75 2.25 V 9.75 A 1.25 1.25 0 0 0 2.0 11.0 H 14.0 A 1.25 1.25 0 0 0 15.25 9.75 V 7.5" fill="none" stroke="{c}" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/><rect x="5.2" y="11.6" width="5.6" height="1.8" rx="0.5" fill="{c}"/><path d="M 12.75 0.75 V 6.6 M 10.1 4.2 L 12.75 6.85 L 15.4 4.2" fill="none" stroke="{c}" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/>"#
            ),
        ),
        ChromiumIconKind::BookmarkStar => (
            "0 0 12 12",
            format!(
                r#"<polygon points="6.0,0.9 7.55,4.15 11.1,4.6 8.5,7.05 9.15,10.6 6.0,8.9 2.85,10.6 3.5,7.05 0.9,4.6 4.45,4.15" fill="none" stroke="{c}" stroke-width="1.35" stroke-linejoin="round"/>"#
            ),
        ),
        ChromiumIconKind::ExtensionsPuzzle => (
            "0 0 16 16",
            format!(
                r#"<path d="M 6.0 3.0 A 1.85 1.85 0 0 1 9.7 3.0 H 12.5 A 0.9 0.9 0 0 1 13.4 3.9 V 6.7 A 1.85 1.85 0 0 1 13.4 10.4 V 13.8 A 0.9 0.9 0 0 1 12.5 14.7 H 3.3 A 0.9 0.9 0 0 1 2.4 13.8 V 10.6 A 2.1 2.1 0 0 0 2.4 6.5 V 3.9 A 0.9 0.9 0 0 1 3.3 3.0 Z" fill="none" stroke="{c}" stroke-width="1.5" stroke-linejoin="round"/>"#
            ),
        ),
        ChromiumIconKind::MediaControl => (
            "0 0 17 12",
            format!(
                r#"<line x1="0.5" y1="1.6" x2="9.5" y2="1.6" stroke="{c}" stroke-width="1.6"/><line x1="0.5" y1="5.0" x2="9.5" y2="5.0" stroke="{c}" stroke-width="1.6"/><line x1="0.5" y1="8.4" x2="6.2" y2="8.4" stroke="{c}" stroke-width="1.6"/><path d="M 12.6 9.5 V 1.6 H 16.5" fill="none" stroke="{c}" stroke-width="1.6" stroke-linecap="butt" stroke-linejoin="miter"/><circle cx="10.7" cy="9.5" r="2.2" fill="{c}"/>"#
            ),
        ),
        ChromiumIconKind::MenuDots => (
            "0 0 4 12",
            format!(
                r#"<circle cx="2.0" cy="1.75" r="1.25" fill="{c}"/><circle cx="2.0" cy="6.0" r="1.25" fill="{c}"/><circle cx="2.0" cy="10.25" r="1.25" fill="{c}"/>"#
            ),
        ),
        ChromiumIconKind::Minimize => (
            "0 0 12 2",
            format!(r#"<rect x="0" y="0.25" width="12" height="1.5" fill="{c}"/>"#),
        ),
        ChromiumIconKind::Restore => (
            "0 0 10 10",
            format!(
                r#"<rect x="2.75" y="0.75" width="6.5" height="6.5" fill="none" stroke="{c}" stroke-width="1.35"/><path d="M 0.75 2.75 V 9.25 H 7.25" fill="none" stroke="{c}" stroke-width="1.35"/>"#
            ),
        ),
        ChromiumIconKind::Close => (
            "0 0 10 10",
            format!(
                r#"<path d="M 0.9 0.9 L 9.1 9.1 M 9.1 0.9 L 0.9 9.1" fill="none" stroke="{c}" stroke-width="1.45" stroke-linecap="butt"/>"#
            ),
        ),
        ChromiumIconKind::NewTabPlus => (
            "0 0 10 10",
            format!(
                r#"<path d="M 5.0 0.2 V 9.8 M 0.2 5.0 H 9.8" fill="none" stroke="{c}" stroke-width="1.45" stroke-linecap="butt"/>"#
            ),
        ),
    };

    let svg_xml = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="{vb}" width="{iw:.1}" height="{ih:.1}" style="display:block;width:100%;height:100%;">{inner}</svg>"#
    );

    let erase_box = (
        x0 + min_fx.saturating_sub(1),
        y0 + min_fy.saturating_sub(1),
        x0 + (max_fx + 2).min(w),
        y0 + (max_fy + 2).min(h),
    );
    Some((svg_xml, bg, ink_rect, erase_box))
}

fn detect_enclosing_pill(
    img: &RgbaImage,
    inner_r: Rect,
) -> Option<(u32, u32, u32, u32, Color, f32, Color)> {
    let mid_x = (inner_r.x + inner_r.width * 0.5).clamp(2.0, img.width().saturating_sub(2) as f32) as u32;
    let mid_y = (inner_r.y + inner_r.height * 0.5).clamp(2.0, img.height().saturating_sub(2) as f32) as u32;
    // Sample pill interior background near the top edge of the input box (above glyphs)
    let pill_y_sample = (inner_r.y + 1.0).clamp(0.0, img.height().saturating_sub(1) as f32) as u32;
    let pill_bg = sample_median_col(img, mid_x, pill_y_sample);
    // Sample outer toolbar background relative to `inner_r` (works for both vertical-tab Helium
    // and classic top-tab Chrome/Brave/Vivaldi where x=200 sits inside the URL bar!)
    let outer_x = if inner_r.x >= 48.0 {
        (inner_r.x - 48.0) as u32
    } else {
        (inner_r.right() + 48.0).min(img.width().saturating_sub(2) as f32) as u32
    };
    let outer_y = if inner_r.y >= 6.0 {
        (inner_r.y - 6.0) as u32
    } else {
        mid_y
    };
    let outer_bg = sample_median_col(img, outer_x.min(img.width().saturating_sub(1)), outer_y);
    if color_dist(pill_bg, outer_bg) < 12 {
        return None;
    }

    // Expand left/right from inner_r edges while pixel matches pill_bg (or icons inside pill)
    let mut left = inner_r.x.max(0.0) as u32;
    while left > 0 {
        let p = img.get_pixel(left - 1, pill_y_sample).0;
        if color_dist(Color::rgb(p[0], p[1], p[2]), pill_bg) <= 10 {
            left -= 1;
        } else {
            break;
        }
    }
    let mut right = inner_r.right().min(img.width() as f32) as u32;
    while right < img.width() {
        let p = img.get_pixel(right, pill_y_sample).0;
        if color_dist(Color::rgb(p[0], p[1], p[2]), pill_bg) <= 10 {
            right += 1;
        } else {
            break;
        }
    }
    // Expand top/bottom at mid_x
    let mut top = pill_y_sample;
    while top > 0 {
        let p = img.get_pixel(mid_x, top - 1).0;
        if color_dist(Color::rgb(p[0], p[1], p[2]), pill_bg) <= 10 {
            top -= 1;
        } else {
            break;
        }
    }
    let mut bot = (inner_r.bottom().min(img.height() as f32) as u32).min(img.height());
    while bot < img.height() {
        let p = img.get_pixel(mid_x, bot).0;
        if color_dist(Color::rgb(p[0], p[1], p[2]), pill_bg) <= 10 {
            bot += 1;
        } else {
            break;
        }
    }
    // Also expand left/right along the vertical midpoint to cover rounded caps
    while left > 0 {
        let p = img.get_pixel(left - 1, mid_y).0;
        if color_dist(Color::rgb(p[0], p[1], p[2]), pill_bg) <= 10 {
            left -= 1;
        } else {
            break;
        }
    }
    while right < img.width() {
        let p = img.get_pixel(right, mid_y).0;
        if color_dist(Color::rgb(p[0], p[1], p[2]), pill_bg) <= 10 {
            right += 1;
        } else {
            break;
        }
    }

    let pw = right.saturating_sub(left);
    let ph = bot.saturating_sub(top);
    if pw < 80 || ph < 16 {
        return None;
    }

    // Measure corner radius at top-left corner of pill
    let mut rx = 0.0f32;
    let pdist = color_dist(pill_bg, outer_bg);
    for dx in 0..(ph / 2).min(20) {
        let p = img.get_pixel((left + dx).min(img.width() - 1), top).0;
        if color_dist(Color::rgb(p[0], p[1], p[2]), pill_bg) <= (pdist / 2).max(8) {
            rx = dx as f32 + 1.0;
            break;
        }
    }
    Some((left, top, pw, ph, pill_bg, rx.clamp(0.0, ph as f32 * 0.5), outer_bg))
}

fn erase_rounded_border_ring(
    img: &mut RgbaImage,
    bx: u32,
    by: u32,
    bw: u32,
    bh: u32,
    r_px: f32,
    bg: Color,
    stroke: Color,
) {
    let bg_px = Rgba([bg.r, bg.g, bg.b, 255]);
    let sdist = color_dist(stroke, bg) + 14;
    let r = r_px.max(0.0).min((bw.min(bh) as f32) * 0.45);
    let corner = (r.ceil() as u32 + 1).min(bw / 3).min(bh / 3);
    for dy in 0..bh {
        for dx in 0..bw {
            let in_left = dx < corner;
            let in_right = dx + corner >= bw;
            let in_top = dy < corner;
            let in_bot = dy + corner >= bh;
            let in_corner = (in_left || in_right) && (in_top || in_bot);
            let on_stroke = if in_corner && r >= 1.5 {
                let cx = if in_left { r } else { (bw as f32 - 1.0) - r };
                let cy = if in_top { r } else { (bh as f32 - 1.0) - r };
                let dist = ((dx as f32 - cx).powi(2) + (dy as f32 - cy).powi(2)).sqrt();
                (dist - r).abs() <= 1.6
            } else {
                dy <= 1 || dy + 2 >= bh || dx <= 1 || dx + 2 >= bw
            };
            if !on_stroke {
                continue;
            }
            let px = bx + dx;
            let py = by + dy;
            if px >= img.width() || py >= img.height() {
                continue;
            }
            let p = img.get_pixel(px, py).0;
            let chroma = p[0].max(p[1]).max(p[2]) - p[0].min(p[1]).min(p[2]);
            let c = Color::rgb(p[0], p[1], p[2]);
            if chroma <= 12 && (color_dist(c, stroke) <= 18 || color_dist(c, bg) <= sdist) {
                img.put_pixel(px, py, bg_px);
            }
        }
    }
}

fn collect_nodes_by_role(
    node: &UiNode,
    role: Role,
    ox: f32,
    oy: f32,
    strip_w: f32,
    strip_h: f32,
    out: &mut Vec<Rect>,
) {
    let b = node.bounds;
    let rx = b.x - ox;
    let ry = b.y - oy;
    if node.role == role
        && !b.is_empty()
        && rx + b.width > 1.0
        && rx < strip_w - 1.0
        && ry + b.height > 1.0
        && ry < strip_h - 1.0
    {
        out.push(Rect::new(rx, ry, b.width, b.height));
    }
    for c in &node.children {
        collect_nodes_by_role(c, role, ox, oy, strip_w, strip_h, out);
    }
}

fn collect_pinned_tabs(
    node: &UiNode,
    ox: f32,
    oy: f32,
    strip_w: f32,
    strip_h: f32,
    out: &mut Vec<Rect>,
) {
    let b = node.bounds;
    let rx = b.x - ox;
    let ry = b.y - oy;
    if node.role == Role::Tab
        && b.width >= 24.0
        && b.width <= 64.0
        && b.height >= 20.0
        && b.height <= 44.0
        && rx >= 0.0
        && ry >= 0.0
        && rx + b.width <= strip_w
        && ry + b.height <= strip_h
    {
        out.push(Rect::new(rx, ry, b.width, b.height));
    }
    for c in &node.children {
        collect_pinned_tabs(c, ox, oy, strip_w, strip_h, out);
    }
}

/// Scans 1..8px outward from a pinned-tab cluster bbox to detect an enclosing 1px hairline
/// rounded border box (e.g. Helium's `(6, 34, 188x68)` `#353737` outline around pinned tabs).
fn detect_enclosing_hairline_box(
    img: &RgbaImage,
    inner: Rect,
) -> Option<(u32, u32, u32, u32, Color, f32, Color)> {
    let mid_x = (inner.x + inner.width * 0.5).clamp(4.0, img.width().saturating_sub(4) as f32) as u32;
    let mid_y = (inner.y + inner.height * 0.5).clamp(4.0, img.height().saturating_sub(4) as f32) as u32;
    let ix1 = inner.x.round().max(1.0) as u32;
    let iy1 = inner.y.round().max(1.0) as u32;
    let ix2 = inner.right().round().min(img.width().saturating_sub(2) as f32) as u32;
    let iy2 = inner.bottom().round().min(img.height().saturating_sub(2) as f32) as u32;

    let outer_bg = sample_median_col(img, 1, (iy2 + 8).min(img.height().saturating_sub(2)));

    // Scan up from iy1, down from iy2, left from ix1, right from ix2 within 1..8px for the 1px border line
    let find_line = |coords: Vec<(u32, u32)>| -> Option<(u32, u32, Color)> {
        for (px, py) in coords {
            let p = img.get_pixel(px, py).0;
            let c = Color::rgb(p[0], p[1], p[2]);
            let d = color_dist(c, outer_bg);
            if (14..=120).contains(&d) {
                return Some((px, py, c));
            }
        }
        None
    };

    let (_, top_y, stroke_col) = find_line(
        (1..=8u32)
            .filter_map(|d| iy1.checked_sub(d).map(|y| (mid_x, y)))
            .collect(),
    )?;
    let (_, bot_y, bot_col) = find_line(
        (0..=8u32)
            .filter_map(|d| {
                let y = iy2 + d;
                (y < img.height()).then_some((mid_x, y))
            })
            .collect(),
    )?;
    let (left_x, _, left_col) = find_line(
        (1..=8u32)
            .filter_map(|d| ix1.checked_sub(d).map(|x| (x, mid_y)))
            .collect(),
    )?;
    let (right_x, _, right_col) = find_line(
        (0..=8u32)
            .filter_map(|d| {
                let x = ix2 + d;
                (x < img.width()).then_some((x, mid_y))
            })
            .collect(),
    )?;

    if color_dist(stroke_col, bot_col) > 16
        || color_dist(stroke_col, left_col) > 16
        || color_dist(stroke_col, right_col) > 16
    {
        return None;
    }

    let bw = right_x.saturating_sub(left_x) + 1;
    let bh = bot_y.saturating_sub(top_y) + 1;
    if bw < 40 || bh < 24 {
        return None;
    }

    let bdist = color_dist(stroke_col, outer_bg);
    let mut r_px = 0.0f32;
    for dx in 0..16u32 {
        let p = img.get_pixel((left_x + dx).min(img.width() - 1), top_y).0;
        if color_dist(Color::rgb(p[0], p[1], p[2]), stroke_col) <= (bdist / 2).max(8) {
            if dx >= 2 {
                r_px = dx as f32 + 1.5;
            }
            break;
        }
    }

    Some((left_x, top_y, bw, bh, stroke_col, r_px, outer_bg))
}

fn collect_chrome_icon_candidates(
    node: &UiNode,
    ox: f32,
    oy: f32,
    strip_w: f32,
    strip_h: f32,
    out: &mut Vec<(String, Rect)>,
) {
    let b = node.bounds;
    let rx = b.x - ox;
    let ry = b.y - oy;
    let inside = !b.is_empty()
        && rx >= -1.0
        && ry >= -1.0
        && rx + b.width <= strip_w + 1.0
        && ry + b.height <= strip_h + 1.0;

    if inside && node.role == Role::Button {
        let label = node.name.clone().unwrap_or_default();
        // Skip hidden offscreen/placeholder buttons (e.g. Chromium's hidden `Maximize` at x=1220 when maximized,
        // or hidden `You` profile button at x=0,y=0, or hidden tab Close buttons!)
        let is_hidden_dup = label == "Maximize" && rx > 500.0 && rx < 2000.0;
        let is_hidden_close = label == "Close" && rx < 200.0;
        let is_zero_origin_you = label == "You" && rx < 1.0 && ry < 1.0;
        if !is_hidden_dup && !is_hidden_close && !is_zero_origin_you {
            if b.width <= 52.0 && b.height <= 44.0 && b.width >= 14.0 && b.height >= 14.0 {
                out.push((label, Rect::new(rx, ry, b.width, b.height)));
            } else if b.width >= 80.0 && b.height <= 40.0 && node.display_text().is_some() {
                // Wide sidebar button with a leading monochrome icon (e.g. `+ New Tab`): trace its left 28px icon slot!
                out.push((format!("{label} icon"), Rect::new(rx, ry, 28.0, b.height)));
            }
        }
    }
    for c in &node.children {
        collect_chrome_icon_candidates(c, ox, oy, strip_w, strip_h, out);
    }
}

fn sample_median_col(img: &RgbaImage, cx: u32, cy: u32) -> Color {
    let mut rs = Vec::with_capacity(9);
    let mut gs = Vec::with_capacity(9);
    let mut bs = Vec::with_capacity(9);
    for dy in -1i32..=1 {
        for dx in -1i32..=1 {
            let x = (cx as i32 + dx).clamp(0, img.width().saturating_sub(1) as i32) as u32;
            let y = (cy as i32 + dy).clamp(0, img.height().saturating_sub(1) as i32) as u32;
            let p = img.get_pixel(x, y).0;
            rs.push(p[0]);
            gs.push(p[1]);
            bs.push(p[2]);
        }
    }
    rs.sort_unstable();
    gs.sort_unstable();
    bs.sort_unstable();
    let mid = rs.len() / 2;
    Color::rgb(rs[mid], gs[mid], bs[mid])
}

fn perimeter_median_color(img: &RgbaImage, x0: u32, y0: u32, w: u32, h: u32) -> Color {
    let mut rs = Vec::new();
    let mut gs = Vec::new();
    let mut bs = Vec::new();
    for dx in 0..w {
        for &py in &[y0, y0 + h - 1] {
            let p = img.get_pixel(x0 + dx, py).0;
            rs.push(p[0]);
            gs.push(p[1]);
            bs.push(p[2]);
        }
    }
    for dy in 1..(h - 1) {
        for &px in &[x0, x0 + w - 1] {
            let p = img.get_pixel(px, y0 + dy).0;
            rs.push(p[0]);
            gs.push(p[1]);
            bs.push(p[2]);
        }
    }
    rs.sort_unstable();
    gs.sort_unstable();
    bs.sort_unstable();
    let mid = rs.len() / 2;
    Color::rgb(rs[mid], gs[mid], bs[mid])
}

fn color_dist(a: Color, b: Color) -> u32 {
    let dr = (a.r as i32 - b.r as i32).abs() as u32;
    let dg = (a.g as i32 - b.g as i32).abs() as u32;
    let db = (a.b as i32 - b.b as i32).abs() as u32;
    dr + dg + db
}
