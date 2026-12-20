# Archura

**Archura** is an accuracy-first DOM screenshot tool built as a **KDE Spectacle 6.8.4 fork** backed by a lean Rust multi-source DOM extraction engine.

Instead of flattening everything into pixels or hallucinating text with OCR, Archura extracts the real live DOM / structured UI from whatever app you capture — with real fonts inlined directly into both `.html` and `.svg` — and falls back honestly to lossless pixels (+ optional 2×/4× upscaling) when an app exposes nothing.

---

## Concrete DOM Sources (Priority Order, Zero OCR)

1. **Browser Extension Bridge** (`extensions/archura-browser-bridge/` + `archura-bridge`)
   - Works on **Helium, Chrome, Chromium, Brave, Vivaldi, Edge, Opera, Firefox, Zen, LibreWolf, Floorp** with zero browser launch flags.
   - Captures live HTML + computed CSS + Shadow DOM + same-origin iframes + `::before`/`::after` + `<canvas>`/`<video>` frames + inline `<svg>` + per-line `Range.getClientRects()` text.
   - Extension worker fetches cross-origin images and `@font-face` font binaries CORS-free and inlines them as `data:` URIs.
2. **Chrome DevTools Protocol (CDP)** (`archura-capture/src/providers/cdp.rs`)
   - Auto-discovers `--remote-debugging-port` and `DevToolsActivePort` across Chromium browsers, Electron apps (**Discord, Obsidian, VS Code, Spotify, Vesktop, Slack, Signal, Cursor, Element**), and CEF (**Steam**).
   - Queries `CSS.getPlatformFontsForNode` for ground-truth Blink-rendered fonts per text style.
3. **Firefox Remote / WebDriver BiDi** (`firefox_bidi.rs`)
4. **Terminals & Editors** (`providers/terminal/`, `providers/app_dbus.rs`)
   - `tmux` (auto-detected via `/proc` descendant tree in any terminal), `zellij`, `kitty` remote control + `kitty.conf` font/palette, `wezterm`, `konsole` D-Bus, live `Neovim` RPC sockets, and `Kate`/`KWrite` D-Bus.
   - Measures real OpenType advance/baseline metrics directly from installed font files via `ttf-parser`.
5. **Deep Native Accessibility** (`native_a11y.rs`)
   - Deep AT-SPI2 traversal (depth 128, wrapper collapsing) for Qt6/KDE and GTK3/GTK4 apps, paired with hybrid pixel chrome and explicit `StyleProvenance` tracking.
6. **Honest Pixel Fallback + Upscaler** (`upscale.rs`)
   - Lossless pixel screenshots for opaque apps (games, video) with on-demand 2×/4× **Real-ESRGAN Vulkan** (`realesrgan-ncnn-vulkan` if installed) or built-in multi-threaded **Lanczos3 + Contrast-Adaptive Sharpening (CAS)**.

---

## Exports

- **`.html`**: Pure standalone DOM screenshot — zero Archura bar, zero panel, zero scripts, with real web/OS `@font-face` binaries embedded inline.
- **`.svg`**: Layered, Inkscape/Figma-editable vector `<rect>`, `<text>`, nested `<svg>` (preserving `viewBox` + resolved `fill`), `<image>` for media only, and embedded `@font-face` binaries inside `<defs><style>`.
- **`.png`**: Lossless pixel output (+ optional 2×/4× upscale).
- **Clipboard Copy**: Multi-MIME (`text/html` + `image/svg+xml` + `image/png`) simultaneously.

---

## Building & Setup

### 1. Build the Rust DOM engine + Spectacle fork
```bash
cargo build --workspace
cmake -S spectacle -B spectacle/build -G Ninja -DCMAKE_BUILD_TYPE=RelWithDebInfo -DBUILD_TESTING=OFF
ninja -C spectacle/build
```

### 2. Run interactive setup (configures all concrete DOM sources)
```bash
./target/debug/archura setup
# Options: `--yes` (non-interactive) | `--revert` (undo all config overrides & restore .archura.bak)
```
This installs `archura-bridge` atomically to `~/.local/bin/archura-bridge`, configures browser Native Messaging hosts, deploys unpacked Chromium/Firefox extensions, optionally adds user-local `~/.local/share/applications/` CDP overrides for installed Electron apps (Discord, Obsidian, etc.), configures `kitty` remote control, and enables AT-SPI2.

Check live status of every DOM source anytime:
```bash
./target/debug/archura doctor
```

### 3. Launch the Spectacle fork
```bash
./run-archura.sh
# Or jump straight into Rectangular Region:
./run-archura.sh -r
```

### 4. CLI usage
```bash
./target/debug/archura -a -o shot.html          # Active window -> pure HTML
./target/debug/archura -w helium -o page.svg    # Specific window -> layered SVG with embedded fonts
./target/debug/archura -a -c                    # Active window -> clipboard
./target/debug/archura export shot.archura --format svg -o shot.svg
./target/debug/archura upscale-image in.png out-2x.png --factor 2
```

---

## Workspace Layout

- `spectacle/` — KDE Spectacle 6.8.4 fork (`DomCaptureManager`, wired `Save`/`Save As`/`Copy`/`ExportMenu`/`Settings`/`ViewerPage.qml`)
- `crates/archura-core/` — v0.2 `.archura` archive format (`manifest.json`, `tree.json`, `dom.html`, `fonts.css`, `assets/`), `StyleProvenance`, region cropping, redaction
- `crates/archura-capture/` — Compositor stacking-order introspection (`KWin`, `Hyprland`, `Sway`, `X11`) + 6-tier DOM provider cascade + interactive `setup` & `doctor`
- `crates/archura-bridge/` — Native Messaging host binary bridging browser extensions over Unix sockets
- `crates/archura-export/` — Pure HTML, Inkscape-ready SVG with embedded `@font-face` binaries (`font_embed.rs`), PNG/PDF, clipboard, and 2×/4× upscaler
- `crates/archura-cli/` — `archura` CLI & sidecar binary invoked by the Spectacle fork
- `extensions/archura-browser-bridge/` — Manifest V3 Chromium & Firefox WebExtension (`dom_snapshot.js`, `background.js`)
