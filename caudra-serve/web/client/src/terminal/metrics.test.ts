import { expect, test } from "bun:test"

import { CONTROL_TAG, FRAME_PART_TAG, FRAME_TAG, OUTPUT_TAG } from "@/terminal/link"
import { exposeTerminalMetrics, METRICS_KEPT, TERMINAL_METRICS_GLOBAL, TerminalMetrics, type TerminalMetricsView } from "@/terminal/metrics"

const KEY = "self:1"

test("an echo ack times every input it covers from when it was typed", () => {
  const metrics = new TerminalMetrics()
  metrics.typed(1, 100)
  metrics.typed(2, 150)
  metrics.typed(3, 200)

  metrics.echoed(2, 400)
  metrics.echoed(2, 500)
  metrics.echoed(3, 600)

  expect(metrics.snapshot(600).keystrokeToPaintMs).toEqual([300, 250, 400])
})

test("a terminal keeps only its latest inputs and samples", () => {
  const metrics = new TerminalMetrics()
  for (let seq = 1; seq <= METRICS_KEPT + 1; seq++) metrics.typed(seq, seq)

  metrics.echoed(METRICS_KEPT + 1, METRICS_KEPT + 1)

  const samples = metrics.snapshot(0).keystrokeToPaintMs
  expect(samples.length).toBe(METRICS_KEPT)
  expect(samples[0]).toBe(METRICS_KEPT - 1)
})

test("bytes count by what they carry, and the screen's per second since the first", () => {
  const metrics = new TerminalMetrics()
  metrics.received(OUTPUT_TAG, 300, 1000)
  metrics.received(FRAME_PART_TAG, 200, 1500)
  metrics.received(FRAME_TAG, 100, 2000)
  metrics.received(CONTROL_TAG, 50, 2500)

  expect(metrics.snapshot(3000)).toEqual({
    keystrokeToPaintMs: [],
    bytes: { output: 300, frames: 300, control: 50 },
    seconds: 2,
    screenBytesPerSecond: 300,
  })
})

test("exposed metrics read each terminal as it is now", () => {
  const metrics = new TerminalMetrics()
  const host: Record<string, unknown> = {}
  exposeTerminalMetrics(host, new Map([[KEY, metrics]]), () => 2000)
  metrics.received(OUTPUT_TAG, 10, 1000)

  const exposed = host[TERMINAL_METRICS_GLOBAL] as TerminalMetricsView
  expect(exposed.snapshot()[KEY].screenBytesPerSecond).toBe(10)
})
