import { afterEach, expect, mock, spyOn, test } from "bun:test"
import { Text } from "@codemirror/state"
import { EditorView } from "@codemirror/view"
import type { Highlighter } from "@lezer/highlight"

import { metrics, paintUnified, type Handlers, type Metrics } from "#web/diff/editor"
import { diffModel, fallbackStructure, unifiedLayout, type DiffModel } from "#web/diff/model"

const BLOCKS = 40
const METRICS: Metrics = { lineHeight: 20, separator: 32, fold: 32, wrap: null }

const READ = "read"
const WRITE = "write"

/** Logs, in order, each read of the page's style or layout and each change to the page. */
function pageAccess() {
  const log: string[] = []
  const written = (node: Node) => { if (node.isConnected) log.push(WRITE) }
  const computed = window.getComputedStyle.bind(window)
  const clientWidth = Object.getOwnPropertyDescriptor(HTMLElement.prototype, "clientWidth")!
  const box = Element.prototype.getBoundingClientRect
  spyOn(window, "getComputedStyle").mockImplementation(element => new Proxy(computed(element), {
    get(style, key) { log.push(READ); return Reflect.get(style, key) },
  }))
  for (const name of ["append", "appendChild"] as const) {
    const add = Element.prototype[name] as (this: Element, ...nodes: unknown[]) => unknown
    spyOn(Element.prototype, name).mockImplementation(function (this: Element, ...nodes: unknown[]) { written(this); return add.apply(this, nodes) } as never)
  }
  const remove = Element.prototype.remove
  spyOn(Element.prototype, "remove").mockImplementation(function (this: Element) { written(this); remove.call(this) })
  spyOn(Element.prototype, "getBoundingClientRect").mockImplementation(function (this: Element) { log.push(READ); return box.call(this) })
  Object.defineProperty(HTMLElement.prototype, "clientWidth", { configurable: true, get(this: HTMLElement) { log.push(READ); return clientWidth.get!.call(this) } })
  return { log, restore: () => Object.defineProperty(HTMLElement.prototype, "clientWidth", clientWidth) }
}

afterEach(() => {
  mock.restore()
  document.body.replaceChildren()
})

test.each([false, true])("measuring an editor changes the page only before and after every read, so it restyles once: wrap %p", wrap => {
  const view = new EditorView({ doc: "kept\nchanged", parent: document.body })
  const access = pageAccess()
  try {
    metrics(view, wrap)
  } finally {
    access.restore()
  }
  const { log } = access
  expect(log.slice(log.indexOf(READ), log.lastIndexOf(READ))).not.toContain(WRITE)
})

test("a unified paint indexes the old side's links once, however many deleted blocks it draws", () => {
  const old = Array.from({ length: BLOCKS }, (_, block) => `kept ${block}\nremoved ${block}`).join("\n")
  const next = Array.from({ length: BLOCKS }, (_, block) => `kept ${block}`).join("\n")
  const model = diffModel(fallbackStructure(old, next), { old, new: next })
  const layout = unifiedLayout(model, new Set())
  let reads = 0
  const counted: DiffModel = { ...model, links: { new: model.links.new, get old() { reads++; return model.links.old } } }
  const oldText = { doc: Text.of(old.split("\n")), syntax: null, highlighter: {} as Highlighter, version: 1, fileLine: (line: number) => line }

  paintUnified(Text.of(next.split("\n")), counted, layout, oldText, false, {} as Handlers, METRICS)

  expect(layout.deleted.length).toBeGreaterThan(1)
  expect(reads).toBe(1)
})
