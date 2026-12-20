use archura_core::{ArchuraDoc, UiNode};
use base64::Engine as _;
use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Mutex, OnceLock};

#[derive(Debug, Clone)]
struct CachedFontFile {
    mime: &'static str,
    format: &'static str,
    b64: String,
    ascender_ratio: Option<f32>,
}

fn font_file_cache() -> &'static Mutex<HashMap<String, Option<CachedFontFile>>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Option<CachedFontFile>>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Builds a complete CSS `@font-face` block containing:
/// 1. Every web `@font-face` rule already captured & inlined in `doc.font_face_css` (uncapped).
/// 2. Every local OS/terminal font family referenced by nodes in `doc.root` that is not already
///    declared in `doc.font_face_css`, resolved via `fc-match` and base64-inlined directly from disk.
pub fn build_embedded_font_css(doc: &ArchuraDoc) -> String {
    let mut css = String::new();
    let mut declared_lower = BTreeSet::new();

    if let Some(ref web_css) = doc.font_face_css
        && !web_css.trim().is_empty()
    {
        css.push_str(web_css.trim());
        css.push('\n');
        // Track family names already declared by web @font-face rules
        for fam in extract_declared_families(web_css) {
            declared_lower.insert(fam.to_ascii_lowercase());
        }
    }

    // Collect every distinct (primary_family, weight_bucket, italic) used in the document tree
    let mut needed: BTreeSet<(String, u16, bool)> = BTreeSet::new();
    collect_used_fonts(&doc.root, &mut needed);

    for (family, weight, italic) in needed {
        let lower = family.to_ascii_lowercase();
        if is_generic_css_family(&lower) || declared_lower.contains(&lower) {
            continue;
        }
        if let Some(cached) = resolve_and_load_local_font(&family, weight, italic) {
            let escaped_fam = family.replace('\'', "");
            let style = if italic { "italic" } else { "normal" };
            css.push_str(&format!(
                "@font-face {{ font-family: '{escaped_fam}'; font-weight: {weight}; font-style: {style}; src: url('data:{};base64,{}') format('{}'); }}\n",
                cached.mime, cached.b64, cached.format
            ));
        }
    }

    css
}

/// Measures the exact OpenType baseline ratio `ascender / (ascender - descender)` for `family`
/// via `ttf-parser` on the resolved font binary (cached per family).
pub fn measure_ascender_ratio(family: &str) -> Option<f32> {
    let primary = primary_font_family(family)?;
    resolve_and_load_local_font(&primary, 400, false).and_then(|f| f.ascender_ratio)
}

fn collect_used_fonts(node: &UiNode, out: &mut BTreeSet<(String, u16, bool)>) {
    if let Some(ref stack) = node.style.font_family
        && (node.display_text().is_some() || node.id == "root")
    {
        for part in stack.split(',') {
            let fam = part.trim().trim_matches(|c| c == '"' || c == '\'').trim();
            if !fam.is_empty() && !is_generic_css_family(&fam.to_ascii_lowercase()) {
                let w = if node.style.font_weight >= 600 { 700 } else { 400 };
                out.insert((fam.to_string(), w, node.style.italic));
                // Embed the first concrete resolvable family in each CSS stack
                break;
            }
        }
    }
    for c in &node.children {
        collect_used_fonts(c, out);
    }
}

fn primary_font_family(stack: &str) -> Option<String> {
    stack
        .split(',')
        .map(|p| p.trim().trim_matches(|c| c == '"' || c == '\'').trim())
        .find(|f| !f.is_empty() && !is_generic_css_family(&f.to_ascii_lowercase()))
        .map(String::from)
}

fn is_generic_css_family(lower: &str) -> bool {
    matches!(
        lower,
        "sans-serif"
            | "serif"
            | "monospace"
            | "cursive"
            | "fantasy"
            | "system-ui"
            | "ui-sans-serif"
            | "ui-serif"
            | "ui-monospace"
            | "-apple-system"
            | "blinkmacsystemfont"
    )
}

fn extract_declared_families(css: &str) -> Vec<String> {
    let mut out = Vec::new();
    let lower = css.to_ascii_lowercase();
    let mut pos = 0usize;
    while let Some(rel) = lower[pos..].find("font-family:") {
        let start = pos + rel + "font-family:".len();
        let rest = &css[start..];
        let end = rest.find([';', '}']).unwrap_or(rest.len());
        let fam = rest[..end]
            .trim()
            .trim_matches(|c| c == '"' || c == '\'')
            .trim();
        if !fam.is_empty() {
            out.push(fam.to_string());
        }
        pos = start + end;
    }
    out
}

fn resolve_and_load_local_font(family: &str, weight: u16, italic: bool) -> Option<CachedFontFile> {
    let key = format!("{}|{}|{}", family.to_ascii_lowercase(), weight, italic);
    if let Ok(guard) = font_file_cache().lock()
        && let Some(cached) = guard.get(&key)
    {
        return cached.clone();
    }

    let loaded = load_local_font_uncached(family, weight, italic);
    if let Ok(mut guard) = font_file_cache().lock() {
        guard.insert(key, loaded.clone());
    }
    loaded
}

fn load_local_font_uncached(family: &str, weight: u16, italic: bool) -> Option<CachedFontFile> {
    let path = resolve_font_path(family, weight, italic)?;
    let bytes = std::fs::read(&path).ok()?;
    if bytes.is_empty() {
        return None;
    }

    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let (mime, format) = match ext.as_str() {
        "woff2" => ("font/woff2", "woff2"),
        "woff" => ("font/woff", "woff"),
        "otf" => ("font/otf", "opentype"),
        "ttf" | "ttc" => ("font/ttf", "truetype"),
        _ => return None,
    };

    let ascender_ratio = ttf_parser::Face::parse(&bytes, 0).ok().and_then(|face| {
        let asc = face.ascender() as f32;
        let desc = face.descender() as f32;
        let span = asc - desc;
        if span > 1.0 {
            Some((asc / span).clamp(0.55, 0.92))
        } else {
            None
        }
    });

    let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
    Some(CachedFontFile {
        mime,
        format,
        b64,
        ascender_ratio,
    })
}

fn resolve_font_path(family: &str, weight: u16, italic: bool) -> Option<PathBuf> {
    #[cfg(target_os = "linux")]
    {
        let fc_weight = if weight >= 600 { "bold" } else { "regular" };
        let fc_slant = if italic { "italic" } else { "roman" };
        let pattern = format!("{family}:weight={fc_weight}:slant={fc_slant}");
        let out = Command::new("fc-match")
            .args(["-f", "%{file}\n%{family}", &pattern])
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let txt = String::from_utf8_lossy(&out.stdout);
        let mut lines = txt.lines();
        let file = lines.next()?.trim();
        let matched_fam = lines.next().unwrap_or("").trim().to_ascii_lowercase();
        if file.is_empty() {
            return None;
        }
        // Only embed if fontconfig actually matched the requested family (or a prefix/word of it),
        // preventing silently embedding an unrelated fallback font under the wrong family name!
        let req_lower = family.to_ascii_lowercase();
        let req_first = req_lower.split_whitespace().next().unwrap_or(&req_lower);
        if !matched_fam.is_empty()
            && !matched_fam.contains(&req_lower)
            && !req_lower.contains(&matched_fam)
            && !matched_fam.contains(req_first)
        {
            return None;
        }
        let path = PathBuf::from(file);
        if path.exists() { Some(path) } else { None }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (family, weight, italic);
        None
    }
}
