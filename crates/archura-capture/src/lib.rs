pub mod compositor;
pub mod fonts;
pub mod hybrid;
pub mod pixels;
pub mod providers;
pub mod setup;

use anyhow::Result;
use archura_core::{
    ArchuraDoc, CaptureManifest, CaptureMode, ContentSource, DomSource, FORMAT_VERSION, Rect, Role,
    UiNode,
};
use chrono::{Local, Utc};
use image::RgbaImage;
use std::path::PathBuf;

pub use compositor::WindowTarget;
pub use fonts::{SystemFonts, default_font_for_app, system_fonts};
pub use setup::{DoctorReport, SetupReport};

#[derive(Debug, Clone)]
pub struct CaptureRequest {
    pub mode: CaptureMode,
    /// Optional window query (title/app class substring) for `CaptureMode::WindowPick`.
    pub window_query: Option<String>,
    /// Screen-space rectangle for `CaptureMode::Region`.
    pub region: Option<Rect>,
    /// Optional pre-captured desktop pixels (reused directly from an overlay!).
    pub pre_captured_desktop: Option<RgbaImage>,
    /// Optional pre-captured exact window/region pixels passed in by Spectacle (avoids recursive capture!).
    pub pre_captured_pixels: Option<RgbaImage>,
}

impl Default for CaptureRequest {
    fn default() -> Self {
        Self {
            mode: CaptureMode::ActiveWindow,
            window_query: None,
            region: None,
            pre_captured_desktop: None,
            pre_captured_pixels: None,
        }
    }
}

/// Returns default `.archura` path (`~/Pictures/Archura/archura-YYYYMMDD-HHMMSS.archura`).
pub fn default_capture_path() -> PathBuf {
    let base = dirs::picture_dir()
        .or_else(dirs::home_dir)
        .unwrap_or_else(|| PathBuf::from("."));
    let ts = Local::now().format("%Y%m%d-%H%M%S");
    base.join("Archura").join(format!("archura-{ts}.archura"))
}

/// Runs the full 6-tier DOM-first capture pipeline:
/// 1. Resolves target window (or hit-tests stacking order under dragged region).
/// 2. Captures exact pixels for 100% faithful preview & PNG export.
/// 3. Cascades through all DOM providers (Browser Bridge -> CDP -> BiDi -> Terminal -> AT-SPI2/AX/UIA).
/// 4. Enriches AT-SPI trees with pixel colors/icons or preserves true Web/Terminal DOM verbatim.
pub fn capture_document(req: &CaptureRequest) -> Result<ArchuraDoc> {
    match req.mode {
        CaptureMode::FullScreen => capture_fullscreen(
            req.pre_captured_pixels
                .as_ref()
                .or(req.pre_captured_desktop.as_ref()),
        ),
        CaptureMode::Region => {
            let region = match req.region {
                Some(r) if !r.is_empty() => r,
                _ => pixels::select_region_cli()?,
            };
            capture_region(
                region,
                req.pre_captured_desktop.as_ref(),
                req.pre_captured_pixels.as_ref(),
            )
        }
        CaptureMode::WindowPick => {
            let target = req
                .window_query
                .as_deref()
                .and_then(compositor::find_window_by_query)
                .or_else(compositor::query_active_window);
            capture_target_window(
                target,
                CaptureMode::WindowPick,
                None,
                req.pre_captured_pixels.clone(),
            )
        }
        CaptureMode::ActiveWindow => {
            let target = compositor::query_active_window();
            capture_target_window(
                target,
                CaptureMode::ActiveWindow,
                None,
                req.pre_captured_pixels.clone(),
            )
        }
    }
}

