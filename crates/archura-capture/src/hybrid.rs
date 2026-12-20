use archura_core::{
    CHROME_ASSET_ID, Color, ContentSource, PREVIEW_ASSET_ID, Rect, Role, StyleProvenance,
    TextAlign, UiNode,
};
use image::{ImageFormat, Rgba, RgbaImage};
use std::collections::{BTreeMap, HashMap};
use std::io::Cursor;

/// Merges a captured accessibility tree with an optional backup pixel screenshot:
/// - Keeps EVERY text/control widget as real vector primitives (NO giant single-PNG cheat!).
/// - Measures exact background color (mode), transparency, border color/width, corner radius,
///   exact text ink color, inferred font size, and text alignment directly from screen pixels.
/// - Crops `<image>` PNGs ONLY for actual images, icons, icon-only buttons, canvases,
///   or an opaque fallback when an app exposes zero accessibility tree.
pub fn merge_tree_with_pixels(
    raw_root: Option<UiNode>,
    backup_image: Option<&RgbaImage>,
    scale_factor: f32,
    app_name_hint: &str,
) -> (UiNode, BTreeMap<String, Vec<u8>>, Vec<String>, f32, f32) {
    let mut assets = BTreeMap::new();
    let mut notes = Vec::new();
    let scale = scale_factor.max(1.0);

    match (raw_root, backup_image) {
        (Some(mut root), Some(img)) => {
            let ox = root.bounds.x;
            let oy = root.bounds.y;
            translate_tree(&mut root, -ox, -oy);

            if root.bounds.is_empty() {
                root.bounds.width = img.width() as f32 / scale;
                root.bounds.height = img.height() as f32 / scale;
            }

            let orig_w = root.bounds.width.max(1.0);
            let orig_h = root.bounds.height.max(1.0);

            // Only fall back to a full pixel image if the app exposed ZERO semantic children/text
            if root.node_count() <= 1 && root.display_text().is_none() {
                if let Some(png) = encode_png(img) {
                    assets.insert(PREVIEW_ASSET_ID.to_string(), png);
                    root.source = ContentSource::PixelFallback {
                        asset_id: PREVIEW_ASSET_ID.to_string(),
                    };
                    notes.push(
                        "Target app exposed no DOM/accessibility objects; captured lossless pixels."
                            .into(),
                    );
                }
                return (root, assets, notes, orig_w, orig_h);
            }

            let (default_font, default_size) = crate::fonts::default_font_for_app(app_name_hint);
            apply_default_fonts(&mut root, &default_font, default_size);

            // Guard against sampling the wrong window's pixels (e.g., Wayland mismatch)
            let tree_aspect = orig_w / orig_h;
            let img_aspect = img.width() as f32 / img.height().max(1) as f32;
            let aspect_ratio_diff = (tree_aspect - img_aspect).abs() / tree_aspect.max(0.1);

            if aspect_ratio_diff <= 0.28 {
                let img_scale_x = img.width() as f32 / orig_w;
                let img_scale_y = img.height() as f32 / orig_h;

                let mut counter = 0usize;
                let mut text_erases: Vec<(u32, u32, u32, u32, Color)> = Vec::new();
                enrich_node(
                    &mut root,
                    None,
                    img,
                    img_scale_x,
                    img_scale_y,
                    &mut assets,
                    &mut counter,
                    &mut text_erases,
                );

                // Build the screenshot-faithful `__chrome__` layer:
                // exact real screenshot pixels with ONLY the tight text ink interiors cleanly
                // filled with their local background color so real visible vector `<text>` renders
                // cleanly on top with zero ghosting and 100% authentic app chrome/icons/borders!
                let mut chrome = img.clone();
                for (tx, ty, tw, th, fill_bg) in text_erases {
                    let px_col = Rgba([fill_bg.r, fill_bg.g, fill_bg.b, 255]);
                    for py in ty..(ty + th).min(chrome.height()) {
                        for px in tx..(tx + tw).min(chrome.width()) {
                            chrome.put_pixel(px, py, px_col);
                        }
                    }
                }
                if let Some(chrome_png) = encode_png(&chrome) {
                    assets.insert(CHROME_ASSET_ID.to_string(), chrome_png);
                }
            } else {
                notes.push(format!(
                    "Pixel capture ({}x{}) did not match target window aspect ({:.0}x{:.0}); kept pure vector tree.",
                    img.width(),
                    img.height(),
                    orig_w,
                    orig_h
                ));
            }

            prune_empty_noise(&mut root);
            (root, assets, notes, orig_w, orig_h)
        }
        (Some(mut root), None) => {
            let (default_font, default_size) = crate::fonts::default_font_for_app(app_name_hint);
            apply_default_fonts(&mut root, &default_font, default_size);
            let ox = root.bounds.x;
            let oy = root.bounds.y;
            translate_tree(&mut root, -ox, -oy);
            if root.bounds.is_empty() {
                root.bounds.width = 1024.0;
                root.bounds.height = 720.0;
            }
            prune_empty_noise(&mut root);
            let orig_w = root.bounds.width;
            let orig_h = root.bounds.height;
            (root, assets, notes, orig_w, orig_h)
        }
        (None, Some(img)) => {
            // Honest screenshot fallback when the app exposes no native UI/DOM tree:
            // ZERO fake OCR, ZERO hallucinations — just a crisp real screenshot!
            let orig_w = (img.width() as f32 / scale).max(1.0);
            let orig_h = (img.height() as f32 / scale).max(1.0);
            let mut root = UiNode::new("root", Role::Window, Rect::new(0.0, 0.0, orig_w, orig_h));
            root.name = Some(app_name_hint.to_string());
            if let Some(png) = encode_png(img) {
                assets.insert(PREVIEW_ASSET_ID.to_string(), png);
                root.source = ContentSource::PixelFallback {
                    asset_id: PREVIEW_ASSET_ID.to_string(),
                };
            }
            notes.push(format!(
                "`{app_name_hint}` exposes no accessibility/DOM tree; captured honest screenshot."
            ));
            (root, assets, notes, orig_w, orig_h)
        }
        (None, None) => {
            let mut root = UiNode::new("root", Role::Window, Rect::new(0.0, 0.0, 800.0, 600.0));
            root.name = Some("Empty Capture".into());
            let mut msg = UiNode::new("empty-msg", Role::Text, Rect::new(32.0, 32.0, 600.0, 48.0));
            msg.text = Some(
                "No accessibility objects or pixels were captured. Run `archura doctor` to check setup."
                    .into(),
            );
            root.children.push(msg);
            notes.push("Both accessibility and pixel capture returned empty.".into());
            (root, assets, notes, 800.0, 600.0)
        }
    }
}

