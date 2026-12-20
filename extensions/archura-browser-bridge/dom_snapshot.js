// Archura Live DOM Snapshotter v2.1 (shared by Browser Bridge, CDP, and Firefox BiDi)
// Fixes:
//  - Never emits nested <body> inside <body>
//  - Hoists position:fixed/sticky elements out of scrolled container (no CSS transform trap)
//  - Diffs computed CSS against parent & defaults for 5-10x smaller standalone HTML
//  - Collects cross-origin image & stylesheet URLs so background.js can inline them CORS-free
//  - Filters visually hidden sr-only text (clip:rect(0,0,0,0) / 1px box)
//  - Splits wrapped multi-line text nodes into exact per-line client rects
//  - Preserves SVG viewBox + resolved fill/color for Inkscape-accurate vector icons
//  - Applies browser top-chrome offset when region-cropping from screen/window coordinates
(async function (cropArg) {
  const MAX_VECTOR_NODES = 25000;
  const MAX_ASSETS = 512;
  const MAX_HTML_NODES = 40000;
  const MAX_PENDING_URLS = 500;

  const vw = Math.max(1, Math.round(window.innerWidth));
  const vh = Math.max(1, Math.round(window.innerHeight));
  const dpr = window.devicePixelRatio || 1;

  // Compute exact browser chrome inset (tab bar + address bar) so window-relative region crops align!
  const chromeTop = Math.max(0, Math.round((window.outerHeight || vh) - vh));
  const chromeLeft = Math.max(0, Math.round((window.outerWidth || vw) - vw));

  let crop = { x: 0, y: 0, width: vw, height: vh };
  if (cropArg && cropArg.width > 1 && cropArg.height > 1) {
    const adjX = cropArg.window_relative ? Math.max(0, cropArg.x - (chromeLeft > 20 ? chromeLeft : 0)) : cropArg.x;
    const adjY = cropArg.window_relative ? Math.max(0, cropArg.y - (chromeTop > 20 && chromeTop < 260 ? chromeTop : 0)) : cropArg.y;
    const cx = Math.max(0, Math.min(vw - 1, adjX));
    const cy = Math.max(0, Math.min(vh - 1, adjY));
    crop = {
      x: cx,
      y: cy,
      width: Math.max(1, Math.min(vw - cx, cropArg.width)),
      height: Math.max(1, Math.min(vh - cy, cropArg.height)),
    };
  }

  const INTERSECTS_CROP = (r) =>
    r.width > 0.5 &&
    r.height > 0.5 &&
    r.right > crop.x &&
    r.left < crop.x + crop.width &&
    r.bottom > crop.y &&
    r.top < crop.y + crop.height;

  const SKIP_TAGS = new Set([
    "SCRIPT", "NOSCRIPT", "STYLE", "LINK", "META", "HEAD", "TITLE", "TEMPLATE", "BASE"
  ]);

  const INHERITED_PROPS = [
    "color", "font-family", "font-size", "font-weight", "font-style", "font-variant",
    "font-feature-settings", "font-variation-settings",
    "line-height", "letter-spacing", "word-spacing", "text-align", "text-transform",
    "text-indent", "white-space", "word-break", "overflow-wrap", "visibility",
    "list-style-type", "direction", "writing-mode"
  ];

  const BOX_PROPS = [
    "display", "position", "top", "right", "bottom", "left", "z-index",
    "float", "clear", "box-sizing", "width", "height", "min-width", "min-height",
    "max-width", "max-height", "aspect-ratio",
    "margin-top", "margin-right", "margin-bottom", "margin-left",
    "padding-top", "padding-right", "padding-bottom", "padding-left",
    "overflow-x", "overflow-y", "opacity",
    "background-color", "background-image", "background-size",
    "background-position", "background-repeat", "background-clip", "background-blend-mode",
    "border-top-left-radius", "border-top-right-radius", "border-bottom-right-radius", "border-bottom-left-radius",
    "border-collapse", "border-spacing", "table-layout",
    "box-shadow", "text-shadow", "outline", "outline-offset", "transform", "transform-origin",
    "filter", "backdrop-filter", "clip-path", "mix-blend-mode",
    "text-decoration-line", "text-decoration-color", "text-overflow",
    "vertical-align", "object-fit", "object-position", "fill", "stroke", "stroke-width"
  ];

  const FLEX_PROPS = [
    "flex-direction", "flex-wrap", "justify-content", "align-items", "align-content",
    "row-gap", "column-gap"
  ];
  const FLEX_ITEM_PROPS = ["flex-grow", "flex-shrink", "flex-basis", "align-self", "order"];
  const GRID_PROPS = ["grid-template-columns", "grid-template-rows", "row-gap", "column-gap", "align-items", "justify-content"];
  const GRID_ITEM_PROPS = ["grid-column", "grid-row", "align-self", "justify-self"];

  const SKIP_DEFAULTS = {
    "position": "static",
    "top": "auto", "right": "auto", "bottom": "auto", "left": "auto",
    "z-index": "auto", "float": "none", "clear": "none",
    "min-width": "0px", "min-height": "0px", "max-width": "none", "max-height": "none",
    "margin-top": "0px", "margin-right": "0px", "margin-bottom": "0px", "margin-left": "0px",
    "padding-top": "0px", "padding-right": "0px", "padding-bottom": "0px", "padding-left": "0px",
    "overflow-x": "visible", "overflow-y": "visible", "opacity": "1",
    "background-color": "rgba(0, 0, 0, 0)", "background-image": "none",
    "border-top-left-radius": "0px", "border-top-right-radius": "0px",
    "border-bottom-right-radius": "0px", "border-bottom-left-radius": "0px",
    "box-shadow": "none", "text-shadow": "none", "transform": "none",
    "filter": "none", "backdrop-filter": "none", "clip-path": "none",
    "mix-blend-mode": "normal", "text-decoration-line": "none", "text-overflow": "clip",
    "vertical-align": "baseline", "object-fit": "fill", "object-position": "50% 50%",
    "flex-direction": "row", "flex-wrap": "nowrap", "justify-content": "normal",
    "align-items": "normal", "align-content": "normal", "row-gap": "normal", "column-gap": "normal",
    "flex-grow": "0", "flex-shrink": "1", "flex-basis": "auto", "align-self": "auto", "order": "0",
    "grid-template-columns": "none", "grid-template-rows": "none",
    "grid-column": "auto", "grid-row": "auto", "justify-self": "auto",
    "stroke": "none", "stroke-width": "1px"
  };

  let idSeq = 0;
  let vectorCount = 0;
  let htmlNodeCount = 0;
  let assetCount = 0;
  const assets = {};
  const imgDataUriCache = new Map();
  const pendingImageUrls = new Set();
  const pendingStylesheetUrls = new Set();
  const fixedLayerChunks = [];

  function nextId() {
    idSeq += 1;
    return "n-" + idSeq;
  }

  function isTransparent(cssColor) {
    if (!cssColor || cssColor === "transparent" || cssColor === "rgba(0, 0, 0, 0)") return true;
    const m = cssColor.match(/rgba\([^,]+,[^,]+,[^,]+,\s*([0-9.]+)\)/);
    return m ? parseFloat(m[1]) <= 0.01 : false;
  }

  function isVisuallyHiddenSrOnly(cs, rect) {
    if (rect.width <= 1.5 && rect.height <= 1.5 && cs.overflow === "hidden") return true;
    if (cs.clip === "rect(0px, 0px, 0px, 0px)" || cs.clip === "rect(1px, 1px, 1px, 1px)") return true;
    if (cs.clipPath && cs.clipPath.includes("inset(50%)")) return true;
    if (cs.opacity === "0" || cs.visibility === "hidden" || cs.display === "none") return true;
    return false;
  }

  function elementToDataUri(el) {
    try {
      const tag = el.tagName;
      if (tag === "CANVAS") return el.toDataURL("image/png");
      if (tag === "IMG") {
        const key = el.currentSrc || el.src;
        if (!key) return null;
        if (key.startsWith("data:image/")) return key;
        if (imgDataUriCache.has(key)) return imgDataUriCache.get(key);
        if (!el.complete || el.naturalWidth === 0) return null;
        const c = document.createElement("canvas");
        c.width = Math.max(1, el.naturalWidth);
        c.height = Math.max(1, el.naturalHeight);
        const ctx = c.getContext("2d");
        ctx.drawImage(el, 0, 0, c.width, c.height);
        const uri = c.toDataURL("image/png");
        imgDataUriCache.set(key, uri);
        return uri;
      }
      if (tag === "VIDEO" && el.videoWidth > 0 && el.videoHeight > 0) {
        const c = document.createElement("canvas");
        c.width = Math.max(1, el.videoWidth);
        c.height = Math.max(1, el.videoHeight);
        const ctx = c.getContext("2d");
        ctx.drawImage(el, 0, 0, c.width, c.height);
        return c.toDataURL("image/png");
      }
    } catch (_) {
      // Cross-origin tainted canvas: record URL so extension background.js can inline CORS-free!
      const src = el.currentSrc || el.src;
      if (src && /^https?:\/\//i.test(src) && pendingImageUrls.size < MAX_PENDING_URLS) {
        pendingImageUrls.add(src);
      }
    }
    return null;
  }

  function registerPngAsset(dataUri) {
    if (!dataUri || assetCount >= MAX_ASSETS) return null;
    const marker = "data:image/png;base64,";
    if (!dataUri.startsWith(marker)) return null;
    assetCount += 1;
    const aid = "dom-asset-" + assetCount;
    assets[aid] = dataUri.slice(marker.length);
    return aid;
  }

  function escapeAttr(s) {
    return String(s).replace(/&/g, "&amp;").replace(/"/g, "&quot;").replace(/</g, "&lt;").replace(/>/g, "&gt;");
  }

  function escapeHtml(s) {
    return String(s).replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;");
  }

  function serializeStyle(cs, parentCs, el) {
    let out = "";
    const hasBgImg = cs.backgroundImage && cs.backgroundImage !== "none";
    const hasTransform = cs.transform && cs.transform !== "none";
    const disp = cs.display || "";
    const parentDisp = parentCs ? (parentCs.display || "") : "";
    const isSvg = el.namespaceURI === "http://www.w3.org/2000/svg";

    // Only emit inherited properties when they differ from parent!
    for (let i = 0; i < INHERITED_PROPS.length; i++) {
      const p = INHERITED_PROPS[i];
      const v = cs.getPropertyValue(p);
      if (!v) continue;
      if (parentCs && parentCs.getPropertyValue(p) === v) continue;
      if (!parentCs && (v === "normal" || v === "visible" || v === "none")) continue;
      out += p + ":" + v + ";";
    }

    // Emit box properties (skip defaults and irrelevant background/svg/transform subprops)
    for (let i = 0; i < BOX_PROPS.length; i++) {
      const p = BOX_PROPS[i];
      if (!hasBgImg && (p === "background-size" || p === "background-position" || p === "background-repeat" || p === "background-clip")) continue;
      if (!hasTransform && p === "transform-origin") continue;
      if (!isSvg && (p === "fill" || p === "stroke" || p === "stroke-width")) continue;
      const v = cs.getPropertyValue(p);
      if (!v || SKIP_DEFAULTS[p] === v) continue;
      if (p === "text-decoration-color" && cs.textDecorationLine === "none") continue;
      if (p === "background-image" && v.includes("url(")) {
        const m = v.match(/url\(["']?(https?:\/\/[^"')]+)["']?\)/);
        if (m && pendingImageUrls.size < MAX_PENDING_URLS) pendingImageUrls.add(m[1]);
      }
      out += p + ":" + v + ";";
    }

    // Emit active borders only on sides that actually have a border!
    for (const side of ["top", "right", "bottom", "left"]) {
      const st = cs.getPropertyValue("border-" + side + "-style");
      const bw = cs.getPropertyValue("border-" + side + "-width");
      if (st && st !== "none" && bw && bw !== "0px") {
        const bc = cs.getPropertyValue("border-" + side + "-color");
        out += "border-" + side + ":" + bw + " " + st + " " + bc + ";";
      }
    }

    if (disp.includes("flex")) {
      for (const p of FLEX_PROPS) {
        const v = cs.getPropertyValue(p);
        if (v && SKIP_DEFAULTS[p] !== v) out += p + ":" + v + ";";
      }
    }
    if (parentDisp.includes("flex")) {
      for (const p of FLEX_ITEM_PROPS) {
        const v = cs.getPropertyValue(p);
        if (v && SKIP_DEFAULTS[p] !== v) out += p + ":" + v + ";";
      }
    }
    if (disp.includes("grid")) {
      for (const p of GRID_PROPS) {
        const v = cs.getPropertyValue(p);
        if (v && SKIP_DEFAULTS[p] !== v) out += p + ":" + v + ";";
      }
    }
    if (parentDisp.includes("grid")) {
      for (const p of GRID_ITEM_PROPS) {
        const v = cs.getPropertyValue(p);
        if (v && SKIP_DEFAULTS[p] !== v) out += p + ":" + v + ";";
      }
    }

    return out;
  }

  function serializePseudo(el, parentCs, which) {
    const cs = getComputedStyle(el, which);
    const content = cs.content;
    if (!content || content === "none" || content === "normal" || content === '""' || content === "''") return "";
    let text = content;
    if ((text.startsWith('"') && text.endsWith('"')) || (text.startsWith("'") && text.endsWith("'"))) {
      text = text.slice(1, -1);
    } else if (text.startsWith("url(")) {
      return "";
    }
    if (!text) return "";
    const style = serializeStyle(cs, parentCs, el);
    return '<span style="' + escapeAttr(style) + '">' + escapeHtml(text) + "</span>";
  }

  function mapRole(el, cs) {
    const aria = ((el.getAttribute && el.getAttribute("role")) || "").toLowerCase();
    const tag = el.tagName;
    if (aria === "button" || tag === "BUTTON") return "button";
    if (aria === "link" || tag === "A") return "link";
    if (/^H[1-6]$/.test(tag) || aria === "heading") return "heading";
    if (tag === "IMG") return "image";
    if (tag === "CANVAS" || tag === "VIDEO") return "canvas";
    if (tag === "SVG") return "svg";
    if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT") return "input";
    if (tag === "NAV" || aria === "toolbar" || aria === "navigation") return "toolbar";
    if (tag === "LI" || aria === "listitem") return "list_item";
    if (tag === "UL" || tag === "OL" || aria === "list") return "list";
    if (tag === "TABLE") return "table";
    if (tag === "TR") return "table_row";
    if (tag === "TD" || tag === "TH") return "table_cell";
    if (tag === "HR") return "separator";
    if (cs && cs.display === "inline") return "text";
    return "panel";
  }

  function parseAlign(ta) {
    if (ta === "center") return "center";
    if (ta === "right" || ta === "end") return "right";
    return "left";
  }

  function extractTextStyle(cs) {
    const fw = parseInt(cs.fontWeight, 10);
    return {
      fg_color: !isTransparent(cs.color) ? cs.color : null,
      font_family: cs.fontFamily || null,
      font_size: parseFloat(cs.fontSize) || 14.0,
      font_weight: Number.isFinite(fw) ? fw : 400,
      italic: cs.fontStyle === "italic" || cs.fontStyle === "oblique",
      underline: (cs.textDecorationLine || "").includes("underline"),
      opacity: parseFloat(cs.opacity) || 1.0,
      text_align: parseAlign(cs.textAlign),
    };
  }

  function extractBoxStyle(cs) {
    const bw = Math.max(
      parseFloat(cs.borderTopWidth) || 0,
      parseFloat(cs.borderRightWidth) || 0,
      parseFloat(cs.borderBottomWidth) || 0,
      parseFloat(cs.borderLeftWidth) || 0
    );
    const hasBorder = bw > 0 && (
      cs.borderTopStyle !== "none" || cs.borderRightStyle !== "none" ||
      cs.borderBottomStyle !== "none" || cs.borderLeftStyle !== "none"
    );
    const br = parseFloat(cs.borderTopLeftRadius) || 0;
    return Object.assign(extractTextStyle(cs), {
      bg_color: !isTransparent(cs.backgroundColor) ? cs.backgroundColor : null,
      border_color: hasBorder && !isTransparent(cs.borderTopColor) ? cs.borderTopColor : null,
      border_width: hasBorder ? bw : 0,
      border_radius: br,
    });
  }

  function cleanSvgMarkup(svgEl, rect, cs) {
    const clone = svgEl.cloneNode(true);
    clone.setAttribute("xmlns", "http://www.w3.org/2000/svg");
    clone.setAttribute("width", String(rect.width.toFixed(1)));
    clone.setAttribute("height", String(rect.height.toFixed(1)));
    const vb = svgEl.getAttribute("viewBox");
    if (vb) {
      clone.setAttribute("viewBox", vb);
    } else {
      clone.setAttribute("viewBox", "0 0 " + rect.width.toFixed(1) + " " + rect.height.toFixed(1));
    }
    // Resolve inherited fill / currentColor explicitly so Inkscape renders icons in exact color!
    const col = cs.color || "#000000";
    const computedFill = cs.fill && cs.fill !== "none" ? cs.fill : col;
    if (!clone.getAttribute("fill") || clone.getAttribute("fill") === "currentColor") {
      clone.setAttribute("fill", computedFill);
    }
    let xml = clone.outerHTML;
    xml = xml.replace(/currentColor/gi, col);
    return xml;
  }

  // Splits a wrapped Text node into exact per-line visual runs so multi-line paragraphs stay faithful in SVG!
  function emitPerLineTextNodes(textNode, parentEl, cs) {
    const raw = textNode.nodeValue || "";
    if (!raw.trim()) return;
    const style = extractTextStyle(cs);
    const domId = parentEl.__archuraId || null;
    const tag = parentEl.tagName.toLowerCase();

    const fullRange = document.createRange();
    fullRange.selectNodeContents(textNode);
    const rects = fullRange.getClientRects();
    if (rects.length === 0) return;

    if (rects.length === 1) {
      const r = rects[0];
      if (INTERSECTS_CROP(r)) {
        vectorCount += 1;
        vectorNodes.push({
          id: nextId(),
          dom_id: domId,
          role: "text",
          tag,
          text: raw.replace(/\s+/g, " ").trim(),
          bounds: { x: r.left - crop.x, y: r.top - crop.y, width: r.width, height: r.height },
          style,
        });
      }
      return;
    }

    // Group word tokens by their visual baseline (clientRect.top within 3px)
    const tokenRe = /\S+/g;
    let m;
    const lines = [];
    const wordRange = document.createRange();
    while ((m = tokenRe.exec(raw)) !== null) {
      wordRange.setStart(textNode, m.index);
      wordRange.setEnd(textNode, m.index + m[0].length);
      const wr = wordRange.getBoundingClientRect();
      if (!INTERSECTS_CROP(wr)) continue;
      const last = lines[lines.length - 1];
      if (last && Math.abs(last.top - wr.top) <= Math.max(3, style.font_size * 0.35)) {
        last.words.push(m[0]);
        last.left = Math.min(last.left, wr.left);
        last.right = Math.max(last.right, wr.right);
        last.bottom = Math.max(last.bottom, wr.bottom);
      } else {
        lines.push({
          words: [m[0]],
          left: wr.left,
          top: wr.top,
          right: wr.right,
          bottom: wr.bottom,
        });
      }
    }

    for (const ln of lines) {
      if (vectorCount >= MAX_VECTOR_NODES) break;
      vectorCount += 1;
      vectorNodes.push({
        id: nextId(),
        dom_id: domId,
        role: "text",
        tag,
        text: ln.words.join(" "),
        bounds: {
          x: ln.left - crop.x,
          y: ln.top - crop.y,
          width: Math.max(1, ln.right - ln.left),
          height: Math.max(1, ln.bottom - ln.top),
        },
        style,
      });
    }
  }

  const vectorNodes = [];

  function walkHtmlAndVector(node, parentCs, inheritedHidden, inFixedHoist) {
    if (htmlNodeCount >= MAX_HTML_NODES) return "";

    if (node.nodeType === Node.TEXT_NODE) {
      const raw = node.nodeValue || "";
      if (!raw.trim()) return raw.length > 0 ? " " : "";
      if (!inheritedHidden && vectorCount < MAX_VECTOR_NODES && node.parentElement) {
        try {
          const parentEl = node.parentElement;
          const cs = getComputedStyle(parentEl);
          const pr = parentEl.getBoundingClientRect();
          if (!isVisuallyHiddenSrOnly(cs, pr)) {
            emitPerLineTextNodes(node, parentEl, cs);
          }
        } catch (_) {}
      }
      return escapeHtml(raw);
    }

    if (node.nodeType !== Node.ELEMENT_NODE) return "";
    const el = node;
    const tag = el.tagName;
    if (SKIP_TAGS.has(tag)) return "";

    const cs = getComputedStyle(el);
    if (cs.display === "none") return "";
    const rect = el.getBoundingClientRect();
    const isHidden = inheritedHidden || isVisuallyHiddenSrOnly(cs, rect);

    const inCrop = INTERSECTS_CROP(rect);
    if (!inCrop && cs.overflow === "hidden" && tag !== "BODY" && tag !== "HTML") {
      return "";
    }

    // Hoist visible position:fixed / sticky elements into top-level fixed layer so scroll offset NEVER breaks them!
    if (!inFixedHoist && tag !== "BODY" && (cs.position === "fixed" || cs.position === "sticky") && inCrop && !isHidden) {
      const fixedHtml = walkHtmlAndVector(el, parentCs, false, true);
      if (fixedHtml) {
        fixedLayerChunks.push(
          '<div style="position:absolute;left:' + (rect.left - crop.x).toFixed(1) +
          'px;top:' + (rect.top - crop.y).toFixed(1) +
          'px;width:' + rect.width.toFixed(1) +
          'px;height:' + rect.height.toFixed(1) +
          'px;z-index:' + (cs.zIndex !== "auto" ? cs.zIndex : "10") + ';">' +
          fixedHtml + "</div>"
        );
      }
      return "";
    }

    htmlNodeCount += 1;
    const archId = nextId();
    el.__archuraId = archId;
    if (globalThis.__ARCHURA_CDP__) {
      el.setAttribute("data-archura-cdp", archId);
    }

    // Emit vector layer entry for visible boxes, SVGs, images, canvases, inputs
    if (!isHidden && inCrop && vectorCount < MAX_VECTOR_NODES) {
      const boxStyle = extractBoxStyle(cs);
      if (tag === "SVG" || tag === "svg") {
        vectorCount += 1;
        vectorNodes.push({
          id: archId,
          dom_id: archId,
          role: "svg",
          tag: "svg",
          bounds: { x: rect.left - crop.x, y: rect.top - crop.y, width: rect.width, height: rect.height },
          style: boxStyle,
          inline_svg: cleanSvgMarkup(el, rect, cs),
        });
      } else if (tag === "IMG" || tag === "CANVAS" || tag === "VIDEO") {
        const uri = elementToDataUri(el);
        const aid = registerPngAsset(uri);
        const fallbackSrc = !aid && tag === "IMG" ? (el.currentSrc || el.src || null) : null;
        vectorCount += 1;
        vectorNodes.push({
          id: archId,
          dom_id: archId,
          role: tag === "IMG" ? "image" : "canvas",
          tag: tag.toLowerCase(),
          name: el.getAttribute("alt") || null,
          bounds: { x: rect.left - crop.x, y: rect.top - crop.y, width: rect.width, height: rect.height },
          style: boxStyle,
          asset_id: aid,
          pending_src: fallbackSrc,
        });
      } else if (tag === "INPUT" || tag === "TEXTAREA") {
        const val = el.type === "password" ? "•".repeat((el.value || "").length) : (el.value || el.placeholder || "");
        vectorCount += 1;
        vectorNodes.push({
          id: archId,
          dom_id: archId,
          role: "input",
          tag: tag.toLowerCase(),
          text: val || null,
          bounds: { x: rect.left - crop.x, y: rect.top - crop.y, width: rect.width, height: rect.height },
          style: boxStyle,
        });
      } else if (boxStyle.bg_color || boxStyle.border_color) {
        vectorCount += 1;
        vectorNodes.push({
          id: archId,
          dom_id: archId,
          role: mapRole(el, cs),
          tag: tag.toLowerCase(),
          href: tag === "A" ? (el.href || null) : null,
          bounds: { x: rect.left - crop.x, y: rect.top - crop.y, width: rect.width, height: rect.height },
          style: boxStyle,
        });
      }
    }

    if (tag === "SVG" || tag === "svg") {
      const style = serializeStyle(cs, parentCs, el);
      const clone = el.cloneNode(true);
      clone.setAttribute("data-archura-id", archId);
      clone.setAttribute("style", style);
      const col = cs.color || "#000000";
      return clone.outerHTML.replace(/currentColor/gi, col);
    }

    if (tag === "CANVAS" || tag === "VIDEO") {
      const style = serializeStyle(cs, parentCs, el);
      const uri = elementToDataUri(el);
      if (uri) {
        return '<img data-archura-id="' + archId + '" src="' + uri + '" style="' + escapeAttr(style) + '"/>';
      }
      return '<div data-archura-id="' + archId + '" style="' + escapeAttr(style) + '"></div>';
    }

    if (tag === "IMG") {
      const style = serializeStyle(cs, parentCs, el);
      const uri = elementToDataUri(el) || el.currentSrc || el.src || "";
      const alt = escapeAttr(el.getAttribute("alt") || "");
      return '<img data-archura-id="' + archId + '" alt="' + alt + '" src="' + escapeAttr(uri) + '" style="' + escapeAttr(style) + '"/>';
    }

    // Never emit nested <body> — serialize document.body as <div class="archura-body">!
    const lowerTag = tag === "BODY" ? "div" : tag.toLowerCase();
    let style = serializeStyle(cs, parentCs, el);
    if (inFixedHoist) {
      style += "position:static;margin:0;width:100%;height:100%;";
    }
    let attrs = ' data-archura-id="' + archId + '"' + (style ? ' style="' + escapeAttr(style) + '"' : "");
    if (tag === "A" && el.href) attrs += ' href="' + escapeAttr(el.href) + '"';
    if (tag === "INPUT") {
      attrs += ' type="' + escapeAttr(el.type || "text") + '"';
      if (el.type === "checkbox" || el.type === "radio") {
        if (el.checked) attrs += " checked";
      } else {
        attrs += ' value="' + escapeAttr(el.value || "") + '"';
        if (el.placeholder) attrs += ' placeholder="' + escapeAttr(el.placeholder) + '"';
      }
      return "<input" + attrs + "/>";
    }
    if (tag === "BR") return "<br/>";
    if (tag === "HR") return "<hr" + attrs + "/>";

    if (tag === "SLOT" && typeof el.assignedNodes === "function") {
      const assigned = el.assignedNodes({ flatten: true });
      let slotInner = "";
      const list = assigned.length > 0 ? assigned : Array.from(el.childNodes);
      for (const ch of list) {
        slotInner += walkHtmlAndVector(ch, parentCs, isHidden, false);
      }
      return slotInner;
    }

    let inner = serializePseudo(el, cs, "::before");
    if (tag === "TEXTAREA") {
      inner += escapeHtml(el.value || "");
    } else if (el.shadowRoot) {
      for (const ch of el.shadowRoot.childNodes) {
        inner += walkHtmlAndVector(ch, cs, isHidden, false);
      }
    } else if (tag === "IFRAME") {
      try {
        if (el.contentDocument && el.contentDocument.body) {
          inner += walkHtmlAndVector(el.contentDocument.body, cs, isHidden, false);
        }
      } catch (_) {}
    } else {
      for (const ch of el.childNodes) {
        inner += walkHtmlAndVector(ch, cs, isHidden, false);
      }
    }
    inner += serializePseudo(el, cs, "::after");

    return "<" + lowerTag + attrs + ">" + inner + "</" + lowerTag + ">";
  }

  // Collect EVERY accessible @font-face rule (uncapped!) AND record ALL cross-origin stylesheet URLs
  let fontFaceCss = "";
  try {
    for (const sheet of document.styleSheets) {
      try {
        const rules = sheet.cssRules;
        if (!rules) continue;
        const baseHref = sheet.href || location.href;
        for (const rule of rules) {
          if (rule.type === CSSRule.FONT_FACE_RULE) {
            // Resolve relative font URLs against stylesheet href so background.js can inline them as data URIs
            const resolved = rule.cssText.replace(/url\((["']?)([^)"']+)\1\)/gi, (_m, q, rel) => {
              if (rel.startsWith("data:") || /^https?:\/\//i.test(rel)) return `url(${q}${rel}${q})`;
              try {
                return `url("${new URL(rel, baseHref).href}")`;
              } catch (_) {
                return `url(${q}${rel}${q})`;
              }
            });
            fontFaceCss += resolved + "\n";
          }
        }
      } catch (_) {
        if (sheet.href && /^https?:\/\//i.test(sheet.href)) {
          pendingStylesheetUrls.add(sheet.href);
        }
      }
    }
  } catch (_) {}

  function inferFontMime(url, headerMime) {
    const h = (headerMime || "").split(";")[0].trim().toLowerCase();
    if (h && h !== "application/octet-stream" && h !== "binary/octet-stream" && h !== "text/plain") {
      return h;
    }
    const clean = url.split(/[?#]/)[0].toLowerCase();
    if (clean.endsWith(".woff2")) return "font/woff2";
    if (clean.endsWith(".woff")) return "font/woff";
    if (clean.endsWith(".otf")) return "font/otf";
    if (clean.endsWith(".ttf")) return "font/ttf";
    return "font/woff2";
  }

  async function inlineFontUrlsInPage(cssText) {
    const urls = new Set();
    const re = /url\((["']?)(https?:\/\/[^)"']+)\1\)/gi;
    let m;
    while ((m = re.exec(cssText)) !== null) {
      urls.add(m[2]);
    }
    if (urls.size === 0) return cssText;

    let out = cssText;
    const fetched = await Promise.all(
      Array.from(urls).map(async (u) => {
        try {
          const ctrl = new AbortController();
          const timer = setTimeout(() => ctrl.abort(), 5000);
          try {
            const resp = await fetch(u, { credentials: "include", signal: ctrl.signal });
            if (!resp.ok) return [u, null];
            const blob = await resp.blob();
            if (blob.size === 0 || blob.size > 15_000_000) return [u, null];
            const buf = await blob.arrayBuffer();
            const bytes = new Uint8Array(buf);
            let bin = "";
            for (let i = 0; i < bytes.length; i += 0x8000) {
              bin += String.fromCharCode.apply(null, bytes.subarray(i, i + 0x8000));
            }
            const mime = inferFontMime(u, blob.type);
            return [u, `data:${mime};base64,${btoa(bin)}`];
          } finally {
            clearTimeout(timer);
          }
        } catch (_) {
          // Cross-origin blocked in page context — background.js or Rust exporter will inline it
          return [u, null];
        }
      })
    );
    for (const [u, dataUri] of fetched) {
      if (dataUri) {
        out = out.split(u).join(dataUri);
      }
    }
    return out;
  }

  // Inline every accessible same-origin / CORS-allowed @font-face binary right here (hits browser cache!)
  if (fontFaceCss.trim()) {
    fontFaceCss = await inlineFontUrlsInPage(fontFaceCss);
  }

  const htmlCs = getComputedStyle(document.documentElement);
  const bodyCs = document.body ? getComputedStyle(document.body) : htmlCs;
  const pageBg = !isTransparent(bodyCs.backgroundColor)
    ? bodyCs.backgroundColor
    : (!isTransparent(htmlCs.backgroundColor) ? htmlCs.backgroundColor : "#ffffff");

  const bodyHtml = document.body ? walkHtmlAndVector(document.body, null, false, false) : "";
  const sx = window.scrollX || 0;
  const sy = window.scrollY || 0;
  const fixedHtmlBlock = fixedLayerChunks.length > 0
    ? '<div class="archura-fixed">' + fixedLayerChunks.join("") + "</div>"
    : "";

  const domHtml =
    '<!DOCTYPE html>\n<html lang="en">\n<head>\n<meta charset="utf-8"/>\n' +
    '<meta name="viewport" content="width=device-width, initial-scale=1"/>\n' +
    '<title>' + escapeHtml(document.title || "Archura Capture") + '</title>\n' +
    '<style>\n' +
    '/*__ARCHURA_EXTRA_FONTS__*/\n' +
    fontFaceCss +
    'html, body { margin: 0; padding: 0; background: ' + pageBg + '; overflow: hidden; }\n' +
    '.archura-clip { position: relative; width: ' + crop.width.toFixed(1) + 'px; height: ' + crop.height.toFixed(1) + 'px; overflow: hidden; background: ' + pageBg + '; }\n' +
    '.archura-page { position: absolute; left: ' + (-sx - crop.x).toFixed(1) + 'px; top: ' + (-sy - crop.y).toFixed(1) + 'px; width: ' + vw + 'px; }\n' +
    '.archura-fixed { position: absolute; inset: 0; pointer-events: none; }\n' +
    '</style>\n</head>\n<body>\n' +
    '<div class="archura-clip"><div class="archura-page">' + bodyHtml + '</div>' + fixedHtmlBlock + '</div>\n' +
    '</body>\n</html>\n';

  return {
    url: location.href,
    title: document.title || "",
    viewport: {
      width: crop.width,
      height: crop.height,
      inner_width: vw,
      inner_height: vh,
      outer_width: window.outerWidth || vw,
      outer_height: window.outerHeight || vh,
      dpr: dpr,
    },
    page_bg: pageBg,
    dom_html: domHtml,
    font_face_css: fontFaceCss,
    vector_nodes: vectorNodes,
    assets: assets,
    pending_image_urls: Array.from(pendingImageUrls),
    pending_stylesheet_urls: Array.from(pendingStylesheetUrls),
  };
})(typeof __ARCHURA_CROP__ !== "undefined" ? __ARCHURA_CROP__ : null);
