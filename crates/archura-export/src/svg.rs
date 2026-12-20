use crate::font_embed;
use archura_core::{ArchuraDoc, Color, Role, StyleProvenance, TextAlign, UiNode};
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

    // Embed real @font-face font binaries, viewport clipPath, deduplicated rounded clipPaths,
    // CSS linear/radial gradients, and Gaussian blur filters inside <defs>
    let embedded_fonts = font_embed::build_embedded_fonts(doc);
    let mut defs = SvgDefs::default();
    collect_svg_defs(&doc.root, doc, &mut defs);

    let _ = writeln!(out, "  <defs>");
    let _ = writeln!(
        out,
        r#"    <clipPath id="archura-viewport"><rect x="0" y="0" width="{w:.1}" height="{h:.1}"/></clipPath>"#
    );
    if let Some((vx, vy, vw, vh, vr)) = parse_viewport_clip(&doc.root) {
        let _ = writeln!(
            out,
            r#"    <clipPath id="archura-web-viewport"><rect x="{vx:.1}" y="{vy:.1}" width="{vw:.1}" height="{vh:.1}" rx="{vr:.1}" ry="{vr:.1}"/></clipPath>"#
        );
    }
    for (clip_id, x, y, iw, ih, radii) in &defs.clips {
        let uniform = (radii[0] - radii[1]).abs() < 0.2
            && (radii[0] - radii[2]).abs() < 0.2
            && (radii[0] - radii[3]).abs() < 0.2;
        if uniform {
            let rx = radii[0].clamp(0.0, iw.min(*ih) * 0.5);
            let _ = writeln!(
                out,
                r#"    <clipPath id="{clip_id}"><rect x="{x:.1}" y="{y:.1}" width="{iw:.1}" height="{ih:.1}" rx="{rx:.1}" ry="{rx:.1}"/></clipPath>"#
            );
        } else {
            let max_r = (iw.min(*ih) * 0.5).max(0.0);
            let r = [
                radii[0].clamp(0.0, max_r),
                radii[1].clamp(0.0, max_r),
                radii[2].clamp(0.0, max_r),
                radii[3].clamp(0.0, max_r),
            ];
            let d = rounded_rect_path(*x, *y, *iw, *ih, r);
            let _ = writeln!(out, r#"    <clipPath id="{clip_id}"><path d="{d}"/></clipPath>"#);
        }
    }
    for grad_xml in &defs.gradient_xmls {
        let _ = writeln!(out, "    {grad_xml}");
    }
    for (fid, std_dev) in &defs.blur_filters {
        let _ = writeln!(
            out,
            r#"    <filter id="{fid}" x="-100%" y="-100%" width="300%" height="300%" color-interpolation-filters="sRGB"><feGaussianBlur stdDeviation="{std_dev:.1}"/></filter>"#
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

    // Hybrid AT-SPI mode: real chrome base layer (with text & vectorized UI/icons cleanly erased)
    // + lossless vector UI controls & SVG icons + real visible <text> on top!
    if doc.has_chrome()
        && doc.dom_html.is_none()
        && let Some(chrome_png) = doc.chrome_bytes()
    {
        let b64 = base64::engine::general_purpose::STANDARD.encode(chrome_png);
        let _ = writeln!(
            out,
            r#"  <image id="chrome-layer" x="0" y="0" width="{w:.1}" height="{h:.1}" preserveAspectRatio="none" href="data:image/png;base64,{b64}"/>"#
        );
        let _ = writeln!(out, r#"  <g id="chrome-vectors">"#);
        emit_chrome_vector_nodes(&doc.root, doc, &embedded_fonts.stack_rewrites, &defs, &mut out);
        let _ = writeln!(out, "  </g>");
        let _ = writeln!(out, r#"  <g id="dom-text">"#);
        emit_chrome_text_nodes(&doc.root, &embedded_fonts.stack_rewrites, &mut out);
        let _ = writeln!(out, "  </g>");
        out.push_str("</svg>\n");
        return out;
    }

    // Pure layered vector DOM mode (Browser Bridge, CDP, Firefox BiDi, Terminal, or pure AT-SPI)
    let _ = writeln!(out, r#"  <g id="dom-layers" clip-path="url(#archura-viewport)">"#);
    if parse_viewport_clip(&doc.root).is_some() {
        // Browser chrome + rounded content viewport mode:
        // 1) Chrome layers (`chrome_layer == "1"`) paint outside the rounded viewport clip,
        // 2) Webpage DOM nodes paint clipped cleanly inside `#archura-web-viewport` (rounded corners!),
        // 3) Chrome overlays (`chrome_overlay == "1"`, e.g. crisp 1px rounded viewport frame border) paint on top!
        for child in &doc.root.children {
            if child.raw_attrs.get("chrome_layer").map(String::as_str) == Some("1")
                && child.raw_attrs.get("chrome_overlay").map(String::as_str) != Some("1")
            {
                emit_vector_node(child, doc, false, &embedded_fonts.stack_rewrites, &defs, &mut out);
            }
        }
        let _ = writeln!(out, r#"    <g id="web-viewport" clip-path="url(#archura-web-viewport)">"#);
        for child in &doc.root.children {
            if child.raw_attrs.get("chrome_layer").map(String::as_str) != Some("1")
                && child.raw_attrs.get("chrome_overlay").map(String::as_str) != Some("1")
            {
                emit_vector_node(child, doc, false, &embedded_fonts.stack_rewrites, &defs, &mut out);
            }
        }
        let _ = writeln!(out, "    </g>");
        for child in &doc.root.children {
            if child.raw_attrs.get("chrome_overlay").map(String::as_str) == Some("1") {
                emit_vector_node(child, doc, false, &embedded_fonts.stack_rewrites, &defs, &mut out);
            }
        }
    } else {
        emit_vector_node(&doc.root, doc, true, &embedded_fonts.stack_rewrites, &defs, &mut out);
    }
    let _ = writeln!(out, "  </g>");
    out.push_str("</svg>\n");
    out
}

#[derive(Default)]
struct SvgDefs {
    clips: Vec<(String, f32, f32, f32, f32, [f32; 4])>,
    clip_map: HashMap<String, String>,
    gradient_xmls: Vec<String>,
    gradient_map: HashMap<String, String>,
    blur_filters: Vec<(String, f32)>,
    blur_map: HashMap<String, String>,
}

impl SvgDefs {
    fn register_clip(&mut self, x: f32, y: f32, w: f32, h: f32, radii: [f32; 4]) -> String {
        let key = format!(
            "{x:.1},{y:.1},{w:.1},{h:.1}|{:.1},{:.1},{:.1},{:.1}",
            radii[0], radii[1], radii[2], radii[3]
        );
        if let Some(id) = self.clip_map.get(&key) {
            return id.clone();
        }
        let id = format!("clip-{}", self.clips.len() + 1);
        self.clips.push((id.clone(), x, y, w, h, radii));
        self.clip_map.insert(key, id.clone());
        id
    }

    fn lookup_clip(&self, x: f32, y: f32, w: f32, h: f32, radii: [f32; 4]) -> Option<&str> {
        let key = format!(
            "{x:.1},{y:.1},{w:.1},{h:.1}|{:.1},{:.1},{:.1},{:.1}",
            radii[0], radii[1], radii[2], radii[3]
        );
        self.clip_map.get(&key).map(String::as_str)
    }

    fn register_gradient(&mut self, css_grad: &str) -> Option<String> {
        if let Some(id) = self.gradient_map.get(css_grad) {
            return Some(id.clone());
        }
        let id = format!("grad-{}", self.gradient_xmls.len() + 1);
        let xml = css_gradient_to_svg_def(&id, css_grad)?;
        self.gradient_xmls.push(xml);
        self.gradient_map.insert(css_grad.to_string(), id.clone());
        Some(id)
    }

    fn lookup_gradient(&self, css_grad: &str) -> Option<&str> {
        self.gradient_map.get(css_grad).map(String::as_str)
    }

    fn register_blur(&mut self, blur_px: f32) -> String {
        let key = format!("{blur_px:.1}");
        if let Some(id) = self.blur_map.get(&key) {
            return id.clone();
        }
        let id = format!("blur-{}", self.blur_filters.len() + 1);
        self.blur_filters.push((id.clone(), blur_px));
        self.blur_map.insert(key, id.clone());
        id
    }

    fn lookup_blur(&self, blur_px: f32) -> Option<&str> {
        let key = format!("{blur_px:.1}");
        self.blur_map.get(&key).map(String::as_str)
    }
}

fn parse_viewport_clip(root: &UiNode) -> Option<(f32, f32, f32, f32, f32)> {
    let raw = root.raw_attrs.get("viewport_clip")?;
    let v: Vec<f32> = raw.split(',').filter_map(|s| s.trim().parse().ok()).collect();
    if v.len() == 5 && v[2] > 1.0 && v[3] > 1.0 {
        Some((v[0], v[1], v[2], v[3], v[4].max(0.0)))
    } else {
        None
    }
}

fn parse_node_clip(ui: &UiNode) -> Option<(f32, f32, f32, f32, [f32; 4])> {
    let cb = ui.raw_attrs.get("clip_bounds")?;
    let nums: Vec<f32> = cb.split(',').filter_map(|s| s.trim().parse().ok()).collect();
    if nums.len() != 4 || nums[2] <= 0.5 || nums[3] <= 0.5 {
        return None;
    }
    let radii = ui
        .raw_attrs
        .get("clip_radii")
        .and_then(|s| {
            let rv: Vec<f32> = s.split(',').filter_map(|x| x.trim().parse().ok()).collect();
            if rv.len() == 4 {
                Some([rv[0], rv[1], rv[2], rv[3]])
            } else {
                None
            }
        })
        .unwrap_or([0.0; 4]);
    Some((nums[0], nums[1], nums[2], nums[3], radii))
}

fn collect_svg_defs(ui: &UiNode, doc: &ArchuraDoc, defs: &mut SvgDefs) {
    let b = ui.bounds;
    if !b.is_empty()
        && ui.style.border_radius > 0.5
        && !ui.states.redacted
        && ui.inline_svg.is_none()
        && let Some(aid) = ui.asset_id()
        && doc.get_asset(aid).is_some()
    {
        let radii = parse_all_radii(ui, b.width, b.height);
        defs.register_clip(b.x, b.y, b.width, b.height, radii);
    }
    if let Some((x, y, w, h, radii)) = parse_node_clip(ui) {
        defs.register_clip(x, y, w, h, radii);
    }
    if let Some(grad) = ui.raw_attrs.get("bg_gradient") {
        defs.register_gradient(grad);
    }
    if let Some(sgrad) = ui.raw_attrs.get("stroke_gradient") {
        defs.register_gradient(sgrad);
    }
    if let Some(blur_px) = ui
        .raw_attrs
        .get("blur_px")
        .and_then(|s| s.parse::<f32>().ok())
        && blur_px > 0.1
    {
        defs.register_blur(blur_px);
    }
    for c in &ui.children {
        collect_svg_defs(c, doc, defs);
    }
}

fn emit_vector_node(
    ui: &UiNode,
    doc: &ArchuraDoc,
    is_root: bool,
    stack_rewrites: &HashMap<String, String>,
    defs: &SvgDefs,
    out: &mut String,
) {
    let b = ui.bounds;

    if !is_root && !b.is_empty() {
        let id = escape_xml(&ui.id);
        let role = ui.role.label();
        let node_clip_id = parse_node_clip(ui).and_then(|(x, y, w, h, r)| defs.lookup_clip(x, y, w, h, r));
        let node_clip_attr = node_clip_id
            .map(|cid| format!(r#" clip-path="url(#{cid})""#))
            .unwrap_or_default();

        // Multi-window composite layer: wrap each window (and its background + DOM) in a clipped <g>
        // so Inkscape/browsers keep every window neatly grouped and strictly clipped to its rect!
        if ui.raw_attrs.get("composite_window").map(String::as_str) == Some("1")
            && !ui.children.is_empty()
        {
            let _ = writeln!(out, r#"    <g id="{id}"{node_clip_attr}>"#);
            for child in &ui.children {
                emit_vector_node(child, doc, false, stack_rewrites, defs, out);
            }
            let _ = writeln!(out, "    </g>");
            return;
        }

        if ui.states.redacted {
            let _ = writeln!(
                out,
                r##"    <rect id="{id}" data-role="Redacted" x="{:.1}" y="{:.1}" width="{:.1}" height="{:.1}" rx="3" fill="#0d0d11" stroke="#FF004F" stroke-width="1"/>"##,
                b.x, b.y, b.width, b.height
            );
            return;
        }

        // 1. Inline vector <svg> captured from webpage — preserve viewBox, fill, stroke, opacity,
        //    preserveAspectRatio, and inline any remote <image href="https://...">
        if let Some(ref svg_xml) = ui.inline_svg {
            let inlined_xml = inline_remote_svg_hrefs(svg_xml);
            let (outer_attrs, has_opacity, inner) = extract_svg_parts(&inlined_xml);
            let op_attr = if !has_opacity && ui.style.opacity < 0.99 {
                format!(r#" opacity="{:.2}""#, ui.style.opacity)
            } else {
                String::new()
            };
            let _ = writeln!(
                out,
                r#"    <svg id="{id}" data-role="Svg" x="{:.1}" y="{:.1}" width="{:.1}" height="{:.1}"{outer_attrs}{op_attr}{node_clip_attr} overflow="visible">{inner}</svg>"#,
                b.x, b.y, b.width, b.height
            );
            return;
        }

        // 2. Raster image / canvas / icon asset (respecting CSS object-fit, per-corner border-radius,
        //    AND ancestor rounded clipPath!)
        if let Some(asset_id) = ui.asset_id()
            && let Some(png_bytes) = doc.get_asset(asset_id)
        {
            let b64 = base64::engine::general_purpose::STANDARD.encode(png_bytes);
            let par = match ui.raw_attrs.get("object_fit").map(String::as_str) {
                Some("cover") => "xMidYMid slice",
                Some("fill") => "none",
                _ => "xMidYMid meet",
            };
            let self_clip_id = if ui.style.border_radius > 0.5 {
                let radii = parse_all_radii(ui, b.width, b.height);
                defs.lookup_clip(b.x, b.y, b.width, b.height, radii)
            } else {
                None
            };
            if let Some(scid) = self_clip_id
                && !node_clip_attr.is_empty()
                && node_clip_id != Some(scid)
            {
                let _ = writeln!(out, "    <g{node_clip_attr}>");
                let _ = writeln!(
                    out,
                    r#"    <image id="{id}" data-role="{role}" x="{:.1}" y="{:.1}" width="{:.1}" height="{:.1}" preserveAspectRatio="{par}" clip-path="url(#{scid})" href="data:image/png;base64,{b64}"/>"#,
                    b.x, b.y, b.width, b.height
                );
                let _ = writeln!(out, "    </g>");
            } else {
                let img_clip_attr = self_clip_id
                    .map(|cid| format!(r#" clip-path="url(#{cid})""#))
                    .unwrap_or_else(|| node_clip_attr.clone());
                let _ = writeln!(
                    out,
                    r#"    <image id="{id}" data-role="{role}" x="{:.1}" y="{:.1}" width="{:.1}" height="{:.1}" preserveAspectRatio="{par}"{img_clip_attr} href="data:image/png;base64,{b64}"/>"#,
                    b.x, b.y, b.width, b.height
                );
            }
            return;
        }

        // 3. Vector box background / gradient / gradient-stroke / blur / uniform or per-side borders
        let grad_id = ui
            .raw_attrs
            .get("bg_gradient")
            .and_then(|g| defs.lookup_gradient(g));
        let stroke_grad_id = ui
            .raw_attrs
            .get("stroke_gradient")
            .and_then(|g| defs.lookup_gradient(g));
        let blur_id = ui
            .raw_attrs
            .get("blur_px")
            .and_then(|s| s.parse::<f32>().ok())
            .filter(|&v| v > 0.1)
            .and_then(|v| defs.lookup_blur(v));
        let side_borders = parse_border_sides(ui);
        let has_fill = ui.style.bg_color.is_some() || grad_id.is_some();
        let has_uniform_stroke =
            (ui.style.border_color.is_some() && ui.style.border_width > 0.0) || stroke_grad_id.is_some();
        if has_fill || has_uniform_stroke || !side_borders.is_empty() {
            let (fill, fill_op) = if let Some(gid) = grad_id {
                (format!("url(#{gid})"), String::new())
            } else {
                match ui.style.bg_color {
                    Some(c) => svg_color_and_opacity(c, "fill-opacity"),
                    None => ("none".into(), String::new()),
                }
            };
            let (stroke, stroke_op) = if let Some(sgid) = stroke_grad_id {
                (format!("url(#{sgid})"), String::new())
            } else {
                match ui.style.border_color {
                    Some(c) if has_uniform_stroke => svg_color_and_opacity(c, "stroke-opacity"),
                    _ => ("none".into(), String::new()),
                }
            };
            let sw = if stroke_grad_id.is_some() {
                ui.raw_attrs
                    .get("stroke_gradient_width")
                    .and_then(|s| s.parse::<f32>().ok())
                    .unwrap_or(1.0)
                    .max(0.5)
            } else if has_uniform_stroke {
                ui.style.border_width.max(1.0)
            } else {
                0.0
            };
            let rx = ui.style.border_radius.clamp(0.0, b.width.min(b.height) * 0.5);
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
            let filter_attr = blur_id
                .map(|fid| format!(r#" filter="url(#{fid})""#))
                .unwrap_or_default();

            // When a node has BOTH `filter: blur(...)` AND a rounded `clipPath` (e.g. YouTube's
            // `<yt-light-shape>` pill sheen), wrap the blurred shape in `<g clip-path="...">` so
            // SVG applies the clip AFTER the Gaussian blur (matching CSS `overflow:hidden` on parent)!
            let wrap_blur_clip = blur_id.is_some() && !node_clip_attr.is_empty();
            let shape_clip_attr = if wrap_blur_clip { "" } else { &node_clip_attr };

            if has_fill || has_uniform_stroke {
                if wrap_blur_clip {
                    let _ = writeln!(out, "    <g{node_clip_attr}>");
                }
                // In CSS, borders sit strictly INSIDE the border-box [x, y, w, h], whereas SVG
                // strokes center on the perimeter (half inside, half outside). Inset DOM borders
                // (and hollow gradient-border rims) by `sw * 0.5` so ancestor overflow/clipPaths
                // never slice off the outer half of a 1px bottom/top/side edge!
                // (`chrome_layer == "1"` borders are already pre-centered by `chrome_vector.rs`/`lib.rs`.)
                let is_pre_centered_chrome =
                    ui.raw_attrs.get("chrome_layer").map(String::as_str) == Some("1");
                let inset_stroke = has_uniform_stroke && !is_pre_centered_chrome;
                let (bx, by, bw, bh, brx, ins) = if inset_stroke {
                    let ins = sw * 0.5;
                    (
                        b.x + ins,
                        b.y + ins,
                        (b.width - sw).max(0.5),
                        (b.height - sw).max(0.5),
                        if rx > 0.5 { (rx - ins).max(0.0) } else { 0.0 },
                        ins,
                    )
                } else {
                    (b.x, b.y, b.width, b.height, rx, 0.0)
                };
                if let Some(mut radii) = parse_asymmetric_radii(ui, bw, bh) {
                    if ins > 0.0 {
                        for r in &mut radii {
                            if *r > 0.5 {
                                *r = (*r - ins).max(0.0);
                            }
                        }
                    }
                    let d = rounded_rect_path(bx, by, bw, bh, radii);
                    let _ = writeln!(
                        out,
                        r#"    <path id="{id}" data-role="{role}" d="{d}" fill="{fill}"{fill_op} stroke="{stroke}"{stroke_op} stroke-width="{sw:.1}"{op_attr}{crisp_attr}{filter_attr}{shape_clip_attr}/>"#
                    );
                } else {
                    let _ = writeln!(
                        out,
                        r#"    <rect id="{id}" data-role="{role}" x="{bx:.1}" y="{by:.1}" width="{bw:.1}" height="{bh:.1}" rx="{brx:.1}" fill="{fill}"{fill_op} stroke="{stroke}"{stroke_op} stroke-width="{sw:.1}"{op_attr}{crisp_attr}{filter_attr}{shape_clip_attr}/>"#
                    );
                }
                if wrap_blur_clip {
                    let _ = writeln!(out, "    </g>");
                }
            }

            // Emit per-side borders: if the box has rounded corners (e.g. YouTube's search bar with
            // `border-radius: 40px 0 0 40px` and `top + left + bottom` borders), trace exact curved
            // SVG `<path>` arcs along the active sides instead of sharp 90-degree `<line>`s!
            if !side_borders.is_empty() {
                let corner_radii = parse_all_radii(ui, b.width, b.height);
                let has_rounding = corner_radii.iter().any(|&r| r > 0.5);
                let uniform_sides = side_borders
                    .iter()
                    .all(|&(_, w, c)| (w - side_borders[0].1).abs() < 0.15 && c == side_borders[0].2);
                if has_rounding && uniform_sides {
                    let (_, bw_s, col_s) = side_borders[0];
                    let has_top = side_borders.iter().any(|s| s.0 == "top");
                    let has_right = side_borders.iter().any(|s| s.0 == "right");
                    let has_bottom = side_borders.iter().any(|s| s.0 == "bottom");
                    let has_left = side_borders.iter().any(|s| s.0 == "left");
                    let half = bw_s * 0.5;
                    let d = partial_rounded_border_path(
                        b.x + half,
                        b.y + half,
                        (b.width - bw_s).max(0.5),
                        (b.height - bw_s).max(0.5),
                        corner_radii,
                        has_top,
                        has_right,
                        has_bottom,
                        has_left,
                    );
                    if !d.is_empty() {
                        let (sc, sop) = svg_color_and_opacity(col_s, "stroke-opacity");
                        let _ = writeln!(
                            out,
                            r#"    <path id="{id}-border" d="{d}" fill="none" stroke="{sc}"{sop} stroke-width="{bw_s:.1}"{op_attr}{node_clip_attr}/>"#
                        );
                    }
                } else {
                    for (side, bw_s, col_s) in side_borders {
                        let (sc, sop) = svg_color_and_opacity(col_s, "stroke-opacity");
                        let half = bw_s * 0.5;
                        if has_rounding {
                            let d = single_side_rounded_border_path(
                                b.x + half,
                                b.y + half,
                                (b.width - bw_s).max(0.5),
                                (b.height - bw_s).max(0.5),
                                corner_radii,
                                side,
                            );
                            if !d.is_empty() {
                                let _ = writeln!(
                                    out,
                                    r#"    <path id="{id}-b-{side}" d="{d}" fill="none" stroke="{sc}"{sop} stroke-width="{bw_s:.1}"{op_attr}{node_clip_attr}/>"#
                                );
                            }
                            continue;
                        }
                        let (x1, y1, x2, y2) = match side {
                            "top" => (b.x, b.y + half, b.right(), b.y + half),
                            "bottom" => (b.x, b.bottom() - half, b.right(), b.bottom() - half),
                            "left" => (b.x + half, b.y, b.x + half, b.bottom()),
                            "right" => (b.right() - half, b.y, b.right() - half, b.bottom()),
                            _ => continue,
                        };
                        let _ = writeln!(
                            out,
                            r#"    <line id="{id}-b-{side}" x1="{x1:.1}" y1="{y1:.1}" x2="{x2:.1}" y2="{y2:.1}" stroke="{sc}"{sop} stroke-width="{bw_s:.1}"{op_attr}{node_clip_attr}/>"#
                        );
                    }
                }
            }
        }

        // 4. Real visible editable <text>
        if ui.children.is_empty()
            && let Some(txt) = ui.display_text()
        {
            emit_text_element(ui, txt, stack_rewrites, Some(defs), out);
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
        emit_vector_node(child, doc, false, stack_rewrites, defs, out);
    }
}

fn emit_chrome_vector_nodes(
    ui: &UiNode,
    doc: &ArchuraDoc,
    stack_rewrites: &HashMap<String, String>,
    defs: &SvgDefs,
    out: &mut String,
) {
    if ui.raw_attrs.get("chrome_vector").map(String::as_str) == Some("1") {
        emit_vector_node(ui, doc, false, stack_rewrites, defs, out);
        return;
    }
    for child in &ui.children {
        emit_chrome_vector_nodes(child, doc, stack_rewrites, defs, out);
    }
}

fn emit_chrome_text_nodes(
    ui: &UiNode,
    stack_rewrites: &HashMap<String, String>,
    out: &mut String,
) {
    if ui.raw_attrs.get("chrome_vector").map(String::as_str) == Some("1") {
        return;
    }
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
    let has_own_text = ui.raw_attrs.get("has_own_text").map(String::as_str) == Some("1");
    if !ui.is_pixel_backed()
        && (ui.children.is_empty() || has_own_text)
        && !b.is_empty()
        && let Some(txt) = ui.display_text()
    {
        emit_text_element(ui, txt, stack_rewrites, None, out);
    }
    for child in &ui.children {
        emit_chrome_text_nodes(child, stack_rewrites, out);
    }
}

fn emit_text_element(
    ui: &UiNode,
    txt: &str,
    stack_rewrites: &HashMap<String, String>,
    defs: Option<&SvgDefs>,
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
    let fs = ui.style.font_size.clamp(1.0, 500.0);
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
    let has_tnum = ui.raw_attrs.get("tabular_nums").map(String::as_str) == Some("1");
    let tnum_css = if has_tnum {
        "font-feature-settings:'tnum' 1;"
    } else {
        ""
    };
    let fvs_attr = if let Some(s) = ui
        .raw_attrs
        .get("font_variation_settings")
        .filter(|s| !s.is_empty() && *s != "normal")
    {
        // Always explicitly preserve `wght` (even 400!) and CSS `font-optical-sizing: auto`
        // (only when the font actually exposes an `opsz` axis!) so Pango/Inkscape never drops
        // variable fonts (e.g. X's `CHRP` axis or YouTube Marquee) down to their thinnest master weight!
        let mut full = s.replace('"', "'");
        if !full.contains("wght") {
            full.push_str(&format!(", 'wght' {fw}"));
        }
        if !full.contains("opsz")
            && let Some(axes) = font_embed::font_var_axes(fam_effective)
            && let Some((min_opsz, max_opsz)) = axes.opsz_range
        {
            let opsz = fs.clamp(min_opsz, max_opsz);
            full.push_str(&format!(", 'opsz' {opsz:.1}"));
        }
        format!(r#" style="font-variation-settings:{};{tnum_css}""#, escape_xml(&full))
    } else if let Some(axes) = font_embed::font_var_axes(fam_effective) {
        // Inkscape 1.4.x ignores `font-weight: 500` on variable `wght` fonts (like Roboto webfont)
        // and defaults variable `opsz` fonts (like Adwaita Sans) to Display `opsz=32` unless
        // `font-variation-settings` is explicitly emitted!
        let mut parts: Vec<String> = Vec::new();
        if axes.has_wght && (fw != 400 || axes.opsz_range.is_some()) {
            parts.push(format!("'wght' {fw}"));
        }
        if let Some((min_opsz, max_opsz)) = axes.opsz_range {
            let opsz = fs.clamp(min_opsz, max_opsz);
            parts.push(format!("'opsz' {opsz:.1}"));
        }
        if parts.is_empty() && tnum_css.is_empty() {
            String::new()
        } else if parts.is_empty() {
            format!(r#" style="{tnum_css}""#)
        } else {
            format!(r#" style="font-variation-settings:{};{tnum_css}""#, parts.join(", "))
        }
    } else if !tnum_css.is_empty() {
        format!(r#" style="{tnum_css}""#)
    } else {
        String::new()
    };

    let is_chrome_layer = ui.raw_attrs.get("chrome_layer").map(String::as_str) == Some("1");
    let use_ink_metrics = ui.style.provenance != StyleProvenance::ExactDom && !is_chrome_layer;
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

    let lines: Vec<&str> = txt.lines().collect();
    let single_line = lines.len() <= 1;
    let glyph_metrics = if single_line && (ink_min_x.is_some() || ink_min_y.is_some()) {
        font_embed::measure_text_glyph_metrics(fam_effective, fw, ui.style.italic, txt, fs)
    } else {
        None
    };

    let (anchor, tx) = if let Some(ix) = ink_min_x
        && single_line
    {
        // `ink_min_x` is the first strong-core ink column; subtract the first glyph's left
        // sidebearing (clamped at `b.x` when text is flush at the window's x=0 edge) so the
        // outline lands on the exact measured pixel column!
        let lsb = glyph_metrics.map(|m| m.first_lsb_px).unwrap_or(0.0);
        // Core ink pixel `ix` covers [ix, ix+1]; outline edge sits ~0.25px into the first core pixel.
        let raw_tx = b.x + ix + 0.25 - lsb;
        let clamped_tx = if ix <= 0.5 && b.x <= 0.5 {
            raw_tx.max(0.0)
        } else {
            raw_tx
        };
        ("start", clamped_tx)
    } else {
        match ui.style.text_align {
            TextAlign::Center => ("middle", b.x + b.width * 0.5),
            TextAlign::Right => ("end", b.right() - 2.0),
            TextAlign::Left => (
                "start",
                b.x + if matches!(ui.role, Role::Button | Role::Input)
                    && ui.style.provenance != StyleProvenance::ExactDom
                {
                    6.0
                } else {
                    0.0
                },
            ),
        }
    };

    let word_xs: Option<Vec<f32>> = if single_line && use_ink_metrics {
        ui.raw_attrs.get("word_xs").and_then(|s| {
            let vals: Vec<f32> = s.split(',').filter_map(|p| p.trim().parse().ok()).collect();
            let words: Vec<&str> = txt.split(' ').collect();
            if vals.len() >= 2 && vals.len() == words.len() && words.iter().all(|w| !w.is_empty()) {
                Some(vals)
            } else {
                None
            }
        })
    } else {
        None
    };

    let letter_spacing_attr = if single_line
        && word_xs.is_none()
        && !has_tnum
        && let (Some(ix0), Some(ix1), Some(gm)) = (ink_min_x, ink_max_x, glyph_metrics)
        && gm.char_count >= 10
        && gm.ink_span_px > 40.0
    {
        // Compensate for FreeType hintslight integer advances vs unhinted SVG glyph advances on
        // longer UI strings so start, middle, and end stay locked to the real screenshot!
        let real_span = (ix1 - ix0 + 1.0).max(0.0);
        let delta = real_span - gm.ink_span_px;
        if delta.abs() >= 1.5 && delta.abs() <= real_span * 0.12 {
            let ls = delta / (gm.char_count - 1) as f32;
            format!(r#" letter-spacing="{ls:.4}""#)
        } else {
            String::new()
        }
    } else {
        String::new()
    };

    let clip_attr = defs
        .and_then(|d| {
            parse_node_clip(ui).and_then(|(x, y, w, h, r)| d.lookup_clip(x, y, w, h, r))
        })
        .map(|cid| format!(r#" clip-path="url(#{cid})""#))
        .unwrap_or_default();

    // Use xml:space="preserve" so leading/trailing spaces between adjacent styled runs (e.g. terminals)
    // are never collapsed by SVG parsers!
    if single_line {
        let baseline_y = if let (Some(iy0), Some(iy1), Some(gm)) = (ink_min_y, ink_max_y, glyph_metrics) {
            // Exact sub-pixel baseline derived from measured strong-core screen ink rows [iy0..=iy1]
            // and true TTF glyph outline bounds [min_y_px..=max_y_px].
            let y_from_top = b.y + iy0 + gm.max_y_px;
            let y_from_bot = b.y + iy1 + 1.0 + gm.min_y_px;
            0.5 * (y_from_top + y_from_bot)
        } else if ui.style.provenance == StyleProvenance::ExactDom || is_chrome_layer {
            let line_box = b.height.min(fs * 1.45);
            let vpad = ((b.height - line_box).max(0.0)) * 0.5;
            b.y + vpad + (line_box * ascender_ratio).floor()
        } else {
            b.y + (b.height * 0.5 + fs * 0.37).round()
        };
        if let Some(ref wxs) = word_xs {
            // Single editable `<text>` with exact per-word `<tspan x="...">` anchors matching the
            // real hinted screen positions of every word (eliminates mid-sentence hinting drift!).
            let words: Vec<&str> = txt.split(' ').collect();
            let _ = write!(
                out,
                r#"    <text id="{id}-text" xml:space="preserve" y="{baseline_y:.2}" text-anchor="start" fill="{fg}"{fg_op} font-family="{fam}" font-size="{fs:.3}" font-weight="{fw}"{italic_attr}{deco_attr}{stretch_attr}{fvs_attr}{clip_attr}>"#
            );
            for (idx, (&word, &wx_rel)) in words.iter().zip(wxs.iter()).enumerate() {
                let w_lsb = font_embed::measure_text_glyph_metrics(
                    fam_effective,
                    fw,
                    ui.style.italic,
                    word,
                    fs,
                )
                .map(|m| m.first_lsb_px)
                .unwrap_or(0.0);
                let wx = b.x + wx_rel + 0.25 - w_lsb;
                let suffix = if idx + 1 < words.len() { " " } else { "" };
                let _ = write!(
                    out,
                    r#"<tspan x="{wx:.2}">{}{suffix}</tspan>"#,
                    escape_xml(word)
                );
            }
            let _ = writeln!(out, "</text>");
        } else if let Some(split_idx) = ui
            .raw_attrs
            .get("url_domain_end")
            .and_then(|s| s.parse::<usize>().ok())
            && split_idx > 0
            && split_idx < txt.len()
            && txt.is_char_boundary(split_idx)
            && let Some(dim_hex) = ui.raw_attrs.get("url_path_color")
        {
            let dom_part = escape_xml(&txt[..split_idx]);
            let path_part = escape_xml(&txt[split_idx..]);
            let dim = escape_xml(dim_hex);
            let _ = writeln!(
                out,
                r#"    <text id="{id}-text" xml:space="preserve" x="{tx:.2}" y="{baseline_y:.2}" text-anchor="{anchor}" fill="{fg}"{fg_op} font-family="{fam}" font-size="{fs:.3}" font-weight="{fw}"{italic_attr}{deco_attr}{stretch_attr}{letter_spacing_attr}{fvs_attr}{clip_attr}>{dom_part}<tspan fill="{dim}">{path_part}</tspan></text>"#
            );
        } else {
            let _ = writeln!(
                out,
                r#"    <text id="{id}-text" xml:space="preserve" x="{tx:.2}" y="{baseline_y:.2}" text-anchor="{anchor}" fill="{fg}"{fg_op} font-family="{fam}" font-size="{fs:.3}" font-weight="{fw}"{italic_attr}{deco_attr}{stretch_attr}{letter_spacing_attr}{fvs_attr}{clip_attr}>{}</text>"#,
                escape_xml(txt)
            );
        }
    } else {
        let line_h = fs * 1.28;
        let start_y = b.y + (fs * ascender_ratio);
        let _ = write!(
            out,
            r#"    <text id="{id}-text" xml:space="preserve" x="{tx:.1}" y="{start_y:.1}" text-anchor="{anchor}" fill="{fg}"{fg_op} font-family="{fam}" font-size="{fs:.3}" font-weight="{fw}"{italic_attr}{deco_attr}{stretch_attr}{fvs_attr}{clip_attr}>"#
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

/// Preserves `viewBox`, `fill`, stroke attributes, `preserveAspectRatio`, and `opacity` from
/// captured inline `<svg>` while extracting inner markup so nested icons scale & color accurately
/// in Inkscape, Figma, and browsers.
fn extract_svg_parts(xml: &str) -> (String, bool, String) {
    let trimmed = xml.trim();
    if let Some(gt) = trimmed.find('>')
        && trimmed.to_ascii_lowercase().starts_with("<svg")
        && let Some(end) = trimmed.to_ascii_lowercase().rfind("</svg>")
        && gt + 1 <= end
    {
        let open_tag = &trimmed[..gt];
        let mut attrs = String::new();
        let mut has_opacity = false;
        for name in [
            "viewBox",
            "fill",
            "stroke",
            "stroke-width",
            "stroke-linecap",
            "stroke-linejoin",
            "stroke-miterlimit",
            "stroke-dasharray",
            "stroke-dashoffset",
            "preserveAspectRatio",
            "opacity",
        ] {
            if let Some(v) = extract_xml_attr(open_tag, name) {
                if name == "opacity" {
                    has_opacity = true;
                }
                let _ = write!(attrs, r#" {name}="{}""#, escape_xml(&v));
            }
        }
        return (attrs, has_opacity, trimmed[gt + 1..end].to_string());
    }
    (String::new(), false, trimmed.to_string())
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
        let href_idx = pos + rel;
        let is_valid_attr = if href_idx == 0 {
            true
        } else {
            let prev = out.as_bytes()[href_idx - 1];
            prev.is_ascii_whitespace() || prev == b':'
        };
        let val_start = href_idx + 5;
        if !is_valid_attr {
            pos = val_start;
            continue;
        }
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

fn parse_border_sides(ui: &UiNode) -> Vec<(&'static str, f32, Color)> {
    let mut out = Vec::new();
    for side in ["top", "right", "bottom", "left"] {
        let key = format!("border_side_{side}");
        if let Some(raw) = ui.raw_attrs.get(&key)
            && let Some((w_str, col_str)) = raw.split_once('|')
            && let Ok(w) = w_str.trim().parse::<f32>()
            && w > 0.1
        {
            let rgba: Vec<u8> = col_str
                .split(',')
                .filter_map(|s| s.trim().parse::<u8>().ok())
                .collect();
            if rgba.len() == 4 && rgba[3] > 2 {
                out.push((side, w, Color::rgba(rgba[0], rgba[1], rgba[2], rgba[3])));
            }
        }
    }
    out
}

/// Converts a CSS `linear-gradient(...)` or `radial-gradient(...)` into an SVG 1.1 `<linearGradient>`
/// or `<radialGradient>` definition with 6-digit hex `stop-color` + `stop-opacity` (Inkscape-safe!).
fn css_gradient_to_svg_def(id: &str, css: &str) -> Option<String> {
    let lower = css.to_ascii_lowercase();
    let is_radial = if let Some(ri) = lower.find("radial-gradient(") {
        let li = lower.find("linear-gradient(");
        li.map(|l| ri < l).unwrap_or(true)
    } else {
        false
    };
    let needle = if is_radial {
        "radial-gradient("
    } else {
        "linear-gradient("
    };
    let start = lower.find(needle)? + needle.len();
    // Extract balanced paren body
    let mut depth = 1i32;
    let mut end = start;
    for (off, ch) in css[start..].char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    end = start + off;
                    break;
                }
            }
            _ => {}
        }
    }
    if depth != 0 || end <= start {
        return None;
    }
    let body = &css[start..end];
    let parts = split_top_level_commas(body);
    if parts.len() < 2 {
        return None;
    }

    let mut angle_deg: f32 = 180.0; // CSS default: top to bottom
    let mut stop_start_idx = 0usize;

    if !is_radial {
        let first = parts[0].trim().to_ascii_lowercase();
        if let Some(deg_s) = first.strip_suffix("deg")
            && let Ok(d) = deg_s.trim().parse::<f32>()
        {
            angle_deg = d;
            stop_start_idx = 1;
        } else if let Some(rad_s) = first.strip_suffix("rad")
            && let Ok(r) = rad_s.trim().parse::<f32>()
        {
            angle_deg = r.to_degrees();
            stop_start_idx = 1;
        } else if let Some(turn_s) = first.strip_suffix("turn")
            && let Ok(t) = turn_s.trim().parse::<f32>()
        {
            angle_deg = t * 360.0;
            stop_start_idx = 1;
        } else if first.starts_with("to ") {
            angle_deg = match first.as_str() {
                "to top" => 0.0,
                "to right" => 90.0,
                "to bottom" => 180.0,
                "to left" => 270.0,
                "to top right" | "to right top" => 45.0,
                "to bottom right" | "to right bottom" => 135.0,
                "to bottom left" | "to left bottom" => 225.0,
                "to top left" | "to left top" => 315.0,
                _ => 180.0,
            };
            stop_start_idx = 1;
        }
    } else {
        let first_low = parts[0].trim().to_ascii_lowercase();
        let is_radial_prefix = first_low.starts_with("circle")
            || first_low.starts_with("ellipse")
            || first_low.starts_with("closest-")
            || first_low.starts_with("farthest-")
            || first_low.starts_with("at ");
        if is_radial_prefix {
            stop_start_idx = 1;
        }
    }

    let mut stops: Vec<(Color, Option<f32>)> = Vec::new();
    for raw_stop in &parts[stop_start_idx..] {
        if let Some((col, pos)) = parse_gradient_stop(raw_stop.trim()) {
            stops.push((col, pos));
        }
    }
    if stops.len() < 2 {
        return None;
    }

    // Fill in omitted CSS stop offsets evenly across [0%, 100%]
    let n = stops.len();
    if stops[0].1.is_none() {
        stops[0].1 = Some(0.0);
    }
    if stops[n - 1].1.is_none() {
        stops[n - 1].1 = Some(100.0);
    }
    let mut i = 0usize;
    while i < n {
        if stops[i].1.is_none() {
            let prev_idx = i - 1;
            let prev_val = stops[prev_idx].1.unwrap_or(0.0);
            let mut next_idx = i + 1;
            while next_idx < n && stops[next_idx].1.is_none() {
                next_idx += 1;
            }
            let next_val = stops[next_idx].1.unwrap_or(100.0);
            let span = (next_idx - prev_idx) as f32;
            for (k, item) in stops.iter_mut().enumerate().take(next_idx).skip(i) {
                item.1 = Some(prev_val + (next_val - prev_val) * ((k - prev_idx) as f32 / span));
            }
            i = next_idx;
        } else {
            i += 1;
        }
    }

    let mut xml = String::new();
    if is_radial {
        let _ = write!(xml, r#"<radialGradient id="{id}" cx="50%" cy="50%" r="50%">"#);
    } else {
        // CSS angle: 0deg = bottom->top (0,1 -> 0,0), 90deg = left->right (0,0.5 -> 1,0.5),
        // 180deg = top->bottom (0,0 -> 0,1)
        let rad = angle_deg.to_radians();
        let dx = rad.sin();
        let dy = -rad.cos();
        let x1 = (0.5 - dx * 0.5).clamp(0.0, 1.0) * 100.0;
        let y1 = (0.5 - dy * 0.5).clamp(0.0, 1.0) * 100.0;
        let x2 = (0.5 + dx * 0.5).clamp(0.0, 1.0) * 100.0;
        let y2 = (0.5 + dy * 0.5).clamp(0.0, 1.0) * 100.0;
        let _ = write!(
            xml,
            r#"<linearGradient id="{id}" x1="{x1:.1}%" y1="{y1:.1}%" x2="{x2:.1}%" y2="{y2:.1}%">"#
        );
    }
    for (col, pos) in stops {
        let pct = pos.unwrap_or(0.0).clamp(0.0, 100.0);
        let (hex, op) = svg_color_and_opacity(col, "stop-opacity");
        let _ = write!(
            xml,
            r#"<stop offset="{pct:.1}%" stop-color="{hex}"{op}/>"#
        );
    }
    xml.push_str(if is_radial {
        "</radialGradient>"
    } else {
        "</linearGradient>"
    });
    Some(xml)
}

fn split_top_level_commas(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut start = 0usize;
    for (idx, ch) in s.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => depth -= 1,
            ',' if depth == 0 => {
                out.push(&s[start..idx]);
                start = idx + 1;
            }
            _ => {}
        }
    }
    if start < s.len() {
        out.push(&s[start..]);
    }
    out
}

fn parse_gradient_stop(raw: &str) -> Option<(Color, Option<f32>)> {
    // Handles `rgb(255, 0, 51) 80%`, `rgba(0, 0, 0, 0)`, `#ff0033 50%`, `transparent 100%`
    let (col_str, rest) = if let Some(p_end) = raw.find(')') {
        (&raw[..=p_end], raw[p_end + 1..].trim())
    } else if let Some(sp) = raw.find(char::is_whitespace) {
        (&raw[..sp], raw[sp..].trim())
    } else {
        (raw, "")
    };
    let color = if col_str.eq_ignore_ascii_case("transparent") {
        Color::rgba(0, 0, 0, 0)
    } else {
        Color::parse_css(col_str)?
    };
    let pos = rest
        .split_whitespace()
        .next()
        .and_then(|tok| tok.strip_suffix('%'))
        .and_then(|n| n.parse::<f32>().ok());
    Some((color, pos))
}

fn parse_all_radii(ui: &UiNode, w: f32, h: f32) -> [f32; 4] {
    let max_r = (w.min(h) * 0.5).max(0.0);
    if let Some(raw) = ui.raw_attrs.get("border_radii") {
        let vals: Vec<f32> = raw
            .split(',')
            .filter_map(|s| s.trim().parse::<f32>().ok())
            .collect();
        if vals.len() == 4 {
            return [
                vals[0].clamp(0.0, max_r),
                vals[1].clamp(0.0, max_r),
                vals[2].clamp(0.0, max_r),
                vals[3].clamp(0.0, max_r),
            ];
        }
    }
    let r = ui.style.border_radius.clamp(0.0, max_r);
    [r; 4]
}

/// Generates an SVG `<path>` tracing ONLY the active subset of `(top, right, bottom, left)` edges
/// while faithfully following per-corner rounded arcs `[tl, tr, br, bl]` (e.g. YouTube's search bar
/// with `border-radius: 40px 0 0 40px` and `top + left + bottom` borders).
#[allow(clippy::too_many_arguments)]
fn partial_rounded_border_path(
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    [tl, tr, br, bl]: [f32; 4],
    top: bool,
    right: bool,
    bottom: bool,
    left: bool,
) -> String {
    let x2 = x + w;
    let y2 = y + h;
    // Traverse clockwise around the 4 sides + 4 corner arcs, emitting continuous subpaths
    // for every maximal run of active edges (and their joining corner arcs).
    let active = [top, right, bottom, left];
    if active.iter().all(|&a| !a) {
        return String::new();
    }
    let mut d = String::with_capacity(128);
    // Find starting edge right after a gap (or 0 if all 4 are active)
    let start_edge = (0..4)
        .find(|&i| active[i] && !active[(i + 3) % 4])
        .unwrap_or(0);

    let mut visited = [false; 4];
    for step in 0..4 {
        let e = (start_edge + step) % 4;
        if !active[e] || visited[e] {
            continue;
        }
        // Start a new continuous subpath at edge `e`
        let mut cur = e;
        let mut first = true;
        while active[cur] && !visited[cur] {
            visited[cur] = true;
            let prev_active = active[(cur + 3) % 4];
            let next_active = active[(cur + 1) % 4];
            match cur {
                0 => {
                    // Top edge (left -> right)
                    let sx = if prev_active { x + tl } else { x };
                    let ex = if next_active { x2 - tr } else { x2 };
                    if first {
                        let _ = write!(d, "M {sx:.1} {y:.1}");
                    } else if tl > 0.05 {
                        let _ = write!(d, " A {tl:.1} {tl:.1} 0 0 1 {sx:.1} {y:.1}");
                    }
                    let _ = write!(d, " H {ex:.1}");
                }
                1 => {
                    // Right edge (top -> bottom)
                    let sy = if prev_active { y + tr } else { y };
                    let ey = if next_active { y2 - br } else { y2 };
                    if first {
                        let _ = write!(d, "M {x2:.1} {sy:.1}");
                    } else if tr > 0.05 {
                        let _ = write!(d, " A {tr:.1} {tr:.1} 0 0 1 {x2:.1} {sy:.1}");
                    }
                    let _ = write!(d, " V {ey:.1}");
                }
                2 => {
                    // Bottom edge (right -> left)
                    let sx = if prev_active { x2 - br } else { x2 };
                    let ex = if next_active { x + bl } else { x };
                    if first {
                        let _ = write!(d, "M {sx:.1} {y2:.1}");
                    } else if br > 0.05 {
                        let _ = write!(d, " A {br:.1} {br:.1} 0 0 1 {sx:.1} {y2:.1}");
                    }
                    let _ = write!(d, " H {ex:.1}");
                }
                3 => {
                    // Left edge (bottom -> top)
                    let sy = if prev_active { y2 - bl } else { y2 };
                    let ey = if next_active { y + tl } else { y };
                    if first {
                        let _ = write!(d, "M {x:.1} {sy:.1}");
                    } else if bl > 0.05 {
                        let _ = write!(d, " A {bl:.1} {bl:.1} 0 0 1 {x:.1} {sy:.1}");
                    }
                    let _ = write!(d, " V {ey:.1}");
                }
                _ => {}
            }
            first = false;
            cur = (cur + 1) % 4;
        }
        if first {
            continue;
        }
        d.push(' ');
    }
    d.trim().to_string()
}

/// Generates an SVG `<path>` for a single border side on a rounded box when adjacent sides have
/// differing widths or colors, trimming each straight edge cleanly inside the corner radii and
/// tracing half of each joining corner arc (45° miter approximation) so lines never poke out.
fn single_side_rounded_border_path(
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    [tl, tr, br, bl]: [f32; 4],
    side: &str,
) -> String {
    let x2 = x + w;
    let y2 = y + h;
    let k = std::f32::consts::FRAC_1_SQRT_2; // cos(45°) = sin(45°)
    let mut d = String::with_capacity(64);
    match side {
        "top" => {
            if tl > 0.05 {
                let _ = write!(d, "M {:.1} {:.1} A {tl:.1} {tl:.1} 0 0 1 {:.1} {y:.1}", x + tl * (1.0 - k), y + tl * (1.0 - k), x + tl);
            } else {
                let _ = write!(d, "M {x:.1} {y:.1}");
            }
            let _ = write!(d, " H {:.1}", x2 - tr);
            if tr > 0.05 {
                let _ = write!(d, " A {tr:.1} {tr:.1} 0 0 1 {:.1} {:.1}", x2 - tr * (1.0 - k), y + tr * (1.0 - k));
            }
        }
        "right" => {
            if tr > 0.05 {
                let _ = write!(d, "M {:.1} {:.1} A {tr:.1} {tr:.1} 0 0 1 {x2:.1} {:.1}", x2 - tr * (1.0 - k), y + tr * (1.0 - k), y + tr);
            } else {
                let _ = write!(d, "M {x2:.1} {y:.1}");
            }
            let _ = write!(d, " V {:.1}", y2 - br);
            if br > 0.05 {
                let _ = write!(d, " A {br:.1} {br:.1} 0 0 1 {:.1} {:.1}", x2 - br * (1.0 - k), y2 - br * (1.0 - k));
            }
        }
        "bottom" => {
            if br > 0.05 {
                let _ = write!(d, "M {:.1} {:.1} A {br:.1} {br:.1} 0 0 1 {:.1} {y2:.1}", x2 - br * (1.0 - k), y2 - br * (1.0 - k), x2 - br);
            } else {
                let _ = write!(d, "M {x2:.1} {y2:.1}");
            }
            let _ = write!(d, " H {:.1}", x + bl);
            if bl > 0.05 {
                let _ = write!(d, " A {bl:.1} {bl:.1} 0 0 1 {:.1} {:.1}", x + bl * (1.0 - k), y2 - bl * (1.0 - k));
            }
        }
        "left" => {
            if bl > 0.05 {
                let _ = write!(d, "M {:.1} {:.1} A {bl:.1} {bl:.1} 0 0 1 {x:.1} {:.1}", x + bl * (1.0 - k), y2 - bl * (1.0 - k), y2 - bl);
            } else {
                let _ = write!(d, "M {x:.1} {y2:.1}");
            }
            let _ = write!(d, " V {:.1}", y + tl);
            if tl > 0.05 {
                let _ = write!(d, " A {tl:.1} {tl:.1} 0 0 1 {:.1} {:.1}", x + tl * (1.0 - k), y + tl * (1.0 - k));
            }
        }
        _ => {}
    }
    d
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