fn capture_fullscreen(pre_desktop: Option<&RgbaImage>) -> Result<ArchuraDoc> {
    let img = match pre_desktop {
        Some(d) => d.clone(),
        None => pixels::capture_fullscreen_pixels()?,
    };
    let w = img.width() as f32;
    let h = img.height() as f32;

    let mut root = UiNode::new("root", Role::Window, Rect::new(0.0, 0.0, w, h));
    root.name = Some("Full Screen".into());

    let png = pixels::encode_png_fast(&img)?;
    let mut doc = ArchuraDoc::new(
        CaptureManifest {
            format_version: FORMAT_VERSION.into(),
            captured_at: Utc::now(),
            os: std::env::consts::OS.into(),
            backend: "pixels".into(),
            dom_source: DomSource::PixelsOnly,
            app_name: "Desktop".into(),
            window_title: "Full Screen".into(),
            original_width: w,
            original_height: h,
            scale_factor: 1.0,
            capture_mode: CaptureMode::FullScreen,
            crop_rect: None,
            notes: vec![],
        },
        root,
    );
    doc.root.source = ContentSource::PixelFallback {
        asset_id: archura_core::PREVIEW_ASSET_ID.into(),
    };
    doc.set_preview(png);
    Ok(doc)
}

fn capture_region(
    region: Rect,
    pre_desktop: Option<&RgbaImage>,
    pre_cropped: Option<&RgbaImage>,
) -> Result<ArchuraDoc> {
    let region_img = if let Some(cropped) = pre_cropped {
        cropped.clone()
    } else {
        let desktop = match pre_desktop {
            Some(d) => d.clone(),
            None => pixels::capture_fullscreen_pixels()?,
        };
        pixels::crop_image_rect(&desktop, region, 1.0)
    };
    let target = compositor::window_at_region(region);

    let crop_in_window = target.as_ref().map(|win| {
        let wr = win.effective_rect();
        Rect::new(
            (region.x - wr.x).max(0.0),
            (region.y - wr.y).max(0.0),
            region.width.min(wr.width.max(1.0)),
            region.height.min(wr.height.max(1.0)),
        )
    });

    capture_target_window(
        target,
        CaptureMode::Region,
        crop_in_window,
        Some(region_img),
    )
}

