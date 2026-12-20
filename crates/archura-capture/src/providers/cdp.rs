use super::web_snapshot::{
    WebSnapshotPayload, build_eval_expression, inline_pending_assets, snapshot_to_result,
};
use super::{DomCaptureResult, DomProvider};
use crate::compositor::WindowTarget;
use anyhow::{Context, Result, bail};
use archura_core::{DomSource, Rect, StyleProvenance};
use serde::Deserialize;
use std::collections::{BTreeSet, HashMap};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;
use tungstenite::Message;

pub struct CdpProvider;

#[derive(Debug, Clone)]
pub struct DiscoveredCdp {
    pub port: u16,
    pub source: String,
    pub pid: Option<u32>,
}

#[derive(Debug, Deserialize)]
struct CdpTarget {
    #[serde(default)]
    title: String,
    #[serde(default)]
    url: String,
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(rename = "webSocketDebuggerUrl", default)]
    ws_url: Option<String>,
}

/// Discovers active CDP debugging ports on `127.0.0.1` by scanning:
/// 1) Running process command lines (`/proc/*/cmdline`) for `--remote-debugging-port=<N>`
/// 2) `DevToolsActivePort` files in known Chromium/Helium/Electron/CEF config directories
pub fn discover_cdp_endpoints() -> Vec<DiscoveredCdp> {
    let mut seen_ports = BTreeSet::new();
    let mut found = Vec::new();

    #[cfg(target_os = "linux")]
    {
        if let Ok(entries) = std::fs::read_dir("/proc") {
            for entry in entries.flatten() {
                let fname = entry.file_name();
                let Some(pid_str) = fname.to_str() else {
                    continue;
                };
                let Ok(pid) = pid_str.parse::<u32>() else {
                    continue;
                };
                let Ok(cmdline) = std::fs::read(entry.path().join("cmdline")) else {
                    continue;
                };
                let args: Vec<String> = cmdline
                    .split(|&b| b == 0)
                    .filter(|s| !s.is_empty())
                    .map(|s| String::from_utf8_lossy(s).to_string())
                    .collect();
                for (i, arg) in args.iter().enumerate() {
                    let port_str = arg
                        .strip_prefix("--remote-debugging-port=")
                        .or_else(|| {
                            if arg == "--remote-debugging-port" {
                                args.get(i + 1).map(String::as_str)
                            } else {
                                None
                            }
                        });
                    if let Some(ps) = port_str
                        && let Ok(port) = ps.parse::<u16>()
                        && port > 0
                        && seen_ports.insert(port)
                    {
                        let comm = std::fs::read_to_string(entry.path().join("comm"))
                            .unwrap_or_default()
                            .trim()
                            .to_string();
                        // Skip Firefox here (handled by FirefoxBidiProvider)
                        let lower = comm.to_lowercase();
                        if !lower.contains("firefox")
                            && !lower.contains("zen")
                            && !lower.contains("librewolf")
                            && !lower.contains("floorp")
                        {
                            found.push(DiscoveredCdp {
                                port,
                                source: if comm.is_empty() {
                                    format!("pid:{pid}")
                                } else {
                                    comm
                                },
                                pid: Some(pid),
                            });
                        }
                    }
                }
            }
        }
    }

    // Check DevToolsActivePort in standard browser & Electron profile directories
    if let Some(cfg) = dirs::config_dir() {
        let candidates = [
            ("helium", cfg.join("net.imput.helium/DevToolsActivePort")),
            ("chrome", cfg.join("google-chrome/DevToolsActivePort")),
            ("chromium", cfg.join("chromium/DevToolsActivePort")),
            (
                "brave",
                cfg.join("BraveSoftware/Brave-Browser/DevToolsActivePort"),
            ),
            ("vivaldi", cfg.join("vivaldi/DevToolsActivePort")),
            ("discord", cfg.join("discord/DevToolsActivePort")),
            ("vscode", cfg.join("Code/DevToolsActivePort")),
            ("obsidian", cfg.join("obsidian/DevToolsActivePort")),
            ("slack", cfg.join("Slack/DevToolsActivePort")),
            ("spotify", cfg.join("spotify/DevToolsActivePort")),
        ];
        for (name, path) in candidates {
            if let Ok(text) = std::fs::read_to_string(&path)
                && let Some(first_line) = text.lines().next()
                && let Ok(port) = first_line.trim().parse::<u16>()
                && port > 0
                && seen_ports.insert(port)
            {
                found.push(DiscoveredCdp {
                    port,
                    source: name.to_string(),
                    pid: None,
                });
            }
        }
    }

    found
}

