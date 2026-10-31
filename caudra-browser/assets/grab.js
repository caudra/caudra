async function grab() {
  // Runs with `this` = the picked element, in the page's main world.
  // Fiber lookup follows react-grab / bippy (MIT, Aiden Bai) and Orca's
  // grab-guest-react-script (MIT, Lovecast Inc.): the __reactFiber$ expando,
  // _debugSource for React <= 18, _debugStack plus source maps for React 19.
  const el = this;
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
      const code = await (await fetch(url)).text();
      const m = code.match(/\/\/[#@] sourceMappingURL=(\S+)\s*$/m);
      if (!m) return null;
      const ref = m[1];
      const json = ref.startsWith('data:')
        ? JSON.parse(decodeURIComponent(escape(atob(ref.slice(ref.indexOf(',') + 1)))))
        : await (await fetch(new URL(ref, url))).json();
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
