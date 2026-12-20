use super::DomCaptureResult;
use archura_core::{
    Color, ContentSource, DomSource, Rect, Role, StyleProvenance, TextAlign, UiNode, VisualStyle,
};
use base64::Engine as _;
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::process::Command;

#[derive(Debug, Deserialize)]
pub struct WebSnapshotPayload {
    #[serde(default)]
    pub outside_viewport: bool,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub title: String,
    pub viewport: WebViewport,
    #[serde(default)]
    pub page_bg: Option<String>,
    #[serde(default)]
    pub dom_html: String,
    #[serde(default)]
    pub font_face_css: Option<String>,
    #[serde(default)]
    pub vector_nodes: Vec<WebVectorNode>,
    #[serde(default)]
    pub assets: HashMap<String, String>,
    #[serde(default)]
    pub pending_image_urls: Vec<String>,
    #[serde(default)]
    pub pending_stylesheet_urls: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub struct WebViewport {
    pub width: f32,
    pub height: f32,
    #[serde(default)]
    pub chrome_pad_left: f32,
    #[serde(default)]
    pub chrome_pad_top: f32,
    #[serde(default)]
    pub content_width: f32,
    #[serde(default)]
    pub content_height: f32,
    #[serde(default = "default_one")]
    pub dpr: f32,
}

fn default_one() -> f32 {
    1.0
}

#[derive(Debug, Deserialize)]
pub struct WebRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

#[derive(Debug, Deserialize, Default)]
pub struct WebBorderSide {
    #[serde(default)]
    pub width: f32,
    #[serde(default)]
    pub color: String,
}

#[derive(Debug, Deserialize, Default)]
pub struct WebStyle {
    #[serde(default)]
    pub bg_color: Option<String>,
    #[serde(default)]
    pub bg_gradient: Option<String>,
    #[serde(default)]
    pub stroke_gradient: Option<String>,
    #[serde(default)]
    pub stroke_gradient_width: f32,
    #[serde(default)]
    pub blur_px: f32,
    #[serde(default)]
    pub fg_color: Option<String>,
    #[serde(default)]
    pub border_color: Option<String>,
    #[serde(default)]
    pub border_width: f32,
    #[serde(default)]
    pub border_sides: Option<HashMap<String, WebBorderSide>>,
    #[serde(default)]
    pub border_radius: f32,
    #[serde(default)]
    pub border_radii: Option<[f32; 4]>,
    #[serde(default)]
    pub font_family: Option<String>,
    #[serde(default)]
    pub font_size: f32,
    #[serde(default)]
    pub font_weight: u16,
    #[serde(default)]
    pub font_stretch: Option<String>,
    #[serde(default)]
    pub font_variation_settings: Option<String>,
    #[serde(default)]
    pub italic: bool,
    #[serde(default)]
    pub underline: bool,
    #[serde(default = "default_one")]
    pub opacity: f32,
    #[serde(default)]
    pub text_align: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct WebVectorNode {
    pub id: String,
    #[serde(default)]
    pub dom_id: Option<String>,
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub tag: Option<String>,
    #[serde(default)]
    pub href: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub text: Option<String>,
    pub bounds: WebRect,
    #[serde(default)]
    pub style: WebStyle,
    #[serde(default)]
    pub inline_svg: Option<String>,
    #[serde(default)]
    pub asset_id: Option<String>,
    #[serde(default)]
    pub pending_src: Option<String>,
    #[serde(default)]
    pub object_fit: Option<String>,
    #[serde(default)]
    pub clip_bounds: Option<WebRect>,
    #[serde(default)]
    pub clip_radii: Option<[f32; 4]>,
}

/// Fetches and embeds all cross-origin images, inline `<svg>` image `href`s, CDN `@font-face`
/// stylesheets, and remote font binaries into a `WebSnapshotPayload` (matching what `background.js`
/// does for Browser Bridge captures, so CDP/BiDi Electron & browser captures are 100% self-contained).
pub fn inline_pending_assets(snap: &mut WebSnapshotPayload) {
    // 1. Collect all pending image URLs (from `pending_image_urls` + `vector_nodes[*].pending_src`)
    let mut img_urls: BTreeSet<String> = snap
        .pending_image_urls
        .iter()
        .filter(|u| u.starts_with("http://") || u.starts_with("https://"))
        .cloned()
        .collect();
    for vn in &snap.vector_nodes {
        if let Some(ref ps) = vn.pending_src
            && (ps.starts_with("http://") || ps.starts_with("https://"))
        {
            img_urls.insert(ps.clone());
        }
    }

    if !img_urls.is_empty() {
        let fetched: Vec<(String, Vec<u8>)> = std::thread::scope(|scope| {
            let handles: Vec<_> = img_urls
                .into_iter()
                .map(|url| {
                    scope.spawn(move || {
                        let bytes = curl_fetch_bytes(&url, 6, 15_000_000)?;
                        Some((url, bytes))
                    })
                })
                .collect();
            handles
                .into_iter()
                .filter_map(|h| h.join().ok().flatten())
                .collect()
        });

        let mut fetched_map: HashMap<String, (String, Vec<u8>)> = HashMap::new();
        for (url, bytes) in fetched {
            let mime = sniff_image_mime(&url, &bytes);
            let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
            let data_uri = format!("data:{mime};base64,{b64}");
            fetched_map.insert(url, (data_uri, bytes));
        }

        // Longest-first replacement prevents shorter URLs from corrupting longer URLs sharing a prefix
        let mut ordered: Vec<(&String, &(String, Vec<u8>))> = fetched_map.iter().collect();
        ordered.sort_by(|a, b| b.0.len().cmp(&a.0.len()));

        for (orig_url, (data_uri, _)) in &ordered {
            let escaped = orig_url.replace('&', "&amp;");
            snap.dom_html = snap.dom_html.replace(orig_url.as_str(), data_uri.as_str());
            if escaped != **orig_url {
                snap.dom_html = snap.dom_html.replace(&escaped, data_uri.as_str());
            }
        }

        let mut extra_asset_idx = snap.assets.len();
        for vn in &mut snap.vector_nodes {
            if let Some(ref mut svg_xml) = vn.inline_svg {
                for (orig_url, (data_uri, _)) in &ordered {
                    if svg_xml.contains(orig_url.as_str()) {
                        *svg_xml = svg_xml.replace(orig_url.as_str(), data_uri.as_str());
                    }
                    let escaped = orig_url.replace('&', "&amp;");
                    if escaped != **orig_url && svg_xml.contains(&escaped) {
                        *svg_xml = svg_xml.replace(&escaped, data_uri.as_str());
                    }
                }
            }
            if vn.asset_id.is_none()
                && let Some(ref ps) = vn.pending_src
                && let Some((_, raw_bytes)) = fetched_map.get(ps)
                && let Some(png_bytes) = ensure_png_bytes(raw_bytes)
            {
                extra_asset_idx += 1;
                let aid = format!("dom-ximg-{extra_asset_idx}");
                snap.assets
                    .insert(aid.clone(), base64::engine::general_purpose::STANDARD.encode(png_bytes));
                vn.asset_id = Some(aid);
            }
            vn.pending_src = None;
        }
    }

    // 2. Collect @font-face rules from `snap.font_face_css` + cross-origin `pending_stylesheet_urls`
    let mut blocks: Vec<String> = Vec::new();
    let orig_font_css = snap.font_face_css.clone().unwrap_or_default();
    if !orig_font_css.trim().is_empty() {
        blocks.push(orig_font_css.clone());
    }

    let sheet_urls: BTreeSet<String> = snap
        .pending_stylesheet_urls
        .iter()
        .filter(|u| u.starts_with("http://") || u.starts_with("https://"))
        .cloned()
        .collect();
    if !sheet_urls.is_empty() {
        let sheets: Vec<(String, String)> = std::thread::scope(|scope| {
            let handles: Vec<_> = sheet_urls
                .into_iter()
                .map(|url| {
                    scope.spawn(move || {
                        let bytes = curl_fetch_bytes(&url, 6, 8_000_000)?;
                        let css = String::from_utf8(bytes).ok()?;
                        Some((url, css))
                    })
                })
                .collect();
            handles
                .into_iter()
                .filter_map(|h| h.join().ok().flatten())
                .collect()
        });
        for (base_url, css) in sheets {
            blocks.extend(extract_and_resolve_font_face_blocks(&css, &base_url));
        }
    }

    // 3. Inline EVERY remaining remote http(s):// font binary URL inside the collected @font-face rules
    if !blocks.is_empty() {
        let mut combined_css = blocks.join("\n");
        let font_urls = extract_http_urls_in_css(&combined_css);
        if !font_urls.is_empty() {
            let fetched_fonts: Vec<(String, String)> = std::thread::scope(|scope| {
                let handles: Vec<_> = font_urls
                    .into_iter()
                    .map(|u| {
                        scope.spawn(move || {
                            let bytes = curl_fetch_bytes(&u, 8, 15_000_000)?;
                            let mime = sniff_font_mime(&u, &bytes);
                            let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
                            Some((u, format!("data:{mime};base64,{b64}")))
                        })
                    })
                    .collect();
                handles
                    .into_iter()
                    .filter_map(|h| h.join().ok().flatten())
                    .collect()
            });
            let font_map: HashMap<String, String> = fetched_fonts.into_iter().collect();
            if !font_map.is_empty() {
                combined_css = replace_css_urls(&combined_css, &font_map);
            }
        }
        if !orig_font_css.trim().is_empty() {
            snap.dom_html = snap.dom_html.replace(&orig_font_css, "");
        }
        if snap.dom_html.contains("/*__ARCHURA_EXTRA_FONTS__*/") {
            snap.dom_html = snap
                .dom_html
                .replace("/*__ARCHURA_EXTRA_FONTS__*/", &combined_css);
        }
        snap.font_face_css = Some(combined_css);
    }

    snap.pending_image_urls.clear();
    snap.pending_stylesheet_urls.clear();
}

fn curl_fetch_bytes(url: &str, max_secs: u64, max_bytes: usize) -> Option<Vec<u8>> {
    let out = Command::new("curl")
        .args(["-fsSL", "--max-time", &max_secs.to_string(), url])
        .output()
        .ok()?;
    if !out.status.success() || out.stdout.is_empty() || out.stdout.len() > max_bytes {
        return None;
    }
    Some(out.stdout)
}

fn sniff_image_mime(url: &str, bytes: &[u8]) -> &'static str {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        "image/png"
    } else if bytes.starts_with(b"\xff\xd8\xff") {
        "image/jpeg"
    } else if bytes.starts_with(b"GIF8") {
        "image/gif"
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        "image/webp"
    } else if bytes.starts_with(b"<svg") || bytes.starts_with(b"<?xml") {
        "image/svg+xml"
    } else {
        let clean = url.split(['?', '#']).next().unwrap_or(url).to_ascii_lowercase();
        if clean.ends_with(".jpg") || clean.ends_with(".jpeg") {
            "image/jpeg"
        } else if clean.ends_with(".webp") {
            "image/webp"
        } else if clean.ends_with(".svg") {
            "image/svg+xml"
        } else if clean.ends_with(".gif") {
            "image/gif"
        } else {
            "image/png"
        }
    }
}

