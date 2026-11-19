import { expect, test } from "bun:test"

import { OutputBatches } from "./output-batch"

const encoder = new TextEncoder()
const decoder = new TextDecoder()

function rig() {
  const frames: (() => void)[] = []
  const cancelled: (() => void)[] = []
  const sent: [number, string][] = []
  const batches = new OutputBatches(
    (run) => {
      frames.push(run)
      return () => cancelled.push(run)
    },
    (write, output) => sent.push([write, decoder.decode(output)])
  )
  return { batches, frames, cancelled, sent }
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
