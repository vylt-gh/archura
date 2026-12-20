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
    let embedded_font_css = font_embed::build_embedded_font_css(doc);

    if let Some(ref raw_html) = doc.dom_html {
        let redacted_ids: Vec<String> = doc
            .redacted_regions()
            .into_iter()
            .filter_map(|(_, dom_id)| dom_id)
            .collect();
        let mut out = apply_redactions_to_html(raw_html, &redacted_ids);
        // Inline any remaining remote http(s):// font URLs inside <style> blocks of raw HTML
        if let (Some(st_start), Some(st_end)) = (out.find("<style>"), out.find("</style>"))
            && st_start < st_end
        {
            let style_body = &out[st_start + "<style>".len()..st_end];
            if style_body.contains("@font-face")
                && (style_body.contains("http://") || style_body.contains("https://"))
            {
                let inlined = font_embed::inline_remaining_remote_font_urls(style_body);
                out.replace_range(st_start + "<style>".len()..st_end, &inlined);
            }
        }
        // Inject any locally resolved @font-face rules (e.g. JetBrainsMono Nerd Font for terminal HTML!)
        if !embedded_font_css.trim().is_empty()
            && !out.contains("data:font/")
            && let Some(idx) = out.find("<style>")
        {
            let insert_at = idx + "<style>".len();
            out.insert_str(insert_at, &format!("\n{embedded_font_css}"));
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

fn render_chrome_text(ui: &UiNode, out: &mut String) {
    let b = ui.bounds;
    if ui.states.redacted && !b.is_empty() {
        let _ = writeln!(
            out,
            "  <div class=\"n\" style=\"left:{:.1}px;top:{:.1}px;width:{:.1}px;height:{:.1}px;\"><div class=\"redacted\"></div></div>",
            b.x, b.y, b.width, b.height
        );
        return;
    }
    if !ui.is_pixel_backed()
        && ui.children.is_empty()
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
        let mut style = format!(
            "left:{:.1}px;top:{:.1}px;width:{:.1}px;height:{:.1}px;color:{};font-family:{};font-size:{:.1}px;font-weight:{};text-align:{align};",
            b.x,
            b.y,
            b.width,
            b.height,
            fg.to_css(),
            format_css_font_stack(fam),
            ui.style.font_size,
            ui.style.font_weight
        );
        if ui.style.italic {
            style.push_str("font-style:italic;");
        }
        let _ = writeln!(
            out,
            "  <div class=\"n\" data-role=\"{}\" style=\"{style}\"><p class=\"txt\">{}</p></div>",
            ui.role.label(),
            escape_xml(txt)
        );
    }
    for child in &ui.children {
        render_chrome_text(child, out);
    }
}