fn capture_target_window(
    target: Option<WindowTarget>,
    mode: CaptureMode,
    crop_in_window: Option<Rect>,
    pre_cropped_pixels: Option<RgbaImage>,
) -> Result<ArchuraDoc> {
    let mut notes = Vec::new();

    // Capture exact window pixels (or reuse region-cropped pixels)
    let window_pixels = if let Some(cropped) = pre_cropped_pixels {
        Some(cropped)
    } else if let Some(ref win) = target {
        pixels::capture_window_pixels(win)
            .or_else(|_| pixels::capture_active_window_pixels())
            .ok()
    } else {
        pixels::capture_active_window_pixels().ok()
    };

    // Run 6-tier DOM extractor cascade against the resolved window
    let dom_hit = target.as_ref().and_then(|win| {
        for provider in providers::default_providers() {
            if !provider.can_handle(win) {
                continue;
            }
            match provider.capture(win, crop_in_window) {
                Ok(Some(res)) => {
                    tracing::info!(
                        "captured DOM via provider `{}` for `{}`",
                        provider.name(),
                        win.app_class
                    );
                    return Some((provider.name().to_string(), res));
                }
                Ok(None) => continue,
                Err(err) => {
                    tracing::debug!("provider `{}` failed: {err}", provider.name());
                }
            }
        }
        None
    });

    let app_name = target
        .as_ref()
        .map(|w| w.app_class.clone())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Capture".into());
    let window_title = target
        .as_ref()
        .map(|w| w.title.clone())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| app_name.clone());

    if let Some((provider_name, mut res)) = dom_hit {
        notes.extend(std::mem::take(&mut res.notes));

        // If Tier 2B (AT-SPI2/AX/UIA), enrich tree with pixel colors, icons, and __chrome__
        if res.needs_pixel_enrichment {
            let (mut merged_root, mut merged_assets, merge_notes, mut w, mut h) =
                hybrid::merge_tree_with_pixels(
                    Some(res.root),
                    window_pixels.as_ref(),
                    res.scale_factor,
                    &app_name,
                );
            notes.extend(merge_notes);

            // If Region mode on AT-SPI window, crop tree coordinates cleanly to the dragged rect
            if let Some(crop) = crop_in_window {
                let mut temp_doc = ArchuraDoc::new(
                    CaptureManifest {
                        format_version: FORMAT_VERSION.into(),
                        captured_at: Utc::now(),
                        os: std::env::consts::OS.into(),
                        backend: provider_name.clone(),
                        dom_source: res.dom_source.clone(),
                        app_name: app_name.clone(),
                        window_title: window_title.clone(),
                        original_width: w,
                        original_height: h,
                        scale_factor: res.scale_factor,
                        capture_mode: mode,
                        crop_rect: Some(crop),
                        notes: vec![],
                    },
                    merged_root,
                );
                temp_doc.crop_tree_to_rect(crop);
                merged_root = temp_doc.root;
                w = crop.width;
                h = crop.height;
            }

            if let Some(ref img) = window_pixels
                && let Ok(png) = pixels::encode_png_fast(img)
            {
                merged_assets.insert(archura_core::PREVIEW_ASSET_ID.to_string(), png);
            }

            let mut doc = ArchuraDoc::new(
                CaptureManifest {
                    format_version: FORMAT_VERSION.into(),
                    captured_at: Utc::now(),
                    os: std::env::consts::OS.into(),
                    backend: provider_name,
                    dom_source: res.dom_source,
                    app_name,
                    window_title,
                    original_width: w.max(1.0),
                    original_height: h.max(1.0),
                    scale_factor: res.scale_factor.max(1.0),
                    capture_mode: mode,
                    crop_rect: crop_in_window,
                    notes,
                },
                merged_root,
            );
            doc.assets = merged_assets;
            return Ok(doc);
        }

        // Tier 1 (Browser Bridge / CDP / BiDi) or Tier 2A (Terminal): exact computed DOM + HTML!
        // If a browser region drag overlapped browser chrome (e.g. vertical tab sidebar or top
        // address bar), extract it losslessly via AT-SPI2 (real editable vector text + cleaned
        // chrome) when available, falling back cleanly to exact lossless PNG chrome strips.
        if let Some(ref img) = window_pixels {
            composite_browser_chrome_strips(
                &mut res,
                img,
                target.as_ref(),
                crop_in_window,
                &app_name,
            );
            if let Ok(png) = pixels::encode_png_fast(img) {
                res.assets
                    .insert(archura_core::PREVIEW_ASSET_ID.to_string(), png);
            }
        }

        let mut doc = ArchuraDoc::new(
            CaptureManifest {
                format_version: FORMAT_VERSION.into(),
                captured_at: Utc::now(),
                os: std::env::consts::OS.into(),
                backend: provider_name,
                dom_source: res.dom_source,
                app_name,
                window_title,
                original_width: res.width.max(1.0),
                original_height: res.height.max(1.0),
                scale_factor: res.scale_factor.max(1.0),
                capture_mode: mode,
                crop_rect: crop_in_window,
                notes,
            },
            res.root,
        );
        doc.dom_html = res.dom_html;
        doc.font_face_css = res.font_face_css;
        doc.assets = res.assets;
        return Ok(doc);
    }

    // Tier 3: Honest pixel fallback (zero fake OCR!)
    if let Some(ref win) = target
        && win.is_browser()
        && providers::browser_bridge::list_connected_bridges().is_empty()
    {
        notes.push(
            "Browser DOM Bridge is not connected yet — run `archura setup` and load the unpacked extension once to capture live browser DOMs.".into(),
        );
    }
    let (root, assets, merge_notes, w, h) =
        hybrid::merge_tree_with_pixels(None, window_pixels.as_ref(), 1.0, &app_name);
    notes.extend(merge_notes);

    let mut doc = ArchuraDoc::new(
        CaptureManifest {
            format_version: FORMAT_VERSION.into(),
            captured_at: Utc::now(),
            os: std::env::consts::OS.into(),
            backend: "pixels".into(),
            dom_source: DomSource::PixelsOnly,
            app_name,
            window_title,
            original_width: w.max(1.0),
            original_height: h.max(1.0),
            scale_factor: 1.0,
            capture_mode: mode,
            crop_rect: crop_in_window,
            notes,
        },
        root,
    );
    doc.assets = assets;
    Ok(doc)
}