fn apply_default_fonts(node: &mut UiNode, family: &str, default_size: f32) {
    if node.style.font_family.is_none() {
        node.style.font_family = Some(family.to_string());
    }
    if (node.style.font_size - 14.0).abs() < 0.01 && !matches!(node.role, Role::Heading) {
        node.style.font_size = default_size;
    }
    for c in &mut node.children {
        apply_default_fonts(c, family, default_size);
    }
}

#[allow(clippy::too_many_arguments)]
fn enrich_node(
    node: &mut UiNode,
    parent_bg: Option<Color>,
    img: &RgbaImage,
    scale_x: f32,
    scale_y: f32,
    assets: &mut BTreeMap<String, Vec<u8>>,
    counter: &mut usize,
    text_erases: &mut Vec<(u32, u32, u32, u32, Color)>,
) {
    let mut effective_bg = parent_bg;

    if !node.states.offscreen
        && !node.bounds.is_empty()
        && let Some((px, py, pw, ph)) = map_rect_to_image(node.bounds, scale_x, scale_y, img)
    {
        let sampled_bg = dominant_perimeter_color(img, px, py, pw, ph);
        let is_root = parent_bg.is_none();

        // Detect real 1px border distinct from both interior and parent background
        let detected_border = if !is_root && pw >= 16 && ph >= 14 {
            detect_border_color(img, px, py, pw, ph, sampled_bg, parent_bg)
        } else {
            None
        };

        if let Some(bc) = detected_border
            && node.style.border_color.is_none()
        {
            node.style.border_color = Some(bc);
            node.style.border_width = 1.0;
        }

        // Only give a node its own background fill if it's root OR visually distinct from parent
        let distinct_from_parent = parent_bg
            .map(|pbg| color_dist(sampled_bg, pbg) >= 15)
            .unwrap_or(true);

        if node.style.bg_color.is_none()
            && (is_root || distinct_from_parent || detected_border.is_some())
        {
            node.style.bg_color = Some(sampled_bg);
        }

        effective_bg = node.style.bg_color.or(parent_bg);

        // Measure corner radius on distinct rounded controls (buttons, inputs, tabs, cards)
        if node.style.border_radius == 0.0
            && (distinct_from_parent || detected_border.is_some())
            && !is_root
            && pw >= 20
            && ph >= 18
            && let Some(pbg) = parent_bg
        {
            node.style.border_radius = detect_corner_radius(img, px, py, pw, ph, pbg, sampled_bg);
        }

        // Decide whether this node is a genuine image/icon/canvas vs real vector text object
        let is_icon_button = node
            .raw_attrs
            .get("archura_icon_button")
            .map(|v| v == "true")
            .unwrap_or(false);
        let is_explicit_visual = matches!(node.role, Role::Image | Role::Icon | Role::Canvas);
        let is_opaque_visual_leaf = node.children.is_empty()
            && node.display_text().is_none()
            && pw >= 12
            && ph >= 12
            && has_visual_variance(img, px, py, pw, ph);

        if is_explicit_visual || is_icon_button || is_opaque_visual_leaf {
            let cropped = image::imageops::crop_imm(img, px, py, pw, ph).to_image();
            if let Some(png) = encode_png(&cropped) {
                *counter += 1;
                let asset_id = format!("asset-{counter}");
                assets.insert(asset_id.clone(), png);
                node.source = if is_explicit_visual || is_icon_button {
                    ContentSource::HybridImage { asset_id }
                } else {
                    ContentSource::PixelFallback { asset_id }
                };
            }
        } else if node.display_text().is_some() && node.children.is_empty() {
            // Real vector text node: extract exact ink color, inferred font size, and alignment,
            // and record its tight ink box to erase from the `__chrome__` layer!
            let is_spinbutton = node
                .raw_attrs
                .get("archura_spinbutton")
                .map(|v| v == "1")
                .unwrap_or(false);
            let bg_ref = if is_spinbutton && ph >= 12 {
                // Sample inside the spinbutton interior (avoiding 1px dark border stroke)
                dominant_perimeter_color(img, px + 3, py + 3, pw.saturating_sub(6).max(2), ph.saturating_sub(6).max(2))
            } else {
                effective_bg.unwrap_or(sampled_bg)
            };
            if is_spinbutton {
                node.style.bg_color = Some(bg_ref);
            }
            if let Some(ink) = measure_text_ink_opts(img, px, py, pw, ph, bg_ref, is_spinbutton) {
                if node.style.fg_color.is_none() {
                    // Preserve intentionally muted UI labels (e.g. "+ New Tab" #686969 on #1e2020,
                    // contrast ~2.6:1) instead of overriding them to harsh white!
                    let fg = if contrast_ratio(ink.color, bg_ref) >= 1.6 {
                        ink.color
                    } else {
                        bg_ref.contrasting_text()
                    };
                    node.style.fg_color = Some(fg);
                    if node.style.provenance == StyleProvenance::Unresolved {
                        node.style.provenance = StyleProvenance::SampledFromPixels;
                    }
                }
                // Record tight ink rect (+1px pad) to cleanly erase rasterized glyphs on __chrome__.
                // For single-line text (eh <= 48), allow erasing across the full width of narrow
                // chrome strips (e.g. 205px vertical tab sidebar), and when `erase_full_text_span`
                // is set (browser tabs with right-edge alpha fade), erase through the right edge
                // of the text box so faded tail glyphs never ghost behind the vector text!
                let full_span = node
                    .raw_attrs
                    .get("erase_full_text_span")
                    .map(|v| v == "1")
                    .unwrap_or(false);
                let ex = (px + ink.min_x).saturating_sub(if is_spinbutton { 1 } else { 2 });
                let ey = if is_spinbutton {
                    (py + ink.min_y).max(py + 3).saturating_sub(1)
                } else {
                    (py + ink.min_y).saturating_sub(2)
                };
                let ew = if full_span {
                    (pw.saturating_sub(ink.min_x) + 3).min(pw)
                } else if is_spinbutton {
                    (ink.max_x.saturating_sub(ink.min_x) + 3).min(pw.saturating_sub(ink.min_x))
                } else {
                    (ink.max_x.saturating_sub(ink.min_x) + 4).min(pw)
                };
                let max_eh = if is_spinbutton { ph.saturating_sub(6) } else { ph };
                let eh = (ink.height + if is_spinbutton { 2 } else { 4 }).min(max_eh);
                let max_erase_w = if eh <= 48 { img.width() } else { img.width() / 2 };
                if ew >= 4 && eh >= 4 && ew <= max_erase_w {
                    text_erases.push((ex, ey, ew, eh, bg_ref));
                }
                // Record exact first ink pixel column so left-aligned labels & spinbuttons align 1:1
                // (trim leading spaces on `text` so `ink_min_x` isn't double-counted!)
                if ink.min_x > 0 && ink.min_x < pw / 2 {
                    node.raw_attrs
                        .insert("ink_min_x".into(), format!("{}", ink.min_x));
                    if node.style.text_align == TextAlign::Left
                        && let Some(ref mut t) = node.text
                    {
                        let trimmed = t.trim_start();
                        if trimmed.len() != t.len() {
                            *t = trimmed.to_string();
                        }
                    }
                }
                // Detect GTK/Qt tabular-figure numeric readouts (e.g. Inkscape's `2600,75` / `117,91`
                // where `1` takes full digit width via OpenType `tnum`!)
                if let Some(txt) = node.display_text() {
                    let trimmed = txt.trim();
                    let digit_count = trimmed.chars().filter(|c| c.is_ascii_digit()).count();
                    let is_numeric = digit_count >= 2
                        && trimmed.len() <= 16
                        && trimmed.chars().all(|c| {
                            c.is_ascii_digit()
                                || matches!(c, ',' | '.' | '-' | '+' | '°' | '%' | ' ' | ':' | '/')
                        });
                    if is_numeric {
                        node.raw_attrs.insert("tabular_nums".into(), "1".into());
                    }
                }
                if is_spinbutton {
                    // Trim GTK's leading padding spaces (e.g. "  59%") since `ink_min_x` pins the real glyph start
                    if let Some(ref mut t) = node.text {
                        let trimmed = t.trim_start();
                        if trimmed.len() != t.len() {
                            *t = trimmed.to_string();
                        }
                    }
                    node.raw_attrs.insert("lock_align".into(), "1".into());
                }
                // Only record font_size as unresolved/sampled if AT-SPI didn't report a native size
                if node.style.provenance != StyleProvenance::NativeAccessibility
                    && node.style.provenance != StyleProvenance::ExactDom
                    && (node.style.font_size - 14.0).abs() < 0.01
                    && ph <= 72
                {
                    let inferred = (ink.height as f32 / scale_y.max(1.0) * 1.28).clamp(10.0, 34.0);
                    if inferred >= 10.0 {
                        node.style.font_size = inferred;
                        node.unresolved_fields.push("font_size".into());
                    }
                }
                // Detect centered vs left vs right text alignment (skip when caller locked alignment)
                let lock_align = is_spinbutton
                    || node
                        .raw_attrs
                        .get("erase_full_text_span")
                        .map(|v| v == "1")
                        .unwrap_or(false);
                if !lock_align && node.style.text_align == TextAlign::Left && pw >= 36 {
                    let left_margin = ink.min_x as f32;
                    let right_margin = (pw.saturating_sub(1 + ink.max_x)) as f32;
                    let margin_diff = (left_margin - right_margin).abs();
                    if left_margin > 6.0 && right_margin > 6.0 && margin_diff <= (pw as f32 * 0.18) {
                        node.style.text_align = TextAlign::Center;
                    } else if right_margin < 10.0 && left_margin > pw as f32 * 0.35 {
                        node.style.text_align = TextAlign::Right;
                    }
                }
            } else if node.style.fg_color.is_none() {
                node.style.fg_color = Some(bg_ref.contrasting_text());
            }
        }
    }

    for child in &mut node.children {
        enrich_node(
            child,
            effective_bg,
            img,
            scale_x,
            scale_y,
            assets,
            counter,
            text_erases,
        );
    }
}

