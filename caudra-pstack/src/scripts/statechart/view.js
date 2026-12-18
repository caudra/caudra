"use strict";
(() => {
  const g = globalThis;
  const call = g.__call;
  const stringify = JSON.stringify;
  const parse = JSON.parse;

  const EXPORTS = ["state", "step", "group", "colors", "title"];
  const COLORS = ["blue", "orange", "purple", "yellow", "teal", "tan", "pink"];
  const LABEL_SLIP = /\bundefined\b|\bNaN\b|\[object Object\]/;

  const list = (items, and = "and") =>
    items.length < 2 ? items.join("") : `${items.slice(0, -1).join(", ")} ${and} ${items.at(-1)}`;
  const literal = (value) => {
    if (typeof value === "function") return "[Function]";
    if (typeof value === "symbol") return String(value);
    return stringify(value) ?? String(value);
  };
  const isRecord = (value) => typeof value === "object" && value !== null && !Array.isArray(value);
  const isPlainObject = (value) => {
    if (!isRecord(value)) return false;
    const proto = Object.getPrototypeOf(value);
    return proto === Object.prototype || proto === null;
  };
  const isLabel = (label) => typeof label === "string" && label !== "" && !LABEL_SLIP.test(label);

  class Refused extends Error {}

  const exportsOf = (view) => {
    const extra = Object.keys(view).filter((name) => !EXPORTS.includes(name));
    if (extra.length)
      throw new Refused(
        `The view exports ${list(extra)}, which the command does not read. Export only ${list(EXPORTS)}.`,
      );
    const wrong = [];
    const kinds = [
      ["state", "a function", (v) => typeof v === "function"],
      ["step", "a function", (v) => typeof v === "function"],
      ["group", "a function", (v) => typeof v === "function"],
      ["colors", "a plain object", isPlainObject],
      ["title", "a string", (v) => typeof v === "string"],
    ];
    for (const [name, kind, fits] of kinds)
      if (view[name] !== undefined && !fits(view[name])) wrong.push(`${name} must be ${kind}`);
    if (wrong.length) throw new Refused(`The view's ${list(wrong)}.`);
    if (view.group !== undefined && view.colors === undefined)
      throw new Refused("The view exports group() but no colors. Give each group a color in colors.");
    const colors = [];
    const bad = [];
    for (const [name, color] of Object.entries(view.colors ?? {})) {
      if (typeof color === "string" && COLORS.includes(color)) colors.push([name, color]);
      else bad.push(`${stringify(name)} the color ${literal(color)}`);
    }
    if (bad.length)
      throw new Refused(`The view's colors give ${list(bad)}. Give each group ${list(COLORS, "or")}.`);
    return {
      functions: ["state", "step", "group"].filter((name) => typeof view[name] === "function"),
      colors,
      title: view.title ?? null,
    };
  };

  const shapeOf = (shape) => {
    const path = (value) => {
      const labels = [value].flat();
      if (!labels.length || !labels.every(isLabel)) return undefined;
      return labels;
    };
    const regions = isRecord(shape) ? Object.entries(shape) : [["", shape]];
    if (!regions.length) return undefined;
    const pairs = [];
    for (const [name, value] of regions) {
      const labels = path(value);
      if (!labels) return undefined;
      pairs.push([name, labels]);
    }
    return pairs;
  };

  const serve = async (view) => {
    let states = [];
    let current;
    const colors = new Set();
    const answers = {
      load(vars) {
        states = vars;
        return { loaded: states.length };
      },
      state(index) {
        current = "state";
        const shape = view.state(states[index]);
        const pairs = shapeOf(shape);
        return pairs ? { shape: pairs } : { bad: stringify(shape) ?? "undefined" };
      },
      group(index) {
        current = "group";
        const group = view.group(states[index]);
        if (group === undefined) return { group: [] };
        const name = typeof group === "symbol" ? group : String(group);
        if (!colors.has(name)) return { bad: literal(group) };
        return { group: [name] };
      },
      step([action, from, to]) {
        current = "step";
        const label = view.step(action, states[from], states[to]);
        if (label === null) return { label: [] };
        if (isLabel(label)) return { label: [label] };
        return { bad: stringify(label) ?? "undefined" };
      },
    };
    const answer = (request) => {
      const [kind, args] = Object.entries(request)[0];
      current = kind;
      try {
        return answers[kind](args);
      } catch (error) {
        const message = error instanceof Error ? `${error.name}: ${error.message}` : literal(error);
        return { failed: { function: current, message, stack: String(error?.stack ?? "") } };
      }
    };

    let reply;
    try {
      reply = exportsOf(view);
      for (const [name] of reply.colors) colors.add(name);
    } catch (error) {
      if (!(error instanceof Refused)) throw error;
      reply = { refused: error.message };
    }
    for (;;) reply = answer(await call("next", stringify(reply)));
  };

  Object.defineProperty(g, "__serve", { value: serve });
  return (json) => parse(json);
})()
