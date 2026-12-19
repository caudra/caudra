import { expect, test } from "bun:test"

import { THE_AGENT } from "@/browser/hold"
import type { ClientMessage, RunStep } from "@/browser/schema"
import {
  asPicture,
  chosenSize,
  clipboardOverLimit,
  comboMessages,
  desktopMessageSchema,
  desktopPlan,
  forDesktop,
  guestCursorCss,
  HEALTHY,
  isSlow,
  MATCH_WINDOW,
  matchedSize,
  MAX_CLIPBOARD_BYTES,
  nextHealth,
  sizeValue,
  SLOW_INTERVALS,
  SLOW_LEVEL,
  SLOW_RTT_MS,
  stripState,
  stripText,
  type DesktopClientMessage,
  type DesktopControl,
  type DesktopPlan,
  type DesktopStats,
  type GuestCursor,
  type Picture,
  type StripState,
} from "@/computers/desktop"
import { capturedText, DESKTOP_AGENTS, DESKTOP_FREE, DESKTOP_IGNORED, DESKTOP_YOURS } from "@/computers/text"

const HOLD = { id: 4, session: "s1", title: "Fix the login", reason: "sign in", since: 0 }
const HELD: DesktopControl = { owner: "user", generation: 7, hold: HOLD }
const TAKEN: DesktopControl = { owner: "user", generation: 8, hold: null }
const NOTE = "signed in"

test.each<[string, ClientMessage, DesktopControl | null, DesktopClientMessage | null]>([
  ["a hand-back names the generation the user was shown", { type: "handBack", note: NOTE }, TAKEN, { type: "handBack", generation: 8, note: NOTE }],
  ["a stop names the hold the user saw", { type: "stopWaiting" }, HELD, { type: "stopWaiting", hold: 4 }],
  ["a stop with no hold shown sends nothing", { type: "stopWaiting" }, TAKEN, null],
  ["a hand-back before any control sends nothing", { type: "handBack", note: NOTE }, null, null],
  ["other input passes as it is", { type: "takeControl" }, HELD, { type: "takeControl" }],
])("%s", (_, message, control, expected) => {
  expect(forDesktop(message, control)).toEqual(expected)
})

const RUN = "crn_save-hello"
const DRIVING = { run: RUN, goal: "save hello", paused: true, waiting: null }
const STEP = { run: RUN, op: "click", target: [10, 20, 32, 32], top: [{ label: "click Save", probability: 0.9 }], status: "acting" }

test.each<[string, unknown, boolean]>([
  ["a run and its step", { type: "run", driving: DRIVING, step: STEP }, true],
  ["no run", { type: "run", driving: null, step: null }, true],
  ["a step with a field the client does not know", { type: "run", driving: DRIVING, step: { ...STEP, tab: "t1" } }, false],
])("the run message reads %s as the server sends it", (_, message, read) => {
  expect(desktopMessageSchema.safeParse(message).success).toBe(read)
})

const POINTER_PNG = "iVBORw0KGgo="

test.each<[string, GuestCursor | null, string | null]>([
  ["the guest's pointer draws at its hotspot", { png: POINTER_PNG, x: 3, y: 5 }, `url("data:image/png;base64,${POINTER_PNG}") 3 5, default`],
  ["a guest that draws no pointer leaves the canvas its own", { png: null, x: 0, y: 0 }, null],
  ["no word of the pointer yet leaves the canvas its own", null, null],
])("%s", (_, cursor, expected) => {
  expect(guestCursorCss(cursor)).toBe(expected)
})

const AGENTS: DesktopControl = { owner: "agent", generation: 9, hold: null }
const FREE: DesktopControl = { owner: "unclaimed", generation: 9, hold: null }
const RUNNING = { driving: { ...DRIVING, paused: false }, step: STEP as RunStep }
const WAITING = "the page shows a human check"
const FAILED = "the desktop stopped answering"

const CAPTURE = { name: "dev-box", locked: false }
const strip = (input: Partial<Parameters<typeof stripState>[0]>) => ({ error: null, control: null, ignored: false, capture: null, run: null, ...input })

