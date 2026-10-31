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
    if ("err" in reply) throw named(new Error(reply.err));
    return reply.ok;
  };

  const host = (name, args) => call(name, stringify(args)).then(undefined, (error) => {
    throw named(error);
  });

  const deferred = (prepare) => {
    try {
      return prepare();
    } catch (error) {
      return Promise.reject(error);
    }
  };

  const define = (name, value) =>
    Object.defineProperty(g, name, { value, writable: false, enumerable: false, configurable: false });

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
    deferred(() => {
      const request = syncJson("agent", [prompt, options ?? {}]);
      issued += 1;
      return host("agent", [request]);
    }));
  define("decide", (input, questions, options) =>
    deferred(() => {
      const request = syncJson("decision", [input, questions, options ?? {}]);
      return host("decide", [request]).then((result) => syncJson("answers", [questions, result]));
    }));
  define("rerank", (query, candidates, options) =>
    deferred(async () => {
      const plan = syncJson("rerank", [query, candidates, options ?? {}]);
      const results = [];
      for (const [index, request] of plan.batches.entries()) {
        results.push(await host("decide", [request, { batch: index + 1, of: plan.batches.length, candidates: plan.candidates }]));
      }
      return syncJson("ranked", [plan, results]);
    }));
  define("write_scratch_file", (name, content) =>
    deferred(() => host("write_scratch_file", [String(name), String(content)])));

  return (json) => parse(json);
})()
