use crate::font_embed;
use crate::svg::escape_xml;
use archura_core::{ArchuraDoc, Color, Role, TextAlign, UiNode, apply_redactions_to_html};
use base64::Engine as _;
use std::fmt::Write as _;

/// Generates a pure, standalone `.html` DOM screenshot with ZERO wrapper bar, panel, or scripts:
/// - For Tier 1 (Browser Bridge / CDP / BiDi) and Tier 2A (Terminal): emits the exact live
///   HTML+CSS DOM verbatim with any redacted elements surgically stripped.
/// - For Tier 2B (AT-SPI2/AX/UIA) and Tier 3 (Pixels): emits a minimal zero-chrome `<div class="shot">`.
pub fn render_html(doc: &ArchuraDoc) -> String {
    let embedded_fonts = font_embed::build_embedded_fonts(doc);
    let embedded_font_css = embedded_fonts.css;

    if let Some(ref raw_html) = doc.dom_html {
        let redacted_ids: Vec<String> = doc
            .redacted_regions()
            .into_iter()
            .filter_map(|(_, dom_id)| dom_id)
            .collect();
        let mut out = apply_redactions_to_html(raw_html, &redacted_ids);
        // Inline any remaining remote http(s):// font URLs AND inject locally resolved @font-face rules
        // ONLY inspecting the <style> block (never matching literal "data:font/" inside document body text!)
        if let (Some(st_start), Some(st_end)) = (out.find("<style>"), out.find("</style>"))
            && st_start < st_end
        {
            let body_start = st_start + "<style>".len();
            let mut style_body = out[body_start..st_end].to_string();
            let has_web_font_face = style_body.contains("@font-face");
            if has_web_font_face
                && (style_body.contains("http://") || style_body.contains("https://"))
            {
                style_body = font_embed::inline_remaining_remote_font_urls(&style_body);
            }
            // Inject local OS @font-face rules even when web @font-face rules are already present
            // (without duplicating the web rules that `style_body` already contains).
            let inject_css = if has_web_font_face {
                &embedded_fonts.local_css
            } else {
                &embedded_font_css
            };
            if !inject_css.trim().is_empty() {
                style_body = format!("\n{inject_css}{style_body}");
            }
            out.replace_range(body_start..st_end, &style_body);
        }
        // Rewrite generic-only CSS font-family stacks so standalone HTML picks the embedded OS font
        // (matching `dom_snapshot.js`'s `escapeAttr` which leaves `'` unescaped, as well as `escape_xml`).
        for (orig_stack, rewritten_stack) in &embedded_fonts.stack_rewrites {
            let escaped_xml_orig = escape_xml(orig_stack);
            let escaped_xml_new = escape_xml(rewritten_stack);
            let escaped_attr_orig = escape_html_attr(orig_stack);
            let escaped_attr_new = escape_html_attr(rewritten_stack);
            out = out.replace(
                &format!("font-family:{escaped_attr_orig};"),
                &format!("font-family:{escaped_attr_new};"),
            );
            if escaped_xml_orig != escaped_attr_orig {
                out = out.replace(
                    &format!("font-family:{escaped_xml_orig};"),
                    &format!("font-family:{escaped_xml_new};"),
                );
            }
            if orig_stack != &escaped_attr_orig && orig_stack != &escaped_xml_orig {
                out = out.replace(
                    &format!("font-family:{orig_stack};"),
                    &format!("font-family:{rewritten_stack};"),
                );
            }
        }
        return out;
    }

    let mut content = String::new();
    if let Some(chrome_png) = doc.chrome_bytes() {
        let b64 = base64::engine::general_purpose::STANDARD.encode(chrome_png);
        let _ = writeln!(
            content,
            "  <img class=\"n img\" style=\"left:0;top:0;width:100%;height:100%;\" alt=\"\" src=\"data:image/png;base64,{b64}\"/>"
        );
        render_chrome_vectors(&doc.root, &mut content);
        render_chrome_text(&doc.root, &mut content);
    } else {
        render_dom_node(&doc.root, doc, &mut content);
    }

    let title = escape_xml(&doc.manifest.window_title);
    let stage_w = doc.manifest.original_width.round().max(1.0) as u32;
    let stage_h = doc.manifest.original_height.round().max(1.0) as u32;
    let root_bg = doc
        .root
        .style
        .bg_color
        .unwrap_or(Color::rgb(18, 19, 24))
        .to_css();
    let base_font = format_css_font_stack(
        doc.root
            .style
            .font_family
            .as_deref()
            .unwrap_or("Adwaita Sans, Noto Sans, sans-serif"),
    );

    format!(
        r##"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8"/>
<meta name="viewport" content="width=device-width, initial-scale=1"/>
<title>{title}</title>
<style>
{embedded_font_css}
  * {{ box-sizing: border-box; margin: 0; padding: 0; }}
  html, body {{
    background: {root_bg};
    font-family: {base_font};
    -webkit-font-smoothing: antialiased;
  }}
  .shot {{
    position: relative;
    width: {stage_w}px;
    height: {stage_h}px;
    background: {root_bg};
    overflow: hidden;
  }}
  .n {{ position: absolute; }}
  .txt {{
    line-height: 1.32;
    white-space: pre-wrap;
    word-break: break-word;
  }}
  .img {{
    width: 100%;
    height: 100%;
    object-fit: contain;
    display: block;
  }}
  .redacted {{
    width: 100%;
    height: 100%;
    background: #0d0d11;
    border: 1px solid #FF004F;
    border-radius: 3px;
  }}
</style>
</head>
<body>
<div class="shot">
{content}</div>
</body>
</html>
"##
    )
}

