use super::WindowTarget;
use archura_core::Rect;
use serde::Deserialize;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::oneshot;
use zbus::{Connection, interface};

/// Queries the active Linux compositor for the full z-ordered window stack with PIDs and geometry.
/// Tries KDE Plasma KWin -> Hyprland -> Sway/i3 in order.
pub fn query_window_stack() -> Vec<WindowTarget> {
    if std::env::var("HYPRLAND_INSTANCE_SIGNATURE").is_ok() {
        let wins = query_hyprland();
        if !wins.is_empty() {
            return wins;
        }
    }
    if std::env::var("SWAYSOCK").is_ok() {
        let wins = query_sway();
        if !wins.is_empty() {
            return wins;
        }
    }
    let kwin = block_on_kwin();
    if !kwin.is_empty() {
        return kwin;
    }
    Vec::new()
}

fn block_on_kwin() -> Vec<WindowTarget> {
    let fut = async { query_kwin_stack().await.unwrap_or_default() };
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        tokio::task::block_in_place(|| handle.block_on(fut))
    } else if let Ok(rt) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        rt.block_on(fut)
    } else {
        Vec::new()
    }
}

#[derive(Deserialize)]
struct KWinWinJson {
    pid: Option<u32>,
    #[serde(default)]
    resource_class: String,
    #[serde(default)]
    caption: String,
    #[serde(default)]
    active: bool,
    #[serde(default)]
    fx: f32,
    #[serde(default)]
    fy: f32,
    #[serde(default)]
    fw: f32,
    #[serde(default)]
    fh: f32,
    #[serde(default)]
    cx: f32,
    #[serde(default)]
    cy: f32,
    #[serde(default)]
    cw: f32,
    #[serde(default)]
    ch: f32,
}

struct KWinStackReceiver {
    tx: Arc<std::sync::Mutex<Option<oneshot::Sender<String>>>>,
}

#[interface(name = "org.archura.KWinStackReply")]
impl KWinStackReceiver {
    fn report(&self, payload: String) {
        if let Ok(mut guard) = self.tx.lock()
            && let Some(tx) = guard.take()
        {
            let _ = tx.send(payload);
        }
    }
}

/// Queries KDE Plasma 6 KWin over session D-Bus for BOTH `activeWindow` AND `stackingOrder`,
/// returning exact PID, resourceClass, caption, frameGeometry, and clientGeometry.
async fn query_kwin_stack() -> anyhow::Result<Vec<WindowTarget>> {
    let conn = Connection::session().await?;
    let unique_name = conn
        .unique_name()
        .ok_or_else(|| anyhow::anyhow!("no unique D-Bus name"))?
        .to_string();

    let (tx, rx) = oneshot::channel();
    let seq = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    let obj_path = format!("/org/archura/KWinStack{}_{}", std::process::id(), seq);
    let receiver = KWinStackReceiver {
        tx: Arc::new(std::sync::Mutex::new(Some(tx))),
    };
    conn.object_server().at(obj_path.as_str(), receiver).await?;

    let plugin_name = format!("archura_stack_{}_{}", std::process::id(), seq);
    let script_path = std::env::temp_dir().join(format!("{plugin_name}.js"));
    let script_body = format!(
        r#"
var active = workspace.activeWindow;
var curDesk = workspace.currentDesktop;
var list = workspace.stackingOrder || [];
var out = [];
for (var i = 0; i < list.length; i++) {{
  var w = list[i];
  if (!w || w.minimized || !w.normalWindow) continue;
  if (!w.onAllDesktops && curDesk && w.desktops && w.desktops.length > 0) {{
    var onCur = false;
    for (var d = 0; d < w.desktops.length; d++) {{
      if (w.desktops[d] === curDesk) {{ onCur = true; break; }}
    }}
    if (!onCur) continue;
  }}
  var fg = w.frameGeometry || {{ x: w.x || 0, y: w.y || 0, width: w.width || 0, height: w.height || 0 }};
  var cg = w.clientGeometry || fg;
  out.push({{
    pid: (typeof w.pid === "number" && w.pid > 0) ? w.pid : null,
    resource_class: String(w.resourceClass || w.resourceName || ""),
    caption: String(w.caption || ""),
    active: (active && w === active) ? true : false,
    fx: Math.round(fg.x || 0),
    fy: Math.round(fg.y || 0),
    fw: Math.round(fg.width || 0),
    fh: Math.round(fg.height || 0),
    cx: Math.round(cg.x || fg.x || 0),
    cy: Math.round(cg.y || fg.y || 0),
    cw: Math.round(cg.width || fg.width || 0),
    ch: Math.round(cg.height || fg.height || 0)
  }});
}}
callDBus({unique_name:?}, {obj_path:?}, "org.archura.KWinStackReply", "Report", JSON.stringify(out));
"#
    );
    std::fs::write(&script_path, script_body)?;

    let _ = conn
        .call_method(
            Some("org.kde.KWin"),
            "/Scripting",
            Some("org.kde.kwin.Scripting"),
            "unloadScript",
            &(plugin_name.as_str(),),
        )
        .await;

    let load_reply = conn
        .call_method(
            Some("org.kde.KWin"),
            "/Scripting",
            Some("org.kde.kwin.Scripting"),
            "loadScript",
            &(script_path.to_string_lossy().as_ref(), plugin_name.as_str()),
        )
        .await;

    let json_payload = match load_reply {
        Ok(msg) => {
            let script_id: i32 = msg.body().deserialize().unwrap_or(-1);
            if script_id >= 0 {
                let script_obj = format!("/Scripting/Script{script_id}");
                let _ = conn
                    .call_method(
                        Some("org.kde.KWin"),
                        script_obj.as_str(),
                        Some("org.kde.kwin.Script"),
                        "run",
                        &(),
                    )
                    .await;
                let _ = conn
                    .call_method(
                        Some("org.kde.KWin"),
                        "/Scripting",
                        Some("org.kde.kwin.Scripting"),
                        "start",
                        &(),
                    )
                    .await;
                tokio::time::timeout(Duration::from_millis(400), rx)
                    .await
                    .ok()
                    .and_then(|r| r.ok())
            } else {
                None
            }
        }
        Err(_) => None,
    };

    let _ = conn
        .call_method(
            Some("org.kde.KWin"),
            "/Scripting",
            Some("org.kde.kwin.Scripting"),
            "unloadScript",
            &(plugin_name.as_str(),),
        )
        .await;
    let _ = std::fs::remove_file(&script_path);

    let Some(payload) = json_payload else {
        return Ok(Vec::new());
    };
    let parsed: Vec<KWinWinJson> = serde_json::from_str(&payload).unwrap_or_default();
    Ok(parsed
        .into_iter()
        .enumerate()
        .map(|(idx, w)| WindowTarget {
            pid: w.pid,
            app_class: w.resource_class,
            title: w.caption,
            frame_rect: Rect::new(w.fx, w.fy, w.fw.max(0.0), w.fh.max(0.0)),
            client_rect: Rect::new(w.cx, w.cy, w.cw.max(0.0), w.ch.max(0.0)),
            active: w.active,
            z_index: idx,
        })
        .collect())
}

