import { expect, test } from "bun:test"

import type { PlacedMark } from "@/terminal/link"

import { marksOf, OutputBatches } from "./output-batch"

const encoder = new TextEncoder()
const decoder = new TextDecoder()

function rig() {
  const frames: (() => void)[] = []
  const cancelled: (() => void)[] = []
  const sent: [number, string][] = []
  const marked: PlacedMark[][] = []
  const batches = new OutputBatches(
    (run) => {
      frames.push(run)
      return () => cancelled.push(run)
    },
    (write, output, marks) => {
      sent.push([write, decoder.decode(output)])
      marked.push(marks)
    }
  )
  return { batches, frames, cancelled, sent, marked }
}

test("output handed in one frame crosses as one write, and its drawn answer runs every callback in order", () => {
  const { batches, frames, sent } = rig()
  const drawn: string[] = []
  for (const part of ["one", "", "two"]) batches.write(encoder.encode(part), () => drawn.push(part))

  expect(frames).toHaveLength(1)
  frames[0]!()
  expect(sent).toEqual([[1, "onetwo"]])
  expect(drawn).toEqual([])

  batches.drawn(1)
  expect(drawn).toEqual(["one", "", "two"])
  batches.drawn(1)
  expect(drawn).toHaveLength(3)
})

test("output after a flush waits for the next frame and the next number", () => {
  const { batches, frames, sent } = rig()
  batches.write(encoder.encode("a"), () => undefined)
  frames[0]!()
  batches.write(encoder.encode("b"), () => undefined)

  expect(frames).toHaveLength(2)
  frames[1]!()
  expect(sent).toEqual([[1, "a"], [2, "b"]])
})

test("a cleared link's output never runs, and the next link's writes get new numbers", () => {
  const { batches, frames, cancelled, sent } = rig()
  const drawn: string[] = []
  batches.write(encoder.encode("old"), () => drawn.push("old"))
  frames[0]!()
  batches.write(encoder.encode("queued"), () => drawn.push("queued"))
  batches.clear()
  expect(cancelled).toEqual([frames[1]])

  batches.write(encoder.encode("new"), () => drawn.push("new"))
  frames[2]!()
  batches.drawn(1)
  batches.drawn(2)

  expect(sent).toEqual([[1, "old"], [2, "new"]])
  expect(drawn).toEqual(["new"])
})

const ECHOED = { kind: "echoed", seq: 3 } as const
const LIVE = { kind: "live" } as const
const ANSWERING = { kind: "answering" } as const

test("a mark crosses with the byte of the write it came after, and its drawn callback runs in order", () => {
  const { batches, frames, sent, marked } = rig()
  const drawn: string[] = []
  batches.mark(LIVE, () => drawn.push("live"))
  batches.write(encoder.encode("ab"), () => drawn.push("ab"))
  batches.mark(ECHOED, () => drawn.push("echoed"))
  batches.write(encoder.encode("c"), () => drawn.push("c"))
  frames[0]!()
  batches.drawn(1)

  expect(sent).toEqual([[1, "abc"]])
  expect(marked).toEqual([[{ at: 0, mark: LIVE }, { at: 2, mark: ECHOED }]])
  expect(drawn).toEqual(["live", "ab", "echoed", "c"])
})

test.each([
  ["marks in order within the output", [{ at: 0, mark: LIVE }, { at: 2, mark: ECHOED }], 2],
  ["an answering mark before the live one", [{ at: 1, mark: ANSWERING }, { at: 2, mark: LIVE }], 2],
  ["no marks", [], 0],
])("the bridge's %s pass", (_, marks, length) => {
  expect(marksOf(marks, length)).toEqual(marks)
})

test.each([
  ["not a list", { at: 0, mark: LIVE }],
  ["a mark past the output", [{ at: 3, mark: LIVE }]],
  ["marks out of order", [{ at: 2, mark: LIVE }, { at: 1, mark: ECHOED }]],
  ["a fractional place", [{ at: 0.5, mark: LIVE }]],
  ["an unknown kind", [{ at: 0, mark: { kind: "beep" } }]],
  ["an echo without its number", [{ at: 0, mark: { kind: "echoed" } }]],
  ["a negative echo", [{ at: 0, mark: { kind: "echoed", seq: -1 } }]],
])("the bridge's marks with %s are dropped", (_, marks) => {
  expect(marksOf(marks, 2)).toEqual([])
})