struct InkMetrics {
    color: Color,
    min_x: u32,
    max_x: u32,
    min_y: u32,
    height: u32,
}

fn measure_text_ink_opts(
    img: &RgbaImage,
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    bg: Color,
    exclude_spin_steppers: bool,
) -> Option<InkMetrics> {
    // For single-line controls (tabs, buttons, URL bars with h <= 36), scan from the exact box
    // boundary (inset_x = 0) so glyphs flush at the left edge (e.g. Helium's `y` at x=961) are
    // measured and cleanly erased with zero ghosting! For spinbuttons, inset 4px vertically &
    // horizontally so the 1px outer border never merges with the text or `−`/`+` steppers.
    let inset_x = if exclude_spin_steppers {
        4.min(w / 8)
    } else if h <= 36 {
        0
    } else {
        (w / 16).min(3)
    };
    let inset_y = if exclude_spin_steppers {
        4.min(h / 4)
    } else if h <= 36 {
        0
    } else {
        (h / 12).min(2)
    };
    let x0 = x + inset_x;
    let y0 = y + inset_y;
    let mut x1 = x + w.saturating_sub(inset_x);
    let y1 = y + h.saturating_sub(inset_y);
    if x1 <= x0 + 2 || y1 <= y0 + 2 {
        return None;
    }

    // For GTK/Qt spinbuttons (`[  0,000  −  + ]`), find the rightmost two compact stepper icon
    // column runs in the right half and stop `x1` before them so `−` and `+` are never erased!
    if exclude_spin_steppers && w >= 60 {
        let scan_w = (x1 - x0) as usize;
        let mut active_cols = vec![false; scan_w];
        for py in y0..y1 {
            for dx in 0..scan_w {
                let p = img.get_pixel(x0 + dx as u32, py).0;
                if color_dist(Color::rgb(p[0], p[1], p[2]), bg) >= 36 {
                    active_cols[dx] = true;
                }
            }
        }
        let mut runs: Vec<(usize, usize)> = Vec::new();
        let mut cur_start: Option<usize> = None;
        for (i, &on) in active_cols.iter().enumerate() {
            if on && cur_start.is_none() {
                cur_start = Some(i);
            } else if !on && let Some(s) = cur_start.take() {
                runs.push((s, i - 1));
            }
        }
        if let Some(s) = cur_start {
            runs.push((s, scan_w - 1));
        }
        if runs.len() >= 3 {
            let r_last = runs[runs.len() - 1];
            let r_prev = runs[runs.len() - 2];
            let both_compact = (r_last.1 - r_last.0 + 1) <= 20 && (r_prev.1 - r_prev.0 + 1) <= 20;
            let in_right_half = inset_x + r_prev.0 as u32 >= w * 42 / 100;
            if both_compact && in_right_half {
                let cutoff = x0 + r_prev.0 as u32;
                if cutoff > x0 + 6 {
                    x1 = cutoff.saturating_sub(2).max(x0 + 4);
                }
            }
        }
    }

    let mut min_ix = u32::MAX;
    let mut max_ix = 0u32;
    let mut min_iy = u32::MAX;
    let mut max_iy = 0u32;
    let mut buckets: HashMap<(u8, u8, u8), (u32, u64, u64, u64)> = HashMap::new();
    let mut ink_pixels = 0u32;

    let step_x = if w > 240 && h > 48 { 2 } else { 1 };
    let step_y = if h > 90 { 2 } else { 1 };

    let mut py = y0;
    while py < y1 {
        let mut px = x0;
        while px < x1 {
            let p = img.get_pixel(px, py).0;
            let c = Color::rgb(p[0], p[1], p[2]);
            let dist = color_dist(c, bg);
            if dist >= 42 {
                ink_pixels += 1;
                let rx = px - x;
                let ry = py - y;
                min_ix = min_ix.min(rx);
                max_ix = max_ix.max(rx);
                min_iy = min_iy.min(ry);
                max_iy = max_iy.max(ry);

                // Weight strongly contrasting pixels higher (centers of glyphs, not anti-aliased fringe)
                let key = (p[0] >> 4, p[1] >> 4, p[2] >> 4);
                let weight = (dist as u32 / 24).max(1);
                let entry = buckets.entry(key).or_insert((0, 0, 0, 0));
                entry.0 += weight;
                entry.1 += p[0] as u64 * weight as u64;
                entry.2 += p[1] as u64 * weight as u64;
                entry.3 += p[2] as u64 * weight as u64;
            }
            px += step_x;
        }
        py += step_y;
    }

    if ink_pixels < 4 {
        return None;
    }

    let best = buckets.into_values().max_by_key(|v| v.0)?;
    let color = Color::rgb(
        (best.1 / best.0 as u64) as u8,
        (best.2 / best.0 as u64) as u8,
        (best.3 / best.0 as u64) as u8,
    );

    Some(InkMetrics {
        color,
        min_x: min_ix,
        max_x: max_ix,
        min_y: min_iy,
        height: max_iy.saturating_sub(min_iy) + 1,
    })
}

