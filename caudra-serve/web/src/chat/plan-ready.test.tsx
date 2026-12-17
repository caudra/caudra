import { afterEach, expect, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { BTW_FEATURE } from "@/acp/btw"
import { IMPLEMENT_PLAN_FEATURE, PLAN_READY_TEXTS, SESSION_IMPLEMENT_PLAN } from "@/acp/controls"
import { PlanReady } from "#web/chat/plan-ready"
import type { PaneState } from "@/events/stream"
import { StoreContext, type AppStore } from "@/store"
import { ABOUT_PLAN } from "@/store/btw"
import { listing, opened, SESSION, until, type OwnerAgent } from "#web/test/owner-agent"

const CARD = '[data-testid="plan-ready"]'
const CHOICES = `${CARD} [data-slot="card-footer"]`
const FOLD = '[data-testid="plan-fold"]'
const FRESH = "fresh-session"
const WARNING = "the plan's images stayed behind"
const PLAN_WAITS: PaneState = { blocked: "plan" }
const roots: Root[] = []
globalThis.IS_REACT_ACT_ENVIRONMENT = true

afterEach(() => {
  for (const root of roots.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

function told(store: AppStore, state: PaneState) {
  act(() => store.setState({ statuses: { [SESSION]: { session: SESSION, state, holder: "server", subagents: [], more: 0 } } }))
}

/** The card of a session whose owner offers `features`, beside its message box, while its plan waits. */
async function shown(features: string[]): Promise<[AppStore, OwnerAgent]> {
  const agent = listing(features)
  agent.answers[SESSION_IMPLEMENT_PLAN] = (params: { clearContext: boolean }) => (params.clearContext ? { sessionId: FRESH, warning: WARNING } : {})
  const [store] = await opened(agent)
  const container = document.createElement("div")
  container.dataset.testid = "chat"
  document.body.append(container)
  const root = createRoot(container)
  roots.push(root)
  act(() =>
    root.render(
      <StoreContext.Provider value={store}>
        <PlanReady sessionId={SESSION} />
        <textarea data-testid="prompt" />
      </StoreContext.Provider>
    )
  )
  told(store, PLAN_WAITS)
  return [store, agent]
}

function choice(text: string): HTMLButtonElement {
  return [...document.querySelectorAll<HTMLButtonElement>(`${CHOICES} button`)].find((button) => button.textContent?.startsWith(text))!
}

/** Implements the plan as the choice `text` does, until the owner answered and the card settled. */
async function implement(store: AppStore, text: string) {
  let implementing: Promise<string | null> | null = null
  const { implementPlan } = store.getState()
  act(() => store.setState({ implementPlan: (...args) => (implementing = implementPlan(...args)) }))
  await act(async () => {
    choice(text).click()
    await until(() => implementing !== null)
    await implementing
  })
}

test("a finished plan offers the TUI's three choices, each with its hint", async () => {
  await shown([IMPLEMENT_PLAN_FEATURE])

  expect([...document.querySelectorAll(`${CHOICES} button`)].map((button) => button.textContent)).toEqual([
    PLAN_READY_TEXTS.implement + PLAN_READY_TEXTS.implementHint,
    PLAN_READY_TEXTS.clear + PLAN_READY_TEXTS.clearHint,
    PLAN_READY_TEXTS.refine + PLAN_READY_TEXTS.refineHint,
  ])
  expect(document.querySelector(CARD)?.textContent).toContain(PLAN_READY_TEXTS.title)
})

test("an owner that cannot implement the plan offers no card", async () => {
  await shown([])

  expect(document.querySelector(CARD)).toBeNull()
})

test.each([
  [PLAN_READY_TEXTS.implement, false],
  [PLAN_READY_TEXTS.clear, true],
])("%s asks the owner to implement the plan", async (text, clearContext) => {
  const [store, agent] = await shown([IMPLEMENT_PLAN_FEATURE])

  await implement(store, text)

  expect(agent.requests(SESSION_IMPLEMENT_PLAN)).toEqual([{ sessionId: SESSION, clearContext }])
})

test("clearing the context opens the fresh session the owner started", async () => {
  const [store, agent] = await shown([IMPLEMENT_PLAN_FEATURE])

  await implement(store, PLAN_READY_TEXTS.clear)

  await until(() => agent.requests("session/load").some((params) => params.sessionId === FRESH))
})

test("folding hides the choices under the card's title until unfolded, and the next plan arrives unfolded", async () => {
  const [store] = await shown([IMPLEMENT_PLAN_FEATURE])
  const fold = () => document.querySelector<HTMLButtonElement>(FOLD)!
  const choices = () => document.querySelector<HTMLElement>(CHOICES)!

  const title = fold().querySelector("span")!
  expect(title.textContent).toBe(PLAN_READY_TEXTS.title)
  act(() => title.click())
  expect({ hidden: choices().hidden, expanded: fold().getAttribute("aria-expanded"), label: fold().getAttribute("aria-label") }).toEqual({
    hidden: true,
    expanded: "false",
    label: PLAN_READY_TEXTS.unfold,
  })
  expect(document.querySelector(CARD)?.textContent).toContain(PLAN_READY_TEXTS.title)

  act(() => fold().click())
  expect(choices().hidden).toBe(false)

  act(() => fold().click())
  told(store, "working")
  told(store, PLAN_WAITS)
  expect(choices().hidden).toBe(false)
})

test("asking about the plan opens a side question from the plan, which keeps waiting", async () => {
  const [store, agent] = await shown([IMPLEMENT_PLAN_FEATURE, BTW_FEATURE])

  act(() => choice(PLAN_READY_TEXTS.ask).click())

  expect({ open: store.getState().btwOpen, about: store.getState().btwAbout }).toEqual({ open: SESSION, about: ABOUT_PLAN })
  expect(document.querySelector(CARD)).not.toBeNull()
  expect(agent.requests(SESSION_IMPLEMENT_PLAN)).toEqual([])
})

test("refining hides the card for the message box until the plan stops waiting", async () => {
  const [store] = await shown([IMPLEMENT_PLAN_FEATURE])

  act(() => choice(PLAN_READY_TEXTS.refine).click())
  const refined = { card: document.querySelector(CARD), focused: document.activeElement?.getAttribute("data-testid") }
  told(store, "working")
  told(store, PLAN_WAITS)

  expect(refined).toEqual({ card: null, focused: "prompt" })
  expect(document.querySelector(CARD)).not.toBeNull()
})