fn sniff_font_mime(url: &str, bytes: &[u8]) -> &'static str {
    if bytes.starts_with(b"wOF2") {
        "font/woff2"
    } else if bytes.starts_with(b"wOFF") {
        "font/woff"
    } else if bytes.starts_with(b"OTTO") {
        "font/otf"
    } else if bytes.starts_with(b"\x00\x01\x00\x00") || bytes.starts_with(b"true") {
        "font/ttf"
    } else {
        let clean = url.split(['?', '#']).next().unwrap_or(url).to_ascii_lowercase();
        if clean.ends_with(".woff") {
            "font/woff"
        } else if clean.ends_with(".otf") {
            "font/otf"
        } else if clean.ends_with(".ttf") {
            "font/ttf"
        } else {
            "font/woff2"
        }
    }
}

fn ensure_png_bytes(bytes: &[u8]) -> Option<Vec<u8>> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some(bytes.to_vec());
    }
    let img = image::load_from_memory(bytes).ok()?;
    let mut png_buf = Vec::new();
    let mut cur = std::io::Cursor::new(&mut png_buf);
    img.write_to(&mut cur, image::ImageFormat::Png).ok()?;
    Some(png_buf)
}

fn extract_and_resolve_font_face_blocks(css: &str, base_url: &str) -> Vec<String> {
    let mut out = Vec::new();
    let lower = css.to_ascii_lowercase();
    let mut pos = 0usize;
    while let Some(rel) = lower[pos..].find("@font-face") {
        let start = pos + rel;
        let Some(open_off) = css[start..].find('{') else {
            break;
        };
        let body_start = start + open_off + 1;
        let Some(close_off) = css[body_start..].find('}') else {
            break;
        };
        let end = body_start + close_off + 1;
        let raw_block = &css[start..end];
        out.push(resolve_relative_css_urls(raw_block, base_url));
        pos = end;
    }
    out
}

