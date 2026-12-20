use crate::model::{ArchuraDoc, CaptureManifest, UiNode};
use anyhow::{Context, Result};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

const MANIFEST_ENTRY: &str = "manifest.json";
const TREE_ENTRY: &str = "tree.json";
const DOM_HTML_ENTRY: &str = "dom.html";
const FONTS_CSS_ENTRY: &str = "fonts.css";
const ASSETS_PREFIX: &str = "assets/";

/// Saves an `ArchuraDoc` into a `.archura` v0.2 ZIP archive on disk.
pub fn save_archura(doc: &ArchuraDoc, path: impl AsRef<Path>) -> Result<()> {
    let path = path.as_ref();
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("failed to create directory {}", parent.display()))?;
    }

    let file = File::create(path)
        .with_context(|| format!("failed to create archive {}", path.display()))?;
    let mut zip = ZipWriter::new(file);

    let deflate_opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    let stored_opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);

    zip.start_file(MANIFEST_ENTRY, deflate_opts)?;
    zip.write_all(&serde_json::to_vec_pretty(&doc.manifest)?)?;

    zip.start_file(TREE_ENTRY, deflate_opts)?;
    zip.write_all(&serde_json::to_vec_pretty(&doc.root)?)?;

    if let Some(ref html) = doc.dom_html {
        zip.start_file(DOM_HTML_ENTRY, deflate_opts)?;
        zip.write_all(html.as_bytes())?;
    }

    if let Some(ref fonts_css) = doc.font_face_css {
        zip.start_file(FONTS_CSS_ENTRY, deflate_opts)?;
        zip.write_all(fonts_css.as_bytes())?;
    }

    for (asset_id, png_bytes) in &doc.assets {
        let entry_name = format!("{ASSETS_PREFIX}{asset_id}.png");
        zip.start_file(entry_name, stored_opts)?;
        zip.write_all(png_bytes)?;
    }

    zip.finish()?;
    Ok(())
}

/// Loads an `ArchuraDoc` from a `.archura` ZIP archive on disk.
pub fn load_archura(path: impl AsRef<Path>) -> Result<ArchuraDoc> {
    let path = path.as_ref();
    let file = File::open(path)
        .with_context(|| format!("failed to open archive {}", path.display()))?;
    let mut archive = ZipArchive::new(file)
        .with_context(|| format!("{} is not a valid .archura archive", path.display()))?;

    let manifest: CaptureManifest = {
        let mut entry = archive
            .by_name(MANIFEST_ENTRY)
            .context("missing manifest.json in .archura archive")?;
        let mut buf = Vec::new();
        entry.read_to_end(&mut buf)?;
        serde_json::from_slice(&buf).context("failed to parse manifest.json")?
    };

    let root: UiNode = {
        let mut entry = archive
            .by_name(TREE_ENTRY)
            .context("missing tree.json in .archura archive")?;
        let mut buf = Vec::new();
        entry.read_to_end(&mut buf)?;
        serde_json::from_slice(&buf).context("failed to parse tree.json")?
    };

    let dom_html = match archive.by_name(DOM_HTML_ENTRY) {
        Ok(mut entry) => {
            let mut html = String::new();
            entry.read_to_string(&mut html)?;
            Some(html)
        }
        Err(_) => None,
    };

    let font_face_css = match archive.by_name(FONTS_CSS_ENTRY) {
        Ok(mut entry) => {
            let mut css = String::new();
            entry.read_to_string(&mut css)?;
            Some(css)
        }
        Err(_) => None,
    };

    let mut assets = BTreeMap::new();
    for idx in 0..archive.len() {
        let mut entry = archive.by_index(idx)?;
        let name = entry.name().to_string();
        if let Some(rest) = name.strip_prefix(ASSETS_PREFIX)
            && let Some(asset_id) = rest.strip_suffix(".png")
        {
            let mut bytes = Vec::new();
            entry.read_to_end(&mut bytes)?;
            assets.insert(asset_id.to_string(), bytes);
        }
    }

    Ok(ArchuraDoc {
        manifest,
        root,
        dom_html,
        font_face_css,
        assets,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{CaptureMode, ContentSource, DomSource, FORMAT_VERSION, Rect, Role};
    use chrono::Utc;

    #[test]
    fn roundtrip_archura_v2_archive_with_dom_html() {
        let manifest = CaptureManifest {
            format_version: FORMAT_VERSION.into(),
            captured_at: Utc::now(),
            os: "linux".into(),
            backend: "browser-bridge".into(),
            dom_source: DomSource::BrowserBridge {
                browser: "helium".into(),
                url: Some("https://example.com".into()),
            },
            app_name: "helium".into(),
            window_title: "Example Domain".into(),
            original_width: 1280.0,
            original_height: 720.0,
            scale_factor: 1.0,
            capture_mode: CaptureMode::ActiveWindow,
            crop_rect: None,
            notes: vec![],
        };
        let mut root = UiNode::new("root", Role::Window, Rect::new(0.0, 0.0, 1280.0, 720.0));
        let mut h1 = UiNode::new("n-1", Role::Heading, Rect::new(40.0, 40.0, 300.0, 36.0));
        h1.dom_id = Some("n-1".into());
        h1.text = Some("Example Domain".into());
        root.children.push(h1);

        let mut doc = ArchuraDoc::new(manifest, root);
        doc.dom_html = Some("<!DOCTYPE html><html><body><h1 data-archura-id=\"n-1\">Example Domain</h1></body></html>".into());
        let fake_png = vec![137, 80, 78, 71, 13, 10, 26, 10, 1, 2, 3, 4];
        doc.set_preview(fake_png.clone());

        let mut img = UiNode::new("img-node", Role::Image, Rect::new(10.0, 10.0, 32.0, 32.0));
        img.source = ContentSource::HybridImage {
            asset_id: "icon-1".into(),
        };
        doc.add_asset("icon-1", fake_png.clone());
        doc.root.children.push(img);

        let tmp = std::env::temp_dir().join("archura_v2_roundtrip_test.archura");
        save_archura(&doc, &tmp).expect("save should succeed");
        let loaded = load_archura(&tmp).expect("load should succeed");
        let _ = std::fs::remove_file(&tmp);

        assert_eq!(loaded.manifest.dom_source, doc.manifest.dom_source);
        assert_eq!(loaded.dom_html, doc.dom_html);
        assert_eq!(loaded.root.node_count(), doc.root.node_count());
        assert_eq!(loaded.preview_bytes(), Some(fake_png.as_slice()));
        assert_eq!(loaded.get_asset("icon-1"), Some(fake_png.as_slice()));
    }
}