/// When a dragged browser region overlaps native browser chrome (e.g. Helium's vertical tab
/// sidebar on the left or address bar on top), first attempts lossless AT-SPI2 vector extraction
/// of the native Chromium Views chrome (real editable tab titles & URL text via hybrid merge),
/// falling back cleanly to exact lossless PNG chrome strips if AT-SPI2 isn't enabled on the browser.
fn composite_browser_chrome_strips(
    res: &mut providers::DomCaptureResult,
    img: &RgbaImage,
    target: Option<&WindowTarget>,
    crop_in_window: Option<Rect>,
    app_name: &str,
) {
    let pad_l: f32 = res
        .root
        .raw_attrs
        .get("chrome_pad_left")
        .and_then(|s| s.parse().ok())
        .unwrap_or(0.0);
    let pad_t: f32 = res
        .root
        .raw_attrs
        .get("chrome_pad_top")
        .and_then(|s| s.parse().ok())
        .unwrap_or(0.0);
    if pad_l <= 0.5 && pad_t <= 0.5 {
        return;
    }

    let img_w = img.width() as f32;
    let img_h = img.height() as f32;
    if img_w < 2.0 || img_h < 2.0 || res.width < 2.0 || res.height < 2.0 {
        return;
    }
    let sx = img_w / res.width;
    let sy = img_h / res.height;

    // Query AT-SPI2 browser chrome (skipping DocumentWeb) once if target is a browser
    #[cfg(target_os = "linux")]
    let a11y_chrome_root: Option<(archura_core::UiNode, Rect)> = target
        .filter(|t| t.is_browser())
        .and_then(|t| {
            let win_r = t.effective_rect();
            let crop_off = crop_in_window.unwrap_or(Rect::new(0.0, 0.0, win_r.width, win_r.height));
            let origin = Rect::new(win_r.x + crop_off.x, win_r.y + crop_off.y, img_w, img_h);
            providers::native_a11y::linux_atspi::capture_browser_chrome_atspi(t)
                .ok()
                .flatten()
                .map(|r| (r.root, origin))
        });
    #[cfg(not(target_os = "linux"))]
    let a11y_chrome_root: Option<(archura_core::UiNode, Rect)> = {
        let _ = (target, crop_in_window, app_name);
        None
    };

    let mut chrome_html = String::new();

    if pad_l > 0.5 {
        let strip_w_px = (pad_l * sx).round().clamp(1.0, img_w);
        let strip_img = pixels::crop_image_rect(img, Rect::new(0.0, 0.0, strip_w_px, img_h), 1.0);
        append_chrome_strip(
            res,
            &strip_img,
            "browser-chrome-left",
            Rect::new(0.0, 0.0, pad_l, res.height),
            sx,
            sy,
            a11y_chrome_root.as_ref(),
            app_name,
            &mut chrome_html,
        );
    }

    if pad_t > 0.5 {
        let strip_h_px = (pad_t * sy).round().clamp(1.0, img_h);
        let strip_img = pixels::crop_image_rect(img, Rect::new(0.0, 0.0, img_w, strip_h_px), 1.0);
        append_chrome_strip(
            res,
            &strip_img,
            "browser-chrome-top",
            Rect::new(0.0, 0.0, res.width, pad_t),
            sx,
            sy,
            a11y_chrome_root.as_ref(),
            app_name,
            &mut chrome_html,
        );
    }

    if !chrome_html.is_empty()
        && let Some(ref mut html) = res.dom_html
    {
        *html = html.replace("<!--__ARCHURA_CHROME_STRIPS__-->", &chrome_html);
    }
}

