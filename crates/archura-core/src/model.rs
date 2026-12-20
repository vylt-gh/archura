use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const FORMAT_VERSION: &str = "0.2";

/// Exact screen pixel snapshot of the captured window/region (100% screen-faithful preview & PNG export).
pub const PREVIEW_ASSET_ID: &str = "__preview__";

/// Real screenshot with captured semantic text interiors cleanly erased so real visible
/// vector `<text>` objects render on top without ghosting while keeping authentic app chrome/icons.
pub const CHROME_ASSET_ID: &str = "__chrome__";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArchuraDoc {
    pub manifest: CaptureManifest,
    pub root: UiNode,
    /// Exact standalone live HTML+CSS DOM (populated by Browser Bridge, CDP, Firefox BiDi, and Terminal extractors).
    #[serde(skip)]
    pub dom_html: Option<String>,
    /// Embedded `@font-face` CSS rules (with inlined `data:font/...;base64,...` binaries) shared by BOTH HTML and SVG exports.
    #[serde(skip)]
    pub font_face_css: Option<String>,
    /// Binary PNG assets stored in `assets/<asset_id>.png` inside `.archura` archives.
    #[serde(skip)]
    pub assets: BTreeMap<String, Vec<u8>>,
}

impl ArchuraDoc {
    pub fn new(manifest: CaptureManifest, root: UiNode) -> Self {
        Self {
            manifest,
            root,
            dom_html: None,
            font_face_css: None,
            assets: BTreeMap::new(),
        }
    }

    pub fn add_asset(&mut self, asset_id: impl Into<String>, png_bytes: Vec<u8>) {
        self.assets.insert(asset_id.into(), png_bytes);
    }

    pub fn get_asset(&self, asset_id: &str) -> Option<&[u8]> {
        self.assets.get(asset_id).map(Vec::as_slice)
    }

    pub fn set_preview(&mut self, png_bytes: Vec<u8>) {
        self.assets.insert(PREVIEW_ASSET_ID.to_string(), png_bytes);
    }

    pub fn preview_bytes(&self) -> Option<&[u8]> {
        self.get_asset(PREVIEW_ASSET_ID)
            .or_else(|| self.root.asset_id().and_then(|id| self.get_asset(id)))
    }

    pub fn has_preview(&self) -> bool {
        self.preview_bytes().is_some()
    }

    pub fn chrome_bytes(&self) -> Option<&[u8]> {
        self.get_asset(CHROME_ASSET_ID)
    }

    pub fn has_chrome(&self) -> bool {
        self.assets.contains_key(CHROME_ASSET_ID)
    }

    /// True if this capture actually extracted structured DOM / UI objects (not pure pixels).
    pub fn has_dom(&self) -> bool {
        !matches!(self.manifest.dom_source, DomSource::PixelsOnly)
            || self.dom_html.is_some()
            || self.root.node_count() > 1
    }

