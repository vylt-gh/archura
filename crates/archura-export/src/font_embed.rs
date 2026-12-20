use archura_core::{ArchuraDoc, UiNode};
use base64::Engine as _;
use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex, OnceLock};

#[derive(Debug, Clone)]
struct CachedFontFile {
    mime: &'static str,
    format: &'static str,
    b64: String,
    raw_bytes: Arc<Vec<u8>>,
    ascender_ratio: Option<f32>,
    has_wght: bool,
    opsz_range: Option<(f32, f32)>,
}

#[derive(Debug, Clone, Copy)]
pub struct TextGlyphMetrics {
    /// Left sidebearing of the first non-whitespace glyph in CSS px (`x_min / upm * fs`).
    pub first_lsb_px: f32,
    /// Highest glyph ink top above the baseline across the string in CSS px (`max_y / upm * fs`).
    pub max_y_px: f32,
    /// Lowest glyph ink bottom relative to the baseline across the string in CSS px (<= 0 for descenders).
    pub min_y_px: f32,
    /// Unhinted ink width from first glyph's left ink edge to last glyph's right ink edge in CSS px.
    pub ink_span_px: f32,
    /// Font typographic/hhea ascender in CSS px.
    pub ascender_px: f32,
    /// Font typographic/hhea descender in CSS px (typically negative).
    pub descender_px: f32,
    /// Total character count (used for `letter-spacing` delta distribution).
    pub char_count: usize,
}

#[derive(Debug, Clone, Copy)]
pub struct FontVarAxes {
    pub has_wght: bool,
    pub opsz_range: Option<(f32, f32)>,
}

fn font_file_cache() -> &'static Mutex<HashMap<String, Option<CachedFontFile>>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Option<CachedFontFile>>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

#[derive(Debug, Clone)]
pub struct EmbeddedFonts {
    /// Complete `@font-face` CSS rules (web + local OS fonts) with base64 `data:font/...` binaries.
    pub css: String,
    /// Only locally resolved OS `@font-face` rules (excludes `doc.font_face_css` so HTML export
    /// can inject missing local OS fonts without duplicating already-present web `@font-face` rules).
    pub local_css: String,
    /// Maps raw CSS `font-family` stacks whose explicit names weren't installed locally
    /// (e.g. `-apple-system, "Segoe UI", ..., sans-serif` on Linux) to a stack prefixed with
    /// the real embedded OS font family resolved by fontconfig (e.g. `'Noto Sans', ...`).
    pub stack_rewrites: HashMap<String, String>,
}

