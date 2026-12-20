pub mod app_dbus;
pub mod browser_bridge;
pub mod cdp;
pub mod firefox_bidi;
pub mod native_a11y;
pub mod terminal;
pub mod web_snapshot;

use crate::compositor::WindowTarget;
use anyhow::Result;
use archura_core::{DomSource, Rect, UiNode};
use std::collections::BTreeMap;

/// Shared live DOM snapshot script used verbatim by Browser Bridge, CDP, and Firefox BiDi.
pub const DOM_SNAPSHOT_JS: &str =
    include_str!("../../../../extensions/archura-browser-bridge/dom_snapshot.js");

/// Normalized output returned by any DOM extraction tier.
#[derive(Debug, Clone)]
pub struct DomCaptureResult {
    pub dom_source: DomSource,
    pub root: UiNode,
    pub dom_html: Option<String>,
    pub font_face_css: Option<String>,
    pub assets: BTreeMap<String, Vec<u8>>,
    pub width: f32,
    pub height: f32,
    pub scale_factor: f32,
    pub notes: Vec<String>,
    /// True if pixel-color enrichment / hybrid chrome pairing should be run (e.g. AT-SPI2).
    /// False if the provider already gave exact computed colors/styles/HTML (Web DOM & Terminal).
    pub needs_pixel_enrichment: bool,
}

/// Pluggable DOM extraction provider. Lower `priority()` is attempted first.
pub trait DomProvider: Send + Sync {
    fn name(&self) -> &'static str;
    fn priority(&self) -> u8;
    fn can_handle(&self, target: &WindowTarget) -> bool;
    fn capture(
        &self,
        target: &WindowTarget,
        crop_in_window: Option<Rect>,
    ) -> Result<Option<DomCaptureResult>>;
}

/// Returns all registered DOM providers sorted from highest fidelity to lowest.
pub fn default_providers() -> Vec<Box<dyn DomProvider>> {
    let mut providers: Vec<Box<dyn DomProvider>> = vec![
        Box::new(browser_bridge::BrowserBridgeProvider),
        Box::new(cdp::CdpProvider),
        Box::new(firefox_bidi::FirefoxBidiProvider),
        Box::new(terminal::TerminalProvider),
        Box::new(app_dbus::AppDbusProvider),
        Box::new(native_a11y::NativeA11yProvider),
    ];
    providers.sort_by_key(|p| p.priority());
    providers
}