test.each<[string, Parameters<typeof stripState>[0], StripState["kind"], string]>([
  ["an error comes before everything", strip({ error: FAILED, control: HELD, ignored: true, capture: CAPTURE, run: RUNNING }), "error", FAILED],
  ["a hold comes before a run", strip({ control: HELD, capture: CAPTURE, run: RUNNING }), "hold", "“Fix the login” is waiting for you: sign in"],
  ["a hold with no reason says who waits", strip({ control: { ...HELD, hold: { ...HOLD, reason: null } } }), "hold", "“Fix the login” is waiting for you."],
  ["an unnamed session waits as the agent", strip({ control: { ...HELD, hold: { ...HOLD, title: null, reason: null } } }), "hold", `${THE_AGENT} is waiting for you.`],
  ["ignored input comes before the run", strip({ control: AGENTS, ignored: true, run: RUNNING }), "ignored", DESKTOP_IGNORED],
  ["ignored input counts only while the agent controls it", strip({ control: TAKEN, ignored: true }), "user", DESKTOP_YOURS],
  ["a captured keyboard comes before the run", strip({ control: TAKEN, capture: CAPTURE, run: RUNNING }), "captured", capturedText(CAPTURE.name, false)],
  ["full screen's locked keyboard says to hold Esc", strip({ control: TAKEN, capture: { ...CAPTURE, locked: true } }), "captured", capturedText(CAPTURE.name, true)],
  ["a captured keyboard counts only while the user controls it", strip({ control: FREE, capture: CAPTURE }), "free", DESKTOP_FREE],
  ["a waiting run says why verbatim", strip({ control: AGENTS, run: { driving: { ...DRIVING, waiting: WAITING }, step: null } }), "waiting", WAITING],
  ["a run names its goal and the step it takes", strip({ control: AGENTS, run: RUNNING }), "run", `${DRIVING.goal} · click Save`],
  ["a run without a step names its goal", strip({ control: AGENTS, run: { ...RUNNING, step: null } }), "run", DRIVING.goal],
  ["the agent's desktop with no run", strip({ control: AGENTS, run: { driving: null, step: null } }), "agent", DESKTOP_AGENTS],
  ["the user's desktop", strip({ control: TAKEN }), "user", DESKTOP_YOURS],
  ["a free desktop", strip({ control: FREE }), "free", DESKTOP_FREE],
])("the strip shows %s", (_, input, kind, text) => {
  const state = stripState(input)
  expect([state.kind, stripText(state)]).toEqual([kind, text])
})

const stats = (rttMs: number, level: number, sent = 10): DesktopStats => ({
  produced: sent, sent, acked: sent, bytes: 1000, rttMs, level, quality: 70, scale: 1, changedPixels: 0, refused: 0, encodeMs: 0, codec: "jpeg",
})
const SLOW_STATS = stats(SLOW_RTT_MS, 0)
const SCALED_DOWN = stats(20, SLOW_LEVEL)

test.each<[string, DesktopStats[], Picture, boolean]>([
  ["slow intervals in a row read as slow", Array(SLOW_INTERVALS).fill(SLOW_STATS), "auto", true],
  ["fewer slow intervals than that do not", Array(SLOW_INTERVALS - 1).fill(SLOW_STATS), "auto", false],
  ["a quick interval starts the count again", [SLOW_STATS, SLOW_STATS, stats(20, 0), SLOW_STATS, SLOW_STATS], "auto", false],
  ["a scaled-down picture counts as slow", Array(SLOW_INTERVALS).fill(SCALED_DOWN), "auto", true],
  ["a scaled-down picture the user chose does not", Array(SLOW_INTERVALS).fill(SCALED_DOWN), "dataSaver", false],
  ["a slow round trip counts whatever the picture", Array(SLOW_INTERVALS).fill(SLOW_STATS), "dataSaver", true],
  ["intervals that moved no frames never count", [...Array(SLOW_INTERVALS).fill(stats(SLOW_RTT_MS, SLOW_LEVEL, 0))], "auto", false],
])("%s", (_, intervals, picture, slow) => {
  expect(isSlow(intervals.reduce((health, interval) => nextHealth(health, interval, picture), HEALTHY))).toBe(slow)
})

