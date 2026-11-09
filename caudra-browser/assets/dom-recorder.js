// The DOM viewer's recorder, run in an isolated world of the tab's main frame: rrweb's recorder,
// batched per microtask into the binding only this world has, and the calls the server makes to
// aim input at a node of the copy.
((config) => {
  const { key, binding, valueEvent } = config;
  const FULL_SNAPSHOT = 2;
  const INCREMENTAL = 3;
  const META = 4;
  const INPUT_SOURCE = 5;
  if (window.parent !== window || Object.prototype.hasOwnProperty.call(globalThis, key)) return;
  const send = globalThis[binding];
  const module = { exports: {} };
  const exports = module.exports;
  __RRWEB_RECORD__
  const rrweb = module.exports;
  const record = rrweb.record || rrweb;
  const doc = Math.random().toString(36).slice(2, 12);
  let generation = 0;
  let queue = [];
  let scheduled = false;
  let stopRecording = null;
  const flush = () => {
    scheduled = false;
    if (!queue.length || !stopRecording) return;
    const events = queue;
    queue = [];
    send(JSON.stringify({ doc, generation, events }));
  };
  let afterSnapshot = () => {};
  const emit = (event) => {
    if (event.type === META) {
      flush();
      generation += 1;
    }
    if (event.type === FULL_SNAPSHOT) queueMicrotask(() => afterSnapshot());
    queue.push(event);
    if (!scheduled) {
      scheduled = true;
      queueMicrotask(flush);
    }
  };
  const idOf = (node) => record.mirror.getId(node);
  const custom = (tag, payload) => {
    try {
      record.addCustomEvent(tag, payload);
    } catch {}
  };
  const opened = (selector, state) =>
    [...document.querySelectorAll(selector)].filter((element) => element.matches(state)).map(idOf).filter((id) => id > 0);
  const topLayer = () => custom('toplayer', { ids: opened('[popover]', ':popover-open'), modals: opened('dialog', ':modal') });
  afterSnapshot = topLayer;
  addEventListener('toggle', (event) => {
    if (event.target?.hasAttribute?.('popover') || event.target?.localName === 'dialog') topLayer();
  }, true);
  addEventListener('focusin', (event) => {
    const target = event.composedPath()[0];
    if (target?.nodeType === 1) custom('focus', { id: idOf(target) });
  }, true);
  addEventListener('focusout', (event) => {
    const target = event.composedPath()[0];
    if (target?.nodeType === 1) custom('blur', { id: idOf(target) });
  }, true);
  document.addEventListener('selectionchange', () => {
    let active = document.activeElement;
    while (active?.shadowRoot?.activeElement) active = active.shadowRoot.activeElement;
    if (active && (active.localName === 'input' || active.localName === 'textarea') && active.selectionStart !== null) {
      custom('caret', { id: idOf(active), start: active.selectionStart, end: active.selectionEnd, direction: active.selectionDirection });
    }
  }, true);
  document.addEventListener(valueEvent, (event) => {
    const target = event.target;
    const id = idOf(target);
    if (id <= 0) return;
    const text = target.type === 'password' ? '*'.repeat(String(target.value).length) : String(target.value);
    emit({ type: INCREMENTAL, timestamp: Date.now(), data: { source: INPUT_SOURCE, id, text, isChecked: !!target.checked, userTriggered: false } });
  }, true);
  const lookup = (d, g, id) => {
    if (d !== doc) return { error: 'document' };
    if (g !== generation) return { error: 'generation' };
    const node = record.mirror.getNode(id);
    if (!node || !node.isConnected) return { error: 'stale' };
    return { node };
  };
  const elementOf = (node) => (node.nodeType === 1 ? node : node.parentElement);
  const fraction = (value) => Math.min(Math.max(value, 0), 1);
  const pointOf = (element, fx, fy) => {
    const box = element.getBoundingClientRect();
    let x = box.left + fraction(fx) * box.width;
    let y = box.top + fraction(fy) * box.height;
    for (let view = element.ownerDocument.defaultView; view && view !== window; view = view.parent) {
      const frame = view.frameElement;
      if (!frame) break;
      const outer = frame.getBoundingClientRect();
      x += outer.left + frame.clientLeft;
      y += outer.top + frame.clientTop;
    }
    return { x, y };
  };
  const outside = ({ x, y }) => x < 0 || y < 0 || x > innerWidth || y > innerHeight;
  const api = {
    point(d, g, id, fx, fy, reveal) {
      const found = lookup(d, g, id);
      if (found.error) return found;
      const element = elementOf(found.node);
      if (!element) return { error: 'detached' };
      let point = pointOf(element, fx, fy);
      if (reveal && outside(point)) {
        element.scrollIntoView({ block: 'center', inline: 'nearest' });
        point = pointOf(element, fx, fy);
      }
      return point;
    },
    scrollTo(d, g, id, left, top) {
      const found = lookup(d, g, id);
      if (found.error) return found;
      const node = found.node;
      const target = node.nodeType === 9 ? node.scrollingElement || node.documentElement : node;
      if (typeof target?.scrollTo !== 'function') return { error: 'detached' };
      target.scrollTo({ left, top, behavior: 'instant' });
      return {};
    },
    setValue(d, g, id, value) {
      const found = lookup(d, g, id);
      if (found.error) return found;
      const element = found.node;
      const view = element.ownerDocument?.defaultView;
      const control = view && [view.HTMLInputElement, view.HTMLSelectElement, view.HTMLTextAreaElement].some((type) => element instanceof type);
      if (!control) return { error: 'notFormControl' };
      element.value = value;
      element.dispatchEvent(new Event('input', { bubbles: true }));
      element.dispatchEvent(new Event('change', { bubbles: true }));
      return {};
    },
    focus(d, g, id) {
      const found = lookup(d, g, id);
      if (found.error) return found;
      const element = elementOf(found.node);
      if (!element) return { error: 'detached' };
      element.focus({ preventScroll: true });
      return {};
    },
    select(d, g, id, start, end, direction) {
      const found = lookup(d, g, id);
      if (found.error) return found;
      try {
        found.node.setSelectionRange(start, end, direction || 'none');
      } catch {
        return { error: 'notFormControl' };
      }
      return {};
    },
    element(d, g, id) {
      const found = lookup(d, g, id);
      if (found.error) return found;
      return elementOf(found.node) || { error: 'detached' };
    },
    rect(d, g, id) {
      const found = lookup(d, g, id);
      if (found.error) return found;
      const element = elementOf(found.node);
      if (!element) return { error: 'detached' };
      const box = element.getBoundingClientRect();
      const left = Math.max(0, box.left);
      const top = Math.max(0, box.top);
      const right = Math.min(innerWidth, box.right);
      const bottom = Math.min(innerHeight, box.bottom);
      if (right <= left || bottom <= top) return { hidden: true };
      const page = visualViewport || { pageLeft: scrollX, pageTop: scrollY };
      return {
        x: left + page.pageLeft,
        y: top + page.pageTop,
        width: right - left,
        height: bottom - top,
        part: [(left - box.left) / box.width, (top - box.top) / box.height, (right - box.left) / box.width, (bottom - box.top) / box.height],
      };
    },
    snapshot() {
      record.takeFullSnapshot(true);
      return {};
    },
    stop() {
      if (stopRecording) stopRecording();
      stopRecording = null;
      return {};
    },
  };
  Object.defineProperty(globalThis, key, { value: Object.freeze(api) });
  stopRecording = record({
    emit,
    recordAfter: 'DOMContentLoaded',
    inlineStylesheet: true,
    collectFonts: true,
    sampling: { mousemove: false, mouseInteraction: false, scroll: 50, media: 400 },
    slimDOMOptions: {
      script: true,
      comment: true,
      headWhitespace: true,
      headMetaSocial: true,
      headMetaRobots: true,
      headMetaHttpEquiv: true,
      headMetaVerification: true,
      headMetaAuthorship: true,
      headMetaDescKeywords: true,
    },
  });
})(__DOM_RECORDER_CONFIG__);
