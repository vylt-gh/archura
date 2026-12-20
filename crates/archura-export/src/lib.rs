pub mod clipboard;
pub mod font_embed;
pub mod html;
pub mod markdown;
pub mod raster_pdf;
pub mod svg;
pub mod upscale;

use anyhow::Result;
use archura_core::ArchuraDoc;
use std::path::Path;

pub use clipboard::copy_to_clipboard;
pub use upscale::{UpscaleEngine, UpscaleReport, upscale_document_pixels, upscale_rgba};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportFormat {
    Html,
    Svg,
    Png,
    Pdf,
    Markdown,
}

impl ExportFormat {
    pub fn extension(self) -> &'static str {
        match self {
            ExportFormat::Html => "html",
            ExportFormat::Svg => "svg",
            ExportFormat::Png => "png",
            ExportFormat::Pdf => "pdf",
            ExportFormat::Markdown => "md",
        }
    }

    pub fn mime(self) -> &'static str {
        match self {
            ExportFormat::Html => "text/html",
            ExportFormat::Svg => "image/svg+xml",
            ExportFormat::Png => "image/png",
            ExportFormat::Pdf => "application/pdf",
            ExportFormat::Markdown => "text/plain",
        }
    }

    pub fn from_path(path: &Path) -> Option<Self> {
        match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
            "html" | "htm" => Some(ExportFormat::Html),
            "svg" => Some(ExportFormat::Svg),
            "png" => Some(ExportFormat::Png),
            "pdf" => Some(ExportFormat::Pdf),
            "md" | "markdown" => Some(ExportFormat::Markdown),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ExportOptions {
    pub scale: f32,
}

impl ExportOptions {
    pub fn from_doc(doc: &ArchuraDoc) -> Self {
        Self {
            scale: doc.manifest.scale_factor.clamp(1.0, 4.0),
        }
    }
}

pub fn export_to_bytes(
    doc: &ArchuraDoc,
    format: ExportFormat,
    opts: &ExportOptions,
) -> Result<Vec<u8>> {
    match format {
        ExportFormat::Html => Ok(html::render_html(doc).into_bytes()),
        ExportFormat::Svg => Ok(svg::render_svg(doc).into_bytes()),
        ExportFormat::Png => raster_pdf::export_png(doc, opts.scale),
        ExportFormat::Pdf => {
            let static_svg = svg::render_svg(doc);
            raster_pdf::svg_to_pdf(&static_svg)
        }
        ExportFormat::Markdown => Ok(markdown::render_markdown(doc).into_bytes()),
    }
}

pub fn export_to_file(
    doc: &ArchuraDoc,
    format: ExportFormat,
    opts: &ExportOptions,
    path: impl AsRef<Path>,
) -> Result<()> {
    let bytes = export_to_bytes(doc, format, opts)?;
    if let Some(parent) = path.as_ref().parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, bytes)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use archura_core::{
        CaptureManifest, CaptureMode, Color, DomSource, FORMAT_VERSION, Rect, Role, UiNode,
    };
    use chrono::Utc;

    fn sample_web_doc() -> ArchuraDoc {
        let manifest = CaptureManifest {
            format_version: FORMAT_VERSION.into(),
            captured_at: Utc::now(),
            os: "linux".into(),
            backend: "browser-bridge".into(),
            dom_source: DomSource::BrowserBridge {
                browser: "helium".into(),
                url: Some("https://example.com".into()),
            },
            app_name: "helium".into(),
            window_title: "Example".into(),
            original_width: 800.0,
            original_height: 400.0,
            scale_factor: 1.0,
            capture_mode: CaptureMode::ActiveWindow,
            crop_rect: None,
            notes: vec![],
        };
        let mut root = UiNode::new("root", Role::Window, Rect::new(0.0, 0.0, 800.0, 400.0));
        root.style.bg_color = Some(Color::rgb(255, 255, 255));

        let mut h1 = UiNode::new("n-1", Role::Heading, Rect::new(40.0, 40.0, 320.0, 36.0));
        h1.dom_id = Some("n-1".into());
        h1.text = Some("Hello Live DOM".into());
        h1.style.fg_color = Some(Color::rgb(20, 20, 24));
        h1.style.font_size = 24.0;
        h1.style.font_weight = 700;

        let mut icon = UiNode::new("n-2", Role::Svg, Rect::new(400.0, 40.0, 24.0, 24.0));
        icon.inline_svg = Some(
            r##"<svg viewBox="0 0 24 24"><circle cx="12" cy="12" r="10" fill="#FF004F"/></svg>"##
                .into(),
        );

        let mut secret = UiNode::new("n-3", Role::Text, Rect::new(40.0, 100.0, 260.0, 24.0));
        secret.dom_id = Some("n-3".into());
        secret.text = Some("TOKEN-9999".into());
        secret.states.redacted = true;

        root.children.push(h1);
        root.children.push(icon);
        root.children.push(secret);

        let mut doc = ArchuraDoc::new(manifest, root);
        doc.dom_html = Some(
            r#"<!DOCTYPE html><html><body><h1 data-archura-id="n-1">Hello Live DOM</h1><p data-archura-id="n-3">TOKEN-9999</p></body></html>"#.into(),
        );
        doc.font_face_css = Some(
            "@font-face { font-family: 'TestWebFont'; src: url('data:font/woff2;base64,d09GMg==') format('woff2'); }".into(),
        );
        doc
    }

    #[test]
    fn exports_pure_html_inkscape_svg_and_png_with_true_redaction() {
        let doc = sample_web_doc();
        let opts = ExportOptions::from_doc(&doc);

        // Pure HTML: keeps live DOM, strips redacted secret, zero Archura header/scripts
        let html =
            String::from_utf8(export_to_bytes(&doc, ExportFormat::Html, &opts).unwrap()).unwrap();
        assert!(html.contains("Hello Live DOM"));
        assert!(!html.contains("TOKEN-9999"));
        assert!(!html.contains("<header"));
        assert!(!html.contains("<script"));

        // Inkscape-ready SVG: real <text>, real nested vector <circle>, embedded @font-face in <defs><style>, redacted secret stripped
        let svg =
            String::from_utf8(export_to_bytes(&doc, ExportFormat::Svg, &opts).unwrap()).unwrap();
        assert!(svg.contains("<defs>"));
        assert!(svg.contains("@font-face"));
        assert!(svg.contains("TestWebFont"));
        assert!(svg.contains("<text "));
        assert!(svg.contains("Hello Live DOM"));
        assert!(svg.contains("<circle "));
        assert!(!svg.contains("TOKEN-9999"));
        assert!(!svg.contains("fill-opacity=\"0\""));

        // PNG renders cleanly
        let png = export_to_bytes(&doc, ExportFormat::Png, &opts).unwrap();
        assert_eq!(&png[0..8], &[137, 80, 78, 71, 13, 10, 26, 10]);

        // PDF renders cleanly
        let pdf = export_to_bytes(&doc, ExportFormat::Pdf, &opts).unwrap();
        assert!(pdf.starts_with(b"%PDF-"));
    }

    #[test]
    fn svg_resvg_pixel_diff_regression_against_preview() {
        use image::{Rgba, RgbaImage};

        let w = 400u32;
        let h = 240u32;
        let bg = Color::rgb(20, 21, 27);
        let card = Color::rgb(36, 40, 54);
        let accent = Color::rgb(255, 0, 79);
        let redact = Color::rgb(13, 13, 17);

        // Ground-truth pixel reference image
        let mut expected = RgbaImage::from_pixel(w, h, Rgba([bg.r, bg.g, bg.b, 255]));
        for y in 40..140 {
            for x in 40..260 {
                expected.put_pixel(x, y, Rgba([card.r, card.g, card.b, 255]));
            }
        }
        for y in 50..110 {
            for x in 300..360 {
                expected.put_pixel(x, y, Rgba([accent.r, accent.g, accent.b, 255]));
            }
        }
        for y in 170..200 {
            for x in 40..160 {
                expected.put_pixel(x, y, Rgba([redact.r, redact.g, redact.b, 255]));
            }
        }

        let manifest = CaptureManifest {
            format_version: FORMAT_VERSION.into(),
            captured_at: Utc::now(),
            os: "linux".into(),
            backend: "test".into(),
            dom_source: DomSource::BrowserBridge {
                browser: "test".into(),
                url: None,
            },
            app_name: "test".into(),
            window_title: "Pixel Diff Harness".into(),
            original_width: w as f32,
            original_height: h as f32,
            scale_factor: 1.0,
            capture_mode: CaptureMode::ActiveWindow,
            crop_rect: None,
            notes: vec![],
        };

        let mut root = UiNode::new("root", Role::Window, Rect::new(0.0, 0.0, w as f32, h as f32));
        root.style.bg_color = Some(bg);

        let mut card_node = UiNode::new("card", Role::Panel, Rect::new(40.0, 40.0, 220.0, 100.0));
        card_node.style.bg_color = Some(card);

        let mut svg_node = UiNode::new("icon", Role::Svg, Rect::new(300.0, 50.0, 60.0, 60.0));
        svg_node.inline_svg = Some(
            r##"<svg viewBox="0 0 60 60" fill="#ff004f"><rect x="0" y="0" width="60" height="60"/></svg>"##
                .into(),
        );

        let mut red_node = UiNode::new("secret", Role::Text, Rect::new(40.0, 170.0, 120.0, 30.0));
        red_node.text = Some("DO-NOT-LEAK".into());
        red_node.states.redacted = true;

        root.children.push(card_node);
        root.children.push(svg_node);
        root.children.push(red_node);

        let doc = ArchuraDoc::new(manifest, root);
        let svg_str = svg::render_svg(&doc);
        let rendered_png = raster_pdf::svg_to_png(&svg_str, 1.0).expect("resvg rasterize");
        let rendered = image::load_from_memory(&rendered_png)
            .expect("decode rendered png")
            .to_rgba8();

        assert_eq!(rendered.dimensions(), expected.dimensions());

        let mut total_abs_diff = 0u64;
        for (p_exp, p_ren) in expected.pixels().zip(rendered.pixels()) {
            total_abs_diff += (p_exp.0[0] as i32 - p_ren.0[0] as i32).unsigned_abs() as u64;
            total_abs_diff += (p_exp.0[1] as i32 - p_ren.0[1] as i32).unsigned_abs() as u64;
            total_abs_diff += (p_exp.0[2] as i32 - p_ren.0[2] as i32).unsigned_abs() as u64;
        }
        let mae = total_abs_diff as f64 / (w as f64 * h as f64 * 3.0);
        // Allow only the 1px #FF004F border around the redacted box (MAE << 2.0 / 255)
        assert!(mae < 2.0, "SVG->resvg pixel-diff MAE too high: {mae:.3}");
        assert_eq!(rendered.get_pixel(150, 90).0, [card.r, card.g, card.b, 255]);
        assert_eq!(rendered.get_pixel(330, 80).0, [accent.r, accent.g, accent.b, 255]);
        assert_eq!(rendered.get_pixel(100, 185).0, [redact.r, redact.g, redact.b, 255]);
    }

    #[test]
    fn live_audit_edge_cases_regression() {
        let manifest = CaptureManifest {
            format_version: FORMAT_VERSION.into(),
            captured_at: Utc::now(),
            os: "linux".into(),
            backend: "test".into(),
            dom_source: DomSource::Terminal {
                emulator: "kitty".into(),
            },
            app_name: "kitty".into(),
            window_title: "Edge Cases".into(),
            original_width: 400.0,
            original_height: 200.0,
            scale_factor: 1.0,
            capture_mode: CaptureMode::ActiveWindow,
            crop_rect: None,
            notes: vec![],
        };

        let mut root = UiNode::new("root", Role::Window, Rect::new(0.0, 0.0, 400.0, 200.0));
        root.style.bg_color = Some(Color::rgb(14, 17, 19));

        // 1. Adjacent styled runs on the same y-line with trailing/leading space + uninstalled CSS font stack
        let mut run1 = UiNode::new("r1", Role::Text, Rect::new(10.0, 20.0, 60.0, 16.0));
        run1.text = Some("hello ".into());
        run1.style.font_family = Some(r#"-apple-system, "NonExistentFontXYZ", sans-serif"#.into());
        run1.style.font_weight = 600;
        run1.raw_attrs
            .insert("font_variation_settings".into(), r#""wdth" 25"#.into());

        // Translucent button pill with asymmetric split-button radii (must emit <path> + fill-opacity, NEVER 8-digit hex!)
        let mut pill = UiNode::new("pill", Role::Button, Rect::new(10.0, 60.0, 92.0, 40.0));
        pill.style.bg_color = Some(Color::rgba(255, 255, 255, 26));
        pill.style.border_radius = 20.0;
        pill.raw_attrs
            .insert("border_radii".into(), "20.0,0.0,0.0,20.0".into());

        let mut run2 = UiNode::new("r2", Role::Text, Rect::new(70.0, 20.0, 60.0, 16.0));
        run2.text = Some("world".into());
        run2.style.font_family = Some(r#"-apple-system, "NonExistentFontXYZ", sans-serif"#.into());

        // 2. Circular avatar image with object-fit: cover
        let mut img = UiNode::new("avatar", Role::Image, Rect::new(200.0, 20.0, 40.0, 40.0));
        img.style.border_radius = 9999.0;
        img.raw_attrs.insert("object_fit".into(), "cover".into());
        img.source = archura_core::ContentSource::HybridImage {
            asset_id: "av1".into(),
        };

        root.children.push(pill);
        root.children.push(run1);
        root.children.push(run2);
        root.children.push(img);

        let mut doc = ArchuraDoc::new(manifest, root);
        // Valid 2x2 PNG asset
        let mut png_bytes = Vec::new();
        image::RgbaImage::from_pixel(2, 2, image::Rgba([255, 0, 79, 255]))
            .write_to(&mut std::io::Cursor::new(&mut png_bytes), image::ImageFormat::Png)
            .unwrap();
        doc.add_asset("av1", png_bytes);
        // Body text literally mentions "data:font/" — html.rs must still inject @font-face into <style>!
        doc.dom_html = Some(
            "<!DOCTYPE html><html><head><style>body{margin:0;}</style></head><body><p>data:font/ literal text</p></body></html>".into(),
        );

        let svg = svg::render_svg(&doc);
        assert!(svg.contains(r##"fill="#ffffff" fill-opacity="0.102""##));
        assert!(svg.contains(r#"<path id="pill""#), "expected asymmetric border_radii to emit SVG <path>");
        assert!(!svg.contains("#ffffff1a"), "SVG 1.1 must never emit 8-digit hex colors");
        assert!(svg.contains("font-variation-settings:&#39;wdth&#39; 25, &#39;wght&#39; 600;"));
        assert!(svg.contains(r#"clipPath id="archura-viewport""#));
        assert!(svg.contains(r#"clipPath id="clip-1""#));
        assert!(svg.contains(r#"rx="20.0" ry="20.0""#));
        assert!(svg.contains(r#"preserveAspectRatio="xMidYMid slice""#));
        assert!(svg.contains(r#"clip-path="url(#clip-1)""#));
        assert!(svg.contains(r#"xml:space="preserve""#));
        assert!(svg.contains(">hello </text>"));

        // Verify CSS linear-gradient, per-side border, and Gaussian blur filter SVG export
        let mut grad_box = UiNode::new("prog", Role::Panel, Rect::new(10.0, 200.0, 120.0, 4.0));
        grad_box.raw_attrs.insert(
            "bg_gradient".into(),
            "linear-gradient(90deg, rgb(255, 0, 51) 80%, rgb(255, 39, 145))".into(),
        );
        grad_box.raw_attrs.insert("clip_bounds".into(), "10.0,100.0,200.0,104.0".into());
        grad_box.raw_attrs.insert("clip_radii".into(), "12.0,12.0,12.0,12.0".into());
        let mut comment_line = UiNode::new("cmt", Role::Panel, Rect::new(10.0, 220.0, 300.0, 25.0));
        comment_line.raw_attrs.insert("border_side_bottom".into(), "1.0|255,255,255,51".into());
        let mut sheen = UiNode::new("sheen", Role::Panel, Rect::new(10.0, 80.0, 100.0, 40.0));
        sheen.style.bg_color = Some(Color::rgba(255, 255, 255, 13));
        sheen.raw_attrs.insert("blur_px".into(), "10.0".into());
        sheen.raw_attrs.insert("clip_bounds".into(), "10.0,100.0,100.0,40.0".into());
        sheen.raw_attrs.insert("clip_radii".into(), "20.0,20.0,20.0,20.0".into());
        doc.root.children.extend([grad_box, comment_line, sheen]);
        let svg2 = svg::render_svg(&doc);
        assert!(svg2.contains("<linearGradient id=\"grad-1\""), "expected SVG linearGradient");
        assert!(svg2.contains(r##"stop-color="#ff0033""##));
        assert!(svg2.contains(r#"fill="url(#grad-1)""#));
        assert!(svg2.contains(r#"<line id="cmt-b-bottom""#), "expected per-side bottom border <line>");
        assert!(!svg2.contains(r#"<rect id="cmt""#), "per-side border must not emit 4-sided rect");
        assert!(svg2.contains(r#"<feGaussianBlur stdDeviation="10.0"/>"#));

        // Verify outer <svg> stroke attributes, combined image+ancestor clipPaths, and named-color radial-gradient stops
        let mut stroked_svg = UiNode::new("ico", Role::Svg, Rect::new(10.0, 260.0, 24.0, 24.0));
        stroked_svg.style.opacity = 0.7;
        stroked_svg.inline_svg = Some(
            r##"<svg viewBox="0 0 24 24" fill="none" stroke="#ffffff" stroke-width="2" stroke-linecap="round"><path d="M5 12h14"/></svg>"##.into(),
        );
        let mut clipped_img = UiNode::new("thumb", Role::Image, Rect::new(10.0, 290.0, 80.0, 45.0));
        clipped_img.style.border_radius = 8.0;
        clipped_img.raw_attrs.insert("clip_bounds".into(), "10.0,290.0,60.0,45.0".into());
        clipped_img.raw_attrs.insert("clip_radii".into(), "12.0,12.0,12.0,12.0".into());
        clipped_img.source = archura_core::ContentSource::HybridImage { asset_id: "av1".into() };
        let mut rad_box = UiNode::new("rad", Role::Panel, Rect::new(100.0, 290.0, 40.0, 40.0));
        rad_box.raw_attrs.insert("bg_gradient".into(), "radial-gradient(transparent 0%, black 100%)".into());
        // Verify DOM uniform 1px border pill is inset by 0.5px so clips never slice its bottom edge,
        // while pre-centered chrome_layer borders remain untouched.
        let mut follow_pill = UiNode::new("follow", Role::Button, Rect::new(10.0, 350.0, 90.0, 36.0));
        follow_pill.style.border_color = Some(Color::rgb(29, 155, 240));
        follow_pill.style.border_width = 1.0;
        follow_pill.style.border_radius = 18.0;
        let mut chrome_border = UiNode::new("cb", Role::Panel, Rect::new(120.0, 350.0, 90.0, 36.0));
        chrome_border.style.border_color = Some(Color::rgb(53, 55, 55));
        chrome_border.style.border_width = 1.0;
        chrome_border.style.border_radius = 8.0;
        chrome_border.raw_attrs.insert("chrome_layer".into(), "1".into());
        doc.root.children.extend([stroked_svg, clipped_img, rad_box, follow_pill, chrome_border]);
        let svg3 = svg::render_svg(&doc);
        assert!(svg3.contains(r##"stroke="#ffffff" stroke-width="2" stroke-linecap="round""##), "expected outer <svg> stroke attrs preserved");
        assert!(svg3.contains(r#"opacity="0.70""#), "expected inline <svg> opacity preserved");
        assert!(svg3.contains(r#"<radialGradient id=""#), "expected named-color radial-gradient to emit <radialGradient>");
        assert!(svg3.contains(r##"stop-color="#000000" stop-opacity="0.000""##), "expected transparent first stop preserved");
        assert!(svg3.contains(r#"<g clip-path="url(#clip-"#) && svg3.contains(r#"<image id="thumb""#), "expected rounded image to keep both self and ancestor clipPath");
        assert!(svg3.contains(r#"<rect id="follow" data-role="Button" x="10.5" y="350.5" width="89.0" height="35.0" rx="17.5""#), "expected DOM pill border inset by 0.5px");
        assert!(svg3.contains(r#"<rect id="cb" data-role="Panel" x="120.0" y="350.0" width="90.0" height="36.0" rx="8.0""#), "expected pre-centered chrome_layer border un-inset");

        // On Linux with fontconfig, generic sans-serif resolves & embeds a real font binary in BOTH SVG and HTML
        #[cfg(target_os = "linux")]
        {
            assert!(svg.contains("@font-face"), "expected generic OS font @font-face in SVG");
            assert!(svg.contains("data:font/"), "expected base64 font binary in SVG");
            let html = html::render_html(&doc);
            let style_block = html
                .split("<style>")
                .nth(1)
                .and_then(|s| s.split("</style>").next())
                .unwrap_or("");
            assert!(
                style_block.contains("data:font/"),
                "expected @font-face binary injected into <style> even when body mentions data:font/"
            );

            // Verify html.rs injects local OS @font-face rules even when web @font-face is already present (without duplicating web rule)
            // and rewrites single-quoted font-family stacks emitted by escapeAttr!
            let mut run3 = UiNode::new("r3", Role::Text, Rect::new(10.0, 40.0, 60.0, 16.0));
            run3.text = Some("sq".into());
            run3.style.font_family = Some("-apple-system, 'NonExistentFontXYZ', sans-serif".into());
            doc.root.children.push(run3);
            doc.font_face_css = Some("@font-face { font-family: 'FakeWeb'; src: url('data:font/woff2;base64,AAAA'); }".into());
            doc.dom_html = Some(
                "<!DOCTYPE html><html><head><style>@font-face { font-family: 'FakeWeb'; src: url('data:font/woff2;base64,AAAA'); }\nbody{margin:0;}</style></head><body><p style=\"font-family:-apple-system, 'NonExistentFontXYZ', sans-serif;\">hi</p></body></html>".into(),
            );
            let html_with_web = html::render_html(&doc);
            assert_eq!(html_with_web.matches("FakeWeb").count(), 1, "must not duplicate existing web @font-face in HTML");
            assert!(html_with_web.contains("data:font/ttf;base64,"), "must still inject local OS @font-face alongside web @font-face");
            assert!(html_with_web.contains("font-family:'Noto Sans', -apple-system, 'NonExistentFontXYZ', sans-serif;"), "must rewrite single-quoted font-family stack");
        }

        // Markdown keeps same-line spans on one line instead of splitting into paragraphs
        let md = markdown::render_markdown(&doc);
        assert!(md.contains("hello world"), "expected joined line in md, got:\n{md}");
    }

    #[test]
    fn inkscape_text_tnum_ink_min_x_and_no_chrome_double_shift() {
        let mut doc = ArchuraDoc::new(
            CaptureManifest {
                format_version: FORMAT_VERSION.into(),
                captured_at: Utc::now(),
                os: "linux".into(),
                backend: "atspi2".into(),
                dom_source: archura_core::DomSource::Accessibility {
                    backend: "atspi2".into(),
                },
                app_name: "inkscape".into(),
                window_title: "test".into(),
                original_width: 400.0,
                original_height: 80.0,
                scale_factor: 1.0,
                capture_mode: CaptureMode::ActiveWindow,
                crop_rect: None,
                notes: vec![],
            },
            UiNode::new("root", Role::Window, Rect::new(0.0, 0.0, 400.0, 80.0)),
        );
        let mut readout = UiNode::new("num", Role::Text, Rect::new(20.0, 10.0, 80.0, 24.0));
        readout.text = Some("117,91".into());
        readout.style.font_family = Some("Adwaita Sans".into());
        readout.style.font_size = 13.333;
        readout.style.provenance = archura_core::StyleProvenance::NativeAccessibility;
        readout.raw_attrs.insert("ink_min_x".into(), "7".into());
        readout.raw_attrs.insert("tabular_nums".into(), "1".into());

        let mut chrome_lbl = UiNode::new("chr", Role::Text, Rect::new(120.0, 10.0, 100.0, 24.0));
        chrome_lbl.text = Some("Tab".into());
        chrome_lbl.style.font_size = 12.0;
        chrome_lbl.style.provenance = archura_core::StyleProvenance::NativeAccessibility;
        chrome_lbl.raw_attrs.insert("chrome_layer".into(), "1".into());
        chrome_lbl.raw_attrs.insert("ink_min_x".into(), "12".into());

        doc.assets.insert(archura_core::CHROME_ASSET_ID.into(), vec![0u8; 4]);
        doc.root.children.extend([readout, chrome_lbl]);

        let svg_out = svg::render_svg(&doc);
        assert!(svg_out.contains(r#"id="num-text""#) && (svg_out.contains(r#"x="26.63""#) || svg_out.contains(r#"x="27.25""#)), "expected ink_min_x minus first-glyph lsb applied once for native text:\n{svg_out}");
        assert!(svg_out.contains(r#"font-size="13.333""#), "expected full font-size precision");
        assert!(svg_out.contains("font-feature-settings:'tnum' 1;"), "expected OpenType tabular figures in SVG");
        assert!(svg_out.contains(r#"id="chr-text""#) && svg_out.contains(r#"x="120.00""#), "chrome_layer must ignore ink_min_x to prevent double-shift:\n{svg_out}");

        let html_out = html::render_html(&doc);
        assert!(html_out.contains("font-variant-numeric:tabular-nums;font-feature-settings:'tnum' 1;"), "expected tabular-nums in HTML");
        assert!(html_out.contains("padding-left:6.38px;") || html_out.contains("padding-left:7.00px;"), "expected ink_min_x minus lsb padding-left on native text in HTML");
        assert!(!html_out.contains("padding-left:12.0"), "chrome_layer must ignore ink_min_x in HTML");
        assert!(html_out.contains("display:flex;align-items:center;line-height:1;white-space:pre;overflow:visible;"), "expected single-line flex centering without pb=1");
        assert!(!html_out.contains("padding-bottom:1px;"), "must not regress vertical alignment with padding-bottom:1px");
    }
}