/// Computes the dominant color along the inner perimeter of a box using quantized mode voting.
fn dominant_perimeter_color(img: &RgbaImage, x: u32, y: u32, w: u32, h: u32) -> Color {
    let inset_x = (w / 10).clamp(1, 5);
    let inset_y = (h / 10).clamp(1, 5);
    let x0 = (x + inset_x).min(img.width().saturating_sub(1));
    let y0 = (y + inset_y).min(img.height().saturating_sub(1));
    let x1 = (x + w.saturating_sub(1 + inset_x)).min(img.width().saturating_sub(1));
    let y1 = (y + h.saturating_sub(1 + inset_y)).min(img.height().saturating_sub(1));

    let mut buckets: HashMap<(u8, u8, u8), (u32, u64, u64, u64)> = HashMap::new();
    let step_x = ((x1.saturating_sub(x0)) / 12).max(1);
    let step_y = ((y1.saturating_sub(y0)) / 12).max(1);

    let mut add = |px: u32, py: u32| {
        let p = img.get_pixel(px, py).0;
        let key = (p[0] >> 3, p[1] >> 3, p[2] >> 3);
        let e = buckets.entry(key).or_insert((0, 0, 0, 0));
        e.0 += 1;
        e.1 += p[0] as u64;
        e.2 += p[1] as u64;
        e.3 += p[2] as u64;
    };

    let mut sx = x0;
    while sx <= x1 {
        add(sx, y0);
        add(sx, y1);
        sx += step_x;
    }
    let mut sy = y0;
    while sy <= y1 {
        add(x0, sy);
        add(x1, sy);
        sy += step_y;
    }

    if let Some(best) = buckets.into_values().max_by_key(|v| v.0) {
        Color::rgb(
            (best.1 / best.0 as u64) as u8,
            (best.2 / best.0 as u64) as u8,
            (best.3 / best.0 as u64) as u8,
        )
    } else {
        Color::rgb(32, 34, 42)
    }
}