#[allow(clippy::too_many_arguments)]
fn append_chrome_strip(
    res: &mut providers::DomCaptureResult,
    strip_img: &RgbaImage,
    aid: &str,
    strip_rect_css: Rect,
    sx: f32,
    sy: f32,
    a11y_chrome: Option<&(archura_core::UiNode, Rect)>,
    app_name: &str,
    chrome_html: &mut String,
) {
    use base64::Engine as _;

    // Try lossless vector extraction for this chrome strip via AT-SPI2 + hybrid text/chrome split!
    if let Some((a11y_root, crop_origin_screen)) = a11y_chrome {
        let mut strip_tree = archura_core::UiNode::new(
            format!("{aid}-root"),
            archura_core::Role::Panel,
            Rect::new(0.0, 0.0, strip_img.width() as f32, strip_img.height() as f32),
        );
        collect_a11y_chrome_leaves(
            a11y_root,
            crop_origin_screen.x,
            crop_origin_screen.y,
            strip_img.width() as f32,
            strip_img.height() as f32,
            &mut strip_tree.children,
        );
        if !strip_tree.children.is_empty() {
            let (mut merged_root, mut merged_assets, _, _, _) =
                hybrid::merge_tree_with_pixels(Some(strip_tree), Some(strip_img), 1.0, app_name);
            // Emit cleaned chrome background (text interiors erased cleanly!) + real vector <text> nodes!
            if let Some(clean_chrome_png) = merged_assets.remove(archura_core::CHROME_ASSET_ID) {
                let b64 = base64::engine::general_purpose::STANDARD.encode(&clean_chrome_png);
                let bg_aid = format!("{aid}-bg");
                res.assets.insert(bg_aid.clone(), clean_chrome_png);
                let mut bg_node = archura_core::UiNode::new(
                    bg_aid.clone(),
                    archura_core::Role::Image,
                    strip_rect_css,
                );
                bg_node.source = archura_core::ContentSource::HybridImage { asset_id: bg_aid };
                bg_node.raw_attrs.insert("object_fit".into(), "fill".into());
                res.root.children.push(bg_node);

                chrome_html.push_str(&format!(
                    "<div style=\"position:absolute;left:{:.1}px;top:{:.1}px;width:{:.1}px;height:{:.1}px;overflow:hidden;z-index:2147483647;pointer-events:none;\"><img src=\"data:image/png;base64,{b64}\" style=\"position:absolute;inset:0;width:100%;height:100%;display:block;\"/>",
                    strip_rect_css.x, strip_rect_css.y, strip_rect_css.width, strip_rect_css.height
                ));

                // Scale & emit all lossless vector text nodes from the AT-SPI2 browser chrome!
                for mut leaf in std::mem::take(&mut merged_root.children) {
                    if leaf.is_pixel_backed() {
                        continue;
                    }
                    let Some(txt) = leaf.display_text().map(str::to_string) else {
                        continue;
                    };
                    // Snap left edge to exact first ink pixel measured on the real screenshot!
                    if let Some(ix) = leaf
                        .raw_attrs
                        .get("ink_min_x")
                        .and_then(|s| s.parse::<f32>().ok())
                        && ix > 0.0
                        && ix < leaf.bounds.width * 0.5
                    {
                        leaf.bounds.x += ix;
                        leaf.bounds.width -= ix;
                    }
                    leaf.bounds.x = strip_rect_css.x + leaf.bounds.x / sx;
                    leaf.bounds.y = strip_rect_css.y + leaf.bounds.y / sy;
                    leaf.bounds.width /= sx;
                    leaf.bounds.height /= sy;
                    leaf.style.font_size /= sy.max(1.0);
                    leaf.style.bg_color = None;
                    leaf.style.border_color = None;
                    leaf.style.border_width = 0.0;
                    // For Role::Input in SVG, svg.rs adds +6px padding; prevent double-offset by using Role::Text
                    if matches!(leaf.role, archura_core::Role::Input | archura_core::Role::Button) {
                        leaf.role = archura_core::Role::Text;
                    }
                    // Clip long tab/URL titles strictly to their chrome box in SVG so they never spill onto the webpage!
                    leaf.raw_attrs.insert(
                        "clip_bounds".into(),
                        format!(
                            "{:.1},{:.1},{:.1},{:.1}",
                            leaf.bounds.x, leaf.bounds.y, leaf.bounds.width, leaf.bounds.height
                        ),
                    );
                    let fg = leaf
                        .style
                        .fg_color
                        .unwrap_or(archura_core::Color::rgb(232, 234, 242))
                        .to_css();
                    let fam = leaf
                        .style
                        .font_family
                        .as_deref()
                        .unwrap_or("Noto Sans, sans-serif");
                    let esc_txt = txt
                        .replace('&', "&amp;")
                        .replace('<', "&lt;")
                        .replace('>', "&gt;");
                    chrome_html.push_str(&format!(
                        "<span style=\"position:absolute;left:{:.1}px;top:{:.1}px;width:{:.1}px;height:{:.1}px;color:{fg};font-family:{fam};font-size:{:.1}px;font-weight:{};line-height:{:.1}px;white-space:nowrap;overflow:hidden;\">{esc_txt}</span>",
                        leaf.bounds.x - strip_rect_css.x,
                        leaf.bounds.y - strip_rect_css.y,
                        leaf.bounds.width,
                        leaf.bounds.height,
                        leaf.style.font_size,
                        leaf.style.font_weight,
                        leaf.bounds.height
                    ));
                    res.root.children.push(leaf);
                }
                chrome_html.push_str("</div>");
                return;
            }
        }
    }

    // Lossless PNG chrome strip fallback when browser wasn't launched with --force-renderer-accessibility
    if let Ok(png) = pixels::encode_png_fast(strip_img) {
        let b64 = base64::engine::general_purpose::STANDARD.encode(&png);
        res.assets.insert(aid.to_string(), png);
        let mut node = archura_core::UiNode::new(
            aid.to_string(),
            archura_core::Role::Image,
            strip_rect_css,
        );
        node.source = archura_core::ContentSource::HybridImage {
            asset_id: aid.to_string(),
        };
        node.raw_attrs.insert("object_fit".into(), "fill".into());
        res.root.children.push(node);
        chrome_html.push_str(&format!(
            "<img src=\"data:image/png;base64,{b64}\" style=\"position:absolute;left:{:.1}px;top:{:.1}px;width:{:.1}px;height:{:.1}px;display:block;z-index:2147483647;pointer-events:none;\"/>",
            strip_rect_css.x, strip_rect_css.y, strip_rect_css.width, strip_rect_css.height
        ));
    }
}

