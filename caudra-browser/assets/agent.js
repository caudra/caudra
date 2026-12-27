// The agent's view of a page. It runs in an isolated world the page cannot reach, which keeps an
// id for each element it reports for as long as the document lives, and it reads the elements a
// driver may act on and the text in view, through open shadow roots and same-origin frames. A frame
// of another origin gets a script of its own, which works in that frame's coordinates.
(() => {
  const doc = Array.from(crypto.getRandomValues(new Uint8Array(8)), (byte) => byte.toString(16).padStart(2, '0')).join('');
  const ids = new WeakMap();
  const elements = new Map();
  let next = 0;
  // Numbers each observation, and remembers the first in which each element was a candidate.
  let scans = 0;
  const firstSeen = new WeakMap();
  // Notes the page changing outside the field being typed into from before the typing, so
  // suggestions that appear before `settle` starts still count.
  let typing = null;

  const INPUT_ROLES = { checkbox: 'checkbox', radio: 'radio', range: 'slider', number: 'spinbutton', search: 'searchbox', button: 'button', submit: 'button', reset: 'button', image: 'button', file: 'button', color: 'button' };
  const VALUELESS = new Set(['checkbox', 'radio', 'button', 'submit', 'reset', 'image', 'file', 'color']);
  const DATES = new Set(['date', 'time', 'datetime-local', 'month', 'week']);
  const ROLES = new Set(['button', 'link', 'checkbox', 'radio', 'switch', 'textbox', 'searchbox', 'combobox', 'listbox', 'option', 'menuitem', 'menuitemcheckbox', 'menuitemradio', 'tab', 'slider', 'spinbutton', 'treeitem']);
  const TYPE = ['click', 'type', 'press'];
  const TEXT_ROLES = new Set(['textbox', 'searchbox', 'combobox']);
  const FIELDS = 'input, textarea, [contenteditable]';
  const ROLE_OPS = { slider: ['click', 'press'], listbox: ['select'] };
  // A modal dialog makes the rest of the page inert, so only what it holds counts.
  const MODALS = 'dialog:modal, [aria-modal="true"]';
  const SKIP = new Set(['script', 'style', 'noscript', 'template', 'head', 'svg', 'math']);
  const SECRET = /one.?time|otp|2fa|totp|mfa|passcode|verification.?code|security.?code/i;
  const CHALLENGE_FRAMES = /challenges\.cloudflare\.com|recaptcha|hcaptcha\.com|arkoselabs|funcaptcha/i;
  const CHALLENGE_TITLES = /just a moment|attention required|verify you are (a )?human|are you a robot|security check/i;
  const CHALLENGE_WIDGETS = '.cf-turnstile, .g-recaptcha, .h-captcha, #challenge-form';
  // Whether the page around this document is of another origin, or none is.
  const embedded = window !== window.top;
  // A frame smaller than this holds nothing to read, such as a tracking pixel.
  const MIN_FRAME = 24;
  const MAX_LABEL = 100;
  const MAX_VALUE = 200;
  const MAX_NEARBY = 80;
  const MAX_OPTIONS = 20;
  const MAX_DESCRIBED = 40;
  const SCROLL_SHARE = 0.8;
  const MIN_SCROLL = 40;
  const SETTLE_CAP = 10000;
  const CHANGES = { subtree: true, childList: true, attributes: true, characterData: true };

  const squash = (text, max) => {
    const flat = (text ?? '').replace(/\s+/g, ' ').trim();
    return flat.length > max ? flat.slice(0, max) : flat;
  };
  // Whole pixels, never -0, which would not read back as an integer.
  const round = (value) => Math.round(value) || 0;
  const styleOf = (element) => (element.ownerDocument.defaultView ?? window).getComputedStyle(element);
  const ariaBool = (element, name) => {
    const value = element.getAttribute(name);
    return value === 'true' ? true : value === 'false' ? false : null;
  };

  function idOf(element) {
    let id = ids.get(element);
    if (!id) {
      id = `e${++next}`;
      ids.set(element, id);
      elements.set(id, new WeakRef(element));
    }
    return id;
  }

  function find(id) {
    const element = elements.get(id)?.deref();
    if (element?.isConnected) return element;
    elements.delete(id);
    return null;
  }

  // The element that scrolls a whole document, which nothing outside a frame can.
  const isDocument = (element) => embedded && element === document.scrollingElement;

  const isFrame = (element) => element.localName === 'iframe' || element.localName === 'frame';

  const boxOf = (element) => (isDocument(element) ? new DOMRect(0, 0, innerWidth, innerHeight) : element.getBoundingClientRect());

  function roleOf(element) {
    if (isDocument(element)) return 'document';
    const explicit = element.getAttribute('role')?.trim().split(/\s+/)[0];
    if (explicit) return explicit;
    switch (element.localName) {
      case 'a':
      case 'area':
        return element.hasAttribute('href') ? 'link' : null;
      case 'button':
      case 'summary':
        return 'button';
      case 'select':
        return element.multiple || element.size > 1 ? 'listbox' : 'combobox';
      case 'textarea':
        return 'textbox';
      case 'option':
        return 'option';
      case 'input':
        return element.type === 'hidden' ? null : INPUT_ROLES[element.type] ?? (element.list ? 'combobox' : 'textbox');
    }
    return element.isContentEditable && !element.parentElement?.isContentEditable ? 'textbox' : null;
  }

  function editable(element) {
    if (element.localName === 'textarea') return !element.readOnly && !element.disabled;
    if (element.localName === 'input') return !VALUELESS.has(element.type) && element.type !== 'range' && element.type !== 'hidden' && !element.readOnly && !element.disabled;
    return element.isContentEditable;
  }

  // The field typing into `element` edits: the element, the editing host it sits in, or the one
  // field a text-role wrapper holds.
  function fieldOf(element) {
    if (element.isContentEditable) {
      let host = element;
      while (host.parentElement?.isContentEditable) host = host.parentElement;
      return host;
    }
    if (editable(element) || !TEXT_ROLES.has(element.getAttribute('role'))) return element;
    const fields = Array.from(element.querySelectorAll(FIELDS)).filter((field) => editable(field) && !field.parentElement?.isContentEditable);
    return fields.length === 1 ? fields[0] : element;
  }

  function secret(element) {
    return element.localName === 'input' && (element.type === 'password' || SECRET.test(`${element.name} ${element.id} ${element.autocomplete}`));
  }

  function labelOf(element) {
    if (isDocument(element)) return squash(document.title, MAX_LABEL);
    const aria = element.getAttribute('aria-label');
    if (aria?.trim()) return squash(aria, MAX_LABEL);
    const by = element.getAttribute('aria-labelledby');
    if (by) {
      const root = element.getRootNode();
      const text = by.split(/\s+/).map((id) => root.getElementById?.(id)?.textContent ?? '').join(' ');
      if (text.trim()) return squash(text, MAX_LABEL);
    }
    if (element.labels?.length) {
      const text = Array.from(element.labels, (label) => label.innerText).join(' ');
      if (text.trim()) return squash(text, MAX_LABEL);
    }
    if (element.localName === 'input' && ['button', 'submit', 'reset'].includes(element.type)) return squash(element.value, MAX_LABEL);
    if (!editable(element) && element.localName !== 'select') {
      const text = squash(element.innerText, MAX_LABEL);
      if (text) return text;
    }
    const named = element.getAttribute('placeholder') || element.getAttribute('title') || element.getAttribute('alt') || element.querySelector?.('img[alt]')?.getAttribute('alt') || element.getAttribute('name');
    return squash(named, MAX_LABEL);
  }

  function valueOf(element) {
    if (element.localName === 'select') return Array.from(element.selectedOptions, (option) => option.label.trim()).join(', ');
    if (element.localName === 'textarea' || (element.localName === 'input' && !VALUELESS.has(element.type))) return element.value.slice(0, MAX_VALUE);
    if (element.isContentEditable) return element.innerText.slice(0, MAX_VALUE);
    return element.getAttribute('aria-valuetext') ?? element.getAttribute('aria-valuenow');
  }

  function checkedOf(element) {
    if (element.localName === 'input' && (element.type === 'checkbox' || element.type === 'radio')) return element.indeterminate ? null : element.checked;
    return ariaBool(element, 'aria-checked');
  }

  function scrollable(element, style) {
    const overflow = style.overflowY;
    const { documentElement, body } = element.ownerDocument;
    if (isDocument(element)) return overflow !== 'hidden' && (!body || styleOf(body).overflowY !== 'hidden') && element.scrollHeight > innerHeight + 1;
    return element !== documentElement && element !== body && (overflow === 'auto' || overflow === 'scroll' || overflow === 'overlay') && element.scrollHeight > element.clientHeight + 1;
  }

  // Whether an element with `role`, styled `style`, under a parent with cursor `parentCursor`, is
  // one a driver acts on.
  function actionable(element, role, style, parentCursor) {
    return ROLES.has(role) || element.hasAttribute('onclick') || (style.cursor === 'pointer' && parentCursor !== 'pointer');
  }

  function opsOf(element, role, interactive, scroll) {
    const disabled = element.disabled === true || element.getAttribute('aria-disabled') === 'true';
    let ops = [];
    if (interactive && !disabled) {
      ops = element.localName === 'select' ? ['select'] : editable(fieldOf(element)) ? TYPE : ROLE_OPS[role] ?? ['click'];
    }
    if (scroll) {
      if (element.scrollTop > 0) ops = [...ops, 'scroll_up'];
      if (element.scrollTop + element.clientHeight < element.scrollHeight - 1) ops = [...ops, 'scroll_down'];
    }
    return { ops, disabled };
  }

  // What shows of the document: its viewport, within the edges `view` that the documents around it
  // leave of it.
  function visible(view) {
    const [left, top, right, bottom] = view ?? [0, 0, innerWidth, innerHeight];
    return { left: Math.max(left, 0), top: Math.max(top, 0), right: Math.min(right, innerWidth), bottom: Math.min(bottom, innerHeight) };
  }

  const inView = (rect, dx, dy, view) => rect.right + dx > view.left && rect.bottom + dy > view.top && rect.left + dx < view.right && rect.top + dy < view.bottom;

  // The element's row, with its box in the document's viewport: `dx` and `dy` are the offsets of
  // the same-origin frame it is in.
  function entry(element, rect, dx, dy, style, parentCursor, view) {
    const role = roleOf(element) ?? 'generic';
    const interactive = actionable(element, role, style, parentCursor);
    const { ops, disabled } = opsOf(element, role, interactive, scrollable(element, style));
    const field = fieldOf(element);
    const hidden = secret(field);
    const row = {
      role,
      label: labelOf(element),
      value: hidden ? null : valueOf(element),
      sensitive: hidden,
      checked: checkedOf(element),
      expanded: element.localName === 'summary' ? !!element.parentElement?.open : ariaBool(element, 'aria-expanded'),
      selected: element.localName === 'option' ? element.selected : ariaBool(element, 'aria-selected'),
      disabled,
      ops,
      bbox: [round(rect.left + dx), round(rect.top + dy), round(rect.width), round(rect.height)],
      in_viewport: inView(rect, dx, dy, view),
      nearby: squash((element.parentElement ?? element.getRootNode().host)?.textContent, MAX_NEARBY),
    };
    if (hidden) row.filled = field.value.length > 0;
    if (element.localName === 'select') {
      row.options = Array.from(element.options).slice(0, MAX_OPTIONS).map((option) => ({ value: option.value, label: squash(option.label, MAX_LABEL), selected: option.selected }));
      if (element.options.length > MAX_OPTIONS) row.options_total = element.options.length;
    }
    return row;
  }

  function shown(element, rect) {
    if (rect.width < 1 || rect.height < 1) return false;
    return element.checkVisibility?.({ opacityProperty: true, visibilityProperty: true, contentVisibilityAuto: true }) ?? true;
  }

  function frameOffset(frame, rect, dx, dy) {
    const style = styleOf(frame);
    return [dx + rect.left + frame.clientLeft + parseFloat(style.paddingLeft), dy + rect.top + frame.clientTop + parseFloat(style.paddingTop)];
  }

  function originOf(src) {
    try {
      return new URL(src).origin;
    } catch {
      return squash(src, MAX_LABEL);
    }
  }

  // What the page lets the agent act on and reads in view, within `config`'s bounds. Every element
  // whose label starts with `config.label` is kept past the bound on elements. Against an earlier
  // observation, scan `config.since` that listed `config.known`, it names the known elements still
  // on the page that it leaves out, and the ones it lists that the page already had then. `frames`
  // are those of another origin that show, for a script of their own to read, except a captcha's:
  // nothing reads what a person has to answer.
  function observe(config) {
    const scan = ++scans;
    const view = visible(config.view);
    const candidates = [];
    const frames = [];
    const unread = [];
    const text = [];
    const parents = new Map();
    let textChars = 0;
    let textLeftOut = 0;
    let scanned = 0;
    let scanCut = false;
    let lastParent = null;

    const readText = (node, dx, dy) => {
      const parent = node.parentElement;
      const value = node.data.replace(/\s+/g, ' ').trim();
      if (!parent || !value) return;
      let block = parents.get(parent);
      if (block === undefined) {
        const rect = parent.getBoundingClientRect();
        block = shown(parent, rect) && inView(rect, dx, dy, view) ? !styleOf(parent).display.startsWith('inline') : null;
        parents.set(parent, block);
      }
      if (block === null || textChars >= config.maxText) {
        textLeftOut += value.length;
        return;
      }
      const piece = value.slice(0, config.maxText - textChars);
      textLeftOut += value.length - piece.length;
      if (text.length) text.push(parent !== lastParent && block ? '\n' : ' ');
      text.push(piece);
      textChars += piece.length;
      lastParent = parent;
    };

    const visit = (node, dx, dy, parentCursor) => {
      for (let child = node.firstChild; child; child = child.nextSibling) {
        if (++scanned > config.maxNodes) {
          scanCut = true;
          return;
        }
        if (child.nodeType === 3) readText(child, dx, dy);
        else if (child.nodeType === 1) readElement(child, dx, dy, parentCursor);
      }
    };

    const readElement = (element, dx, dy, parentCursor) => {
      if (SKIP.has(element.localName) || element.getAttribute('aria-hidden') === 'true' || element.hasAttribute('inert')) return;
      const style = styleOf(element);
      if (style.display === 'none') return;
      const rect = boxOf(element);
      const role = roleOf(element) ?? 'generic';
      if ((actionable(element, role, style, parentCursor) || scrollable(element, style)) && shown(element, rect)) {
        candidates.push({ element, rect, dx, dy, style, parentCursor });
        if (!firstSeen.has(element)) firstSeen.set(element, scan);
      }
      if (isFrame(element)) {
        let inner = null;
        try {
          inner = element.contentDocument;
        } catch {}
        if (inner?.documentElement) visit(inner, ...frameOffset(element, rect, dx, dy), 'auto');
        else if (rect.width >= MIN_FRAME && rect.height >= MIN_FRAME && shown(element, rect) && !captcha(element)) {
          frames.push({ id: idOf(element), origin: originOf(element.src), area: rect.width * rect.height, in_viewport: inView(rect, dx, dy, view) });
        } else if (element.src) unread.push(originOf(element.src));
        return;
      }
      if (element.localName === 'select') return;
      if (element.shadowRoot) visit(element.shadowRoot, dx, dy, style.cursor);
      visit(element, dx, dy, style.cursor);
    };

    const modal = Array.from(document.querySelectorAll(MODALS)).filter((element) => element.getClientRects().length).pop();
    if (!barred()) visit(modal ?? document, 0, 0, 'auto');
    const inViewport = candidates.filter((candidate) => inView(candidate.rect, candidate.dx, candidate.dy, view));
    const kept = new Set(inViewport.slice(0, config.maxElements));
    for (const candidate of candidates) {
      if (kept.size >= config.maxElements) break;
      kept.add(candidate);
    }
    const wanted = config.label?.trim().toLowerCase();
    if (wanted) for (const candidate of candidates) if (labelOf(candidate.element).toLowerCase().startsWith(wanted)) kept.add(candidate);
    const listed = candidates.filter((candidate) => kept.has(candidate));
    const rows = listed.map(({ element, rect, dx, dy, style, parentCursor }) => ({ id: idOf(element), ...entry(element, rect, dx, dy, style, parentCursor, view) }));
    const present = new Set(candidates.map((candidate) => candidate.element));
    const listedNow = new Set(listed.map((candidate) => candidate.element));
    const unlisted = (config.known ?? []).filter((id) => {
      const element = find(id);
      return element && present.has(element) && !listedNow.has(element);
    });
    const seen = config.since == null ? [] : listed.filter((candidate) => firstSeen.get(candidate.element) <= config.since).map((candidate) => idOf(candidate.element));
    const root = document.documentElement;
    return {
      doc,
      url: location.href,
      origin: location.origin,
      title: document.title,
      viewport: { width: innerWidth, height: innerHeight, scroll_x: round(scrollX), scroll_y: round(scrollY), page_width: root.scrollWidth, page_height: root.scrollHeight },
      elements: rows,
      text: text.join(''),
      left_out: { elements: candidates.length - kept.size, text_chars: textLeftOut, frames: [...new Set(unread)], scan_cut: scanCut, behind_modal: !!modal },
      challenge: challenge(),
      frames,
      barred: barred(),
      scan,
      unlisted,
      seen,
    };
  }

  // Whether `element`, or the widget it is part of, is a captcha's.
  const captcha = (element) => (isFrame(element) && CHALLENGE_FRAMES.test(element.src)) || !!element.closest(CHALLENGE_WIDGETS);

  // Whether the document itself is a captcha's.
  const barred = () => embedded && CHALLENGE_FRAMES.test(location.href);

  function challenge() {
    if (barred()) return 'captcha';
    if (CHALLENGE_TITLES.test(document.title)) return 'interstitial';
    const framed = Array.from(document.querySelectorAll('iframe'), (frame) => frame.src).some((src) => CHALLENGE_FRAMES.test(src));
    return framed || document.querySelector(CHALLENGE_WIDGETS) ? 'captcha' : null;
  }

  // The offset of the same-origin frame `element` is in, from the document's viewport.
  function offsetOf(element) {
    let [dx, dy] = [0, 0];
    for (let frame = element.ownerDocument.defaultView?.frameElement; frame; frame = frame.ownerDocument.defaultView?.frameElement) {
      [dx, dy] = frameOffset(frame, frame.getBoundingClientRect(), dx, dy);
    }
    return [dx, dy];
  }

  // The element on top at `x`, `y` of the document's viewport, through open shadow roots and
  // same-origin frames.
  function hitAt(x, y) {
    let [dx, dy] = [0, 0];
    let hit = document.elementFromPoint(x, y);
    for (let depth = 0; hit && depth < 64; depth++) {
      const inner = hit.shadowRoot?.elementFromPoint(x - dx, y - dy);
      if (inner && inner !== hit) {
        hit = inner;
        continue;
      }
      if (isFrame(hit) && hit.contentDocument) {
        [dx, dy] = frameOffset(hit, hit.getBoundingClientRect(), dx, dy);
        const framed = hit.contentDocument.elementFromPoint(x - dx, y - dy);
        if (framed) {
          hit = framed;
          continue;
        }
      }
      break;
    }
    return hit;
  }

  const parentOf = (node) => node.parentNode ?? node.host ?? node.ownerDocument?.defaultView?.frameElement ?? null;

  function within(inner, outer) {
    for (let node = inner; node; node = parentOf(node)) if (node === outer) return true;
    return false;
  }

  // Whether a pointer at `hit` reaches `element`: it is the element, inside it, one of its
  // ancestors, or a label of it.
  function reaches(element, hit) {
    return within(hit, element) || within(element, hit) || (hit.localName === 'label' && hit.control === element);
  }

  function describe(element) {
    const id = ids.get(element);
    const name = element.localName + (element.id ? `#${element.id}` : '') + (element.classList?.length ? `.${element.classList[0]}` : '');
    const label = squash(labelOf(element), MAX_DESCRIBED);
    return { what: `${name}${label ? ` "${label}"` : ''}`, id: id ?? null };
  }

  // What lies over frame element `id` at `x`, `y` of the document's viewport, null when nothing
  // does.
  function covering(id, x, y) {
    const hit = hitAt(x, y);
    return hit && hit === find(id) ? null : hit ? describe(hit) : { what: null, id: null };
  }

  // What a pointer at `x`, `y` of the document's viewport meets: the frame of another origin
  // there, whether it is a captcha's, and the element's role and label.
  function pointed(x, y) {
    const hit = hitAt(x, y);
    if (!hit) return { frame: null, captcha: barred(), role: null, label: null };
    const { documentElement, body } = hit.ownerDocument;
    const label = hit === documentElement || hit === body ? null : labelOf(hit) || null;
    return { frame: isFrame(hit) ? idOf(hit) : null, captcha: barred() || captcha(hit), role: roleOf(hit) ?? hit.localName, label };
  }

  // Resolves with whether a pointer reaches the document at `x`, `y` of its viewport within
  // `limit` ms.
  function reached(x, y, limit) {
    const view = hitAt(x, y)?.ownerDocument.defaultView ?? window;
    return new Promise((resolve) => {
      const done = (arrived) => {
        clearTimeout(timer);
        view.removeEventListener('pointermove', arrive, true);
        resolve(arrived);
      };
      const arrive = () => done(true);
      const timer = setTimeout(() => done(false), limit);
      view.addEventListener('pointermove', arrive, true);
    });
  }

  // Element `id` as it stands now, brought into view when `reveal`: its row, its centre, whether
  // that shows within `edges`, and what covers it, if anything else does.
  function resolve(id, reveal, edges) {
    const element = find(id);
    if (!element) return null;
    const view = visible(edges);
    if (reveal) element.scrollIntoView({ block: 'center', inline: 'center', behavior: 'instant' });
    const [dx, dy] = offsetOf(element);
    const rect = boxOf(element);
    const parent = element.parentElement ?? element.getRootNode().host;
    const row = entry(element, rect, dx, dy, styleOf(element), parent ? styleOf(parent).cursor : 'auto', view);
    const center = [rect.left + dx + rect.width / 2, rect.top + dy + rect.height / 2];
    const hit = hitAt(center[0], center[1]);
    const field = fieldOf(element);
    return {
      id,
      ...row,
      doc,
      url: location.href,
      center,
      shows: center[0] >= view.left && center[1] >= view.top && center[0] < view.right && center[1] < view.bottom,
      covered: hit && !reaches(element, hit) ? describe(hit) : null,
      editable: editable(field),
      rich: field.isContentEditable,
      date: element.localName === 'input' && DATES.has(element.type),
      suggests: row.role === 'combobox' || element.hasAttribute('aria-autocomplete') || !!element.list,
    };
  }

  const focused = (element) => element.getRootNode().activeElement === element;

  // Focuses the field element `id` edits and selects all it holds, so typed text replaces it,
  // false when the field did not take the focus. With `watch`, the next `settle` counts changes
  // outside them from now on.
  function focusForTyping(id, watch) {
    const element = find(id);
    if (!element) return false;
    const field = fieldOf(element);
    field.focus();
    if (!focused(field)) return false;
    if (field.localName === 'input' || field.localName === 'textarea') {
      field.select();
    } else if (field.isContentEditable) {
      const range = field.ownerDocument.createRange();
      range.selectNodeContents(field);
      const selection = field.ownerDocument.getSelection();
      selection.removeAllRanges();
      selection.addRange(range);
    }
    typing?.observer.disconnect();
    typing = null;
    if (watch) {
      const watched = { changed: false };
      const typed = field.contains(element) ? field : element;
      watched.observer = new MutationObserver((records) => {
        if (records.some((record) => !typed.contains(record.target))) {
          watched.changed = true;
          watched.observer.disconnect();
        }
      });
      watched.observer.observe(document, CHANGES);
      typing = watched;
    }
    return true;
  }

  function focus(id) {
    const element = find(id);
    if (!element) return false;
    const field = fieldOf(element);
    field.focus();
    return focused(field);
  }

  // Sets an input Chromium types into only key by key, such as a date, as a user's choice does.
  function setValue(id, value) {
    const element = find(id);
    if (!element) return false;
    element.focus();
    element.value = value;
    element.dispatchEvent(new Event('input', { bubbles: true }));
    element.dispatchEvent(new Event('change', { bubbles: true }));
    return true;
  }

  // Chooses the option of element `id` whose value or label is `wanted`: on a `<select>` as a
  // user's choice does, else the centre of the matching `option` to click. Lists the options
  // when none matches.
  function choose(id, wanted) {
    const element = find(id);
    if (!element) return { missing: true };
    const plain = (text) => squash(text, MAX_LABEL).toLowerCase();
    const target = plain(wanted);
    if (element.localName === 'select') {
      const options = Array.from(element.options);
      const option = options.find((option) => option.value === wanted || option.label.trim() === wanted) ?? options.find((option) => plain(option.label) === target);
      if (!option) return { options: options.slice(0, MAX_OPTIONS).map((option) => squash(option.label, MAX_LABEL)) };
      element.focus();
      element.value = option.value;
      element.dispatchEvent(new Event('input', { bubbles: true }));
      element.dispatchEvent(new Event('change', { bubbles: true }));
      return { chosen: squash(option.label, MAX_LABEL) };
    }
    const owned = (element.getAttribute('aria-controls') ?? element.getAttribute('aria-owns'))?.split(/\s+/)[0];
    const list = (owned && element.getRootNode().getElementById?.(owned)) || element;
    const options = Array.from(list.querySelectorAll('[role="option"]')).filter((option) => option.getClientRects().length);
    const option = options.find((option) => plain(labelOf(option)) === target || option.getAttribute('data-value') === wanted);
    if (!option) return { options: options.slice(0, MAX_OPTIONS).map(labelOf) };
    option.scrollIntoView({ block: 'nearest', behavior: 'instant' });
    const [dx, dy] = offsetOf(option);
    const rect = option.getBoundingClientRect();
    return { chosen: labelOf(option), click: [rect.left + dx + rect.width / 2, rect.top + dy + rect.height / 2] };
  }

  // Scrolls element `id`, or the page when `id` is null, by most of its height.
  function scroll(id, down) {
    const element = id === null ? null : find(id);
    if (id !== null && !element) return null;
    const target = element ?? document.scrollingElement ?? document.documentElement;
    const before = target.scrollTop;
    const step = Math.max(MIN_SCROLL, Math.round((element ? element.clientHeight : innerHeight) * SCROLL_SHARE));
    target.scrollBy({ top: down ? step : -step, behavior: 'instant' });
    return { before: round(before), after: round(target.scrollTop) };
  }

  // Resolves with how the page settled after input: `frames` once two animation frames ran,
  // `changed` once the page changed when `change` asks for that, as when suggestions appear under
  // a field, `quiet` once it was still for `quiet` ms, or `timeout` after `limit` ms.
  function settle(limit, change, quiet) {
    const typed = typing;
    typing?.observer.disconnect();
    typing = null;
    if (change && typed?.changed) return Promise.resolve('changed');
    return new Promise((resolve) => {
      let observer = null;
      let still = null;
      const done = (how) => {
        observer?.disconnect();
        clearTimeout(timer);
        clearTimeout(still);
        resolve(how);
      };
      const timer = setTimeout(() => done('timeout'), Math.min(limit, SETTLE_CAP));
      if (change || quiet) {
        const calm = () => (still = setTimeout(() => done('quiet'), quiet));
        observer = new MutationObserver(() => {
          if (change) return done('changed');
          clearTimeout(still);
          calm();
        });
        observer.observe(document, CHANGES);
        if (quiet) calm();
        return;
      }
      let frames = 0;
      const frame = () => (++frames >= 2 ? done('frames') : requestAnimationFrame(frame));
      requestAnimationFrame(frame);
    });
  }

  // What an observation names the document by, its URL and what it shows of itself.
  const page = () => ({ doc, url: location.href, width: innerWidth, height: innerHeight, scroll_x: round(scrollX), scroll_y: round(scrollY) });

  const isFileInput = (element) => element?.localName === 'input' && element.type === 'file';

  // The file input element `id` is, labels, or alone holds; with `selector`, the first element of
  // the page it matches, shown or not. Else why there is none: 'missing', 'unmatched' or 'other'.
  function fileInput(id, selector) {
    const element = selector === null ? find(id) : document.querySelector(selector);
    if (!element) return selector === null ? 'missing' : 'unmatched';
    if (isFileInput(element)) return element;
    if (selector !== null) return 'other';
    if (isFileInput(element.control)) return element.control;
    const held = element.querySelectorAll('input[type="file"]');
    return held.length === 1 ? held[0] : 'other';
  }

  return { observe, page, element: find, covering, pointed, reached, resolve, focusForTyping, focus, setValue, choose, scroll, settle, challenge, fileInput };
})
