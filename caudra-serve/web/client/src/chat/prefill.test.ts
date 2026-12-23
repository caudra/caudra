import { describe, expect, test } from "bun:test"

import type { StructuredNotification } from "@/acp/structured"
import { answered, eventsOf, NO_PREFILL, prefillAfter, progressed, rateLabel, sampled, shownWait, stopped, type Prefill, type PrefillRate } from "@/chat/prefill"
import type { ChatEvent } from "@/chat/types"
import { prefillText } from "@/status/prefill-words"

const TOTAL = 4_000
const NO_RATE: PrefillRate = { baseline: null, perSecond: null }

test("the progress description includes cached tokens only where there are any", () => {
  const progress = { processed: 25, total: 80, cache: 0 }
  expect(prefillText(progress)).toBe("31% of 80 tokens")
  expect(prefillText({ ...progress, cache: 15 })).toBe("31% of 80 tokens, 15 from cache")
})

/** The rate label after `samples` of `[processed, ms]`, each on the clock the test sets. */
function rateAt(samples: readonly [number, number][]): string | null {
  const rate = samples.reduce((held, [processed, at]) => sampled(held, processed, at), NO_RATE)
  return rate.perSecond === null ? null : rateLabel(rate.perSecond)
}

/** The prefill after progress frames `[processed, ms]` out of `TOTAL`, with `cache` cached. */
function heard(frames: readonly [number, number][], from: Prefill = NO_PREFILL, cache = 0): Prefill {
  return frames.reduce((prefill, [processed, at]) => progressed(prefill, { processed, total: TOTAL, cache }, at), from)
}

describe("the read rate, as the TUI's PromptRate derives it", () => {
  test("one frame measures no interval, so there is no rate", () => {
    expect(rateAt([[0, 0]])).toBeNull()
  })

  test.each<[string, [number, number][], string]>([
    ["the first counted sample is the measurement", [[0, 0], [1_000, 500]], "2.0k tok/s"],
    ["later samples are smoothed toward the new rate", [[0, 0], [1_000, 500], [3_000, 1_000]], "2.6k tok/s"],
    ["a rate under a thousand keeps whole tokens", [[0, 0], [100, 500]], "200 tok/s"],
    ["frames under the sample window add up into one measurement", [[0, 0], [50, 50], [100, 200]], "500 tok/s"],
  ])("%s", (_name, samples, label) => {
    expect(rateAt(samples)).toBe(label)
  })

  test("a frame that read nothing keeps the baseline", () => {
    expect(rateAt([[100, 0], [100, 500], [600, 1_000]])).toBe("500 tok/s")
  })
})

describe("a conversation's prefill", () => {
  test("a cached prefix that arrives as one jump shows its bar and no rate", () => {
    const prefill = heard([[3_000, 0]], NO_PREFILL, 3_000)

    expect(prefill.progress).toEqual({ processed: 3_000, total: TOTAL, cache: 3_000 })
    expect(prefill.rate.perSecond).toBeNull()
  })

  test("a second counted frame gives a rate", () => {
    expect(heard([[0, 0], [1_000, 500]]).rate.perSecond).toBe(2_000)
  })

  test.each<[string, [number, number]]>([
    ["reads the whole prompt", [TOTAL, 600]],
    ["reads past it", [TOTAL + 1, 600]],
  ])("a frame that %s ends the bar and its rate", (_name, last) => {
    expect(heard([[0, 0], [1_000, 500], last])).toBe(NO_PREFILL)
  })

  test("the goal evaluator's empty frame ends the bar", () => {
    expect(progressed(heard([[0, 0]]), { processed: 0, total: 0, cache: 0 }, 100)).toBe(NO_PREFILL)
  })

  test("a frame after the response began shows nothing", () => {
    expect(heard([[1_000, 500]], answered(heard([[0, 0]])))).toEqual({ ...NO_PREFILL, answered: true })
  })

  test.each<[string, (reading: Prefill) => Prefill, boolean]>([
    ["a pending Stop hides the bar and a late frame", (reading) => stopped(reading, true), false],
    ["a refused Stop before the response lets the next frame draw", (reading) => stopped(stopped(reading, true), false), true],
    ["a refused Stop after the response began keeps it answered", (reading) => stopped(answered(stopped(reading, true)), false), false],
  ])("%s", (_name, before, draws) => {
    expect(heard([[1_000, 500]], before(heard([[0, 0]]))).progress !== null).toBe(draws)
  })

  test.each<[string, { processed: number; total: number }]>([
    ["with another total", { processed: 2_000, total: TOTAL * 2 }],
    ["that has read less", { processed: 10, total: TOTAL }],
  ])("a frame of a new request %s starts its rate over", (_name, next) => {
    const measured = heard([[0, 0], [1_000, 500]])
    const restarted = progressed(measured, { ...next, cache: 0 }, 700)

    expect(restarted.rate).toEqual({ baseline: { at: 700, processed: next.processed }, perSecond: null })
  })

  test("a frame whose arrival is not known moves the bar and leaves the rate", () => {
    const measured = heard([[0, 0], [1_000, 500]])

    expect(progressed(measured, { processed: 2_000, total: TOTAL, cache: 0 }, null).rate).toBe(measured.rate)
  })
})