    /// True if this capture is pixel-only (no DOM extracted) or contains raster pixel assets eligible for upscaling.
    pub fn has_pixel_assets(&self) -> bool {
        !self.assets.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DomSource {
    BrowserBridge {
        browser: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        url: Option<String>,
    },
    Cdp {
        app: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        url: Option<String>,
    },
    FirefoxBidi {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        url: Option<String>,
    },
    Terminal {
        emulator: String,
    },
    Accessibility {
        backend: String,
    },
    #[default]
    PixelsOnly,
}

impl DomSource {
    pub fn badge_label(&self) -> String {
        match self {
            DomSource::BrowserBridge { browser, .. } => format!("DOM · Browser ({browser})"),
            DomSource::Cdp { app, .. } => format!("DOM · CDP ({app})"),
            DomSource::FirefoxBidi { .. } => "DOM · Firefox BiDi".into(),
            DomSource::Terminal { emulator } => format!("DOM · Terminal ({emulator})"),
            DomSource::Accessibility { backend } => format!("DOM · {backend}"),
            DomSource::PixelsOnly => "Pixels".into(),
        }
    }

    pub fn is_dom(&self) -> bool {
        !matches!(self, DomSource::PixelsOnly)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaptureManifest {
    pub format_version: String,
    pub captured_at: DateTime<Utc>,
    pub os: String,
    pub backend: String,
    #[serde(default)]
    pub dom_source: DomSource,
    pub app_name: String,
    pub window_title: String,
    pub original_width: f32,
    pub original_height: f32,
    pub scale_factor: f32,
    pub capture_mode: CaptureMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crop_rect: Option<Rect>,
    #[serde(default)]
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureMode {
    Region,
    ActiveWindow,
    WindowPick,
    FullScreen,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UiNode {
    pub id: String,
    /// Stable ID linking back to `data-archura-id` in `dom_html` (for surgical HTML redaction).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dom_id: Option<String>,
    pub role: Role,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub href: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(default)]
    pub states: NodeStates,
    #[serde(alias = "original_bounds")]
    pub bounds: Rect,
    #[serde(default)]
    pub style: VisualStyle,
    #[serde(default)]
    pub source: ContentSource,
    /// Verbatim inline `<svg>...</svg>` markup captured from web DOMs for true vector SVG export.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inline_svg: Option<String>,
    /// Fields that no concrete source could verify for this node (enforces honesty over guessing).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unresolved_fields: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub raw_attrs: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<UiNode>,
}

impl UiNode {
    pub fn new(id: impl Into<String>, role: Role, bounds: Rect) -> Self {
        Self {
            id: id.into(),
            dom_id: None,
            role,
            tag: None,
            href: None,
            name: None,
            text: None,
            value: None,
            states: NodeStates::default(),
            bounds,
            style: VisualStyle::default(),
            source: ContentSource::Semantic,
            inline_svg: None,
            unresolved_fields: Vec::new(),
            raw_attrs: BTreeMap::new(),
            children: Vec::new(),
        }
    }

    pub fn display_text(&self) -> Option<&str> {
        self.text
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| self.name.as_deref().filter(|s| !s.trim().is_empty()))
            .or_else(|| self.value.as_deref().filter(|s| !s.trim().is_empty()))
    }

    pub fn is_pixel_backed(&self) -> bool {
        matches!(
            self.source,
            ContentSource::HybridImage { .. } | ContentSource::PixelFallback { .. }
        )
    }

    pub fn asset_id(&self) -> Option<&str> {
        match &self.source {
            ContentSource::Semantic => None,
            ContentSource::HybridImage { asset_id } | ContentSource::PixelFallback { asset_id } => {
                Some(asset_id.as_str())
            }
        }
    }

    pub fn node_count(&self) -> usize {
        1 + self.children.iter().map(UiNode::node_count).sum::<usize>()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Window,
    Dialog,
    Panel,
    Toolbar,
    MenuBar,
    Menu,
    MenuItem,
    StatusBar,
    Button,
    Text,
    Heading,
    Input,
    Checkbox,
    Radio,
    Slider,
    ProgressBar,
    TabList,
    Tab,
    TabPanel,
    ScrollArea,
    List,
    ListItem,
    Tree,
    TreeItem,
    Table,
    TableRow,
    TableCell,
    Image,
    Icon,
    Canvas,
    Svg,
    Link,
    Separator,
    Generic,
}

impl Role {
    pub fn label(self) -> &'static str {
        match self {
            Role::Window => "Window",
            Role::Dialog => "Dialog",
            Role::Panel => "Panel",
            Role::Toolbar => "Toolbar",
            Role::MenuBar => "MenuBar",
            Role::Menu => "Menu",
            Role::MenuItem => "MenuItem",
            Role::StatusBar => "StatusBar",
            Role::Button => "Button",
            Role::Text => "Text",
            Role::Heading => "Heading",
            Role::Input => "Input",
            Role::Checkbox => "Checkbox",
            Role::Radio => "Radio",
            Role::Slider => "Slider",
            Role::ProgressBar => "ProgressBar",
            Role::TabList => "TabList",
            Role::Tab => "Tab",
            Role::TabPanel => "TabPanel",
            Role::ScrollArea => "ScrollArea",
            Role::List => "List",
            Role::ListItem => "ListItem",
            Role::Tree => "Tree",
            Role::TreeItem => "TreeItem",
            Role::Table => "Table",
            Role::TableRow => "TableRow",
            Role::TableCell => "TableCell",
            Role::Image => "Image",
            Role::Icon => "Icon",
            Role::Canvas => "Canvas",
            Role::Svg => "Svg",
            Role::Link => "Link",
            Role::Separator => "Separator",
            Role::Generic => "Generic",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeStates {
    #[serde(default = "default_true")]
    pub visible: bool,
    #[serde(default)]
    pub offscreen: bool,
    #[serde(default)]
    pub selected: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked: Option<bool>,
    #[serde(default)]
    pub disabled: bool,
    #[serde(default)]
    pub focused: bool,
    #[serde(default)]
    pub redacted: bool,
}

fn default_true() -> bool {
    true
}

impl Default for NodeStates {
    fn default() -> Self {
        Self {
            visible: true,
            offscreen: false,
            selected: false,
            checked: None,
            disabled: false,
            focused: false,
            redacted: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Rect {
    pub const fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    pub fn right(self) -> f32 {
        self.x + self.width
    }

    pub fn bottom(self) -> f32 {
        self.y + self.height
    }

    pub fn area(self) -> f32 {
        self.width.max(0.0) * self.height.max(0.0)
    }

    pub fn is_empty(self) -> bool {
        self.width <= 0.5 || self.height <= 0.5
    }

    pub fn contains_point(self, px: f32, py: f32) -> bool {
        px >= self.x && px <= self.right() && py >= self.y && py <= self.bottom()
    }

    pub fn intersects(self, other: Rect) -> bool {
        self.x < other.right()
            && self.right() > other.x
            && self.y < other.bottom()
            && self.bottom() > other.y
    }

    pub fn intersection(self, other: Rect) -> Option<Rect> {
        let x1 = self.x.max(other.x);
        let y1 = self.y.max(other.y);
        let x2 = self.right().min(other.right());
        let y2 = self.bottom().min(other.bottom());
        if x2 > x1 && y2 > y1 {
            Some(Rect::new(x1, y1, x2 - x1, y2 - y1))
        } else {
            None
        }
    }

    pub fn translate(self, dx: f32, dy: f32) -> Rect {
        Rect::new(self.x + dx, self.y + dy, self.width, self.height)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    #[serde(default = "default_alpha")]
    pub a: u8,
}

fn default_alpha() -> u8 {
    255
}

impl Color {
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 255 }
    }

    pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    pub fn to_hex(self) -> String {
        if self.a == 255 {
            format!("#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
        } else {
            format!("#{:02x}{:02x}{:02x}{:02x}", self.r, self.g, self.b, self.a)
        }
    }

    pub fn to_css(self) -> String {
        if self.a == 255 {
            self.to_hex()
        } else {
            format!(
                "rgba({}, {}, {}, {:.3})",
                self.r,
                self.g,
                self.b,
                self.a as f32 / 255.0
            )
        }
    }

    pub fn parse_css(raw: &str) -> Option<Self> {
        let s = raw.trim();
        if let Some(hex) = s.strip_prefix('#') {
            return match hex.len() {
                6 => Some(Color::rgb(
                    u8::from_str_radix(&hex[0..2], 16).ok()?,
                    u8::from_str_radix(&hex[2..4], 16).ok()?,
                    u8::from_str_radix(&hex[4..6], 16).ok()?,
                )),
                8 => Some(Color::rgba(
                    u8::from_str_radix(&hex[0..2], 16).ok()?,
                    u8::from_str_radix(&hex[2..4], 16).ok()?,
                    u8::from_str_radix(&hex[4..6], 16).ok()?,
                    u8::from_str_radix(&hex[6..8], 16).ok()?,
                )),
                3 => {
                    let r = u8::from_str_radix(&hex[0..1], 16).ok()?;
                    let g = u8::from_str_radix(&hex[1..2], 16).ok()?;
                    let b = u8::from_str_radix(&hex[2..3], 16).ok()?;
                    Some(Color::rgb(r * 17, g * 17, b * 17))
                }
                4 => {
                    let r = u8::from_str_radix(&hex[0..1], 16).ok()?;
                    let g = u8::from_str_radix(&hex[1..2], 16).ok()?;
                    let b = u8::from_str_radix(&hex[2..3], 16).ok()?;
                    let a = u8::from_str_radix(&hex[3..4], 16).ok()?;
                    Some(Color::rgba(r * 17, g * 17, b * 17, a * 17))
                }
                _ => None,
            };
        }
        let lower = s.to_ascii_lowercase();
        match lower.as_str() {
            "transparent" => return Some(Color::rgba(0, 0, 0, 0)),
            "black" => return Some(Color::rgb(0, 0, 0)),
            "white" => return Some(Color::rgb(255, 255, 255)),
            "red" => return Some(Color::rgb(255, 0, 0)),
            "green" => return Some(Color::rgb(0, 128, 0)),
            "lime" => return Some(Color::rgb(0, 255, 0)),
            "blue" => return Some(Color::rgb(0, 0, 255)),
            "yellow" => return Some(Color::rgb(255, 255, 0)),
            "cyan" | "aqua" => return Some(Color::rgb(0, 255, 255)),
            "magenta" | "fuchsia" => return Some(Color::rgb(255, 0, 255)),
            "gray" | "grey" => return Some(Color::rgb(128, 128, 128)),
            "silver" => return Some(Color::rgb(192, 192, 192)),
            "orange" => return Some(Color::rgb(255, 165, 0)),
            _ => {}
        }
        if let Some(inner) = lower
            .strip_prefix("rgba(")
            .or_else(|| lower.strip_prefix("rgb("))
            .and_then(|v| v.strip_suffix(')'))
        {
            let parts: Vec<&str> = inner
                .split(|c| c == ',' || c == '/' || c == ' ')
                .filter(|p| !p.is_empty())
                .collect();
            if parts.len() >= 3 {
                let parse_ch = |p: &str| -> Option<u8> {
                    if let Some(pct) = p.strip_suffix('%') {
                        Some((pct.parse::<f32>().ok()?.clamp(0.0, 100.0) * 2.55).round() as u8)
                    } else {
                        Some(p.parse::<f32>().ok()?.clamp(0.0, 255.0).round() as u8)
                    }
                };
                let r = parse_ch(parts[0])?;
                let g = parse_ch(parts[1])?;
                let b = parse_ch(parts[2])?;
                let a = if parts.len() >= 4 {
                    let af = if let Some(pct) = parts[3].strip_suffix('%') {
                        pct.parse::<f32>().ok()?.clamp(0.0, 100.0) / 100.0
                    } else {
                        parts[3].parse::<f32>().ok()?.clamp(0.0, 1.0)
                    };
                    (af * 255.0).round() as u8
                } else {
                    255
                };
                return Some(Color::rgba(r, g, b, a));
            }
        }
        if let Some(inner) = lower
            .strip_prefix("color(srgb ")
            .and_then(|v| v.strip_suffix(')'))
        {
            let parts: Vec<&str> = inner
                .split(|c| c == '/' || c == ' ')
                .filter(|p| !p.is_empty())
                .collect();
            if parts.len() >= 3 {
                let r = (parts[0].parse::<f32>().ok()?.clamp(0.0, 1.0) * 255.0).round() as u8;
                let g = (parts[1].parse::<f32>().ok()?.clamp(0.0, 1.0) * 255.0).round() as u8;
                let b = (parts[2].parse::<f32>().ok()?.clamp(0.0, 1.0) * 255.0).round() as u8;
                let a = if parts.len() >= 4 {
                    let af = if let Some(pct) = parts[3].strip_suffix('%') {
                        pct.parse::<f32>().ok()?.clamp(0.0, 100.0) / 100.0
                    } else {
                        parts[3].parse::<f32>().ok()?.clamp(0.0, 1.0)
                    };
                    (af * 255.0).round() as u8
                } else {
                    255
                };
                return Some(Color::rgba(r, g, b, a));
            }
        }
        None
    }

    pub fn luminance(self) -> f32 {
        (0.2126 * self.r as f32 + 0.7152 * self.g as f32 + 0.0722 * self.b as f32) / 255.0
    }

    pub fn contrasting_text(self) -> Color {
        if self.luminance() > 0.55 {
            Color::rgb(22, 24, 30)
        } else {
            Color::rgb(240, 242, 248)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TextAlign {
    #[default]
    Left,
    Center,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum StyleProvenance {
    /// Exact computed CSS / DOM style or terminal config.
    ExactDom,
    /// Ground-truth rendered platform font verified via CDP `CSS.getPlatformFontsForNode`.
    CdpPlatformFont,
    /// Directly reported by native OS accessibility API (AT-SPI2 TextProxy / AX / UIA).
    NativeAccessibility,
    /// Measured from screen pixels when the accessibility tree omitted style metadata.
    SampledFromPixels,
    /// Not resolved by any concrete source.
    #[default]
    Unresolved,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VisualStyle {
    #[serde(default)]
    pub provenance: StyleProvenance,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bg_color: Option<Color>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fg_color: Option<Color>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub border_color: Option<Color>,
    #[serde(default)]
    pub border_width: f32,
    #[serde(default)]
    pub border_radius: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub font_family: Option<String>,
    #[serde(default = "default_font_size")]
    pub font_size: f32,
    #[serde(default = "default_font_weight")]
    pub font_weight: u16,
    #[serde(default)]
    pub italic: bool,
    #[serde(default)]
    pub underline: bool,
    #[serde(default = "default_opacity")]
    pub opacity: f32,
    #[serde(default)]
    pub text_align: TextAlign,
    #[serde(default)]
    pub padding: f32,
}

fn default_font_size() -> f32 {
    14.0
}

fn default_font_weight() -> u16 {
    400
}

fn default_opacity() -> f32 {
    1.0
}

impl Default for VisualStyle {
    fn default() -> Self {
        Self {
            provenance: StyleProvenance::Unresolved,
            bg_color: None,
            fg_color: None,
            border_color: None,
            border_width: 0.0,
            border_radius: 0.0,
            font_family: None,
            font_size: default_font_size(),
            font_weight: default_font_weight(),
            italic: false,
            underline: false,
            opacity: default_opacity(),
            text_align: TextAlign::Left,
            padding: 0.0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ContentSource {
    #[default]
    Semantic,
    /// Object has semantic metadata plus a cropped image/canvas/icon asset.
    HybridImage { asset_id: String },
    /// Opaque pixel crop used when no DOM exists for this region.
    PixelFallback { asset_id: String },
}
