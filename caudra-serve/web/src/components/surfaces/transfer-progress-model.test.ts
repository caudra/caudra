import { describe, expect, test } from "bun:test"

import { formatBytes } from "#web/lib/bytes"
import { humanTimeLeft, readTransfer, STALL_AFTER_MS, TEXT_EVERY_MS, WAITING, type Readout, type Transfer } from "./transfer-progress-model"

const KEY = "downloading"
const TOTAL = 1_000_000_000
const RATE = 20_000_000
const START = 1_000

const transfer = (done: number, secondsLeft: number | null, overrides: Partial<Transfer> = {}): Transfer => ({
  key: KEY,
  done,
  total: TOTAL,
  bytesPerSecond: RATE,
  secondsLeft,
  ...overrides,
})

describe("humanTimeLeft", () => {
  test.each([
    [0, "less than 5 s"],
    [4.9, "less than 5 s"],
    [38, "about 40 s"],
    [58, "about 1 min"],
    [170, "about 3 min"],
    [3_590, "about 1 h"],
    [4_200, "about 1 h 10 min"],
  ])("%p seconds reads as %p", (seconds, said) => {
    expect(humanTimeLeft(seconds)).toBe(said)
  })
})

describe("readTransfer", () => {
  test("a transfer with a total tells its share, pace and time left", () => {
    const readout = readTransfer(null, transfer(TOTAL / 4, 30), START)

    expect(readout.fraction).toBe(0.25)
    expect(readout.line).toBe(`${formatBytes(TOTAL / 4)} of ${formatBytes(TOTAL)} · ${formatBytes(RATE)}/s · about 30 s left`)
  })

  test("a transfer without a total has no share and no time left", () => {
    const readout = readTransfer(null, transfer(5_000, null, { total: null }), START)

    expect(readout.fraction).toBeNull()
    expect(readout.line).toBe(`${formatBytes(5_000)} · ${formatBytes(RATE)}/s`)
  })

  test("the bar follows every sample but the line changes at most once a second", () => {
    const first = readTransfer(null, transfer(100, 30), START)
    const soon = readTransfer(first, transfer(TOTAL / 2, 30), START + TEXT_EVERY_MS / 2)
    const later = readTransfer(soon, transfer(TOTAL / 2, 30), START + TEXT_EVERY_MS)

    expect(soon.fraction).toBe(0.5)
    expect(soon.line).toBe(first.line)
    expect(later.line).not.toBe(first.line)
  })

  test("a total learned within the second rewrites the line at once", () => {
    const first = readTransfer(null, transfer(0, null, { total: null, bytesPerSecond: null }), START)
    const next = readTransfer(first, transfer(TOTAL / 2, null, { bytesPerSecond: null }), START + 1)

    expect(first.line).toBe("")
    expect(next.line).toBe(`${formatBytes(TOTAL / 2)} of ${formatBytes(TOTAL)}`)
  })

  test("a time left close to the last one counts that one down instead of jumping", () => {
    const first = readTransfer(null, transfer(0, 100), START)
    const next = readTransfer(first, transfer(1, 110), START + 10 * TEXT_EVERY_MS)

    expect(next.left?.seconds).toBe(90)
  })

  test("a time left far from the last one replaces it", () => {
    const first = readTransfer(null, transfer(0, 100), START)
    const next = readTransfer(first, transfer(1, 400), START + TEXT_EVERY_MS)

    expect(next.left?.seconds).toBe(400)
  })

  test.each([
    ["a rate of zero", (readout: Readout) => readTransfer(readout, transfer(0, 30, { bytesPerSecond: 0 }), START + TEXT_EVERY_MS)],
    ["bytes that stood still", (readout: Readout) => readTransfer(readout, transfer(0, 30), START + STALL_AFTER_MS)],
  ])("%s reads as waiting with no time left", (_, next) => {
    const readout = next(readTransfer(null, transfer(0, 30), START))

    expect(readout.line).toBe(`${formatBytes(0)} of ${formatBytes(TOTAL)} · ${WAITING}`)
    expect(readout.left).toBeNull()
  })

  test("a new phase starts afresh", () => {
    const first = readTransfer(null, transfer(TOTAL, 0), START)
    const next = readTransfer(first, transfer(10, null, { key: "unpacking" }), START + 1)

    expect(next.key).toBe("unpacking")
    expect(next.line).toBe(`${formatBytes(10)} of ${formatBytes(TOTAL)} · ${formatBytes(RATE)}/s`)
  })
})
