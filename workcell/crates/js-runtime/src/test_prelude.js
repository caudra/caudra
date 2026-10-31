"use strict";
(() => {
  const g = globalThis;
  const call = g.__call;
  const sync = g.__sync;

  const syncJson = (name, ...args) => {
    const reply = JSON.parse(sync(name, JSON.stringify(args)));
    if ("err" in reply) throw new Error(reply.err);
    return reply.ok;
  };

  class Untrusted {
    #id;
    constructor(id) { this.#id = id; }
    [Symbol.toPrimitive](hint) {
      if (hint === "number") throw new TypeError("untrusted value: use .parseInt()");
      return "\uE000" + this.#id + "\uE001";
    }
    toJSON() { return this[Symbol.toPrimitive]("string"); }
    equals(text) { return syncJson("untrusted.equals", this.#id, String(text)); }
    get length() { return syncJson("untrusted.length", this.#id); }
  }
  Object.freeze(Untrusted.prototype);
  Object.freeze(Untrusted);

  const define = (name, value) =>
    Object.defineProperty(g, name, { value, writable: false, enumerable: false, configurable: false });
  define("Untrusted", Untrusted);
  define("host", (name, ...args) => call(name, JSON.stringify(args)));
  define("sink", (text) => syncJson("sink", String(text)));
  define("log", (...parts) => syncJson("log", parts.map(String).join(" ")));
  define("skip", () => syncJson("skip"));

  const revive = (_key, value) =>
    value !== null && typeof value === "object" && typeof value.$untrusted === "number"
      ? new Untrusted(value.$untrusted)
      : value;
  return (json) => JSON.parse(json, revive);
})()
