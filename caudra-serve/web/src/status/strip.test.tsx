import { expect, test } from "bun:test"
import { renderToStaticMarkup } from "react-dom/server"

import { emptySession } from "@/chat/reducer"
import { TODOS, todosOf } from "@/chat/todos/model"
import type { ChatSession } from "@/chat/types"
import { READY } from "@/status/activity"
import { contextPercent, StatusStrip } from "#web/status/strip"
import { createAppStore, StoreContext } from "@/store"

const CONTEXT = { used: 50_000, size: 200_000 }
const TOTALS = { inputTokens: 1_200, outputTokens: 300, cacheReadTokens: 0, cacheWriteTokens: 0, costUsd: 0.42, priced: 1, reports: 1 }
const idle = emptySession("s", null)
const TODO_PANEL = "todos"
const PLAN: ChatSession["plan"] = [
  { content: "Read the parser", priority: "high", status: "completed" },
  { content: "Fix the bug", priority: "high", status: "in_progress" },
  { content: "Run the tests", priority: "medium", status: "pending" },
]

function stripOf(session: ChatSession): string {
  const store = createAppStore({
    fetch: () => new Promise(() => undefined),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: queueMicrotask,
    newPromptId: () => "p",
    setTimeout: () => () => undefined,
  })
  return renderToStaticMarkup(
    <StoreContext value={store}>
      <StatusStrip session={session} todoPanel={TODO_PANEL} todos={todosOf(session, null)} />
    </StoreContext>
  )
}

test.each([
  [CONTEXT, 25],
  [{ used: 1, size: 0 }, 0],
  [{ used: 300, size: 200 }, 100],
])("context %p is %p% full", (usage, percent) => {
  expect(contextPercent(usage)).toBe(percent)
})

test("an idle session with nothing reported says only that it is ready", () => {
  const markup = stripOf(idle)

  expect(markup).toContain(READY)
  expect(markup).not.toContain('data-testid="context-gauge"')
  expect(markup).not.toContain('data-testid="session-spend"')
})

test("the strip's content sits in the conversation's lane", () => {
  const strip = document.createElement("div")
  strip.innerHTML = stripOf(idle)

  expect(strip.querySelector(".chat-lane [data-testid='status-activity']")).not.toBeNull()
})

test("a session that reported usage shows its context and its spend", () => {
  const session: ChatSession = { ...idle, usage: CONTEXT, totals: TOTALS }
  const markup = stripOf(session)

  expect(markup).toContain("25%")
  expect(markup).toContain("50k / 200k")
  expect(markup).toContain("$0.42")
})

test("a session with a todo list shows its progress on a closed chip that names the step in progress", () => {
  const strip = document.createElement("div")
  strip.innerHTML = stripOf({ ...idle, plan: PLAN })
  const chip = strip.querySelector<HTMLButtonElement>("[data-testid='todo-chip']")!

  expect(chip.textContent).toBe(`${TODOS} 1/3`)
  expect(chip.getAttribute("aria-expanded")).toBe("false")
  expect(chip.hasAttribute("aria-controls")).toBe(false)
  expect(chip.title.split("\n")[0]).toBe(PLAN[1].content)
})

test("a session without a todo list shows no chip", () => {
  expect(stripOf(idle)).not.toContain('data-testid="todo-chip"')
})