describe("what a request without output waits for", () => {
  const AT = 10_000
  const DELAY = 12_000
  const TEXT: ChatEvent = { type: "update", update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text: "Hi" } } }

  const told = (event: StructuredNotification["event"], at: number | null = AT) => eventsOf({ sessionId: "s", runId: null, event }, at)
  const sent = (accepted: boolean, elapsed = 0) =>
    told({ type: "request_wait", wait: { provider: "Anthropic", model: "opus", accepted, elapsed_ms: elapsed, slow_after_ms: 30_000 } })
  const retry = told({ type: "retry", attempt: 1, message: "overloaded", delay_ms: DELAY })
  const after = (...events: readonly ChatEvent[][]) => events.flat().reduce(prefillAfter, NO_PREFILL)

  test("a wait counts from when the request was sent", () => {
    expect(shownWait(after(sent(true, 4_000)))).toMatchObject({ kind: "provider", accepted: true, sentAt: AT - 4_000 })
  })

  test("a failed request waits to be tried again until it is sent", () => {
    expect(shownWait(after(sent(false), retry))).toEqual({ kind: "retry", message: "overloaded", delayMs: DELAY, retryAt: AT + DELAY })
    expect(shownWait(after(retry, sent(false)))).toMatchObject({ kind: "provider" })
  })

  test.each<[string, ChatEvent[]]>([
    ["output", [TEXT]],
    ["the server saying it is over", told({ type: "request_wait", wait: null })],
    ["the end of the turn", [{ type: "turn-ended", promptId: null, stopReason: null } as ChatEvent]],
    ["a pending Stop", [{ type: "stop-requested" }]],
  ])("%s ends it", (_name, events) => {
    expect(shownWait(after(sent(true), events))).toBeNull()
  })

  test("the prompt's bar stands in for it while the prompt is read", () => {
    const reading = after(sent(true), told({ type: "prompt_progress", processed: 1, total: 2, cache: 0 }))
    expect(shownWait(reading)).toBeNull()
    expect(shownWait(prefillAfter(reading, told({ type: "prompt_progress", processed: 2, total: 2, cache: 0 })[0]))).toMatchObject({ accepted: true })
  })

  test("the next request of a turn waits anew, and its prompt draws again", () => {
    const next = after(sent(true), [TEXT], sent(false))
    expect(shownWait(next)).toMatchObject({ accepted: false })
    expect(next.answered).toBe(false)
  })

  test("a page that loads the chat keeps what the server told while it replayed", () => {
    expect(shownWait(after([TEXT], sent(true), [{ type: "ready" }]))).toMatchObject({ accepted: true })
  })

  test("a notice whose arrival is not known says nothing", () => {
    expect(told({ type: "request_wait", wait: null }, null).map(({ type }) => type)).toEqual(["structured"])
  })
})
