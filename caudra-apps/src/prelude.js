"use strict";
(() => {
  const g = globalThis;
  const call = g.__call;
  const sync = g.__sync;
  const stringify = JSON.stringify;
  const parse = JSON.parse;
  const freeze = Object.freeze;
  const NativeError = Error;

  const bigint = function () {
    throw new TypeError("a BigInt is not JSON; convert it with String() or Number() first");
  };
  Object.defineProperty(BigInt.prototype, "toJSON", { value: bigint, writable: false, configurable: false });

  const failure = (err) => {
    const error = new NativeError(String(err.message));
    error.name = "AppError";
    Object.defineProperty(error, "kind", { value: err.kind, enumerable: true });
    return error;
  };

  // The caller's stack goes first, so a refusal names the line that made the call.
  const host = (name, ...args) => {
    const reply = parse(sync(name, stringify([new NativeError().stack, ...args])));
    if ("err" in reply) throw failure(reply.err);
    return reply.ok;
  };

  const deferred = (run) => {
    try {
      return Promise.resolve(run());
    } catch (error) {
      return Promise.reject(error);
    }
  };

  const data = (value, what) => {
    if (value === undefined) throw new TypeError(`${what} must be JSON data, not undefined`);
    return value;
  };

  const state = freeze({
    get: (key) => deferred(() => host("state_get", key)?.value),
    entry: (key) =>
      deferred(() => {
        const found = host("state_get", key);
        return found === null ? undefined : { key, value: found.value, revision: found.revision };
      }),
    put: (key, value, options) =>
      deferred(() => {
        host("state_put", key, data(value, "a state value"), options?.expect ?? null);
      }),
    delete: (key, options) =>
      deferred(() => {
        host("state_delete", key, options?.expect ?? null);
      }),
    list: (prefix, options) =>
      deferred(() => host("state_list", prefix ?? "", options?.after ?? null, options?.limit ?? null)),
    batch: (ops) =>
      deferred(() => {
        host("state_batch", ops);
      }),
  });

  // A failed request settles after the tool's frames are gone, so it reports where it was made.
  const http = (request) =>
    deferred(() => {
      const stack = new NativeError().stack;
      host("http", request);
      return call("http", "[]").then(undefined, (error) => {
        let reason;
        try {
          reason = parse(error.message);
        } catch {
          reason = { kind: "unavailable", message: String(error.message) };
        }
        const failed = failure(reason);
        failed.stack = stack;
        throw failed;
      });
    });

  const shown = (part) => (part !== null && typeof part === "object" ? stringify(part) : String(part));
  const log = (...parts) => {
    host("log", parts.map(shown).join(" "));
  };
  const now = () => host("now");

  const ctx = freeze({ state, http, log, now });

  Object.defineProperty(g, "__app_run", {
    value: async (tool) => {
      const result = await tool(host("input"), ctx);
      return result === undefined ? null : result;
    },
    writable: false,
    enumerable: false,
    configurable: false,
  });

  return (text) => parse(text);
})()
