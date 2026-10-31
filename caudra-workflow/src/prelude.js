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
    throw new TypeError("a BigInt cannot be passed as JSON; convert it with String() or Number() first");
  };
  Object.defineProperty(BigInt.prototype, "toJSON", { value: bigint, writable: false, configurable: false });

  const named = (error) => {
    const match = /^((?:[A-Z][A-Za-z]*)?Error): /.exec(error.message);
    if (match) {
      error.name = match[1];
      error.message = error.message.slice(match[0].length);
    }
    return error;
  };

  const syncJson = (name, args) => {
    const reply = parse(sync(name, stringify(args)));
    if ("err" in reply) throw named(new NativeError(reply.err));
    return reply.ok;
  };

  // The script's frames are gone once a call settles, so a failed call reports where it was made.
  const host = (name, args, stack) => call(name, stringify(args)).then(undefined, (error) => {
    const failed = named(error);
    failed.stack = stack;
    throw failed;
  });

  const deferred = (prepare) => {
    try {
      return prepare(new NativeError().stack);
    } catch (error) {
      return Promise.reject(error);
    }
  };

  // A host function keeps its name, so a stack frame names the call the script made.
  const define = (name, value) => {
    if (typeof value === "function") Object.defineProperty(value, "name", { value: name });
    Object.defineProperty(g, name, { value, writable: false, enumerable: false, configurable: false });
  };

  let issued = 0;
  let launchArgs;

  Object.defineProperty(g, "args", {
    get: () => (launchArgs ??= freeze(syncJson("args", []))),
    enumerable: false,
    configurable: false,
  });
  define("phase", (title) => {
    syncJson("phase", [String(title)]);
  });
  define("log", (...parts) => {
    syncJson("log", [parts.map((part) => (typeof part === "string" ? part : stringify(part) ?? String(part))).join(" ")]);
  });
  define("budget", () => {
    const limit = syncJson("budget", []);
    return freeze({ issued, limit, remaining: Math.max(limit - issued, 0) });
  });
  define("pause", (kind, message) => {
    syncJson("pause", [kind, message]);
  });
  define("agent", (prompt, options) =>
    deferred((stack) => {
      const request = syncJson("agent", [prompt, options ?? {}]);
      issued += 1;
      return host("agent", [request], stack);
    }));
  define("decide", (input, questions, options) =>
    deferred((stack) => {
      const request = syncJson("decision", [input, questions, options ?? {}]);
      return host("decide", [request], stack).then((result) => syncJson("answers", [questions, result]));
    }));
  define("rerank", (query, candidates, options) =>
    deferred(async (stack) => {
      const plan = syncJson("rerank", [query, candidates, options ?? {}]);
      const results = [];
      for (const [index, request] of plan.batches.entries()) {
        results.push(await host("decide", [request, { batch: index + 1, of: plan.batches.length, candidates: plan.candidates }], stack));
      }
      return syncJson("ranked", [plan, results]);
    }));
  define("write_scratch_file", (name, content) =>
    deferred((stack) => host("write_scratch_file", [String(name), String(content)], stack)));

  return (json) => parse(json);
})()
