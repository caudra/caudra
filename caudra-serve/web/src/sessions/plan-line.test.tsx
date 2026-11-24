import { afterEach, expect, jest, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { TODO_STATUS_LABELS } from "@/chat/todos/model"
import { planLabel, planSteps, stepPosition, type PlanLine } from "@/sessions/organization"
import { PlanDots, PlanLineage, STEP_CARD_DELAY_MS } from "#web/sessions/plan-line"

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
const STEP_CARD = '[data-testid="plan-step-card"]'
const IN_PROGRESS = 1

const roots: Root[] = []

afterEach(() => {
  for (const root of roots.splice(0)) act(() => root.unmount())
  document.body.innerHTML = ""
  jest.useRealTimers()
})

function mount(node: React.ReactNode): HTMLElement {
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  roots.push(root)
  act(() => root.render(node))
  return container
}

test("a plan line draws a dot per step in its status, counts the steps outside it, and says it in words", () => {
  const line = mount(<PlanDots line={LINE} hover={false} />).querySelector('[data-testid="session-plan-line"]')!

  expect([...line.querySelectorAll(DOT)].map((dot) => dot.getAttribute("data-status"))).toEqual(LINE.steps.map((step) => step.status))
  expect(line.textContent).toBe(`+${LINE.before}+${LINE.after}${planSteps(LINE.done, LINE.total)}`)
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

test("a plan's lineage lists every step of its window in its status, and what lies outside it", () => {
  const lineage = mount(<PlanLineage line={LINE} />)

  expect([...lineage.querySelectorAll(".plan-lineage-step")].map((step) => [step.getAttribute("data-status"), step.textContent])).toEqual(
    LINE.steps.map((step) => [step.status, `${TODO_STATUS_LABELS[step.status]}: ${step.text}`])
  )
  expect(lineage.textContent).toContain(`+${LINE.before} earlier`)
  expect(lineage.textContent).toContain(`+${LINE.after} later`)
})