fn query_hyprland() -> Vec<WindowTarget> {
    let active_ws_id = Command::new("hyprctl")
        .args(["activeworkspace", "-j"])
        .output()
        .ok()
        .and_then(|o| serde_json::from_slice::<serde_json::Value>(&o.stdout).ok())
        .and_then(|v| v.get("id").and_then(|i| i.as_i64()));

    let active_addr = Command::new("hyprctl")
        .args(["activewindow", "-j"])
        .output()
        .ok()
        .and_then(|o| serde_json::from_slice::<serde_json::Value>(&o.stdout).ok())
        .and_then(|v| v.get("address").and_then(|a| a.as_str()).map(String::from));

    let Ok(out) = Command::new("hyprctl").args(["clients", "-j"]).output() else {
        return Vec::new();
    };
    let Ok(clients) = serde_json::from_slice::<Vec<serde_json::Value>>(&out.stdout) else {
        return Vec::new();
    };

    clients
        .into_iter()
        .enumerate()
        .filter_map(|(idx, c)| {
            if c.get("hidden").and_then(|v| v.as_bool()).unwrap_or(false) {
                return None;
            }
            if let Some(ws_id) = active_ws_id
                && let Some(c_ws) = c.pointer("/workspace/id").and_then(|v| v.as_i64())
                && c_ws != ws_id
            {
                return None;
            }
            let at = c.get("at")?.as_array()?;
            let size = c.get("size")?.as_array()?;
            let rect = Rect::new(
                at.first()?.as_f64()? as f32,
                at.get(1)?.as_f64()? as f32,
                size.first()?.as_f64()? as f32,
                size.get(1)?.as_f64()? as f32,
            );
            let addr = c.get("address").and_then(|v| v.as_str());
            let active = active_addr.as_deref().is_some() && active_addr.as_deref() == addr;
            Some(WindowTarget {
                pid: c.get("pid").and_then(|v| v.as_u64()).map(|p| p as u32),
                app_class: c
                    .get("class")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                title: c
                    .get("title")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                frame_rect: rect,
                client_rect: rect,
                active,
                z_index: idx,
            })
        })
        .collect()
}

fn query_sway() -> Vec<WindowTarget> {
    let Ok(out) = Command::new("swaymsg").args(["-t", "get_tree"]).output() else {
        return Vec::new();
    };
    let Ok(root) = serde_json::from_slice::<serde_json::Value>(&out.stdout) else {
        return Vec::new();
    };
    let mut wins = Vec::new();
    walk_sway_tree(&root, &mut wins);
    wins
}

fn walk_sway_tree(node: &serde_json::Value, out: &mut Vec<WindowTarget>) {
    if node.get("name").and_then(|v| v.as_str()) == Some("__i3_scratch") {
        return;
    }
    if let Some(pid) = node.get("pid").and_then(|v| v.as_u64())
        && let Some(r) = node.get("rect")
    {
        let rect = Rect::new(
            r.get("x").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32,
            r.get("y").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32,
            r.get("width").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32,
            r.get("height").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32,
        );
        if !rect.is_empty() {
            let app_class = node
                .get("app_id")
                .and_then(|v| v.as_str())
                .or_else(|| {
                    node.get("window_properties")
                        .and_then(|p| p.get("class"))
                        .and_then(|v| v.as_str())
                })
                .unwrap_or("")
                .to_string();
            let title = node
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let active = node
                .get("focused")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let idx = out.len();
            out.push(WindowTarget {
                pid: Some(pid as u32),
                app_class,
                title,
                frame_rect: rect,
                client_rect: rect,
                active,
                z_index: idx,
            });
        }
    }
    for key in ["nodes", "floating_nodes"] {
        if let Some(arr) = node.get(key).and_then(|v| v.as_array()) {
            for ch in arr {
                walk_sway_tree(ch, out);
            }
        }
    }
}
