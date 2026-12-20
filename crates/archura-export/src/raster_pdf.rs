use anyhow::{Context, Result, bail};
use archura_core::ArchuraDoc;
use image::codecs::png::{CompressionType, FilterType as PngFilterType, PngEncoder};
use image::{ColorType, ImageEncoder, Rgba};
use resvg::tiny_skia::{Pixmap, Transform};
use resvg::usvg;
use std::io::Cursor;
use std::process::Command;
use std::sync::OnceLock;

fn cached_usvg_font_resolver() -> &'static usvg::FontdbResolver {
    static RESOLVER: OnceLock<usvg::FontdbResolver> = OnceLock::new();
    RESOLVER.get_or_init(usvg::FontdbResolver::system)
}

fn default_installed_font() -> &'static str {
    static FONT: OnceLock<String> = OnceLock::new();
    FONT.get_or_init(|| {
        #[cfg(target_os = "linux")]
        {
            if let Ok(out) = Command::new("fc-match")
                .args(["-f", "%{family}", "sans-serif"])
                .output()
                && out.status.success()
            {
                let raw = String::from_utf8_lossy(&out.stdout);
                if let Some(fam) = raw.split(',').next().map(str::trim)
                    && !fam.is_empty()
                {
                    return fam.to_string();
                }
            }
            "Noto Sans".into()
        }
        #[cfg(target_os = "macos")]
        {
            "Helvetica Neue".into()
        }
        #[cfg(target_os = "windows")]
        {
            "Segoe UI".into()
        }
    })
}

/// Exports a pixel-identical PNG from an `ArchuraDoc`:
/// - Uses exact `__preview__` pixels directly when present (instant & 100% screen-faithful!),
///   painting any redacted DOM rectangles solidly over the pixel buffer.
/// - Falls back to rasterizing the vector SVG when no preview pixels exist.
pub fn export_png(doc: &ArchuraDoc, scale: f32) -> Result<Vec<u8>> {
    if let Some(preview_png) = doc.preview_bytes() {
        let redactions = doc.redacted_regions();
        if redactions.is_empty() && (scale - doc.manifest.scale_factor.clamp(1.0, 4.0)).abs() < 0.05 {
            return Ok(preview_png.to_vec());
        }

        let mut img = image::load_from_memory(preview_png)
            .context("failed to decode preview PNG")?
            .to_rgba8();

        if !redactions.is_empty() {
            let sx = img.width() as f32 / doc.manifest.original_width.max(1.0);
            let sy = img.height() as f32 / doc.manifest.original_height.max(1.0);
            let fill = Rgba([13, 13, 17, 255]);
            let border = Rgba([255, 0, 79, 255]);
            for (rect, _) in redactions {
                let x0 = (rect.x * sx).round().clamp(0.0, img.width() as f32) as u32;
                let y0 = (rect.y * sy).round().clamp(0.0, img.height() as f32) as u32;
                let x1 = (rect.right() * sx).round().clamp(0.0, img.width() as f32) as u32;
                let y1 = (rect.bottom() * sy).round().clamp(0.0, img.height() as f32) as u32;
                for py in y0..y1 {
                    for px in x0..x1 {
                        let is_edge = px == x0 || px + 1 == x1 || py == y0 || py + 1 == y1;
                        img.put_pixel(px, py, if is_edge { border } else { fill });
                    }
                }
            }
        }

        let base_scale = doc.manifest.scale_factor.clamp(1.0, 4.0);
        let req_scale = scale.clamp(0.5, 4.0);
        if (req_scale - base_scale).abs() >= 0.05 {
            let factor = req_scale / base_scale;
            let nw = ((img.width() as f32 * factor).round() as u32).clamp(1, 8192);
            let nh = ((img.height() as f32 * factor).round() as u32).clamp(1, 8192);
            img = image::imageops::resize(&img, nw, nh, image::imageops::FilterType::Lanczos3);
        }

        let mut buf = Cursor::new(Vec::new());
        let enc = PngEncoder::new_with_quality(&mut buf, CompressionType::Fast, PngFilterType::Sub);
        enc.write_image(img.as_raw(), img.width(), img.height(), ColorType::Rgba8.into())?;
        return Ok(buf.into_inner());
    }

    let svg_str = crate::svg::render_svg(doc);
    svg_to_png(&svg_str, scale)
}

/// Rasterizes a vector SVG document to PNG bytes at the requested scale factor.
pub fn svg_to_png(svg_str: &str, scale: f32) -> Result<Vec<u8>> {
    let mut opt = usvg::Options::default();
    opt.font_family = default_installed_font().to_string();
    let resolvers = usvg::Resolvers {
        font: cached_usvg_font_resolver(),
        ..usvg::Resolvers::default()
    };

    let tree = usvg::Tree::from_str(svg_str, &opt, &resolvers)
        .context("failed to parse generated SVG")?;
    let size = tree.size();
    let max_dim = 5120.0f32;
    let clamped_scale = scale
        .clamp(0.5, 4.0)
        .min(max_dim / size.width().max(1.0))
        .min(max_dim / size.height().max(1.0));
    let width = ((size.width() * clamped_scale).ceil() as u32).max(1);
    let height = ((size.height() * clamped_scale).ceil() as u32).max(1);

    let mut pixmap = Pixmap::new(width, height).context("failed to allocate PNG pixmap")?;
    resvg::render(
        &tree,
        Transform::from_scale(clamped_scale, clamped_scale),
        &mut pixmap.as_mut(),
    );

    pixmap.encode_png().context("failed to encode PNG")
}

/// Converts a vector SVG document directly to a crisp vector PDF.
pub fn svg_to_pdf(svg_str: &str) -> Result<Vec<u8>> {
    let mut opt = svg2pdf::usvg::Options::default();
    opt.font_family = default_installed_font().to_string();
    opt.fontdb_mut().load_system_fonts();

    let tree =
        svg2pdf::usvg::Tree::from_str(svg_str, &opt).context("failed to parse SVG for PDF")?;
    let conv_opt = svg2pdf::ConversionOptions::default();
    let page_opt = svg2pdf::PageOptions::default();

    match svg2pdf::to_pdf(&tree, conv_opt, page_opt) {
        Ok(bytes) => Ok(bytes),
        Err(err) => bail!("failed to convert SVG to PDF: {err}"),
    }
}