fn collect_a11y_chrome_leaves(
    node: &archura_core::UiNode,
    origin_x: f32,
    origin_y: f32,
    strip_w: f32,
    strip_h: f32,
    out: &mut Vec<archura_core::UiNode>,
) {
    let b = node.bounds;
    let rel_x = b.x - origin_x;
    let rel_y = b.y - origin_y;
    let intersects = !b.is_empty()
        && rel_x + b.width > 1.0
        && rel_x < strip_w - 1.0
        && rel_y + b.height > 1.0
        && rel_y < strip_h - 1.0;

    if intersects
        && matches!(
            node.role,
            archura_core::Role::Tab
                | archura_core::Role::Input
                | archura_core::Role::Button
                | archura_core::Role::Text
                | archura_core::Role::MenuItem
        )
        && node.display_text().is_some()
        && b.height <= 48.0
    {
        // Skip icon-only pinned tabs (e.g. Helium 44x30 pinned grid) and icon-only toolbar buttons!
        if matches!(node.role, archura_core::Role::Tab | archura_core::Role::Button)
            && (b.width < 80.0 || b.width / b.height.max(1.0) < 2.2)
        {
            return;
        }
        // For address bar entries, only emit if we have real typed/URL text (not just the placeholder label)
        if node.role == archura_core::Role::Input && node.text.is_none() {
            return;
        }
        let mut x1 = rel_x;
        let mut x2 = rel_x + b.width;
        // For browser tabs & sidebar text buttons (e.g. "+ New Tab"), preserve the left ~28px
        // icon/favicon untouched and stop before any visible right-side Close button!
        if matches!(node.role, archura_core::Role::Tab | archura_core::Role::Button)
            && b.width >= 80.0
        {
            x1 += 28.0;
            let mut right_limit = x2 - 6.0;
            for ch in &node.children {
                if ch.role == archura_core::Role::Button
                    && !ch.bounds.is_empty()
                    && ch.bounds.width > 4.0
                {
                    let ch_left = ch.bounds.x - origin_x;
                    if ch_left > x1 + 12.0 && ch_left < right_limit {
                        right_limit = ch_left - 4.0;
                    }
                }
            }
            x2 = right_limit;
        }
        let cx1 = x1.max(0.0);
        let cy1 = rel_y.max(0.0);
        let cx2 = x2.min(strip_w);
        let cy2 = (rel_y + b.height).min(strip_h);
        if cx2 - cx1 > 6.0 && cy2 - cy1 > 6.0 {
            let mut leaf = node.clone();
            leaf.children.clear();
            // Strip Chromium AT-SPI2 accessibility status suffixes (" - Memory usage - 157 MB",
            // " - Audio playing", " - Audio muted", " - Pinned") that aren't displayed on screen!
            if node.role == archura_core::Role::Tab
                && let Some(ref nm) = leaf.name
            {
                let cleaned = clean_chromium_tab_title(nm);
                leaf.name = Some(cleaned);
            }
            leaf.bounds = Rect::new(cx1, cy1, cx2 - cx1, cy2 - cy1);
            // Clear Chromium Views AT-SPI2's bogus hardcoded #000000/#ffffff defaults so
            // hybrid::merge_tree_with_pixels samples the REAL foreground & background screen colors!
            leaf.style.fg_color = None;
            leaf.style.bg_color = None;
            leaf.style.border_color = None;
            leaf.style.border_width = 0.0;
            leaf.style.provenance = archura_core::StyleProvenance::Unresolved;
            leaf.style.text_align = archura_core::TextAlign::Left;
            if matches!(node.role, archura_core::Role::Tab | archura_core::Role::Button) {
                leaf.style.font_size = 13.0;
                leaf.raw_attrs.insert("erase_full_text_span".into(), "1".into());
            } else if node.role == archura_core::Role::Input {
                leaf.style.font_size = 13.5;
                // Keep URL bar inset 4px from left/right pill edges so measure_text_ink detects
                // centered URL text cleanly (e.g. Helium's centered omnibox)!
                if leaf.bounds.width > 40.0 {
                    leaf.bounds.x += 4.0;
                    leaf.bounds.width -= 8.0;
                }
            }
            out.push(leaf);
        }
        return;
    }

    for c in &node.children {
        collect_a11y_chrome_leaves(c, origin_x, origin_y, strip_w, strip_h, out);
    }
}

