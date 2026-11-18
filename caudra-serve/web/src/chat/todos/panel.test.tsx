import { afterEach, expect, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { HIDE_TODOS, panelTitle, TODOS, type Todo } from "@/chat/todos/model"
import { TodoChip, TodoList, TodoPanel } from "#web/chat/todos/panel"
import { showTodoSheet, TODO_PANEL_KEY as STORED_KEY, todoSource, useTodoSheet } from "#web/chat/todos/panel-setting"
import { TODO_STATUS_LABELS } from "#web/chat/todos/row"

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const PANEL = "todo-panel-id"
const SOURCE = "session"
const READER_SCROLL_PX = 30
const TASK = "Find the callers"
const ITEMS: Todo[] = [
  { content: "Read the parser", status: "completed" },
  { content: "Fix the bug", status: "in_progress" },
  { content: "Port the old flag", status: "cancelled" },
]
const NEXT: Todo[] = [...ITEMS, { content: "Run the tests", status: "pending" }]
const LAST_STEP: Todo[] = [...ITEMS.map((todo): Todo => ({ ...todo, status: "completed" })), { content: "Run the tests", status: "in_progress" }]

const roots: Root[] = []

afterEach(() => {
  act(() => {
    for (const root of roots.splice(0)) root.unmount()
  })
  localStorage.removeItem(STORED_KEY)
  document.body.replaceChildren()
})

function Dock({ items }: { items: readonly Todo[] }) {
  return (
    <>
      <TodoPanel id={PANEL} items={items} task={TASK} />
      <TodoChip panel={PANEL} source={SOURCE} items={items} task={TASK} />
    </>
  )
}

function mount(items: readonly Todo[]): { host: HTMLElement; render: (items: readonly Todo[]) => void } {
  const host = document.body.appendChild(document.createElement("div"))
  const root = createRoot(host)
  roots.push(root)
  const render = (next: readonly Todo[]) => act(() => root.render(<Dock items={next} />))
  render(items)
  return { host, render }
}

const chip = (host: HTMLElement) => host.querySelector<HTMLButtonElement>("[data-testid='todo-chip']")!
const panel = (host: HTMLElement) => host.querySelector<HTMLElement>("[data-testid='todo-panel']")

test("the title names the list, the task it belongs to, and how far along it is", () => {
  expect(panelTitle(ITEMS, null)).toBe(`${TODOS} · 1/3`)
  expect(panelTitle(ITEMS, TASK)).toBe(`${TODOS} · Task: ${TASK} · 1/3`)
})

test("the chip opens a labelled panel it controls, the choice is kept, and the panel's own button hides it", () => {
  const { host } = mount(ITEMS)
  expect([panel(host), chip(host).getAttribute("aria-expanded")]).toEqual([null, "false"])

  act(() => chip(host).click())

  const shown = panel(host)!
  expect(chip(host).getAttribute("aria-expanded")).toBe("true")
  expect(chip(host).getAttribute("aria-controls")).toBe(PANEL)
  expect(shown.id).toBe(PANEL)
  expect(document.getElementById(shown.getAttribute("aria-labelledby")!)!.textContent).toBe(panelTitle(ITEMS, TASK))
  expect(localStorage.getItem(STORED_KEY)).toBe("open")

  act(() => shown.querySelector<HTMLButtonElement>(`[aria-label="${HIDE_TODOS}"]`)!.click())

  expect(panel(host)).toBeNull()
  expect(localStorage.getItem(STORED_KEY)).toBe("closed")
  expect(document.activeElement).toBe(chip(host))
})

test("the panel's one-line rows show each step whole on hover", () => {
  localStorage.setItem(STORED_KEY, "open")
  const { host } = mount(ITEMS)

  expect([...panel(host)!.querySelectorAll(".todo-text")].map((text) => text.getAttribute("title"))).toEqual(ITEMS.map((todo) => todo.content))
})

function SheetProbe({ source }: { source: string }) {
  const [open] = useTodoSheet(source)
  return <i data-open={open} />
}

test("a phone's sheet opens for the one conversation asked for", () => {
  const host = document.body.appendChild(document.createElement("div"))
  const root = createRoot(host)
  roots.push(root)
  const child = todoSource(SOURCE, "child")
  act(() => root.render(<><SheetProbe source={SOURCE} /><SheetProbe source={child} /></>))
  const opened = () => [...host.querySelectorAll("i")].map((probe) => probe.dataset.open)

  act(() => showTodoSheet(child))
  expect(opened()).toEqual(["false", "true"])

  act(() => showTodoSheet(null))
  expect(opened()).toEqual(["false", "false"])
})

test("the list stays where the reader scrolled it until the model moves to another step", () => {
  const host = document.body.appendChild(document.createElement("div"))
  const root = createRoot(host)
  roots.push(root)
  const render = (items: readonly Todo[]) => act(() => root.render(<TodoList items={items} />))
  render(ITEMS)
  const list = host.querySelector<HTMLOListElement>("[data-testid='todo-list']")!

  list.scrollTop = READER_SCROLL_PX
  act(() => {
    list.dispatchEvent(new Event("scroll"))
  })
  render(NEXT)
  expect(list.scrollTop).toBe(READER_SCROLL_PX)

  render(LAST_STEP)
  expect(list.scrollTop).toBe(0)
})

test("a new list never opens the panel", () => {
  const { host, render } = mount(ITEMS)

  render(NEXT)

  expect(panel(host)).toBeNull()
  expect(chip(host).textContent).toBe(`${TODOS} 1/4`)
})

test("a panel the reader opened shows every row with its status, and no priority", () => {
  localStorage.setItem(STORED_KEY, "open")
  const { host } = mount(NEXT)

  const rows = [...panel(host)!.querySelectorAll("li")]
  expect(rows.map((row) => [row.querySelector("[role='img']")!.getAttribute("aria-label"), row.textContent])).toEqual(
    NEXT.map((todo) => [TODO_STATUS_LABELS[todo.status], todo.content])
  )
})

test("nothing shows without a list, even with the panel kept open", () => {
  localStorage.setItem(STORED_KEY, "open")
  const { host } = mount([])

  expect(host.innerHTML).toBe("")
})