fn resolve_relative_css_urls(block: &str, base_url: &str) -> String {
    let (scheme_host, base_dir) = split_url_base(base_url);
    let lower = block.to_ascii_lowercase();
    let mut out = String::with_capacity(block.len());
    let mut pos = 0usize;
    while let Some(rel) = lower[pos..].find("url(") {
        let start = pos + rel + 4;
        out.push_str(&block[pos..start]);
        let rest = &block[start..];
        let Some(close) = rest.find(')') else {
            out.push_str(rest);
            return out;
        };
        let inner = &rest[..close];
        let trimmed = inner.trim();
        let (quote, candidate) = if (trimmed.starts_with('"') && trimmed.ends_with('"') && trimmed.len() >= 2)
            || (trimmed.starts_with('\'') && trimmed.ends_with('\'') && trimmed.len() >= 2)
        {
            (&trimmed[..1], trimmed[1..trimmed.len() - 1].trim())
        } else {
            ("", trimmed)
        };
        let resolved = if candidate.starts_with("data:")
            || candidate.starts_with("http://")
            || candidate.starts_with("https://")
        {
            candidate.to_string()
        } else if candidate.starts_with("//") {
            let scheme = base_url.split(':').next().unwrap_or("https");
            format!("{scheme}:{candidate}")
        } else if candidate.starts_with('/') {
            format!("{scheme_host}{candidate}")
        } else {
            format!("{base_dir}{candidate}")
        };
        out.push_str(quote);
        out.push_str(&resolved);
        out.push_str(quote);
        out.push(')');
        pos = start + close + 1;
    }
    out.push_str(&block[pos..]);
    out
}

