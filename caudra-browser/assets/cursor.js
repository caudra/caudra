function cursorAt(x, y) {
  const TEXT_INPUTS = new Set(['text', 'search', 'url', 'tel', 'email', 'password', 'number']);
  let element = document.elementFromPoint(x, y);
  while (element?.shadowRoot) {
    const inner = element.shadowRoot.elementFromPoint(x, y);
    if (!inner || inner === element) break;
    element = inner;
  }
  if (!element) return null;
  const style = getComputedStyle(element);
  return { cursor: style.cursor, text: style.cursor === 'auto' && overText() };

  function overText() {
    if (element.localName === 'textarea') return !element.disabled;
    if (element.localName === 'input') return TEXT_INPUTS.has(element.type) && !element.disabled;
    if (element.isContentEditable) return true;
    if (style.userSelect === 'none') return false;
    const node = document.caretPositionFromPoint
      ? document.caretPositionFromPoint(x, y)?.offsetNode
      : document.caretRangeFromPoint?.(x, y)?.startContainer;
    if (node?.nodeType !== Node.TEXT_NODE || !/\S/.test(node.data)) return false;
    const range = document.createRange();
    range.selectNodeContents(node);
    return [...range.getClientRects()].some(
      (box) => x >= box.left && x <= box.right && y >= box.top && y <= box.bottom,
    );
  }
}
