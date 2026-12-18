import { afterEach, expect, test } from "bun:test"
import { act, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"

import type { ClientMessage, Driving, RunStepMessage } from "@/browser/schema"
import { DRIVING, RunBar, RunStepOverlay, RunStepView, STEER } from "#web/browser/run"
import { pageFeed } from "#web/browser/use-browser"
import { DESKTOP_DRIVING } from "#web/computers/desktop-view"

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const TAB = "t1"
const RUN = "brn_sign-up"
const DRIVEN: Driving = { run: RUN, goal: "Sign up for the newsletter", paused: false, waiting: null }
const HUMAN_CHECK = "the page shows a human check"
const STEERED = "use the work address"
const OFFLINE = "The browser is reconnecting."
const STEP: RunStepMessage = {
  type: "runStep", tab: TAB, run: RUN, op: "click", target: [100, 50, 200, 25], status: "acting",
  top: [{ label: 'click "Subscribe"', probability: 0.82 }, { label: "scroll_down page", probability: 0.08 }],
}
const PAGE = { width: 1000, height: 500 }
const FITTED = "640px"
const mounted: Root[] = []
const sent: ClientMessage[] = []
const send = (message: ClientMessage) => void sent.push(message)

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
  sent.length = 0
})

async function render(node: ReactNode) {
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  await act(async () => root.render(node))
}

const button = (label: string) =>
  [...document.querySelectorAll("button")].find((item) => item.textContent === label)!
const press = (label: string) => act(async () => button(label).click())

async function steer(text: string) {
  const field = document.querySelector<HTMLInputElement>(`[aria-label="${STEER}"]`)!
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(field, text)
    field.dispatchEvent(new Event("input", { bubbles: true }))
  })
  await act(async () => field.form!.requestSubmit())
}

test("a driven tab says the agent drives it and lets the user pause, step and steer the run", async () => {
  await render(<RunBar driving={DRIVEN} send={send} unavailable={null} />)

  await press("Pause")
  await press("Step")
  await steer(`  ${STEERED}  `)

  expect(document.body.textContent).toContain(DRIVING)
  expect(sent).toEqual([{ type: "pause" }, { type: "step" }, { type: "steer", text: STEERED }])
})

test("a paused run offers Resume instead of Pause", async () => {
  await render(<RunBar driving={{ ...DRIVEN, paused: true }} send={send} unavailable={null} />)

  await press("Resume")

  expect(button("Pause")).toBeUndefined()
  expect(sent).toEqual([{ type: "resume" }])
})

test("a run that waits for the user shows why, with one Resume", async () => {
  await render(<RunBar driving={{ ...DRIVEN, paused: true, waiting: HUMAN_CHECK }} send={send} unavailable={null} />)

  await press("Resume")

  expect(document.querySelector('[role="status"]')!.textContent).toBe(HUMAN_CHECK)
  expect([...document.querySelectorAll("button")].filter((item) => item.textContent === "Resume")).toHaveLength(1)
  expect(sent).toEqual([{ type: "resume" }])
})

test("an offline browser sends nothing from the run controls", async () => {
  await render(<RunBar driving={DRIVEN} send={send} unavailable={OFFLINE} />)

  await press("Pause")
  await steer(STEERED)

  expect(sent).toEqual([])
})

test("a step about to act boxes its target in the page and lists the likeliest actions", async () => {
  const feed = pageFeed()
  feed.setState({ step: STEP, viewport: PAGE })
  await render(<RunStepOverlay feed={feed} tab={TAB} run={RUN} />)

  const overlay = document.querySelector<HTMLElement>('[data-testid="browser-run-step"]')!.style
  const box = document.querySelector<HTMLElement>('[data-testid="browser-run-target"]')!.style
  const likely = [...document.querySelectorAll("li")].map((item) => item.textContent)

  expect(overlay.aspectRatio).toBe("1000 / 500")
  expect([box.left, box.top, box.width, box.height]).toEqual(["10%", "10%", "20%", "5%"])
  expect(likely).toEqual(['click "Subscribe"82%', "scroll_down page8%"])
})

test("a driven desktop names the desktop in its run bar", async () => {
  await render(<RunBar driving={DRIVEN} send={send} unavailable={null} chip={DESKTOP_DRIVING} />)

  expect(document.querySelector(".browser-run-chip")!.textContent).toBe(DESKTOP_DRIVING)
})

test("only a run bar that may end the run offers End", async () => {
  await render(<RunBar driving={DRIVEN} send={send} unavailable={null} />)
  const tabs = button("End")
  await render(<RunBar driving={DRIVEN} send={send} unavailable={null} endable />)

  await press("End")

  expect(tabs).toBeUndefined()
  expect(sent).toEqual([{ type: "endRun" }])
})

test("a step over a desktop takes the box the desktop gives it", async () => {
  await render(<RunStepView step={STEP} size={PAGE} fit={{ width: FITTED }} />)

  const overlay = document.querySelector<HTMLElement>('[data-testid="browser-run-step"]')!.style
  const box = document.querySelector<HTMLElement>('[data-testid="browser-run-target"]')!.style

  expect([overlay.aspectRatio, overlay.width]).toEqual(["1000 / 500", FITTED])
  expect([box.left, box.top, box.width, box.height]).toEqual(["10%", "10%", "20%", "5%"])
})

test.each([
  ["a waiting step", { ...STEP, status: "waiting" as const }, RUN],
  ["another run's step", STEP, "brn_check-prices"],
])("%s draws no target box", async (_name, step, run) => {
  const feed = pageFeed()
  feed.setState({ step, viewport: PAGE })
  await render(<RunStepOverlay feed={feed} tab={TAB} run={run} />)

  expect(document.querySelector('[data-testid="browser-run-target"]')).toBeNull()
})