fn split_url_base(url: &str) -> (String, String) {
    let no_q = url.split(['?', '#']).next().unwrap_or(url);
    if let Some(scheme_end) = no_q.find("://") {
        let after_scheme = scheme_end + 3;
        let host_end = no_q[after_scheme..]
            .find('/')
            .map(|i| after_scheme + i)
            .unwrap_or(no_q.len());
        let scheme_host = no_q[..host_end].to_string();
        let dir_end = no_q[host_end..]
            .rfind('/')
            .map(|i| host_end + i + 1)
            .unwrap_or(host_end);
        let base_dir = if dir_end > host_end {
            no_q[..dir_end].to_string()
        } else {
            format!("{scheme_host}/")
        };
        (scheme_host, base_dir)
    } else {
        (String::new(), String::new())
    }
}

fn extract_http_urls_in_css(css: &str) -> BTreeSet<String> {
    let mut urls = BTreeSet::new();
    let lower = css.to_ascii_lowercase();
    let mut pos = 0usize;
    while let Some(rel) = lower[pos..].find("url(") {
        let start = pos + rel + 4;
        let rest = &css[start..];
        let Some(close) = rest.find(')') else {
            break;
        };
        let candidate = rest[..close]
            .trim()
            .trim_matches(|c| c == '"' || c == '\'')
            .trim();
        if candidate.starts_with("http://") || candidate.starts_with("https://") {
            urls.insert(candidate.to_string());
        }
        pos = start + close + 1;
    }
    urls
}

fn replace_css_urls(css: &str, map: &HashMap<String, String>) -> String {
    let lower = css.to_ascii_lowercase();
    let mut out = String::with_capacity(css.len());
    let mut pos = 0usize;
    while let Some(rel) = lower[pos..].find("url(") {
        let start = pos + rel + 4;
        out.push_str(&css[pos..start]);
        let rest = &css[start..];
        let Some(close) = rest.find(')') else {
            out.push_str(rest);
            return out;
        };
        let inner = &rest[..close];
        let trimmed = inner.trim();
        let (quote, candidate) = if (trimmed.starts_with('"') && trimmed.ends_with('"') && trimmed.len() >= 2)
            || (trimmed.starts_with('\'') && trimmed.ends_with('\'') && trimmed.len() >= 2)
        {
            (&trimmed[..1], trimmed[1..trimmed.len() - 1].trim())
        } else {
            ("", trimmed)
        };
        if let Some(data_uri) = map.get(candidate) {
            out.push_str(quote);
            out.push_str(data_uri);
            out.push_str(quote);
        } else {
            out.push_str(inner);
        }
        out.push(')');
        pos = start + close + 1;
    }
    out.push_str(&css[pos..]);
    out
}

