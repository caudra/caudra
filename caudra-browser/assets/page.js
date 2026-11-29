// Runs in an isolated world of every page the built-in browser shows. It reports the selected
// text, for the viewer's copy event, the options of a `<select>` the user clicks, which Chromium
// draws outside the screencast, and title changes, which Chromium announces only on navigation.
// Only the top document reports its title: a frame's, such as the blank one the DOM recorder
// makes, is not the tab's.
(() => {
  const sendSelection = globalThis.__caudraSelection;
  const sendPicker = globalThis.__caudraPicker;
  const sendTitle = globalThis.__caudraTitle;
  if (!sendSelection || !sendPicker || !sendTitle) return;
  const MAX_SELECTION = 100000;
  const MAX_TITLE = 1000;
  let title = null;
  const reportTitle = () => {
    if (document.title === title) return;
    title = document.title;
    sendTitle(title.slice(0, MAX_TITLE));
  };
  const watchTitle = () => {
    reportTitle();
    if (document.head) {
      new MutationObserver(reportTitle).observe(document.head, { subtree: true, childList: true, characterData: true });
    }
  };
  if (window === window.top) {
    if (document.readyState === 'loading') {
      document.addEventListener('DOMContentLoaded', watchTitle, { once: true });
    } else {
      watchTitle();
    }
  }
  let last = '';
  const selected = () => {
    const el = document.activeElement;
    if (el && (el.tagName === 'INPUT' || el.tagName === 'TEXTAREA') && typeof el.selectionStart === 'number') {
      return el.value.slice(el.selectionStart, el.selectionEnd);
    }
    return String(document.getSelection() || '');
  };
  document.addEventListener('selectionchange', () => {
    const text = selected().slice(0, MAX_SELECTION);
    if (text !== last) {
      last = text;
      sendSelection(text);
    }
  }, true);
  document.addEventListener('mousedown', event => {
    const select = event.target instanceof Element && event.target.closest('select');
    if (!select || select.multiple || select.size > 1 || select.disabled) return;
    event.preventDefault();
    select.focus();
    const rect = select.getBoundingClientRect();
    sendPicker(JSON.stringify({
      selected: select.selectedIndex,
      rect: [rect.x, rect.y, rect.width, rect.height],
      options: [...select.options].map(option => ({
        label: option.label,
        disabled: option.disabled,
        group: option.parentElement.tagName === 'OPTGROUP' ? option.parentElement.label : null,
      })),
    }));
  }, true);
})();
