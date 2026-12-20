pub mod chrome_vector;
pub mod compositor;
pub mod fonts;
pub mod hybrid;
pub mod native_vector;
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
            let full_browser_crop = target
                .as_ref()
                .filter(|t| t.is_browser())
                .map(|t| {
                    let wr = t.effective_rect();
                    Rect::new(0.0, 0.0, wr.width.max(1.0), wr.height.max(1.0))
                });
            capture_target_window(
                target,
                CaptureMode::WindowPick,
                full_browser_crop,
                req.pre_captured_pixels.clone(),
            )
        }
        CaptureMode::ActiveWindow => {
            let target = compositor::query_active_window();
            let full_browser_crop = target
                .as_ref()
                .filter(|t| t.is_browser())
                .map(|t| {
                    let wr = t.effective_rect();
                    Rect::new(0.0, 0.0, wr.width.max(1.0), wr.height.max(1.0))
                });
            capture_target_window(
                target,
                CaptureMode::ActiveWindow,
                full_browser_crop,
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

    let visible_wins = compositor::visible_windows_in_region(region);

    // Fast path: region lies strictly inside ONE single window's client area (no other visible
    // windows, no KDE titlebars/borders/panel/wallpaper exposed).
    if visible_wins.len() == 1 {
        let win = &visible_wins[0];
        let wr = win.effective_rect();
        let fully_inside_client = region.x >= wr.x - 1.0
            && region.y >= wr.y - 1.0
            && region.right() <= wr.right() + 1.0
            && region.bottom() <= wr.bottom() + 1.0;
        if fully_inside_client {
            let x1 = (region.x - wr.x).max(0.0);
            let y1 = (region.y - wr.y).max(0.0);
            let x2 = (region.right() - wr.x).min(wr.width.max(1.0));
            let y2 = (region.bottom() - wr.y).min(wr.height.max(1.0));
            let crop_in_window = if x2 - x1 > 0.5 && y2 - y1 > 0.5 {
                Some(Rect::new(x1, y1, x2 - x1, y2 - y1))
            } else {
                None
            };
            return capture_target_window(
                Some(win.clone()),
                CaptureMode::Region,
                crop_in_window,
                Some(region_img),
            );
        }
    }

    // Multi-window / desktop / KDE-decorated region: compose the FULL `region.width × region.height`
    // scene bottom-to-top with exact desktop/panel/titlebar pixels + every visible window's DOM!
    capture_composite_region(region, region_img, &visible_wins)
}

/// Composites a multi-window (or decorated / full-screen) region into a single exact-size
/// `ArchuraDoc` preserving:
/// - Exact wallpaper, KDE top/bottom panels, Breeze titlebars, borders, and drop shadows
/// - Every visible window in bottom-to-top compositor `z_index` order
/// - Full DOM extraction (Browser Bridge / CDP / BiDi / Terminal / AT-SPI2) per window,
///   strictly clipped to each window's client rect (leaving KDE decorations pixel-exact!).
fn capture_composite_region(
    region: Rect,
    region_img: RgbaImage,
    visible_wins: &[WindowTarget],
) -> Result<ArchuraDoc> {
    use base64::Engine as _;

    let rw = region.width.max(1.0);
    let rh = region.height.max(1.0);
    let img_w = region_img.width() as f32;
    let img_h = region_img.height() as f32;
    let sx = if rw > 1.0 { img_w / rw } else { 1.0 };
    let sy = if rh > 1.0 { img_h / rh } else { 1.0 };

    let mut root = UiNode::new("root", Role::Window, Rect::new(0.0, 0.0, rw, rh));
    root.name = Some(format!("Composite ({} windows)", visible_wins.len()));
    root.style.bg_color = Some(archura_core::Color::rgb(20, 21, 27));

    let mut assets = std::collections::BTreeMap::new();
    let mut notes = Vec::new();
    let mut combined_font_css = String::new();
    let mut html_layers = String::new();
    let mut dom_window_count = 0usize;
    let mut single_dom_source: Option<DomSource> = None;

    // Layer 0: exact lossless desktop + panels + shadows + decorations background
    let preview_png = pixels::encode_png_fast(&region_img)?;
    let preview_b64 = base64::engine::general_purpose::STANDARD.encode(&preview_png);
    assets.insert(archura_core::PREVIEW_ASSET_ID.to_string(), preview_png);
    let mut bg_node = UiNode::new("desktop-bg", Role::Image, Rect::new(0.0, 0.0, rw, rh));
    bg_node.source = ContentSource::HybridImage {
        asset_id: archura_core::PREVIEW_ASSET_ID.to_string(),
    };
    bg_node.raw_attrs.insert("object_fit".into(), "fill".into());
    root.children.push(bg_node);
    html_layers.push_str(&format!(
        "<img src=\"data:image/png;base64,{preview_b64}\" style=\"position:absolute;left:0;top:0;width:{rw:.1}px;height:{rh:.1}px;display:block;pointer-events:none;\"/>"
    ));

    let crop_from_region = |local_r: Rect| -> RgbaImage {
        pixels::crop_image_rect(
            &region_img,
            Rect::new(
                local_r.x * sx,
                local_r.y * sy,
                local_r.width * sx,
                local_r.height * sy,
            ),
            1.0,
        )
    };

    let esc_srcdoc = |s: &str| -> String {
        s.replace('&', "&amp;")
            .replace('"', "&quot;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    };

    for (idx, win) in visible_wins.iter().enumerate() {
        let client_screen = win.effective_rect();
        let frame_screen = if !win.frame_rect.is_empty() {
            win.frame_rect
        } else {
            client_screen
        };
        let Some(frame_inter) = frame_screen.intersection(region) else {
            continue;
        };
        let client_inter_opt = client_screen.intersection(region);

        // Emit lossless KDE decoration frame strips (titlebar + borders strictly outside client_rect)
        // above lower windows so overlapping titlebars paint cleanly in exact z-order!
        let frame_strips: Vec<(&str, Rect)> = match client_inter_opt {
            Some(ci) => {
                let mut v = Vec::new();
                if ci.y > frame_inter.y + 0.5 {
                    v.push((
                        "top",
                        Rect::new(frame_inter.x, frame_inter.y, frame_inter.width, ci.y - frame_inter.y),
                    ));
                }
                if frame_inter.bottom() > ci.bottom() + 0.5 {
                    v.push((
                        "bot",
                        Rect::new(
                            frame_inter.x,
                            ci.bottom(),
                            frame_inter.width,
                            frame_inter.bottom() - ci.bottom(),
                        ),
                    ));
                }
                if ci.x > frame_inter.x + 0.5 {
                    v.push(("left", Rect::new(frame_inter.x, ci.y, ci.x - frame_inter.x, ci.height)));
                }
                if frame_inter.right() > ci.right() + 0.5 {
                    v.push((
                        "right",
                        Rect::new(ci.right(), ci.y, frame_inter.right() - ci.right(), ci.height),
                    ));
                }
                v
            }
            None => vec![("full", frame_inter)],
        };

        for (sname, sr) in frame_strips {
            let local_sr = sr.translate(-region.x, -region.y);
            let strip_img = crop_from_region(local_sr);
            if let Ok(png) = pixels::encode_png_fast(&strip_img) {
                let aid = format!("w{idx}-frame-{sname}");
                let b64 = base64::engine::general_purpose::STANDARD.encode(&png);
                assets.insert(aid.clone(), png);
                let mut fn_node = UiNode::new(aid.clone(), Role::Image, local_sr);
                fn_node.source = ContentSource::HybridImage { asset_id: aid };
                fn_node.raw_attrs.insert("object_fit".into(), "fill".into());
                root.children.push(fn_node);
                html_layers.push_str(&format!(
                    "<img src=\"data:image/png;base64,{b64}\" style=\"position:absolute;left:{:.1}px;top:{:.1}px;width:{:.1}px;height:{:.1}px;display:block;pointer-events:none;\"/>",
                    local_sr.x, local_sr.y, local_sr.width, local_sr.height
                ));
            }
        }

        let Some(client_inter) = client_inter_opt else {
            continue;
        };
        let local_client = client_inter.translate(-region.x, -region.y);
        let crop_in_win = client_inter.translate(-client_screen.x, -client_screen.y);
        let win_px = crop_from_region(local_client);

        let dom_hit = providers::default_providers().into_iter().find_map(|p| {
            if !p.can_handle(win) {
                return None;
            }
            match p.capture(win, Some(crop_in_win)) {
                Ok(Some(res)) => {
                    tracing::info!(
                        "composite: captured `{}` via `{}`",
                        win.app_class,
                        p.name()
                    );
                    Some((p.name().to_string(), res))
                }
                Ok(None) => None,
                Err(err) => {
                    tracing::debug!("composite: provider `{}` failed for `{}`: {err}", p.name(), win.app_class);
                    None
                }
            }
        });

        let Some((prov_name, mut res)) = dom_hit else {
            // Opaque window without DOM: paint its exact client pixels so it properly occludes lower windows
            if let Ok(png) = pixels::encode_png_fast(&win_px) {
                let aid = format!("w{idx}-pixels");
                let b64 = base64::engine::general_purpose::STANDARD.encode(&png);
                assets.insert(aid.clone(), png);
                let mut px_node = UiNode::new(aid.clone(), Role::Image, local_client);
                px_node.name = Some(win.title.clone());
                px_node.source = ContentSource::HybridImage { asset_id: aid };
                px_node.raw_attrs.insert("object_fit".into(), "fill".into());
                root.children.push(px_node);
                html_layers.push_str(&format!(
                    "<img src=\"data:image/png;base64,{b64}\" style=\"position:absolute;left:{:.1}px;top:{:.1}px;width:{:.1}px;height:{:.1}px;display:block;pointer-events:none;\"/>",
                    local_client.x, local_client.y, local_client.width, local_client.height
                ));
            }
            continue;
        };

        dom_window_count += 1;
        single_dom_source = Some(res.dom_source.clone());
        let prefix = format!("w{idx}-");

        if res.needs_pixel_enrichment {
            // Tier 2B (AT-SPI2): pre-crop to `crop_in_win` before pixel enrichment so coordinates align 1:1
            let mut pre_root = res.root;
            let rx = pre_root.bounds.x + crop_in_win.x;
            let ry = pre_root.bounds.y + crop_in_win.y;
            let mut temp_doc = ArchuraDoc::new(
                CaptureManifest {
                    format_version: FORMAT_VERSION.into(),
                    captured_at: Utc::now(),
                    os: std::env::consts::OS.into(),
                    backend: prov_name.clone(),
                    dom_source: res.dom_source.clone(),
                    app_name: win.app_class.clone(),
                    window_title: win.title.clone(),
                    original_width: pre_root.bounds.width.max(1.0),
                    original_height: pre_root.bounds.height.max(1.0),
                    scale_factor: res.scale_factor,
                    capture_mode: CaptureMode::Region,
                    crop_rect: Some(crop_in_win),
                    notes: vec![],
                },
                pre_root,
            );
            temp_doc.crop_tree_to_rect(Rect::new(rx, ry, crop_in_win.width, crop_in_win.height));
            pre_root = temp_doc.root;

            let (mut merged_root, mut merged_assets, merge_notes, _, _) =
                hybrid::merge_tree_with_pixels(Some(pre_root), Some(&win_px), res.scale_factor, &win.app_class);
            notes.extend(merge_notes);

            let mut win_group = UiNode::new(format!("win-{idx}"), Role::Panel, local_client);
            win_group.name = Some(win.title.clone());
            win_group.raw_attrs.insert("composite_window".into(), "1".into());
            win_group.raw_attrs.insert(
                "clip_bounds".into(),
                format!(
                    "{:.1},{:.1},{:.1},{:.1}",
                    local_client.x, local_client.y, local_client.width, local_client.height
                ),
            );

            // Insert cleaned `__chrome__` background inside this window's group first.
            // When `__chrome__` is present, emit ONLY the leaf vector text nodes (and redacted
            // boxes) on top — matching single-window `svg.rs` so opaque AT-SPI2 panel/scrollarea
            // `<rect>`s and duplicate icon crops never paint over tabs, icons, or rounded inputs!
            if let Some(chrome_png) = merged_assets.remove(archura_core::CHROME_ASSET_ID) {
                let caid = format!("{prefix}chrome");
                let chrome_b64 = base64::engine::general_purpose::STANDARD.encode(&chrome_png);
                assets.insert(caid.clone(), chrome_png);
                let mut cnode = UiNode::new(caid.clone(), Role::Image, local_client);
                cnode.source = ContentSource::HybridImage { asset_id: caid };
                cnode.raw_attrs.insert("object_fit".into(), "fill".into());
                win_group.children.push(cnode);

                let mut vec_overlays = Vec::new();
                let mut text_leaves = Vec::new();
                collect_chrome_overlays_and_text(merged_root, &mut vec_overlays, &mut text_leaves);
                for ov in &mut vec_overlays {
                    remap_composite_subtree(ov, &prefix, local_client.x, local_client.y);
                }
                for leaf in &mut text_leaves {
                    remap_composite_subtree(leaf, &prefix, local_client.x, local_client.y);
                }
                // Paint vectorized chrome shapes/icons first, then crisp vector text on top!
                win_group.children.extend(vec_overlays);
                win_group.children.extend(text_leaves);

                // HTML: use exact cleaned chrome image + vectorized chrome overlays + selectable text
                html_layers.push_str(&format!(
                    "<img src=\"data:image/png;base64,{chrome_b64}\" style=\"position:absolute;left:{:.1}px;top:{:.1}px;width:{:.1}px;height:{:.1}px;display:block;pointer-events:none;\"/>",
                    local_client.x, local_client.y, local_client.width, local_client.height
                ));
                for leaf in win_group.children.iter().skip(1) {
                    if leaf.bounds.is_empty() {
                        continue;
                    }
                    if leaf.raw_attrs.get("chrome_vector").map(String::as_str) == Some("1") {
                        if let Some(ref svg_xml) = leaf.inline_svg {
                            html_layers.push_str(&format!(
                                "<div style=\"position:absolute;left:{:.1}px;top:{:.1}px;width:{:.1}px;height:{:.1}px;line-height:0;pointer-events:none;\">{svg_xml}</div>",
                                leaf.bounds.x, leaf.bounds.y, leaf.bounds.width, leaf.bounds.height
                            ));
                        } else {
                            let mut st = format!(
                                "position:absolute;left:{:.1}px;top:{:.1}px;width:{:.1}px;height:{:.1}px;box-sizing:border-box;pointer-events:none;",
                                leaf.bounds.x, leaf.bounds.y, leaf.bounds.width, leaf.bounds.height
                            );
                            if let Some(bg) = leaf.style.bg_color {
                                st.push_str(&format!("background:{};", bg.to_css()));
                            }
                            if let Some(bc) = leaf.style.border_color {
                                st.push_str(&format!(
                                    "border:{:.1}px solid {};",
                                    leaf.style.border_width.max(1.0),
                                    bc.to_css()
                                ));
                            }
                            if leaf.style.border_radius > 0.1 {
                                st.push_str(&format!(
                                    "border-radius:{:.1}px;",
                                    leaf.style.border_radius
                                ));
                            }
                            html_layers.push_str(&format!("<div style=\"{st}\"></div>"));
                        }
                        continue;
                    }
                    if let Some(txt) = leaf.display_text() {
                        let fg = leaf
                            .style
                            .fg_color
                            .unwrap_or(archura_core::Color::rgb(236, 238, 245))
                            .to_css();
                        let fam = leaf
                            .style
                            .font_family
                            .as_deref()
                            .unwrap_or("Adwaita Sans, Noto Sans, sans-serif")
                            .replace('"', "'");
                        let esc = txt
                            .replace('&', "&amp;")
                            .replace('<', "&lt;")
                            .replace('>', "&gt;");
                        let pad_l = leaf
                            .raw_attrs
                            .get("ink_min_x")
                            .and_then(|s| s.parse::<f32>().ok())
                            .map(|ix| format!("padding-left:{ix:.1}px;"))
                            .unwrap_or_default();
                        let tnum = if leaf.raw_attrs.get("tabular_nums").map(String::as_str) == Some("1") {
                            "font-variant-numeric:tabular-nums;font-feature-settings:'tnum' 1;"
                        } else {
                            ""
                        };
                        html_layers.push_str(&format!(
                            "<div style=\"position:absolute;left:{:.1}px;top:{:.1}px;width:{:.1}px;height:{:.1}px;color:{fg};font-family:{fam};font-size:{:.3}px;font-weight:{};display:flex;align-items:center;line-height:1;white-space:pre;overflow:visible;transform:translateZ(0);{pad_l}{tnum}\">{esc}</div>",
                            leaf.bounds.x,
                            leaf.bounds.y,
                            leaf.bounds.width,
                            leaf.bounds.height,
                            leaf.style.font_size,
                            leaf.style.font_weight,
                        ));
                    }
                }
            } else {
                for (aid, bytes) in merged_assets {
                    if aid != archura_core::PREVIEW_ASSET_ID {
                        assets.insert(format!("{prefix}{aid}"), bytes);
                    }
                }
                remap_composite_subtree(
                    &mut merged_root,
                    &prefix,
                    local_client.x,
                    local_client.y,
                );
                win_group.children.extend(merged_root.children);
                if let Ok(png) = pixels::encode_png_fast(&win_px) {
                    let b64 = base64::engine::general_purpose::STANDARD.encode(&png);
                    html_layers.push_str(&format!(
                        "<img src=\"data:image/png;base64,{b64}\" style=\"position:absolute;left:{:.1}px;top:{:.1}px;width:{:.1}px;height:{:.1}px;display:block;pointer-events:none;\"/>",
                        local_client.x, local_client.y, local_client.width, local_client.height
                    ));
                }
            }
            root.children.push(win_group);
            continue;
        }

        // Tier 1 (Browser Bridge / CDP / BiDi) or Tier 2A (Terminal)
        composite_browser_chrome_strips(&mut res, &win_px, Some(win), Some(crop_in_win), &win.app_class);
        if let Some(ref fcss) = res.font_face_css
            && !fcss.trim().is_empty()
        {
            combined_font_css.push_str(fcss);
            combined_font_css.push('\n');
        }
        for (aid, bytes) in std::mem::take(&mut res.assets) {
            if aid != archura_core::PREVIEW_ASSET_ID {
                assets.insert(format!("{prefix}{aid}"), bytes);
            }
        }

        let mut win_group = UiNode::new(format!("win-{idx}"), Role::Panel, local_client);
        win_group.name = Some(win.title.clone());
        win_group.raw_attrs.insert("composite_window".into(), "1".into());
        win_group.raw_attrs.insert(
            "clip_bounds".into(),
            format!(
                "{:.1},{:.1},{:.1},{:.1}",
                local_client.x, local_client.y, local_client.width, local_client.height
            ),
        );

        let win_bg = res
            .root
            .style
            .bg_color
            .unwrap_or(archura_core::Color::rgb(255, 255, 255));
        let mut bg_rect = UiNode::new(format!("{prefix}bg"), Role::Panel, local_client);
        bg_rect.style.bg_color = Some(win_bg);
        win_group.children.push(bg_rect);

        remap_composite_subtree(&mut res.root, &prefix, local_client.x, local_client.y);
        win_group.children.extend(res.root.children);
        root.children.push(win_group);

        if let Some(ref whtml) = res.dom_html {
            let escaped = esc_srcdoc(whtml);
            html_layers.push_str(&format!(
                "<iframe sandbox=\"allow-same-origin\" scrolling=\"no\" srcdoc=\"{escaped}\" style=\"position:absolute;left:{:.1}px;top:{:.1}px;width:{:.1}px;height:{:.1}px;border:0;margin:0;padding:0;overflow:hidden;background:{};\"></iframe>",
                local_client.x,
                local_client.y,
                local_client.width,
                local_client.height,
                win_bg.to_css()
            ));
        } else if let Ok(png) = pixels::encode_png_fast(&win_px) {
            let b64 = base64::engine::general_purpose::STANDARD.encode(&png);
            html_layers.push_str(&format!(
                "<img src=\"data:image/png;base64,{b64}\" style=\"position:absolute;left:{:.1}px;top:{:.1}px;width:{:.1}px;height:{:.1}px;display:block;pointer-events:none;\"/>",
                local_client.x, local_client.y, local_client.width, local_client.height
            ));
        }
    }

    let composite_html = format!(
        "<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\"/>\n<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"/>\n<title>Archura Capture</title>\n<style>\nhtml, body {{ margin: 0; padding: 0; overflow: hidden; background: #14151b; }}\n.archura-scene {{ position: relative; width: {rw:.1}px; height: {rh:.1}px; overflow: hidden; }}\n</style>\n</head>\n<body>\n<div class=\"archura-scene\">{html_layers}</div>\n</body>\n</html>\n"
    );

    let dom_source = if dom_window_count == 1
        && let Some(src) = single_dom_source
    {
        src
    } else if dom_window_count > 1 {
        DomSource::Accessibility {
            backend: format!("Composite ({dom_window_count} windows)"),
        }
    } else {
        DomSource::PixelsOnly
    };

    let mut doc = ArchuraDoc::new(
        CaptureManifest {
            format_version: FORMAT_VERSION.into(),
            captured_at: Utc::now(),
            os: std::env::consts::OS.into(),
            backend: "composite".into(),
            dom_source,
            app_name: "Desktop".into(),
            window_title: format!("Region ({} windows)", visible_wins.len()),
            original_width: rw,
            original_height: rh,
            scale_factor: sx.max(sy).max(1.0),
            capture_mode: CaptureMode::Region,
            crop_rect: Some(region),
            notes,
        },
        root,
    );
    doc.dom_html = Some(composite_html);
    if !combined_font_css.trim().is_empty() {
        doc.font_face_css = Some(combined_font_css);
    }
    doc.assets = assets;
    Ok(doc)
}

fn collect_chrome_overlays_and_text(
    node: UiNode,
    vec_out: &mut Vec<UiNode>,
    text_out: &mut Vec<UiNode>,
) {
    if node.raw_attrs.get("chrome_vector").map(String::as_str) == Some("1") && !node.bounds.is_empty()
    {
        vec_out.push(node);
        return;
    }
    if node.states.redacted && !node.bounds.is_empty() {
        let mut r = node;
        r.children.clear();
        text_out.push(r);
        return;
    }
    let has_own_text = node.raw_attrs.get("has_own_text").map(String::as_str) == Some("1");
    if !node.is_pixel_backed()
        && !node.bounds.is_empty()
        && node.display_text().is_some()
        && (node.children.is_empty() || has_own_text)
    {
        let children = if has_own_text {
            let mut copy = node.clone();
            copy.children.clear();
            copy.style.bg_color = None;
            copy.style.border_color = None;
            copy.style.border_width = 0.0;
            text_out.push(copy);
            node.children
        } else {
            let mut leaf = node;
            leaf.style.bg_color = None;
            leaf.style.border_color = None;
            leaf.style.border_width = 0.0;
            text_out.push(leaf);
            return;
        };
        for ch in children {
            collect_chrome_overlays_and_text(ch, vec_out, text_out);
        }
        return;
    }
    for ch in node.children {
        collect_chrome_overlays_and_text(ch, vec_out, text_out);
    }
}

fn remap_composite_subtree(node: &mut UiNode, prefix: &str, dx: f32, dy: f32) {
    node.id = format!("{prefix}{}", node.id);
    if let Some(ref mut dom_id) = node.dom_id {
        *dom_id = format!("{prefix}{dom_id}");
    }
    node.bounds = node.bounds.translate(dx, dy);
    if let Some(cb) = node.raw_attrs.get("clip_bounds").cloned() {
        let nums: Vec<f32> = cb.split(',').filter_map(|s| s.trim().parse().ok()).collect();
        if nums.len() == 4 {
            node.raw_attrs.insert(
                "clip_bounds".into(),
                format!(
                    "{:.1},{:.1},{:.1},{:.1}",
                    nums[0] + dx,
                    nums[1] + dy,
                    nums[2],
                    nums[3]
                ),
            );
        }
    }
    match node.source {
        ContentSource::HybridImage { ref mut asset_id }
        | ContentSource::PixelFallback { ref mut asset_id } => {
            if asset_id != archura_core::PREVIEW_ASSET_ID {
                *asset_id = format!("{prefix}{asset_id}");
            }
        }
        ContentSource::Semantic => {}
    }
    for ch in &mut node.children {
        remap_composite_subtree(ch, prefix, dx, dy);
    }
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

        // If Tier 2B (AT-SPI2/AX/UIA), enrich tree with pixel colors, icons, and __chrome__.
        // In Region mode, `window_pixels` is ALREADY cropped to `crop_in_window`, so pre-crop
        // `res.root` BEFORE sampling pixels so color/ink/icon lookups line up 1:1!
        if res.needs_pixel_enrichment {
            let mut pre_root = res.root;
            if mode == CaptureMode::Region
                && let Some(crop) = crop_in_window
            {
                let rx = pre_root.bounds.x + crop.x;
                let ry = pre_root.bounds.y + crop.y;
                let mut temp_doc = ArchuraDoc::new(
                    CaptureManifest {
                        format_version: FORMAT_VERSION.into(),
                        captured_at: Utc::now(),
                        os: std::env::consts::OS.into(),
                        backend: provider_name.clone(),
                        dom_source: res.dom_source.clone(),
                        app_name: app_name.clone(),
                        window_title: window_title.clone(),
                        original_width: pre_root.bounds.width.max(1.0),
                        original_height: pre_root.bounds.height.max(1.0),
                        scale_factor: res.scale_factor,
                        capture_mode: mode,
                        crop_rect: Some(crop),
                        notes: vec![],
                    },
                    pre_root,
                );
                temp_doc.crop_tree_to_rect(Rect::new(rx, ry, crop.width, crop.height));
                pre_root = temp_doc.root;
            }

            let (merged_root, mut merged_assets, merge_notes, w, h) =
                hybrid::merge_tree_with_pixels(
                    Some(pre_root),
                    window_pixels.as_ref(),
                    res.scale_factor,
                    &app_name,
                );
            notes.extend(merge_notes);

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

    // Detect browser rounded content viewport frame (e.g. Helium's 8px rounded `#353737` hairline
    // border separating the sidebar/toolbar chrome from the webpage!)
    let content_w_css: f32 = res
        .root
        .raw_attrs
        .get("viewport_content_width")
        .and_then(|s| s.parse().ok())
        .unwrap_or((res.width - pad_l).max(1.0));
    let content_h_css: f32 = res
        .root
        .raw_attrs
        .get("viewport_content_height")
        .and_then(|s| s.parse().ok())
        .unwrap_or((res.height - pad_t).max(1.0));
    let vp_x_px = (pad_l * sx).round() as u32;
    let vp_y_px = (pad_t * sy).round() as u32;
    let vp_w_px = (content_w_css * sx).round().clamp(1.0, img_w) as u32;
    let vp_h_px = (content_h_css * sy).round().clamp(1.0, img_h) as u32;
    let vp_frame = chrome_vector::detect_viewport_frame(img, vp_x_px, vp_y_px, vp_w_px, vp_h_px);

    if let Some(frame) = vp_frame {
        let r_css = frame.radius_px / sy.max(1.0);
        // Set outer canvas background to exact chrome background color so right/bottom frame edges
        // and the 4 outer corner triangles around the rounded webpage are 100% pure lossless vector!
        let page_bg = res
            .root
            .style
            .bg_color
            .unwrap_or(archura_core::Color::rgb(255, 255, 255));
        res.root.style.bg_color = Some(frame.chrome_bg);
        let mut page_bg_node = archura_core::UiNode::new(
            "web-page-bg",
            archura_core::Role::Panel,
            Rect::new(pad_l, pad_t, content_w_css, content_h_css),
        );
        page_bg_node.style.bg_color = Some(page_bg);
        res.root.children.insert(0, page_bg_node);

        res.root.raw_attrs.insert(
            "viewport_clip".into(),
            format!(
                "{pad_l:.1},{pad_t:.1},{content_w_css:.1},{content_h_css:.1},{r_css:.1}"
            ),
        );
        // Crisp 1px lossless vector rounded separator border painted ON TOP of chrome + webpage!
        let mut border_node = archura_core::UiNode::new(
            "browser-viewport-border",
            archura_core::Role::Panel,
            Rect::new(
                pad_l - 0.5,
                pad_t - 0.5,
                content_w_css + 1.0,
                content_h_css + 1.0,
            ),
        );
        border_node.style.border_color = Some(frame.border_color);
        border_node.style.border_width = 1.0;
        border_node.style.border_radius = if r_css > 0.5 { r_css + 0.5 } else { 0.0 };
        border_node.raw_attrs.insert("chrome_layer".into(), "1".into());
        border_node.raw_attrs.insert("chrome_overlay".into(), "1".into());
        res.root.children.push(border_node);

        // Update HTML `.archura-clip` bg & `.archura-viewport` rounded corners + crisp 1px border ring
        if let Some(ref mut html) = res.dom_html {
            let cbg_css = frame.chrome_bg.to_css();
            let bcol_css = frame.border_color.to_css();
            if r_css > 0.5 {
                *html = html.replace(
                    ".archura-viewport { ",
                    &format!(".archura-viewport {{ border-radius: {r_css:.1}px; "),
                );
            }
            *html = html.replace(
                ".archura-clip { position: relative; ",
                &format!(".archura-clip {{ position: relative; background: {cbg_css} !important; "),
            );
            chrome_html.push_str(&format!(
                "<div style=\"position:absolute;left:{:.1}px;top:{:.1}px;width:{:.1}px;height:{:.1}px;border:1px solid {bcol_css};border-radius:{:.1}px;box-sizing:border-box;pointer-events:none;z-index:2147483647;\"></div>",
                pad_l - 0.5,
                pad_t - 0.5,
                content_w_css + 1.0,
                content_h_css + 1.0,
                if r_css > 0.5 { r_css + 0.5 } else { 0.0 }
            ));
        }
    }

    if pad_t > 0.5 {
        let strip_h_px = (pad_t * sy).round().clamp(1.0, img_h);
        let mut strip_img = pixels::crop_image_rect(img, Rect::new(0.0, 0.0, img_w, strip_h_px), 1.0);
        // Erase the 1px raster viewport seam on the bottom edge of top strip when vector border handles it
        if let Some(frame) = vp_frame
            && strip_img.height() >= 2
        {
            let bg_px = image::Rgba([frame.chrome_bg.r, frame.chrome_bg.g, frame.chrome_bg.b, 255]);
            let seam_y = strip_img.height() - 1;
            let start_x = vp_x_px.saturating_sub(1);
            let end_x = (vp_x_px + vp_w_px + 2).min(strip_img.width());
            for px in start_x..end_x {
                strip_img.put_pixel(px, seam_y, bg_px);
            }
        }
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

    if pad_l > 0.5 {
        let strip_w_px = (pad_l * sx).round().clamp(1.0, img_w);
        // Start left strip just below toolbar icons (`y = pad_t - 2`) when top strip exists so
        // top-left toolbar icons (`Collapse`, `Back`, `Forward`, `Reload`) are emitted ONCE while
        // the pinned-tabs box top border at `y = pad_t - 1` stays cleanly inside the left strip!
        let left_y_css = if pad_t > 4.0 { pad_t - 2.0 } else { 0.0 };
        let left_y_px = (left_y_css * sy).round().clamp(0.0, (img_h - 1.0).max(0.0));
        let left_h_px = (img_h - left_y_px).max(1.0);
        let mut strip_img =
            pixels::crop_image_rect(img, Rect::new(0.0, left_y_px, strip_w_px, left_h_px), 1.0);
        // Erase the 1px raster viewport seam on the right edge of left strip when vector border handles it
        if let Some(frame) = vp_frame
            && strip_img.width() >= 2
        {
            let bg_px = image::Rgba([frame.chrome_bg.r, frame.chrome_bg.g, frame.chrome_bg.b, 255]);
            let seam_x = strip_img.width() - 1;
            let start_y = vp_y_px.saturating_sub(left_y_px as u32 + 1);
            let end_y = (vp_y_px + vp_h_px + 2)
                .saturating_sub(left_y_px as u32)
                .min(strip_img.height());
            for py in start_y..end_y {
                strip_img.put_pixel(seam_x, py, bg_px);
            }
        }
        let left_a11y = a11y_chrome_root.as_ref().map(|(root, origin)| {
            (
                root.clone(),
                Rect::new(origin.x, origin.y + left_y_px, origin.width, left_h_px),
            )
        });
        append_chrome_strip(
            res,
            &strip_img,
            "browser-chrome-left",
            Rect::new(0.0, left_y_css, pad_l, (res.height - left_y_css).max(1.0)),
            sx,
            sy,
            left_a11y.as_ref(),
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
            let (mut merged_root, mut merged_assets, _, _, _) = hybrid::merge_tree_with_pixels_opts(
                Some(strip_tree),
                Some(strip_img),
                1.0,
                app_name,
                false,
            );
            // Emit cleaned chrome background (text interiors erased cleanly!) + lossless vector
            // chrome pills, hairline boxes, monochrome UI icons, and real editable <text> nodes!
            if let Some(clean_chrome_png) = merged_assets.remove(archura_core::CHROME_ASSET_ID) {
                let mut vec_nodes: Vec<archura_core::UiNode> = Vec::new();
                let mut vec_html = String::new();
                let final_chrome_png = if let Ok(dyn_img) = image::load_from_memory(&clean_chrome_png) {
                    let mut chrome_rgba = dyn_img.to_rgba8();
                    chrome_vector::vectorize_chrome_strip(
                        a11y_root,
                        crop_origin_screen.x,
                        crop_origin_screen.y,
                        strip_rect_css,
                        sx,
                        sy,
                        &mut chrome_rgba,
                        &mut vec_nodes,
                        &mut vec_html,
                    );
                    pixels::encode_png_fast(&chrome_rgba).unwrap_or(clean_chrome_png)
                } else {
                    clean_chrome_png
                };

                let b64 = base64::engine::general_purpose::STANDARD.encode(&final_chrome_png);
                let bg_aid = format!("{aid}-bg");
                res.assets.insert(bg_aid.clone(), final_chrome_png);
                let mut bg_node = archura_core::UiNode::new(
                    bg_aid.clone(),
                    archura_core::Role::Image,
                    strip_rect_css,
                );
                bg_node.source = archura_core::ContentSource::HybridImage { asset_id: bg_aid };
                bg_node.raw_attrs.insert("object_fit".into(), "fill".into());
                bg_node.raw_attrs.insert("chrome_layer".into(), "1".into());
                res.root.children.push(bg_node);

                // Push vectorized pills, hairline border boxes, and monochrome toolbar icons above bg
                res.root.children.extend(vec_nodes);

                chrome_html.push_str(&format!(
                    "<div style=\"position:absolute;left:{:.1}px;top:{:.1}px;width:{:.1}px;height:{:.1}px;overflow:hidden;z-index:2147483646;pointer-events:none;\"><img src=\"data:image/png;base64,{b64}\" style=\"position:absolute;inset:0;width:100%;height:100%;display:block;\"/>{vec_html}",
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
                    let raw_px_bounds = leaf.bounds;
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
                    // `ink_*` is now baked into `leaf.bounds.x`; remove so exporters never double-shift it.
                    leaf.raw_attrs.remove("ink_min_x");
                    leaf.raw_attrs.remove("ink_max_x");
                    leaf.raw_attrs.remove("ink_min_y");
                    leaf.raw_attrs.remove("ink_max_y");
                    // Detect authentic two-tone omnibox styling (brighter domain + dimmer path) on URL bars
                    let two_tone = if leaf.role == archura_core::Role::Input {
                        chrome_vector::detect_url_two_tone(strip_img, raw_px_bounds, &txt)
                    } else {
                        None
                    };
                    if let Some((split_idx, dom_col, path_col)) = two_tone {
                        leaf.style.fg_color = Some(dom_col);
                        leaf.raw_attrs
                            .insert("url_domain_end".into(), split_idx.to_string());
                        leaf.raw_attrs.insert(
                            "url_path_color".into(),
                            format!("#{:02x}{:02x}{:02x}", path_col.r, path_col.g, path_col.b),
                        );
                    }
                    let tab_bg_for_fade = if leaf.role == archura_core::Role::Tab {
                        leaf.style.bg_color
                    } else {
                        None
                    };
                    let is_overflowing_tab = leaf.role == archura_core::Role::Tab
                        && (txt.chars().count() as f32 * leaf.style.font_size * 0.56)
                            > (leaf.bounds.width / sx.max(1.0) - 6.0);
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
                    leaf.raw_attrs.insert("chrome_layer".into(), "1".into());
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
                    let esc_html = |s: &str| {
                        s.replace('&', "&amp;")
                            .replace('<', "&lt;")
                            .replace('>', "&gt;")
                    };
                    let inner_html = if let Some((split_idx, _, path_col)) = two_tone {
                        let d_part = esc_html(&txt[..split_idx]);
                        let p_part = esc_html(&txt[split_idx..]);
                        format!(
                            "{d_part}<span style=\"color:{};\">{p_part}</span>",
                            path_col.to_css()
                        )
                    } else {
                        esc_html(&txt)
                    };
                    let fade_css = if is_overflowing_tab {
                        "mask-image:linear-gradient(90deg,#000 calc(100% - 22px),transparent 100%);-webkit-mask-image:linear-gradient(90deg,#000 calc(100% - 22px),transparent 100%);"
                    } else {
                        ""
                    };
                    let esc_attr = |s: &str| {
                        s.replace('&', "&amp;")
                            .replace('"', "&quot;")
                            .replace('<', "&lt;")
                            .replace('>', "&gt;")
                    };
                    let fam_attr = esc_attr(fam);
                    chrome_html.push_str(&format!(
                        "<span style=\"position:absolute;left:{:.1}px;top:{:.1}px;width:{:.1}px;height:{:.1}px;color:{fg};font-family:{fam_attr};font-size:{:.1}px;font-weight:{};line-height:{:.1}px;white-space:nowrap;overflow:hidden;{fade_css}\">{inner_html}</span>",
                        leaf.bounds.x - strip_rect_css.x,
                        leaf.bounds.y - strip_rect_css.y,
                        leaf.bounds.width,
                        leaf.bounds.height,
                        leaf.style.font_size,
                        leaf.style.font_weight,
                        leaf.bounds.height
                    ));
                    let fade_rect = if is_overflowing_tab {
                        let bg_c = tab_bg_for_fade.unwrap_or(archura_core::Color::rgb(30, 32, 32));
                        let fw = 22.0f32.min(leaf.bounds.width * 0.4);
                        let mut fnode = archura_core::UiNode::new(
                            format!("{}-fade", leaf.id),
                            archura_core::Role::Panel,
                            Rect::new(
                                leaf.bounds.right() - fw,
                                leaf.bounds.y,
                                fw + 1.0,
                                leaf.bounds.height,
                            ),
                        );
                        fnode.raw_attrs.insert(
                            "bg_gradient".into(),
                            format!(
                                "linear-gradient(90deg, rgba({},{},{},0) 0%, rgba({},{},{},1) 100%)",
                                bg_c.r, bg_c.g, bg_c.b, bg_c.r, bg_c.g, bg_c.b
                            ),
                        );
                        fnode.raw_attrs.insert("chrome_layer".into(), "1".into());
                        Some(fnode)
                    } else {
                        None
                    };
                    res.root.children.push(leaf);
                    if let Some(fn_node) = fade_rect {
                        res.root.children.push(fn_node);
                    }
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
        node.raw_attrs.insert("chrome_layer".into(), "1".into());
        res.root.children.push(node);
        chrome_html.push_str(&format!(
            "<img src=\"data:image/png;base64,{b64}\" style=\"position:absolute;left:{:.1}px;top:{:.1}px;width:{:.1}px;height:{:.1}px;display:block;z-index:2147483646;pointer-events:none;\"/>",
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
                // Use 14.1 (avoids hybrid.rs's 14.0 default-size sentinel!) so Adwaita Sans matches
                // Chromium's omnibox glyph width 1:1 across long URLs.
                leaf.style.font_size = 14.1;
                // Do NOT shift leaf.bounds.x inward (AT-SPI2's entry rect starts flush at the first
                // glyph, e.g. x=961 for Helium's omnibox); erase the full span so zero ghosting remains!
                leaf.raw_attrs.insert("erase_full_text_span".into(), "1".into());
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

    #[test]
    fn composite_chrome_leaves_strip_opaque_panels_and_clear_text_backgrounds() {
        let mut root = UiNode::new("root", Role::Window, Rect::new(0.0, 0.0, 500.0, 400.0));
        let mut panel = UiNode::new("p1", Role::Panel, Rect::new(0.0, 0.0, 500.0, 400.0));
        panel.style.bg_color = Some(archura_core::Color::rgb(44, 44, 44));
        let mut icon = UiNode::new("i1", Role::Image, Rect::new(10.0, 10.0, 20.0, 20.0));
        icon.source = ContentSource::HybridImage { asset_id: "asset-1".into() };
        let mut cell = UiNode::new("c1", Role::TableCell, Rect::new(40.0, 10.0, 200.0, 22.0));
        cell.text = Some("dom-layers".into());
        cell.style.bg_color = Some(archura_core::Color::rgb(48, 48, 48));
        cell.style.border_color = Some(archura_core::Color::rgb(27, 27, 27));
        cell.style.border_width = 1.0;
        panel.children.extend([icon, cell]);
        root.children.push(panel);

        let mut vecs = Vec::new();
        let mut leaves = Vec::new();
        collect_chrome_overlays_and_text(root, &mut vecs, &mut leaves);
        assert!(vecs.is_empty());
        assert_eq!(leaves.len(), 1, "only leaf text nodes must remain over composite chrome");
        assert_eq!(leaves[0].id, "c1");
        assert_eq!(leaves[0].style.bg_color, None, "text leaf bg_color must be cleared so no opaque rect paints over chrome");
        assert_eq!(leaves[0].style.border_color, None);
    }
}
