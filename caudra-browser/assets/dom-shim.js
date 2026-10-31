// The DOM viewer's helper in the page's own world, where the isolated recorder cannot see in:
// shadow roots made from now on stay open to it, and a value a page script sets fires an event
// the recorder copies.
((valueEvent) => {
  const attachShadow = Element.prototype.attachShadow;
  Element.prototype.attachShadow = function (init) {
    return attachShadow.call(this, Object.assign({}, init, { mode: 'open' }));
  };
  const dispatch = EventTarget.prototype.dispatchEvent;
  const Custom = CustomEvent;
  const watched = [
    [HTMLInputElement.prototype, ['value', 'checked']],
    [HTMLTextAreaElement.prototype, ['value']],
    [HTMLSelectElement.prototype, ['value', 'selectedIndex']],
  ];
  for (const [prototype, properties] of watched) {
    for (const property of properties) {
      const descriptor = Object.getOwnPropertyDescriptor(prototype, property);
      Object.defineProperty(prototype, property, {
        ...descriptor,
        set(value) {
          descriptor.set.call(this, value);
          dispatch.call(this, new Custom(valueEvent));
        },
      });
    }
  }
})(__DOM_SHIM_CONFIG__);
