"use strict";
(() => {
  const g = globalThis;
  const call = g.__call;
  const stringify = JSON.stringify;
  const parse = JSON.parse;

  const isRecord = (value) => typeof value === "object" && value !== null && !Array.isArray(value);
  const absent = (value) => value === undefined || value === null;
  const shown = (value) => {
    if (absent(value)) return "nothing";
    if (typeof value === "function") return "a function";
    return stringify(value) ?? String(value);
  };

  class Refused extends Error {}
  class Returned extends Error {
    constructor(name, expected, value) {
      super(`${name}() must return ${expected}`);
      this.returned = { function: name, expected, got: shown(value) };
    }
  }
  class Lacked extends Error {}

  const refuse = (name, expected, value) => {
    throw new Refused(`${name} must be ${expected}; got ${shown(value)}`);
  };
  const strings = (name, value, expected) => {
    if (!Array.isArray(value) || !value.every((item) => typeof item === "string")) refuse(name, expected, value);
    return value;
  };
  const optional = (name, value, expected) => {
    if (absent(value)) return null;
    if (typeof value !== "string") refuse(name, expected, value);
    return value;
  };

  const LEGEND_KEYS = ["works", "wrong", "fixed"];
  const constants = (mapping) => {
    const out = {};
    if (!absent(mapping.readerActions))
      out.readerActions = strings("readerActions", mapping.readerActions, "an array of action names");
    if (!absent(mapping.regionNames)) {
      const expected = "two names: the contexts', then the progress'";
      out.regionNames = strings("regionNames", mapping.regionNames, expected);
      if (out.regionNames.length !== 2) refuse("regionNames", expected, mapping.regionNames);
    }
    if (!absent(mapping.legend)) {
      const expected = "an object of works, wrong and fixed to words";
      const legend = mapping.legend;
      if (!isRecord(legend) || Object.keys(legend).some((key) => !LEGEND_KEYS.includes(key)))
        refuse("legend", expected, legend);
      out.legend = Object.fromEntries(LEGEND_KEYS.map((key) => [key, optional("legend", legend[key], expected)]));
    }
    if (!absent(mapping.groupColors)) {
      const expected = 'an object from a group name to a color such as "#d6eaf8"';
      const colors = mapping.groupColors;
      if (!isRecord(colors)) refuse("groupColors", expected, colors);
      out.groupColors = Object.entries(colors).map(([group, color]) => [
        group,
        color === "" ? null : optional("groupColors", color, expected),
      ]);
    }
    return out;
  };

  const guard = (vars, paths, label, at = "v") => {
    if (!paths.length || !isRecord(vars)) return vars;
    const missing = new Set();
    const deeper = new Map();
    for (const [key, ...rest] of paths)
      if (!rest.length) missing.add(key);
      else deeper.set(key, [...(deeper.get(key) ?? []), rest]);
    return new Proxy(vars, {
      get(target, key) {
        if (missing.has(key) && !(key in target)) {
          const name = `${at}.${key}`.slice(2);
          throw new Lacked(
            `${label} has no ${name}, and the mapping reads ${at}.${key} on its states. Label states and steps only from what both models have, or test "${key}" in ${at} first.`,
          );
        }
        return deeper.has(key) ? guard(target[key], deeper.get(key), label, `${at}.${key}`) : target[key];
      },
    });
  };

  const serve = async (mapping) => {
    const has = (name) => typeof mapping[name] === "function";
    const models = [];
    let current;
    const labels = {
      state(model, index) {
        const [v, facts] = [model.states[index], model.facts[index]];
        const state = mapping.state(v, facts);
        if (typeof state !== "string") throw new Returned("state", "a string", state);
        const out = { state };
        current = "detail";
        if (has("detail")) out.detail = String(mapping.detail(v, facts));
        current = "group";
        if (has("group")) {
          const group = mapping.group(v, facts);
          if (!absent(group) && typeof group !== "string") throw new Returned("group", "a group name or nothing", group);
          out.group = group ?? "";
        }
        return out;
      },
      step(model, action, from, to) {
        const [before, after] = [model.states[from], model.states[to]];
        const step = has("step") ? mapping.step(action, before, after) : action;
        if (typeof step !== "string") throw new Returned("step", "a string", step);
        current = "timer";
        const seconds = has("timer") ? mapping.timer(action, before, after) : null;
        const timer = absent(seconds) || seconds === "" ? null : seconds;
        if (timer !== null && (typeof timer !== "number" || !Number.isFinite(timer) || timer <= 0))
          throw new Returned("timer", "a number of seconds above 0, or nothing", timer);
        current = "guard";
        const words = has("guard") ? String(mapping.guard(action, before, after) ?? "") : "";
        return { step, timer, guard: words.replace(/[[\]]/g, "").trim() };
      },
      cause(model, index, rule) {
        if (!has("cause")) return { cause: null };
        const said = mapping.cause(model.states[index], model.facts[index], rule);
        return { cause: absent(said) || String(said) === "" ? null : String(said) };
      },
    };
    const answer = (request) => {
      if (request.load) {
        const { states, enabled, settled, lacks, label } = request.load;
        models.push({
          states: states.map((vars) => guard(vars, lacks ?? [], label)),
          facts: enabled.map((actions, index) => ({ enabled: new Set(actions), settled: settled[index] })),
        });
        return { model: models.length - 1 };
      }
      const [kind, args] = Object.entries(request)[0];
      current = kind;
      try {
        return labels[kind](models[args[0]], ...args.slice(1));
      } catch (error) {
        if (error instanceof Lacked) return { lacks: error.message };
        if (error instanceof Returned) return { returned: error.returned };
        const failed = { function: current, message: error instanceof Error ? `${error.name}: ${error.message}` : shown(error) };
        return { failed: { ...failed, stack: String(error?.stack ?? "") } };
      }
    };

    let reply;
    try {
      reply = { functions: ["state", "detail", "step", "guard", "timer", "cause", "group"].filter(has), ...constants(mapping) };
    } catch (error) {
      if (!(error instanceof Refused)) throw error;
      reply = { refused: error.message };
    }
    for (;;) reply = answer(await call("next", stringify(reply)));
  };

  Object.defineProperty(g, "__serve", { value: serve });
  return (json) => parse(json);
})()
