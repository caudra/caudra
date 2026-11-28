// Tells Caudra a frame's class names and ids, once as its document loads and then as new ones
// appear, and hides what the profile's filter lists name. Runs in an isolated world.
(() => {
  const report = globalThis.__caudraCosmetic;
  if (typeof report !== 'function' || globalThis.__caudraHide) return;
  const DEBOUNCE_MS = 100;
  const classes = new Set();
  const ids = new Set();
  const sheet = new CSSStyleSheet();
  const pending = new Set();
  let observer = null;
  let queued = false;

  const take = (element, found) => {
    for (const name of element.classList) {
      if (!classes.has(name)) {
        classes.add(name);
        found.classes.push(name);
      }
    }
    if (element.id && !ids.has(element.id)) {
      ids.add(element.id);
      found.ids.push(element.id);
    }
  };

  const send = (roots, first) => {
    const found = { classes: [], ids: [] };
    for (const root of roots) {
      if (root?.nodeType !== Node.ELEMENT_NODE) continue;
      take(root, found);
      for (const element of root.querySelectorAll('[class],[id]')) take(element, found);
    }
    if (first || found.classes.length || found.ids.length) {
      report(JSON.stringify({ url: location.href, first, ...found }));
    }
  };

  const flush = () => {
    queued = false;
    const roots = [...pending];
    pending.clear();
    send(roots, false);
  };

  const watch = () => {
    observer = new MutationObserver(records => {
      for (const record of records) {
        if (record.type === 'attributes') pending.add(record.target);
        for (const node of record.addedNodes) pending.add(node);
      }
      if (!queued && pending.size) {
        queued = true;
        setTimeout(flush, DEBOUNCE_MS);
      }
    });
    observer.observe(document.documentElement, {
      subtree: true,
      childList: true,
      attributes: true,
      attributeFilter: ['class', 'id'],
    });
  };

  globalThis.__caudraHide = (selectors, keepWatching) => {
    if (selectors === null) {
      observer?.disconnect();
      observer = null;
      return;
    }
    for (const selector of selectors) {
      try {
        sheet.insertRule(`${selector} { display: none !important }`, sheet.cssRules.length);
      } catch {}
    }
    if (sheet.cssRules.length && !document.adoptedStyleSheets.includes(sheet)) {
      document.adoptedStyleSheets = [...document.adoptedStyleSheets, sheet];
    }
    if (keepWatching && !observer && document.documentElement) watch();
  };

  const start = () => send([document.documentElement], true);
  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', start, { once: true });
  } else {
    start();
  }
})();
