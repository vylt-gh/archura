use super::{DomCaptureResult, DomProvider};
use crate::compositor::WindowTarget;
use anyhow::Result;
use archura_core::Rect;

pub struct NativeA11yProvider;

impl DomProvider for NativeA11yProvider {
    fn name(&self) -> &'static str {
        #[cfg(target_os = "linux")]
        {
            "atspi2"
        }
        #[cfg(target_os = "macos")]
        {
            "macos-ax"
        }
        #[cfg(target_os = "windows")]
        {
            "windows-uia"
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
        {
            "none"
        }
    }

    fn priority(&self) -> u8 {
        40
    }

    fn can_handle(&self, _target: &WindowTarget) -> bool {
        true
    }

    fn capture(
        &self,
        target: &WindowTarget,
        _crop_in_window: Option<Rect>,
    ) -> Result<Option<DomCaptureResult>> {
        #[cfg(target_os = "linux")]
        {
            linux_atspi::capture_window_atspi(target)
        }
        #[cfg(target_os = "macos")]
        {
            macos_ax::capture_window_ax(target)
        }
        #[cfg(target_os = "windows")]
        {
            windows_uia::capture_window_uia(target)
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
        {
            let _ = target;
            Ok(None)
        }
    }
}

#[cfg(target_os = "linux")]
pub mod linux_atspi {
    use super::super::DomCaptureResult;
    use crate::compositor::WindowTarget;
    use anyhow::{Context, Result};
    use archura_core::{
        Color, DomSource, NodeStates, Rect, Role, StyleProvenance, TextAlign, UiNode, VisualStyle,
    };
    use atspi_common::{CoordType, Role as AtspiRole, State as AtspiState};
    use atspi_proxies::accessible::{AccessibleProxy, ObjectRefExt};
    use atspi_proxies::bus::StatusProxy;
    use atspi_proxies::component::ComponentProxy;
    use atspi_proxies::text::TextProxy;
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use zbus::Connection;

    const MAX_DEPTH: usize = 128;
    const MAX_NODES: usize = 16000;

    fn block_on<F: std::future::Future>(fut: F) -> F::Output {
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            tokio::task::block_in_place(|| handle.block_on(fut))
        } else {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("failed to build tokio runtime for AT-SPI");
            rt.block_on(fut)
        }
    }

    pub fn is_atspi_enabled() -> (bool, usize, usize) {
        block_on(async {
            let mut enabled = false;
            let mut apps_n = 0usize;
            let mut wins_n = 0usize;
            if let Ok(session) = Connection::session().await
                && let Ok(status) = StatusProxy::new(&session).await
            {
                enabled = status.is_enabled().await.unwrap_or(false);
            }
            if let Ok(conn) = connect_a11y_bus().await
                && let Ok(desktop) = desktop_proxy(&conn).await
                && let Ok(apps) = desktop.get_children().await
            {
                apps_n = apps.len();
                for a in apps {
                    if let Ok(proxy) = a.as_accessible_proxy(&conn).await
                        && let Ok(c) = proxy.child_count().await
                    {
                        wins_n += c.max(0) as usize;
                    }
                }
            }
            (enabled, apps_n, wins_n)
        })
    }

    pub fn enable_atspi_status() -> Result<bool> {
        block_on(async {
            let session = Connection::session().await?;
            let status = StatusProxy::new(&session).await?;
            status.set_is_enabled(true).await?;
            let _ = status.set_screen_reader_enabled(true).await;
            Ok(status.is_enabled().await.unwrap_or(false))
        })
    }

    pub fn capture_window_atspi(target: &WindowTarget) -> Result<Option<DomCaptureResult>> {
        capture_window_atspi_inner(target, false)
    }

    /// Captures ONLY native browser chrome (vertical/horizontal tabs, address bar, toolbar buttons)
    /// via AT-SPI2, stopping immediately at `DocumentWeb` so webpage content is not re-walked.
    pub fn capture_browser_chrome_atspi(target: &WindowTarget) -> Result<Option<DomCaptureResult>> {
        capture_window_atspi_inner(target, true)
    }