test.each<[string, unknown, boolean]>([
  ["the desktop's stats", { type: "stats", ...stats(20, 0) }, true],
  ["stats without the desktop's counters", { type: "stats", produced: 1, sent: 1, acked: 1, bytes: 1, rttMs: 1, level: 0, quality: 80, scale: 1 }, false],
])("the stats message reads %s", (_, message, read) => {
  expect(desktopMessageSchema.safeParse(message).success).toBe(read)
})

test.each<[string, [number, number], { width: number; height: number }]>([
  ["a viewport's sides are cut to multiples of 8", [1283, 797], { width: 1280, height: 792 }],
  ["a small viewport asks for the smallest screen a desktop takes", [200, 100], { width: 320, height: 320 }],
  ["a huge viewport keeps to the pixels a desktop may have", [7680, 4320], { width: 3840, height: 2160 }],
])("matching the window: %s", (_, [width, height], size) => {
  expect(matchedSize(width, height)).toEqual(size)
})

test.each<[string, string, { width: number; height: number } | null]>([
  ["a fixed size", sizeValue(1920, 1080), { width: 1920, height: 1080 }],
  ["Match window", MATCH_WINDOW, null],
  ["a size the menu does not offer", sizeValue(1000, 1000), null],
])("the resolution choice of %s", (_, value, size) => {
  expect(chosenSize(value)).toEqual(size)
})

test.each<[string | null, Picture]>([
  ["sharp", "sharp"],
  ["dataSaver", "dataSaver"],
  ["lossless", "auto"],
  [null, "auto"],
])("a kept picture of %p reads as %p", (kept, picture) => {
  expect(asPicture(kept)).toBe(picture)
})

test("a combo presses its keys in order and lets them go in reverse, each with the modifiers held", () => {
  expect(comboMessages(["Control", "Alt", "t"])).toEqual([
    { type: "key", event: "keyDown", key: "Control", modifiers: 0 },
    { type: "key", event: "keyDown", key: "Alt", modifiers: 2 },
    { type: "key", event: "keyDown", key: "t", modifiers: 3 },
    { type: "key", event: "keyUp", key: "t", modifiers: 3 },
    { type: "key", event: "keyUp", key: "Alt", modifiers: 2 },
    { type: "key", event: "keyUp", key: "Control", modifiers: 0 },
  ])
})

test.each<[string, Parameters<typeof desktopPlan>[0], boolean, DesktopPlan]>([
  ["an offline machine", null, true, { kind: "offline" }],
  ["a list not read yet", undefined, false, { kind: "loading" }],
  ["a computer the list does not name connects", null, false, { kind: "connect" }],
  ["a running desktop connects", { state: "running", desktop: { state: "ready" } }, false, { kind: "connect" }],
  ["a desktop that starts", { state: "running", desktop: { state: "starting" } }, false, { kind: "starting" }],
  ["a computer that starts", { state: "starting" }, false, { kind: "starting" }],
  ["a desktop that failed", { state: "running", desktop: { state: "failed", reason: FAILED } }, false, { kind: "failed", reason: FAILED }],
  ["a stopped computer starts again", { state: "stopped" }, false, { kind: "stopped", startable: true }],
  ["a paused computer does not", { state: "paused" }, false, { kind: "stopped", startable: false }],
])("the viewport plans for %s", (_, computer, offline, plan) => {
  expect(desktopPlan(computer, offline)).toEqual(plan)
})

test.each([
  ["a clipboard at the limit", "a".repeat(MAX_CLIPBOARD_BYTES), null],
  ["a clipboard its UTF-8 takes past the limit", "é".repeat(MAX_CLIPBOARD_BYTES / 2 + 1), MAX_CLIPBOARD_BYTES + 2],
] as const)("%s", (_, text, over) => {
  expect(clipboardOverLimit(text)).toBe(over)
})
