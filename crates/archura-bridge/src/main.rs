use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};

#[derive(Debug, Serialize, Deserialize)]
struct BridgeMeta {
    pid: u32,
    ppid: u32,
    browser: String,
    socket_path: String,
}

#[derive(Debug, Deserialize)]
struct ExtensionMsg {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    browser: Option<String>,
    #[serde(default)]
    payload: Option<String>,
    #[serde(default)]
    idx: Option<usize>,
    #[serde(default)]
    total: Option<usize>,
    #[serde(default)]
    data: Option<String>,
}

struct PendingWaiter {
    response: Mutex<Option<String>>,
    cvar: Condvar,
}

struct BridgeState {
    browser_name: Mutex<String>,
    pending: Mutex<HashMap<String, Arc<PendingWaiter>>>,
    chunks: Mutex<HashMap<String, (usize, Vec<Option<String>>)>>,
    stdout_lock: Mutex<()>,
}

impl BridgeState {
    fn new(browser: String) -> Self {
        Self {
            browser_name: Mutex::new(browser),
            pending: Mutex::new(HashMap::new()),
            chunks: Mutex::new(HashMap::new()),
            stdout_lock: Mutex::new(()),
        }
    }

    fn send_native(&self, value: &serde_json::Value) -> Result<()> {
        let _guard = self.stdout_lock.lock().unwrap();
        let bytes = serde_json::to_vec(value)?;
        let len = (bytes.len() as u32).to_le_bytes();
        let mut out = io::stdout().lock();
        out.write_all(&len)?;
        out.write_all(&bytes)?;
        out.flush()?;
        Ok(())
    }

    fn complete(&self, id: &str, payload: String) {
        if let Some(waiter) = self.pending.lock().unwrap().remove(id) {
            *waiter.response.lock().unwrap() = Some(payload);
            waiter.cvar.notify_all();
        }
    }
}

pub fn bridge_runtime_dir() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_RUNTIME_DIR")
        && !xdg.is_empty()
    {
        return PathBuf::from(xdg).join("archura");
    }
    std::env::temp_dir().join("archura-bridge")
}

fn detect_parent_browser() -> (u32, String) {
    #[cfg(target_os = "linux")]
    {
        if let Ok(stat) = std::fs::read_to_string("/proc/self/stat")
            && let Some(rparen) = stat.rfind(')')
        {
            let fields: Vec<&str> = stat[rparen + 2..].split_whitespace().collect();
            if let Some(ppid_str) = fields.get(1)
                && let Ok(ppid) = ppid_str.parse::<u32>()
            {
                let comm = std::fs::read_to_string(format!("/proc/{ppid}/comm"))
                    .unwrap_or_default()
                    .trim()
                    .to_string();
                let name = if comm.is_empty() {
                    "browser".to_string()
                } else {
                    comm
                };
                return (ppid, name);
            }
        }
    }
    (0, "browser".to_string())
}

fn read_native_message<R: Read>(reader: &mut R) -> Result<Option<Vec<u8>>> {
    let mut len_buf = [0u8; 4];
    match reader.read_exact(&mut len_buf) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    let len = u32::from_le_bytes(len_buf) as usize;
    if len == 0 || len > 32 * 1024 * 1024 {
        bail!("invalid native message length: {len}");
    }
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf)?;
    Ok(Some(buf))
}

fn write_meta(meta_path: &Path, meta: &BridgeMeta) {
    if let Ok(json) = serde_json::to_vec_pretty(meta) {
        let _ = std::fs::write(meta_path, json);
    }
}

struct CleanupGuard {
    sock_path: PathBuf,
    meta_path: PathBuf,
}

impl Drop for CleanupGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.sock_path);
        let _ = std::fs::remove_file(&self.meta_path);
    }
}

#[cfg(unix)]
fn handle_ipc_client(
    stream: UnixStream,
    state: Arc<BridgeState>,
    req_counter: Arc<AtomicU64>,
) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(25)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(25)));

    let mut reader = BufReader::new(match stream.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    });
    let mut line = String::new();
    if reader.read_line(&mut line).unwrap_or(0) == 0 {
        return;
    }

    let mut req: serde_json::Value = match serde_json::from_str(line.trim()) {
        Ok(v) => v,
        Err(err) => {
            let _ = write_json_line(&stream, &serde_json::json!({"ok": false, "error": err.to_string()}));
            return;
        }
    };

    if req.get("cmd").and_then(|v| v.as_str()) == Some("ping") {
        let browser = state.browser_name.lock().unwrap().clone();
        let _ = write_json_line(&stream, &serde_json::json!({"ok": true, "browser": browser}));
        return;
    }

    let req_id = format!("r-{}", req_counter.fetch_add(1, Ordering::Relaxed) + 1);
    req["id"] = serde_json::Value::String(req_id.clone());

    let waiter = Arc::new(PendingWaiter {
        response: Mutex::new(None),
        cvar: Condvar::new(),
    });
    state
        .pending
        .lock()
        .unwrap()
        .insert(req_id.clone(), Arc::clone(&waiter));

    if let Err(err) = state.send_native(&req) {
        state.pending.lock().unwrap().remove(&req_id);
        let _ = write_json_line(&stream, &serde_json::json!({"ok": false, "error": err.to_string()}));
        return;
    }

    let mut guard = waiter.response.lock().unwrap();
    let deadline = Duration::from_secs(25);
    let reply = if let Some(resp) = guard.take() {
        resp
    } else {
        let (mut g, _) = waiter.cvar.wait_timeout(guard, deadline).unwrap();
        g.take().unwrap_or_else(|| {
            state.pending.lock().unwrap().remove(&req_id);
            state.chunks.lock().unwrap().remove(&req_id);
            r#"{"ok":false,"error":"timed out waiting for browser extension"}"#.to_string()
        })
    };

    let mut writer = stream;
    let _ = writer.write_all(reply.as_bytes());
    let _ = writer.write_all(b"\n");
    let _ = writer.flush();
}