fn detect_border_color(
    img: &RgbaImage,
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    inner_bg: Color,
    parent_bg: Option<Color>,
) -> Option<Color> {
    let mid_x = (x + w / 2).min(img.width().saturating_sub(1));
    let mid_y = (y + h / 2).min(img.height().saturating_sub(1));
    let right_x = (x + w - 1).min(img.width().saturating_sub(1));
    let bottom_y = (y + h - 1).min(img.height().saturating_sub(1));

    let samples = [
        img.get_pixel(mid_x, y).0,
        img.get_pixel(mid_x, bottom_y).0,
        img.get_pixel(x, mid_y).0,
        img.get_pixel(right_x, mid_y).0,
    ];

    let mut distinct = Vec::new();
    for s in samples {
        let c = Color::rgb(s[0], s[1], s[2]);
        let diff_inner = color_dist(c, inner_bg);
        let diff_parent = parent_bg.map(|p| color_dist(c, p)).unwrap_or(99);
        if diff_inner >= 18 && diff_parent >= 12 {
            distinct.push(c);
        }
    }

    if distinct.len() >= 3 {
        let r = distinct.iter().map(|c| c.r as u32).sum::<u32>() / distinct.len() as u32;
        let g = distinct.iter().map(|c| c.g as u32).sum::<u32>() / distinct.len() as u32;
        let b = distinct.iter().map(|c| c.b as u32).sum::<u32>() / distinct.len() as u32;
        Some(Color::rgb(r as u8, g as u8, b as u8))
    } else {
        None
    }
}

