function grab(area) {
  // Runs in the page's main world, with `this` = the picked element, or with `area` = a
  // screenshot's clip in document CSS pixels, whose elements it describes.
  // Fiber lookup follows react-grab / bippy (MIT, Aiden Bai) and Orca's
  // grab-guest-react-script (MIT, Lovecast Inc.): the __reactFiber$ expando,
  // _debugSource for React <= 18, _debugStack for React 19. The server maps `frame` through
  // the page's source maps and drops it, with `signature`, before the page's answer leaves it.
  const MAX_ELEMENTS = 20;
  const MAX_WALK = 5000;
  const MAX_STACK = 8;
  // Components a framework walk visits, named or not, so a cycle in page objects still ends.
  const MAX_DEPTH = 40;
  const MIN_INSIDE = 0.5;
  // How closely an element's box must match a screenshot's area to stand for it: intersection over union.
  const MIN_MATCH = 0.6;
  const MAX_LABEL = 120;
  const INTERACTIVE = 'a[href],button,input,select,textarea,summary,[contenteditable=""],[contenteditable="true"],' +
    '[role=button],[role=link],[role=checkbox],[role=radio],[role=switch],[role=tab],[role=menuitem],[role=option],' +
    '[role=textbox],[role=combobox],[role=slider]';
  const LANDMARK = /^(h[1-6]|img|svg|video|canvas|label)$/;
  const TEXT_LEAF = /^(p|li|td|th|dt|dd|figcaption|blockquote|pre)$/;
  const STYLE_KEYS = ['display', 'position', 'width', 'height', 'margin', 'padding', 'color', 'background-color',
    'font-family', 'font-size', 'font-weight', 'line-height', 'border', 'border-radius', 'gap', 'flex-direction',
    'justify-content', 'align-items', 'z-index', 'opacity'];
  const SKIP_FRAME = /node_modules|\/@vite\/|\/@react-refresh|react-dom|react_jsx|jsx-dev-runtime|jsx-runtime|chunk-[A-Z0-9]+\.js|\.vite\/deps/;
  // Dev tools that write each element's source into an attribute: Astro's dev toolbar,
  // code-inspector-plugin (`file:line:column:tag`) and vite-plugin-vue-inspector (`file:line:column`).
  const ASTRO_FILE = 'data-astro-source-file';
  const ASTRO_LOC = 'data-astro-source-loc';
  const LOCATION_ATTRIBUTES = ['data-insp-path', 'data-v-inspector'];
  const LOCATION = /^(.+?):(\d+):(\d+)(?::[^:]*)?$/;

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
  // What tells the element from others in the HTML the server sent.
  function signatureOf(el) {
    const id = el.getAttribute('id');
    const cls = el.getAttribute('class');
    const same = [...document.getElementsByTagName(el.localName)]
      .filter(other => other.getAttribute('id') === id && other.getAttribute('class') === cls);
    return { tag: el.localName, id, class: cls, index: same.indexOf(el), count: same.length };
  }
  const fileName = file => String(file).split(/[\\/]/).pop().replace(/\.\w+$/, '') || null;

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
  function userFrame(stack) {
    for (const line of String(stack || '').split('\n')) {
      const m = line.match(/at (?:(.+?) \()?(.+?):(\d+):(\d+)\)?\s*$/);
      if (!m || SKIP_FRAME.test(m[2])) continue;
      return { url: m[2], line: +m[3], column: +m[4] };
    }
    return null;
  }
  function reactInfo(node) {
    let fiber = fiberOf(node);
    if (!fiber) return null;
    const stack = [];
    let source = null;
    const host = fiber;
    for (let depth = 0; fiber && depth < MAX_DEPTH; depth++, fiber = fiber.return) {
      const name = nameOf(fiber);
      if (name && stack.length < MAX_STACK && !stack.includes(name)) stack.push(name);
      if (!source && fiber._debugSource && fiber._debugSource.fileName) {
        const s = fiber._debugSource;
        source = { file: s.fileName, line: s.lineNumber, column: s.columnNumber };
      }
    }
    const frame = !source && host._debugStack ? userFrame(host._debugStack.stack) : null;
    return { name: 'react', component: stack[0] || null, stack, source, frame };
  }
  function vueInfo(node) {
    for (let el = node; el; el = el.parentElement) {
      const instance = el.__vueParentComponent;
      if (instance) {
        const stack = [];
        for (let at = instance, depth = 0; at && depth < MAX_DEPTH && stack.length < MAX_STACK; at = at.parent, depth++) {
          const type = at.type || {};
          const name = type.__name || type.name || (type.__file && fileName(type.__file));
          if (name && !stack.includes(name)) stack.push(name);
        }
        return { name: 'vue', component: stack[0] || null, stack, file: (instance.type && instance.type.__file) || null };
      }
      const vm = el.__vue__;
      if (vm) {
        const stack = [];
        for (let at = vm, depth = 0; at && depth < MAX_DEPTH && stack.length < MAX_STACK; at = at.$parent, depth++) {
          const options = at.$options || {};
          const name = options.name || options._componentTag || (options.__file && fileName(options.__file));
          if (name && !stack.includes(name)) stack.push(name);
        }
        return { name: 'vue', component: stack[0] || null, stack, file: (vm.$options && vm.$options.__file) || null };
      }
    }
    return null;
  }
  // Svelte 4 and 5 dev builds: a line from 1, a column from 0.
  function svelteInfo(node) {
    for (let el = node; el; el = el.parentElement) {
      const meta = el.__svelte_meta;
      if (!meta || !meta.loc) continue;
      const stack = [];
      for (let at = meta.parent, depth = 0; at && depth < MAX_DEPTH && stack.length < MAX_STACK; at = at.parent, depth++) {
        const name = at.componentTag || (at.file && fileName(at.file));
        if (name && !stack.includes(name)) stack.push(name);
      }
      const { file, line, column } = meta.loc;
      return {
        name: 'svelte', component: stack[0] || fileName(file), stack,
        source: { file, line, column: typeof column === 'number' ? column + 1 : null },
      };
    }
    return null;
  }
  function angularInfo(node) {
    const ng = window.ng;
    if (!ng || typeof ng.getOwningComponent !== 'function') return null;
    try {
      const stack = [];
      let component = (ng.getComponent && ng.getComponent(node)) || ng.getOwningComponent(node);
      for (let depth = 0; component && depth < MAX_DEPTH && stack.length < MAX_STACK; depth++) {
        const name = component.constructor && component.constructor.name;
        if (name && !stack.includes(name)) stack.push(name);
        const host = ng.getHostElement && ng.getHostElement(component);
        component = host && host.parentElement ? ng.getOwningComponent(host.parentElement) : null;
      }
      return stack.length ? { name: 'angular', component: stack[0], stack } : null;
    } catch {
      return null;
    }
  }
  function attributedSource(node) {
    const astro = node.closest(`[${ASTRO_FILE}]`);
    if (astro) {
      const [line, column] = (astro.getAttribute(ASTRO_LOC) || '').split(':').map(Number);
      return { name: 'astro', source: { file: astro.getAttribute(ASTRO_FILE), line: line || null, column: column || null } };
    }
    const marked = node.closest(LOCATION_ATTRIBUTES.map(name => `[${name}]`).join(','));
    if (!marked) return null;
    const value = LOCATION_ATTRIBUTES.map(name => marked.getAttribute(name)).find(Boolean);
    const m = String(value).match(LOCATION);
    return m ? { name: 'attribute', source: { file: m[1], line: +m[2], column: +m[3] } } : null;
  }
  // Framework objects belong to the page, so a getter that throws costs only this part.
  function frameworkOf(node) {
    try {
      const info = reactInfo(node) || vueInfo(node) || svelteInfo(node) || angularInfo(node);
      const attributed = attributedSource(node);
      if (!attributed) return info;
      if (!info) return { name: attributed.name, component: null, stack: [], source: attributed.source };
      if (!info.source) info.source = attributed.source;
      return info;
    } catch {
      return null;
    }
  }

  function describe(el) {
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
      framework: frameworkOf(el),
      signature: signatureOf(el),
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
  function isComponent(el) {
    try {
      return !!nameOf(fiberOf(el)?.return) || el.__vueParentComponent?.subTree?.el === el;
    } catch {
      return false;
    }
  }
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
  const elements = kept.map(({ el, box }) => {
    const framework = frameworkOf(el);
    return {
      tag: el.localName,
      selector: selectorOf(el),
      role: el.getAttribute('role'),
      text: labelOf(el),
      rect: { x: box.x - area.x, y: box.y - area.y, width: box.width, height: box.height },
      framework: framework && { name: framework.name, component: framework.component, source: framework.source, frame: framework.frame },
      signature: signatureOf(el),
    };
  });
  // The element whose box best matches the area, or else the topmost one holding all of it.
  let holder = null;
  if (area.match) {
    const middle = [area.x + area.width / 2 - scrollX, area.y + area.height / 2 - scrollY];
    holder = best.el || document.elementsFromPoint(...middle).find(el => {
      const box = inDocument(el);
      return box.x <= area.x && box.y <= area.y && box.x + box.width >= area.x + area.width &&
        box.y + box.height >= area.y + area.height;
    }) || null;
    if (holder === document.body || holder === document.documentElement) holder = null;
  }
  return {
    url: location.href,
    title: document.title,
    match: holder && describe(holder),
    elements,
    truncated: found.length > kept.length || walked >= MAX_WALK,
    nodes: [holder, ...kept.map(({ el }) => el)],
  };
}