/// Converts a live JS `WebSnapshotPayload` into Archura's unified `DomCaptureResult`.
pub fn snapshot_to_result(
    snap: WebSnapshotPayload,
    dom_source: DomSource,
) -> DomCaptureResult {
    let w = snap.viewport.width.max(1.0);
    let h = snap.viewport.height.max(1.0);

    let mut assets = BTreeMap::new();
    for (aid, b64) in snap.assets {
        if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(b64.as_bytes()) {
            assets.insert(aid, bytes);
        }
    }

    let mut root = UiNode::new("root", Role::Window, Rect::new(0.0, 0.0, w, h));
    root.name = if snap.title.is_empty() {
        None
    } else {
        Some(snap.title)
    };
    root.style.bg_color = snap
        .page_bg
        .as_deref()
        .and_then(Color::parse_css)
        .or(Some(Color::rgb(255, 255, 255)));
    if snap.viewport.chrome_pad_left > 0.5 {
        root.raw_attrs.insert(
            "chrome_pad_left".into(),
            format!("{:.2}", snap.viewport.chrome_pad_left),
        );
    }
    if snap.viewport.chrome_pad_top > 0.5 {
        root.raw_attrs.insert(
            "chrome_pad_top".into(),
            format!("{:.2}", snap.viewport.chrome_pad_top),
        );
    }
    if snap.viewport.content_width > 0.5 {
        root.raw_attrs.insert(
            "viewport_content_width".into(),
            format!("{:.2}", snap.viewport.content_width),
        );
    }
    if snap.viewport.content_height > 0.5 {
        root.raw_attrs.insert(
            "viewport_content_height".into(),
            format!("{:.2}", snap.viewport.content_height),
        );
    }

    for vn in snap.vector_nodes {
        let bounds = Rect::new(vn.bounds.x, vn.bounds.y, vn.bounds.width, vn.bounds.height);
        if bounds.is_empty() {
            continue;
        }
        let role = parse_role(&vn.role);
        let mut node = UiNode::new(vn.id, role, bounds);
        node.dom_id = vn.dom_id;
        node.tag = vn.tag;
        node.href = vn.href;
        node.name = vn.name;
        node.text = vn.text;
        node.inline_svg = vn.inline_svg;
        node.style = VisualStyle {
            provenance: StyleProvenance::ExactDom,
            bg_color: vn.style.bg_color.as_deref().and_then(Color::parse_css),
            fg_color: vn.style.fg_color.as_deref().and_then(Color::parse_css),
            border_color: vn.style.border_color.as_deref().and_then(Color::parse_css),
            border_width: vn.style.border_width.max(0.0),
            border_radius: vn.style.border_radius.max(0.0),
            font_family: vn.style.font_family,
            font_size: if vn.style.font_size > 1.0 {
                vn.style.font_size
            } else {
                14.0
            },
            font_weight: if vn.style.font_weight >= 100 {
                vn.style.font_weight
            } else {
                400
            },
            italic: vn.style.italic,
            underline: vn.style.underline,
            opacity: vn.style.opacity.clamp(0.0, 1.0),
            text_align: match vn.style.text_align.as_deref() {
                Some("center") => TextAlign::Center,
                Some("right") => TextAlign::Right,
                _ => TextAlign::Left,
            },
            padding: 0.0,
        };
        if let Some(radii) = vn.style.border_radii {
            node.raw_attrs.insert(
                "border_radii".into(),
                format!("{:.1},{:.1},{:.1},{:.1}", radii[0], radii[1], radii[2], radii[3]),
            );
        }
        if let Some(grad) = vn.style.bg_gradient
            && !grad.is_empty()
        {
            node.raw_attrs.insert("bg_gradient".into(), grad);
        }
        if let Some(sgrad) = vn.style.stroke_gradient
            && !sgrad.is_empty()
        {
            node.raw_attrs.insert("stroke_gradient".into(), sgrad);
            if vn.style.stroke_gradient_width > 0.1 {
                node.raw_attrs.insert(
                    "stroke_gradient_width".into(),
                    format!("{:.1}", vn.style.stroke_gradient_width),
                );
            }
        }
        if vn.style.blur_px > 0.1 {
            node.raw_attrs
                .insert("blur_px".into(), format!("{:.1}", vn.style.blur_px));
        }
        if let Some(sides) = vn.style.border_sides {
            for (side, bs) in sides {
                if bs.width > 0.1
                    && let Some(c) = Color::parse_css(&bs.color)
                {
                    node.raw_attrs.insert(
                        format!("border_side_{side}"),
                        format!("{:.1}|{},{},{},{}", bs.width, c.r, c.g, c.b, c.a),
                    );
                }
            }
        }
        if let Some(cb) = vn.clip_bounds
            && cb.width > 0.5
            && cb.height > 0.5
        {
            node.raw_attrs.insert(
                "clip_bounds".into(),
                format!("{:.1},{:.1},{:.1},{:.1}", cb.x, cb.y, cb.width, cb.height),
            );
            if let Some(cr) = vn.clip_radii {
                node.raw_attrs.insert(
                    "clip_radii".into(),
                    format!("{:.1},{:.1},{:.1},{:.1}", cr[0], cr[1], cr[2], cr[3]),
                );
            }
        }
        if let Some(fit) = vn.object_fit {
            node.raw_attrs.insert("object_fit".into(), fit);
        }
        if let Some(stretch) = vn.style.font_stretch {
            node.raw_attrs.insert("font_stretch".into(), stretch);
        }
        if let Some(fvs) = vn.style.font_variation_settings {
            node.raw_attrs.insert("font_variation_settings".into(), fvs);
        }
        if let Some(aid) = vn.asset_id
            && assets.contains_key(&aid)
        {
            node.source = ContentSource::HybridImage { asset_id: aid };
        }
        root.children.push(node);
    }

    DomCaptureResult {
        dom_source,
        root,
        dom_html: Some(snap.dom_html),
        font_face_css: snap.font_face_css.filter(|s| !s.trim().is_empty()),
        assets,
        width: w,
        height: h,
        scale_factor: snap.viewport.dpr.max(1.0),
        notes: Vec::new(),
        needs_pixel_enrichment: false,
    }
}

