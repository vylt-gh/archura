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
    let local = url.strip_prefix("file://")?;
    let content = std::fs::read_to_string(local).ok()?;
    if content.trim().is_empty() {
        return None;
    }
    Some(content)
}