/// Minimal HTTP/1.1 GET on `127.0.0.1:<port><path>` with a tight 350ms connect timeout.
/// Stops reading immediately once `Content-Length` bytes (or chunked terminator) arrive, because
/// newer Electron/Chromium CDP servers ignore `Connection: close` and keep the socket open!
fn http_get_local(port: u16, path: &str) -> Result<String> {
    let addr: SocketAddr = format!("127.0.0.1:{port}").parse()?;
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(350))?;
    stream.set_read_timeout(Some(Duration::from_millis(1200)))?;
    stream.set_write_timeout(Some(Duration::from_millis(350)))?;

    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(req.as_bytes())?;

    let mut raw = Vec::with_capacity(4096);
    let mut buf = [0u8; 4096];
    let mut header_end: Option<usize> = None;
    let mut content_length: Option<usize> = None;
    let mut is_chunked = false;

    loop {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                raw.extend_from_slice(&buf[..n]);
                if header_end.is_none()
                    && let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n")
                {
                    let h_end = pos + 4;
                    header_end = Some(h_end);
                    let headers = String::from_utf8_lossy(&raw[..pos]).to_ascii_lowercase();
                    is_chunked = headers.contains("transfer-encoding: chunked")
                        || headers.contains("transfer-encoding:chunked");
                    for line in headers.lines() {
                        if let Some(val) = line.strip_prefix("content-length:")
                            && let Ok(len) = val.trim().parse::<usize>()
                        {
                            content_length = Some(len);
                            break;
                        }
                    }
                }
                if let Some(h_end) = header_end {
                    let body_bytes = &raw[h_end..];
                    if let Some(cl) = content_length
                        && body_bytes.len() >= cl
                    {
                        break;
                    }
                    if is_chunked
                        && (body_bytes.ends_with(b"\r\n0\r\n\r\n")
                            || body_bytes == b"0\r\n\r\n")
                    {
                        break;
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock
                || e.kind() == std::io::ErrorKind::TimedOut =>
            {
                if header_end.is_some() {
                    break;
                }
                return Err(e.into());
            }
            Err(e) => return Err(e.into()),
        }
    }

    let Some(h_end) = header_end else {
        bail!("malformed HTTP response from CDP port {port}");
    };
    let body = String::from_utf8_lossy(&raw[h_end..]);
    if is_chunked {
        Ok(decode_chunked(&body))
    } else if let Some(cl) = content_length {
        Ok(String::from_utf8_lossy(&raw[h_end..raw.len().min(h_end + cl)]).into_owned())
    } else {
        Ok(body.into_owned())
    }
}

fn decode_chunked(body: &str) -> String {
    let mut out = String::new();
    let mut rest = body;
    while let Some((size_line, after)) = rest.split_once("\r\n") {
        let Ok(sz) = usize::from_str_radix(size_line.trim(), 16) else {
            break;
        };
        if sz == 0 || after.len() < sz {
            break;
        }
        out.push_str(&after[..sz]);
        rest = after[sz..].strip_prefix("\r\n").unwrap_or(&after[sz..]);
    }
    out
}

fn cdp_call(
    socket: &mut tungstenite::WebSocket<tungstenite::stream::MaybeTlsStream<TcpStream>>,
    next_id: &mut u64,
    method: &str,
    params: serde_json::Value,
) -> Result<serde_json::Value> {
    *next_id += 1;
    let id = *next_id;
    let cmd = serde_json::json!({
        "id": id,
        "method": method,
        "params": params,
    });
    socket.send(Message::Text(cmd.to_string().into()))?;
    for _ in 0..2048 {
        let msg = socket.read()?;
        if let Message::Text(txt) = msg
            && let Ok(v) = serde_json::from_str::<serde_json::Value>(&txt)
            && v.get("id").and_then(|i| i.as_u64()) == Some(id)
        {
            return Ok(v);
        }
    }
    bail!("CDP `{method}` timed out waiting for reply")
}

