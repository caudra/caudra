import { expect, test } from "bun:test"
import { Text } from "@codemirror/state"
import type { Highlighter } from "@lezer/highlight"

import { paintUnified, type Handlers, type Metrics } from "#web/diff/editor"
import { diffModel, fallbackStructure, unifiedLayout, type DiffModel } from "#web/diff/model"

const BLOCKS = 40
const METRICS: Metrics = { lineHeight: 20, separator: 32, fold: 32, wrap: null }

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
