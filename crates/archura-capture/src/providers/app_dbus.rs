use super::terminal::ansi_dom::{TerminalTheme, ansi_to_dom};
use super::{DomCaptureResult, DomProvider};
use crate::compositor::WindowTarget;
use anyhow::Result;
use archura_core::Rect;
use std::process::Command;

/// Concrete desktop-app D-Bus extractors (Kate, KWrite, Okular) — zero OCR, real structured text!
pub struct AppDbusProvider;

impl DomProvider for AppDbusProvider {
    fn name(&self) -> &'static str {
        "app-dbus"
    }

    fn priority(&self) -> u8 {
        35
    }

    fn can_handle(&self, target: &WindowTarget) -> bool {
        let cls = target.app_class.to_lowercase();
        cls.contains("kate") || cls.contains("kwrite") || cls.contains("okular")
    }

    fn capture(
        &self,
        target: &WindowTarget,
        _crop_in_window: Option<Rect>,
    ) -> Result<Option<DomCaptureResult>> {
        let cls = target.app_class.to_lowercase();
        let rect = target.effective_rect();

        if (cls.contains("kate") || cls.contains("kwrite"))
            && let Some(pid) = target.pid
            && let Some(text) = capture_kate_document(pid, &cls)
        {
            let theme = TerminalTheme::default();
            return Ok(Some(ansi_to_dom(
                &text,
                if cls.contains("kwrite") { "kwrite" } else { "kate" },
                &theme,
                rect.width,
                rect.height,
            )));
        }

        Ok(None)
    }
}

fn capture_kate_document(pid: u32, cls: &str) -> Option<String> {
    let prefix = if cls.contains("kwrite") {
        "org.kde.kwrite"
    } else {
        "org.kde.kate"
    };
    let service = format!("{prefix}-{pid}");
    let out = Command::new("qdbus6")
        .args([&service, "/MainApplication", "org.kde.Kate.Application.activeDocumentUrl"])
        .output()
        .or_else(|_| {
            Command::new("qdbus")
                .args([&service, "/MainApplication", "org.kde.Kate.Application.activeDocumentUrl"])
                .output()
        })
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let url = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let local_raw = url.strip_prefix("file://")?;
    let local = percent_decode(local_raw);
    let content = std::fs::read_to_string(&local).ok()?;
    if content.trim().is_empty() {
        return None;
    }
    Some(content)
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percent_decodes_spaces_and_utf8() {
        assert_eq!(percent_decode("/home/efe/My%20File%20%E2%9C%93.txt"), "/home/efe/My File ✓.txt");
    }
}
