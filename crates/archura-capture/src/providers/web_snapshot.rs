use super::DomCaptureResult;
use archura_core::{
    Color, ContentSource, DomSource, Rect, Role, StyleProvenance, TextAlign, UiNode, VisualStyle,
};
use base64::Engine as _;
use serde::Deserialize;
use std::collections::{BTreeMap, HashMap};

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
    pub object_fit: Option<String>,
    #[serde(default)]
    pub clip_bounds: Option<WebRect>,
    #[serde(default)]
    pub clip_radii: Option<[f32; 4]>,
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
