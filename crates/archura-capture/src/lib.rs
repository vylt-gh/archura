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
        notes.extend(res.notes);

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
        if let Some(ref img) = window_pixels
            && let Ok(png) = pixels::encode_png_fast(img)
        {
            res.assets
                .insert(archura_core::PREVIEW_ASSET_ID.to_string(), png);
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

pub fn list_windows() -> Vec<WindowTarget> {
    compositor::query_window_stack()
}

pub fn doctor() -> DoctorReport {
    setup::run_doctor()
}
