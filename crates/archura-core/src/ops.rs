use crate::model::{ArchuraDoc, ContentSource, Rect, UiNode};

#[derive(Debug, Clone, Default)]
pub struct CaptureStats {
    pub total_nodes: usize,
    pub semantic_nodes: usize,
    pub hybrid_image_nodes: usize,
    pub pixel_fallback_nodes: usize,
    pub svg_nodes: usize,
    pub redacted_nodes: usize,
}

impl ArchuraDoc {
    pub fn stats(&self) -> CaptureStats {
        let mut s = CaptureStats::default();
        collect_stats(&self.root, &mut s);
        s
    }

    pub fn find_node(&self, id: &str) -> Option<&UiNode> {
        find_node_rec(&self.root, id)
    }

    pub fn find_node_mut(&mut self, id: &str) -> Option<&mut UiNode> {
        find_node_mut_rec(&mut self.root, id)
    }

    /// Returns the deepest visible DOM node whose bounds contain `(x, y)` (excluding root window).
    pub fn hit_test(&self, x: f32, y: f32) -> Option<&UiNode> {
        hit_test_rec(&self.root, x, y, true)
    }

    pub fn toggle_redacted(&mut self, id: &str) -> bool {
        if let Some(node) = self.find_node_mut(id) {
            node.states.redacted = !node.states.redacted;
            true
        } else {
            false
        }
    }

    pub fn set_redacted(&mut self, id: &str, redacted: bool) -> bool {
        if let Some(node) = self.find_node_mut(id) {
            node.states.redacted = redacted;
            true
        } else {
            false
        }
    }

    /// Collects all redacted nodes' `(bounds, dom_id)` for baking into PNG/HTML/SVG exports.
    pub fn redacted_regions(&self) -> Vec<(Rect, Option<String>)> {
        let mut out = Vec::new();
        collect_redacted(&self.root, &mut out);
        out
    }

    /// Crops the normalized `UiNode` tree to `rect` (in document-local logical coordinates),
    /// translating surviving nodes so `rect`'s top-left becomes `(0, 0)`.
    pub fn crop_tree_to_rect(&mut self, rect: Rect) {
        if rect.is_empty() {
            return;
        }
        crop_node_rec(&mut self.root, rect);
        self.root.bounds = Rect::new(0.0, 0.0, rect.width, rect.height);
        self.manifest.original_width = rect.width;
        self.manifest.original_height = rect.height;
        self.manifest.crop_rect = Some(rect);
    }

    pub fn search_nodes(&self, query: &str) -> Vec<String> {
        let q = query.trim().to_lowercase();
        if q.is_empty() {
            return Vec::new();
        }
        let mut hits = Vec::new();
        search_rec(&self.root, &q, &mut hits);
        hits
    }
}

/// Surgically strips inner content of any element tagged `data-archura-id="<id>"` in standalone
/// `dom_html` and replaces it with an opaque redacted block, guaranteeing secret text never leaks
/// into exported `.html` files.
pub fn apply_redactions_to_html(html: &str, redacted_dom_ids: &[String]) -> String {
    if redacted_dom_ids.is_empty() {
        return html.to_string();
    }
    let mut out = html.to_string();
    for dom_id in redacted_dom_ids {
        let needle = format!("data-archura-id=\"{dom_id}\"");
        let mut search_from = 0usize;
        while let Some(rel_pos) = out[search_from..].find(&needle) {
            let attr_pos = search_from + rel_pos;
            // Find opening `<tag ...>`
            let Some(tag_start) = out[..attr_pos].rfind('<') else {
                break;
            };
            let Some(tag_end_rel) = out[attr_pos..].find('>') else {
                break;
            };
            let open_tag_end = attr_pos + tag_end_rel + 1;
            let open_slice = &out[tag_start..open_tag_end];
            let tag_name = open_slice[1..]
                .split(|c: char| c.is_whitespace() || c == '>' || c == '/')
                .next()
                .unwrap_or("")
                .to_string();
            if tag_name.is_empty() {
                search_from = open_tag_end;
                continue;
            }
            let is_void = open_slice.ends_with("/>")
                || matches!(
                    tag_name.to_ascii_lowercase().as_str(),
                    "img" | "input" | "br" | "hr" | "meta" | "link"
                );
            if is_void {
                let replacement = "<span style=\"display:inline-block;background:#0d0d11;border:1px solid #FF004F;border-radius:3px;min-width:16px;min-height:14px;\"></span>";
                out.replace_range(tag_start..open_tag_end, replacement);
                search_from = tag_start + replacement.len();
                continue;
            }

            // Find matching closing `</tag_name>` accounting for same-tag nesting
            if let Some(close_end) = find_matching_close(&out, open_tag_end, &tag_name) {
                let close_tag = format!("</{tag_name}>");
                let close_start = close_end - close_tag.len();
                let replacement = "<span style=\"display:block;width:100%;height:100%;background:#0d0d11;border:1px solid #FF004F;border-radius:3px;\">&nbsp;</span>";
                out.replace_range(open_tag_end..close_start, replacement);
                search_from = open_tag_end + replacement.len();
            } else {
                search_from = open_tag_end;
            }
        }
    }
    out
}

