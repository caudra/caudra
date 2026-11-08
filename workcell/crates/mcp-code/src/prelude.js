"use strict";
(() => {
  const g = globalThis;
  const sync = g.__sync;
  const stringify = JSON.stringify;

  const text = (value) => {
    if (typeof value === "string") return value;
    if (value instanceof Error) return value.stack ? `${value.name}: ${value.message}\n${value.stack}` : `${value.name}: ${value.message}`;
    try {
      const json = stringify(value);
      return json === undefined ? String(value) : json;
    } catch (_error) {
      return String(value);
    }
  };
  const print = (stream) => (...values) => {
    sync("print", stringify([stream, values.map(text).join(" ")]));
  };
  Object.defineProperty(g, "console", {
    value: Object.freeze({
      log: print("stdout"),
      info: print("stdout"),
      debug: print("stdout"),
      warn: print("stderr"),
      error: print("stderr"),
    }),
    writable: false,
    enumerable: false,
    configurable: false,
  });

  return (json) => JSON.parse(json);
})()
