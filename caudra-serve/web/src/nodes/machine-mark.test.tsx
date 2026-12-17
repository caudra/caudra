import { expect, test } from "bun:test"
import { renderToStaticMarkup } from "react-dom/server"

import { SELF_NODE } from "@/lib/node"
import { createAppStore, StoreContext } from "@/store"
import { testNodeId } from "@/test/ids"
import { machineCue, MachineMark, saveMark } from "#web/nodes/machine-mark"

const MACHINES = Array.from({ length: 12 }, (_, index) => testNodeId(`machine-${index}`))

test("a node id keeps its mark", () => {
  expect(machineCue(MACHINES[0], false)).toEqual(machineCue(MACHINES[0], false))
})

test("the server's machine has one mark of its own, without a hue", () => {
  expect(machineCue(SELF_NODE, true)).toEqual({ shape: "home", hue: null })
  expect(machineCue(MACHINES[0], true)).toEqual(machineCue(SELF_NODE, true))
  expect(MACHINES.map((node) => machineCue(node, false).shape)).not.toContain("home")
})

test("other machines vary by shape, not only by hue", () => {
  expect(new Set(MACHINES.map((node) => machineCue(node, false).shape)).size).toBeGreaterThan(2)
  expect(new Set(MACHINES.map((node) => JSON.stringify(machineCue(node, false)))).size).toBeGreaterThan(MACHINES.length / 2)
})

function marks() {
  const store = createAppStore({
    fetch: () => new Promise(() => undefined),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: queueMicrotask,
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  return renderToStaticMarkup(<StoreContext value={store}><MachineMark node={SELF_NODE} /><MachineMark node={MACHINES[0]} /></StoreContext>)
}

test("the mark is hidden from assistive technology and local by default only for the server's node", () => {
  const markup = marks()

  expect(markup).toContain('aria-hidden="true"')
  expect(markup).toContain('data-machine="local"')
  expect(markup).toContain('data-machine="remote"')
  expect(markup).toContain("--machine-hue")
})

test("overrides follow one machine, with independent automatic icon and color", () => {
  const original = marks()
  try {
    saveMark(MACHINES[0], { color: "Gray" })
    expect(marks()).not.toContain("--machine-hue")
    expect(marks()).toContain(`data-shape="${machineCue(MACHINES[0], false).shape}"`)
    saveMark(MACHINES[0], { shape: "star" })
    expect(marks()).toContain(`--machine-hue:${machineCue(MACHINES[0], false).hue}`)
    expect(marks()).toContain('data-shape="home"')
    expect(marks()).toContain('data-shape="star"')
  } finally {
    saveMark(MACHINES[0], {})
  }
  expect(marks()).toBe(original)
})
