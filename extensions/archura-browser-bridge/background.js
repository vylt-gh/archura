// Archura Browser DOM Bridge — Manifest V3 Background Worker (Chromium + Firefox)
// Includes CORS-free fetching of cross-origin viewport images and CDN @font-face rules!
const api = globalThis.browser || globalThis.chrome;
const HOST_NAME = "dev.archura.bridge";
const CHUNK_BYTES = 512 * 1024;

let port = null;
let reconnectTimer = null;

function detectBrowserName() {
  const ua = navigator.userAgent || "";
  if (ua.includes("Firefox")) return "firefox";
  if (ua.includes("Edg/")) return "edge";
  if (ua.includes("Vivaldi")) return "vivaldi";
  if (ua.includes("OPR/")) return "opera";
  if (ua.includes("Brave")) return "brave";
  if (ua.includes("Chrome/")) return "chromium";
  return "browser";
}

function connectNative() {
  if (port) return;
  try {
    port = api.runtime.connectNative(HOST_NAME);
  } catch (err) {
    console.warn("[archura-bridge] connectNative failed:", err);
    scheduleReconnect();
    return;
  }

  port.onMessage.addListener((msg) => {
    handleHostMessage(msg).catch((err) => {
      sendReply(msg && msg.id, { ok: false, error: String(err) });
    });
  });

  port.onDisconnect.addListener(() => {
    void api.runtime.lastError;
    port = null;
    scheduleReconnect();
  });

  try {
    port.postMessage({
      type: "hello",
      browser: detectBrowserName(),
      user_agent: navigator.userAgent || "",
    });
  } catch (_) {}
}

function scheduleReconnect() {
  if (reconnectTimer) return;
  reconnectTimer = setTimeout(() => {
    reconnectTimer = null;
    connectNative();
  }, 3000);
}

function sendReply(reqId, payload) {
  if (!port || !reqId) return;
  const json = JSON.stringify(payload);
  if (json.length <= CHUNK_BYTES) {
    port.postMessage({ type: "response", id: reqId, payload: json });
    return;
  }
  const total = Math.ceil(json.length / CHUNK_BYTES);
  for (let idx = 0; idx < total; idx++) {
    const slice = json.slice(idx * CHUNK_BYTES, (idx + 1) * CHUNK_BYTES);
    port.postMessage({ type: "chunk", id: reqId, idx, total, data: slice });
  }
}