fn detect_corner_radius(
    img: &RgbaImage,
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    parent_bg: Color,
    inner_bg: Color,
) -> f32 {
    if color_dist(parent_bg, inner_bg) < 15 {
        return 0.0;
    }
    let corner = img.get_pixel(x, y).0;
    let c = Color::rgb(corner[0], corner[1], corner[2]);
    if color_dist(c, parent_bg) < color_dist(c, inner_bg) {
        // Check diagonal step to estimate small vs pill radius
        let p4 = img
            .get_pixel((x + 3).min(x + w - 1), (y + 3).min(y + h - 1))
            .0;
        let c4 = Color::rgb(p4[0], p4[1], p4[2]);
        if color_dist(c4, parent_bg) < color_dist(c4, inner_bg) {
            10.0
        } else {
            6.0
        }
    } else {
        0.0
    }
}

fn color_dist(a: Color, b: Color) -> i32 {
    (a.r as i32 - b.r as i32).abs()
        + (a.g as i32 - b.g as i32).abs()
        + (a.b as i32 - b.b as i32).abs()
}

fn contrast_ratio(a: Color, b: Color) -> f32 {
    let l1 = a.luminance();
    let l2 = b.luminance();
    let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
    (hi + 0.05) / (lo + 0.05)
}

fn map_rect_to_image(
    rect: Rect,
    scale_x: f32,
    scale_y: f32,
    img: &RgbaImage,
) -> Option<(u32, u32, u32, u32)> {
    let x1 = (rect.x * scale_x).round().clamp(0.0, img.width() as f32) as u32;
    let y1 = (rect.y * scale_y).round().clamp(0.0, img.height() as f32) as u32;
    let x2 = (rect.right() * scale_x)
        .round()
        .clamp(0.0, img.width() as f32) as u32;
    let y2 = (rect.bottom() * scale_y)
        .round()
        .clamp(0.0, img.height() as f32) as u32;
    if x2 > x1 + 1 && y2 > y1 + 1 {
        Some((x1, y1, x2 - x1, y2 - y1))
    } else {
        None
    }
}

