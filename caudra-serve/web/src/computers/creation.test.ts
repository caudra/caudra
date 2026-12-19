import { describe, expect, test } from "bun:test"

import type { TransferProgress } from "@/computers/api"
import { creationSteps, creationTitle, creationTransfer, STARTING_COMPUTER, UNPACKING } from "./creation"

const IMAGE = "Ubuntu desktop"
const ARCHIVE = "desktop-ubuntu.tar"

const progress = (phase: TransferProgress["phase"], overrides: Partial<TransferProgress> = {}): TransferProgress => ({
  phase,
  done_bytes: 0,
  total_bytes: null,
  bytes_per_second: null,
  seconds_left: null,
  ...overrides,
})

describe("creationTitle", () => {
  test.each([
    [progress("preparing"), `Looking up ${IMAGE}`],
    [progress("downloading"), `Downloading ${IMAGE}`],
    [progress("reading", { archive: ARCHIVE }), `Reading ${ARCHIVE}`],
    [progress("unpacking", { layers: { done: 2, count: 4 } }), `${UNPACKING} (layer 3 of 4)`],
    [progress("unpacking", { layers: { done: 4, count: 4 } }), `${UNPACKING} (layer 4 of 4)`],
    [progress("unpacking"), UNPACKING],
    [progress("starting"), STARTING_COMPUTER],
  ])("%o reads as %p", (told, title) => {
    expect(creationTitle(told, IMAGE)).toBe(title)
  })
})

describe("creationSteps", () => {
  test.each([
    [progress("downloading"), ["Download:current", "Unpack:next", "Start:next"]],
    [progress("unpacking"), ["Download:done", "Unpack:current", "Start:next"]],
    [progress("starting"), ["Download:done", "Unpack:done", "Start:current"]],
    [progress("reading", { archive: ARCHIVE }), ["Load:current", "Start:next"]],
    [progress("starting", { archive: ARCHIVE }), ["Load:done", "Start:current"]],
  ])("%o marks %p", (told, marked) => {
    expect(creationSteps(told).map((step) => `${step.label}:${step.state}`)).toEqual(marked)
  })
})

test("a phase that has moved no bytes and knows no total shows no transfer", () => {
  expect(creationTransfer(progress("preparing"))).toBeNull()
  expect(creationTransfer(progress("downloading", { total_bytes: 10 }))?.total).toBe(10)
})