/// Builds a complete CSS `@font-face` block plus font-stack rewrites for generic fallback fonts:
/// 1. Every web `@font-face` rule already captured & inlined in `doc.font_face_css` (uncapped).
/// 2. Every local OS/terminal font family referenced by nodes in `doc.root` that is not already
///    declared in `doc.font_face_css`, resolved via `fc-match` and base64-inlined directly from disk.
/// 3. For system font stacks where none of the named families exist locally (e.g. Windows/macOS
///    stacks on Linux), resolves the generic family (`sans-serif` / `serif` / `monospace`) via
///    `fc-match` to the exact OS font the browser actually rendered, embeds its binary under its
///    true family name, and records a stack rewrite so SVG/HTML render identically everywhere.
pub fn build_embedded_fonts(doc: &ArchuraDoc) -> EmbeddedFonts {
    let mut css = String::new();
    let mut local_css = String::new();
    let mut declared_lower = BTreeSet::new();
    let mut stack_rewrites = HashMap::new();

    if let Some(ref web_css) = doc.font_face_css
        && !web_css.trim().is_empty()
    {
        let inlined_web_css = inline_remaining_remote_font_urls(web_css.trim());
        // Register captured webfont binaries into ~/.local/share/fonts/archura-webfonts/ on Linux
        // so Pango/Fontconfig SVG editors (Inkscape, rsvg-convert, Gwenview) that ignore SVG
        // `@font-face` data URIs still render the EXACT captured webfonts as editable <text>!
        sync_webfonts_to_local_fontconfig(&inlined_web_css);
        css.push_str(&inlined_web_css);
        css.push('\n');
        for fam in extract_declared_families(&inlined_web_css) {
            declared_lower.insert(fam.to_ascii_lowercase());
        }
    }

    // Collect every distinct (raw_stack, weight_bucket, italic) used in the document tree
    let mut raw_stacks: BTreeSet<(String, u16, bool)> = BTreeSet::new();
    collect_used_font_stacks(&doc.root, &mut raw_stacks);

    let mut embedded_keys: BTreeSet<(String, u16, bool)> = BTreeSet::new();

    for (stack, weight, italic) in raw_stacks {
        let parts: Vec<&str> = stack
            .split(',')
            .map(|p| p.trim().trim_matches(|c| c == '"' || c == '\'').trim())
            .filter(|f| !f.is_empty())
            .collect();

        // If any explicit family in this stack is already declared via captured web @font-face, nothing to add
        if parts.iter().any(|f| {
            let l = f.to_ascii_lowercase();
            !is_generic_css_family(&l) && declared_lower.contains(&l)
        }) {
            continue;
        }

        // Walk explicit non-generic families in priority order until an installed local font matches
        let mut resolved_exact: Option<(String, String)> = None;
        for &fam in &parts {
            let lower = fam.to_ascii_lowercase();
            if is_generic_css_family(&lower) {
                continue;
            }
            if let Some((matched_fc_fam, _)) = resolve_font_path_with_family(fam, weight, italic) {
                resolved_exact = Some((fam.to_string(), matched_fc_fam));
                break;
            }
        }

        if let Some((fam, matched_fc_fam)) = resolved_exact {
            let key = (fam.to_ascii_lowercase(), weight, italic);
            if embedded_keys.insert(key)
                && let Some(cached) = resolve_and_load_local_font(&fam, weight, italic)
            {
                let escaped_fam = fam.replace('\'', "");
                let style = if italic { "italic" } else { "normal" };
                let rule = format!(
                    "@font-face {{ font-family: '{escaped_fam}'; font-weight: {weight}; font-style: {style}; src: url('data:{};base64,{}') format('{}'); }}\n",
                    cached.mime, cached.b64, cached.format
                );
                css.push_str(&rule);
                local_css.push_str(&rule);
            }
            // If CSS used a spelling alias (e.g. YouTube's `"Deja Vu Sans Mono"` vs Fontconfig's
            // `"DejaVu Sans Mono"`), rewrite the SVG stack to prefix the real Fontconfig family
            // name so Pango/Inkscape resolves the exact installed font instead of falling back!
            if !matched_fc_fam.is_empty() && !matched_fc_fam.eq_ignore_ascii_case(&fam) {
                let escaped_fc = matched_fc_fam.replace('\'', "");
                stack_rewrites
                    .entry(stack.clone())
                    .or_insert_with(|| format!("'{escaped_fc}', {stack}"));
            }
            continue;
        }

        // No explicit family in the stack exists locally — resolve the generic fallback
        // (sans-serif / serif / monospace / system-ui) via fontconfig to the exact OS font rendered!
        let generic_target = parts
            .iter()
            .find_map(|f| map_generic_to_fc(&f.to_ascii_lowercase()))
            .unwrap_or("sans-serif");
        if let Some((real_family, cached)) =
            resolve_and_load_generic_font(generic_target, weight, italic)
        {
            let key = (real_family.to_ascii_lowercase(), weight, italic);
            if !declared_lower.contains(&real_family.to_ascii_lowercase())
                && embedded_keys.insert(key)
            {
                let escaped_fam = real_family.replace('\'', "");
                let style = if italic { "italic" } else { "normal" };
                let rule = format!(
                    "@font-face {{ font-family: '{escaped_fam}'; font-weight: {weight}; font-style: {style}; src: url('data:{};base64,{}') format('{}'); }}\n",
                    cached.mime, cached.b64, cached.format
                );
                css.push_str(&rule);
                local_css.push_str(&rule);
            }
            let escaped_fam = real_family.replace('\'', "");
            stack_rewrites
                .entry(stack.clone())
                .or_insert_with(|| format!("'{escaped_fam}', {stack}"));
        }
    }

    EmbeddedFonts {
        css,
        local_css,
        stack_rewrites,
    }
}

