import { afterEach, expect, mock, spyOn, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import {
  QUEUE_CHANGED,
  QUEUE_CONTENT_FEATURE,
  QUEUE_LANES_FEATURE,
  QUEUE_LIST,
  QUEUE_PLACE_FEATURE,
  QUEUE_REFUSAL_TEXTS,
  QUEUE_REPLACE_FEATURE,
  QUEUE_SEND_FEATURE,
  type OwnerQueue,
  type OwnerQueueItem,
} from "@/acp/controls"
import { ACTION_LABELS, EDITING_TEXT, SECTION_NAMES, TOGETHER_LABEL, COLLAPSE_LABEL, DISMISS_LABEL, MOVE_CHAIN_LIMIT, MOVES_WAIT_TEXT, queuedText, ROW_MENU_LABEL, sectionHeading } from "@/composer/lanes"
import { QueueTray, type TrayHandle } from "#web/composer/queue-tray"
import { AREA_ATTRIBUTE } from "#web/composer/sortable"
import { SendButton } from "#web/composer/send-button"
import { NEXT_LABEL, SEND_LABEL } from "@/composer/send-keys"
import { KEEPS_KEYBOARD } from "#web/lib/soft-keyboard"
import { controlsOf, noticeOf, StoreContext, type AppStore } from "@/store"
import { FEATURES, listing, opened, PHONE, placing, REVISION, SESSION, until, type OwnerAgent } from "#web/test/owner-agent"
import { tap, touch } from "#web/test/touch"

const ROW = '[data-testid="owner-queued-prompt"]'
const ANNOUNCEMENT = '[data-testid="queue-announcement"]'
const NOTICE = '[data-testid="queue-notice"]'
const SUMMARY = '[data-testid="queue-summary"]'
const TRAY = '[data-testid="queue-tray"]'
const DRAG_BADGE = '[data-testid="queue-drag-badge"]'
const DROP_SLOT = '[data-testid="queue-drop-slot"]'
const DROP_AREA = `[${AREA_ATTRIBUTE}]`
const QUEUE_PLACE = "_caudra/queue/place"
const QUEUE_MOVE = "_caudra/queue/move"
const QUEUE_SEND = "_caudra/queue/send"
const QUEUE_REMOVE = "_caudra/queue/remove"
const QUEUE_DELIVERY = "_caudra/queue/delivery"
const QUEUE_ADMISSION = "_caudra/queue/admission"
const TAKEN_OVER_ID = 9
const MANY_QUEUED = 40
const ALL_FEATURES = [...FEATURES, QUEUE_PLACE_FEATURE, QUEUE_SEND_FEATURE, QUEUE_CONTENT_FEATURE, QUEUE_REPLACE_FEATURE]
const REMOTE_FEATURES = [QUEUE_LANES_FEATURE]
const roots: Root[] = []
globalThis.IS_REACT_ACT_ENVIRONMENT = true

function entry(id: number, lane: OwnerQueueItem["lane"] = "queue"): OwnerQueueItem {
  return { id, messageId: `m${id}`, lane, controller: null, summary: `prompt ${id}`, editing: false }
}

function listingOf(revision: number, items: OwnerQueueItem[]): OwnerQueue {
  return { revision, delivery: "separate", items }
}

const LISTED = listingOf(REVISION, [entry(1), entry(2), entry(3, "held")])

afterEach(() => {
  for (const root of roots.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

interface Mounted {
  container: HTMLElement
  agent: OwnerAgent
  store: AppStore
  handle: { current: TrayHandle | null }
}

function mountTray(store: AppStore, returnFocus: () => void, summaryIn?: HTMLElement | null): Pick<Mounted, "container" | "handle"> {
  const handle: { current: TrayHandle | null } = { current: null }
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  roots.push(root)
  act(() =>
    root.render(
      <StoreContext.Provider value={store}>
        <QueueTray sessionId={SESSION} returnFocus={returnFocus} summaryIn={summaryIn} ref={handle} />
      </StoreContext.Provider>
    )
  )
  return { container, handle }
}

const summaryOf = (container: HTMLElement) => container.querySelector<HTMLButtonElement>(SUMMARY)

async function tray(features: string[], returnFocus = () => undefined, listed = LISTED, open = true): Promise<Mounted> {
  const agent = listing(features)
  agent.answers[QUEUE_LIST] = listed
  const [store] = await opened(agent)
  await store.getState().refreshQueue(SESSION)
  const { container, handle } = mountTray(store, returnFocus)
  const summary = summaryOf(container)
  if (open && summary) act(() => summary.click())
  return { container, agent, store, handle }
}

function rows(container: HTMLElement): HTMLElement[] {
  return [...container.querySelectorAll<HTMLElement>(ROW)]
}

function press(target: HTMLElement, key: string, modifiers: Partial<KeyboardEventInit> = {}) {
  act(() => void target.dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true, ...modifiers })))
}

function changed(agent: OwnerAgent, queue: OwnerQueue) {
  return act(async () => agent.push({ method: QUEUE_CHANGED, params: { sessionId: SESSION, ...queue } }))
}

const focusedRow = () => document.activeElement?.getAttribute("data-queue-row")

test("the tray starts shut, with the count in the element it is given, and the count opens and shuts it", async () => {
  const agent = listing(ALL_FEATURES)
  agent.answers[QUEUE_LIST] = LISTED
  const [store] = await opened(agent)
  await store.getState().refreshQueue(SESSION)
  const line = document.body.appendChild(document.createElement("div"))
  const { container } = mountTray(store, () => undefined, line)
  const summary = summaryOf(line)!
  const shut = [rows(container).length, summaryOf(container), summary.textContent, summary.getAttribute("aria-expanded")]

  act(() => summary.click())
  const shown = [rows(container).length, summary.getAttribute("aria-expanded"), summary.getAttribute("aria-controls") === container.querySelector(TRAY)?.id]
  act(() => summary.click())

  expect(shut).toEqual([0, null, queuedText(3), "false"])
  expect(shown).toEqual([3, "true", true])
  expect(rows(container)).toHaveLength(0)
})

test("a count given no element yet shows nowhere until one comes", async () => {
  const agent = listing(ALL_FEATURES)
  agent.answers[QUEUE_LIST] = LISTED
  const [store] = await opened(agent)
  await store.getState().refreshQueue(SESSION)

  expect(summaryOf(mountTray(store, () => undefined, null).container)).toBeNull()
})

test("a queue that fills while the tray is shut only counts, and a notice still shows", async () => {
  const { container, agent, store } = await tray(ALL_FEATURES, undefined, listingOf(REVISION, []))

  await changed(agent, listingOf(REVISION + 1, [entry(1), entry(2)]))
  act(() => store.getState().patchControls(SESSION, { queueNotice: noticeOf(QUEUE_REFUSAL_TEXTS.gone) }))

  expect([summaryOf(container)?.textContent, rows(container).length, container.querySelector(NOTICE)?.textContent]).toEqual([queuedText(2), 0, QUEUE_REFUSAL_TEXTS.gone])
})

test("the tray shows each section with its own count, and one row takes Tab", async () => {
  const { container } = await tray(ALL_FEATURES)

  expect([...container.querySelectorAll("h3")].map((heading) => heading.textContent)).toEqual([sectionHeading("next", 2), sectionHeading("held", 1)])
  expect(rows(container).map((row) => row.tabIndex)).toEqual([0, -1, -1])
})

test("forty waiting prompts are listed in one section, and the keyboard reaches the last of them", async () => {
  const { container, handle } = await tray(ALL_FEATURES, undefined, listingOf(REVISION, Array.from({ length: MANY_QUEUED }, (_, index) => entry(index + 1))))

  expect([...container.querySelectorAll("h3")].map((heading) => heading.textContent)).toEqual([sectionHeading("next", MANY_QUEUED)])
  expect(rows(container)).toHaveLength(MANY_QUEUED)
  act(() => void handle.current!.focus())
  for (const row of rows(container).slice(0, -1)) press(row, "ArrowDown")
  expect(document.activeElement).toBe(rows(container).at(-1)!)
})

test("the focus handle moves into the tray, and Up and Down move between rows", async () => {
  const { container, handle } = await tray(ALL_FEATURES)

  act(() => void handle.current!.focus())
  press(rows(container)[0], "ArrowDown")
  press(rows(container)[1], "ArrowDown")

  expect(document.activeElement).toBe(rows(container)[2])
})

test.each([
  ["places the row after the next one", ALL_FEATURES, QUEUE_PLACE, { id: 1, before: null }],
  ["moves the row down without place", REMOTE_FEATURES, QUEUE_MOVE, { id: 1, up: false }],
])("Alt+Down %s", async (_, features, method, change) => {
  const { container, agent } = await tray(features)

  press(rows(container)[0], "ArrowDown", { altKey: true })
  await until(() => agent.requests(method).length === 1)

  expect(agent.requests(method)).toEqual([{ sessionId: SESSION, expectedRevision: REVISION, ...change }])
})

test.each([
  ["s", 2, QUEUE_SEND, { id: 3 }],
  ["Delete", 0, QUEUE_REMOVE, { id: 1 }],
  ["b", 0, QUEUE_DELIVERY, { delivery: "batch" }],
] as const)("%s on a row sends its change", async (key, row, method, change) => {
  const { container, agent } = await tray(ALL_FEATURES)

  press(rows(container)[row], key)
  await until(() => agent.requests(method).length === 1)

  expect(agent.requests(method)).toEqual([{ sessionId: SESSION, expectedRevision: REVISION, ...change }])
})

test.each([
  ["Shift", "s", QUEUE_SEND, { shiftKey: true }],
  ["Alt", "s", QUEUE_SEND, { altKey: true }],
  ["Ctrl", "d", QUEUE_REMOVE, { ctrlKey: true }],
  ["Meta", "d", QUEUE_REMOVE, { metaKey: true }],
] as const)("%s+%s on a row does nothing", async (_, key, method, modifiers) => {
  const { container, agent } = await tray(ALL_FEATURES)
  const held = rows(container)[2]

  press(held, key, modifiers)
  press(held, key)
  await until(() => agent.requests(method).length > 0)

  expect(agent.requests(method)).toHaveLength(1)
})

test("a key for an action the session lacks does nothing", async () => {
  const { container, agent } = await tray(REMOTE_FEATURES)

  press(rows(container)[2], "s")

  expect(agent.requests(QUEUE_SEND)).toEqual([])
})

test.each([
  ["applied", { status: "applied" }, listingOf(REVISION + 1, [entry(1), entry(2)]), [sectionHeading("next", 2)], null],
  ["planChoice", { status: "notApplied", reason: "planChoice" }, LISTED, [sectionHeading("next", 2), sectionHeading("held", 1)], QUEUE_REFUSAL_TEXTS.planChoice],
  ["closed", { status: "notApplied", reason: "closed" }, LISTED, [sectionHeading("next", 2), sectionHeading("held", 1)], QUEUE_REFUSAL_TEXTS.closed],
] as const)("Send now on a held prompt the owner answers %s", async (_, outcome, after, headings, notice) => {
  const { container, agent } = await tray(ALL_FEATURES)
  agent.answers[QUEUE_SEND] = { outcome, queue: after }

  press(rows(container)[2], "s")
  await until(() => agent.requests(QUEUE_SEND).length === 1)
  await act(async () => until(() => (container.querySelector(NOTICE)?.textContent ?? null) === notice && rows(container).length === after.items.length))

  expect([...container.querySelectorAll("h3")].map((heading) => heading.textContent)).toEqual([...headings])
})

test("Escape hands focus back to the composer", async () => {
  const returnFocus = mock(() => undefined)
  const { container } = await tray(ALL_FEATURES, returnFocus)

  press(rows(container)[0], "Escape")

  expect(returnFocus).toHaveBeenCalledTimes(1)
})

test("deleting the focused row moves focus to the row that took its place", async () => {
  const { container, agent } = await tray(ALL_FEATURES)
  agent.answers[QUEUE_REMOVE] = { outcome: { status: "applied" }, queue: listingOf(REVISION + 1, [entry(2), entry(3, "held")]) }
  act(() => rows(container)[0].focus())

  press(rows(container)[0], "Delete")
  await act(async () => until(() => rows(container).length === 2))

  expect(focusedRow()).toBe("2")
})

test("a focused row that comes back under a new id keeps focus by its message id", async () => {
  const { container, agent } = await tray(ALL_FEATURES)
  const takenOver = { ...entry(1, "interrupt"), id: TAKEN_OVER_ID }
  agent.answers[QUEUE_ADMISSION] = { outcome: { status: "applied" }, queue: listingOf(REVISION + 1, [takenOver, entry(2), entry(3, "held")]) }
  act(() => rows(container)[0].focus())

  press(rows(container)[0], "r")
  await act(async () => until(() => rows(container).some((row) => row.dataset.lane === "interrupt")))

  expect(focusedRow()).toBe(String(TAKEN_OVER_ID))
})

test("collapsing the tray moves focus to its summary", async () => {
  const { container } = await tray(ALL_FEATURES)

  act(() => container.querySelector<HTMLButtonElement>(`[aria-label="${COLLAPSE_LABEL}"]`)!.click())

  expect(document.activeElement).toBe(container.querySelector(SUMMARY))
})

test("a tray that empties under focus hands it to the composer", async () => {
  const returnFocus = mock(() => undefined)
  const { container, agent } = await tray(ALL_FEATURES, returnFocus)
  act(() => rows(container)[0].focus())

  await changed(agent, listingOf(REVISION + 1, []))

  expect(returnFocus).toHaveBeenCalledTimes(1)
})

test("the live region stays one node while the queue fills, collapses and empties", async () => {
  const { container, agent } = await tray(ALL_FEATURES, undefined, listingOf(REVISION, []))
  const region = container.querySelector(ANNOUNCEMENT)

  await changed(agent, listingOf(REVISION + 1, [entry(1)]))
  const filled = container.querySelector(ANNOUNCEMENT)
  act(() => summaryOf(container)!.click())
  act(() => container.querySelector<HTMLButtonElement>(`[aria-label="${COLLAPSE_LABEL}"]`)!.click())
  const collapsed = container.querySelector(ANNOUNCEMENT)
  await changed(agent, listingOf(REVISION + 2, []))

  expect(region).not.toBeNull()
  expect([filled, collapsed, container.querySelector(ANNOUNCEMENT)].map((node) => node === region)).toEqual([true, true, true])
})

const nextFrame = () => act(() => new Promise<void>((resolve) => requestAnimationFrame(() => resolve())))

test("a refusal said twice is read twice", async () => {
  const { container, agent, store } = await tray(ALL_FEATURES)
  agent.answers[QUEUE_REMOVE] = { outcome: { status: "notApplied", reason: "gone" }, queue: LISTED }
  const spoken = readOut(container.querySelector(ANNOUNCEMENT)!)

  for (const sent of [1, 2]) {
    press(rows(container)[0], "Delete")
    await act(async () => until(() => agent.requests(QUEUE_REMOVE).length === sent && controlsOf(store.getState(), SESSION).queueNotice !== null))
    await nextFrame()
  }

  expect(spoken).toEqual([QUEUE_REFUSAL_TEXTS.gone, "", QUEUE_REFUSAL_TEXTS.gone])
})

/** What `region` reads out, in order, as its text changes. */
function readOut(region: Element): string[] {
  const spoken: string[] = []
  new MutationObserver(() => void spoken.push(region.textContent ?? "")).observe(region, { childList: true, characterData: true, subtree: true })
  return spoken
}

test("the same notice given twice in a row is read twice", async () => {
  const { container, store } = await tray(ALL_FEATURES)
  const spoken = readOut(container.querySelector(ANNOUNCEMENT)!)

  for (const _ of [1, 2]) {
    act(() => store.getState().patchControls(SESSION, { queueNotice: noticeOf(QUEUE_REFUSAL_TEXTS.crossesCompact) }))
    await nextFrame()
  }

  expect(spoken).toEqual([QUEUE_REFUSAL_TEXTS.crossesCompact, "", QUEUE_REFUSAL_TEXTS.crossesCompact])
})

test("on a phone the one live region moves into the open sheet, which hides the page around it", async () => {
  const media = spyOn(window, "matchMedia").mockImplementation((query) => ({ matches: true, media: query, addEventListener: () => {}, removeEventListener: () => {} }) as unknown as MediaQueryList)
  try {
    const { handle } = await tray(ALL_FEATURES, undefined, LISTED, false)
    const regions = () => [...document.querySelectorAll(ANNOUNCEMENT)].map((region) => region.closest('[role="dialog"]') !== null)
    const closed = regions()

    act(() => void handle.current!.focus())
    await nextFrame()

    expect([closed, regions()]).toEqual([[false], [true]])
  } finally {
    media.mockRestore()
  }
})

test("on a phone the sheet takes focus from the message box, and closing it gives focus to the summary, never back to the box", async () => {
  const media = spyOn(window, "matchMedia").mockImplementation((query) => ({ matches: true, media: query, addEventListener: () => {}, removeEventListener: () => {} }) as unknown as MediaQueryList)
  const field = document.createElement("textarea")
  document.body.append(field)
  try {
    field.focus()
    const { container, handle } = await tray(ALL_FEATURES, undefined, LISTED, false)
    act(() => void handle.current!.focus())
    await nextFrame()
    const taken = document.activeElement?.hasAttribute("data-queue-row")
    press(document.activeElement as HTMLElement, "Escape")
    const summary = container.querySelector('[data-testid="queue-summary"]')
    await until(() => document.querySelector('[role="dialog"]') === null && document.activeElement !== document.body)

    expect([taken, document.activeElement]).toEqual([true, summary])
  } finally {
    field.remove()
    media.mockRestore()
  }
})

test("while the message box has focus, the tray's own controls leave it the keyboard, and collapsing keeps focus in the box", async () => {
  const field = document.createElement("textarea")
  document.body.append(field)
  try {
    field.focus()
    const { container } = await tray(ALL_FEATURES)
    const collapse = container.querySelector<HTMLElement>(`[aria-label="${COLLAPSE_LABEL}"]`)!
    const kept = [collapse, container.querySelector(".queue-row-body")!].map((control) => control.hasAttribute(KEEPS_KEYBOARD))
    act(() => collapse.click())
    await nextFrame()

    expect(kept).toEqual([true, true])
    expect(container.querySelector('[data-testid="queue-summary"]')?.hasAttribute(KEEPS_KEYBOARD)).toBe(true)
    expect(document.activeElement).toBe(field)
  } finally {
    field.remove()
  }
})

test("a notice with nothing waiting shows without the tray, until dismissed", async () => {
  const { container, store } = await tray(ALL_FEATURES, undefined, listingOf(REVISION, []))

  act(() => store.getState().patchControls(SESSION, { queueNotice: noticeOf(QUEUE_REFUSAL_TEXTS.gone) }))
  const shown = [container.querySelector(NOTICE)?.textContent, container.querySelector(".queue-tray")]
  act(() => container.querySelector<HTMLButtonElement>(`[aria-label="${DISMISS_LABEL}"]`)!.click())

  expect(shown).toEqual([QUEUE_REFUSAL_TEXTS.gone, null])
  expect(container.querySelector(NOTICE)).toBeNull()
})

function grip(row: HTMLElement): HTMLElement {
  return row.querySelector<HTMLElement>(".queue-grip")!
}

const mouse = (type: string, target: Element) => act(async () => touch(type, [0, 0], { target, init: { pointerType: "mouse", button: 0 } }))

const sorting = (container: HTMLElement) => container.querySelector(".queue-list")!.hasAttribute("data-sorting")

test("a drag goes on when a listing change takes an entry above the dragged one", async () => {
  const { container, agent } = await tray(ALL_FEATURES)
  await mouse("pointerdown", grip(rows(container)[1]))

  await changed(agent, listingOf(REVISION + 1, [entry(2), entry(3, "held")]))

  expect(rows(container)[0].hasAttribute("data-dragging")).toBe(true)
  expect(sorting(container)).toBe(true)
})

test.each([
  ["takes the dragged entry away", [entry(1), entry(3, "held")]],
  ["moves the dragged entry to another lane", [entry(1), entry(2, "steer"), entry(3, "held")]],
])("a listing change that %s ends the drag without a move", async (_, items) => {
  const { container, agent } = await tray(ALL_FEATURES)
  const dragged = grip(rows(container)[1])
  await mouse("pointerdown", dragged)

  await changed(agent, listingOf(REVISION + 1, items))
  const ended = !sorting(container) && !rows(container).some((row) => row.hasAttribute("data-dragging"))
  await mouse("pointerup", dragged)

  expect(ended).toBe(true)
  expect(agent.requests(QUEUE_PLACE)).toEqual([])
})

test("a row dragged over the other lane names the move in place of its menu until Escape puts it back", async () => {
  const { container, agent } = await tray(ALL_FEATURES, undefined, listingOf(REVISION, [entry(1), entry(2, "steer")]))
  const guided = rows(container).find((row) => row.dataset.lane === "steer")!
  await mouse("pointerdown", grip(guided))
  await nextFrame()

  const shown = [
    guided.querySelector(DRAG_BADGE)?.textContent,
    guided.querySelector(`[aria-label="${ROW_MENU_LABEL}"]`)?.classList.contains("hidden"),
    container.querySelector(DROP_SLOT) !== null,
  ]
  await act(async () => void window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" })))

  expect(shown).toEqual([ACTION_LABELS.next, true, true])
  expect([container.querySelector(DRAG_BADGE), container.querySelector(DROP_SLOT), sorting(container)]).toEqual([null, null, false])
  expect(agent.requests(QUEUE_ADMISSION)).toEqual([])
})

const headings = (container: HTMLElement) => [...container.querySelectorAll("h3")].map((heading) => heading.textContent)

test.each([
  ["a prompt in Up next draws an empty Guide above it", [entry(1), entry(2), entry(3, "held")], [sectionHeading("guide", 0), sectionHeading("next", 2), sectionHeading("held", 1)]],
  ["guidance draws an empty Up next below it", [entry(1, "steer")], [sectionHeading("guide", 1), sectionHeading("next", 0)]],
])("dragging %s as a target until the drag ends", async (_, items, during) => {
  const { container } = await tray(ALL_FEATURES, undefined, listingOf(REVISION, items))
  const before = headings(container)

  await mouse("pointerdown", grip(rows(container)[0]))
  await nextFrame()
  const shown = [headings(container), container.querySelectorAll(DROP_AREA).length]
  await act(async () => void window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" })))

  expect(shown).toEqual([during, 1])
  expect(headings(container)).toEqual(before)
})

test("two quick Alt+Down move a row two places, one after the other", async () => {
  const listed = listingOf(REVISION, [entry(1), entry(2), entry(3)])
  const { container, agent, store } = await tray(ALL_FEATURES, undefined, listed)
  placing(agent, listed)
  const row = rows(container)[0]

  press(row, "ArrowDown", { altKey: true })
  press(row, "ArrowDown", { altKey: true })
  await act(async () => until(() => controlsOf(store.getState(), SESSION).queueMoves.length === 0))

  expect(agent.requests(QUEUE_PLACE)).toEqual([
    { sessionId: SESSION, expectedRevision: REVISION, id: 1, before: 3 },
    { sessionId: SESSION, expectedRevision: REVISION + 1, id: 1, before: null },
  ])
  expect(rows(container).map((shown) => shown.dataset.queueRow)).toEqual(["2", "3", "1"])
})

test("a move made while the chain is full is not taken and says to wait", async () => {
  const { container, agent } = await tray(ALL_FEATURES)
  const row = rows(container)[0]

  for (let made = 0; made <= MOVE_CHAIN_LIMIT; made++) press(row, made % 2 ? "ArrowUp" : "ArrowDown", { altKey: true })
  await nextFrame()

  expect([container.querySelector(NOTICE)?.textContent, container.querySelector(ANNOUNCEMENT)?.textContent]).toEqual([MOVES_WAIT_TEXT, MOVES_WAIT_TEXT])
  expect(agent.requests(QUEUE_PLACE)).toHaveLength(1)
})

const clamped = (body: HTMLElement) => body.querySelector("p")!.className === "line-clamp-2"

test("a mouse drop swallows the click it ends with", async () => {
  const { container } = await tray(ALL_FEATURES)
  const body = rows(container)[0].querySelector<HTMLElement>(".queue-row-body")!

  await mouse("pointerdown", grip(rows(container)[0]))
  await mouse("pointerup", grip(rows(container)[0]))
  await tap(body)

  expect(clamped(body)).toBe(true)
})

test("a pointer put down in the tray after a drop lets its click through", async () => {
  const { container } = await tray(ALL_FEATURES)
  const body = rows(container)[0].querySelector<HTMLElement>(".queue-row-body")!

  await mouse("pointerdown", grip(rows(container)[0]))
  await mouse("pointerup", grip(rows(container)[0]))
  await mouse("pointerdown", body)
  await tap(body)

  expect(clamped(body)).toBe(false)
})

test.each([
  [false, [SEND_LABEL]],
  [true, [NEXT_LABEL, ""]],
] as const)("Send splits into Next and a menu only while a prompt sent now waits: %p", (defers, labels) => {
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  roots.push(root)
  act(() => root.render(<SendButton defers={defers} replace disabled={false} send={() => undefined} />))

  expect([...container.querySelectorAll("button")].map((button) => button.textContent)).toEqual([...labels])
})

test("the owner's queue shows each lane, who queued each prompt, and an entry open in the TUI", async () => {
  const [store] = await opened()
  store.getState().receiveOwnerQueue(SESSION, {
    revision: REVISION + 1,
    delivery: "batch",
    items: [
      { id: 1, messageId: "m1", lane: "steer", controller: { id: "c1", label: PHONE }, summary: "use the cache", editing: false },
      { id: 2, messageId: "m2", lane: "queue", controller: null, summary: "then the docs", editing: false },
      { id: 3, messageId: null, lane: "held", controller: null, summary: "later", editing: true },
    ],
  })

  const { container } = mountTray(store, () => undefined)
  act(() => summaryOf(container)!.click())
  const html = container.innerHTML

  for (const shown of [SECTION_NAMES.guide, SECTION_NAMES.next, SECTION_NAMES.held, PHONE, EDITING_TEXT, TOGETHER_LABEL, 'aria-pressed="true"']) {
    expect(html).toContain(shown)
  }
})
