use super::web_snapshot::{WebSnapshotPayload, snapshot_to_result};
use super::{DomCaptureResult, DomProvider};
use crate::compositor::WindowTarget;
use anyhow::Result;
use archura_core::{DomSource, Rect};
use serde::Deserialize;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::time::Duration;

#[cfg(unix)]
use std::os::unix::net::UnixStream;

pub struct BrowserBridgeProvider;

#[derive(Debug, Clone, Deserialize)]
pub struct ConnectedBridge {
    pub pid: u32,
    pub ppid: u32,
    pub browser: String,
    pub socket_path: String,
}

#[derive(Debug, Deserialize)]
struct BridgeReply {
    ok: bool,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    snapshot: Option<WebSnapshotPayload>,
}

pub fn bridge_runtime_dir() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_RUNTIME_DIR")
        && !xdg.is_empty()
    {
        return PathBuf::from(xdg).join("archura");
    }
    std::env::temp_dir().join("archura-bridge")
}

/// Lists live `archura-bridge` sockets currently connected to running browsers.
pub fn list_connected_bridges() -> Vec<ConnectedBridge> {
    let dir = bridge_runtime_dir();
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut live = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Ok(raw) = std::fs::read(&path) else {
            continue;
        };
        let Ok(meta) = serde_json::from_slice::<ConnectedBridge>(&raw) else {
            continue;
        };
        if ping_bridge(&meta.socket_path) {
            live.push(meta);
        } else {
            // Clean up stale metadata/socket from exited browser
            let _ = std::fs::remove_file(&path);
            let _ = std::fs::remove_file(&meta.socket_path);
        }
    }
    live
}

#[cfg(unix)]
fn ping_bridge(sock_path: &str) -> bool {
    let Ok(mut stream) = UnixStream::connect(sock_path) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_millis(300)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(300)));
    if stream.write_all(b"{\"cmd\":\"ping\"}\n").is_err() {
        return false;
    }
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap_or(0) > 0 && line.contains("\"ok\":true")
}

#[cfg(not(unix))]
fn ping_bridge(_sock_path: &str) -> bool {
    false
}

#[cfg(unix)]
fn request_dom_from_bridge(
    sock_path: &str,
    window_title: &str,
    crop: Option<Rect>,
    win_rect: Rect,
    viewport_offset: Option<(f32, f32)>,
) -> Result<BridgeReply> {
    let mut stream = UnixStream::connect(sock_path)?;
    stream.set_read_timeout(Some(Duration::from_secs(25)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;

    let crop_val = crop.map(|r| {
        let mut obj = serde_json::json!({
            "x": r.x,
            "y": r.y,
            "width": r.width,
            "height": r.height,
            "window_width": win_rect.width,
            "window_height": win_rect.height,
        });
        if let Some((vl, vt)) = viewport_offset
            && let Some(map) = obj.as_object_mut()
        {
            map.insert("viewport_left".into(), serde_json::json!(vl));
            map.insert("viewport_top".into(), serde_json::json!(vt));
        }
        obj
    });
    let req = serde_json::json!({
        "cmd": "capture_dom",
        "window_title": window_title,
        "crop": crop_val,
    });
    let mut line = serde_json::to_string(&req)?;
    line.push('\n');
    stream.write_all(line.as_bytes())?;
    stream.flush()?;

    let mut reader = BufReader::new(stream);
    let mut resp = String::new();
    reader.read_line(&mut resp)?;
    let reply: BridgeReply = serde_json::from_str(resp.trim())?;
    Ok(reply)
}

#[cfg(not(unix))]
fn request_dom_from_bridge(
    _sock_path: &str,
    _window_title: &str,
    _crop: Option<Rect>,
) -> Result<BridgeReply> {
    anyhow::bail!("named pipe browser bridge not yet implemented on this OS")
}

impl DomProvider for BrowserBridgeProvider {
    fn name(&self) -> &'static str {
        "browser-bridge"
    }

    fn priority(&self) -> u8 {
        10
    }

    fn can_handle(&self, target: &WindowTarget) -> bool {
        target.is_browser()
    }

    fn capture(
        &self,
        target: &WindowTarget,
        crop_in_window: Option<Rect>,
    ) -> Result<Option<DomCaptureResult>> {
        let bridges = list_connected_bridges();
        if bridges.is_empty() {
            return Ok(None);
        }

        let cls = target.app_class.to_lowercase();
        let normalize_browser = |s: &str| {
            let l = s.to_lowercase();
            l.trim_end_matches("-bin")
                .trim_end_matches("-browser")
                .to_string()
        };
        let cls_norm = normalize_browser(&cls);
        // Match bridge whose parent browser matches this window's PID or browser family name.
        // Never blindly fall back to `bridges.first()` so another browser (e.g. Firefox or Brave
        // without the extension) can fall through cleanly to BiDi/CDP!
        let chosen = bridges
            .iter()
            .find(|b| target.pid.is_some() && target.pid == Some(b.ppid))
            .or_else(|| {
                bridges.iter().find(|b| {
                    let bn = normalize_browser(&b.browser);
                    !bn.is_empty()
                        && bn != "browser"
                        && (cls_norm.contains(&bn) || bn.contains(&cls_norm))
                })
            });

        let Some(bridge) = chosen else {
            return Ok(None);
        };

        let win_rect = target.effective_rect();
        #[cfg(target_os = "linux")]
        let viewport_offset = crop_in_window.and_then(|_| {
            super::native_a11y::linux_atspi::query_document_web_rect(target)
                .map(|dr| ((dr.x - win_rect.x).max(0.0), (dr.y - win_rect.y).max(0.0)))
        });
        #[cfg(not(target_os = "linux"))]
        let viewport_offset: Option<(f32, f32)> = None;

        let reply = request_dom_from_bridge(
            &bridge.socket_path,
            &target.title,
            crop_in_window,
            win_rect,
            viewport_offset,
        )?;
        if !reply.ok {
            tracing::debug!(
                "browser-bridge returned error for `{}`: {:?}",
                target.app_class,
                reply.error
            );
            return Ok(None);
        }

        let Some(snap) = reply.snapshot else {
            return Ok(None);
        };
        if snap.outside_viewport {
            return Ok(None);
        }
        let url = if snap.url.is_empty() {
            None
        } else {
            Some(snap.url.clone())
        };
        let browser_name = if !bridge.browser.is_empty() && bridge.browser != "browser" {
            bridge.browser.clone()
        } else {
            target.app_class.clone()
        };

        Ok(Some(snapshot_to_result(
            snap,
            DomSource::BrowserBridge {
                browser: browser_name,
                url,
            },
        )))
    }
}
