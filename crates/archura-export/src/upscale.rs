use anyhow::{Context, Result};
use archura_core::ArchuraDoc;
use image::codecs::png::{CompressionType, FilterType as PngFilterType, PngEncoder};
use image::{ColorType, ImageEncoder, RgbaImage, imageops::FilterType};
use std::io::Cursor;
use std::process::Command;
use std::sync::OnceLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpscaleEngine {
    /// Uses `realesrgan-ncnn-vulkan` if found on PATH; otherwise built-in Lanczos3 + CAS.
    Auto,
    /// Built-in pure-Rust Lanczos3 + Contrast-Adaptive Sharpening (zero external deps, crisp UI text).
    SharpUi,
    /// Explicit `realesrgan-ncnn-vulkan` neural Vulkan upscaler.
    RealEsrgan,
}

#[derive(Debug, Clone)]
pub struct UpscaleReport {
    pub engine_used: &'static str,
    pub assets_upscaled: usize,
    pub new_width: u32,
    pub new_height: u32,
}

/// Checks whether `realesrgan-ncnn-vulkan` is available on PATH (cached once per process).
pub fn has_realesrgan_vulkan() -> bool {
    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    *AVAILABLE.get_or_init(|| {
        Command::new("realesrgan-ncnn-vulkan")
            .arg("-h")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok()
    })
}

/// Upscales pixel assets inside an `ArchuraDoc` in-place (2x or 4x) and returns a summary.
/// Leaves pure semantic vector nodes untouched (they are already resolution-independent).
pub fn upscale_document_pixels(
    doc: &mut ArchuraDoc,
    factor: u32,
    engine: UpscaleEngine,
) -> Result<UpscaleReport> {
    let factor = if factor >= 4 { 4 } else { 2 };
    let mut assets_upscaled = 0usize;
    let mut last_w = doc.manifest.original_width.round().max(1.0) as u32;
    let mut last_h = doc.manifest.original_height.round().max(1.0) as u32;
    let mut engine_used = "lanczos3+cas";

    let mut actual_preview_ratio: Option<f32> = None;
    let keys: Vec<String> = doc.assets.keys().cloned().collect();
    for key in keys {
        if let Some(bytes) = doc.assets.get(&key) {
            let img = image::load_from_memory(bytes)
                .with_context(|| format!("failed to decode asset `{key}` for upscaling"))?
                .to_rgba8();
            let orig_w = img.width().max(1) as f32;

            let (upscaled, used_name) = upscale_rgba(&img, factor, engine)?;
            engine_used = used_name;
            last_w = upscaled.width();
            last_h = upscaled.height();
            if key == archura_core::PREVIEW_ASSET_ID {
                actual_preview_ratio = Some(last_w as f32 / orig_w);
            }

            let mut encoded = Cursor::new(Vec::new());
            let encoder = PngEncoder::new_with_quality(
                &mut encoded,
                CompressionType::Fast,
                PngFilterType::Sub,
            );
            encoder
                .write_image(
                    upscaled.as_raw(),
                    upscaled.width(),
                    upscaled.height(),
                    ColorType::Rgba8.into(),
                )
                .context("failed to encode upscaled PNG")?;
            doc.assets.insert(key, encoded.into_inner());
            assets_upscaled += 1;
        }
    }

    if assets_upscaled > 0 {
        let applied = actual_preview_ratio.unwrap_or(factor as f32).max(1.0);
        doc.manifest.scale_factor = (doc.manifest.scale_factor * applied).min(8.0);
    }

    Ok(UpscaleReport {
        engine_used,
        assets_upscaled,
        new_width: last_w,
        new_height: last_h,
    })
}

/// Upscales a single `RgbaImage` by `factor` (2 or 4).
pub fn upscale_rgba(
    img: &RgbaImage,
    factor: u32,
    engine: UpscaleEngine,
) -> Result<(RgbaImage, &'static str)> {
    let factor = if factor >= 4 { 4 } else { 2 };

    // Cap output dimensions at 5120px to keep memory & export time snappy on 1440p/4K screens
    let max_dim = 5120u32;
    let target_w = (img.width().saturating_mul(factor)).min(max_dim);
    let target_h = (img.height().saturating_mul(factor)).min(max_dim);
    if target_w <= img.width() && target_h <= img.height() {
        return Ok((contrast_adaptive_sharpen(img, 0.55), "cas-sharpen"));
    }

    let try_vulkan = match engine {
        UpscaleEngine::RealEsrgan => true,
        UpscaleEngine::Auto => has_realesrgan_vulkan(),
        UpscaleEngine::SharpUi => false,
    };

    if try_vulkan
        && let Ok(mut out) = run_realesrgan_vulkan(img, factor)
    {
        if out.width() > max_dim || out.height() > max_dim {
            out = image::imageops::resize(&out, target_w, target_h, FilterType::Lanczos3);
        }
        return Ok((out, "realesrgan-ncnn-vulkan"));
    }

    // Built-in pure-Rust Sharp UI Upscaler: Lanczos3 resize + Contrast-Adaptive Sharpening (CAS)
    let resized = image::imageops::resize(img, target_w, target_h, FilterType::Lanczos3);
    let sharpened = contrast_adaptive_sharpen(&resized, 0.62);
    Ok((sharpened, "lanczos3+cas"))
}