    /// Queries the exact screen-space bounding box of the browser's `DocumentWeb` viewport
    /// via AT-SPI2 so `dom_snapshot.js` aligns the webpage to 0.0px accuracy (even with window borders!).
    pub fn query_document_web_rect(target: &WindowTarget) -> Option<Rect> {
        block_on(async {
            let conn = connect_a11y_bus().await.ok()?;
            let desktop = desktop_proxy(&conn).await.ok()?;
            let apps = desktop.get_children().await.ok()?;
            let cls_lower = target.app_class.trim().to_lowercase();
            let cls_short = cls_lower.rsplit('.').next().unwrap_or(&cls_lower);
            let title_lower = target.title.trim().to_lowercase();
            let mut fallback: Option<Rect> = None;
            for app_ref in apps {
                let Ok(app) = app_ref.as_accessible_proxy(&conn).await else {
                    continue;
                };
                let app_name = app.name().await.unwrap_or_default().to_lowercase();
                if app_name.is_empty()
                    || (!app_name.contains(cls_short) && !cls_lower.contains(&app_name))
                {
                    continue;
                }
                for win_ref in app.get_children().await.unwrap_or_default() {
                    if let Ok(win) = win_ref.as_accessible_proxy(&conn).await
                        && let Some(r) = find_document_web_extents(&conn, &win, 0).await
                    {
                        let wt = win.name().await.unwrap_or_default().trim().to_lowercase();
                        if !title_lower.is_empty()
                            && !wt.is_empty()
                            && (wt == title_lower
                                || wt.contains(&title_lower)
                                || title_lower.contains(&wt))
                        {
                            return Some(r);
                        }
                        if fallback.is_none() {
                            fallback = Some(r);
                        }
                    }
                }
            }
            fallback
        })
    }

