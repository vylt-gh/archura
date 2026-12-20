use super::web_snapshot::{
    WebSnapshotPayload, build_eval_expression, inline_pending_assets, snapshot_to_result,
};
use super::{DomCaptureResult, DomProvider};
use crate::compositor::WindowTarget;
use anyhow::{Context, Result, bail};
use archura_core::{DomSource, Rect};
use tungstenite::Message;

pub struct FirefoxBidiProvider;

/// Detects Firefox / Zen / LibreWolf / Floorp instances started with `--remote-debugging-port`.
pub fn discover_firefox_bidi_ports() -> Vec<u16> {
    let mut ports = Vec::new();
    #[cfg(target_os = "linux")]
    {
        if let Ok(entries) = std::fs::read_dir("/proc") {
            for entry in entries.flatten() {
                let Ok(comm) = std::fs::read_to_string(entry.path().join("comm")) else {
                    continue;
                };
                let lower = comm.trim().to_lowercase();
                if !["firefox", "zen", "librewolf", "floorp", "waterfox"]
                    .iter()
                    .any(|b| lower.contains(b))
                {
                    continue;
                }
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
                        && !ports.contains(&port)
                    {
                        ports.push(port);
                    }
                }
            }
        }
    }
    ports
}

fn eval_via_bidi(port: u16, window_title: &str, crop: Option<Rect>) -> Result<WebSnapshotPayload> {
    let url = format!("ws://127.0.0.1:{port}/session");
    let (mut ws, _) = tungstenite::connect(&url)
        .with_context(|| format!("failed to connect to Firefox BiDi at {url}"))?;
    let mut seq = 1u64;

    // 1. session.new
    ws.send(Message::Text(
        serde_json::json!({ "id": seq, "method": "session.new", "params": { "capabilities": {} } })
            .to_string()
            .into(),
    ))?;
    let _ = read_bidi_reply(&mut ws, seq)?;
    seq += 1;

    // 2. browsingContext.getTree
    ws.send(Message::Text(
        serde_json::json!({ "id": seq, "method": "browsingContext.getTree", "params": {} })
            .to_string()
            .into(),
    ))?;
    let tree = read_bidi_reply(&mut ws, seq)?;
    seq += 1;
    let contexts: Vec<String> = tree
        .pointer("/result/contexts")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|c| c.get("context").and_then(|v| v.as_str()).map(String::from))
                .collect()
        })
        .unwrap_or_default();
    if contexts.is_empty() {
        bail!("Firefox BiDi returned no browsing contexts");
    }

    // Match the target window's tab title when multiple contexts are open
    let needle = window_title.to_lowercase();
    let mut chosen_context = contexts[0].clone();
    if contexts.len() > 1 && !needle.is_empty() {
        for ctx in &contexts {
            ws.send(Message::Text(
                serde_json::json!({
                    "id": seq,
                    "method": "script.evaluate",
                    "params": {
                        "expression": "document.title || ''",
                        "target": { "context": ctx },
                        "awaitPromise": false
                    }
                })
                .to_string()
                .into(),
            ))?;
            if let Ok(rep) = read_bidi_reply(&mut ws, seq)
                && let Some(t) = rep.pointer("/result/result/value").and_then(|v| v.as_str())
            {
                let tl = t.to_lowercase();
                if !tl.is_empty() && (needle.contains(&tl) || tl.contains(&needle)) {
                    chosen_context = ctx.clone();
                    seq += 1;
                    break;
                }
            }
            seq += 1;
        }
    }

    // 3. script.evaluate
    let expr = build_eval_expression(crop);
    ws.send(Message::Text(
        serde_json::json!({
            "id": seq,
            "method": "script.evaluate",
            "params": {
                "expression": expr,
                "target": { "context": chosen_context },
                "awaitPromise": true
            }
        })
        .to_string()
        .into(),
    ))?;
    let eval_reply = read_bidi_reply(&mut ws, seq)?;
    let _ = ws.close(None);

    let json_str = eval_reply
        .pointer("/result/result/value")
        .and_then(|v| v.as_str())
        .context("Firefox BiDi script.evaluate returned no string payload")?;

    let snap: WebSnapshotPayload = serde_json::from_str(json_str)?;
    Ok(snap)
}

fn read_bidi_reply(
    ws: &mut tungstenite::WebSocket<tungstenite::stream::MaybeTlsStream<std::net::TcpStream>>,
    expected_id: u64,
) -> Result<serde_json::Value> {
    for _ in 0..512 {
        let msg = ws.read()?;
        if let Message::Text(txt) = msg
            && let Ok(v) = serde_json::from_str::<serde_json::Value>(&txt)
            && v.get("id").and_then(|i| i.as_u64()) == Some(expected_id)
        {
            return Ok(v);
        }
    }
    bail!("timed out waiting for Firefox BiDi reply id={expected_id}")
}

impl DomProvider for FirefoxBidiProvider {
    fn name(&self) -> &'static str {
        "firefox-bidi"
    }

    fn priority(&self) -> u8 {
        25
    }

    fn can_handle(&self, target: &WindowTarget) -> bool {
        let cls = target.app_class.to_lowercase();
        ["firefox", "zen", "librewolf", "floorp", "waterfox"]
            .iter()
            .any(|b| cls.contains(b))
    }

    fn capture(
        &self,
        target: &WindowTarget,
        crop_in_window: Option<Rect>,
    ) -> Result<Option<DomCaptureResult>> {
        let ports = discover_firefox_bidi_ports();
        for port in ports {
            if let Ok(mut snap) = eval_via_bidi(port, &target.title, crop_in_window) {
                if snap.outside_viewport {
                    return Ok(None);
                }
                inline_pending_assets(&mut snap);
                let url = if snap.url.is_empty() {
                    None
                } else {
                    Some(snap.url.clone())
                };
                return Ok(Some(snapshot_to_result(
                    snap,
                    DomSource::FirefoxBidi { url },
                )));
            }
        }
        Ok(None)
    }
}
