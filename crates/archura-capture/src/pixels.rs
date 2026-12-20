use crate::compositor::WindowTarget;
use anyhow::{Context, Result, bail};
use archura_core::Rect;
use image::{ImageFormat, RgbaImage};
use std::io::Cursor;
use std::process::Command;

/// Captures exact full-desktop screenshot pixels.
pub fn capture_fullscreen_pixels() -> Result<RgbaImage> {
    #[cfg(target_os = "linux")]
    {
        if let Ok(img) = capture_via_spectacle(&["-b", "-n", "-f"]) {
            return Ok(img);
        }
        if let Ok(img) = capture_via_grim() {
            return Ok(img);
        }
    }
    if let Ok(monitors) = xcap::Monitor::all()
        && let Some(mon) = monitors.into_iter().next()
        && let Ok(img) = mon.capture_image()
    {
        return Ok(img);
    }
    bail!("no pixel capture backend succeeded for full screen")
}

/// Captures exact pixels of the active window (without decorations/shadow when supported).
pub fn capture_active_window_pixels() -> Result<RgbaImage> {
    #[cfg(target_os = "linux")]
    {
        if let Ok(img) = capture_via_spectacle(&["-b", "-n", "-e", "-S", "-a"]) {
            return Ok(img);
        }
        if let Ok(img) = capture_via_spectacle(&["-b", "-n", "-a"]) {
            return Ok(img);
        }
    }
    if let Ok(windows) = xcap::Window::all()
        && let Some(win) = windows.into_iter().find(|w| {
            !w.app_name()
                .unwrap_or_default()
                .to_lowercase()
                .contains("archura")
                && w.is_focused().unwrap_or(false)
        })
        && let Ok(img) = win.capture_image()
    {
        return Ok(img);
    }
    capture_fullscreen_pixels()
}

/// Captures pixels for a specific target window (matching active window or cropping desktop fallback).
pub fn capture_window_pixels(target: &WindowTarget) -> Result<RgbaImage> {
    // 1. Try direct xcap match: exact PID first, then non-Archura title substring
    if let Ok(windows) = xcap::Window::all() {
        let needle_title = target.title.to_lowercase();
        let pid_hit = if target.pid.is_some() {
            windows.iter().position(|w| w.pid().ok() == target.pid)
        } else {
            None
        };
        let title_hit = pid_hit.or_else(|| {
            if needle_title.is_empty() {
                return None;
            }
            windows.iter().position(|w| {
                !w.app_name()
                    .unwrap_or_default()
                    .to_lowercase()
                    .contains("archura")
                    && w.title()
                        .unwrap_or_default()
                        .to_lowercase()
                        .contains(&needle_title)
            })
        });
        if let Some(idx) = title_hit
            && let Ok(img) = windows[idx].capture_image()
        {
            return Ok(img);
        }
    }

    // 2. If active window on Linux, spectacle `-e -S -a` captures exact client area cleanly
    if target.active {
        #[cfg(target_os = "linux")]
        {
            if let Ok(img) = capture_via_spectacle(&["-b", "-n", "-e", "-S", "-a"]) {
                return Ok(img);
            }
            if let Ok(img) = capture_via_spectacle(&["-b", "-n", "-a"]) {
                return Ok(img);
            }
        }
    }

    // 3. Crop from full-desktop snapshot using exact compositor client_rect
    let rect = target.effective_rect();
    if !rect.is_empty()
        && let Ok(desktop) = capture_fullscreen_pixels()
    {
        return Ok(crop_image_rect(&desktop, rect, 1.0));
    }

    bail!("could not capture pixels for `{}`", target.app_class)
}

/// Crops an `RgbaImage` to `rect` (scaled by `scale`).
pub fn crop_image_rect(img: &RgbaImage, rect: Rect, scale: f32) -> RgbaImage {
    let s = scale.max(1.0);
    let x = (rect.x * s).round().clamp(0.0, img.width().saturating_sub(1) as f32) as u32;
    let y = (rect.y * s).round().clamp(0.0, img.height().saturating_sub(1) as f32) as u32;
    let w = (rect.width * s)
        .round()
        .clamp(1.0, img.width().saturating_sub(x).max(1) as f32) as u32;
    let h = (rect.height * s)
        .round()
        .clamp(1.0, img.height().saturating_sub(y).max(1) as f32) as u32;
    image::imageops::crop_imm(img, x, y, w, h).to_image()
}

/// Encodes an `RgbaImage` quickly as PNG bytes.
pub fn encode_png_fast(img: &RgbaImage) -> Result<Vec<u8>> {
    use image::codecs::png::{CompressionType, FilterType as PngFilterType, PngEncoder};
    use image::{ColorType, ImageEncoder};
    let mut buf = Cursor::new(Vec::new());
    let encoder =
        PngEncoder::new_with_quality(&mut buf, CompressionType::Fast, PngFilterType::Sub);
    encoder
        .write_image(img.as_raw(), img.width(), img.height(), ColorType::Rgba8.into())
        .context("failed to encode PNG")?;
    Ok(buf.into_inner())
}

/// Interactive region selection for CLI (`slurp` on Wayland wlroots).
pub fn select_region_cli() -> Result<Rect> {
    #[cfg(target_os = "linux")]
    {
        if let Ok(out) = Command::new("slurp").args(["-f", "%x %y %w %h"]).output()
            && out.status.success()
        {
            let txt = String::from_utf8_lossy(&out.stdout);
            let parts: Vec<f32> = txt
                .split_whitespace()
                .filter_map(|p| p.parse::<f32>().ok())
                .collect();
            if parts.len() == 4 && parts[2] > 2.0 && parts[3] > 2.0 {
                return Ok(Rect::new(parts[0], parts[1], parts[2], parts[3]));
            }
        }
    }
    bail!("interactive CLI region selector (`slurp`) unavailable; use `archura-app --region` for the built-in region overlay")
}

#[cfg(target_os = "linux")]
fn capture_via_spectacle(args: &[&str]) -> Result<RgbaImage> {
    let seq = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    let tmp = std::env::temp_dir().join(format!(
        "archura-spectacle-{}-{}.png",
        std::process::id(),
        seq
    ));
    let _ = std::fs::remove_file(&tmp);

    let status = Command::new("spectacle")
        .args(args)
        .arg("-o")
        .arg(&tmp)
        .status()
        .context("failed to execute spectacle")?;

    if !status.success() || !tmp.exists() {
        let _ = std::fs::remove_file(&tmp);
        bail!("spectacle exited with {status}");
    }

    let img = image::open(&tmp)
        .context("failed to decode spectacle png")?
        .to_rgba8();
    let _ = std::fs::remove_file(&tmp);
    Ok(img)
}

#[cfg(target_os = "linux")]
fn capture_via_grim() -> Result<RgbaImage> {
    let out = Command::new("grim")
        .arg("-")
        .output()
        .context("failed to execute grim")?;
    if !out.status.success() || out.stdout.is_empty() {
        bail!("grim failed");
    }
    let img = image::load_from_memory_with_format(&out.stdout, ImageFormat::Png)
        .context("failed to decode grim png")?
        .to_rgba8();
    Ok(img)
}
