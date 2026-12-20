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
  const MAX_PENDING_URLS = 2000;

  const vw = Math.max(1, Math.round(window.innerWidth));
  const vh = Math.max(1, Math.round(window.innerHeight));
  const dpr = window.devicePixelRatio || 1;

  let crop = { x: 0, y: 0, width: vw, height: vh };
  let chromePadLeft = 0;
  let chromePadTop = 0;
  let totalWidth = vw;
  let totalHeight = vh;
  let contentWidth = vw;
  let contentHeight = vh;
  // When `window_relative` is true (capturing a window/region in physical window pixels), keep
  // the outer canvas in native window pixels (`cropArg.width x cropArg.height`) and scale ONLY
  // the webpage DOM by `pageScale = dpr`! That way per-tab browser zoom (e.g. 125% / 150%)
  // renders the zoomed webpage at exact size without shrinking the browser chrome or canvas!
  let pageScale = 1;
  if (cropArg && cropArg.width > 1 && cropArg.height > 1) {
    if (cropArg.window_relative) {
      const winW = cropArg.window_width || (vw * dpr);
      const winH = cropArg.window_height || (vh * dpr);
      const leftChromePx = typeof cropArg.viewport_left === "number"
        ? Math.max(0, cropArg.viewport_left)
        : Math.max(0, winW - vw * dpr);
      const topChromePx = typeof cropArg.viewport_top === "number"
        ? Math.max(0, cropArg.viewport_top)
        : Math.max(0, winH - vh * dpr);
      const rawLeft = (cropArg.x - leftChromePx) / dpr;
      const rawTop = (cropArg.y - topChromePx) / dpr;
      const rawRight = (cropArg.x + cropArg.width - leftChromePx) / dpr;
      const rawBottom = (cropArg.y + cropArg.height - topChromePx) / dpr;
      // If drag box lies entirely inside browser chrome (vertical tabs / address bar), fall through to pixels/AT-SPI
      if (rawRight <= 1 || rawBottom <= 1) {
        return {
          outside_viewport: true,
          dom_html: "",
          viewport: {
            width: Math.max(1, cropArg.width),
            height: Math.max(1, cropArg.height),
            dpr: dpr,
          },
        };
      }
      pageScale = dpr;
      chromePadLeft = Math.max(0, leftChromePx - cropArg.x);
      chromePadTop = Math.max(0, topChromePx - cropArg.y);
      const cx = Math.max(0, Math.min(vw - 1, rawLeft));
      const cy = Math.max(0, Math.min(vh - 1, rawTop));
      const cx2 = Math.max(cx + 1, Math.min(vw, rawRight));
      const cy2 = Math.max(cy + 1, Math.min(vh, rawBottom));
      totalWidth = Math.max(1, cropArg.width);
      totalHeight = Math.max(1, cropArg.height);
      crop = {
        x: cx,
        y: cy,
        width: cx2 - cx,
        height: cy2 - cy,
      };
      contentWidth = crop.width * pageScale;
      contentHeight = crop.height * pageScale;
    } else {
      const cx = Math.max(0, Math.min(vw - 1, cropArg.x));
      const cy = Math.max(0, Math.min(vh - 1, cropArg.y));
      const cw = Math.max(1, Math.min(vw - cx, cropArg.width));
      const ch = Math.max(1, Math.min(vh - cy, cropArg.height));
      totalWidth = cw;
      totalHeight = ch;
      contentWidth = cw;
      contentHeight = ch;
      crop = { x: cx, y: cy, width: cw, height: ch };
    }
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
    "box-shadow", "text-shadow", "outline", "outline-offset",
    "transform", "transform-origin", "translate", "scale", "rotate",
    "filter", "backdrop-filter", "clip-path", "mix-blend-mode",
    "mask-image", "mask-size", "mask-position", "mask-repeat", "mask-clip", "mask-origin", "mask-composite",
    "-webkit-mask-image", "-webkit-mask-size", "-webkit-mask-position", "-webkit-mask-repeat", "-webkit-mask-clip", "-webkit-mask-origin", "-webkit-mask-composite",
    "text-decoration-line", "text-decoration-color", "text-overflow",
    "vertical-align", "object-fit", "object-position", "fill", "stroke", "stroke-width"
  ];

  const FLEX_PROPS = [
    "flex-direction", "flex-wrap", "justify-content", "align-items", "align-content",
    "row-gap", "column-gap"
  ];
  const FLEX_ITEM_PROPS = ["flex-grow", "flex-shrink", "flex-basis", "align-self", "order"];
  const GRID_PROPS = ["grid-template-columns", "grid-template-rows", "row-gap", "column-gap", "align-items", "justify-items", "align-content", "justify-content"];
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
    "translate": "none", "scale": "none", "rotate": "none",
    "filter": "none", "backdrop-filter": "none", "clip-path": "none",
    "mix-blend-mode": "normal", "text-decoration-line": "none", "text-overflow": "clip",
    "mask-image": "none", "-webkit-mask-image": "none",
    "mask-size": "auto", "-webkit-mask-size": "auto",
    "mask-position": "0% 0%", "-webkit-mask-position": "0% 0%",
    "mask-repeat": "repeat", "-webkit-mask-repeat": "repeat",
    "mask-clip": "border-box", "-webkit-mask-clip": "border-box",
    "mask-origin": "border-box", "-webkit-mask-origin": "border-box",
    "mask-composite": "add", "-webkit-mask-composite": "source-over",
    "vertical-align": "baseline", "object-fit": "fill", "object-position": "50% 50%",
    "flex-direction": "row", "flex-wrap": "nowrap", "justify-content": "normal",
    "align-items": "normal", "align-content": "normal", "row-gap": "normal", "column-gap": "normal",
    "flex-grow": "0", "flex-shrink": "1", "flex-basis": "auto", "align-self": "auto", "order": "0",
    "grid-template-columns": "none", "grid-template-rows": "none",
    "grid-column": "auto", "grid-row": "auto", "justify-items": "normal", "justify-self": "auto",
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
  const shadowFontCssSet = new Set();
  const placeholderCssRules = [];
  const fixedLayerChunks = [];

  const visitedSheets = new WeakSet();
  function collectFontFacesFromSheet(sheet, fallbackBase) {
    if (!sheet || visitedSheets.has(sheet)) return;
    visitedSheets.add(sheet);
    try {
      const rules = sheet.cssRules;
      if (!rules) return;
      const baseHref = sheet.href || fallbackBase || location.href;
      for (const rule of rules) {
        if (rule.type === CSSRule.FONT_FACE_RULE) {
          const resolved = rule.cssText.replace(/url\((["']?)([^)"']+)\1\)/gi, (_m, q, rel) => {
            if (rel.startsWith("data:") || /^https?:\/\//i.test(rel)) return `url(${q}${rel}${q})`;
            try {
              return `url("${new URL(rel, baseHref).href}")`;
            } catch (_) {
              return `url(${q}${rel}${q})`;
            }
          });
          shadowFontCssSet.add(resolved);
        } else if (rule.type === CSSRule.IMPORT_RULE && rule.styleSheet) {
          collectFontFacesFromSheet(rule.styleSheet, baseHref);
        } else if (rule.cssRules && rule.cssRules.length > 0) {
          // Recurse into @media, @supports, @layer, @container, @scope rules
          collectFontFacesFromSheet({ cssRules: rule.cssRules, href: baseHref }, baseHref);
        }
      }
    } catch (_) {
      if (sheet.href && /^https?:\/\//i.test(sheet.href)) {
        pendingStylesheetUrls.add(sheet.href);
      }
    }
  }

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
    const op = parseFloat(cs.opacity);
    if ((Number.isFinite(op) && op <= 0.001) || cs.visibility === "hidden" || cs.display === "none") return true;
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
        if (!el.complete || el.naturalWidth === 0) {
          if (/^https?:\/\//i.test(key) && pendingImageUrls.size < MAX_PENDING_URLS) {
            pendingImageUrls.add(key);
          }
          return null;
        }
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
    const hasMaskImg =
      (cs.getPropertyValue("mask-image") && cs.getPropertyValue("mask-image") !== "none") ||
      (cs.getPropertyValue("-webkit-mask-image") && cs.getPropertyValue("-webkit-mask-image") !== "none");
    const hasTransform = cs.transform && cs.transform !== "none";
    const disp = cs.display || "";
    const parentDisp = parentCs ? (parentCs.display || "") : "";
    const isSvg = el.namespaceURI === "http://www.w3.org/2000/svg";
    // Avoid false `text-overflow: ellipsis` (e.g. X's `Messa...` / `Follo...`) AND false line wraps
    // (e.g. `Joined May / 2023`, `1,072 / Following`, `Not followed by anyone you're / following`
    // at 125%/133% zoom) caused by freezing a tight fractional `getComputedStyle(el).width` onto
    // a single-line transparent text element whose live layout wasn't wrapped or truncated!
    const hasNoBoxPaint =
      isTransparent(cs.backgroundColor) &&
      !hasBgImg &&
      (cs.borderTopStyle === "none" || cs.borderTopWidth === "0px") &&
      (cs.borderRightStyle === "none" || cs.borderRightWidth === "0px") &&
      (cs.borderBottomStyle === "none" || cs.borderBottomWidth === "0px") &&
      (cs.borderLeftStyle === "none" || cs.borderLeftWidth === "0px");
    const isNotClipped = el.scrollWidth <= el.clientWidth + 1;
    const isSimpleTextLeaf =
      !isSvg &&
      el.children.length === 0 &&
      !!(el.textContent || "").trim() &&
      cs.whiteSpace === "nowrap" &&
      isNotClipped;
    const suppressFakeEllipsis =
      isSimpleTextLeaf &&
      (cs.textOverflow === "ellipsis" || cs.overflowX === "clip" || cs.overflowX === "hidden");
    const isLeftAligned = cs.textAlign === "left" || cs.textAlign === "start";
    let suppressTightTextWidth = suppressFakeEllipsis && hasNoBoxPaint && isLeftAligned;
    let padTightTextWidth = suppressFakeEllipsis && (!hasNoBoxPaint || !isLeftAligned);
    if (
      !suppressTightTextWidth &&
      !padTightTextWidth &&
      !isSvg &&
      isNotClipped &&
      !["IMG", "CANVAS", "VIDEO", "INPUT", "TEXTAREA", "SELECT", "HR"].includes(el.tagName) &&
      !!(el.textContent || "").trim()
    ) {
      const fSize = parseFloat(cs.fontSize) || 14;
      const lineH = parseFloat(cs.lineHeight) || fSize * 1.35;
      const rHeight = el.getBoundingClientRect().height;
      const hasFlexOrGridChild =
        disp.includes("flex") || disp.includes("grid");
      // Only relax tight auto-sized single-line text boxes (leaf text or simple inline wrapper
      // like `<a><div><span>1,072</span> <span>Following</span></div></a>`), never full-width layout bars!
      const isSimpleInlineWrapper =
        !hasFlexOrGridChild &&
        el.childElementCount <= 4 &&
        rHeight > 0 &&
        rHeight <= lineH * 1.55 &&
        !el.querySelector("br, ul, ol, table, svg, img, :scope > div > div");
      if (isSimpleInlineWrapper) {
        const parentW = el.parentElement ? el.parentElement.getBoundingClientRect().width : 0;
        const myW = el.getBoundingClientRect().width;
        if (parentW <= 0 || myW < parentW - 2) {
          if (hasNoBoxPaint && isLeftAligned) {
            suppressTightTextWidth = true;
          } else {
            padTightTextWidth = true;
          }
        }
      }
    }

    // Only emit inherited properties when they differ from parent!
    for (let i = 0; i < INHERITED_PROPS.length; i++) {
      const p = INHERITED_PROPS[i];
      const v = cs.getPropertyValue(p);
      if (!v) continue;
      if (parentCs && parentCs.getPropertyValue(p) === v) continue;
      if (!parentCs && (v === "normal" || v === "visible" || v === "none")) continue;
      out += p + ":" + v + ";";
    }

    // Emit box properties (skip defaults and irrelevant background/mask/svg/transform subprops)
    for (let i = 0; i < BOX_PROPS.length; i++) {
      const p = BOX_PROPS[i];
      if (suppressTightTextWidth && p === "width") continue;
      if (suppressFakeEllipsis && (p === "overflow-x" || p === "text-overflow")) continue;
      if (!hasBgImg && (p === "background-size" || p === "background-position" || p === "background-repeat" || p === "background-clip")) continue;
      if (!hasMaskImg && (p.includes("mask-size") || p.includes("mask-position") || p.includes("mask-repeat") || p.includes("mask-clip") || p.includes("mask-origin") || p.includes("mask-composite"))) continue;
      if (!hasTransform && p === "transform-origin") continue;
      if (!isSvg && (p === "fill" || p === "stroke" || p === "stroke-width")) continue;
      let v = cs.getPropertyValue(p);
      if (!v || SKIP_DEFAULTS[p] === v) continue;
      if (padTightTextWidth && p === "width" && v.endsWith("px")) {
        const nw = parseFloat(v);
        if (Number.isFinite(nw) && nw > 0 && Math.abs(nw - Math.round(nw)) > 0.01) {
          v = Math.ceil(nw + 0.5) + "px";
        }
      }
      // Never emit raw `position:fixed` inside `.archura-page` or nested hoisted blocks so off-crop
      // or nested fixed elements cannot escape `.archura-clip` and pin themselves to `(0, 0)`!
      if (p === "position" && v === "fixed") v = "absolute";
      if (p === "text-decoration-color" && cs.textDecorationLine === "none") continue;
      if ((p === "background-image" || p === "mask-image" || p === "-webkit-mask-image") && v.includes("url(")) {
        const urlRe = /url\(["']?(https?:\/\/[^"')]+)["']?\)/gi;
        let um;
        while ((um = urlRe.exec(v)) !== null) {
          if (pendingImageUrls.size < MAX_PENDING_URLS) pendingImageUrls.add(um[1]);
        }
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

  function serializePseudo(el, parentCs, which, elRect, clipBox, roundedClip, stackKey) {
    const cs = getComputedStyle(el, which);
    const content = cs.content;
    if (!content || content === "none" || content === "normal") return "";
    if (cs.display === "none" || cs.visibility === "hidden" || parseFloat(cs.opacity) <= 0.01) return "";
    let text = content;
    if ((text.startsWith('"') && text.endsWith('"')) || (text.startsWith("'") && text.endsWith("'"))) {
      text = text.slice(1, -1);
    } else if (text.startsWith("url(")) {
      return "";
    }
    const pStyle = extractBoxStyle(cs);
    const hasVisualBox = !!(
      pStyle.bg_color ||
      pStyle.bg_gradient ||
      pStyle.stroke_gradient ||
      pStyle.border_color ||
      pStyle.border_sides ||
      (cs.boxShadow && cs.boxShadow !== "none")
    );

    if (!text) {
      // Empty-content decorative/divider/rim pseudo-element (e.g. YouTube's 1x24px vertical divider `|`
      // between Like and Dislike, or glassmorphic gradient-border rim highlight!): emit into BOTH vectorNodes AND dom_html!
      if (!hasVisualBox) return "";
      const pw = parseFloat(cs.width) || 0;
      const ph = parseFloat(cs.height) || 0;
      if (pw < 0.4 || ph < 0.4) return "";
      if (elRect && vectorCount < MAX_VECTOR_NODES && (pStyle.bg_color || pStyle.bg_gradient || pStyle.stroke_gradient || pStyle.border_color || pStyle.border_sides)) {
        let px = elRect.left;
        let py = elRect.top;
        // For hollow gradient-border rims (`mask-composite: exclude` with `padding: 0.5px` + `inset: 0`),
        // `cs.width` is the content-box width (excluding left+right padding), so use the full border-box
        // size (`pw + padL + padR`, `ph + padT + padB`) matching `elRect`!
        let bwBox = pw;
        let bhBox = ph;
        if (cs.boxSizing === "content-box") {
          bwBox = pw +
            (parseFloat(cs.paddingLeft) || 0) + (parseFloat(cs.paddingRight) || 0) +
            (parseFloat(cs.borderLeftWidth) || 0) + (parseFloat(cs.borderRightWidth) || 0);
          bhBox = ph +
            (parseFloat(cs.paddingTop) || 0) + (parseFloat(cs.paddingBottom) || 0) +
            (parseFloat(cs.borderTopWidth) || 0) + (parseFloat(cs.borderBottomWidth) || 0);
        }
        if (cs.position === "absolute" || cs.position === "fixed") {
          const lVal = parseFloat(cs.left);
          const rVal = parseFloat(cs.right);
          const tVal = parseFloat(cs.top);
          const bVal = parseFloat(cs.bottom);
          if (cs.left !== "auto" && Number.isFinite(lVal)) px = elRect.left + lVal;
          else if (cs.right !== "auto" && Number.isFinite(rVal)) px = elRect.right - rVal - bwBox;
          if (cs.top !== "auto" && Number.isFinite(tVal)) py = elRect.top + tVal;
          else if (cs.bottom !== "auto" && Number.isFinite(bVal)) py = elRect.bottom - bVal - bhBox;
          // Apply simple 2D translate from computed matrix(a, b, c, d, tx, ty)
          const tm = (cs.transform || "").match(/matrix\([^,]+,[^,]+,[^,]+,[^,]+,\s*([0-9.-]+),\s*([0-9.-]+)\)/);
          if (tm) {
            px += parseFloat(tm[1]) || 0;
            py += parseFloat(tm[2]) || 0;
          }
          // Apply CSS individual `translate` property (e.g. `10px -5px` or `50% -50%`)
          if (cs.translate && cs.translate !== "none") {
            const trParts = cs.translate.trim().split(/\s+/);
            const parseTrans = (tok, dim) => {
              if (!tok) return 0;
              const val = parseFloat(tok);
              if (!Number.isFinite(val)) return 0;
              return tok.endsWith("%") ? (val / 100) * dim : val;
            };
            px += parseTrans(trParts[0], bwBox);
            py += parseTrans(trParts[1], bhBox);
          }
        }
        const pr = { left: px, top: py, right: px + bwBox, bottom: py + bhBox, width: bwBox, height: bhBox };
        const cb = intersectBox(pr, clipBox);
        if (cb.width >= 0.4 && cb.height >= 0.4) {
          vectorCount += 1;
          const vnode = {
            id: nextId(),
            dom_id: el.__archuraId || null,
            role: "separator",
            tag: "span",
            bounds: { x: cb.left - crop.x + chromePadLeft, y: cb.top - crop.y + chromePadTop, width: cb.width, height: cb.height },
            style: pStyle,
            _sk: [...stackKey, [0, cs.position !== "static" ? 1 : 0, ++paintOrder]],
          };
          attachRoundedClip(vnode, roundedClip);
          vectorNodes.push(vnode);
        }
      }
      const style = serializeStyle(cs, parentCs, el);
      return '<span style="' + escapeAttr(style) + '"></span>';
    }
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
    const op = parseFloat(cs.opacity);
    return {
      fg_color: !isTransparent(cs.color) ? cs.color : null,
      font_family: cs.fontFamily || null,
      font_size: parseFloat(cs.fontSize) || 14.0,
      font_weight: Number.isFinite(fw) ? fw : 400,
      font_stretch: cs.fontStretch && cs.fontStretch !== "100%" && cs.fontStretch !== "normal" ? cs.fontStretch : null,
      font_variation_settings: cs.fontVariationSettings && cs.fontVariationSettings !== "normal" ? cs.fontVariationSettings : null,
      italic: cs.fontStyle === "italic" || cs.fontStyle === "oblique",
      underline: (cs.textDecorationLine || "").includes("underline"),
      opacity: Number.isFinite(op) ? op : 1.0,
      text_align: parseAlign(cs.textAlign),
    };
  }

  function extractBoxStyle(cs) {
    const sides = {};
    let activeCount = 0;
    let firstCol = null;
    let firstW = 0;
    let allSame = true;
    for (const side of ["Top", "Right", "Bottom", "Left"]) {
      const st = cs["border" + side + "Style"];
      const w = parseFloat(cs["border" + side + "Width"]) || 0;
      const col = cs["border" + side + "Color"];
      if (st && st !== "none" && w > 0.1 && !isTransparent(col)) {
        sides[side.toLowerCase()] = { width: w, color: col };
        activeCount += 1;
        if (firstCol === null) {
          firstCol = col;
          firstW = w;
        } else if (col !== firstCol || Math.abs(w - firstW) > 0.15) {
          allSame = false;
        }
      }
    }
    const uniformBorder = activeCount === 4 && allSame;
    const tl = parseFloat(cs.borderTopLeftRadius) || 0;
    const tr = parseFloat(cs.borderTopRightRadius) || 0;
    const br = parseFloat(cs.borderBottomRightRadius) || 0;
    const bl = parseFloat(cs.borderBottomLeftRadius) || 0;
    const radiiDiff = Math.abs(tl - tr) > 0.2 || Math.abs(tl - br) > 0.2 || Math.abs(tl - bl) > 0.2;
    const bgImg = cs.backgroundImage || "";
    const rawGradient = (bgImg.includes("linear-gradient(") || bgImg.includes("radial-gradient(")) ? bgImg : null;
    // Detect CSS hollow gradient-border trick (`mask-composite: exclude` / `-webkit-mask-composite: xor`
    // with `padding > 0` and `background-image: linear-gradient(...)`, e.g. YouTube's `<yt-light-shape>::before`
    // 1px glassmorphic rim highlight!): convert to a hollow gradient stroke instead of filling the interior!
    const mc = (cs.getPropertyValue("mask-composite") || "") + " " + (cs.getPropertyValue("-webkit-mask-composite") || "");
    const maxPad = Math.max(
      parseFloat(cs.paddingTop) || 0,
      parseFloat(cs.paddingRight) || 0,
      parseFloat(cs.paddingBottom) || 0,
      parseFloat(cs.paddingLeft) || 0
    );
    const isGradientBorderMask = !!rawGradient && maxPad > 0.1 && (mc.includes("exclude") || mc.includes("xor"));
    const blurMatch = (cs.filter || "").match(/blur\(([0-9.]+)px\)/i);
    const blurPx = blurMatch ? (parseFloat(blurMatch[1]) || 0) : 0;
    return Object.assign(extractTextStyle(cs), {
      bg_color: !isTransparent(cs.backgroundColor) ? cs.backgroundColor : null,
      bg_gradient: isGradientBorderMask ? null : rawGradient,
      stroke_gradient: isGradientBorderMask ? rawGradient : null,
      stroke_gradient_width: isGradientBorderMask ? Math.max(maxPad, 1.0) : 0,
      blur_px: blurPx > 0.1 ? blurPx : 0,
      border_color: uniformBorder ? firstCol : null,
      border_width: uniformBorder ? firstW : 0,
      border_sides: (!uniformBorder && activeCount > 0) ? sides : null,
      border_radius: tl,
      border_radii: radiiDiff ? [tl, tr, br, bl] : null,
    });
  }

  function attachRoundedClip(vnode, roundedClip) {
    if (!roundedClip) return;
    vnode.clip_bounds = {
      x: roundedClip.left - crop.x + chromePadLeft,
      y: roundedClip.top - crop.y + chromePadTop,
      width: Math.max(0.5, roundedClip.right - roundedClip.left),
      height: Math.max(0.5, roundedClip.bottom - roundedClip.top),
    };
    vnode.clip_radii = roundedClip.radii;
  }

  function inlineSvgUses(svgEl, clone) {
    const doc = svgEl.ownerDocument || document;
    const rootNode = typeof svgEl.getRootNode === "function" ? svgEl.getRootNode() : null;
    const findById = (id) => {
      if (rootNode && typeof rootNode.getElementById === "function") {
        const hit = rootNode.getElementById(id);
        if (hit) return hit;
      }
      const docHit = doc.getElementById(id);
      if (docHit) return docHit;
      const escaped = id.replace(/\\/g, "\\\\").replace(/"/g, '\\"');
      return (rootNode && rootNode.querySelector ? rootNode.querySelector('[id="' + escaped + '"]') : null) ||
        doc.querySelector('[id="' + escaped + '"]');
    };
    const expandedIds = new Set();
    for (let depth = 0; depth < 6; depth++) {
      const uses = Array.from(clone.querySelectorAll("use"));
      if (uses.length === 0) break;
      let replacedAny = false;
      for (const u of uses) {
        const href = u.getAttribute("href") || u.getAttribute("xlink:href") || "";
        if (!href.startsWith("#")) continue;
        const targetId = href.slice(1);
        if (!targetId || expandedIds.has(targetId + "@" + depth)) continue;
        const target = findById(targetId);
        if (!target) continue;
        expandedIds.add(targetId + "@" + depth);
        const g = doc.createElementNS("http://www.w3.org/2000/svg", "g");
        for (const attr of ["fill", "stroke", "stroke-width", "opacity", "transform", "color", "class"]) {
          const val = u.getAttribute(attr);
          if (val) g.setAttribute(attr, val);
        }
        const ux = parseFloat(u.getAttribute("x")) || 0;
        const uy = parseFloat(u.getAttribute("y")) || 0;
        if ((ux || uy) && !g.getAttribute("transform")) {
          g.setAttribute("transform", `translate(${ux},${uy})`);
        }
        const tTag = (target.tagName || "").toLowerCase();
        if (tTag === "symbol") {
          if (!clone.getAttribute("viewBox") && target.getAttribute("viewBox")) {
            clone.setAttribute("viewBox", target.getAttribute("viewBox"));
          }
          for (const ch of target.childNodes) {
            g.appendChild(ch.cloneNode(true));
          }
        } else {
          g.appendChild(target.cloneNode(true));
        }
        // Copy fill/stroke if missing on <use> target so sprite icons (e.g. X's History/Bookmark) inherit color
        if (!g.getAttribute("fill") && target.getAttribute("fill")) {
          g.setAttribute("fill", target.getAttribute("fill"));
        }
        if (u.parentNode) {
          u.parentNode.replaceChild(g, u);
          replacedAny = true;
        }
      }
      if (!replacedAny) break;
    }
  }

  function decodeDataSvgUrl(bgImage) {
    if (!bgImage || !bgImage.includes("data:image/svg+xml")) return null;
    // Match quoted URLs first so `)` inside `rgb(29, 155, 240)` never truncates the SVG data URI!
    const m = bgImage.match(/url\(\s*"(data:image\/svg\+xml[^"]+)"\s*\)|url\(\s*'(data:image\/svg\+xml[^']+)'\s*\)|url\(\s*(data:image\/svg\+xml[^\s)]+)\s*\)/i);
    if (!m) return null;
    const uri = m[1] || m[2] || m[3];
    const comma = uri.indexOf(",");
    if (comma < 0) return null;
    const meta = uri.slice(0, comma).toLowerCase();
    const payload = uri.slice(comma + 1);
    try {
      const xml = meta.includes(";base64") ? atob(payload) : decodeURIComponent(payload);
      if (xml.includes("<svg") && xml.includes("</svg>")) return xml.trim();
    } catch (_) {}
    return null;
  }

  const SVG_DEF_TAGS = new Set([
    "defs", "clippath", "lineargradient", "radialgradient",
    "pattern", "stop", "filter", "mask", "symbol", "marker",
  ]);
  function isInsideSvgDef(el, svgRoot) {
    let cur = el;
    while (cur && cur !== svgRoot) {
      if (SVG_DEF_TAGS.has((cur.tagName || "").toLowerCase())) return true;
      cur = cur.parentElement;
    }
    return false;
  }

  function resolveSvgCloneColors(svgEl, clone, cs) {
    // 1. Strip CSS-hidden inner SVG children (e.g. Control Panel for Twitter hides X logo paths
    //    via display:none / visibility:hidden / opacity:0 while swapping background-image!)
    //    and resolve CSS custom properties (`var(--...)`) on visible shapes.
    const origEls = svgEl.querySelectorAll("*");
    const cloneEls = clone.querySelectorAll("*");
    const count = Math.min(origEls.length, cloneEls.length);
    const toRemove = [];
    for (let i = 0; i < count; i++) {
      const oe = origEls[i];
      const ce = cloneEls[i];
      if (isInsideSvgDef(oe, svgEl)) {
        continue;
      }
      const ocs = getComputedStyle(oe);
      if (ocs.display === "none" || ocs.visibility === "hidden" || parseFloat(ocs.opacity) <= 0.01) {
        toRemove.push(ce);
        continue;
      }
      // If a parent `<g>` or shape has explicit computed opacity < 1, preserve it inline
      const fOp = parseFloat(ocs.opacity);
      if (Number.isFinite(fOp) && fOp < 0.999 && !ce.getAttribute("opacity")) {
        ce.setAttribute("opacity", String(fOp));
      }
      const fAttr = ce.getAttribute("fill");
      const sAttr = ce.getAttribute("stroke");
      const stAttr = ce.getAttribute("style");
      if (
        (fAttr && fAttr.includes("var(")) ||
        (sAttr && sAttr.includes("var(")) ||
        (stAttr && stAttr.includes("var("))
      ) {
        if (fAttr && fAttr.includes("var(") && ocs.fill) ce.setAttribute("fill", ocs.fill);
        if (sAttr && sAttr.includes("var(") && ocs.stroke) ce.setAttribute("stroke", ocs.stroke);
        if (stAttr && stAttr.includes("var(")) {
          let fixed = stAttr;
          if (ocs.fill) fixed = fixed.replace(/fill\s*:\s*var\([^)]+\)/gi, "fill:" + ocs.fill);
          if (ocs.stroke) fixed = fixed.replace(/stroke\s*:\s*var\([^)]+\)/gi, "stroke:" + ocs.stroke);
          ce.setAttribute("style", fixed);
        }
      }
    }
    for (const dead of toRemove) {
      if (dead.parentNode) dead.parentNode.removeChild(dead);
    }
    // 2. Inline any `<use href="#sprite-id">` referencing document-level SVG sprite sheets!
    inlineSvgUses(svgEl, clone);
    const col = cs.color || "#000000";
    const computedFill = cs.fill && cs.fill !== "none" ? cs.fill : col;
    if (!clone.getAttribute("fill") || clone.getAttribute("fill") === "currentColor" || clone.getAttribute("fill").includes("var(")) {
      clone.setAttribute("fill", computedFill);
    }
    return col;
  }

  function hasVisibleSvgShapes(svgNode) {
    return !!svgNode.querySelector("path, circle, ellipse, rect, polygon, polyline, line, text, image, use, foreignObject, foreignobject");
  }

  function queueSvgNestedAssets(clone) {
    // Queue external <image href="https://..."> inside inline SVGs
    for (const imgEl of clone.querySelectorAll("image")) {
      const href = imgEl.getAttribute("href") || imgEl.getAttribute("xlink:href");
      if (href && /^https?:\/\//i.test(href) && pendingImageUrls.size < MAX_PENDING_URLS) {
        pendingImageUrls.add(href);
      }
    }
    // Queue external <img src="https://..."> inside <svg><foreignObject> (used heavily by Discord!)
    for (const imgEl of clone.querySelectorAll("img")) {
      const src = imgEl.getAttribute("src") || imgEl.getAttribute("currentSrc");
      if (src && /^https?:\/\//i.test(src) && pendingImageUrls.size < MAX_PENDING_URLS) {
        pendingImageUrls.add(src);
      }
    }
    // Queue external url(https://...) inside inline style attributes (e.g. Discord folderPreviewGuildIcon)
    const urlRe = /url\(\s*["']?(https?:\/\/[^)"'\s]+)["']?\s*\)/gi;
    for (const styled of clone.querySelectorAll("[style]")) {
      const st = styled.getAttribute("style") || "";
      if (!st.includes("url(")) continue;
      let m;
      urlRe.lastIndex = 0;
      while ((m = urlRe.exec(st)) !== null) {
        if (pendingImageUrls.size < MAX_PENDING_URLS) pendingImageUrls.add(m[1]);
      }
    }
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
    const col = resolveSvgCloneColors(svgEl, clone, cs);
    // If an extension (e.g. Control Panel for Twitter) replaced the SVG icon via CSS
    // `background-image: url("data:image/svg+xml,...")` while hiding its original shapes,
    // use the decoded background SVG markup directly!
    const bgSvgXml = decodeDataSvgUrl(cs.backgroundImage);
    if (bgSvgXml && !hasVisibleSvgShapes(clone)) {
      return bgSvgXml;
    }
    queueSvgNestedAssets(clone);
    // Use XMLSerializer so nested <foreignObject> HTML void tags (<img>, <br>, <hr>, <input>)
    // are emitted as valid XML self-closing tags (<img .../>) instead of breaking SVG XML parsers!
    let xml;
    try {
      xml = new XMLSerializer().serializeToString(clone);
    } catch (_) {
      xml = clone.outerHTML;
    }
    xml = xml.replace(/currentColor/gi, col);
    return xml;
  }

  function intersectBox(a, b) {
    const x1 = Math.max(a.left, b.left);
    const y1 = Math.max(a.top, b.top);
    const x2 = Math.min(a.right, b.right);
    const y2 = Math.min(a.bottom, b.bottom);
    return { left: x1, top: y1, right: x2, bottom: y2, width: Math.max(0, x2 - x1), height: Math.max(0, y2 - y1) };
  }

  function isVisibleInClip(r, clipBox) {
    if (r.width <= 0.5 || r.height <= 0.5) return false;
    const inter = intersectBox(r, clipBox);
    return inter.width > 0.5 && inter.height > 0.5;
  }

  function applyTextTransform(str, transform) {
    if (!transform || transform === "none") return str;
    if (transform === "uppercase") return str.toUpperCase();
    if (transform === "lowercase") return str.toLowerCase();
    if (transform === "capitalize") {
      return str.replace(/(^|\s)(\S)/g, (_m, sp, ch) => sp + ch.toUpperCase());
    }
    return str;
  }

  // Splits a wrapped Text node into exact per-line visual runs clipped to active overflow ancestors!
  function emitPerLineTextNodes(textNode, parentEl, cs, clipBox, roundedClip, stackKey) {
    const raw = textNode.nodeValue || "";
    const firstNonWs = raw.search(/\S/);
    const lastNonWs = raw.search(/\S\s*$/);
    if (firstNonWs < 0 || lastNonWs < 0) return;
    const style = extractTextStyle(cs);
    const domId = parentEl.__archuraId || null;
    const tag = parentEl.tagName.toLowerCase();
    const tt = cs.textTransform || "none";

    // Measure ONLY the trimmed character range [firstNonWs, lastNonWs+1] so leading spaces in
    // adjacent inline spans (e.g. `<span>462</span><span> Comments</span>`) keep their exact gap!
    const fullRange = document.createRange();
    fullRange.setStart(textNode, firstNonWs);
    fullRange.setEnd(textNode, lastNonWs + 1);
    const rects = fullRange.getClientRects();
    if (rects.length === 0) return;

    if (rects.length === 1) {
      const r = rects[0];
      if (isVisibleInClip(r, clipBox)) {
        vectorCount += 1;
        const vnode = {
          id: nextId(),
          dom_id: domId,
          role: "text",
          tag,
          text: applyTextTransform(raw.replace(/\s+/g, " ").trim(), tt),
          bounds: { x: r.left - crop.x + chromePadLeft, y: r.top - crop.y + chromePadTop, width: r.width, height: r.height },
          style,
          _sk: stackKey,
        };
        attachRoundedClip(vnode, roundedClip);
        vectorNodes.push(vnode);
      }
      return;
    }

    const tokenRe = /\S+/g;
    let m;
    const lines = [];
    const wordRange = document.createRange();
    while ((m = tokenRe.exec(raw)) !== null) {
      wordRange.setStart(textNode, m.index);
      wordRange.setEnd(textNode, m.index + m[0].length);
      const wr = wordRange.getBoundingClientRect();
      if (!isVisibleInClip(wr, clipBox)) continue;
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
      const vnode = {
        id: nextId(),
        dom_id: domId,
        role: "text",
        tag,
        text: applyTextTransform(ln.words.join(" "), tt),
        bounds: {
          x: ln.left - crop.x + chromePadLeft,
          y: ln.top - crop.y + chromePadTop,
          width: Math.max(1, ln.right - ln.left),
          height: Math.max(1, ln.bottom - ln.top),
        },
        style: Object.assign({}, style),
        _sk: stackKey,
      };
      attachRoundedClip(vnode, roundedClip);
      vectorNodes.push(vnode);
    }
  }

  const vectorNodes = [];
  const rootClipBox = { left: crop.x, top: crop.y, right: crop.x + crop.width, bottom: crop.y + crop.height };
  let paintOrder = 0;

  function compareStackKeys(a, b) {
    const len = Math.min(a.length, b.length);
    for (let i = 0; i < len; i++) {
      if (a[i][0] !== b[i][0]) return a[i][0] - b[i][0]; // z-index
      if (a[i][1] !== b[i][1]) return a[i][1] - b[i][1]; // positioned layer (0=static, 1=rel/abs, 2=fixed/sticky)
      if (a[i][2] !== b[i][2]) return a[i][2] - b[i][2]; // DOM order
    }
    return a.length - b.length; // parent paints before its descendants
  }

  function walkHtmlAndVector(node, parentCs, inheritedHidden, inFixedHoist, clipBox, roundedClip, ctxKey, inheritedPosLayer) {
    if (htmlNodeCount >= MAX_HTML_NODES) return "";

    if (node.nodeType === Node.TEXT_NODE) {
      const raw = node.nodeValue || "";
      if (!raw.trim()) return raw.length > 0 ? " " : "";
      if (!inheritedHidden && vectorCount < MAX_VECTOR_NODES && node.parentElement) {
        try {
          const parentEl = node.parentElement;
          const cs = getComputedStyle(parentEl);
          const pr = parentEl.getBoundingClientRect();
          // Skip zero-width/zero-height non-inline spacers (e.g. YouTube's `display:inline-block; width:0px;`
          // `…` element hidden beneath the description's `more` mask fade!)
          const zeroSizedBox = cs.display !== "inline" && (pr.width < 0.5 || pr.height < 0.5);
          if (!zeroSizedBox && !isVisuallyHiddenSrOnly(cs, pr)) {
            const textOrder = ++paintOrder;
            const textKey = inheritedPosLayer
              ? [...inheritedPosLayer, [0, 0, textOrder]]
              : [...ctxKey, [0, 0, textOrder]];
            emitPerLineTextNodes(node, parentEl, cs, clipBox, roundedClip, textKey);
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

    const clipsChildren = tag !== "BODY" && tag !== "HTML" && (
      cs.overflowX === "hidden" || cs.overflowX === "clip" || cs.overflowX === "scroll" || cs.overflowX === "auto" ||
      cs.overflowY === "hidden" || cs.overflowY === "clip" || cs.overflowY === "scroll" || cs.overflowY === "auto"
    );
    const nextClipBox = clipsChildren ? intersectBox(clipBox, rect) : clipBox;
    let nextRoundedClip = roundedClip;
    if (clipsChildren) {
      const rtl = parseFloat(cs.borderTopLeftRadius) || 0;
      const rtr = parseFloat(cs.borderTopRightRadius) || 0;
      const rbr = parseFloat(cs.borderBottomRightRadius) || 0;
      const rbl = parseFloat(cs.borderBottomLeftRadius) || 0;
      if (rtl > 0.5 || rtr > 0.5 || rbr > 0.5 || rbl > 0.5) {
        nextRoundedClip = {
          left: rect.left,
          top: rect.top,
          right: rect.right,
          bottom: rect.bottom,
          radii: [rtl, rtr, rbr, rbl],
        };
      }
    }

    const inCrop = isVisibleInClip(rect, clipBox);
    if (!inCrop && (clipsChildren || cs.position === "fixed")) {
      // Skip clipped-out subtrees AND off-crop `position:fixed` bars (e.g. YouTube masthead above crop.y!)
      // so they never leak into standalone HTML and pin themselves to (0, 0)!
      return "";
    }

    // Hoist visible position:fixed / sticky elements into top-level fixed layer so scroll offset NEVER breaks them!
    // Pass `parentCs = null` so the hoisted root emits ALL inherited color/font properties (since `.archura-fixed`
    // sits outside `.archura-page`!). For `position: sticky`, leave a flow spacer behind so siblings below
    // (e.g. X's pinned tweet below the `Tweets/Replies` bar) never jump upward!
    if (!inFixedHoist && tag !== "BODY" && (cs.position === "fixed" || cs.position === "sticky") && inCrop && !isHidden) {
      const isSticky = cs.position === "sticky";
      const hoistClip = isSticky ? clipBox : rootClipBox;
      const hoistRounded = isSticky ? roundedClip : null;
      const fixedHtml = walkHtmlAndVector(el, null, false, true, hoistClip, hoistRounded, ctxKey, inheritedPosLayer);
      if (fixedHtml) {
        const zVal = cs.zIndex !== "auto" ? cs.zIndex : (isSticky ? "0" : "1");
        const ovCss = isSticky && hoistRounded ? "overflow:hidden;" : "";
        fixedLayerChunks.push(
          '<div style="position:absolute;left:' + (rect.left - crop.x).toFixed(1) +
          'px;top:' + (rect.top - crop.y).toFixed(1) +
          'px;width:' + rect.width.toFixed(1) +
          'px;height:' + rect.height.toFixed(1) +
          'px;z-index:' + zVal + ';' + ovCss + '">' +
          fixedHtml + "</div>"
        );
      }
      if (isSticky) {
        return '<div style="width:' + rect.width.toFixed(1) + 'px;height:' + rect.height.toFixed(1) + 'px;flex-shrink:0;pointer-events:none;"></div>';
      }
      return "";
    }

    // CSS 2.1 Appendix E stacking-context key for exact browser z-order in exported SVG
    const pos = cs.position || "static";
    const zInt = parseInt(cs.zIndex, 10);
    const hasExplicitZ = pos !== "static" && Number.isFinite(zInt);
    const createsStackCtx = hasExplicitZ || pos === "fixed" || pos === "sticky" ||
      (parseFloat(cs.opacity) < 0.999) ||
      (cs.transform && cs.transform !== "none") ||
      (cs.translate && cs.translate !== "none") ||
      (cs.scale && cs.scale !== "none") ||
      (cs.rotate && cs.rotate !== "none") ||
      (cs.filter && cs.filter !== "none") ||
      (cs.backdropFilter && cs.backdropFilter !== "none") ||
      (cs.clipPath && cs.clipPath !== "none") ||
      (cs.mixBlendMode && cs.mixBlendMode !== "normal") ||
      cs.isolation === "isolate";
    // Per CSS 2.1 Appendix E step 8, transform/opacity/isolation stacking contexts paint in the
    // positioned layer (posFlag >= 1), NEVER underneath a position:relative; z-index:auto ancestor!
    const posFlag = (pos === "fixed" || pos === "sticky") ? 2 : ((pos !== "static" || createsStackCtx) ? 1 : 0);
    const myOrder = ++paintOrder;
    let myKey;
    let nextCtxKey = ctxKey;
    let nextInheritedPos = inheritedPosLayer;
    if (createsStackCtx) {
      if (!hasExplicitZ && inheritedPosLayer) {
        // Non-explicit-z stacking context (e.g. transform/opacity) stays inside its position:relative ancestor!
        myKey = [...inheritedPosLayer, [0, posFlag, myOrder]];
      } else {
        myKey = [...ctxKey, [hasExplicitZ ? zInt : 0, posFlag, myOrder]];
      }
      nextCtxKey = myKey;
      nextInheritedPos = null;
    } else if (pos !== "static") {
      myKey = [...ctxKey, [0, posFlag, myOrder]];
      nextInheritedPos = myKey;
    } else {
      myKey = inheritedPosLayer
        ? [...inheritedPosLayer, [0, 0, myOrder]]
        : [...ctxKey, [0, 0, myOrder]];
    }

    htmlNodeCount += 1;
    const archId = nextId();
    el.__archuraId = archId;
    if (globalThis.__ARCHURA_CDP__) {
      el.setAttribute("data-archura-cdp", archId);
    }

    // Emit vector layer entry for visible boxes, SVGs, images, canvases, inputs
    let cachedMediaUri = undefined;
    if (!isHidden && inCrop && vectorCount < MAX_VECTOR_NODES) {
      const boxStyle = extractBoxStyle(cs);
      if (tag === "SVG" || tag === "svg") {
        // If an extension (e.g. Control Panel for Twitter) put a `data:image/svg+xml` background on
        // the <svg> (replacing/backing the original icon), emit it underneath (or in place of hidden children!)
        const bgSvgXml = decodeDataSvgUrl(cs.backgroundImage);
        const cleanedXml = cleanSvgMarkup(el, rect, cs);
        if (bgSvgXml && cleanedXml !== bgSvgXml) {
          vectorCount += 1;
          vectorNodes.push({
            id: archId + "-bg",
            dom_id: archId,
            role: "svg",
            tag: "svg",
            bounds: { x: rect.left - crop.x + chromePadLeft, y: rect.top - crop.y + chromePadTop, width: rect.width, height: rect.height },
            style: Object.assign({}, boxStyle),
            inline_svg: bgSvgXml,
            _sk: myKey,
          });
        }
        vectorCount += 1;
        vectorNodes.push({
          id: archId,
          dom_id: archId,
          role: "svg",
          tag: "svg",
          bounds: { x: rect.left - crop.x + chromePadLeft, y: rect.top - crop.y + chromePadTop, width: rect.width, height: rect.height },
          style: boxStyle,
          inline_svg: cleanedXml,
          _sk: myKey,
        });
      } else if (tag === "IMG" || tag === "CANVAS" || tag === "VIDEO") {
        // Skip purely decorative blurred backdrop duplicates (e.g. Reddit blur-bg behind post image) in vector SVG
        const isBlurredDecor = (cs.filter || "").includes("blur(") && (el.getAttribute("aria-hidden") === "true" || parseFloat(cs.opacity) < 0.7 || (el.className && String(el.className).toLowerCase().includes("blur")));
        if (!isBlurredDecor) {
          const uri = elementToDataUri(el);
          cachedMediaUri = uri;
          const aid = registerPngAsset(uri);
          const fallbackSrc = !aid && tag === "IMG" ? (el.currentSrc || el.src || null) : null;
          // Inherit border-radius from an overflow-clipping wrapper (e.g. YouTube circular avatars & rounded thumbnails)
          if (boxStyle.border_radius < 0.5) {
            let anc = el.parentElement;
            for (let up = 0; up < 3 && anc; up++, anc = anc.parentElement) {
              const acs = getComputedStyle(anc);
              const ar = parseFloat(acs.borderTopLeftRadius) || 0;
              if (ar > 0.5 && (acs.overflow === "hidden" || acs.overflow === "clip" || acs.overflowX === "hidden")) {
                const arect = anc.getBoundingClientRect();
                if (Math.abs(arect.width - rect.width) <= 8 && Math.abs(arect.height - rect.height) <= 8) {
                  boxStyle.border_radius = ar;
                  break;
                }
              }
            }
          }
          vectorCount += 1;
          vectorNodes.push({
            id: archId,
            dom_id: archId,
            role: tag === "IMG" ? "image" : "canvas",
            tag: tag.toLowerCase(),
            name: el.getAttribute("alt") || null,
            bounds: { x: rect.left - crop.x + chromePadLeft, y: rect.top - crop.y + chromePadTop, width: rect.width, height: rect.height },
            style: boxStyle,
            asset_id: aid,
            pending_src: fallbackSrc,
            object_fit: cs.objectFit || "contain",
            _sk: myKey,
          });
        }
      } else if (tag === "INPUT" || tag === "TEXTAREA") {
        const isPlaceholder = !el.value && !!el.placeholder;
        const val = el.type === "password" ? "•".repeat((el.value || "").length) : (el.value || el.placeholder || "");
        if (isPlaceholder) {
          try {
            const pcs = getComputedStyle(el, "::placeholder");
            if (pcs && !isTransparent(pcs.color)) {
              boxStyle.fg_color = pcs.color;
              const pop = parseFloat(pcs.opacity);
              if (Number.isFinite(pop) && pop < 0.99) {
                boxStyle.opacity = (boxStyle.opacity || 1.0) * pop;
              }
              placeholderCssRules.push(
                '[data-archura-id="' + archId + '"]::placeholder{color:' + pcs.color + ';opacity:' + (Number.isFinite(pop) ? pop : 1) + ';}'
              );
            }
          } catch (_) {}
        }
        const cb = intersectBox(rect, clipBox);
        vectorCount += 1;
        vectorNodes.push({
          id: archId,
          dom_id: archId,
          role: "input",
          tag: tag.toLowerCase(),
          text: val || null,
          bounds: { x: cb.left - crop.x + chromePadLeft, y: cb.top - crop.y + chromePadTop, width: cb.width, height: cb.height },
          style: boxStyle,
          _sk: myKey,
        });
      } else if (boxStyle.bg_color || boxStyle.bg_gradient || boxStyle.stroke_gradient || boxStyle.border_color || boxStyle.border_sides) {
        // For CSS `filter: blur(Npx)` sheen layers inside a rounded `overflow:hidden` pill (like YouTube's
        // `<yt-light-shape>` top-half button highlight), keep their FULL unclipped rect so SVG's
        // `<feGaussianBlur>` blurs across the exact geometry and clips cleanly to `roundedClip`!
        const isBlurredBox = boxStyle.blur_px > 0.1;
        const cb = isBlurredBox ? rect : intersectBox(rect, clipBox);
        if (cb.width > 0.5 && cb.height > 0.5 && (!isBlurredBox || roundedClip)) {
          vectorCount += 1;
          const vnode = {
            id: archId,
            dom_id: archId,
            role: mapRole(el, cs),
            tag: tag.toLowerCase(),
            href: tag === "A" ? (el.href || null) : null,
            bounds: { x: cb.left - crop.x + chromePadLeft, y: cb.top - crop.y + chromePadTop, width: cb.width, height: cb.height },
            style: boxStyle,
            _sk: myKey,
          };
          attachRoundedClip(vnode, roundedClip);
          vectorNodes.push(vnode);
        }
      }
    }

    if (tag === "SVG" || tag === "svg") {
      const style = serializeStyle(cs, parentCs, el);
      const clone = el.cloneNode(true);
      clone.setAttribute("data-archura-id", archId);
      clone.setAttribute("style", style);
      const col = resolveSvgCloneColors(el, clone, cs);
      queueSvgNestedAssets(clone);
      return clone.outerHTML.replace(/currentColor/gi, col);
    }

    if (tag === "CANVAS" || tag === "VIDEO") {
      const style = serializeStyle(cs, parentCs, el);
      const uri = cachedMediaUri !== undefined ? cachedMediaUri : elementToDataUri(el);
      if (uri) {
        return '<img data-archura-id="' + archId + '" src="' + uri + '" style="' + escapeAttr(style) + '"/>';
      }
      return '<div data-archura-id="' + archId + '" style="' + escapeAttr(style) + '"></div>';
    }

    if (tag === "IMG") {
      const style = serializeStyle(cs, parentCs, el);
      const rawUri = cachedMediaUri !== undefined ? cachedMediaUri : elementToDataUri(el);
      const uri = rawUri || el.currentSrc || el.src || "";
      const alt = escapeAttr(el.getAttribute("alt") || "");
      return '<img data-archura-id="' + archId + '" alt="' + alt + '" src="' + escapeAttr(uri) + '" style="' + escapeAttr(style) + '"/>';
    }

    const lowerTag = tag === "BODY" ? "div" : tag.toLowerCase();
    let style = serializeStyle(cs, parentCs, el);
    if (inFixedHoist) {
      style += "position:static;margin:0;width:100%;height:100%;box-sizing:border-box;";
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
        slotInner += walkHtmlAndVector(ch, cs, isHidden, false, nextClipBox, nextRoundedClip, nextCtxKey, nextInheritedPos);
      }
      return slotInner;
    }

    let inner = serializePseudo(el, cs, "::before", !isHidden && inCrop ? rect : null, nextClipBox, nextRoundedClip, myKey);
    if (tag === "TEXTAREA") {
      inner += escapeHtml(el.value || "");
    } else if (el.shadowRoot) {
      // Collect any @font-face rules declared inside Shadow DOM styleSheets / adoptedStyleSheets!
      try {
        if (el.shadowRoot.styleSheets) {
          for (const sh of el.shadowRoot.styleSheets) collectFontFacesFromSheet(sh, location.href);
        }
        if (el.shadowRoot.adoptedStyleSheets) {
          for (const sh of el.shadowRoot.adoptedStyleSheets) collectFontFacesFromSheet(sh, location.href);
        }
      } catch (_) {}
      for (const ch of el.shadowRoot.childNodes) {
        inner += walkHtmlAndVector(ch, cs, isHidden, false, nextClipBox, nextRoundedClip, nextCtxKey, nextInheritedPos);
      }
    } else if (tag === "IFRAME") {
      try {
        if (el.contentDocument && el.contentDocument.body) {
          inner += walkHtmlAndVector(el.contentDocument.body, cs, isHidden, false, nextClipBox, nextRoundedClip, nextCtxKey, nextInheritedPos);
        }
      } catch (_) {}
    } else {
      for (const ch of el.childNodes) {
        inner += walkHtmlAndVector(ch, cs, isHidden, false, nextClipBox, nextRoundedClip, nextCtxKey, nextInheritedPos);
      }
    }
    inner += serializePseudo(el, cs, "::after", !isHidden && inCrop ? rect : null, nextClipBox, nextRoundedClip, myKey);

    return "<" + lowerTag + attrs + ">" + inner + "</" + lowerTag + ">";
  }

  // Collect EVERY accessible @font-face rule from document.styleSheets AND document.adoptedStyleSheets
  try {
    for (const sheet of document.styleSheets) collectFontFacesFromSheet(sheet, location.href);
    if (document.adoptedStyleSheets) {
      for (const sheet of document.adoptedStyleSheets) collectFontFacesFromSheet(sheet, location.href);
    }
  } catch (_) {}

  const bodyHtml = document.body ? walkHtmlAndVector(document.body, null, false, false, rootClipBox, null, [], null) : "";
  // Sort vectorNodes by exact CSS 2.1 Appendix E stacking order so fixed/sticky headers & overlays
  // always paint on top of lower z-index scrolled content!
  vectorNodes.sort((a, b) => compareStackKeys(a._sk || [[0, 0, 0]], b._sk || [[0, 0, 0]]));
  const scaledStyles = new WeakSet();
  for (const vn of vectorNodes) {
    delete vn._sk;
    // Scale webpage vector coordinates & typography by `pageScale` when browser page zoom != 100%
    if (Math.abs(pageScale - 1) > 0.005) {
      if (vn.bounds) {
        vn.bounds.x = (vn.bounds.x - chromePadLeft) * pageScale + chromePadLeft;
        vn.bounds.y = (vn.bounds.y - chromePadTop) * pageScale + chromePadTop;
        vn.bounds.width *= pageScale;
        vn.bounds.height *= pageScale;
      }
      if (vn.clip_bounds) {
        vn.clip_bounds.x = (vn.clip_bounds.x - chromePadLeft) * pageScale + chromePadLeft;
        vn.clip_bounds.y = (vn.clip_bounds.y - chromePadTop) * pageScale + chromePadTop;
        vn.clip_bounds.width *= pageScale;
        vn.clip_bounds.height *= pageScale;
      }
      if (vn.clip_radii) {
        vn.clip_radii = vn.clip_radii.map((r) => r * pageScale);
      }
      if (vn.style && !scaledStyles.has(vn.style)) {
        scaledStyles.add(vn.style);
        if (vn.style.font_size) vn.style.font_size *= pageScale;
        if (vn.style.border_width) vn.style.border_width *= pageScale;
        if (vn.style.border_radius) vn.style.border_radius *= pageScale;
        if (vn.style.border_radii) vn.style.border_radii = vn.style.border_radii.map((r) => r * pageScale);
        if (vn.style.blur_px) vn.style.blur_px *= pageScale;
        if (vn.style.stroke_gradient_width) vn.style.stroke_gradient_width *= pageScale;
        if (vn.style.border_sides) {
          for (const k of Object.keys(vn.style.border_sides)) {
            vn.style.border_sides[k].width *= pageScale;
          }
        }
      }
    }
  }
  let fontFaceCss = Array.from(shadowFontCssSet).join("\n");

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
    const dataUriMap = new Map();
    for (const [u, dataUri] of fetched) {
      if (dataUri) dataUriMap.set(u, dataUri);
    }
    if (dataUriMap.size === 0) return cssText;
    return cssText.replace(/url\((["']?)(https?:\/\/[^)"']+)\1\)/gi, (match, q, u) => {
      const dataUri = dataUriMap.get(u);
      return dataUri ? `url(${q}${dataUri}${q})` : match;
    });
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

  const sx = window.scrollX || 0;
  const sy = window.scrollY || 0;
  const fixedHtmlBlock = fixedLayerChunks.length > 0
    ? '<div class="archura-fixed">' + fixedLayerChunks.join("") + "</div>"
    : "";

  const viewportHtml =
    '<div class="archura-viewport"><div class="archura-page">' + bodyHtml + '</div>' + fixedHtmlBlock + '</div>';

  const zoomScaleCss = Math.abs(pageScale - 1) > 0.005
    ? 'transform: scale(' + pageScale.toFixed(4) + '); transform-origin: 0 0; '
    : '';
  const domHtml =
    '<!DOCTYPE html>\n<html lang="en">\n<head>\n<meta charset="utf-8"/>\n' +
    '<meta name="viewport" content="width=device-width, initial-scale=1"/>\n' +
    '<title>' + escapeHtml(document.title || "Archura Capture") + '</title>\n' +
    '<style>\n' +
    '/*__ARCHURA_EXTRA_FONTS__*/\n' +
    fontFaceCss +
    'html, body { margin: 0; padding: 0; background: ' + pageBg + '; overflow: hidden; }\n' +
    'h1, h2, h3, h4, h5, h6, p, ul, ol, li, figure, blockquote, pre, dd, dl { margin: 0; padding: 0; }\n' +
    'a { color: inherit; text-decoration: none; }\n' +
    'button, input, textarea, select { background: transparent; border: none; color: inherit; font: inherit; padding: 0; }\n' +
    (placeholderCssRules.length > 0 ? placeholderCssRules.join("\n") + "\n" : "") +
    '.archura-clip { position: relative; width: ' + totalWidth.toFixed(1) + 'px; height: ' + totalHeight.toFixed(1) + 'px; overflow: hidden; background: ' + pageBg + '; }\n' +
    '.archura-viewport { position: absolute; left: ' + chromePadLeft.toFixed(1) + 'px; top: ' + chromePadTop.toFixed(1) + 'px; width: ' + contentWidth.toFixed(1) + 'px; height: ' + contentHeight.toFixed(1) + 'px; overflow: hidden; background: ' + pageBg + '; }\n' +
    '.archura-page { position: absolute; left: ' + ((-sx - crop.x) * pageScale).toFixed(1) + 'px; top: ' + ((-sy - crop.y) * pageScale).toFixed(1) + 'px; width: ' + vw + 'px; ' + zoomScaleCss + '}\n' +
    '.archura-fixed { position: absolute; left: 0; top: 0; width: ' + crop.width.toFixed(1) + 'px; height: ' + crop.height.toFixed(1) + 'px; pointer-events: none; ' + zoomScaleCss + '}\n' +
    '</style>\n</head>\n<body>\n' +
    '<div class="archura-clip"><!--__ARCHURA_CHROME_STRIPS__-->' + viewportHtml + '</div>\n' +
    '</body>\n</html>\n';

  return {
    url: location.href,
    title: document.title || "",
    viewport: {
      width: totalWidth,
      height: totalHeight,
      chrome_pad_left: chromePadLeft,
      chrome_pad_top: chromePadTop,
      content_width: contentWidth,
      content_height: contentHeight,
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
