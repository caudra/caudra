/**
 * Expo's DOM WebView leaves DOM storage off, so `window.localStorage` is null there and the
 * web widgets' settings hooks throw. Give them a store that lives as long as the WebView.
 */
function memoryStorage(): Storage {
  const values = new Map<string, string>()
  return {
    get length() {
      return values.size
    },
    key: (index) => [...values.keys()][index] ?? null,
    getItem: (key) => values.get(key) ?? null,
    setItem: (key, value) => void values.set(key, String(value)),
    removeItem: (key) => void values.delete(key),
    clear: () => values.clear(),
  }
}

if (!globalThis.localStorage) {
  Object.defineProperty(globalThis, "localStorage", { value: memoryStorage(), configurable: true })
}
