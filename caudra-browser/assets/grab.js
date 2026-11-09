async function grab(area) {
  // Runs in the page's main world, with `this` = the picked element, or with `area` = a
  // screenshot's clip in document CSS pixels, whose elements it describes.
  // Fiber lookup follows react-grab / bippy (MIT, Aiden Bai) and Orca's
  // grab-guest-react-script (MIT, Lovecast Inc.): the __reactFiber$ expando,
  // _debugSource for React <= 18, _debugStack plus source maps for React 19.
  const MAX_ELEMENTS = 20;
  const MAX_WALK = 5000;
  const MIN_INSIDE = 0.5;
  // How closely an element's box must match a screenshot's area to stand for it: intersection over union.
  const MIN_MATCH = 0.6;
  const MAX_LABEL = 120;
  const FETCH_WAIT = 1500;
  const INTERACTIVE = 'a[href],button,input,select,textarea,summary,[contenteditable=""],[contenteditable="true"],' +
    '[role=button],[role=link],[role=checkbox],[role=radio],[role=switch],[role=tab],[role=menuitem],[role=option],' +
    '[role=textbox],[role=combobox],[role=slider]';
  const LANDMARK = /^(h[1-6]|img|svg|video|canvas|label)$/;
  const TEXT_LEAF = /^(p|li|td|th|dt|dd|figcaption|blockquote|pre)$/;
  const STYLE_KEYS = ['display', 'position', 'width', 'height', 'margin', 'padding', 'color', 'background-color',
    'font-family', 'font-size', 'font-weight', 'line-height', 'border', 'border-radius', 'gap', 'flex-direction',
    'justify-content', 'align-items', 'z-index', 'opacity'];
  const SKIP_FRAME = /node_modules|\/@vite\/|\/@react-refresh|react-dom|react_jsx|jsx-dev-runtime|jsx-runtime|chunk-[A-Z0-9]+\.js|\.vite\/deps/;

  const cssEscape = s => (window.CSS && CSS.escape) ? CSS.escape(s) : s.replace(/[^a-zA-Z0-9_-]/g, '\\$&');
  function selectorOf(node) {
    const parts = [];
    let cur = node;
    while (cur && cur.nodeType === 1 && parts.length < 6) {
      if (cur.id) { parts.unshift('#' + cssEscape(cur.id)); break; }
      const testId = cur.getAttribute('data-testid');
      if (testId) { parts.unshift(`[data-testid="${testId}"]`); break; }
      let part = cur.localName;
      const parent = cur.parentElement;
      if (parent) {
        const same = [...parent.children].filter(c => c.localName === cur.localName);
        if (same.length > 1) part += `:nth-of-type(${same.indexOf(cur) + 1})`;
      }
      parts.unshift(part);
      cur = parent;
    }
    return parts.join(' > ');
  }

  function fiberOf(node) {
    for (const key of Object.keys(node)) {
      if (key.startsWith('__reactFiber$') || key.startsWith('__reactInternalInstance$')) return node[key];
    }
    return null;
  }
  function nameOf(fiber) {
    const type = fiber && (fiber.type || fiber.elementType);
    if (!type || typeof type === 'string') return null;
    return type.displayName || type.name || (type.render && (type.render.displayName || type.render.name)) ||
      (type.type && (type.type.displayName || type.type.name)) || null;
  }

  const B64 = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/';
  function decodeMappings(mappings) {
    const lines = [];
    let src = 0, oLine = 0, oCol = 0, name = 0;
    for (const lineText of mappings.split(';')) {
      const segs = [];
      let gCol = 0;
      for (const seg of lineText.split(',')) {
        if (!seg) continue;
        const values = [];
        let value = 0, shift = 0;
        for (const ch of seg) {
          const digit = B64.indexOf(ch);
          value += (digit & 31) << shift;
          if (digit & 32) { shift += 5; continue; }
          values.push(value & 1 ? -(value >> 1) : value >> 1);
          value = 0; shift = 0;
        }
        gCol += values[0];
        if (values.length >= 4) {
          src += values[1]; oLine += values[2]; oCol += values[3];
          if (values.length >= 5) name += values[4];
          segs.push([gCol, src, oLine, oCol]);
        }
      }
      lines.push(segs);
    }
    return lines;
  }
  const mapCache = (window.__caudraGrabSourceMaps ||= new Map());
  async function sourceMapFor(url) {
    if (mapCache.has(url)) return mapCache.get(url);
    const promise = (async () => {
      const code = await (await fetch(url, { signal: AbortSignal.timeout(FETCH_WAIT) })).text();
      const m = code.match(/\/\/[#@] sourceMappingURL=(\S+)\s*$/m);
      if (!m) return null;
      const ref = m[1];
      const json = ref.startsWith('data:')
        ? JSON.parse(decodeURIComponent(escape(atob(ref.slice(ref.indexOf(',') + 1)))))
        : await (await fetch(new URL(ref, url), { signal: AbortSignal.timeout(FETCH_WAIT) })).json();
      return { json, lines: decodeMappings(json.mappings) };
    })().catch(() => null);
    mapCache.set(url, promise);
    return promise;
  }
  async function original(frame) {
    const map = await sourceMapFor(frame.url);
    if (!map) return { file: frame.url.replace(/^https?:\/\/[^/]+\//, '').replace(/[?#].*$/, ''), line: frame.line, column: frame.col, mapped: false };
    const segs = map.lines[frame.line - 1] || [];
    let best = null;
    for (const s of segs) { if (s[0] <= frame.col - 1) best = s; else break; }
    if (!best) return null;
    const root = map.json.sourceRoot || '';
    return { file: (root + map.json.sources[best[1]]).replace(/^\/?/, ''), line: best[2] + 1, column: best[3] + 1, mapped: true };
  }
  function userFrame(stack) {
    for (const line of String(stack || '').split('\n')) {
      const m = line.match(/at (?:(.+?) \()?(.+?):(\d+):(\d+)\)?\s*$/);
      if (!m || SKIP_FRAME.test(m[2])) continue;
      return { fn: m[1] || null, url: m[2], line: +m[3], col: +m[4] };
    }
    return null;
  }

  async function reactInfo(node) {
    let fiber = fiberOf(node);
    if (!fiber) return null;
    const components = [];
    let source = null, via = null;
    const host = fiber;
    for (let depth = 0; fiber && depth < 40; depth++, fiber = fiber.return) {
      const name = nameOf(fiber);
      if (name && components.length < 8 && !components.includes(name)) components.push(name);
      if (!source && fiber._debugSource && fiber._debugSource.fileName) {
        const s = fiber._debugSource;
        source = { file: s.fileName, line: s.lineNumber, column: s.columnNumber, mapped: true };
        via = '_debugSource';
      }
    }
    if (!source && host._debugStack) {
      const frame = userFrame(host._debugStack.stack);
      if (frame) { source = await original(frame); via = '_debugStack+sourcemap'; }
    }
    const version = window.__REACT_DEVTOOLS_GLOBAL_HOOK__ && window.__REACT_DEVTOOLS_GLOBAL_HOOK__.renderers
      ? [...window.__REACT_DEVTOOLS_GLOBAL_HOOK__.renderers.values()].map(r => r.version).join(',') : null;
    return { component: components[0] || null, stack: components, source, via, version };
  }

  async function describe(el) {
    const style = getComputedStyle(el);
    const rect = el.getBoundingClientRect();
    const html = el.outerHTML;
    return {
      url: location.href,
      tag: el.localName,
      selector: selectorOf(el),
      text: (el.innerText || '').trim().slice(0, 200),
      html: html.length > 600 ? html.slice(0, 600) + '…' : html,
      styles: Object.fromEntries(STYLE_KEYS.map(k => [k, style.getPropertyValue(k)])),
      rect: { x: rect.x, y: rect.y, width: rect.width, height: rect.height },
      react: await reactInfo(el),
    };
  }
  if (!area) return describe(this);

  const inDocument = el => {
    const r = el.getBoundingClientRect();
    return { x: r.x + scrollX, y: r.y + scrollY, width: r.width, height: r.height };
  };
  const overlap = (box, outer) =>
    Math.max(0, Math.min(box.x + box.width, outer.x + outer.width) - Math.max(box.x, outer.x)) *
    Math.max(0, Math.min(box.y + box.height, outer.y + outer.height) - Math.max(box.y, outer.y));
  const ownText = el => [...el.childNodes].some(node => node.nodeType === 3 && node.textContent.trim());
  const isComponent = el => !!nameOf(fiberOf(el)?.return);
  function rankOf(el) {
    if (el.matches(INTERACTIVE)) return 0;
    if (el.id || el.hasAttribute('data-testid')) return 1;
    if (LANDMARK.test(el.localName) || isComponent(el)) return 2;
    if (TEXT_LEAF.test(el.localName) && ownText(el)) return 3;
    return null;
  }
  function labelOf(el) {
    const text = el.getAttribute('aria-label') || el.innerText || el.getAttribute('alt') || el.getAttribute('title') ||
      el.value || el.getAttribute('placeholder') || '';
    return String(text).replace(/\s+/g, ' ').trim().slice(0, MAX_LABEL);
  }

  const found = [];
  const walker = document.createTreeWalker(document.body || document.documentElement, NodeFilter.SHOW_ELEMENT);
  const areaSize = area.width * area.height;
  let best = { el: null, fit: MIN_MATCH };
  let walked = 0;
  for (let el = walker.nextNode(); el && walked < MAX_WALK; el = walker.nextNode(), walked++) {
    if (el.ownerSVGElement) continue;
    const box = inDocument(el);
    const size = box.width * box.height;
    const shared = overlap(box, area);
    const fit = shared / (size + areaSize - shared);
    if (fit >= best.fit) best = { el, fit };
    if (!size || shared / size < MIN_INSIDE) continue;
    const rank = rankOf(el);
    if (rank === null || el.parentElement?.closest(INTERACTIVE)) continue;
    if (!el.checkVisibility({ opacityProperty: true, visibilityProperty: true })) continue;
    found.push({ el, box, rank, size, order: walked });
  }
  const kept = found
    .sort((a, b) => a.rank - b.rank || b.size - a.size)
    .slice(0, MAX_ELEMENTS)
    .sort((a, b) => a.order - b.order);
  const elements = await Promise.all(kept.map(async ({ el, box }) => {
    const react = await reactInfo(el);
    return {
      tag: el.localName,
      selector: selectorOf(el),
      role: el.getAttribute('role'),
      text: labelOf(el),
      rect: { x: box.x - area.x, y: box.y - area.y, width: box.width, height: box.height },
      component: react && react.component,
      source: react && react.source && { file: react.source.file, line: react.source.line, column: react.source.column },
    };
  }));
  // The element whose box best matches the area, or else the topmost one holding all of it.
  let matched = null;
  if (area.match) {
    const middle = [area.x + area.width / 2 - scrollX, area.y + area.height / 2 - scrollY];
    const holder = best.el || document.elementsFromPoint(...middle).find(el => {
      const box = inDocument(el);
      return box.x <= area.x && box.y <= area.y && box.x + box.width >= area.x + area.width &&
        box.y + box.height >= area.y + area.height;
    });
    if (holder && holder !== document.body && holder !== document.documentElement) matched = await describe(holder);
  }
  return {
    url: location.href,
    title: document.title,
    match: matched,
    elements,
    truncated: found.length > kept.length || walked >= MAX_WALK,
  };
}