    fn find_document_web_extents<'a>(
        conn: &'a Connection,
        proxy: &'a AccessibleProxy<'a>,
        depth: usize,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<Rect>> + 'a>> {
        Box::pin(async move {
            if depth > 14 {
                return None;
            }
            if proxy.get_role().await.ok() == Some(AtspiRole::DocumentWeb) {
                let r = read_extents(conn, proxy).await?;
                if r.width > 100.0 && r.height > 100.0 {
                    return Some(r);
                }
            }
            for child_ref in proxy.get_children().await.unwrap_or_default().into_iter().take(40) {
                if let Ok(ch) = child_ref.as_accessible_proxy(conn).await
                    && let Some(r) = find_document_web_extents(conn, &ch, depth + 1).await
                {
                    return Some(r);
                }
            }
            None
        })
    }

    fn capture_window_atspi_inner(
        target: &WindowTarget,
        skip_document_web: bool,
    ) -> Result<Option<DomCaptureResult>> {
        block_on(async {
            let Ok(conn) = connect_a11y_bus().await else {
                return Ok(None);
            };
            let desktop = desktop_proxy(&conn).await?;
            let apps = desktop.get_children().await.unwrap_or_default();

            let cap_lower = target.title.trim().to_lowercase();
            let cls_lower = target.app_class.trim().to_lowercase();
            let cls_short = cls_lower.rsplit('.').next().unwrap_or(&cls_lower);

            struct Candidate {
                app_name: String,
                title: String,
                bounds: Rect,
                active: bool,
                obj_ref: atspi_common::ObjectRefOwned,
            }

            let mut candidates = Vec::new();
            for app_ref in apps {
                let Ok(app) = app_ref.as_accessible_proxy(&conn).await else {
                    continue;
                };
                let app_name = app.name().await.unwrap_or_default();
                if app_name.to_lowercase().contains("archura") {
                    continue;
                }
                let children = app.get_children().await.unwrap_or_default();
                for win_ref in children {
                    let Ok(win) = win_ref.as_accessible_proxy(&conn).await else {
                        continue;
                    };
                    let title = win.name().await.unwrap_or_default();
                    let states = win.get_state().await.unwrap_or_default();
                    let bounds = read_extents(&conn, &win).await.unwrap_or_default();
                    candidates.push(Candidate {
                        app_name: app_name.clone(),
                        title,
                        bounds,
                        active: states.contains(AtspiState::Active),
                        obj_ref: win_ref,
                    });
                }
            }

            let selected_idx = candidates
                .iter()
                .position(|c| !cap_lower.is_empty() && c.title.trim().to_lowercase() == cap_lower)
                .or_else(|| {
                    candidates.iter().position(|c| {
                        let ct = c.title.trim().to_lowercase();
                        !cap_lower.is_empty()
                            && !ct.is_empty()
                            && (ct.contains(&cap_lower) || cap_lower.contains(&ct))
                    })
                })
                .or_else(|| {
                    candidates.iter().position(|c| {
                        let ca = c.app_name.trim().to_lowercase();
                        !cls_short.is_empty()
                            && (ca == cls_lower || ca == cls_short || ca.contains(cls_short))
                            && !c.bounds.is_empty()
                    })
                })
                .or_else(|| {
                    if target.active {
                        candidates.iter().position(|c| {
                            c.active
                                && !c.app_name.eq_ignore_ascii_case("plasmashell")
                                && !c.app_name.eq_ignore_ascii_case("krunner")
                        })
                    } else {
                        None
                    }
                });

            let Some(idx) = selected_idx else {
                return Ok(None);
            };

            let chosen = candidates.swap_remove(idx);
            let Ok(win_proxy) = chosen.obj_ref.as_accessible_proxy(&conn).await else {
                return Ok(None);
            };

            let counter = AtomicUsize::new(1);
            let Some(mut root) =
                walk_deep(&conn, &win_proxy, 0, &counter, skip_document_web).await
            else {
                return Ok(None);
            };
            collapse_empty_wrappers(&mut root);

            if root.node_count() <= 1 && root.display_text().is_none() {
                return Ok(None);
            }

            let w = if !root.bounds.is_empty() {
                root.bounds.width
            } else {
                target.effective_rect().width.max(1.0)
            };
            let h = if !root.bounds.is_empty() {
                root.bounds.height
            } else {
                target.effective_rect().height.max(1.0)
            };

            Ok(Some(DomCaptureResult {
                dom_source: DomSource::Accessibility {
                    backend: "AT-SPI2".into(),
                },
                root,
                dom_html: None,
                font_face_css: None,
                assets: BTreeMap::new(),
                width: w,
                height: h,
                scale_factor: detect_scale_factor(),
                notes: Vec::new(),
                needs_pixel_enrichment: true,
            }))
        })
    }

    async fn connect_a11y_bus() -> Result<Connection> {
        let session = Connection::session().await?;
        let bus_proxy = atspi_proxies::bus::BusProxy::new(&session).await?;
        let addr = bus_proxy.get_address().await?;
        let conn = zbus::connection::Builder::address(addr.as_str())?
            .build()
            .await
            .context("failed to connect to AT-SPI2 bus")?;
        Ok(conn)
    }

    async fn desktop_proxy(conn: &Connection) -> Result<AccessibleProxy<'_>> {
        AccessibleProxy::builder(conn)
            .destination("org.a11y.atspi.Registry")?
            .path("/org/a11y/atspi/accessible/root")?
            .build()
            .await
            .context("failed to bind AT-SPI desktop root")
    }

    async fn read_extents(conn: &Connection, proxy: &AccessibleProxy<'_>) -> Option<Rect> {
        let comp = ComponentProxy::builder(conn)
            .destination(proxy.inner().destination().to_owned())
            .ok()?
            .path(proxy.inner().path().to_owned())
            .ok()?
            .build()
            .await
            .ok()?;
        let (x, y, w, h) = comp.get_extents(CoordType::Screen).await.ok()?;
        if w < 0 || h < 0 {
            return None;
        }
        Some(Rect::new(x as f32, y as f32, w as f32, h as f32))
    }

    async fn read_text_and_style(
        conn: &Connection,
        proxy: &AccessibleProxy<'_>,
    ) -> Option<(Option<String>, VisualStyle)> {
        let text_proxy = TextProxy::builder(conn)
            .destination(proxy.inner().destination().to_owned())
            .ok()?
            .path(proxy.inner().path().to_owned())
            .ok()?
            .build()
            .await
            .ok()?;

        let mut style = VisualStyle::default();
        if let Ok(attrs) = text_proxy.get_default_attributes().await {
            apply_text_attrs(&attrs, &mut style);
        }
        if let Ok((run_attrs, _, _)) = text_proxy.get_attribute_run(0, false).await {
            apply_text_attrs(&run_attrs, &mut style);
        }

        let count = text_proxy.character_count().await.unwrap_or(0);
        let text = if count > 0 {
            text_proxy
                .get_text(0, count.min(16_384))
                .await
                .ok()
                .map(|s| s.replace('\u{FFFC}', ""))
                .filter(|s| !s.trim().is_empty())
        } else {
            None
        };
        Some((text, style))
    }

    fn apply_text_attrs(
        attrs: &std::collections::HashMap<String, String>,
        style: &mut VisualStyle,
    ) {
        let mut any = false;
        if let Some(fam) = attrs.get("family-name")
            && !fam.trim().is_empty()
        {
            style.font_family = Some(fam.trim().to_string());
            any = true;
        }
        if let Some(sz) = attrs.get("size") {
            let sz_trim = sz.trim();
            if let Ok(val) = sz_trim
                .trim_end_matches("pt")
                .trim_end_matches("px")
                .trim()
                .parse::<f32>()
                && val > 4.0
                && val < 96.0
            {
                let px = if sz_trim.ends_with("px") {
                    val
                } else {
                    val * 1.333
                };
                style.font_size = px.clamp(9.0, 48.0);
                any = true;
            }
        }
        if let Some(w) = attrs.get("weight")
            && let Ok(weight) = w.trim().parse::<u16>()
        {
            style.font_weight = weight.clamp(100, 900);
            any = true;
        }
        if let Some(st) = attrs.get("style")
            && (st.contains("italic") || st.contains("oblique"))
        {
            style.italic = true;
            any = true;
        }
        if let Some(just) = attrs.get("justification") {
            style.text_align = match just.trim() {
                "center" => TextAlign::Center,
                "right" => TextAlign::Right,
                _ => TextAlign::Left,
            };
            any = true;
        }
        if let Some(fg) = attrs.get("fg-color").and_then(|s| parse_atspi_rgb(s)) {
            style.fg_color = Some(fg);
            any = true;
        }
        if let Some(bg) = attrs.get("bg-color").and_then(|s| parse_atspi_rgb(s))
            && bg != Color::rgb(0, 0, 0)
        {
            style.bg_color = Some(bg);
            any = true;
        }
        if any {
            style.provenance = StyleProvenance::NativeAccessibility;
        }
    }

    fn parse_atspi_rgb(s: &str) -> Option<Color> {
        let parts: Vec<u16> = s
            .split(',')
            .filter_map(|p| p.trim().parse::<u16>().ok())
            .collect();
        if parts.len() >= 3 {
            let scale = |v: u16| if v > 255 { (v / 257) as u8 } else { v as u8 };
            Some(Color::rgb(
                scale(parts[0]),
                scale(parts[1]),
                scale(parts[2]),
            ))
        } else {
            None
        }
    }

    fn walk_deep<'a>(
        conn: &'a Connection,
        proxy: &'a AccessibleProxy<'a>,
        depth: usize,
        counter: &'a AtomicUsize,
        skip_document_web: bool,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<UiNode>> + 'a>> {
        Box::pin(async move {
            if depth > MAX_DEPTH || counter.load(Ordering::Relaxed) >= MAX_NODES {
                return None;
            }

            let atspi_role = proxy.get_role().await.unwrap_or(AtspiRole::Unknown);
            if skip_document_web && atspi_role == AtspiRole::DocumentWeb {
                return None;
            }
            let role = map_atspi_role(atspi_role);
            let states_set = proxy.get_state().await.unwrap_or_default();

            let visible = states_set.contains(AtspiState::Visible);
            let showing = states_set.contains(AtspiState::Showing);
            if !visible || !showing {
                return None;
            }

            let ifaces = proxy.get_interfaces().await.unwrap_or_default();
            let has_component = ifaces.contains(atspi_common::Interface::Component);
            let has_text = ifaces.contains(atspi_common::Interface::Text);

            let bounds = if has_component {
                read_extents(conn, proxy).await.unwrap_or_default()
            } else {
                Rect::default()
            };

            let id_num = counter.fetch_add(1, Ordering::Relaxed);
            let mut node = UiNode::new(format!("a-{id_num}"), role, bounds);
            node.dom_id = Some(node.id.clone());

            if let Ok(name) = proxy.name().await
                && !name.trim().is_empty()
            {
                node.name = Some(name);
            }
            if let Ok(desc) = proxy.description().await
                && !desc.trim().is_empty()
            {
                node.raw_attrs.insert("a11y_desc".into(), desc);
            }
            if has_text
                && let Some((txt, text_style)) = read_text_and_style(conn, proxy).await
            {
                if let Some(t) = txt {
                    node.text = Some(t);
                }
                node.style = text_style;
            }

            if atspi_role == AtspiRole::SpinButton {
                node.raw_attrs.insert("archura_spinbutton".into(), "1".into());
            } else if atspi_role == AtspiRole::ComboBox {
                node.raw_attrs.insert("archura_combobox".into(), "1".into());
            } else if atspi_role == AtspiRole::ScrollBar {
                node.raw_attrs.insert("archura_scrollbar".into(), "1".into());
            } else if atspi_role == AtspiRole::ToggleButton {
                node.raw_attrs.insert("archura_toggle".into(), "1".into());
            }
            let is_icon_only_name = node
                .name
                .as_deref()
                .map(|s| {
                    let t = s.trim();
                    t.is_empty()
                        || t.eq_ignore_ascii_case("menu")
                        || t.ends_with("-symbolic")
                })
                .unwrap_or(true);
            if role == Role::Button
                && node.text.is_none()
                && is_icon_only_name
                && bounds.width > 8.0
                && bounds.height > 8.0
                && bounds.width <= 54.0
                && bounds.height <= 54.0
            {
                node.raw_attrs
                    .insert("archura_icon_button".into(), "true".into());
            }

            if let Ok(attrs) = proxy.get_attributes().await {
                if let Some(tag) = attrs.get("tag") {
                    node.tag = Some(tag.to_lowercase());
                    apply_dom_tag(tag, &mut node);
                }
                if let Some(align) = attrs.get("text-align") {
                    node.style.text_align = match align.trim() {
                        "center" => TextAlign::Center,
                        "right" | "end" => TextAlign::Right,
                        _ => TextAlign::Left,
                    };
                }
                for (k, v) in attrs {
                    node.raw_attrs.insert(k, v);
                }
            }

            node.states = NodeStates {
                visible,
                offscreen: false,
                selected: states_set.contains(AtspiState::Selected),
                checked: if matches!(role, Role::Checkbox | Role::Radio)
                    || states_set.contains(AtspiState::Checkable)
                {
                    Some(states_set.contains(AtspiState::Checked))
                } else {
                    None
                },
                disabled: !states_set.contains(AtspiState::Enabled)
                    && !states_set.contains(AtspiState::Sensitive),
                focused: states_set.contains(AtspiState::Focused),
                redacted: false,
            };

            let children_refs = proxy.get_children().await.unwrap_or_default();
            for child_ref in children_refs.into_iter().take(2000) {
                if let Ok(child_proxy) = child_ref.as_accessible_proxy(conn).await
                    && let Some(child_node) =
                        walk_deep(conn, &child_proxy, depth + 1, counter, skip_document_web).await
                {
                    node.children.push(child_node);
                }
            }

            Some(node)
        })
    }

    /// Flattens redundant single-child anonymous container wrappers (`Panel`/`Generic`)
    /// so deep GTK4/Qt/browser trees remain compact and fast.
    pub fn collapse_empty_wrappers(node: &mut UiNode) {
        for c in &mut node.children {
            collapse_empty_wrappers(c);
        }
        let mut flattened = Vec::with_capacity(node.children.len());
        for child in std::mem::take(&mut node.children) {
            let is_empty_wrapper = matches!(child.role, Role::Panel | Role::Generic)
                && child.display_text().is_none()
                && !child.is_pixel_backed()
                && child.style.bg_color.is_none()
                && child.style.border_color.is_none()
                && child.children.len() == 1;
            if is_empty_wrapper {
                flattened.extend(child.children);
            } else {
                flattened.push(child);
            }
        }
        node.children = flattened;
    }

    fn apply_dom_tag(tag: &str, node: &mut UiNode) {
        let has_native_style = node.style.provenance == StyleProvenance::NativeAccessibility;
        match tag.to_lowercase().as_str() {
            "h1" => {
                node.role = Role::Heading;
                if !has_native_style {
                    node.style.font_size = 24.0;
                    node.style.font_weight = 700;
                }
            }
            "h2" => {
                node.role = Role::Heading;
                if !has_native_style {
                    node.style.font_size = 20.0;
                    node.style.font_weight = 700;
                }
            }
            "h3" | "h4" => {
                node.role = Role::Heading;
                if !has_native_style {
                    node.style.font_size = 16.5;
                    node.style.font_weight = 600;
                }
            }
            "a" => node.role = Role::Link,
            "button" => node.role = Role::Button,
            "img" => node.role = Role::Image,
            "svg" => node.role = Role::Svg,
            "canvas" => node.role = Role::Canvas,
            "input" | "textarea" | "select" => node.role = Role::Input,
            "hr" => node.role = Role::Separator,
            _ => {}
        }
    }

    fn map_atspi_role(role: AtspiRole) -> Role {
        match role {
            AtspiRole::Frame | AtspiRole::Window | AtspiRole::Application => Role::Window,
            AtspiRole::Dialog | AtspiRole::Alert => Role::Dialog,
            AtspiRole::Panel | AtspiRole::Filler | AtspiRole::Grouping | AtspiRole::Section => {
                Role::Panel
            }
            AtspiRole::ToolBar => Role::Toolbar,
            AtspiRole::MenuBar => Role::MenuBar,
            AtspiRole::Menu | AtspiRole::PopupMenu => Role::Menu,
            AtspiRole::MenuItem | AtspiRole::CheckMenuItem | AtspiRole::RadioMenuItem => {
                Role::MenuItem
            }
            AtspiRole::StatusBar => Role::StatusBar,
            AtspiRole::Button
            | AtspiRole::PushButtonMenu
            | AtspiRole::ToggleButton
            | AtspiRole::SpinButton => Role::Button,
            AtspiRole::Label
            | AtspiRole::Paragraph
            | AtspiRole::Static
            | AtspiRole::DocumentText
            | AtspiRole::DocumentWeb => Role::Text,
            AtspiRole::Heading => Role::Heading,
            AtspiRole::Entry | AtspiRole::Text | AtspiRole::PasswordText | AtspiRole::ComboBox => {
                Role::Input
            }
            AtspiRole::CheckBox => Role::Checkbox,
            AtspiRole::RadioButton => Role::Radio,
            AtspiRole::Slider | AtspiRole::ScrollBar => Role::Slider,
            AtspiRole::ProgressBar => Role::ProgressBar,
            AtspiRole::PageTabList => Role::TabList,
            AtspiRole::PageTab => Role::Tab,
            AtspiRole::ScrollPane => Role::ScrollArea,
            AtspiRole::List | AtspiRole::ListBox => Role::List,
            AtspiRole::ListItem => Role::ListItem,
            AtspiRole::Tree | AtspiRole::TreeTable => Role::Tree,
            AtspiRole::TreeItem => Role::TreeItem,
            AtspiRole::Table => Role::Table,
            AtspiRole::TableRow => Role::TableRow,
            AtspiRole::TableCell | AtspiRole::TableColumnHeader | AtspiRole::TableRowHeader => {
                Role::TableCell
            }
            AtspiRole::Image | AtspiRole::Icon => Role::Image,
            AtspiRole::Canvas => Role::Canvas,
            AtspiRole::Link => Role::Link,
            AtspiRole::Separator => Role::Separator,
            _ => Role::Generic,
        }
    }

    fn detect_scale_factor() -> f32 {
        std::env::var("QT_SCALE_FACTOR")
            .or_else(|_| std::env::var("GDK_SCALE"))
            .ok()
            .and_then(|v| v.parse::<f32>().ok())
            .filter(|v| *v >= 1.0 && *v <= 4.0)
            .unwrap_or(1.0)
    }
}

#[cfg(target_os = "macos")]
mod macos_ax {
    use super::super::DomCaptureResult;
    use crate::compositor::WindowTarget;
    use anyhow::Result;

    pub fn capture_window_ax(_target: &WindowTarget) -> Result<Option<DomCaptureResult>> {
        // macOS AXUIElement integration hook (Tier 1 browser bridge & CDP already work natively on macOS)
        Ok(None)
    }
}

#[cfg(target_os = "windows")]
mod windows_uia {
    use super::super::DomCaptureResult;
    use crate::compositor::WindowTarget;
    use anyhow::Result;

    pub fn capture_window_uia(_target: &WindowTarget) -> Result<Option<DomCaptureResult>> {
        // Windows IUIAutomation integration hook (Tier 1 browser bridge & CDP already work natively on Windows)
        Ok(None)
    }
}