fn eval_snapshot_via_cdp(
    ws_url: &str,
    crop: Option<Rect>,
) -> Result<(WebSnapshotPayload, HashMap<String, String>)> {
    let (mut socket, _) = tungstenite::connect(ws_url)
        .with_context(|| format!("failed to connect to CDP WebSocket {ws_url}"))?;
    let mut seq = 0u64;

    let expr = build_eval_expression(crop);
    let eval_reply = cdp_call(
        &mut socket,
        &mut seq,
        "Runtime.evaluate",
        serde_json::json!({
            "expression": expr,
            "returnByValue": true,
            "awaitPromise": true
        }),
    )?;

    let json_str = eval_reply
        .pointer("/result/result/value")
        .and_then(|s| s.as_str())
        .context("CDP Runtime.evaluate returned no snapshot JSON")?;
    let snap: WebSnapshotPayload = serde_json::from_str(json_str)
        .context("failed to parse CDP DOM snapshot JSON")?;

    // Ground-truth font resolution via CDP `CSS.getPlatformFontsForNode`!
    // Resolves the exact OS/web font family Blink actually shaped glyphs with per unique CSS font stack.
    let mut resolved_fonts: HashMap<String, String> = HashMap::new();
    let _ = cdp_call(&mut socket, &mut seq, "DOM.enable", serde_json::json!({}));
    let _ = cdp_call(&mut socket, &mut seq, "CSS.enable", serde_json::json!({}));

    if let Ok(doc_reply) = cdp_call(
        &mut socket,
        &mut seq,
        "DOM.getDocument",
        serde_json::json!({ "depth": 1 }),
    ) && let Some(root_node_id) = doc_reply.pointer("/result/root/nodeId").and_then(|v| v.as_i64())
    {
        // Pick one representative DOM id per unique CSS font_family string
        let mut stack_to_dom_id: HashMap<String, String> = HashMap::new();
        for vn in &snap.vector_nodes {
            if vn.text.is_some()
                && let Some(ref fam) = vn.style.font_family
                && let Some(ref dom_id) = vn.dom_id
            {
                stack_to_dom_id
                    .entry(fam.clone())
                    .or_insert_with(|| dom_id.clone());
            }
        }

        for (css_stack, dom_id) in stack_to_dom_id {
            let selector = format!("[data-archura-cdp=\"{dom_id}\"]");
            let Ok(q_reply) = cdp_call(
                &mut socket,
                &mut seq,
                "DOM.querySelector",
                serde_json::json!({ "nodeId": root_node_id, "selector": selector }),
            ) else {
                continue;
            };
            let Some(node_id) = q_reply
                .pointer("/result/nodeId")
                .and_then(|v| v.as_i64())
                .filter(|&n| n > 0)
            else {
                continue;
            };
            if let Ok(pf_reply) = cdp_call(
                &mut socket,
                &mut seq,
                "CSS.getPlatformFontsForNode",
                serde_json::json!({ "nodeId": node_id }),
            ) && let Some(fonts) = pf_reply.pointer("/result/fonts").and_then(|v| v.as_array())
            {
                let best = fonts
                    .iter()
                    .max_by(|a, b| {
                        let ga = a.get("glyphCount").and_then(|v| v.as_f64()).unwrap_or(0.0);
                        let gb = b.get("glyphCount").and_then(|v| v.as_f64()).unwrap_or(0.0);
                        ga.partial_cmp(&gb).unwrap_or(std::cmp::Ordering::Equal)
                    })
                    .and_then(|f| f.get("familyName").and_then(|v| v.as_str()));
                if let Some(real_fam) = best
                    && !real_fam.is_empty()
                {
                    resolved_fonts.insert(css_stack, real_fam.to_string());
                }
            }
        }
    }

    // Clean up temporary marker attributes from the live page
    let _ = cdp_call(
        &mut socket,
        &mut seq,
        "Runtime.evaluate",
        serde_json::json!({
            "expression": "document.querySelectorAll('[data-archura-cdp]').forEach(e=>e.removeAttribute('data-archura-cdp')); delete globalThis.__ARCHURA_CDP__;"
        }),
    );
    let _ = socket.close(None);
    Ok((snap, resolved_fonts))
}