function normalizeAssetMime(url, rawMime) {
  const cleanMime = (rawMime || "").split(";")[0].trim().toLowerCase();
  if (cleanMime && cleanMime !== "application/octet-stream" && cleanMime !== "binary/octet-stream" && cleanMime !== "text/plain") {
    return cleanMime;
  }
  const path = url.split(/[?#]/)[0].toLowerCase();
  if (path.endsWith(".woff2")) return "font/woff2";
  if (path.endsWith(".woff")) return "font/woff";
  if (path.endsWith(".otf")) return "font/otf";
  if (path.endsWith(".ttf")) return "font/ttf";
  if (path.endsWith(".png")) return "image/png";
  if (path.endsWith(".jpg") || path.endsWith(".jpeg")) return "image/jpeg";
  if (path.endsWith(".webp")) return "image/webp";
  if (path.endsWith(".svg")) return "image/svg+xml";
  return cleanMime || "application/octet-stream";
}

async function fetchAsDataUri(url, timeoutMs = 6000) {
  const ctrl = new AbortController();
  const timer = setTimeout(() => ctrl.abort(), timeoutMs);
  try {
    const resp = await fetch(url, { credentials: "include", signal: ctrl.signal });
    if (!resp.ok) return null;
    const blob = await resp.blob();
    if (blob.size === 0 || blob.size > 15_000_000) return null;
    const buf = await blob.arrayBuffer();
    const bytes = new Uint8Array(buf);
    let bin = "";
    const step = 0x8000;
    for (let i = 0; i < bytes.length; i += step) {
      bin += String.fromCharCode.apply(null, bytes.subarray(i, i + step));
    }
    const mime = normalizeAssetMime(url, blob.type);
    return { dataUri: `data:${mime};base64,${btoa(bin)}`, base64: btoa(bin), mime, blob };
  } catch (_) {
    return null;
  } finally {
    clearTimeout(timer);
  }
}

async function blobToPngBase64(blob) {
  try {
    if (blob.type === "image/png") {
      const buf = await blob.arrayBuffer();
      const bytes = new Uint8Array(buf);
      let bin = "";
      for (let i = 0; i < bytes.length; i += 0x8000) {
        bin += String.fromCharCode.apply(null, bytes.subarray(i, i + 0x8000));
      }
      return btoa(bin);
    }
    const bmp = await createImageBitmap(blob);
    const canvas = new OffscreenCanvas(bmp.width, bmp.height);
    const ctx = canvas.getContext("2d");
    ctx.drawImage(bmp, 0, 0);
    bmp.close();
    const pngBlob = await canvas.convertToBlob({ type: "image/png" });
    const buf = await pngBlob.arrayBuffer();
    const bytes = new Uint8Array(buf);
    let bin = "";
    for (let i = 0; i < bytes.length; i += 0x8000) {
      bin += String.fromCharCode.apply(null, bytes.subarray(i, i + 0x8000));
    }
    return btoa(bin);
  } catch (_) {
    return null;
  }
}

async function inlineCrossOriginAssets(snap) {
  let html = snap.dom_html || "";
  const assets = snap.assets || {};
  const imgUrls = snap.pending_image_urls || [];
  const sheetUrls = snap.pending_stylesheet_urls || [];

  // 1. Inline ALL cross-origin viewport images into BOTH dom_html AND vector_nodes/assets (CORS-free, uncapped!)
  const fetchedByUrl = new Map();
  if (imgUrls.length > 0) {
    const results = await Promise.all(
      imgUrls.map(async (u) => [u, await fetchAsDataUri(u, 6000)])
    );
    let extraAssetIdx = Object.keys(assets).length;
    for (const [origUrl, fetched] of results) {
      if (fetched) fetchedByUrl.set(origUrl, fetched);
    }
    const orderedEntries = Array.from(fetchedByUrl.entries())
      .sort((a, b) => b[0].length - a[0].length);
    for (const [origUrl, fetched] of orderedEntries) {
      const escaped = origUrl.replace(/&/g, "&amp;");
      html = html.split(origUrl).join(fetched.dataUri);
      if (escaped !== origUrl) {
        html = html.split(escaped).join(fetched.dataUri);
      }
    }
    // Also patch inline <svg> markup inside vector_nodes (e.g. avatar <image href="https://..."> inside SVG!)
    if (Array.isArray(snap.vector_nodes)) {
      for (const vn of snap.vector_nodes) {
        if (vn.inline_svg) {
          for (const [origUrl, fetched] of orderedEntries) {
            const escaped = origUrl.replace(/&/g, "&amp;");
            if (vn.inline_svg.includes(origUrl)) {
              vn.inline_svg = vn.inline_svg.split(origUrl).join(fetched.dataUri);
            }
            if (escaped !== origUrl && vn.inline_svg.includes(escaped)) {
              vn.inline_svg = vn.inline_svg.split(escaped).join(fetched.dataUri);
            }
          }
        }
        if (!vn.asset_id && vn.pending_src && fetchedByUrl.has(vn.pending_src)) {
          const pngB64 = await blobToPngBase64(fetchedByUrl.get(vn.pending_src).blob);
          if (pngB64) {
            extraAssetIdx += 1;
            const aid = "dom-ximg-" + extraAssetIdx;
            assets[aid] = pngB64;
            vn.asset_id = aid;
          }
        }
        delete vn.pending_src;
      }
    }
  }

  // 2. Collect ALL @font-face blocks (both same-origin from snap.font_face_css AND ALL cross-origin CDN stylesheets, UNCAPPED!)
  //    and inline EVERY referenced font binary (woff2/woff/ttf/otf) as a real data: URI!
  const collectedBlocks = [];
  if (snap.font_face_css && snap.font_face_css.trim()) {
    collectedBlocks.push(snap.font_face_css);
  }

  const fontFaceRe = /@font-face\s*\{[^}]*\}/gi;
  if (sheetUrls.length > 0) {
    const cssTexts = await Promise.all(
      sheetUrls.map(async (sheetUrl) => {
        const ctrl = new AbortController();
        const timer = setTimeout(() => ctrl.abort(), 5000);
        try {
          const r = await fetch(sheetUrl, { signal: ctrl.signal });
          if (!r.ok) return null;
          return [sheetUrl, await r.text()];
        } catch (_) {
          return null;
        } finally {
          clearTimeout(timer);
        }
      })
    );
    for (const pair of cssTexts) {
      if (!pair) continue;
      const [baseUrl, css] = pair;
      const matches = css.match(fontFaceRe);
      if (!matches) continue;
      for (const block of matches) {
        const resolved = block.replace(/url\((["']?)([^)"']+)\1\)/gi, (_m, q, rel) => {
          if (rel.startsWith("data:") || /^https?:\/\//i.test(rel)) return `url(${q}${rel}${q})`;
          try {
            return `url("${new URL(rel, baseUrl).href}")`;
          } catch (_) {
            return `url(${q}${rel}${q})`;
          }
        });
        collectedBlocks.push(resolved);
      }
    }
  }

  // Discover EVERY http(s) font binary URL across ALL collected @font-face rules (uncapped!)
  let combinedFontCss = collectedBlocks.join("\n");
  const fontFileUrls = new Set();
  const urlRe = /url\((["']?)(https?:\/\/[^)"']+)\1\)/gi;
  let um;
  while ((um = urlRe.exec(combinedFontCss)) !== null) {
    fontFileUrls.add(um[2]);
  }

  if (fontFileUrls.size > 0) {
    const fontResults = await Promise.all(
      Array.from(fontFileUrls).map(async (fu) => [fu, await fetchAsDataUri(fu, 6000)])
    );
    const fontUriMap = new Map();
    for (const [fu, fetched] of fontResults) {
      if (fetched && fetched.dataUri) fontUriMap.set(fu, fetched.dataUri);
    }
    if (fontUriMap.size > 0) {
      combinedFontCss = combinedFontCss.replace(/url\((["']?)(https?:\/\/[^)"']+)\1\)/gi, (match, q, u) => {
        const dataUri = fontUriMap.get(u);
        return dataUri ? `url(${q}${dataUri}${q})` : match;
      });
    }
  }

  // Patch the inlined @font-face CSS into BOTH dom_html AND snap.font_face_css (for SVG <defs><style>!)
  if (combinedFontCss.trim()) {
    if (snap.font_face_css && snap.font_face_css.trim()) {
      html = html.replace(snap.font_face_css, () => "");
    }
    html = html.replace("/*__ARCHURA_EXTRA_FONTS__*/", () => combinedFontCss);
    snap.font_face_css = combinedFontCss;
  }

  snap.dom_html = html;
  snap.assets = assets;
  delete snap.pending_image_urls;
  delete snap.pending_stylesheet_urls;
  return snap;
}

async function findTargetTab(windowTitle) {
  const tabs = await api.tabs.query({ active: true });
  if (!tabs || tabs.length === 0) return null;

  if (windowTitle) {
    const needle = windowTitle.toLowerCase();
    const byTitle = tabs.find(
      (t) =>
        t.title &&
        (needle.includes(t.title.toLowerCase()) || t.title.toLowerCase().includes(needle))
    );
    if (byTitle) return byTitle;
  }

  const focused = await api.tabs.query({ active: true, lastFocusedWindow: true });
  if (focused && focused.length > 0) return focused[0];
  return tabs[0];
}

async function handleHostMessage(msg) {
  if (!msg || msg.cmd !== "capture_dom") return;
  const reqId = msg.id;

  const tab = await findTargetTab(msg.window_title || "");
  if (!tab || !tab.id) {
    sendReply(reqId, { ok: false, error: "no active browser tab found" });
    return;
  }
  if (tab.url && /^(chrome|edge|about|chrome-extension|moz-extension):/i.test(tab.url)) {
    sendReply(reqId, { ok: false, error: "browser internal page cannot be scripted: " + tab.url });
    return;
  }

  const cropWithFlag = msg.crop
    ? Object.assign({ window_relative: true }, msg.crop)
    : null;

  await api.scripting.executeScript({
    target: { tabId: tab.id },
    func: (crop) => {
      globalThis.__ARCHURA_CROP__ = crop || null;
    },
    args: [cropWithFlag],
  });

  const results = await api.scripting.executeScript({
    target: { tabId: tab.id },
    files: ["dom_snapshot.js"],
  });

  let snap = results && results[0] ? results[0].result : null;
  if (!snap) {
    sendReply(reqId, { ok: false, error: "dom_snapshot.js returned empty result" });
    return;
  }

  snap = await inlineCrossOriginAssets(snap);
  sendReply(reqId, { ok: true, snapshot: snap });
}

if (api.alarms) {
  api.alarms.create("archura-keepalive", { periodInMinutes: 0.5 });
  api.alarms.onAlarm.addListener(() => connectNative());
}

api.runtime.onStartup?.addListener(() => connectNative());
api.runtime.onInstalled?.addListener(() => connectNative());
connectNative();
