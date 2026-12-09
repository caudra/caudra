"use strict";
(() => {
  const g = globalThis;
  const call = g.__call;
  const sync = g.__sync;
  const stringify = JSON.stringify;
  const parse = JSON.parse;
  const freeze = Object.freeze;
  const keys = Object.keys;
  const hasOwn = Object.hasOwn;
  const NativeError = Error;
  const OPEN = "\uE000";
  const OPEN_JSON = "\uE002";
  const HANDLE = "$u";
  const secret = {};

  const bigint = function () {
    throw new TypeError("a BigInt cannot be passed as JSON; convert it with String() or Number() first");
  };
  Object.defineProperty(BigInt.prototype, "toJSON", { value: bigint, writable: false, configurable: false });

  let wrap;
  const isHandle = (value) =>
    value !== null && typeof value === "object" && !Array.isArray(value) &&
    hasOwn(value, HANDLE) && typeof value[HANDLE] === "string" && keys(value).length === 1;
  const revive = (text) => parse(text, (_, value) => (isHandle(value) ? wrap(value[HANDLE]) : value));

  const failure = (err) => {
    const error = new NativeError(String(err.message));
    error.name = "HookError";
    Object.defineProperty(error, "kind", { value: err.kind, enumerable: true });
    return error;
  };

  const syncJson = (name, args) => {
    const reply = revive(sync(name, stringify(args)));
    if ("err" in reply) throw failure(reply.err);
    return reply.ok;
  };

  // The script's frames are gone once a call settles, so a failed call reports where it was made.
  const callerStack = () => new NativeError().stack;
  const host = (name, args, stack) =>
    call(name, stringify(args)).then(undefined, (error) => {
      const failed = failure(syncJson("failure", [error.message]));
      failed.stack = stack;
      throw failed;
    });

  const deferred = (prepare) => {
    try {
      return prepare();
    } catch (error) {
      return Promise.reject(error);
    }
  };

  // A host function keeps its name, so a stack frame names the call the script made.
  const define = (name, value) => {
    if (typeof value === "function") Object.defineProperty(value, "name", { value: name });
    Object.defineProperty(g, name, { value, writable: false, enumerable: false, configurable: false });
  };

  const deepFreeze = (value) => {
    if (value !== null && typeof value === "object" && !(value instanceof Untrusted)) {
      for (const item of Object.values(value)) deepFreeze(item);
      freeze(value);
    }
    return value;
  };

  class Untrusted {
    #token;

    constructor(token, key) {
      if (key !== secret) throw new TypeError("Untrusted values come from the host; a script cannot make one");
      this.#token = token;
      freeze(this);
    }

    #op(method, ...args) {
      return syncJson("untrusted", [this.#token, method, ...args]);
    }

    toString() { return this.#token; }
    valueOf() { return this.#token; }
    toJSON() { return this.#token; }
    [Symbol.toPrimitive]() { return this.#token; }
    get length() { return this.#op("length"); }
    isEmpty() { return this.#op("isEmpty"); }
    equals(other) { return this.#op("equals", other ?? null); }
    contains(needle) { return this.#op("contains", needle); }
    has(key) { return this.#op("has", key); }
    startsWith(prefix) { return this.#op("startsWith", prefix); }
    endsWith(suffix) { return this.#op("endsWith", suffix); }
    indexOf(needle) { return this.#op("indexOf", needle); }
    matches(pattern) { return this.#op("matches", pattern); }
    oneOf(choices) { return this.#op("oneOf", choices); }
    parseInt() { return this.#op("parseInt"); }
    parseFloat() { return this.#op("parseFloat"); }
    parseJson() { return this.#op("parseJson"); }
    number() { return this.#op("number"); }
    bool() { return this.#op("bool"); }
    isNull() { return this.#op("isNull"); }
    kind() { return this.#op("kind"); }
    trim() { return this.#op("trim"); }
    toLowerCase() { return this.#op("toLowerCase"); }
    toUpperCase() { return this.#op("toUpperCase"); }
    slice(start, end) { return this.#op("slice", start ?? 0, end ?? null); }
    replace(from, to) { return this.#op("replace", from, to); }
    split(separator) { return this.#op("split", separator); }
    get(key) { return this.#op("get", key); }
    at(index) { return this.#op("at", index); }
    keys() { return this.#op("keys"); }
    [Symbol.iterator]() { return this.#op("items")[Symbol.iterator](); }
  }
  wrap = (token) => new Untrusted(token, secret);
  freeze(Untrusted.prototype);
  freeze(Untrusted);
  define("Untrusted", Untrusted);

  Object.defineProperty(JSON, "stringify", {
    value: (...args) => {
      const text = stringify(...args);
      return typeof text === "string" ? text.replaceAll(OPEN, OPEN_JSON) : text;
    },
    writable: false,
    configurable: false,
  });
  Object.defineProperty(JSON, "parse", {
    value: (text, reviver) => parse(typeof text === "string" ? text.replaceAll(OPEN_JSON, OPEN) : text, reviver),
    writable: false,
    configurable: false,
  });
  freeze(JSON);

  let inputs;
  let state;
  Object.defineProperty(g, "__inputs", {
    get: () => (inputs ??= deepFreeze(syncJson("inputs", []))),
    enumerable: false,
    configurable: false,
  });
  Object.defineProperty(g, "state", {
    get: () => (state ??= syncJson("state", [])),
    enumerable: false,
    configurable: false,
  });

  const action = (name, args) =>
    deferred(() => {
      const stack = callerStack();
      const receipt = syncJson("check", [name, stack, ...args]);
      return host(name, [receipt], stack);
    });
  const ending = (kind) => (reason) => {
    syncJson("end", [kind, callerStack(), reason ?? null, g.state]);
    throw new NativeError(`${kind}() did not end the firing`);
  };

  define("message", (text, options) => action("message", [text, options ?? null]));
  define("set_goal", (condition, options) => action("set_goal", [condition, options ?? null]));
  define("notify", (text) => action("notify", [text]));
  const shown = (part) =>
    part !== null && typeof part === "object" && !(part instanceof Untrusted) ? stringify(part) : String(part);
  define("log", (...parts) => action("log", [parts.map(shown).join(" ")]));
  define("git_compare", (base) => action("git_compare", [base]));
  define("decide", (input, questions, options) => action("decide", [input, questions, options ?? null]));
  define("rerank", (query, candidates, options) => action("rerank", [query, candidates, options ?? null]));
  define("now", () => syncJson("now", []));
  define("skip", ending("skip"));
  define("done", ending("done"));

  return (json) => syncJson("adopt", [json]);
})()
