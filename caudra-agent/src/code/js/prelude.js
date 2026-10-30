"use strict";
(() => {
  const g = globalThis;
  const call = g.__call;
  const sync = g.__sync;
  const stringify = JSON.stringify;
  const parse = JSON.parse;
  const freeze = Object.freeze;

  const bigint = function () {
    throw new TypeError("a BigInt cannot be passed as JSON; convert it with String() or Number() first");
  };
  Object.defineProperty(BigInt.prototype, "toJSON", { value: bigint, writable: false, configurable: false });

  const syncJson = (name, args) => {
    const reply = parse(sync(name, stringify(args)));
    if ("err" in reply) throw new Error(reply.err);
    return reply.ok;
  };

  const named = (error) => {
    const match = /^((?:[A-Z][A-Za-z]*)?Error): /.exec(error.message);
    if (match) {
      error.name = match[1];
      error.message = error.message.slice(match[0].length);
    }
    throw error;
  };

  const host = (name, args) => {
    let json;
    try {
      json = stringify(args);
    } catch (error) {
      return Promise.reject(new TypeError(`the arguments of ${name}() are not JSON: ${error.message}`));
    }
    return call(name, json).then(undefined, named);
  };

  const define = (name, value) =>
    Object.defineProperty(g, name, { value, writable: false, enumerable: false, configurable: false });

  const namespace = (name) =>
    freeze(new Proxy(Object.create(null), {
      get(_target, member) {
        if (typeof member !== "string" || member === "then" || member === "toJSON") return undefined;
        return (...args) => host(`${name}.${member}`, args);
      },
      has: (_target, member) => typeof member === "string",
      set: () => false,
      defineProperty: () => false,
      deleteProperty: () => false,
    }));

  let names;
  const namespaces = new Map();
  const resolve = (name) => {
    if (typeof name !== "string") return undefined;
    names ??= new Set(syncJson("namespaces", []));
    if (!names.has(name)) return undefined;
    if (!namespaces.has(name)) namespaces.set(name, namespace(name));
    return namespaces.get(name);
  };
  Object.setPrototypeOf(g, new Proxy(Object.getPrototypeOf(g), {
    has: (target, name) => resolve(name) !== undefined || Reflect.has(target, name),
    get: (target, name, receiver) => {
      const found = resolve(name);
      if (found !== undefined) return found;
      if (typeof name !== "string" || name === "then" || name === "toJSON" || Reflect.has(target, name)) {
        return Reflect.get(target, name, receiver);
      }
      throw new ReferenceError(
        `${name} is not defined; the host namespaces are ${[...names].join(", ")}, beside help, store, load and console`,
      );
    },
  }));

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
  const print = (stream) => (...values) => syncJson("print", [stream, values.map(text).join(" ")]);
  define("console", freeze({
    log: print("log"),
    info: print("info"),
    debug: print("debug"),
    warn: print("warn"),
    error: print("error"),
  }));
  define("help", (...args) => host("help", args));
  define("store", (key, value) => {
    if (typeof key !== "string") throw new TypeError("store() takes a string key");
    let json;
    try {
      json = stringify(value);
    } catch (error) {
      throw new TypeError(`store("${key}") needs a JSON value: ${error.message}`);
    }
    syncJson("store", [key, json === undefined ? null : json]);
  });
  define("load", (key) => {
    if (typeof key !== "string") throw new TypeError("load() takes a string key");
    const json = syncJson("load", [key]);
    return json === null ? undefined : parse(json);
  });

  return (json) => parse(json);
})()