fn parse_role(r: &str) -> Role {
    match r {
        "button" => Role::Button,
        "link" => Role::Link,
        "heading" => Role::Heading,
        "image" => Role::Image,
        "canvas" => Role::Canvas,
        "svg" => Role::Svg,
        "input" => Role::Input,
        "toolbar" => Role::Toolbar,
        "list_item" => Role::ListItem,
        "list" => Role::List,
        "table" => Role::Table,
        "table_row" => Role::TableRow,
        "table_cell" => Role::TableCell,
        "separator" => Role::Separator,
        "text" => Role::Text,
        _ => Role::Panel,
    }
}

/// Builds a self-contained JS evaluation snippet for CDP/BiDi that injects `__ARCHURA_CROP__`
/// and runs `DOM_SNAPSHOT_JS` returning JSON stringified result.
pub fn build_eval_expression(crop: Option<Rect>) -> String {
    let crop_js = match crop {
        Some(r) => format!(
            "{{x:{:.1},y:{:.1},width:{:.1},height:{:.1}}}",
            r.x, r.y, r.width, r.height
        ),
        None => "null".to_string(),
    };
    format!(
        "(async () => {{ globalThis.__ARCHURA_CROP__ = {crop_js}; globalThis.__ARCHURA_CDP__ = true; const res = await {}; return JSON.stringify(res); }})()",
        super::DOM_SNAPSHOT_JS
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_relative_font_urls_and_avoids_prefix_collisions() {
        let css = r#"@font-face { font-family: A; src: url('../fonts/a.woff2'), url('/root/b.ttf'), url('//cdn.test/c.otf'); }"#;
        let blocks = extract_and_resolve_font_face_blocks(css, "https://example.com/static/css/app.css");
        assert_eq!(blocks.len(), 1);
        assert!(blocks[0].contains("https://example.com/static/css/../fonts/a.woff2"));
        assert!(blocks[0].contains("https://example.com/root/b.ttf"));
        assert!(blocks[0].contains("https://cdn.test/c.otf"));

        let mut map = HashMap::new();
        map.insert("https://x.test/f".into(), "data:font/ttf;base64,SHORT".into());
        map.insert("https://x.test/f?v=2".into(), "data:font/ttf;base64,LONG".into());
        let replaced = replace_css_urls(
            r#"src: url("https://x.test/f"), url("https://x.test/f?v=2");"#,
            &map,
        );
        assert!(replaced.contains("data:font/ttf;base64,SHORT"));
        assert!(replaced.contains("data:font/ttf;base64,LONG"));
    }
}
