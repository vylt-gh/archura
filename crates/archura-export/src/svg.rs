use crate::font_embed;
use archura_core::{ArchuraDoc, Color, Role, TextAlign, UiNode};
use base64::Engine as _;
use std::fmt::Write as _;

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

    // Embed real @font-face font binaries directly inside SVG <defs><style> so SVGs render
    // identically offline and on machines without the original fonts installed!
    let embedded_font_css = font_embed::build_embedded_font_css(doc);
    if !embedded_font_css.trim().is_empty() {
        let safe_css = embedded_font_css.replace("]]>", "]]]]><![CDATA[>");
        let _ = writeln!(out, "  <defs>\n    <style><![CDATA[\n{safe_css}\n    ]]></style>\n  </defs>");
    }

    let root_bg = doc
        .root
        .style
        .bg_color
        .unwrap_or(Color::rgb(20, 21, 27))
        .to_hex();
    let _ = writeln!(
        out,
        r#"  <rect id="canvas-bg" x="0" y="0" width="{w:.1}" height="{h:.1}" fill="{root_bg}"/>"#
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
        emit_chrome_text_nodes(&doc.root, &mut out);
        let _ = writeln!(out, "  </g>");
        out.push_str("</svg>\n");
        return out;
    }

    // Pure layered vector DOM mode (Browser Bridge, CDP, Firefox BiDi, Terminal, or pure AT-SPI)
    let _ = writeln!(out, r#"  <g id="dom-layers">"#);
    emit_vector_node(&doc.root, doc, true, &mut out);
    let _ = writeln!(out, "  </g>");
    out.push_str("</svg>\n");
    out
}

fn emit_vector_node(ui: &UiNode, doc: &ArchuraDoc, is_root: bool, out: &mut String) {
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

        // 1. Inline vector <svg> captured from webpage — preserve viewBox & fill so Inkscape renders icons identically!
        if let Some(ref svg_xml) = ui.inline_svg {
            let (vb_attr, fill_attr, inner) = extract_svg_parts(svg_xml);
            let _ = writeln!(
                out,
                r#"    <svg id="{id}" data-role="Svg" x="{:.1}" y="{:.1}" width="{:.1}" height="{:.1}"{vb_attr}{fill_attr} overflow="visible">{inner}</svg>"#,
                b.x, b.y, b.width, b.height
            );
            return;
        }

        // 2. Raster image / canvas / icon asset
        if let Some(asset_id) = ui.asset_id()
            && let Some(png_bytes) = doc.get_asset(asset_id)
        {
            let b64 = base64::engine::general_purpose::STANDARD.encode(png_bytes);
            let _ = writeln!(
                out,
                r#"    <image id="{id}" data-role="{role}" x="{:.1}" y="{:.1}" width="{:.1}" height="{:.1}" preserveAspectRatio="xMidYMid meet" href="data:image/png;base64,{b64}"/>"#,
                b.x, b.y, b.width, b.height
            );
            return;
        }

        // 3. Vector box background / border
        let has_fill = ui.style.bg_color.is_some();
        let has_stroke = ui.style.border_color.is_some() && ui.style.border_width > 0.0;
        if has_fill || has_stroke {
            let fill = ui
                .style
                .bg_color
                .map(Color::to_hex)
                .unwrap_or_else(|| "none".into());
            let stroke = ui
                .style
                .border_color
                .map(Color::to_hex)
                .unwrap_or_else(|| "none".into());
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
            let _ = writeln!(
                out,
                r#"    <rect id="{id}" data-role="{role}" x="{:.1}" y="{:.1}" width="{:.1}" height="{:.1}" rx="{rx:.1}" fill="{fill}" stroke="{stroke}" stroke-width="{sw:.1}"{op_attr}/>"#,
                b.x, b.y, b.width, b.height
            );
        }

        // 4. Real visible editable <text>
        if ui.children.is_empty()
            && let Some(txt) = ui.display_text()
        {
            emit_text_element(ui, txt, out);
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
        emit_vector_node(child, doc, false, out);
    }
}

fn emit_chrome_text_nodes(ui: &UiNode, out: &mut String) {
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
        emit_text_element(ui, txt, out);
    }
    for child in &ui.children {
        emit_chrome_text_nodes(child, out);
    }
}

fn emit_text_element(ui: &UiNode, txt: &str, out: &mut String) {
    let b = ui.bounds;
    let id = escape_xml(&ui.id);
    let fg = ui
        .style
        .fg_color
        .unwrap_or_else(|| {
            ui.style
                .bg_color
                .map(Color::contrasting_text)
                .unwrap_or(Color::rgb(236, 238, 245))
        })
        .to_hex();
    let fam_raw = ui.style.font_family.as_deref().unwrap_or("sans-serif");
    let fam = escape_xml(fam_raw);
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

    let (anchor, tx) = match ui.style.text_align {
        TextAlign::Center => ("middle", b.x + b.width * 0.5),
        TextAlign::Right => ("end", b.right() - 2.0),
        TextAlign::Left => ("start", b.x + if matches!(ui.role, Role::Button | Role::Input) { 6.0 } else { 0.0 }),
    };

    let lines: Vec<&str> = txt.lines().collect();
    if lines.len() <= 1 {
        let vpad = ((b.height - fs).max(0.0)) * 0.5;
        let baseline_y = b.y + vpad + (fs * ascender_ratio);
        let _ = writeln!(
            out,
            r#"    <text id="{id}-text" x="{tx:.1}" y="{baseline_y:.1}" text-anchor="{anchor}" fill="{fg}" font-family="{fam}" font-size="{fs:.1}" font-weight="{fw}"{italic_attr}{deco_attr}>{}</text>"#,
            escape_xml(txt.trim_end())
        );
    } else {
        let line_h = fs * 1.28;
        let start_y = b.y + (fs * ascender_ratio);
        let _ = write!(
            out,
            r#"    <text id="{id}-text" x="{tx:.1}" y="{start_y:.1}" text-anchor="{anchor}" fill="{fg}" font-family="{fam}" font-size="{fs:.1}" font-weight="{fw}"{italic_attr}{deco_attr}>"#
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