impl DomProvider for CdpProvider {
    fn name(&self) -> &'static str {
        "cdp"
    }

    fn priority(&self) -> u8 {
        20
    }

    fn can_handle(&self, target: &WindowTarget) -> bool {
        let cls = target.app_class.to_lowercase();
        target.is_browser()
            || [
                "discord",
                "vesktop",
                "code",
                "vscode",
                "obsidian",
                "slack",
                "spotify",
                "steam",
                "electron",
                "signal",
                "notion",
                "element",
                "cursor",
                "antigravity",
            ]
            .iter()
            .any(|k| cls.contains(k))
    }

    fn capture(
        &self,
        target: &WindowTarget,
        crop_in_window: Option<Rect>,
    ) -> Result<Option<DomCaptureResult>> {
        let endpoints = discover_cdp_endpoints();
        if endpoints.is_empty() {
            return Ok(None);
        }

        let needle_title = target.title.to_lowercase();
        let cls = target.app_class.to_lowercase();

        // Sort endpoints: exact PID match first, then app class name match
        let mut sorted = endpoints;
        sorted.sort_by_key(|ep| {
            if target.pid.is_some() && ep.pid == target.pid {
                0u8
            } else if !cls.is_empty()
                && (ep.source.to_lowercase().contains(&cls)
                    || cls.contains(&ep.source.to_lowercase()))
            {
                1u8
            } else {
                2u8
            }
        });

        for ep in sorted {
            let Ok(body) = http_get_local(ep.port, "/json/list") else {
                continue;
            };
            let Ok(targets) = serde_json::from_str::<Vec<CdpTarget>>(&body) else {
                continue;
            };
            let pages: Vec<&CdpTarget> = targets
                .iter()
                .filter(|t| {
                    (t.kind == "page" || t.kind == "webview" || t.kind == "app")
                        && t.ws_url.is_some()
                        && !t.url.starts_with("devtools://")
                })
                .collect();
            if pages.is_empty() {
                continue;
            }

            let matched = pages
                .iter()
                .find(|t| {
                    let tt = t.title.to_lowercase();
                    !tt.is_empty()
                        && !needle_title.is_empty()
                        && (needle_title.contains(&tt) || tt.contains(&needle_title))
                })
                .or_else(|| {
                    // Only fall back to first page if endpoint matched PID or app class
                    if (target.pid.is_some() && ep.pid == target.pid)
                        || ep.source.to_lowercase().contains(&cls)
                        || cls.contains(&ep.source.to_lowercase())
                    {
                        pages.first()
                    } else {
                        None
                    }
                });

            if let Some(page) = matched
                && let Some(ws_url) = page.ws_url.as_deref()
            {
                match eval_snapshot_via_cdp(ws_url, crop_in_window) {
                    Ok((mut snap, platform_fonts)) => {
                        inline_pending_assets(&mut snap);
                        let url = if snap.url.is_empty() {
                            None
                        } else {
                            Some(snap.url.clone())
                        };
                        let mut res = snapshot_to_result(
                            snap,
                            DomSource::Cdp {
                                app: target.app_class.clone(),
                                url,
                            },
                        );
                        if !platform_fonts.is_empty() {
                            apply_cdp_platform_fonts(&mut res.root, &platform_fonts);
                        }
                        return Ok(Some(res));
                    }
                    Err(err) => {
                        tracing::warn!("CDP capture failed for `{}` ({ws_url}): {err:#}", target.app_class);
                    }
                }
            }
        }

        Ok(None)
    }
}

