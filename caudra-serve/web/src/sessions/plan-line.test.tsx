import { afterEach, expect, jest, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { TODO_STATUS_LABELS } from "@/chat/todos/model"
import { MAX_LINEAGE_STEPS, planLabel, planSteps, stepPosition, stepRange, type PlanLine } from "@/sessions/organization"
import { PLAN_METRICS, PlanDots, PlanLineage, STEP_CARD_DELAY_MS } from "#web/sessions/plan-line"

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const LINE: PlanLine = {
  steps: [
    { text: "Read the parser", status: "completed" },
    { text: "Fix the parser", status: "in_progress" },
    { text: "Drop the old path", status: "cancelled" },
    { text: "Run the suite", status: "pending" },
  ],
  before: 2,
  after: 3,
  done: 3,
  total: 9,
}
const DOT = '[data-testid="plan-dot"]'
const STACK = '[data-testid="plan-stack"]'
const STEP_CARD = '[data-testid="plan-step-card"]'
const STACK_CARD = '[data-testid="plan-stack-card"]'
const IN_PROGRESS = 1
const LONG_STEPS = 20
const LONG_FOCUS = 10
const LONG: PlanLine = {
  steps: Array.from({ length: LONG_STEPS }, (_, index) => ({
    text: `Step ${index + 1}`,
    status: index < LONG_FOCUS ? "completed" : index === LONG_FOCUS ? "in_progress" : "pending",
  })),
  before: 0,
  after: 0,
  done: LONG_FOCUS,
  total: LONG_STEPS,
}
const NARROW_DOTS = 5
const dotsWidth = (count: number) => count * PLAN_METRICS.dot + (count - 1) * PLAN_METRICS.link
const WIDE_PX = dotsWidth(LONG_STEPS)
const NARROW_PX = dotsWidth(NARROW_DOTS) + 2 * (PLAN_METRICS.stack + PLAN_METRICS.link)
const NARROW_FIRST = LONG_FOCUS - Math.floor((NARROW_DOTS - 1) / 2)

const roots: Root[] = []

let lineWidth = 0
const resized: ResizeObserverCallback[] = []
const NativeObserver = globalThis.ResizeObserver
const WIDTH_OWNER = [HTMLElement.prototype, Element.prototype].find((proto) => Object.hasOwn(proto, "clientWidth"))!
const nativeWidth = Object.getOwnPropertyDescriptor(WIDTH_OWNER, "clientWidth")!

function measured(width: number) {
  lineWidth = width
  Object.defineProperty(WIDTH_OWNER, "clientWidth", {
    configurable: true,
    get(this: Element) {
      return this.classList.contains("plan-line") ? lineWidth : 0
    },
  })
  globalThis.ResizeObserver = class extends NativeObserver {
    constructor(callback: ResizeObserverCallback) {
      super(callback)
      resized.push(callback)
    }
  }
}

function resize(width: number) {
  lineWidth = width
  act(() => resized.forEach((callback) => callback([], {} as ResizeObserver)))
}

afterEach(() => {
  jest.useRealTimers()
  for (const root of roots.splice(0)) act(() => root.unmount())
  Object.defineProperty(WIDTH_OWNER, "clientWidth", nativeWidth)
  globalThis.ResizeObserver = NativeObserver
  resized.length = 0
  document.body.innerHTML = ""
})

function mount(node: React.ReactNode): HTMLElement {
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  roots.push(root)
  act(() => root.render(node))
  return container
}

const statuses = (marks: Iterable<Element>) => [...marks].map((mark) => mark.getAttribute("data-status"))

test("a plan line draws a dot per step in its status, stacks the steps it never saw, and says it in words", () => {
  const line = mount(<PlanDots line={LINE} hover={false} />).querySelector('[data-testid="session-plan-line"]')!
  const [before, after] = line.querySelectorAll(STACK)

  expect(statuses(line.querySelectorAll(DOT))).toEqual(LINE.steps.map((step) => step.status))
  expect([before!.getAttribute("data-side"), after!.getAttribute("data-side")]).toEqual(["before", "after"])
  expect(statuses(before!.children)).toEqual(Array(LINE.before).fill("unknown"))
  expect(statuses(after!.children)).toEqual(Array(LINE.after).fill("unknown"))
  expect(line.textContent).toBe(planSteps(LINE.done, LINE.total))
  expect(line.querySelectorAll(".plan-link[data-done]")).toHaveLength(1)
  expect(line.getAttribute("role")).toBe("img")
  expect(line.getAttribute("aria-label")).toBe(planLabel(LINE))
  expect(planLabel(LINE)).toBe(`Plan: 3 of 9 steps done. Now: ${LINE.steps[IN_PROGRESS]!.text}`)
})

test("a pointer resting on a dot opens that step's card", async () => {
  jest.useFakeTimers()
  const entered = jest.fn()
  const container = mount(<PlanDots line={LINE} hover onEnter={entered} />)
  const dot = container.querySelectorAll(DOT)[IN_PROGRESS]!

  act(() => {
    dot.dispatchEvent(new PointerEvent("pointerover", { bubbles: true, pointerType: "mouse" }))
  })
  expect(entered).toHaveBeenCalled()
  expect(document.querySelector(STEP_CARD)).toBeNull()
  await act(async () => jest.advanceTimersByTime(STEP_CARD_DELAY_MS))

  const card = document.querySelector(STEP_CARD)!
  expect(card.textContent).toContain(stepPosition(LINE, IN_PROGRESS))
  expect(card.textContent).toContain(TODO_STATUS_LABELS.in_progress)
  expect(card.textContent).toContain(LINE.steps[IN_PROGRESS]!.text)
})

test("a plan line shows every step its width holds around the one in progress, and stacks the rest", () => {
  measured(WIDE_PX)
  const line = mount(<PlanDots line={LONG} hover={false} />).querySelector('[data-testid="session-plan-line"]')!

  expect(line.querySelectorAll(DOT)).toHaveLength(LONG_STEPS)
  expect(line.querySelector(STACK)).toBeNull()

  resize(NARROW_PX)
  const dots = [...line.querySelectorAll(DOT)]
  const [before, after] = line.querySelectorAll(STACK)
  expect(dots).toHaveLength(NARROW_DOTS)
  expect(dots[LONG_FOCUS - NARROW_FIRST]!.getAttribute("data-status")).toBe("in_progress")
  expect(statuses(before!.children)).toEqual(["completed", "completed", "completed"])
  expect(statuses(after!.children)).toEqual(["pending", "pending", "pending"])

  resize(WIDE_PX)
  expect(line.querySelectorAll(DOT)).toHaveLength(LONG_STEPS)
})

test("a pointer resting on a stack lists the steps it stands for", async () => {
  measured(NARROW_PX)
  jest.useFakeTimers()
  const stack = mount(<PlanDots line={LONG} hover />).querySelector(`${STACK}[data-side="before"]`)!

  act(() => {
    stack.dispatchEvent(new PointerEvent("pointerover", { bubbles: true, pointerType: "mouse" }))
  })
  await act(async () => jest.advanceTimersByTime(STEP_CARD_DELAY_MS))

  const card = document.querySelector(STACK_CARD)!
  expect(card.textContent).toContain(stepRange(1, NARROW_FIRST, LONG_STEPS))
  expect([...card.querySelectorAll("li")].map((row) => row.textContent)).toEqual(
    LONG.steps.slice(0, NARROW_FIRST).map((step) => expect.stringContaining(step.text))
  )
})

test("a long plan's lineage lists the steps around the one in progress, and counts the rest", () => {
  const lineage = mount(<PlanLineage line={LONG} />)

  const earlier = LONG_FOCUS - Math.floor((MAX_LINEAGE_STEPS - 1) / 2)

  expect(lineage.querySelectorAll(".plan-lineage-step")).toHaveLength(MAX_LINEAGE_STEPS)
  expect(lineage.textContent).toContain(`+${earlier} earlier`)
  expect(lineage.textContent).toContain(`+${LONG_STEPS - earlier - MAX_LINEAGE_STEPS} later`)
})

test("a plan's lineage lists every step of its window in its status, and what lies outside it", () => {
  const lineage = mount(<PlanLineage line={LINE} />)

  expect([...lineage.querySelectorAll(".plan-lineage-step")].map((step) => [step.getAttribute("data-status"), step.textContent])).toEqual(
    LINE.steps.map((step) => [step.status, `${TODO_STATUS_LABELS[step.status]}: ${step.text}`])
  )
  expect(lineage.textContent).toContain(`+${LINE.before} earlier`)
  expect(lineage.textContent).toContain(`+${LINE.after} later`)
})
