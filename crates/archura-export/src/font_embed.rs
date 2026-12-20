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
        // Safety net: inline any remaining remote http(s):// font URLs that weren't already
        // inlined in browser context (e.g. older archive, CDP, or cross-origin failure)
        let inlined_web_css = inline_remaining_remote_font_urls(web_css.trim());
        css.push_str(&inlined_web_css);
        css.push('\n');
        for fam in extract_declared_families(&inlined_web_css) {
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

/// Fetches any remaining remote `http(s)://` font URLs inside `@font-face` CSS rules and replaces
/// them with real base64 `data:font/...;base64,...` URIs (parallelized & cached in-process).
pub fn inline_remaining_remote_font_urls(css: &str) -> String {
    let urls = extract_remote_font_urls(css);
    if urls.is_empty() {
        return css.to_string();
    }

    let fetched: Vec<(String, Option<String>)> = std::thread::scope(|scope| {
        let handles: Vec<_> = urls
            .into_iter()
            .map(|u| {
                scope.spawn(move || {
                    let data_uri = fetch_remote_font_cached(&u);
                    (u, data_uri)
                })
            })
            .collect();
        handles
            .into_iter()
            .filter_map(|h| h.join().ok())
            .collect()
    });

    let mut out = css.to_string();
    for (url, maybe_uri) in fetched {
        if let Some(data_uri) = maybe_uri {
            out = out.replace(&url, &data_uri);
        }
    }
    out
}

fn remote_font_cache() -> &'static Mutex<HashMap<String, Option<String>>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Option<String>>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn fetch_remote_font_cached(url: &str) -> Option<String> {
    if let Ok(guard) = remote_font_cache().lock()
        && let Some(val) = guard.get(url)
    {
        return val.clone();
    }
    let loaded = fetch_remote_font_uncached(url);
    if let Ok(mut guard) = remote_font_cache().lock() {
        guard.insert(url.to_string(), loaded.clone());
    }
    loaded
}

fn fetch_remote_font_uncached(url: &str) -> Option<String> {
    let out = Command::new("curl")
        .args(["-fsSL", "--max-time", "8", url])
        .output()
        .ok()?;
    if !out.status.success() || out.stdout.is_empty() || out.stdout.len() > 15_000_000 {
        return None;
    }
    let mime = infer_font_mime_from_url(url);
    let b64 = base64::engine::general_purpose::STANDARD.encode(&out.stdout);
    Some(format!("data:{mime};base64,{b64}"))
}

pub fn infer_font_mime_from_url(url: &str) -> &'static str {
    let clean = url.split(['?', '#']).next().unwrap_or(url).to_ascii_lowercase();
    if clean.ends_with(".woff2") {
        "font/woff2"
    } else if clean.ends_with(".woff") {
        "font/woff"
    } else if clean.ends_with(".otf") {
        "font/otf"
    } else if clean.ends_with(".ttf") || clean.ends_with(".ttc") {
        "font/ttf"
    } else {
        "font/woff2"
    }
}

pub fn extract_remote_font_urls(css: &str) -> BTreeSet<String> {
    let mut urls = BTreeSet::new();
    let lower = css.to_ascii_lowercase();
    let mut pos = 0usize;
    while let Some(rel) = lower[pos..].find("url(") {
        let start = pos + rel + 4;
        let rest = &css[start..];
        if let Some(close) = rest.find(')') {
            let candidate = rest[..close]
                .trim()
                .trim_matches(|c| c == '"' || c == '\'')
                .trim();
            if candidate.starts_with("http://") || candidate.starts_with("https://") {
                urls.insert(candidate.to_string());
            }
            pos = start + close + 1;
        } else {
            break;
        }
    }
    urls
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_remote_font_urls_and_infers_mimes() {
        let css = r#"
            @font-face { font-family: Lufga; src: url("https://assistant.kagi.com/fonts/lufga/LufgaRegular.ttf") format("truetype"); }
            @font-face { font-family: Geist; src: url('https://assistant.kagi.com/fonts/geist/Geist%5Bwght%5D.woff2?v=1') format('woff2'); }
            @font-face { font-family: Inline; src: url('data:font/woff2;base64,AAAA') format('woff2'); }
        "#;
        let urls = extract_remote_font_urls(css);
        assert_eq!(urls.len(), 2);
        assert_eq!(
            infer_font_mime_from_url("https://assistant.kagi.com/fonts/lufga/LufgaRegular.ttf"),
            "font/ttf"
        );
        assert_eq!(
            infer_font_mime_from_url("https://assistant.kagi.com/fonts/geist/Geist%5Bwght%5D.woff2?v=1"),
            "font/woff2"
        );
        assert_eq!(infer_font_mime_from_url("https://cdn.example/a.otf#frag"), "font/otf");
    }
}