fn clean_chromium_tab_title(raw: &str) -> String {
    let mut s = raw.trim();
    loop {
        let prev = s;
        if let Some(idx) = s.rfind(" - Memory usage") {
            s = s[..idx].trim_end();
        }
        for suffix in [
            " - Audio playing",
            " - Audio muted",
            " - Pinned",
            " - High memory usage",
        ] {
            if let Some(stripped) = s.strip_suffix(suffix) {
                s = stripped.trim_end();
            }
        }
        if s == prev {
            break;
        }
    }
    s.to_string()
}

pub fn list_windows() -> Vec<WindowTarget> {
    compositor::query_window_stack()
}

pub fn doctor() -> DoctorReport {
    setup::run_doctor()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn composites_browser_chrome_strips_into_svg_tree_and_html() {
        let mut root = archura_core::UiNode::new(
            "root",
            archura_core::Role::Window,
            Rect::new(0.0, 0.0, 867.0, 650.0),
        );
        root.raw_attrs.insert("chrome_pad_left".into(), "185.00".into());

        let mut res = providers::DomCaptureResult {
            dom_source: DomSource::BrowserBridge {
                browser: "helium".into(),
                url: None,
            },
            root,
            dom_html: Some(
                "<div class=\"archura-clip\"><!--__ARCHURA_CHROME_STRIPS__--><div class=\"archura-viewport\"></div></div>".into(),
            ),
            font_face_css: None,
            assets: std::collections::BTreeMap::new(),
            width: 867.0,
            height: 650.0,
            scale_factor: 1.0,
            notes: vec![],
            needs_pixel_enrichment: false,
        };

        let img = image::RgbaImage::from_pixel(867, 650, image::Rgba([30, 31, 36, 255]));
        composite_browser_chrome_strips(&mut res, &img, None, None, "helium");

        assert!(res.assets.contains_key("browser-chrome-left"));
        assert!(res.root.children.iter().any(|n| {
            n.id == "browser-chrome-left"
                && (n.bounds.width - 185.0).abs() < 0.1
                && (n.bounds.height - 650.0).abs() < 0.1
        }));
        let html = res.dom_html.as_deref().unwrap();
        assert!(!html.contains("<!--__ARCHURA_CHROME_STRIPS__-->"));
        assert!(html.contains("data:image/png;base64,"));
        assert!(html.contains("width:185.0px"));

        assert_eq!(clean_chromium_tab_title("New Tab - Memory usage - 157 MB"), "New Tab");
        assert_eq!(clean_chromium_tab_title("CAUGHT YOU. - YouTube - Pinned - Audio playing"), "CAUGHT YOU. - YouTube");
    }
}
