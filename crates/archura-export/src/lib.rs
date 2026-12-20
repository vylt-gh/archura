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
}