pub fn build_embedded_font_css(doc: &ArchuraDoc) -> String {
    build_embedded_fonts(doc).css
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

    let mut map: HashMap<String, String> = HashMap::new();
    for (url, maybe_uri) in fetched {
        if let Some(data_uri) = maybe_uri {
            map.insert(url, data_uri);
        }
    }
    if map.is_empty() {
        return css.to_string();
    }

    // Token-scan `url(...)` so shorter URLs never corrupt longer URLs sharing a prefix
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
/// via `ttf-parser` on the resolved font binary (cached per family), falling back to the generic
/// fontconfig match when none of the named families exist locally.
/// Returns variable-font axis capabilities (`wght` / `opsz`) if `family` resolves to a local
/// variable font (e.g. `Adwaita Sans` has `wght` + `opsz`, `Roboto` webfont has `wght`).
/// Used by `svg.rs` so Inkscape 1.4.x honors `font-weight: 500` and optical size instead of
/// falling back to the variable master's default axes!
pub fn font_var_axes(family: &str) -> Option<FontVarAxes> {
    for part in family.split(',') {
        let fam = part.trim().trim_matches(|c| c == '"' || c == '\'').trim();
        if fam.is_empty() || is_generic_css_family(&fam.to_ascii_lowercase()) {
            continue;
        }
        if let Some(cached) = resolve_and_load_local_font(fam, 400, false) {
            if cached.has_wght || cached.opsz_range.is_some() {
                return Some(FontVarAxes {
                    has_wght: cached.has_wght,
                    opsz_range: cached.opsz_range,
                });
            }
            return None;
        }
    }
    None
}

pub fn measure_ascender_ratio(family: &str) -> Option<f32> {
    for part in family.split(',') {
        let fam = part.trim().trim_matches(|c| c == '"' || c == '\'').trim();
        if fam.is_empty() || is_generic_css_family(&fam.to_ascii_lowercase()) {
            continue;
        }
        if let Some(r) =
            resolve_and_load_local_font(fam, 400, false).and_then(|f| f.ascender_ratio)
        {
            return Some(r);
        }
    }
    let generic = family
        .split(',')
        .map(|p| p.trim().trim_matches(|c| c == '"' || c == '\'').trim())
        .find_map(|f| map_generic_to_fc(&f.to_ascii_lowercase()))
        .unwrap_or("sans-serif");
    resolve_and_load_generic_font(generic, 400, false).and_then(|(_, f)| f.ascender_ratio)
}

fn collect_used_font_stacks(node: &UiNode, out: &mut BTreeSet<(String, u16, bool)>) {
    if let Some(ref stack) = node.style.font_family
        && (node.display_text().is_some() || node.id == "root")
    {
        let w = if node.style.font_weight >= 600 { 700 } else { 400 };
        out.insert((stack.clone(), w, node.style.italic));
    }
    for c in &node.children {
        collect_used_font_stacks(c, out);
    }
}

fn map_generic_to_fc(lower: &str) -> Option<&'static str> {
    match lower {
        "monospace" | "ui-monospace" => Some("monospace"),
        "serif" | "ui-serif" => Some("serif"),
        "sans-serif" | "system-ui" | "ui-sans-serif" | "-apple-system" | "blinkmacsystemfont" => {
            Some("sans-serif")
        }
        _ => None,
    }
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

/// Decodes captured Latin/default `@font-face` data URIs (including WOFF2 via `woff2_decompress`)
/// into `~/.local/share/fonts/archura-webfonts/` (deduplicated by content hash) so Inkscape and
/// other Fontconfig-based SVG renderers display exact web fonts as real editable `<text>`.
fn sync_webfonts_to_local_fontconfig(css: &str) {
    #[cfg(target_os = "linux")]
    {
        let Some(home) = std::env::var_os("HOME") else {
            return;
        };
        let cache_dir = PathBuf::from(home).join(".local/share/fonts/archura-webfonts");
        if std::fs::create_dir_all(&cache_dir).is_err() {
            return;
        }

        let mut wrote_any = false;
        let mut seen_fam_wt = BTreeSet::new();
        let mut pos = 0usize;
        let lower = css.to_ascii_lowercase();
        while let Some(rel) = lower[pos..].find("@font-face") {
            let start = pos + rel;
            let Some(brace_open) = css[start..].find('{') else {
                break;
            };
            let body_start = start + brace_open + 1;
            let Some(brace_close) = css[body_start..].find('}') else {
                break;
            };
            let block = &css[body_start..body_start + brace_close];
            pos = body_start + brace_close + 1;

            // Keep default / Latin subsets (skip Cyrillic/Vietnamese-only subsets to avoid bloat)
            let blk_lower = block.to_ascii_lowercase();
            if let Some(ur_pos) = blk_lower.find("unicode-range:") {
                let ur_rest = &block[ur_pos + "unicode-range:".len()..];
                let ur_end = ur_rest.find(';').unwrap_or(ur_rest.len());
                let ur_val = ur_rest[..ur_end].to_ascii_uppercase();
                // Accept both zero-padded (`U+0000-00FF`) and short CSS forms (`U+0-FF`, used by X/Twitter)
                let covers_basic_latin = ur_val.contains("U+0000")
                    || ur_val.contains("U+0020")
                    || ur_val.contains("U+00-")
                    || ur_val.contains("U+0-")
                    || ur_val.contains("U+000-")
                    || ur_val.contains("U+20-");
                if !covers_basic_latin {
                    continue;
                }
            }

            let fam = extract_css_prop(block, "font-family")
                .map(|s| s.trim_matches(|c| c == '\'' || c == '"').trim().to_string())
                .unwrap_or_default();
            if fam.is_empty() {
                continue;
            }
            let wt = extract_css_prop(block, "font-weight").unwrap_or_else(|| "400".into());
            if !seen_fam_wt.insert((fam.to_ascii_lowercase(), wt.clone())) {
                continue;
            }

            // Match ANY `data:<mime>;base64,` inside @font-face (CDNs like X/Twitter serve woff2
            // under legacy MIME `application/font-woff` or `application/octet-stream`!)
            let Some(data_pos) = blk_lower.find("data:") else {
                continue;
            };
            let rest = &block[data_pos + "data:".len()..];
            let Some(semi) = rest.find(";base64,") else {
                continue;
            };
            let mime_ext = rest[..semi].trim().to_ascii_lowercase();
            let b64_start = semi + ";base64,".len();
            let b64_end = rest[b64_start..]
                .find(|c: char| c == '\'' || c == '"' || c == ')' || c.is_whitespace())
                .map(|i| b64_start + i)
                .unwrap_or(rest.len());
            let b64 = &rest[b64_start..b64_end];
            if b64.len() < 64 {
                continue;
            }

            let Ok(raw_bytes) = base64::engine::general_purpose::STANDARD.decode(b64.as_bytes()) else {
                continue;
            };
            // Sniff true binary format from magic bytes
            let ext = if raw_bytes.starts_with(b"wOF2") {
                "woff2"
            } else if raw_bytes.starts_with(b"OTTO") {
                "otf"
            } else if raw_bytes.starts_with(b"\x00\x01\x00\x00") || raw_bytes.starts_with(b"true") {
                "ttf"
            } else if mime_ext.ends_with("woff2") {
                "woff2"
            } else if mime_ext.ends_with("otf") {
                "otf"
            } else if mime_ext.ends_with("ttf") {
                "ttf"
            } else {
                continue;
            };

            // Stable FNV-1a 64-bit content hash for zero-cost deduplication
            let mut h: u64 = 0xcbf29ce484222325;
            for b in b64.bytes() {
                h ^= b as u64;
                h = h.wrapping_mul(0x100000001b3);
            }
            let slug: String = fam
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
                .collect();
            let out_ext = if ext == "otf" { "otf" } else { "ttf" };
            let final_path = cache_dir.join(format!("{slug}-{h:016x}.{out_ext}"));
            if final_path.exists() {
                continue;
            }

            if ext == "woff2" {
                let tmp_w2 = cache_dir.join(format!(".tmp-{slug}-{h:016x}.woff2"));
                let tmp_ttf = cache_dir.join(format!(".tmp-{slug}-{h:016x}.ttf"));
                if std::fs::write(&tmp_w2, &raw_bytes).is_ok() {
                    let ok = Command::new("woff2_decompress")
                        .arg(&tmp_w2)
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null())
                        .status()
                        .map(|s| s.success())
                        .unwrap_or(false);
                    let _ = std::fs::remove_file(&tmp_w2);
                    if ok && tmp_ttf.exists() {
                        if std::fs::rename(&tmp_ttf, &final_path).is_ok() {
                            wrote_any = true;
                        } else {
                            let _ = std::fs::remove_file(&tmp_ttf);
                        }
                    }
                }
            } else if matches!(ext, "ttf" | "otf") {
                if std::fs::write(&final_path, &raw_bytes).is_ok() {
                    wrote_any = true;
                }
            }
        }

        if wrote_any {
            let _ = Command::new("fc-cache")
                .arg(&cache_dir)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = css;
    }
}

fn extract_css_prop(block: &str, prop: &str) -> Option<String> {
    let lower = block.to_ascii_lowercase();
    let needle = format!("{prop}:");
    let pos = lower.find(&needle)?;
    let rest = &block[pos + needle.len()..];
    let end = rest.find(';').unwrap_or(rest.len());
    let val = rest[..end].trim();
    if val.is_empty() {
        None
    } else {
        Some(val.to_string())
    }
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
    load_font_file_from_path(&path)
}

fn generic_font_cache() -> &'static Mutex<HashMap<String, Option<(String, CachedFontFile)>>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Option<(String, CachedFontFile)>>>> =
        OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn resolve_and_load_generic_font(
    generic: &str,
    weight: u16,
    italic: bool,
) -> Option<(String, CachedFontFile)> {
    let key = format!("generic|{generic}|{weight}|{italic}");
    if let Ok(guard) = generic_font_cache().lock()
        && let Some(cached) = guard.get(&key)
    {
        return cached.clone();
    }
    let loaded = resolve_generic_font_path(generic, weight, italic)
        .and_then(|(real_fam, path)| load_font_file_from_path(&path).map(|f| (real_fam, f)));
    if let Ok(mut guard) = generic_font_cache().lock() {
        guard.insert(key, loaded.clone());
    }
    loaded
}

fn resolve_generic_font_path(generic: &str, weight: u16, italic: bool) -> Option<(String, PathBuf)> {
    #[cfg(target_os = "linux")]
    {
        let fc_weight = if weight >= 600 { "bold" } else { "regular" };
        let fc_slant = if italic { "italic" } else { "roman" };
        let pattern = format!("{generic}:weight={fc_weight}:slant={fc_slant}");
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
        let matched_fam = lines.next().unwrap_or("").trim();
        if file.is_empty() || matched_fam.is_empty() {
            return None;
        }
        let path = PathBuf::from(file);
        if path.exists() {
            Some((matched_fam.to_string(), path))
        } else {
            None
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (generic, weight, italic);
        None
    }
}

fn load_font_file_from_path(path: &PathBuf) -> Option<CachedFontFile> {
    let bytes = std::fs::read(path).ok()?;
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

    let (ascender_ratio, has_wght, opsz_range) = match ttf_parser::Face::parse(&bytes, 0) {
        Ok(face) => {
            let asc = face.ascender() as f32;
            let desc = face.descender() as f32;
            let span = asc - desc;
            let ratio = if span > 1.0 {
                Some((asc / span).clamp(0.55, 0.92))
            } else {
                None
            };
            let mut has_wght = false;
            let mut opsz = None;
            for ax in face.variation_axes() {
                if ax.tag == ttf_parser::Tag::from_bytes(b"wght") {
                    has_wght = true;
                } else if ax.tag == ttf_parser::Tag::from_bytes(b"opsz") {
                    opsz = Some((ax.min_value, ax.max_value));
                }
            }
            (ratio, has_wght, opsz)
        }
        Err(_) => (None, false, None),
    };

    let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
    Some(CachedFontFile {
        mime,
        format,
        b64,
        raw_bytes: Arc::new(bytes),
        ascender_ratio,
        has_wght,
        opsz_range,
    })
}

/// Measures exact unhinted outline metrics for `text` at `font_size` using the resolved local
/// TTF/OTF binary via `ttf-parser`. Used by SVG/HTML exporters to align measured screen ink boxes
/// (`ink_min_x`, `ink_max_x`, `ink_min_y`, `ink_max_y`) to sub-pixel glyph origins & baselines.
pub fn measure_text_glyph_metrics(
    font_stack: &str,
    weight: u16,
    italic: bool,
    text: &str,
    font_size: f32,
) -> Option<TextGlyphMetrics> {
    if text.is_empty() || font_size <= 0.0 {
        return None;
    }
    let cached = resolve_cached_font_for_stack(font_stack, weight, italic)?;
    let face = ttf_parser::Face::parse(&cached.raw_bytes, 0).ok()?;
    let upm = face.units_per_em() as f32;
    if upm <= 1.0 {
        return None;
    }
    let scale = font_size / upm;

    let mut pen_x = 0.0f32;
    let mut first_ink_x: Option<f32> = None;
    let mut last_ink_x = 0.0f32;
    let mut max_y = f32::NEG_INFINITY;
    let mut min_y = f32::INFINITY;
    let mut char_count = 0usize;

    for ch in text.chars() {
        char_count += 1;
        let Some(gid) = face.glyph_index(ch) else {
            pen_x += font_size * 0.5;
            continue;
        };
        let adv = face.glyph_hor_advance(gid).unwrap_or(0) as f32 * scale;
        if let Some(bb) = face.glyph_bounding_box(gid) {
            let x0 = pen_x + bb.x_min as f32 * scale;
            let x1 = pen_x + bb.x_max as f32 * scale;
            let y0 = bb.y_min as f32 * scale;
            let y1 = bb.y_max as f32 * scale;
            if first_ink_x.is_none() {
                first_ink_x = Some(x0);
            }
            if x1 > last_ink_x {
                last_ink_x = x1;
            }
            if y1 > max_y {
                max_y = y1;
            }
            if y0 < min_y {
                min_y = y0;
            }
        }
        pen_x += adv;
    }

    let first_lsb_px = first_ink_x?;
    if !max_y.is_finite() || !min_y.is_finite() {
        return None;
    }
    let ink_span_px = (last_ink_x - first_lsb_px).max(0.0);
    let ascender_px = face.ascender() as f32 * scale;
    let descender_px = face.descender() as f32 * scale;

    Some(TextGlyphMetrics {
        first_lsb_px,
        max_y_px: max_y,
        min_y_px: min_y,
        ink_span_px,
        ascender_px,
        descender_px,
        char_count,
    })
}

fn resolve_cached_font_for_stack(
    font_stack: &str,
    weight: u16,
    italic: bool,
) -> Option<CachedFontFile> {
    let parts: Vec<&str> = font_stack
        .split(',')
        .map(|p| p.trim().trim_matches(|c| c == '"' || c == '\'').trim())
        .filter(|s| !s.is_empty())
        .collect();
    for &fam in &parts {
        let lower = fam.to_ascii_lowercase();
        if is_generic_css_family(&lower) {
            if let Some((_, cached)) =
                resolve_and_load_generic_font(map_generic_to_fc(&lower).unwrap_or("sans-serif"), weight, italic)
            {
                return Some(cached);
            }
            continue;
        }
        if let Some(cached) = resolve_and_load_local_font(fam, weight, italic) {
            return Some(cached);
        }
    }
    resolve_and_load_generic_font("sans-serif", weight, italic).map(|(_, c)| c)
}

fn resolve_font_path(family: &str, weight: u16, italic: bool) -> Option<PathBuf> {
    resolve_font_path_with_family(family, weight, italic).map(|(_, p)| p)
}

fn resolve_font_path_with_family(family: &str, weight: u16, italic: bool) -> Option<(String, PathBuf)> {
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
        let matched_raw = lines.next().unwrap_or("").split(',').next().unwrap_or("").trim();
        let matched_fam = matched_raw.to_ascii_lowercase();
        if file.is_empty() {
            return None;
        }
        // Only embed if fontconfig actually matched the requested family (or a space-stripped
        // alias like `"Deja Vu Sans Mono"` -> `"DejaVu Sans Mono"`), preventing silently embedding
        // an unrelated fallback font under the wrong family name!
        let req_lower = family.to_ascii_lowercase();
        let req_compact: String = req_lower.chars().filter(|c| !c.is_whitespace()).collect();
        let matched_compact: String = matched_fam.chars().filter(|c| !c.is_whitespace()).collect();
        let req_first = req_lower.split_whitespace().next().unwrap_or(&req_lower);
        if !matched_fam.is_empty()
            && !matched_fam.contains(&req_lower)
            && !req_lower.contains(&matched_fam)
            && !matched_compact.contains(&req_compact)
            && !matched_fam.contains(req_first)
        {
            return None;
        }
        let path = PathBuf::from(file);
        if path.exists() {
            Some((matched_raw.to_string(), path))
        } else {
            None
        }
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