fn escape_html_attr(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn format_css_font_stack(raw: &str) -> String {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|fam| {
            let unquoted = fam.trim_matches(|c| c == '\'' || c == '"');
            let escaped = escape_xml(unquoted);
            if escaped.contains(' ') {
                format!("'{escaped}'")
            } else {
                escaped
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn render_dom_node(ui: &UiNode, doc: &ArchuraDoc, out: &mut String) {
    let b = ui.bounds;
    if !b.is_empty() {
        let mut style = format!(
            "left:{:.1}px;top:{:.1}px;width:{:.1}px;height:{:.1}px;",
            b.x, b.y, b.width, b.height
        );
        if let Some(bg) = ui.style.bg_color {
            let _ = write!(style, "background:{};", bg.to_css());
        }
        if let Some(bc) = ui.style.border_color {
            let bw = ui.style.border_width.max(1.0);
            let _ = write!(style, "border:{bw:.1}px solid {};", bc.to_css());
        }
        if ui.style.border_radius > 0.0 {
            let _ = write!(style, "border-radius:{:.1}px;", ui.style.border_radius);
        }

        if ui.states.redacted {
            let _ = writeln!(
                out,
                "  <div class=\"n\" style=\"{style}\"><div class=\"redacted\"></div></div>"
            );
            return;
        } else if let Some(ref svg_markup) = ui.inline_svg {
            let _ = writeln!(out, "  <div class=\"n\" style=\"{style}\">{svg_markup}</div>");
        } else if let Some(asset_id) = ui.asset_id()
            && let Some(png_bytes) = doc.get_asset(asset_id)
        {
            let b64 = base64::engine::general_purpose::STANDARD.encode(png_bytes);
            let alt = escape_xml(ui.display_text().unwrap_or(""));
            let _ = writeln!(
                out,
                "  <div class=\"n\" style=\"{style}overflow:hidden;\"><img class=\"img\" alt=\"{alt}\" src=\"data:image/png;base64,{b64}\"/></div>"
            );
        } else if let Some(txt) = ui.display_text()
            && ui.children.is_empty()
        {
            let fg = ui.style.fg_color.unwrap_or_else(|| {
                ui.style
                    .bg_color
                    .map(Color::contrasting_text)
                    .unwrap_or(Color::rgb(236, 238, 245))
            });
            let align = match ui.style.text_align {
                TextAlign::Center => "center",
                TextAlign::Right => "right",
                TextAlign::Left => "left",
            };
            let _ = write!(
                style,
                "color:{};font-size:{:.1}px;font-weight:{};text-align:{align};",
                fg.to_css(),
                ui.style.font_size,
                ui.style.font_weight
            );
            if let Some(ref fam) = ui.style.font_family {
                let _ = write!(style, "font-family:{};", format_css_font_stack(fam));
            }
            if ui.style.italic {
                style.push_str("font-style:italic;");
            }
            if matches!(
                ui.role,
                Role::Button | Role::Tab | Role::MenuItem | Role::Menu | Role::Input
            ) {
                style.push_str("display:flex;align-items:center;");
                match ui.style.text_align {
                    TextAlign::Center => style.push_str("justify-content:center;"),
                    TextAlign::Right => style.push_str("justify-content:flex-end;"),
                    TextAlign::Left => style.push_str("padding-left:6px;"),
                }
            }
            let _ = writeln!(
                out,
                "  <div class=\"n\" data-role=\"{}\" style=\"{style}\"><p class=\"txt\">{}</p></div>",
                ui.role.label(),
                escape_xml(txt)
            );
        } else if ui.style.bg_color.is_some() || ui.style.border_color.is_some() {
            let _ = writeln!(
                out,
                "  <div class=\"n\" data-role=\"{}\" style=\"{style}\"></div>",
                ui.role.label()
            );
        }
    }

    for child in &ui.children {
        render_dom_node(child, doc, out);
    }
}

fn render_chrome_vectors(ui: &UiNode, out: &mut String) {
    if ui.raw_attrs.get("chrome_vector").map(String::as_str) == Some("1") && !ui.bounds.is_empty() {
        let b = ui.bounds;
        if let Some(ref svg_markup) = ui.inline_svg {
            let _ = writeln!(
                out,
                "  <div class=\"n\" data-role=\"Svg\" style=\"left:{:.1}px;top:{:.1}px;width:{:.1}px;height:{:.1}px;line-height:0;pointer-events:none;\">{svg_markup}</div>",
                b.x, b.y, b.width, b.height
            );
        } else {
            let mut style = format!(
                "left:{:.1}px;top:{:.1}px;width:{:.1}px;height:{:.1}px;pointer-events:none;",
                b.x, b.y, b.width, b.height
            );
            if let Some(bg) = ui.style.bg_color {
                let _ = write!(style, "background:{};", bg.to_css());
            }
            if let Some(bc) = ui.style.border_color {
                let bw = ui.style.border_width.max(1.0);
                let _ = write!(style, "border:{bw:.1}px solid {};", bc.to_css());
            }
            if ui.style.border_radius > 0.1 {
                let _ = write!(style, "border-radius:{:.1}px;", ui.style.border_radius);
            }
            let _ = writeln!(
                out,
                "  <div class=\"n\" data-role=\"{}\" style=\"{style}\"></div>",
                ui.role.label()
            );
        }
        return;
    }
    for child in &ui.children {
        render_chrome_vectors(child, out);
    }
}

fn render_chrome_text(ui: &UiNode, out: &mut String) {
    if ui.raw_attrs.get("chrome_vector").map(String::as_str) == Some("1") {
        return;
    }
    let b = ui.bounds;
    if ui.states.redacted && !b.is_empty() {
        let _ = writeln!(
            out,
            "  <div class=\"n\" style=\"left:{:.1}px;top:{:.1}px;width:{:.1}px;height:{:.1}px;\"><div class=\"redacted\"></div></div>",
            b.x, b.y, b.width, b.height
        );
        return;
    }
    let has_own_text = ui.raw_attrs.get("has_own_text").map(String::as_str) == Some("1");
    if !ui.is_pixel_backed()
        && (ui.children.is_empty() || has_own_text)
        && let Some(txt) = ui.display_text()
        && !b.is_empty()
    {
        let fg = ui.style.fg_color.unwrap_or_else(|| {
            ui.style
                .bg_color
                .map(Color::contrasting_text)
                .unwrap_or(Color::rgb(236, 238, 245))
        });
        let align = match ui.style.text_align {
            TextAlign::Center => "center",
            TextAlign::Right => "right",
            TextAlign::Left => "left",
        };
        let fam = ui
            .style
            .font_family
            .as_deref()
            .unwrap_or("Adwaita Sans, Noto Sans, sans-serif");
        let fs = ui.style.font_size;
        let fw = ui.style.font_weight;
        let has_tnum = ui.raw_attrs.get("tabular_nums").map(String::as_str) == Some("1");
        let is_single_line = !txt.contains('\n');
        let is_chrome_layer = ui.raw_attrs.get("chrome_layer").map(String::as_str) == Some("1");
        let use_ink_metrics = is_single_line
            && !is_chrome_layer
            && ui.style.provenance != archura_core::StyleProvenance::ExactDom;
        let ink_min_x = use_ink_metrics
            .then(|| ui.raw_attrs.get("ink_min_x").and_then(|s| s.parse::<f32>().ok()))
            .flatten();
        let ink_max_x = use_ink_metrics
            .then(|| ui.raw_attrs.get("ink_max_x").and_then(|s| s.parse::<f32>().ok()))
            .flatten();
        let ink_min_y = use_ink_metrics
            .then(|| ui.raw_attrs.get("ink_min_y").and_then(|s| s.parse::<f32>().ok()))
            .flatten();
        let ink_max_y = use_ink_metrics
            .then(|| ui.raw_attrs.get("ink_max_y").and_then(|s| s.parse::<f32>().ok()))
            .flatten();
        let glyph_metrics = if ink_min_x.is_some() || ink_min_y.is_some() {
            font_embed::measure_text_glyph_metrics(fam, fw, ui.style.italic, txt, fs)
        } else {
            None
        };

        let word_xs: Option<Vec<f32>> = if use_ink_metrics {
            ui.raw_attrs.get("word_xs").and_then(|s| {
                let vals: Vec<f32> = s.split(',').filter_map(|p| p.trim().parse().ok()).collect();
                let words: Vec<&str> = txt.split(' ').collect();
                if vals.len() >= 2
                    && vals.len() == words.len()
                    && words.iter().all(|w| !w.is_empty())
                {
                    Some(vals)
                } else {
                    None
                }
            })
        } else {
            None
        };

        let mut style = if let (Some(ix), Some(iy0), Some(iy1), Some(gm)) =
            (ink_min_x, ink_min_y, ink_max_y, glyph_metrics)
        {
            let raw_tx = b.x + ix + 0.65 - gm.first_lsb_px;
            let tx = if ix <= 0.5 && b.x <= 0.5 {
                raw_tx.max(0.0)
            } else {
                raw_tx
            };
            let baseline_y = 0.5 * ((b.y + iy0 + gm.max_y_px) + (b.y + iy1 + 1.0 + gm.min_y_px));
            // In CSS `line-height:1`, Blink places the baseline at `top + (fs + asc + desc)/2`
            // (calibrated +0.25px on Linux Skia/HarfBuzz); `transform:translateZ(0)` forces crisp
            // grayscale AA matching GTK3/Qt/Inkscape instead of RGB subpixel LCD fringes.
            let top_y = baseline_y - 0.5 * (fs + gm.ascender_px + gm.descender_px) + 0.25;
            let left_anchor = if word_xs.is_some() { b.x } else { tx };
            let mut s = format!(
                "left:{left_anchor:.2}px;top:{top_y:.2}px;color:{};font-family:{};font-size:{fs:.3}px;font-weight:{fw};line-height:1;white-space:pre;overflow:visible;transform:translateZ(0);-webkit-font-smoothing:antialiased;",
                fg.to_css(),
                format_css_font_stack(fam),
            );
            if word_xs.is_none()
                && !has_tnum
                && let Some(ix1) = ink_max_x
                && gm.char_count >= 10
                && gm.ink_span_px > 40.0
            {
                let real_span = (ix1 - ix + 1.0).max(0.0);
                let delta = real_span - gm.ink_span_px;
                if delta.abs() >= 1.5 && delta.abs() <= real_span * 0.12 {
                    let ls = delta / (gm.char_count - 1) as f32;
                    let _ = write!(s, "letter-spacing:{ls:.4}px;");
                }
            }
            s
        } else {
            let mut s = format!(
                "left:{:.1}px;top:{:.1}px;width:{:.1}px;height:{:.1}px;color:{};font-family:{};font-size:{fs:.3}px;font-weight:{fw};text-align:{align};",
                b.x,
                b.y,
                b.width,
                b.height,
                fg.to_css(),
                format_css_font_stack(fam),
            );
            if is_single_line {
                s.push_str("display:flex;align-items:center;line-height:1;white-space:pre;overflow:visible;-webkit-font-smoothing:antialiased;");
                match ui.style.text_align {
                    TextAlign::Center => s.push_str("justify-content:center;"),
                    TextAlign::Right => s.push_str("justify-content:flex-end;"),
                    TextAlign::Left => {
                        if let Some(ix) = ink_min_x {
                            let lsb = glyph_metrics.map(|m| m.first_lsb_px).unwrap_or(0.0);
                            let pad = (ix - lsb).max(0.0);
                            let _ = write!(s, "padding-left:{pad:.2}px;");
                        } else if matches!(ui.role, Role::Button | Role::Input)
                            && ui.style.provenance != archura_core::StyleProvenance::ExactDom
                        {
                            s.push_str("padding-left:6px;");
                        }
                    }
                }
            }
            s
        };
        if ui.style.italic {
            style.push_str("font-style:italic;");
        }
        if has_tnum {
            style.push_str("font-variant-numeric:tabular-nums;font-feature-settings:'tnum' 1;");
        }
        if is_single_line {
            if let Some(ref wxs) = word_xs {
                let words: Vec<&str> = txt.split(' ').collect();
                let mut inner = String::new();
                for (idx, (&word, &wx_rel)) in words.iter().zip(wxs.iter()).enumerate() {
                    let w_lsb = font_embed::measure_text_glyph_metrics(
                        fam,
                        fw,
                        ui.style.italic,
                        word,
                        fs,
                    )
                    .map(|m| m.first_lsb_px)
                    .unwrap_or(0.0);
                    let dx = wx_rel + 0.65 - w_lsb;
                    let suffix = if idx + 1 < words.len() { " " } else { "" };
                    let _ = write!(
                        inner,
                        "<span style=\"position:absolute;left:{dx:.2}px;top:0;\">{}{suffix}</span>",
                        escape_xml(word)
                    );
                }
                let _ = writeln!(
                    out,
                    "  <div class=\"n\" data-role=\"{}\" style=\"{style}\">{inner}</div>",
                    ui.role.label(),
                );
            } else {
                let _ = writeln!(
                    out,
                    "  <div class=\"n\" data-role=\"{}\" style=\"{style}\">{}</div>",
                    ui.role.label(),
                    escape_xml(txt)
                );
            }
        } else {
            let _ = writeln!(
                out,
                "  <div class=\"n\" data-role=\"{}\" style=\"{style}\"><p class=\"txt\">{}</p></div>",
                ui.role.label(),
                escape_xml(txt)
            );
        }
    }
    for child in &ui.children {
        render_chrome_text(child, out);
    }
}
