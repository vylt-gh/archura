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
    merge_tree_with_pixels_opts(raw_root, backup_image, scale_factor, app_name_hint, true)
}

pub fn merge_tree_with_pixels_opts(
    raw_root: Option<UiNode>,
    backup_image: Option<&RgbaImage>,
    scale_factor: f32,
    app_name_hint: &str,
    vectorize_native_chrome: bool,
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
                // filled row-by-row with each row's exact unquantized local background color so
                // real visible vector `<text>` renders cleanly on top with zero ghosting, zero
                // color seams, and 100% authentic app chrome/icons/borders/gradients!
                let mut chrome = img.clone();
                for (tx, ty, tw, th, fill_bg) in text_erases {
                    erase_text_region_per_row(img, &mut chrome, tx, ty, tw, th, fill_bg);
                }
                if vectorize_native_chrome {
                    let vec_overlays = crate::native_vector::vectorize_native_chrome(
                        &root,
                        img,
                        &mut chrome,
                        img_scale_x,
                        img_scale_y,
                        app_name_hint,
                    );
                    if !vec_overlays.is_empty() {
                        notes.push(format!(
                            "Vectorized {} native UI chrome elements & SVG icons losslessly.",
                            vec_overlays.len()
                        ));
                        root.children.extend(vec_overlays);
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
        } else if node.display_text().is_some()
            && (node.children.is_empty() || has_disjoint_own_text(node))
        {
            if !node.children.is_empty() {
                node.raw_attrs.insert("has_own_text".into(), "1".into());
            }
            // Real vector text node: extract exact ink color, inferred font size, and alignment,
            // and record its tight ink box to erase from the `__chrome__` layer!
            let is_spinbutton = node
                .raw_attrs
                .get("archura_spinbutton")
                .map(|v| v == "1")
                .unwrap_or(false);
            let is_combobox = node
                .raw_attrs
                .get("archura_combobox")
                .map(|v| v == "1")
                .unwrap_or(false);
            let is_framed_control = is_spinbutton || is_combobox;
            let coarse_bg = if is_framed_control && ph >= 12 {
                // Sample inside the control interior (avoiding 1px dark border stroke)
                dominant_perimeter_color(
                    img,
                    px + 3,
                    py + 3,
                    pw.saturating_sub(6).max(2),
                    ph.saturating_sub(6).max(2),
                )
            } else {
                effective_bg.unwrap_or(sampled_bg)
            };
            // Measure exact unquantized local background color inside this text box so erasing
            // never leaves subtle grey/theme-mismatch seams (e.g. [44,44,44] on [40,40,40] tabs).
            let bg_ref = sample_exact_local_bg(img, px, py, pw, ph, is_framed_control, coarse_bg);
            if is_framed_control {
                node.style.bg_color = Some(bg_ref);
            }
            let control_kind = if is_spinbutton {
                TextControlKind::SpinButton
            } else if is_combobox {
                TextControlKind::ComboBox
            } else if matches!(node.role, Role::Button | Role::Tab | Role::MenuItem) {
                TextControlKind::ButtonOrTab
            } else {
                TextControlKind::Normal
            };
            let mut adj_px = px;
            let mut adj_pw = pw;
            if let Some(mut ink) = measure_text_ink_opts(img, px, py, pw, ph, bg_ref, control_kind) {
                let full_span = node
                    .raw_attrs
                    .get("erase_full_text_span")
                    .map(|v| v == "1")
                    .unwrap_or(false);

                // GTK3 TreeView cells (e.g. Inkscape's Layers tree `dom-layers` / `canvas-bg`)
                // often report `bounds.x` shifted ~14px right of the actual text start. When bright
                // text ink sits directly ON the left boundary (`ink.min_x == 0`) AND continues
                // immediately across `adj_px - 1` with matching text color, scan outward across
                // contiguous text ink (stopping cleanly at any >=5px empty gap before adjacent
                // icons!) and adjust both `node.bounds` and the erase rect!
                if !is_framed_control && !full_span && ph <= 40 && ink.height <= 32 {
                    let y_band0 = py + ink.min_y.saturating_sub(2);
                    let y_band1 = (py + ink.min_y + ink.height + 2).min(py + ph);
                    if ink.min_x == 0 && adj_px > 0 {
                        let spill_l = scan_horizontal_text_spill(
                            img,
                            adj_px,
                            y_band0,
                            y_band1,
                            ph,
                            bg_ref,
                            ink.color,
                            -1,
                            36,
                            5,
                        );
                        if spill_l > 0 {
                            adj_px -= spill_l;
                            adj_pw += spill_l;
                            ink.min_x = 0;
                            ink.max_x += spill_l;
                            ink.core_min_x = 0;
                            ink.core_max_x += spill_l;
                            node.bounds.x -= spill_l as f32 / scale_x.max(1.0);
                            node.bounds.width += spill_l as f32 / scale_x.max(1.0);
                        }
                    }
                    if ink.max_x + 1 >= adj_pw && adj_px + adj_pw < img.width() {
                        let spill_r = scan_horizontal_text_spill(
                            img,
                            adj_px + adj_pw - 1,
                            y_band0,
                            y_band1,
                            ph,
                            bg_ref,
                            ink.color,
                            1,
                            12,
                            4,
                        );
                        if spill_r > 0 {
                            adj_pw += spill_r;
                            ink.max_x = adj_pw - 1;
                            ink.core_max_x = ink.core_max_x.max(adj_pw - 1);
                            node.bounds.width += spill_r as f32 / scale_x.max(1.0);
                        }
                    }
                }

                if node.style.provenance != StyleProvenance::ExactDom {
                    // Always prefer the real measured peak glyph-center ink color from the actual
                    // screenshot pixels over AT-SPI2's `fg-color` when they diverge: when Spectacle's
                    // overlay steals focus before AT-SPI2 is queried, GTK3 switches AT-SPI2 `fg-color`
                    // to dim `:backdrop` grey (`#919190` / `#d6d6d6`) even though the captured pixels
                    // were focused (`#eeeeec`)! Preserves genuinely muted controls (`O: 100`, "+ New Tab")
                    // because their measured pixel ink color IS muted.
                    let fg = if contrast_ratio(ink.color, bg_ref) >= 1.6 {
                        ink.color
                    } else {
                        bg_ref.contrasting_text()
                    };
                    let replace = node.style.fg_color.is_none()
                        || ink.skipped_leading_icon
                        || node
                            .style
                            .fg_color
                            .map(|c| color_dist(c, fg) >= 10)
                            .unwrap_or(true);
                    if replace {
                        node.style.fg_color = Some(fg);
                        if node.style.provenance == StyleProvenance::Unresolved {
                            node.style.provenance = StyleProvenance::SampledFromPixels;
                        }
                    }
                }

                // Record tight ink rect (+pad) to cleanly erase rasterized glyphs on __chrome__.
                // Compute explicit inclusive end `ex2` so left padding never causes right-edge
                // off-by-one clipping (e.g. the last pixel column of `Export` tab text)!
                let pad_x: u32 = if is_framed_control { 1 } else { 2 };
                let ex = if is_framed_control {
                    (adj_px + ink.min_x).max(adj_px + 3).saturating_sub(pad_x)
                } else {
                    (adj_px + ink.min_x).saturating_sub(pad_x)
                };
                let ey = if is_framed_control {
                    (py + ink.min_y).max(py + 3).saturating_sub(1)
                } else {
                    (py + ink.min_y).saturating_sub(2)
                };
                let ex2 = if full_span {
                    (adj_px + adj_pw + 1).min(img.width())
                } else if is_framed_control {
                    let right_limit = ink.right_cutoff.unwrap_or(adj_px + adj_pw.saturating_sub(3));
                    (adj_px + ink.max_x + 1 + pad_x).min(right_limit)
                } else {
                    (adj_px + ink.max_x + 1 + pad_x).min(img.width())
                };
                let ew = ex2.saturating_sub(ex);
                let ey2 = if is_framed_control {
                    (py + ink.min_y + ink.height + 1).min(py + ph.saturating_sub(3))
                } else {
                    (py + ink.min_y + ink.height + 2).min(py + ph)
                };
                let eh = ey2.saturating_sub(ey);
                let max_erase_w = if eh <= 48 { img.width() } else { img.width() / 2 };
                if ew >= 4 && eh >= 4 && ew <= max_erase_w {
                    text_erases.push((ex, ey, ew, eh, bg_ref));
                }

                // Record exact screen ink bounds (in logical CSS px, using strong-core ink pixels
                // so faint AA fringe never adds +-1px jitter) so SVG/HTML exporters can align
                // glyph origins, baselines, and word anchors to sub-pixel accuracy!
                if ink.height <= 48 {
                    let sx = scale_x.max(1.0);
                    let sy = scale_y.max(1.0);
                    node.raw_attrs.insert(
                        "ink_min_x".into(),
                        format!("{:.2}", ink.core_min_x as f32 / sx),
                    );
                    node.raw_attrs.insert(
                        "ink_max_x".into(),
                        format!("{:.2}", ink.core_max_x as f32 / sx),
                    );
                    node.raw_attrs.insert(
                        "ink_min_y".into(),
                        format!("{:.2}", ink.core_min_y as f32 / sy),
                    );
                    node.raw_attrs.insert(
                        "ink_max_y".into(),
                        format!("{:.2}", ink.core_max_y as f32 / sy),
                    );
                    if node.style.text_align == TextAlign::Left
                        && ink.core_min_x > 0
                        && let Some(ref mut t) = node.text
                    {
                        let trimmed = t.trim_start();
                        if trimmed.len() != t.len() {
                            *t = trimmed.to_string();
                        }
                    }
                    // For longer multi-word UI sentences (e.g. statusbar hints), record exact
                    // per-word x-offsets when detected visual word clusters match the text words
                    // 1-to-1, eliminating FreeType-hinted vs unhinted SVG mid-sentence drift!
                    if !is_framed_control
                        && !full_span
                        && let Some(txt) = node.display_text()
                        && !txt.contains('\n')
                    {
                        let words: Vec<&str> = txt.split(' ').filter(|w| !w.is_empty()).collect();
                        if words.len() >= 2 && txt.split(' ').count() == words.len() {
                            let y_scan0 = py + ink.core_min_y.saturating_sub(1);
                            let y_scan1 = (py + ink.core_max_y + 2).min(py + ph);
                            let x_scan0 = adj_px + ink.core_min_x;
                            let x_scan1 = (adj_px + ink.core_max_x + 1).min(img.width());
                            let clusters = detect_word_clusters(
                                img,
                                x_scan0,
                                y_scan0,
                                x_scan1,
                                y_scan1,
                                bg_ref,
                                45,
                                3,
                            );
                            if clusters.len() == words.len() {
                                let serialized = clusters
                                    .iter()
                                    .map(|&(wx, _)| {
                                        format!("{:.2}", (wx.saturating_sub(adj_px)) as f32 / sx)
                                    })
                                    .collect::<Vec<_>>()
                                    .join(",");
                                node.raw_attrs.insert("word_xs".into(), serialized);
                            }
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
                if is_framed_control || ink.skipped_leading_icon {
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
                let lock_align = is_framed_control
                    || ink.skipped_leading_icon
                    || node
                        .raw_attrs
                        .get("erase_full_text_span")
                        .map(|v| v == "1")
                        .unwrap_or(false);
                if !lock_align && node.style.text_align == TextAlign::Left && adj_pw >= 36 {
                    let left_margin = ink.min_x as f32;
                    let right_margin = (adj_pw.saturating_sub(1 + ink.max_x)) as f32;
                    let margin_diff = (left_margin - right_margin).abs();
                    if left_margin > 6.0 && right_margin > 6.0 && margin_diff <= (adj_pw as f32 * 0.18) {
                        node.style.text_align = TextAlign::Center;
                    } else if right_margin < 10.0 && left_margin > adj_pw as f32 * 0.35 {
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum TextControlKind {
    Normal,
    SpinButton,
    ComboBox,
    ButtonOrTab,
}

struct InkMetrics {
    color: Color,
    min_x: u32,
    max_x: u32,
    min_y: u32,
    height: u32,
    core_min_x: u32,
    core_max_x: u32,
    core_min_y: u32,
    core_max_y: u32,
    right_cutoff: Option<u32>,
    skipped_leading_icon: bool,
}

fn find_column_runs(
    img: &RgbaImage,
    x0: u32,
    y0: u32,
    x1: u32,
    y1: u32,
    bg: Color,
    thresh: i32,
) -> Vec<(usize, usize)> {
    let scan_w = x1.saturating_sub(x0) as usize;
    let mut active_cols = vec![false; scan_w];
    for py in y0..y1 {
        for dx in 0..scan_w {
            let p = img.get_pixel(x0 + dx as u32, py).0;
            if color_dist(Color::rgb(p[0], p[1], p[2]), bg) >= thresh {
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
    runs
}

fn measure_text_ink_opts(
    img: &RgbaImage,
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    bg: Color,
    kind: TextControlKind,
) -> Option<InkMetrics> {
    let is_framed = matches!(kind, TextControlKind::SpinButton | TextControlKind::ComboBox);
    // For single-line controls (tabs, buttons, URL bars with h <= 36), scan from the exact box
    // boundary (inset_x = 0) so glyphs flush at the left edge (e.g. Helium's `y` at x=961) are
    // measured and cleanly erased with zero ghosting! For spinbuttons/comboboxes, inset 4px
    // vertically & horizontally so the 1px outer border never merges with the text or steppers/arrow.
    let inset_x = if is_framed {
        4.min(w / 8)
    } else if h <= 36 {
        0
    } else {
        (w / 16).min(3)
    };
    let inset_y = if is_framed {
        4.min(h / 4)
    } else if h <= 36 {
        0
    } else {
        (h / 12).min(2)
    };
    let mut x0 = x + inset_x;
    let y0 = y + inset_y;
    let mut x1 = x + w.saturating_sub(inset_x);
    let y1 = y + h.saturating_sub(inset_y);
    if x1 <= x0 + 2 || y1 <= y0 + 2 {
        return None;
    }

    let mut right_cutoff: Option<u32> = None;
    let mut skipped_leading_icon = false;

    // 1) For GTK/Qt spinbuttons (`[  0,000  −  + ]`), exclude the rightmost two compact stepper
    //    icon runs in the right half so `−` and `+` are never erased!
    if kind == TextControlKind::SpinButton && w >= 60 {
        let runs = find_column_runs(img, x0, y0, x1, y1, bg, 36);
        if runs.len() >= 3 {
            let r_last = runs[runs.len() - 1];
            let r_prev = runs[runs.len() - 2];
            let both_compact = (r_last.1 - r_last.0 + 1) <= 20 && (r_prev.1 - r_prev.0 + 1) <= 20;
            let in_right_half = inset_x + r_prev.0 as u32 >= w * 42 / 100;
            if both_compact && in_right_half {
                let cutoff = x0 + r_prev.0 as u32;
                if cutoff > x0 + 6 {
                    let c = cutoff.saturating_sub(2).max(x0 + 4);
                    x1 = c;
                    right_cutoff = Some(c);
                }
            }
        }
    }

    // 2) For GTK/Qt comboboxes (`[  px  v ]`), exclude the rightmost compact dropdown arrow run
    //    in the right half when separated from the label text by >= 4px gap!
    if kind == TextControlKind::ComboBox && w >= 40 {
        let runs = find_column_runs(img, x0, y0, x1, y1, bg, 36);
        if runs.len() >= 2 {
            let r_last = runs[runs.len() - 1];
            let r_prev = runs[runs.len() - 2];
            let arrow_w = r_last.1 - r_last.0 + 1;
            let gap = r_last.0.saturating_sub(r_prev.1 + 1);
            let in_right_half = inset_x + r_last.0 as u32 >= w * 48 / 100;
            if arrow_w <= 18 && gap >= 4 && in_right_half {
                let cutoff = x0 + r_last.0 as u32;
                if cutoff > x0 + 6 {
                    let c = cutoff.saturating_sub(2).max(x0 + 4);
                    x1 = c;
                    right_cutoff = Some(c);
                }
            }
        }
    }

    // 3) For buttons/tabs with a leading icon swatch (e.g. Inkscape's `[|  [root]]` layer bar),
    //    exclude an isolated narrow leading visual bar separated by >= 6px from the text run.
    if kind == TextControlKind::ButtonOrTab && w >= 44 && h <= 42 {
        let runs = find_column_runs(img, x0, y0, x1, y1, bg, 40);
        if runs.len() >= 2 {
            let r0 = runs[0];
            let r1 = runs[1];
            let r0_w = r0.1 - r0.0 + 1;
            let gap = r1.0.saturating_sub(r0.1 + 1);
            let rest_w = runs.last().unwrap().1.saturating_sub(r1.0) + 1;
            if r0_w <= 6 && gap >= 6 && rest_w >= 12 {
                x0 += r1.0 as u32;
                skipped_leading_icon = true;
            }
        }
    }

    let mut min_ix = u32::MAX;
    let mut max_ix = 0u32;
    let mut min_iy = u32::MAX;
    let mut max_iy = 0u32;
    let mut core_min_ix = u32::MAX;
    let mut core_max_ix = 0u32;
    let mut core_min_iy = u32::MAX;
    let mut core_max_iy = 0u32;
    let mut ink_samples: Vec<(i32, u8, u8, u8)> = Vec::new();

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
                let rx = px - x;
                let ry = py - y;
                min_ix = min_ix.min(rx);
                max_ix = max_ix.max(rx);
                min_iy = min_iy.min(ry);
                max_iy = max_iy.max(ry);
                if dist >= 75 {
                    core_min_ix = core_min_ix.min(rx);
                    core_max_ix = core_max_ix.max(rx);
                    core_min_iy = core_min_iy.min(ry);
                    core_max_iy = core_max_iy.max(ry);
                }
                ink_samples.push((dist, p[0], p[1], p[2]));
            }
            px += step_x;
        }
        py += step_y;
    }

    if ink_samples.len() < 4 {
        return None;
    }

    // Average the top 15% highest-contrast glyph-stem center pixels (avoiding anti-aliased
    // fringe dilution that darkens `#eeeeec` text to `#e0e0e0`!).
    ink_samples.sort_unstable_by(|a, b| b.0.cmp(&a.0));
    let top_n = (ink_samples.len() * 15 / 100).clamp(4, 256).min(ink_samples.len());
    let (mut sr, mut sg, mut sb) = (0u64, 0u64, 0u64);
    for &(_, r, g, b) in &ink_samples[..top_n] {
        sr += r as u64;
        sg += g as u64;
        sb += b as u64;
    }
    let color = Color::rgb(
        (sr / top_n as u64) as u8,
        (sg / top_n as u64) as u8,
        (sb / top_n as u64) as u8,
    );

    let has_core = core_min_ix != u32::MAX && core_min_iy != u32::MAX;
    Some(InkMetrics {
        color,
        min_x: min_ix,
        max_x: max_ix,
        min_y: min_iy,
        height: max_iy.saturating_sub(min_iy) + 1,
        core_min_x: if has_core { core_min_ix } else { min_ix },
        core_max_x: if has_core { core_max_ix } else { max_ix },
        core_min_y: if has_core { core_min_iy } else { min_iy },
        core_max_y: if has_core { core_max_iy } else { max_iy },
        right_cutoff,
        skipped_leading_icon,
    })
}

#[allow(clippy::too_many_arguments)]
fn detect_word_clusters(
    img: &RgbaImage,
    x0: u32,
    y0: u32,
    x1: u32,
    y1: u32,
    bg: Color,
    thresh: i32,
    word_gap: usize,
) -> Vec<(u32, u32)> {
    let w = x1.saturating_sub(x0) as usize;
    if w == 0 || y1 <= y0 {
        return Vec::new();
    }
    let mut act = vec![false; w];
    for py in y0..y1 {
        for dx in 0..w {
            let p = img.get_pixel(x0 + dx as u32, py).0;
            if color_dist(Color::rgb(p[0], p[1], p[2]), bg) >= thresh {
                act[dx] = true;
            }
        }
    }
    let mut out = Vec::new();
    let mut start: Option<usize> = None;
    let mut gap = 0usize;
    for (i, &on) in act.iter().enumerate() {
        if on {
            if start.is_none() {
                start = Some(i);
            }
            gap = 0;
        } else if let Some(s) = start {
            gap += 1;
            if gap >= word_gap {
                out.push((x0 + s as u32, x0 + (i - gap) as u32));
                start = None;
                gap = 0;
            }
        }
    }
    if let Some(s) = start {
        let mut end = w - 1;
        while end > s && !act[end] {
            end -= 1;
        }
        out.push((x0 + s as u32, x0 + end as u32));
    }
    out
}

/// Scans horizontally outward from a box boundary (`dir = -1` left or `+1` right) to recover text
/// glyphs that spilled outside an AT-SPI2 cell's reported bounds (e.g. GTK3 `GtkTreeView` rows
/// whose cell x starts mid-word while the leading glyphs sit to the left before the icon gap).
#[allow(clippy::too_many_arguments)]
fn scan_horizontal_text_spill(
    img: &RgbaImage,
    edge_x: u32,
    y0: u32,
    y1: u32,
    box_h: u32,
    bg: Color,
    ink_color: Color,
    dir: i32,
    max_steps: u32,
    stop_gap: u32,
) -> u32 {
    if y1 <= y0 {
        return 0;
    }
    let ink_luma = ink_color.r as i32 + ink_color.g as i32 + ink_color.b as i32;
    let bg_luma = bg.r as i32 + bg.g as i32 + bg.b as i32;
    let ink_brighter = ink_luma >= bg_luma;

    let mut last_hit = 0u32;
    let mut gap = 0u32;
    for step in 1..=max_steps {
        let cx_i = edge_x as i32 + dir * step as i32;
        if cx_i < 0 || cx_i >= img.width() as i32 {
            break;
        }
        let cx = cx_i as u32;
        let mut col_hits = 0u32;
        let mut wrong_color = 0u32;
        for py in y0..y1 {
            let p = img.get_pixel(cx, py).0;
            let c = Color::rgb(p[0], p[1], p[2]);
            if color_dist(c, bg) >= 38 {
                let luma = p[0] as i32 + p[1] as i32 + p[2] as i32;
                let brighter = luma >= bg_luma;
                // Require matching polarity AND hue proximity to the text ink (rejects colored
                // icons like Inkscape's blue paintbrush or green export icon!)
                let sat_diff = (p[0] as i32 - p[1] as i32)
                    .abs()
                    .max((p[1] as i32 - p[2] as i32).abs())
                    .max((p[0] as i32 - p[2] as i32).abs());
                let ink_sat = (ink_color.r as i32 - ink_color.g as i32)
                    .abs()
                    .max((ink_color.g as i32 - ink_color.b as i32).abs())
                    .max((ink_color.r as i32 - ink_color.b as i32).abs());
                if brighter == ink_brighter && (sat_diff <= ink_sat + 40) {
                    col_hits += 1;
                } else {
                    wrong_color += 1;
                }
            }
        }
        // Stop immediately at vertical borders/dividers or differently-colored icons
        if wrong_color >= 3 || col_hits >= box_h.saturating_sub(2).max(16) {
            break;
        }
        if col_hits > 0 {
            last_hit = step;
            gap = 0;
        } else {
            gap += 1;
            // Require immediate continuity right at the box boundary (<=2px gap) so adjacent
            // icons separated by a tab/button margin are NEVER bridged!
            let limit = if last_hit == 0 { 2 } else { stop_gap };
            if gap >= limit {
                break;
            }
        }
    }
    last_hit
}

/// Samples the exact unquantized `(r, g, b)` mode of background pixels inside a text box so
/// text erasing blends with 0 color difference against the real screenshot chrome.
fn sample_exact_local_bg(
    img: &RgbaImage,
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    is_framed: bool,
    fallback: Color,
) -> Color {
    let inset_x = if is_framed { 3.min(w / 6) } else { 0 };
    let inset_y = if is_framed { 3.min(h / 4) } else { 0 };
    let x0 = (x + inset_x).min(img.width().saturating_sub(1));
    let y0 = (y + inset_y).min(img.height().saturating_sub(1));
    let x1 = (x + w.saturating_sub(inset_x)).min(img.width());
    let y1 = (y + h.saturating_sub(inset_y)).min(img.height());
    if x1 <= x0 || y1 <= y0 {
        return fallback;
    }

    let step_x = ((x1 - x0) / 40).max(1);
    let step_y = ((y1 - y0) / 16).max(1);
    let mut counts: HashMap<(u8, u8, u8), u32> = HashMap::new();
    let mut py = y0;
    while py < y1 {
        let mut px = x0;
        while px < x1 {
            let p = img.get_pixel(px, py).0;
            let c = Color::rgb(p[0], p[1], p[2]);
            // Bias toward pixels near the coarse background, but still vote globally if coarse was stale
            if color_dist(c, fallback) <= 40 {
                *counts.entry((p[0], p[1], p[2])).or_insert(0) += 2;
            } else {
                *counts.entry((p[0], p[1], p[2])).or_insert(0) += 1;
            }
            px += step_x;
        }
        py += step_y;
    }
    if let Some(((r, g, b), _)) = counts.into_iter().max_by_key(|&(_, v)| v) {
        Color::rgb(r, g, b)
    } else {
        fallback
    }
}

/// Erases a text ink box on `chrome` row-by-row using each row's exact unquantized local
/// background color from `orig` (preserving subtle vertical gradients & eliminating 1-4px seams).
fn erase_text_region_per_row(
    orig: &RgbaImage,
    chrome: &mut RgbaImage,
    tx: u32,
    ty: u32,
    tw: u32,
    th: u32,
    fallback_bg: Color,
) {
    let x_end = (tx + tw).min(chrome.width());
    let y_end = (ty + th).min(chrome.height());
    let sample_x0 = tx.saturating_sub(2);
    let sample_x1 = (x_end + 2).min(orig.width());
    let mut row_counts: HashMap<(u8, u8, u8), u32> = HashMap::new();

    for py in ty..y_end {
        row_counts.clear();
        let step_x = ((sample_x1.saturating_sub(sample_x0)) / 48).max(1);
        let mut sx = sample_x0;
        while sx < sample_x1 {
            let p = orig.get_pixel(sx, py).0;
            let c = Color::rgb(p[0], p[1], p[2]);
            if color_dist(c, fallback_bg) <= 18 {
                *row_counts.entry((p[0], p[1], p[2])).or_insert(0) += 1;
            }
            sx += step_x;
        }
        let row_bg = row_counts
            .iter()
            .max_by_key(|&(_, &v)| v)
            .filter(|&(_, &v)| v >= 2)
            .map(|(&(r, g, b), _)| Rgba([r, g, b, 255]))
            .unwrap_or(Rgba([fallback_bg.r, fallback_bg.g, fallback_bg.b, 255]));
        for px in tx..x_end {
            chrome.put_pixel(px, py, row_bg);
        }
    }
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

fn has_disjoint_own_text(node: &UiNode) -> bool {
    if node.children.is_empty() || node.bounds.is_empty() || node.bounds.height > 48.0 {
        return false;
    }
    // GTK3 `GtkNotebook` active tabs (`Role::Tab`, e.g. Inkscape's "Layers and Objects")
    // have their own tab-header label bounds `(2003,75,121x30)` while their child tab-page panel
    // lives completely below `(1963,110,545x1225)`. Verify every child is disjoint from `node.bounds`!
    if !matches!(node.role, Role::Tab | Role::Menu | Role::MenuItem | Role::Button) {
        return false;
    }
    let b = node.bounds;
    node.children.iter().all(|c| {
        c.bounds.is_empty()
            || c.bounds.right() <= b.x + 2.0
            || c.bounds.x >= b.right() - 2.0
            || c.bounds.bottom() <= b.y + 2.0
            || c.bounds.y >= b.bottom() - 2.0
    })
}

fn prune_empty_noise(node: &mut UiNode) {
    for child in &mut node.children {
        prune_empty_noise(child);
    }
    node.children.retain(|c| {
        !c.children.is_empty()
            || c.display_text().is_some()
            || c.is_pixel_backed()
            || c.inline_svg.is_some()
            || c.raw_attrs.get("chrome_vector").map(String::as_str) == Some("1")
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
        assert_eq!(node.raw_attrs.get("ink_min_x").map(String::as_str), Some("16.00"));
        assert_eq!(node.raw_attrs.get("tabular_nums").map(String::as_str), Some("1"));
        assert_eq!(node.style.text_align, TextAlign::Left);
        // Verify minus and plus steppers are either preserved in __chrome__ OR upgraded to lossless vector nodes!
        let has_vec_minus = merged.children.iter().any(|c| c.id.starts_with("cv-minus-"));
        let has_vec_plus = merged.children.iter().any(|c| c.id.starts_with("cv-plus-"));
        let chrome_bytes = assets.get(CHROME_ASSET_ID).expect("__chrome__ asset missing");
        let chrome_img = image::load_from_memory(chrome_bytes).unwrap().to_rgba8();
        assert!(has_vec_minus || chrome_img.get_pixel(83, 15).0[0] > 180, "minus stepper must be vectorized or preserved");
        assert!(has_vec_plus || chrome_img.get_pixel(103, 15).0[0] > 180, "plus stepper must be vectorized or preserved");
        assert!(chrome_img.get_pixel(25, 15).0[0] < 80, "text ink should be erased");
    }

    #[test]
    fn combobox_preserves_border_and_dropdown_arrow_and_overrides_backdrop_fg() {
        let mut img = RgbaImage::from_pixel(64, 34, Rgba([45, 45, 45, 255]));
        // 1px dark outer border
        for x in 0..64 {
            img.put_pixel(x, 0, Rgba([22, 22, 22, 255]));
            img.put_pixel(x, 33, Rgba([22, 22, 22, 255]));
        }
        // Bright "px" text ink at x=13..26, y=12..22 (#eeeeec)
        for y in 12..22 {
            for x in 13..26 {
                img.put_pixel(x, y, Rgba([238, 238, 236, 255]));
            }
        }
        // Dropdown chevron `v` at x=40..50, y=14..20
        for x in 40..50 {
            img.put_pixel(x, 16, Rgba([238, 238, 236, 255]));
        }

        let mut root = UiNode::new("root", Role::Window, Rect::new(0.0, 0.0, 64.0, 34.0));
        let mut combo = UiNode::new("cb-1", Role::Input, Rect::new(0.0, 0.0, 64.0, 34.0));
        combo.text = Some("px".into());
        // Simulate stale GTK3 `:backdrop` fg_color reported by AT-SPI2 after focus loss
        combo.style.fg_color = Some(Color::rgb(145, 145, 144));
        combo.style.provenance = StyleProvenance::NativeAccessibility;
        combo.raw_attrs.insert("archura_combobox".into(), "1".into());
        root.children.push(combo);

        let (merged, assets, _, _, _) = merge_tree_with_pixels(Some(root), Some(&img), 1.0, "inkscape");
        let node = &merged.children[0];
        assert_eq!(node.raw_attrs.get("ink_min_x").map(String::as_str), Some("13.00"));
        assert_eq!(node.style.fg_color, Some(Color::rgb(238, 238, 236)), "stale :backdrop fg must be replaced by real screen ink");

        let chrome_img = image::load_from_memory(assets.get(CHROME_ASSET_ID).unwrap()).unwrap().to_rgba8();
        assert_eq!(chrome_img.get_pixel(20, 0).0[0], 22, "top border must remain intact");
        assert!(chrome_img.get_pixel(45, 16).0[0] > 200, "dropdown arrow must remain intact");
        assert!(chrome_img.get_pixel(18, 16).0[0] < 60, "text ink should be erased");
    }

    #[test]
    fn treeview_cell_recovers_left_spilled_text_without_erasing_adjacent_icon() {
        let mut img = RgbaImage::from_pixel(140, 24, Rgba([45, 45, 45, 255]));
        // Folder icon at x=12..26 (separated by 6px gap 27..32 from text)
        for y in 4..20 {
            for x in 12..26 {
                img.put_pixel(x, y, Rgba([180, 180, 180, 255]));
            }
        }
        // Text "dom-layers" spans x=33..105, while GTK3 AT-SPI2 reports cell starting at x=47 (mid-word!)
        for y in 6..18 {
            for x in 33..105 {
                img.put_pixel(x, y, Rgba([238, 238, 236, 255]));
            }
        }

        let mut root = UiNode::new("root", Role::Window, Rect::new(0.0, 0.0, 140.0, 24.0));
        let mut cell = UiNode::new("cell-1", Role::TableCell, Rect::new(47.0, 0.0, 90.0, 24.0));
        cell.text = Some("dom-layers".into());
        cell.style.provenance = StyleProvenance::NativeAccessibility;
        root.children.push(cell);

        let (merged, assets, _, _, _) = merge_tree_with_pixels(Some(root), Some(&img), 1.0, "inkscape");
        let node = &merged.children[0];
        assert!((node.bounds.x - 33.0).abs() < 0.5, "expected bounds.x shifted left to 33.0, got {}", node.bounds.x);

        let chrome_img = image::load_from_memory(assets.get(CHROME_ASSET_ID).unwrap()).unwrap().to_rgba8();
        assert!(chrome_img.get_pixel(18, 12).0[0] > 150, "folder icon across 6px gap must remain untouched");
        assert!(chrome_img.get_pixel(36, 12).0[0] < 60, "spilled leading glyphs ('do') must be cleanly erased");
        assert!(chrome_img.get_pixel(60, 12).0[0] < 60, "in-bounds glyphs must be cleanly erased");
    }
}
