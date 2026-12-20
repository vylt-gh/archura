use crate::font_embed;
use archura_core::{ArchuraDoc, Color, Role, TextAlign, UiNode};
use base64::Engine as _;
use std::collections::HashMap;
use std::fmt::Write as _;
use std::process::Command;
use std::sync::{Mutex, OnceLock};

/// Renders a real, layered, Inkscape/Figma-editable vector SVG from an `ArchuraDoc`:
/// - Never collapses DOM objects into a single flat image!
/// - Emits semantic `<g>`, `<rect>`, nested inline `<svg>`, `<image>` (for media/icons only),
///   and real visible editable `<text>` elements in the exact captured fonts.
pub fn render_svg(doc: &ArchuraDoc) -> String {
    let w = doc.manifest.original_width.max(1.0);
    let h = doc.manifest.original_height.max(1.0);

    let mut out = String::with_capacity(16 * 1024);
    let _ = writeln!(
        out,
        r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" viewBox="0 0 {w:.1} {h:.1}" width="{w:.0}" height="{h:.0}">"#
    );

    // Embed real @font-face font binaries, viewport clipPath, and rounded/circular image clipPaths inside <defs>
    let embedded_fonts = font_embed::build_embedded_fonts(doc);
    let mut img_clips: Vec<(String, f32, f32, f32, f32, f32)> = Vec::new();
    collect_rounded_image_clips(&doc.root, doc, &mut img_clips);

    let _ = writeln!(out, "  <defs>");
    let _ = writeln!(
        out,
        r#"    <clipPath id="archura-viewport"><rect x="0" y="0" width="{w:.1}" height="{h:.1}"/></clipPath>"#
    );
    for (clip_id, x, y, iw, ih, rx) in &img_clips {
        let _ = writeln!(
            out,
            r#"    <clipPath id="{clip_id}"><rect x="{x:.1}" y="{y:.1}" width="{iw:.1}" height="{ih:.1}" rx="{rx:.1}" ry="{rx:.1}"/></clipPath>"#
        );
    }
    if !embedded_fonts.css.trim().is_empty() {
        let safe_css = embedded_fonts.css.replace("]]>", "]]]]><![CDATA[>");
        let _ = writeln!(out, "    <style><![CDATA[\n{safe_css}\n    ]]></style>");
    }
    let _ = writeln!(out, "  </defs>");

    let root_bg_c = doc.root.style.bg_color.unwrap_or(Color::rgb(20, 21, 27));
    let (root_bg, root_bg_op) = svg_color_and_opacity(root_bg_c, "fill-opacity");
    let _ = writeln!(
        out,
        r#"  <rect id="canvas-bg" x="0" y="0" width="{w:.1}" height="{h:.1}" fill="{root_bg}"{root_bg_op}/>"#
    );

    // Hybrid AT-SPI mode: real chrome base layer (with text interiors cleanly erased) + real visible <text> on top
    if doc.has_chrome()
        && doc.dom_html.is_none()
        && let Some(chrome_png) = doc.chrome_bytes()
    {
        let b64 = base64::engine::general_purpose::STANDARD.encode(chrome_png);
        let _ = writeln!(
            out,
            r#"  <image id="chrome-layer" x="0" y="0" width="{w:.1}" height="{h:.1}" preserveAspectRatio="none" href="data:image/png;base64,{b64}"/>"#
        );
        let _ = writeln!(out, r#"  <g id="dom-text">"#);
        emit_chrome_text_nodes(&doc.root, &embedded_fonts.stack_rewrites, &mut out);
        let _ = writeln!(out, "  </g>");
        out.push_str("</svg>\n");
        return out;
    }

    // Pure layered vector DOM mode (Browser Bridge, CDP, Firefox BiDi, Terminal, or pure AT-SPI)
    let _ = writeln!(out, r#"  <g id="dom-layers" clip-path="url(#archura-viewport)">"#);
    emit_vector_node(&doc.root, doc, true, &embedded_fonts.stack_rewrites, &mut out);
    let _ = writeln!(out, "  </g>");
    out.push_str("</svg>\n");
    out
}

fn collect_rounded_image_clips(
    ui: &UiNode,
    doc: &ArchuraDoc,
    out: &mut Vec<(String, f32, f32, f32, f32, f32)>,
) {
    let b = ui.bounds;
    if !b.is_empty()
        && ui.style.border_radius > 0.5
        && !ui.states.redacted
        && ui.inline_svg.is_none()
        && let Some(aid) = ui.asset_id()
        && doc.get_asset(aid).is_some()
    {
        let rx = ui.style.border_radius.clamp(0.0, b.width.min(b.height) * 0.5);
        out.push((
            format!("img-clip-{}", escape_xml(&ui.id)),
            b.x,
            b.y,
            b.width,
            b.height,
            rx,
        ));
    }
    if let Some(cb) = ui.raw_attrs.get("clip_bounds") {
        let nums: Vec<f32> = cb.split(',').filter_map(|s| s.trim().parse().ok()).collect();
        if nums.len() == 4 && nums[2] > 0.5 && nums[3] > 0.5 {
            out.push((
                format!("txt-clip-{}", escape_xml(&ui.id)),
                nums[0],
                nums[1],
                nums[2],
                nums[3],
                0.0,
            ));
        }
    }
    for c in &ui.children {
        collect_rounded_image_clips(c, doc, out);
    }
}

fn emit_vector_node(
    ui: &UiNode,
    doc: &ArchuraDoc,
    is_root: bool,
    stack_rewrites: &HashMap<String, String>,
    out: &mut String,
) {
    let b = ui.bounds;

    if !is_root && !b.is_empty() {
        let id = escape_xml(&ui.id);
        let role = ui.role.label();

        if ui.states.redacted {
            let _ = writeln!(
                out,
                r##"    <rect id="{id}" data-role="Redacted" x="{:.1}" y="{:.1}" width="{:.1}" height="{:.1}" rx="3" fill="#0d0d11" stroke="#FF004F" stroke-width="1"/>"##,
                b.x, b.y, b.width, b.height
            );
            return;
        }

        // 1. Inline vector <svg> captured from webpage — preserve viewBox & fill and inline any remote <image href="https://...">
        if let Some(ref svg_xml) = ui.inline_svg {
            let inlined_xml = inline_remote_svg_hrefs(svg_xml);
            let (vb_attr, fill_attr, inner) = extract_svg_parts(&inlined_xml);
            let _ = writeln!(
                out,
                r#"    <svg id="{id}" data-role="Svg" x="{:.1}" y="{:.1}" width="{:.1}" height="{:.1}"{vb_attr}{fill_attr} overflow="visible">{inner}</svg>"#,
                b.x, b.y, b.width, b.height
            );
            return;
        }

        // 2. Raster image / canvas / icon asset (respecting CSS object-fit AND border-radius clipPath!)
        if let Some(asset_id) = ui.asset_id()
            && let Some(png_bytes) = doc.get_asset(asset_id)
        {
            let b64 = base64::engine::general_purpose::STANDARD.encode(png_bytes);
            let par = match ui.raw_attrs.get("object_fit").map(String::as_str) {
                Some("cover") => "xMidYMid slice",
                Some("fill") => "none",
                _ => "xMidYMid meet",
            };
            let clip_attr = if ui.style.border_radius > 0.5 {
                format!(r#" clip-path="url(#img-clip-{id})""#)
            } else {
                String::new()
            };
            let _ = writeln!(
                out,
                r#"    <image id="{id}" data-role="{role}" x="{:.1}" y="{:.1}" width="{:.1}" height="{:.1}" preserveAspectRatio="{par}"{clip_attr} href="data:image/png;base64,{b64}"/>"#,
                b.x, b.y, b.width, b.height
            );
            return;
        }

        // 3. Vector box background / border (SVG 1.1 compliant 6-digit hex + fill-opacity/stroke-opacity
        //    so Inkscape, Illustrator, Figma, and browsers all render translucent pills accurately!)
        let has_fill = ui.style.bg_color.is_some();
        let has_stroke = ui.style.border_color.is_some() && ui.style.border_width > 0.0;
        if has_fill || has_stroke {
            let (fill, fill_op) = match ui.style.bg_color {
                Some(c) => svg_color_and_opacity(c, "fill-opacity"),
                None => ("none".into(), String::new()),
            };
            let (stroke, stroke_op) = match ui.style.border_color {
                Some(c) if has_stroke => svg_color_and_opacity(c, "stroke-opacity"),
                _ => ("none".into(), String::new()),
            };
            let sw = if has_stroke {
                ui.style.border_width.max(1.0)
            } else {
                0.0
            };
            let rx = ui.style.border_radius.clamp(0.0, b.height * 0.5);
            let op_attr = if ui.style.opacity < 0.99 {
                format!(r#" opacity="{:.2}""#, ui.style.opacity)
            } else {
                String::new()
            };
            let crisp_attr = if ui.raw_attrs.get("crisp").map(String::as_str) == Some("1") {
                r#" shape-rendering="crispEdges""#
            } else {
                ""
            };
            if let Some(radii) = parse_asymmetric_radii(ui, b.width, b.height) {
                let d = rounded_rect_path(b.x, b.y, b.width, b.height, radii);
                let _ = writeln!(
                    out,
                    r#"    <path id="{id}" data-role="{role}" d="{d}" fill="{fill}"{fill_op} stroke="{stroke}"{stroke_op} stroke-width="{sw:.1}"{op_attr}{crisp_attr}/>"#
                );
            } else {
                let _ = writeln!(
                    out,
                    r#"    <rect id="{id}" data-role="{role}" x="{:.1}" y="{:.1}" width="{:.1}" height="{:.1}" rx="{rx:.1}" fill="{fill}"{fill_op} stroke="{stroke}"{stroke_op} stroke-width="{sw:.1}"{op_attr}{crisp_attr}/>"#,
                    b.x, b.y, b.width, b.height
                );
            }
        }

        // 4. Real visible editable <text>
        if ui.children.is_empty()
            && let Some(txt) = ui.display_text()
        {
            emit_text_element(ui, txt, stack_rewrites, out);
        }
    } else if is_root
        && ui.children.is_empty()
        && let Some(asset_id) = ui.asset_id()
        && let Some(png_bytes) = doc.get_asset(asset_id)
    {
        // Pure pixel fallback (app exposed zero DOM)
        let b64 = base64::engine::general_purpose::STANDARD.encode(png_bytes);
        let _ = writeln!(
            out,
            r#"    <image id="pixel-screenshot" x="0" y="0" width="{:.1}" height="{:.1}" preserveAspectRatio="none" href="data:image/png;base64,{b64}"/>"#,
            b.width, b.height
        );
        return;
    }

    for child in &ui.children {
        emit_vector_node(child, doc, false, stack_rewrites, out);
    }
}

fn emit_chrome_text_nodes(
    ui: &UiNode,
    stack_rewrites: &HashMap<String, String>,
    out: &mut String,
) {
    let b = ui.bounds;
    if ui.states.redacted && !b.is_empty() {
        let id = escape_xml(&ui.id);
        let _ = writeln!(
            out,
            r##"    <rect id="{id}" data-role="Redacted" x="{:.1}" y="{:.1}" width="{:.1}" height="{:.1}" rx="3" fill="#0d0d11" stroke="#FF004F" stroke-width="1"/>"##,
            b.x, b.y, b.width, b.height
        );
        return;
    }
    if !ui.is_pixel_backed()
        && ui.children.is_empty()
        && !b.is_empty()
        && let Some(txt) = ui.display_text()
    {
        emit_text_element(ui, txt, stack_rewrites, out);
    }
    for child in &ui.children {
        emit_chrome_text_nodes(child, stack_rewrites, out);
    }
}

fn emit_text_element(
    ui: &UiNode,
    txt: &str,
    stack_rewrites: &HashMap<String, String>,
    out: &mut String,
) {
    let b = ui.bounds;
    let id = escape_xml(&ui.id);
    let fg_c = ui.style.fg_color.unwrap_or_else(|| {
        ui.style
            .bg_color
            .map(Color::contrasting_text)
            .unwrap_or(Color::rgb(236, 238, 245))
    });
    let (fg, fg_op) = svg_color_and_opacity(fg_c, "fill-opacity");
    let fam_raw = ui.style.font_family.as_deref().unwrap_or("sans-serif");
    let fam_effective = stack_rewrites
        .get(fam_raw)
        .map(String::as_str)
        .unwrap_or(fam_raw);
    let fam = escape_xml(fam_effective);
    let fs = ui.style.font_size.clamp(8.0, 96.0);
    let fw = ui.style.font_weight;
    let ascender_ratio = font_embed::measure_ascender_ratio(fam_raw).unwrap_or(0.78);
    let italic_attr = if ui.style.italic {
        r#" font-style="italic""#
    } else {
        ""
    };
    let deco_attr = if ui.style.underline {
        r#" text-decoration="underline""#
    } else {
        ""
    };
    let stretch_attr = ui
        .raw_attrs
        .get("font_stretch")
        .filter(|s| !s.is_empty() && *s != "100%" && *s != "normal")
        .map(|s| format!(r#" font-stretch="{}""#, escape_xml(s)))
        .unwrap_or_default();
    let fvs_attr = ui
        .raw_attrs
        .get("font_variation_settings")
        .filter(|s| !s.is_empty() && *s != "normal")
        .map(|s| {
            // Normalize to single-quoted axis tags and explicitly preserve `wght` and CSS
            // `font-optical-sizing: auto` (`opsz = font_size`) so Pango/Inkscape matches
            // Chromium's exact variable-font width & weight (e.g. YouTube Marquee `wdth 25, wght 600, opsz 20`)!
            let mut full = s.replace('"', "'");
            if !full.contains("wght") && fw != 400 {
                full.push_str(&format!(", 'wght' {fw}"));
            }
            if !full.contains("opsz") {
                full.push_str(&format!(", 'opsz' {fs:.1}"));
            }
            format!(r#" style="font-variation-settings:{};""#, escape_xml(&full))
        })
        .unwrap_or_default();

    let (anchor, tx) = match ui.style.text_align {
        TextAlign::Center => ("middle", b.x + b.width * 0.5),
        TextAlign::Right => ("end", b.right() - 2.0),
        TextAlign::Left => ("start", b.x + if matches!(ui.role, Role::Button | Role::Input) { 6.0 } else { 0.0 }),
    };

    let clip_attr = if ui.raw_attrs.contains_key("clip_bounds") {
        format!(r#" clip-path="url(#txt-clip-{id})""#)
    } else {
        String::new()
    };

    let lines: Vec<&str> = txt.lines().collect();
    // Use xml:space="preserve" so leading/trailing spaces between adjacent styled runs (e.g. terminals)
    // are never collapsed by SVG parsers!
    if lines.len() <= 1 {
        let line_box = b.height.min(fs * 1.45);
        let vpad = ((b.height - line_box).max(0.0)) * 0.5;
        let baseline_y = b.y + vpad + (line_box * ascender_ratio).floor();
        let _ = writeln!(
            out,
            r#"    <text id="{id}-text" xml:space="preserve" x="{tx:.1}" y="{baseline_y:.1}" text-anchor="{anchor}" fill="{fg}"{fg_op} font-family="{fam}" font-size="{fs:.1}" font-weight="{fw}"{italic_attr}{deco_attr}{stretch_attr}{fvs_attr}{clip_attr}>{}</text>"#,
            escape_xml(txt)
        );
    } else {
        let line_h = fs * 1.28;
        let start_y = b.y + (fs * ascender_ratio);
        let _ = write!(
            out,
            r#"    <text id="{id}-text" xml:space="preserve" x="{tx:.1}" y="{start_y:.1}" text-anchor="{anchor}" fill="{fg}"{fg_op} font-family="{fam}" font-size="{fs:.1}" font-weight="{fw}"{italic_attr}{deco_attr}{stretch_attr}{fvs_attr}{clip_attr}>"#
        );
        for (idx, line) in lines.iter().enumerate() {
            let dy = if idx == 0 { 0.0 } else { line_h };
            let _ = write!(
                out,
                r#"<tspan x="{tx:.1}" dy="{dy:.1}">{}</tspan>"#,
                escape_xml(line)
            );
        }
        let _ = writeln!(out, "</text>");
    }
}

/// Preserves `viewBox` and `fill` attributes from captured inline `<svg>` while extracting inner markup
/// so nested icons scale & color accurately in Inkscape, Figma, and browsers.
fn extract_svg_parts(xml: &str) -> (String, String, String) {
    let trimmed = xml.trim();
    if let Some(gt) = trimmed.find('>')
        && trimmed.to_ascii_lowercase().starts_with("<svg")
        && let Some(end) = trimmed.to_ascii_lowercase().rfind("</svg>")
        && gt + 1 <= end
    {
        let open_tag = &trimmed[..gt];
        let vb = extract_xml_attr(open_tag, "viewBox")
            .map(|v| format!(r#" viewBox="{}""#, escape_xml(&v)))
            .unwrap_or_default();
        let fill = extract_xml_attr(open_tag, "fill")
            .map(|v| format!(r#" fill="{}""#, escape_xml(&v)))
            .unwrap_or_default();
        return (vb, fill, trimmed[gt + 1..end].to_string());
    }
    (String::new(), String::new(), trimmed.to_string())
}

fn extract_xml_attr(open_tag: &str, attr_name: &str) -> Option<String> {
    let lower = open_tag.to_ascii_lowercase();
    let needle = format!("{}=", attr_name.to_ascii_lowercase());
    let idx = lower.find(&needle)?;
    let rest = open_tag[idx + needle.len()..].trim_start();
    let quote = rest.chars().next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    let after = &rest[1..];
    let end = after.find(quote)?;
    Some(after[..end].to_string())
}

fn remote_svg_img_cache() -> &'static Mutex<HashMap<String, Option<String>>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Option<String>>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Rust-side safety net: inlines any remaining remote `href="https?://..."` inside nested `<svg>`
/// markup (e.g. avatar `<image href="https://...">` inside Reddit SVG badges) as base64 data URIs
/// so exported SVGs/PDFs are 100% self-contained with zero network dependencies or `usvg` warnings.
fn inline_remote_svg_hrefs(svg_xml: &str) -> String {
    if !svg_xml.contains("http://") && !svg_xml.contains("https://") {
        return svg_xml.to_string();
    }
    let mut out = svg_xml.to_string();
    let mut replacements: Vec<(String, String)> = Vec::new();
    let mut pos = 0usize;
    while let Some(rel) = out[pos..].find("href=") {
        let val_start = pos + rel + 5;
        let rest = &out[val_start..];
        let Some(quote) = rest.chars().next().filter(|&c| c == '"' || c == '\'') else {
            pos = val_start;
            continue;
        };
        let after = &rest[1..];
        let Some(end) = after.find(quote) else {
            break;
        };
        let raw_attr = &after[..end];
        if raw_attr.starts_with("http://") || raw_attr.starts_with("https://") {
            let unescaped_url = raw_attr.replace("&amp;", "&");
            if let Some(data_uri) = fetch_remote_image_cached(&unescaped_url) {
                replacements.push((raw_attr.to_string(), data_uri));
            }
        }
        pos = val_start + 1 + end + 1;
    }
    for (raw_attr, data_uri) in replacements {
        out = out.replace(&raw_attr, &data_uri);
    }
    out
}

fn fetch_remote_image_cached(url: &str) -> Option<String> {
    if let Ok(guard) = remote_svg_img_cache().lock()
        && let Some(cached) = guard.get(url)
    {
        return cached.clone();
    }
    let loaded = fetch_remote_image_uncached(url);
    if let Ok(mut guard) = remote_svg_img_cache().lock() {
        guard.insert(url.to_string(), loaded.clone());
    }
    loaded
}

fn fetch_remote_image_uncached(url: &str) -> Option<String> {
    let out = Command::new("curl")
        .args(["-fsSL", "--max-time", "6", url])
        .output()
        .ok()?;
    if !out.status.success() || out.stdout.is_empty() || out.stdout.len() > 10_000_000 {
        return None;
    }
    // Sniff actual magic bytes (servers like Reddit serve WebP even on `.png?auto=webp` URLs!)
    // and decode to PNG if needed so `usvg`/`resvg` + Inkscape always render cleanly.
    let bytes = &out.stdout;
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
        return Some(format!("data:image/png;base64,{b64}"));
    }
    if bytes.starts_with(b"\xff\xd8\xff") {
        let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
        return Some(format!("data:image/jpeg;base64,{b64}"));
    }
    // Transcode WebP/GIF/other formats to universal PNG via the `image` crate
    if let Ok(img) = image::load_from_memory(bytes) {
        let mut png_buf = Vec::new();
        let mut cur = std::io::Cursor::new(&mut png_buf);
        if img.write_to(&mut cur, image::ImageFormat::Png).is_ok() {
            let b64 = base64::engine::general_purpose::STANDARD.encode(&png_buf);
            return Some(format!("data:image/png;base64,{b64}"));
        }
    }
    None
}

fn parse_asymmetric_radii(ui: &UiNode, w: f32, h: f32) -> Option<[f32; 4]> {
    let raw = ui.raw_attrs.get("border_radii")?;
    let vals: Vec<f32> = raw.split(',').filter_map(|s| s.trim().parse::<f32>().ok()).collect();
    if vals.len() != 4 {
        return None;
    }
    let max_r = (w.min(h) * 0.5).max(0.0);
    let r = [
        vals[0].clamp(0.0, max_r),
        vals[1].clamp(0.0, max_r),
        vals[2].clamp(0.0, max_r),
        vals[3].clamp(0.0, max_r),
    ];
    if (r[0] - r[1]).abs() < 0.2 && (r[0] - r[2]).abs() < 0.2 && (r[0] - r[3]).abs() < 0.2 {
        return None;
    }
    Some(r)
}

/// Generates an exact SVG `<path>` for a rectangle with per-corner radii `[tl, tr, br, bl]`
/// (e.g. YouTube's split Like `20,0,0,20` and Dislike `0,20,20,0` pill buttons).
fn rounded_rect_path(x: f32, y: f32, w: f32, h: f32, [tl, tr, br, bl]: [f32; 4]) -> String {
    let x2 = x + w;
    let y2 = y + h;
    let mut d = String::with_capacity(96);
    let _ = write!(d, "M {:.1} {:.1}", x + tl, y);
    let _ = write!(d, " H {:.1}", x2 - tr);
    if tr > 0.05 {
        let _ = write!(d, " A {tr:.1} {tr:.1} 0 0 1 {x2:.1} {:.1}", y + tr);
    }
    let _ = write!(d, " V {:.1}", y2 - br);
    if br > 0.05 {
        let _ = write!(d, " A {br:.1} {br:.1} 0 0 1 {:.1} {y2:.1}", x2 - br);
    }
    let _ = write!(d, " H {:.1}", x + bl);
    if bl > 0.05 {
        let _ = write!(d, " A {bl:.1} {bl:.1} 0 0 1 {x:.1} {:.1}", y2 - bl);
    }
    let _ = write!(d, " V {:.1}", y + tl);
    if tl > 0.05 {
        let _ = write!(d, " A {tl:.1} {tl:.1} 0 0 1 {:.1} {y:.1}", x + tl);
    }
    d.push_str(" Z");
    d
}

/// Formats a `Color` as SVG 1.1 compliant 6-digit `#rrggbb` + optional `fill-opacity`/`stroke-opacity`
/// attribute (Inkscape and SVG 1.1 reject 8-digit `#rrggbbaa` hex and fall back to solid black!).
fn svg_color_and_opacity(c: Color, opacity_attr_name: &str) -> (String, String) {
    let hex = format!("#{:02x}{:02x}{:02x}", c.r, c.g, c.b);
    if c.a < 255 {
        let a = c.a as f32 / 255.0;
        (hex, format!(r#" {opacity_attr_name}="{a:.3}""#))
    } else {
        (hex, String::new())
    }
}

pub fn escape_xml(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}