fn apply_cdp_platform_fonts(
    node: &mut archura_core::UiNode,
    platform_fonts: &HashMap<String, String>,
) {
    if let Some(ref cur) = node.style.font_family
        && let Some(real_fam) = platform_fonts.get(cur)
    {
        // Prefix the Blink-shaped platform font while keeping original fallback families intact
        // so emoji/CJK/symbol glyphs still resolve cleanly!
        let first_low = cur
            .split(',')
            .next()
            .unwrap_or("")
            .trim()
            .trim_matches(|c| c == '\'' || c == '"')
            .to_ascii_lowercase();
        if first_low != real_fam.to_ascii_lowercase() {
            let escaped = real_fam.replace('\'', "");
            node.style.font_family = Some(format!("'{escaped}', {cur}"));
        }
        node.style.provenance = StyleProvenance::CdpPlatformFont;
    }
    for c in &mut node.children {
        apply_cdp_platform_fonts(c, platform_fonts);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunked_http_decoder_works() {
        let chunked = "5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n";
        assert_eq!(decode_chunked(chunked), "hello world");
    }

    #[test]
    fn mock_cdp_resolves_platform_fonts_via_css_domain() {
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut ws = tungstenite::accept(stream).unwrap();
            while let Ok(msg) = ws.read() {
                let Message::Text(txt) = msg else { continue };
                let req: serde_json::Value = serde_json::from_str(&txt).unwrap();
                let id = req["id"].as_u64().unwrap();
                let method = req["method"].as_str().unwrap_or("");
                let reply = match method {
                    "Runtime.evaluate" => {
                        let expr = req["params"]["expression"].as_str().unwrap_or("");
                        if expr.contains("removeAttribute") {
                            serde_json::json!({ "id": id, "result": {} })
                        } else {
                            let snap = serde_json::json!({
                                "url": "https://assistant.kagi.com/",
                                "title": "Kagi",
                                "viewport": { "width": 800.0, "height": 600.0, "dpr": 1.0 },
                                "page_bg": "#111116",
                                "dom_html": "<!DOCTYPE html><html><body><p data-archura-id=\"n-1\">Hi</p></body></html>",
                                "vector_nodes": [{
                                    "id": "n-1",
                                    "dom_id": "n-1",
                                    "role": "text",
                                    "tag": "p",
                                    "text": "Hi",
                                    "bounds": { "x": 10.0, "y": 10.0, "width": 50.0, "height": 20.0 },
                                    "style": { "font_family": "Lufga, -apple-system, sans-serif", "font_size": 16.0, "font_weight": 500 }
                                }],
                                "assets": {}
                            });
                            serde_json::json!({
                                "id": id,
                                "result": { "result": { "value": snap.to_string() } }
                            })
                        }
                    }
                    "DOM.getDocument" => {
                        serde_json::json!({ "id": id, "result": { "root": { "nodeId": 1 } } })
                    }
                    "DOM.querySelector" => {
                        serde_json::json!({ "id": id, "result": { "nodeId": 42 } })
                    }
                    "CSS.getPlatformFontsForNode" => {
                        serde_json::json!({
                            "id": id,
                            "result": {
                                "fonts": [
                                    { "familyName": "Noto Sans", "glyphCount": 2.0 },
                                    { "familyName": "Lufga", "glyphCount": 34.0 }
                                ]
                            }
                        })
                    }
                    _ => serde_json::json!({ "id": id, "result": {} }),
                };
                let _ = ws.send(Message::Text(reply.to_string().into()));
                if method == "Runtime.evaluate"
                    && req["params"]["expression"]
                        .as_str()
                        .unwrap_or("")
                        .contains("removeAttribute")
                {
                    break;
                }
            }
        });

        let ws_url = format!("ws://{addr}/devtools/page/1");
        let (snap, platform_fonts) = eval_snapshot_via_cdp(&ws_url, None).unwrap();
        let _ = server.join();

        assert_eq!(
            platform_fonts.get("Lufga, -apple-system, sans-serif").map(String::as_str),
            Some("Lufga")
        );

        let mut res = snapshot_to_result(
            snap,
            DomSource::Cdp {
                app: "helium".into(),
                url: None,
            },
        );
        apply_cdp_platform_fonts(&mut res.root, &platform_fonts);
        assert_eq!(
            res.root.children[0].style.font_family.as_deref(),
            Some("Lufga, -apple-system, sans-serif")
        );
        assert_eq!(res.root.children[0].style.provenance, StyleProvenance::CdpPlatformFont);

        // When Blink resolved a fallback family not first in stack, prefix it while preserving fallbacks
        let mut fallback_node = archura_core::UiNode::new(
            "fb",
            archura_core::Role::Text,
            Rect::new(0.0, 0.0, 50.0, 16.0),
        );
        fallback_node.style.font_family = Some("-apple-system, sans-serif".into());
        let mut pf2 = HashMap::new();
        pf2.insert("-apple-system, sans-serif".into(), "Noto Sans".into());
        apply_cdp_platform_fonts(&mut fallback_node, &pf2);
        assert_eq!(
            fallback_node.style.font_family.as_deref(),
            Some("'Noto Sans', -apple-system, sans-serif")
        );
        assert_eq!(fallback_node.style.provenance, StyleProvenance::CdpPlatformFont);
    }
}
