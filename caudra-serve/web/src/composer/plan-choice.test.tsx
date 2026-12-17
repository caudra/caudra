import { afterEach, expect, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { PLAN_CHOICE_FEATURE, PLAN_CHOICE_KIND, PLAN_CHOICE_TEXTS, type PlanChoice } from "@/acp/controls"
import { Composer } from "#web/composer/composer"
import { StoreContext, type AppStore } from "@/store"
import { listing, notices, opened, SESSION, until, type OwnerAgent } from "#web/test/owner-agent"

const PROMPT = "session/prompt"
const TEXT = "Plan the migration."
const NEEDS_CHOICE = { code: -32600, message: "the prompt would run in Plan behind work running outside Plan", data: { kind: PLAN_CHOICE_KIND } }
const DIALOG = '[data-testid="plan-choice"]'
const roots: Root[] = []
globalThis.IS_REACT_ACT_ENVIRONMENT = true

afterEach(() => {
  for (const root of roots.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

/** A composer whose session refuses its next prompt as `refusal` says. */
async function refused(features: string[], refusal: OwnerAgent["refusals"][string] = NEEDS_CHOICE): Promise<[HTMLTextAreaElement, OwnerAgent, AppStore]> {
  const agent = listing(features)
  agent.refusals[PROMPT] = refusal
  const [store] = await opened(agent)
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  roots.push(root)
  act(() =>
    root.render(
      <StoreContext.Provider value={store}>
        <Composer session={store.getState().sessions[SESSION]} ready />
      </StoreContext.Provider>
    )
  )
  const input = container.querySelector("textarea")!
  act(() => store.getState().setDraft(SESSION, { text: TEXT, attachments: [] }))
  act(() => input.focus())
  act(() => void input.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true })))
  await until(() => agent.requests(PROMPT).length === 1)
  return [input, agent, store]
}

function button(text: string): HTMLButtonElement {
  return [...document.querySelectorAll<HTMLButtonElement>(`${DIALOG} button`)].find((candidate) => candidate.textContent === text)!
}

function caudraMeta(params: Record<string, unknown>): Record<string, unknown> {
  return (params._meta as { caudra: Record<string, unknown> }).caudra
}

test("a prompt refused for a Plan choice asks the TUI's question, with the prompt back in the box", async () => {
  const [, , store] = await refused([PLAN_CHOICE_FEATURE])
  await until(() => document.querySelector(DIALOG) !== null)
  const dialog = document.querySelector(DIALOG)!

  expect({
    title: dialog.querySelector("h2")?.textContent,
    body: [...dialog.querySelectorAll("p")].map((line) => line.textContent),
    choices: [...dialog.querySelectorAll("button:not([hidden], [data-fold-toggle])")].map((choice) => choice.textContent),
    draft: store.getState().drafts[SESSION]?.text,
  }).toEqual({
    title: PLAN_CHOICE_TEXTS.title,
    body: [...PLAN_CHOICE_TEXTS.body],
    choices: [PLAN_CHOICE_TEXTS.keepEditing, PLAN_CHOICE_TEXTS.queue, PLAN_CHOICE_TEXTS.stop],
    draft: TEXT,
  })
})

test.each<[PlanChoice, string]>([
  ["queue", PLAN_CHOICE_TEXTS.queue],
  ["stop", PLAN_CHOICE_TEXTS.stop],
])("choosing %s takes the prompt from the box and sends it again with the choice, under a new message id", async (choice, label) => {
  const [, agent, store] = await refused([PLAN_CHOICE_FEATURE])
  await until(() => document.querySelector(DIALOG) !== null)
  delete agent.refusals[PROMPT]
  agent.answers[PROMPT] = { stopReason: "end_turn" }

  act(() => button(label).click())
  await until(() => agent.requests(PROMPT).length === 2)
  const [first, second] = agent.requests(PROMPT)

  expect(second.prompt).toEqual(first.prompt)
  expect(caudraMeta(second).planChoice).toBe(choice)
  expect(caudraMeta(second).messageId).not.toBe(caudraMeta(first).messageId)
  expect(store.getState().drafts[SESSION]?.text ?? "").toBe("")
  await until(() => document.querySelector(DIALOG) === null)
})

test.each<[string, (input: HTMLTextAreaElement) => void]>([
  ["Keep editing", () => button(PLAN_CHOICE_TEXTS.keepEditing).click()],
  ["Escape", () => void document.activeElement!.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }))],
])("%s puts the prompt back in the box, focused, and sends nothing", async (_, close) => {
  const [input, agent, store] = await refused([PLAN_CHOICE_FEATURE])
  await until(() => document.querySelector(DIALOG) !== null)

  act(() => close(input))
  await until(() => document.querySelector(DIALOG) === null)

  expect(store.getState().drafts[SESSION]?.text).toBe(TEXT)
  expect(store.getState().planChoices).toEqual({})
  expect(agent.requests(PROMPT)).toHaveLength(1)
  await until(() => document.activeElement === input)
})

test("a session that holds no prompt for the choice shows the refusal as an error, and asks nothing", async () => {
  const [, , store] = await refused([])
  await until(() => notices(store).includes(NEEDS_CHOICE.message))

  expect(document.querySelector(DIALOG)).toBeNull()
  expect(store.getState().planChoices).toEqual({})
})
