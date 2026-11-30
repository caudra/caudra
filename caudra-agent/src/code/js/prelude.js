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

  const thenable = (value) =>
    value !== null && (typeof value === "object" || typeof value === "function") && typeof value.then === "function";
  const refusals = new WeakSet();
  // JSON.stringify would turn a Promise into `{}` and drop a function. `subject(holder, key)` names
  // where the refused value sits.
  const encode = (value, subject, functions) =>
    stringify(value, function (key, item) {
      const promise = thenable(item);
      if (!promise && !(functions && typeof item === "function")) return item;
      const what = promise ? "a Promise; did you forget await?" : "a function, which cannot cross as JSON";
      const error = new TypeError(`${subject(this, key)} is ${what}`);
      refusals.add(error);
      throw error;
    });

  // The milliseconds of each `withTimeout()` running now, the innermost last and never above the
  // ones around it, and how many host calls the snippet started.
  const timeouts = [];
  let started = 0;
  const host = (name, args) => {
    started += 1;
    let json;
    try {
      const argument = (holder, key) => (holder === args ? `argument ${Number(key) + 1}` : `argument \`${key}\``);
      json = encode({ args, timeout_ms: timeouts.at(-1) }, (holder, key) => `${argument(holder, key)} of ${name}()`, true);
    } catch (error) {
      return Promise.reject(refusals.has(error) ? error : new TypeError(`the arguments of ${name}() are not JSON: ${error.message}`));
    }
    return call(name, json);
  };

  const constructors = new Map([Error, TypeError, RangeError, ReferenceError].map((kind) => [kind.name, kind]));
  const attach = (error, name, value) =>
    Object.defineProperty(error, name, { value, enumerable: true, writable: false, configurable: false });
  const reject = (json) => {
    const { name, message, code, suggestions } = parse(json);
    const error = new (constructors.get(name) ?? Error)(message);
    if (!constructors.has(name)) error.name = name;
    if (code !== undefined) attach(error, "code", code);
    if (suggestions !== undefined) attach(error, "suggestions", freeze(suggestions));
    return error;
  };

  const describe = (thrown) => {
    if (!(thrown instanceof Error)) return stringify({ name: "Error", message: text(thrown) });
    const { name, message, stack, code, suggestions } = thrown;
    return stringify({
      name: String(name),
      message: String(message),
      stack: typeof stack === "string" && stack !== "" ? stack : undefined,
      code: typeof code === "string" ? code : undefined,
      suggestions: Array.isArray(suggestions) && suggestions.every((item) => typeof item === "string") ? suggestions : undefined,
    });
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
        `${name} is not defined; the host namespaces are ${[...names].join(", ")}, beside help, withTimeout, store, load and console`,
      );
    },
  }));

  const text = (value) => {
    if (typeof value === "string") return value;
    if (value instanceof Error) {
      const head = typeof value.code === "string" ? `${value.name} (${value.code}): ${value.message}` : `${value.name}: ${value.message}`;
      return value.stack ? `${head}\n${value.stack}` : head;
    }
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
  define("withTimeout", (seconds, start) => {
    if (!Number.isFinite(seconds) || seconds <= 0) {
      throw new TypeError("withTimeout() takes a number of seconds greater than 0");
    }
    const milliseconds = Math.min(Math.ceil(seconds * 1000), timeouts.at(-1) ?? Number.MAX_SAFE_INTEGER);
    const before = started;
    timeouts.push(milliseconds);
    let result;
    try {
      result = start();
    } finally {
      timeouts.pop();
    }
    if (started === before) {
      throw new TypeError(
        "withTimeout() times only the calls its function starts before its first await, and this one started none",
      );
    }
    return result;
  });
  define("store", (key, value) => {
    if (typeof key !== "string") throw new TypeError("store() takes a string key");
    let json;
    try {
      const target = `the value of store("${key}")`;
      json = encode(value, (_holder, member) => (member === "" ? target : `\`${member}\` in ${target}`), true);
    } catch (error) {
      throw refusals.has(error) ? error : new TypeError(`store("${key}") needs a JSON value: ${error.message}`);
    }
    syncJson("store", [key, json === undefined ? null : json]);
  });
  define("load", (key) => {
    if (typeof key !== "string") throw new TypeError("load() takes a string key");
    const json = syncJson("load", [key]);
    return json === null ? undefined : parse(json);
  });

  const decode = (json) => parse(json);
  decode.reject = reject;
  decode.result = (value) => encode(value, (_holder, key) => (key === "" ? "the result" : `\`${key}\` in the result`), false);
  decode.describe = describe;
  return decode;
})()