#[cfg(unix)]
fn write_json_line(mut stream: &UnixStream, val: &serde_json::Value) -> io::Result<()> {
    let bytes = serde_json::to_vec(val).unwrap_or_default();
    stream.write_all(&bytes)?;
    stream.write_all(b"\n")?;
    stream.flush()
}

fn main() -> Result<()> {
    let pid = std::process::id();
    let (ppid, initial_browser) = detect_parent_browser();
    let dir = bridge_runtime_dir();
    std::fs::create_dir_all(&dir)?;

    let sock_path = dir.join(format!("bridge-{pid}.sock"));
    let meta_path = dir.join(format!("bridge-{pid}.json"));
    let _ = std::fs::remove_file(&sock_path);

    let _cleanup = CleanupGuard {
        sock_path: sock_path.clone(),
        meta_path: meta_path.clone(),
    };

    let meta = BridgeMeta {
        pid,
        ppid,
        browser: initial_browser.clone(),
        socket_path: sock_path.to_string_lossy().to_string(),
    };
    write_meta(&meta_path, &meta);

    let state = Arc::new(BridgeState::new(initial_browser));
    let req_counter = Arc::new(AtomicU64::new(0));

    #[cfg(unix)]
    {
        let listener = UnixListener::bind(&sock_path)
            .with_context(|| format!("failed to bind {}", sock_path.display()))?;
        let state_ipc = Arc::clone(&state);
        let counter_ipc = Arc::clone(&req_counter);
        std::thread::spawn(move || {
            for conn in listener.incoming().flatten() {
                let s = Arc::clone(&state_ipc);
                let c = Arc::clone(&counter_ipc);
                std::thread::spawn(move || handle_ipc_client(conn, s, c));
            }
        });
    }

    // Main loop: read Native Messaging frames from browser stdin until browser disconnects
    let mut stdin = io::stdin().lock();
    while let Some(raw) = read_native_message(&mut stdin)? {
        let Ok(msg) = serde_json::from_slice::<ExtensionMsg>(&raw) else {
            continue;
        };
        match msg.kind.as_str() {
            "hello" => {
                if let Some(b) = msg.browser
                    && !b.is_empty()
                {
                    let mut bn = state.browser_name.lock().unwrap();
                    // Prefer specific /proc parent comm (e.g. "helium") over generic "chromium"
                    if *bn == "browser" {
                        *bn = b.clone();
                        write_meta(
                            &meta_path,
                            &BridgeMeta {
                                pid,
                                ppid,
                                browser: b,
                                socket_path: sock_path.to_string_lossy().to_string(),
                            },
                        );
                    }
                }
            }
            "response" => {
                if let (Some(id), Some(payload)) = (msg.id, msg.payload) {
                    state.complete(&id, payload);
                }
            }
            "chunk" => {
                if let (Some(id), Some(idx), Some(total), Some(data)) =
                    (msg.id, msg.idx, msg.total, msg.data)
                    && total > 0
                    && idx < total
                {
                    let assembled = {
                        let mut map = state.chunks.lock().unwrap();
                        let entry = map
                            .entry(id.clone())
                            .or_insert_with(|| (0, vec![None; total]));
                        if entry.1.len() == total && entry.1[idx].is_none() {
                            entry.1[idx] = Some(data);
                            entry.0 += 1;
                        }
                        if entry.0 == total {
                            let (_, parts) = map.remove(&id).unwrap();
                            Some(
                                parts
                                    .into_iter()
                                    .flatten()
                                    .collect::<String>(),
                            )
                        } else {
                            None
                        }
                    };
                    if let Some(full) = assembled {
                        state.complete(&id, full);
                    }
                }
            }
            _ => {}
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_framing_roundtrip() {
        let payload = br#"{"type":"hello","browser":"helium"}"#;
        let mut framed = Vec::new();
        framed.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        framed.extend_from_slice(payload);

        let mut cursor = io::Cursor::new(framed);
        let decoded = read_native_message(&mut cursor).unwrap().unwrap();
        assert_eq!(decoded, payload);
        assert!(read_native_message(&mut cursor).unwrap().is_none());
    }
}