fn find_matching_close(html: &str, start: usize, tag_name: &str) -> Option<usize> {
    let lower = html.to_ascii_lowercase();
    let tag_lower = tag_name.to_ascii_lowercase();
    let open_pat = format!("<{tag_lower}");
    let close_pat = format!("</{tag_lower}>");
    let mut depth = 1usize;
    let mut pos = start;

    while pos < lower.len() {
        let next_open = lower[pos..].find(&open_pat).map(|p| pos + p);
        let next_close = lower[pos..].find(&close_pat).map(|p| pos + p);
        match (next_open, next_close) {
            (Some(o), Some(c)) if o < c => {
                // Verify tag boundary after `<tag` and ignore self-closing `<tag .../>` tags!
                let after = lower.as_bytes().get(o + open_pat.len()).copied();
                if matches!(after, Some(b' ' | b'>' | b'/' | b'\t' | b'\n' | b'\r')) {
                    let mut self_closing = false;
                    let mut in_quote: Option<u8> = None;
                    let bytes = lower.as_bytes();
                    let mut idx = o + open_pat.len();
                    while idx < bytes.len() {
                        let b = bytes[idx];
                        if let Some(q) = in_quote {
                            if b == q {
                                in_quote = None;
                            }
                        } else if b == b'"' || b == b'\'' {
                            in_quote = Some(b);
                        } else if b == b'>' {
                            let mut prev = idx;
                            while prev > o && bytes[prev - 1].is_ascii_whitespace() {
                                prev -= 1;
                            }
                            if prev > o && bytes[prev - 1] == b'/' {
                                self_closing = true;
                            }
                            idx += 1;
                            break;
                        }
                        idx += 1;
                    }
                    if !self_closing {
                        depth += 1;
                    }
                    pos = idx;
                } else {
                    pos = o + open_pat.len();
                }
            }
            (_, Some(c)) => {
                depth -= 1;
                let end = c + close_pat.len();
                if depth == 0 {
                    return Some(end);
                }
                pos = end;
            }
            _ => return None,
        }
    }
    None
}

fn collect_stats(node: &UiNode, stats: &mut CaptureStats) {
    stats.total_nodes += 1;
    if node.inline_svg.is_some() {
        stats.svg_nodes += 1;
    }
    match node.source {
        ContentSource::Semantic => stats.semantic_nodes += 1,
        ContentSource::HybridImage { .. } => stats.hybrid_image_nodes += 1,
        ContentSource::PixelFallback { .. } => stats.pixel_fallback_nodes += 1,
    }
    if node.states.redacted {
        stats.redacted_nodes += 1;
    }
    for child in &node.children {
        collect_stats(child, stats);
    }
}

fn collect_redacted(node: &UiNode, out: &mut Vec<(Rect, Option<String>)>) {
    if node.states.redacted && !node.bounds.is_empty() {
        out.push((node.bounds, node.dom_id.clone()));
        return;
    }
    for c in &node.children {
        collect_redacted(c, out);
    }
}

fn find_node_rec<'a>(node: &'a UiNode, id: &str) -> Option<&'a UiNode> {
    if node.id == id {
        return Some(node);
    }
    for child in &node.children {
        if let Some(found) = find_node_rec(child, id) {
            return Some(found);
        }
    }
    None
}

fn find_node_mut_rec<'a>(node: &'a mut UiNode, id: &str) -> Option<&'a mut UiNode> {
    if node.id == id {
        return Some(node);
    }
    for child in &mut node.children {
        if let Some(found) = find_node_mut_rec(child, id) {
            return Some(found);
        }
    }
    None
}

fn hit_test_rec<'a>(node: &'a UiNode, x: f32, y: f32, is_root: bool) -> Option<&'a UiNode> {
    if !node.states.visible || node.states.offscreen {
        return None;
    }
    // Search children in reverse paint order (top-most child first)
    for child in node.children.iter().rev() {
        if let Some(hit) = hit_test_rec(child, x, y, false) {
            return Some(hit);
        }
    }
    if !is_root
        && !node.bounds.is_empty()
        && node.bounds.contains_point(x, y)
        && (node.display_text().is_some()
            || node.is_pixel_backed()
            || node.inline_svg.is_some()
            || node.style.bg_color.is_some()
            || node.style.border_color.is_some())
    {
        return Some(node);
    }
    None
}