fn has_visual_variance(img: &RgbaImage, x: u32, y: u32, w: u32, h: u32) -> bool {
    let step_x = (w / 8).max(1);
    let step_y = (h / 8).max(1);
    let first = img.get_pixel(x, y).0;
    let mut diff_count = 0usize;
    let mut sy = y;
    while sy < y + h {
        let mut sx = x;
        while sx < x + w {
            let p = img.get_pixel(sx, sy).0;
            let delta = (p[0] as i32 - first[0] as i32).abs()
                + (p[1] as i32 - first[1] as i32).abs()
                + (p[2] as i32 - first[2] as i32).abs();
            if delta > 24 {
                diff_count += 1;
                if diff_count >= 4 {
                    return true;
                }
            }
            sx += step_x;
        }
        sy += step_y;
    }
    false
}

fn encode_png(img: &RgbaImage) -> Option<Vec<u8>> {
    let mut buf = Cursor::new(Vec::new());
    img.write_to(&mut buf, ImageFormat::Png).ok()?;
    Some(buf.into_inner())
}

fn translate_tree(node: &mut UiNode, dx: f32, dy: f32) {
    node.bounds = node.bounds.translate(dx, dy);
    for child in &mut node.children {
        translate_tree(child, dx, dy);
    }
}

fn prune_empty_noise(node: &mut UiNode) {
    for child in &mut node.children {
        prune_empty_noise(child);
    }
    node.children.retain(|c| {
        !c.children.is_empty()
            || c.display_text().is_some()
            || c.is_pixel_backed()
            || c.style.bg_color.is_some()
            || c.style.border_color.is_some()
            || matches!(
                c.role,
                Role::Separator | Role::Checkbox | Role::Radio | Role::Slider | Role::ProgressBar
            )
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    #[test]
    fn empty_tree_falls_back_to_pixels() {
        let img = RgbaImage::from_pixel(200, 120, Rgba([40, 50, 60, 255]));
        let (root, assets, notes, w, h) = merge_tree_with_pixels(None, Some(&img), 1.0, "test");
        assert_eq!(w, 200.0);
        assert_eq!(h, 120.0);
        assert!(root.is_pixel_backed());
        assert_eq!(assets.len(), 1);
        assert!(!notes.is_empty());
    }

    #[test]
    fn hybrid_extracts_real_vector_text_colors_and_crops_only_images() {
        let mut img = RgbaImage::from_pixel(300, 100, Rgba([28, 30, 38, 255]));
        // Colorful image icon at (10, 10, 36, 36)
        for y in 12..44 {
            for x in 12..44 {
                img.put_pixel(x, y, Rgba([255, (x * 4) as u8, 79, 255]));
            }
        }
        // Distinct crimson button at (60, 10, 120, 36) with crisp white ink in the middle
        for y in 10..46 {
            for x in 60..180 {
                img.put_pixel(x, y, Rgba([220, 20, 80, 255]));
            }
        }
        for y in 22..34 {
            for x in 105..135 {
                img.put_pixel(x, y, Rgba([255, 255, 255, 255]));
            }
        }

        let mut root = UiNode::new("root", Role::Window, Rect::new(0.0, 0.0, 300.0, 100.0));
        let icon = UiNode::new("icon-1", Role::Image, Rect::new(10.0, 10.0, 36.0, 36.0));
        let mut btn = UiNode::new("btn-1", Role::Button, Rect::new(60.0, 10.0, 120.0, 36.0));
        btn.text = Some("Save".into());
        root.children.push(icon);
        root.children.push(btn);

        let (merged, assets, _, _, _) = merge_tree_with_pixels(Some(root), Some(&img), 1.0, "test");
        // Icon cropped as PNG + __chrome__ faithful screenshot base layer; button remains vector text!
        assert!(assets.contains_key(CHROME_ASSET_ID));
        assert!(merged.children[0].is_pixel_backed());
        assert!(!merged.children[1].is_pixel_backed());
        assert_eq!(merged.children[1].style.bg_color, Some(Color::rgb(220, 20, 80)));
        assert_eq!(merged.children[1].style.fg_color, Some(Color::rgb(255, 255, 255)));
        assert_eq!(merged.children[1].style.text_align, TextAlign::Center);
    }

    #[test]
    fn spinbutton_preserves_steppers_and_tags_tabular_nums() {
        let mut img = RgbaImage::from_pixel(120, 30, Rgba([40, 40, 40, 255]));
        // 1px dark outer border
        for x in 0..120 {
            img.put_pixel(x, 0, Rgba([18, 18, 18, 255]));
            img.put_pixel(x, 29, Rgba([18, 18, 18, 255]));
        }
        for y in 0..30 {
            img.put_pixel(0, y, Rgba([18, 18, 18, 255]));
            img.put_pixel(119, y, Rgba([18, 18, 18, 255]));
        }
        // Numeric text ink ("59%") around x=16..42
        for y in 10..20 {
            for x in 16..42 {
                img.put_pixel(x, y, Rgba([240, 240, 240, 255]));
            }
        }
        // Minus stepper around x=78..88 and plus stepper around x=98..108
        for x in 78..88 {
            img.put_pixel(x, 15, Rgba([220, 220, 220, 255]));
        }
        for x in 98..108 {
            img.put_pixel(x, 15, Rgba([220, 220, 220, 255]));
        }
        for y in 10..20 {
            img.put_pixel(103, y, Rgba([220, 220, 220, 255]));
        }

        let mut root = UiNode::new("root", Role::Window, Rect::new(0.0, 0.0, 120.0, 30.0));
        let mut spin = UiNode::new("spin-1", Role::Input, Rect::new(0.0, 0.0, 120.0, 30.0));
        spin.text = Some("  59%".into());
        spin.style.font_size = 13.333;
        spin.style.provenance = StyleProvenance::NativeAccessibility;
        spin.raw_attrs.insert("archura_spinbutton".into(), "1".into());
        root.children.push(spin);

        let (merged, assets, _, _, _) = merge_tree_with_pixels(Some(root), Some(&img), 1.0, "inkscape");
        let node = &merged.children[0];
        assert_eq!(node.text.as_deref(), Some("59%"), "leading spaces should be trimmed when ink_min_x is recorded");
        assert_eq!(node.raw_attrs.get("ink_min_x").map(String::as_str), Some("16"));
        assert_eq!(node.raw_attrs.get("tabular_nums").map(String::as_str), Some("1"));
        assert_eq!(node.style.text_align, TextAlign::Left);
        // Verify minus and plus steppers are still intact in __chrome__ PNG!
        let chrome_bytes = assets.get(CHROME_ASSET_ID).expect("__chrome__ asset missing");
        let chrome_img = image::load_from_memory(chrome_bytes).unwrap().to_rgba8();
        assert!(chrome_img.get_pixel(83, 15).0[0] > 180, "minus stepper must not be erased");
        assert!(chrome_img.get_pixel(103, 15).0[0] > 180, "plus stepper must not be erased");
        assert!(chrome_img.get_pixel(25, 15).0[0] < 80, "text ink should be erased");
    }
}