fn run_realesrgan_vulkan(img: &RgbaImage, factor: u32) -> Result<RgbaImage> {
    let pid = std::process::id();
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let in_path = std::env::temp_dir().join(format!("archura-up-in-{pid}-{ts}.png"));
    let out_path = std::env::temp_dir().join(format!("archura-up-out-{pid}-{ts}.png"));

    img.save(&in_path)?;
    let status = Command::new("realesrgan-ncnn-vulkan")
        .args(["-i"])
        .arg(&in_path)
        .args(["-o"])
        .arg(&out_path)
        .args(["-s", &factor.to_string(), "-f", "png"])
        .status();

    let _ = std::fs::remove_file(&in_path);
    let result = match status {
        Ok(s) if s.success() && out_path.exists() => {
            image::open(&out_path).map(|i| i.to_rgba8()).map_err(Into::into)
        }
        Ok(s) => anyhow::bail!("realesrgan-ncnn-vulkan exited with {s}"),
        Err(e) => Err(e.into()),
    };
    let _ = std::fs::remove_file(&out_path);
    result
}

/// AMD FidelityFX-inspired Contrast-Adaptive Sharpening (CAS):
/// sharpens local UI edges & text glyphs adaptively while avoiding halos/ringing on high-contrast borders.
/// Multi-threaded over raw RGBA slices for fast execution even on 5K captures.
fn contrast_adaptive_sharpen(img: &RgbaImage, strength: f32) -> RgbaImage {
    let (w, h) = img.dimensions();
    if w < 3 || h < 3 {
        return img.clone();
    }

    let w_usize = w as usize;
    let h_usize = h as usize;
    let stride = w_usize * 4;
    let src = img.as_raw();
    let mut dst_buf = src.to_vec();
    let peak = -1.0f32 / (8.0 - 3.0 * strength.clamp(0.0, 1.0));
    let inv255 = 1.0f32 / 255.0;

    let inner_rows = h_usize - 2;
    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .min(inner_rows.max(1));
    let rows_per_chunk = inner_rows.div_ceil(threads);

    let dst_inner = &mut dst_buf[stride..(h_usize - 1) * stride];
    std::thread::scope(|scope| {
        for (chunk_idx, out_chunk) in dst_inner.chunks_mut(rows_per_chunk * stride).enumerate() {
            let start_y = 1 + chunk_idx * rows_per_chunk;
            scope.spawn(move || {
                let chunk_rows = out_chunk.len() / stride;
                for local_y in 0..chunk_rows {
                    let y = start_y + local_y;
                    let row_off = y * stride;
                    let up_off = (y - 1) * stride;
                    let dn_off = (y + 1) * stride;
                    let out_row = &mut out_chunk[local_y * stride..(local_y + 1) * stride];

                    for x in 1..(w_usize - 1) {
                        let px = x * 4;
                        let lpx = px - 4;
                        let rpx = px + 4;
                        out_row[px + 3] = src[row_off + px + 3];

                        for ch in 0..3 {
                            let cv = src[row_off + px + ch] as f32 * inv255;
                            let nv = src[up_off + px + ch] as f32 * inv255;
                            let sv = src[dn_off + px + ch] as f32 * inv255;
                            let ev = src[row_off + rpx + ch] as f32 * inv255;
                            let wv = src[row_off + lpx + ch] as f32 * inv255;

                            let mn = cv.min(nv).min(sv).min(ev).min(wv);
                            let mx = cv.max(nv).max(sv).max(ev).max(wv);

                            let amp = ((mn.min(1.0 - mx)) / mx.max(1e-5)).clamp(0.0, 1.0).sqrt();
                            let weight = amp * peak;

                            let filtered =
                                (cv + weight * (nv + sv + ev + wv)) / (1.0 + 4.0 * weight);
                            out_row[px + ch] = (filtered.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                        }
                    }
                }
            });
        }
    });

    RgbaImage::from_raw(w, h, dst_buf).unwrap_or_else(|| img.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    #[test]
    fn sharp_ui_upscaler_doubles_dimensions() {
        let mut img = RgbaImage::from_pixel(64, 32, Rgba([20, 22, 28, 255]));
        for x in 10..50 {
            img.put_pixel(x, 16, Rgba([255, 0, 79, 255]));
        }
        let (up, engine) = upscale_rgba(&img, 2, UpscaleEngine::SharpUi).unwrap();
        assert_eq!(engine, "lanczos3+cas");
        assert_eq!(up.dimensions(), (128, 64));
    }
}