fn crop_node_rec(node: &mut UiNode, rect: Rect) {
    let mut kept = Vec::with_capacity(node.children.len());
    for mut child in std::mem::take(&mut node.children) {
        crop_node_rec(&mut child, rect);
        let intersects = !child.bounds.is_empty() && child.bounds.intersects(rect);
        if intersects || !child.children.is_empty() {
            let is_leaf_content = child.children.is_empty()
                && (child.display_text().is_some()
                    || child.is_pixel_backed()
                    || child.inline_svg.is_some());
            if let Some(inter) = child.bounds.intersection(rect) {
                let fully_inside = (inter.width - child.bounds.width).abs() < 0.2
                    && (inter.height - child.bounds.height).abs() < 0.2;
                if is_leaf_content && !fully_inside {
                    // Keep full translated bounds so cropped images aren't squashed and
                    // centered/right-aligned text doesn't shift; clip cleanly via `clip_bounds`.
                    let clip_local = inter.translate(-rect.x, -rect.y);
                    child.bounds = child.bounds.translate(-rect.x, -rect.y);
                    child.raw_attrs.insert(
                        "clip_bounds".into(),
                        format!(
                            "{:.1},{:.1},{:.1},{:.1}",
                            clip_local.x, clip_local.y, clip_local.width, clip_local.height
                        ),
                    );
                } else {
                    child.bounds = inter.translate(-rect.x, -rect.y);
                }
            } else {
                child.bounds = child.bounds.translate(-rect.x, -rect.y);
            }
            kept.push(child);
        }
    }
    node.children = kept;
}

fn search_rec(node: &UiNode, q: &str, hits: &mut Vec<String>) {
    if let Some(txt) = node.display_text()
        && txt.to_lowercase().contains(q)
    {
        hits.push(node.id.clone());
    }
    for c in &node.children {
        search_rec(c, q, hits);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{CaptureManifest, CaptureMode, DomSource, FORMAT_VERSION, Role};
    use chrono::Utc;

    fn sample_doc() -> ArchuraDoc {
        let manifest = CaptureManifest {
            format_version: FORMAT_VERSION.into(),
            captured_at: Utc::now(),
            os: "linux".into(),
            backend: "test".into(),
            dom_source: DomSource::BrowserBridge {
                browser: "helium".into(),
                url: None,
            },
            app_name: "helium".into(),
            window_title: "Test".into(),
            original_width: 800.0,
            original_height: 600.0,
            scale_factor: 1.0,
            capture_mode: CaptureMode::ActiveWindow,
            crop_rect: None,
            notes: vec![],
        };
        let mut root = UiNode::new("root", Role::Window, Rect::new(0.0, 0.0, 800.0, 600.0));
        let mut a = UiNode::new("n-1", Role::Text, Rect::new(100.0, 100.0, 200.0, 30.0));
        a.dom_id = Some("n-1".into());
        a.text = Some("Secret API Key: sk-12345".into());
        let mut b = UiNode::new("n-2", Role::Text, Rect::new(500.0, 500.0, 100.0, 30.0));
        b.text = Some("Outside".into());
        root.children.push(a);
        root.children.push(b);
        ArchuraDoc::new(manifest, root)
    }

    #[test]
    fn hit_test_and_crop_work_accurately() {
        let mut doc = sample_doc();
        assert_eq!(doc.hit_test(150.0, 115.0).map(|n| n.id.as_str()), Some("n-1"));
        assert!(doc.hit_test(10.0, 10.0).is_none());

        doc.crop_tree_to_rect(Rect::new(80.0, 80.0, 260.0, 100.0));
        assert_eq!(doc.manifest.original_width, 260.0);
        assert_eq!(doc.root.children.len(), 1);
        assert_eq!(doc.root.children[0].bounds, Rect::new(20.0, 20.0, 200.0, 30.0));
    }

    #[test]
    fn html_redaction_strips_secret_text_completely() {
        let html = r#"<div data-archura-id="n-1">Secret API Key: <b>sk-12345</b></div><p>Safe</p>"#;
        let redacted = apply_redactions_to_html(html, &["n-1".into()]);
        assert!(!redacted.contains("sk-12345"));
        assert!(!redacted.contains("Secret API Key"));
        assert!(redacted.contains("Safe"));

        // Self-closing same-tag inside redacted container must not break nesting depth
        let nested = r#"<div data-archura-id="n-1"><div class="x"/>Secret Token 42</div><p>Keep</p>"#;
        let red2 = apply_redactions_to_html(nested, &["n-1".into()]);
        assert!(!red2.contains("Secret Token 42"));
        assert!(red2.contains("Keep"));
    }

    #[test]
    fn partial_crop_preserves_leaf_bounds_and_sets_clip() {
        let mut doc = sample_doc();
        // n-1 is at x=100..300, y=100..130; crop intersects only x=150..250
        doc.crop_tree_to_rect(Rect::new(150.0, 90.0, 100.0, 60.0));
        let n1 = &doc.root.children[0];
        assert_eq!(n1.bounds, Rect::new(-50.0, 10.0, 200.0, 30.0));
        assert_eq!(
            n1.raw_attrs.get("clip_bounds").map(String::as_str),
            Some("0.0,10.0,100.0,30.0")
        );
    }
}
