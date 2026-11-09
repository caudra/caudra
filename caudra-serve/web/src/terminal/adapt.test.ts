import { expect, test } from "bun:test"

import {
  type Adapt,
  type AdaptEvent,
  adapt,
  BACKLOG_WINDOW_MS,
  FAST_BELOW_MS,
  FAST_FOR_MS,
  type ModeSetting,
  SLOW_ABOVE_MS,
  SLOW_FOR_MS,
  startAdapt,
} from "@/terminal/adapt"

const SLOW = SLOW_ABOVE_MS + 1
const FAST = FAST_BELOW_MS - 1
const BETWEEN = (SLOW_ABOVE_MS + FAST_BELOW_MS) / 2
const START = 1000

const rtt = (srtt: number, now: number): AdaptEvent => ({ kind: "rtt", srtt, now })
const backlog = (now: number): AdaptEvent => ({ kind: "backlog", now })

function run(state: Adapt, events: AdaptEvent[]): Adapt {
  return events.reduce(adapt, state)
}

const synced = () => run(startAdapt("adaptive"), [{ kind: "behind" }])

test.each([
  ["a slow round trip for long enough", [rtt(SLOW, START), rtt(SLOW, START + SLOW_FOR_MS)], "sync"],
  ["a slow round trip not yet long enough", [rtt(SLOW, START), rtt(SLOW, START + SLOW_FOR_MS - 1)], "raw"],
  ["a slow round trip that let up in between", [rtt(SLOW, START), rtt(BETWEEN, START + 1), rtt(SLOW, START + SLOW_FOR_MS)], "raw"],
  ["two backlogs within the window", [backlog(START), backlog(START + BACKLOG_WINDOW_MS - 1)], "sync"],
  ["two backlogs further apart than the window", [backlog(START), backlog(START + BACKLOG_WINDOW_MS)], "raw"],
  ["a socket that fell behind", [{ kind: "behind" }], "sync"],
] as const)("an adaptive link that starts raw after %s is %s", (_, events, mode) => {
  expect(run(startAdapt("adaptive"), [...events]).mode).toBe(mode)
})

test.each([
  ["a fast round trip for long enough", [rtt(FAST, START), rtt(FAST, START + FAST_FOR_MS)], "raw"],
  ["a fast round trip not yet long enough", [rtt(FAST, START), rtt(FAST, START + FAST_FOR_MS - 1)], "sync"],
  ["a round trip between the thresholds", [rtt(BETWEEN, START), rtt(BETWEEN, START + FAST_FOR_MS)], "sync"],
] as const)("an adaptive link in sync after %s is %s", (_, events, mode) => {
  expect(run(synced(), [...events]).mode).toBe(mode)
})

test.each([
  ["raw", [rtt(SLOW, START), rtt(SLOW, START + SLOW_FOR_MS), { kind: "behind" }]],
  ["sync", [rtt(FAST, START), rtt(FAST, START + FAST_FOR_MS)]],
] as const)("a link set to %s keeps that mode whatever the connection does", (setting, events) => {
  expect(run(startAdapt(setting), [...events]).mode).toBe(setting)
})

test.each([
  ["sync", "raw", "raw"],
  ["raw", "sync", "sync"],
  ["sync", "adaptive", "sync"],
  ["raw", "adaptive", "raw"],
] as const)("a link set to %s, then to %s, is %s", (from: ModeSetting, to: ModeSetting, mode) => {
  expect(adapt(startAdapt(from), { kind: "setting", setting: to }).mode).toBe(mode)
})

test("a switch starts counting afresh, so the samples before it do not switch back", () => {
  const switched = run(startAdapt("adaptive"), [rtt(SLOW, START), rtt(SLOW, START + SLOW_FOR_MS)])

  expect(run(switched, [rtt(FAST, START + SLOW_FOR_MS + FAST_FOR_MS - 1)]).mode).toBe("sync")
})
