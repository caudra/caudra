import { afterEach, beforeEach, describe, expect, spyOn, test } from "bun:test"
import { readFileSync } from "node:fs"
import { act, Profiler, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"

import { ParentContext, type ParentSource } from "#web/chat/children/source"
import { NestedOutputBox, OutputBox } from "#web/chat/tools/output-box"
import { ToolRow } from "#web/chat/tools/row"
import { COARSE_POINTER } from "#web/lib/soft-keyboard"
import { BOX_LINES, COARSE_BOX_LINES, LIVE_OUTPUT, NESTED_BOX_LINES, RAW_OUTPUT, RESUME, WINDOWED_FROM_LINES } from "@/chat/output-box"
import { emptySession, reduce } from "@/chat/reducer"
import { COPY_LABELS } from "@/chat/row-actions"
import * as model from "@/chat/tools/model"
import type { NestedCall } from "@/chat/tools/nested"
import { TranscriptContext } from "@/chat/transcript"
import type { ChatEvent, ChatSession } from "@/chat/types"
import { FakeObserver, fakeIntersections, restoreIntersections } from "#web/test/intersection"
import { liveTranscript } from "@/test/transcript"

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const ID = "run"
const KEY = `tool:${ID}`
const BATCH = "batch"
const NESTED_ID = `${BATCH}:0`
const SHELL = JSON.parse(readFileSync(new URL("../fixtures/structured/body-shell.json", import.meta.url), "utf8"))
const SHELL_CARD = { ...SHELL.card, window: true }
const BOX = '[data-testid="output-box"]'
const UPDATES_TEXT = "what the updates carry"
/** More lines than any box shows. */
const MANY = 20
const PRINTED_LINES = 500
const WIDE_LINE = 300
const BURST = 20
const ENDED = "Exit 101 · 8.1s"
const RAN_MS = 12_400
const RAN = "0:12"
const FILTERED = "compiling 3 crates\ntest result: FAILED. 27 passed; 1 failed\nerror: test failed, to rerun pass `--lib`"
const RAW = `${SHELL.output.Shell.stdout}${SHELL.output.Shell.stderr}`.trimEnd()
const TASK_ID = "shell-1"
const REPORTED = "all done"
const QUALIFIER = ".tool-qualifier"
const PAUSED_PILL = '[data-testid="output-box-pill"]'
const SCROLLED_PX = 400

const mounted: Root[] = []
afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

function mount(node: ReactNode): HTMLElement {
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  act(() => root.render(node))
  return container
}

/** The text a box shows, a line to each of its lines. */
const boxLines = (box: Element) => Array.from(box.querySelectorAll(".output-box-line"), (line) => line.textContent).join("\n")
const nextFrame = () => act(() => new Promise<void>((resolve) => requestAnimationFrame(() => resolve())))
const lines = (count: number) => Array.from({ length: count }, (_, index) => `line ${index + 1}\n`).join("")
const structured = (event: object): ChatEvent => ({ type: "structured", notification: { sessionId: "s", runId: 1, event } as never })
const printed = (tail: string, toolCallId = ID, count?: number) => structured({ type: "shellOutput", toolCallId, tail, bytes: tail.length, lines: count })
const update = (fields: object): ChatEvent => ({ type: "update", update: { sessionUpdate: "tool_call_update", toolCallId: ID, ...fields } as never })
const carried = (text: string) => update({ content: [{ type: "content", content: { type: "text", text } }] })
const started: ChatEvent = { type: "update", update: { sessionUpdate: "tool_call", toolCallId: ID, title: "make", status: "in_progress", _meta: { caudra: { toolName: "shell", card: SHELL_CARD } } } }
const prompted: ChatEvent = { type: "prompt-sent", promptId: "p1", text: "Run the tests" }
const settled = update({ status: "completed", _meta: { caudra: { output: SHELL.output } } })

/** A running shell's row, which a test goes on feeding events. `commits` counts what React committed inside it. */
function shownRow(events: ChatEvent[]) {
  let session: ChatSession = reduce(emptySession("s", null), [prompted, started, ...events])
  const transcript = liveTranscript(session)
  const parent = { sessionId: "s", ...transcript.source } as unknown as ParentSource
  const counted = { commits: 0 }
  const container = mount(
    <ParentContext value={parent}>
      <TranscriptContext value={transcript.source}>
        <Profiler id="row" onRender={() => void counted.commits++}>
          <ToolRow id={KEY} />
        </Profiler>
      </TranscriptContext>
    </ParentContext>
  )
  const publish = (...next: ChatEvent[]) => act(() => transcript.set((session = reduce(session, next))))
  const box = () => container.querySelector<HTMLElement>(BOX)
  const height = () => Number(box()!.style.getPropertyValue("--box-lines"))
  const status = () => box()!.querySelector('[data-testid="output-box-status"]')!.textContent
  const shown = () => boxLines(box()!)
  return { container, publish, box, height, status, shown, counted }
}

describe("a running shell's output box", () => {
  test("is the one surface it prints into: its tail, never the text its updates carry beside it", async () => {
    const { container, publish, shown } = shownRow([carried(UPDATES_TEXT), printed(lines(2))])
    await nextFrame()

    expect(container.querySelectorAll(BOX)).toHaveLength(1)
    expect(container.querySelectorAll("pre")).toHaveLength(1)
    expect(shown()).toBe("line 1\nline 2")
    expect(container.textContent).not.toContain(UPDATES_TEXT)

    publish(carried(`${UPDATES_TEXT} and more`), printed(lines(3)))
    await nextFrame()
    expect(container.querySelectorAll(BOX)).toHaveLength(1)
    expect(container.textContent).not.toContain(UPDATES_TEXT)
  })

  test("shows what the updates carry until a tail comes, and says when nothing came", async () => {
    const empty = shownRow([])
    expect(empty.box()!.textContent).toContain("No output yet.")
    act(() => mounted.pop()!.unmount())

    const { shown } = shownRow([carried(UPDATES_TEXT)])
    await nextFrame()
    expect(shown()).toBe(UPDATES_TEXT)
  })

  test("grows a whole line at a time to its cap, and never gets shorter", async () => {
    const { publish, height } = shownRow([printed(lines(1))])
    await nextFrame()
    const heights = [height()]

    for (const count of [3, 2, 7, MANY, 1]) {
      publish(printed(lines(count)))
      await nextFrame()
      heights.push(height())
    }

    expect(heights).toEqual([1, 3, 3, 7, BOX_LINES, BOX_LINES])
  })

  test("caps at fewer lines under a finger", async () => {
    const native = globalThis.matchMedia
    globalThis.matchMedia = ((query: string) => ({ matches: query === COARSE_POINTER, addEventListener: () => undefined, removeEventListener: () => undefined })) as unknown as typeof matchMedia
    try {
      const { height } = shownRow([printed(lines(MANY))])
      await nextFrame()
      expect(height()).toBe(COARSE_BOX_LINES)
    } finally {
      globalThis.matchMedia = native
    }
  })

  test("says in its status line that it runs, and how many lines lie above", async () => {
    const { status, box } = shownRow([printed(lines(MANY))])
    await nextFrame()

    expect(status()).toBe(`Running↑ ${MANY - BOX_LINES} lines above`)
    expect(box()!.querySelector(`[aria-label="${LIVE_OUTPUT}"]`)).not.toBeNull()
  })

  test("counts every line printed before those it shows where the server says how many it printed", async () => {
    const { status, publish } = shownRow([printed(lines(MANY), ID, PRINTED_LINES)])
    await nextFrame()
    expect(status()).toBe(`Running↑ ${PRINTED_LINES - BOX_LINES} earlier lines`)

    publish(settled)
    await nextFrame()
    expect(status()).not.toContain("earlier")
  })

  test("says for how long it has run, where the page saw it start", () => {
    const container = mount(<OutputBox text="" cap={BOX_LINES} status={{ running: true, label: "Running", since: Date.now() - RAN_MS }} />)

    expect(container.querySelector('[data-testid="output-box-status"]')!.textContent).toBe(`Running · ${RAN}`)
  })

  test("draws its row once for a burst of tails and updates, and itself once a frame", async () => {
    const { publish, counted, box, status } = shownRow([printed(lines(1))])
    await nextFrame()
    const headers = spyOn(model, "headerOf")
    try {
      counted.commits = 0
      for (let line = 2; line <= BURST; line++) publish(carried(lines(line)), printed(lines(line), ID, PRINTED_LINES + line))
      await nextFrame()

      expect(headers).toHaveBeenCalledTimes(0)
      expect(counted.commits).toBe(1)
      expect(box()!.textContent).toContain(`line ${BURST}`)
      expect(status()).toContain(`↑ ${PRINTED_LINES + BURST - BOX_LINES} earlier lines`)
    } finally {
      headers.mockRestore()
    }
  })
})

describe("a shell's output box once the command ends", () => {
  beforeEach(fakeIntersections)
  afterEach(restoreIntersections)

  test("is the same box, as tall, showing the filtered result from its end and how it ended", async () => {
    const { container, publish, box, height, status, shown } = shownRow([printed(lines(MANY))])
    await nextFrame()
    const running = box()

    publish(settled)

    expect(box()).toBe(running)
    expect(height()).toBe(BOX_LINES)
    expect(box()!.dataset.running).toBe("false")
    expect(shown()).toBe(FILTERED)
    expect(status()).toContain(ENDED)
    expect(container.querySelectorAll(BOX)).toHaveLength(1)
  })

  test("keeps the height it ran at when it ends before its cap, though the result holds more lines", async () => {
    const { publish, height, shown } = shownRow([printed(lines(1))])
    await nextFrame()

    publish(settled)

    expect(height()).toBe(1)
    expect(shown()).toBe(FILTERED)
  })

  test("leaves the time and the exit to its status line, not the header beside it", async () => {
    const { container, publish } = shownRow([printed(lines(MANY))])
    await nextFrame()
    publish(settled)

    expect(container.querySelector(QUALIFIER)).toBeNull()

    FakeObserver.reportWithin(container, false)
    expect(container.querySelector(QUALIFIER)!.textContent).toContain("Exit 101")
  })

  test("switches between the filtered result and all the command printed in the same box", async () => {
    const { publish, box, height, shown } = shownRow([printed(lines(MANY))])
    await nextFrame()
    publish(settled)
    const toggle = () => box()!.querySelector<HTMLButtonElement>('[data-testid="output-box-raw"]')!

    expect([toggle().textContent, toggle().getAttribute("aria-pressed")]).toEqual([RAW_OUTPUT, "false"])
    act(() => toggle().click())

    expect(shown()).toBe(RAW)
    expect([toggle().textContent, toggle().getAttribute("aria-pressed")]).toEqual([RAW_OUTPUT, "true"])
    expect(height()).toBe(BOX_LINES)

    act(() => toggle().click())
    expect(shown()).toBe(FILTERED)
  })

  test("switching to all the command printed while the reader paused it resumes it on what it switched to", () => {
    const container = mount(<OutputBox text={FILTERED} raw={RAW} cap={BOX_LINES} status={{ running: false, label: ENDED }} />)
    const scroller = container.querySelector<HTMLElement>('[role="group"]')!
    act(() => scroller.focus())
    act(() => void scroller.dispatchEvent(new KeyboardEvent("keydown", { key: "PageUp", bubbles: true })))
    expect(container.querySelector(PAUSED_PILL)).not.toBeNull()

    act(() => container.querySelector<HTMLButtonElement>('[data-testid="output-box-raw"]')!.click())

    expect(container.querySelector(PAUSED_PILL)).toBeNull()
    expect(boxLines(container)).toBe(RAW)
  })

  test("draws only the end of a long result, with room for the rest in whole lines", () => {
    const total = WINDOWED_FROM_LINES * 2
    const container = mount(<OutputBox text={lines(total)} cap={BOX_LINES} status={{ running: false, label: ENDED }} />)
    const drawn = container.querySelectorAll(".output-box-line")
    const room = Array.from(container.querySelectorAll<HTMLElement>(".output-box-room"), (piece) => Number(piece.style.getPropertyValue("--room-lines")))
    const roomLines = room.reduce((sum, lines) => sum + lines, 0)

    expect(drawn.length).toBeLessThan(WINDOWED_FROM_LINES)
    expect(drawn[drawn.length - 1]!.textContent).toBe(`line ${total}`)
    expect(roomLines + drawn.length).toBe(total)
    expect(drawn[0]!.textContent).toBe(`line ${roomLines + 1}`)
  })

  test("wrapping a live command reflows completed output without losing lines", () => {
    const text = lines(WINDOWED_FROM_LINES * 2).trimEnd()
    const container = mount(<>
      <OutputBox text={text} cap={BOX_LINES} status={{ running: true, label: null }} />
      <OutputBox text={text} cap={BOX_LINES} status={{ running: false, label: ENDED }} />
    </>)
    const toggle = container.querySelector<HTMLButtonElement>('.output-box-status button[aria-pressed]')!
    act(() => toggle.click())
    try {
      const wrapped = [...container.querySelectorAll('.output-box-scroll[data-wrap] pre')]
      expect(wrapped.map(node => node.textContent)).toEqual([text, text])
    } finally {
      act(() => toggle.click())
    }
    expect(container.querySelector('.output-box-room')).not.toBeNull()
  })

  test("keeps a long result as wide as its widest line, though that line is not drawn", () => {
    const widest = "x".repeat(WIDE_LINE)
    const container = mount(<OutputBox text={`${widest}\n${lines(WINDOWED_FROM_LINES * 2)}`} cap={BOX_LINES} status={{ running: false, label: ENDED }} />)
    const text = container.querySelector<HTMLElement>(".output-box-text")!

    expect(boxLines(container)).not.toContain(widest)
    expect(Number(text.style.getPropertyValue("--box-columns"))).toBe(WIDE_LINE)
  })

  test("copies all it shows as the command gave it, its last newline too, though it draws only some, and all the command printed once switched to that", async () => {
    const copied: string[] = []
    const clipboard = Object.getOwnPropertyDescriptor(navigator, "clipboard")
    Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText: async (text: string) => void copied.push(text) } })
    try {
      const long = lines(WINDOWED_FROM_LINES * 2)
      const raw = `${RAW}\n`
      const container = mount(<OutputBox text={long} raw={raw} cap={BOX_LINES} status={{ running: false, label: ENDED }} />)
      const copyButton = () => container.querySelector<HTMLButtonElement>('[data-testid="output-box-copy"]')!
      await act(async () => copyButton().click())
      act(() => container.querySelector<HTMLButtonElement>('[data-testid="output-box-raw"]')!.click())
      await act(async () => copyButton().click())

      expect(copied).toEqual([long, raw])
    } finally {
      if (clipboard === undefined) Reflect.deleteProperty(navigator, "clipboard")
      else Object.defineProperty(navigator, "clipboard", clipboard)
    }
  })

  test("goes on to its task's report where its call moved to the background, though it never saw the task print", async () => {
    const { publish, box, height, status, shown } = shownRow([printed(lines(2))])
    await nextFrame()
    const running = box()

    publish(update({ status: "completed" }), { type: "background-task", report: { sessionId: "s", taskId: TASK_ID, toolCallId: ID, state: "completed", exitCode: 0, output: `${REPORTED}\n` } })
    await nextFrame()

    expect(box()).toBe(running)
    expect(height()).toBe(2)
    expect(shown()).toBe(REPORTED)
    expect(status()).toBe(`Exit 0${COPY_LABELS.copy}`)
  })

  test("gives way to the full result only once it is out of view", async () => {
    const { container, publish, box } = shownRow([printed(lines(MANY))])
    await nextFrame()
    publish(settled)

    FakeObserver.reportWithin(container, true)
    expect(box()).not.toBeNull()

    FakeObserver.reportWithin(container, false)
    expect(box()).toBeNull()
    expect(container.querySelector('[data-testid="shell-filtered"]')).not.toBeNull()
  })
})

test("a shell a batch ran grows to the nested cap", async () => {
  const session = reduce(emptySession("s", null), [
    { type: "update", update: { sessionUpdate: "tool_call", toolCallId: BATCH, title: "Batching", status: "in_progress", _meta: { caudra: { toolName: "batch" } } } },
    structured({ type: "batch_progress", id: BATCH, index: 0, entry: { tool: "shell", effect: "mutating", summary: "make", status: "Running" } }),
    printed(lines(MANY), NESTED_ID),
  ])
  const call: NestedCall = { tool: "shell", execution: "running", target: "make", opened: true, ranBy: { key: `tool:${BATCH}`, id: NESTED_ID } }
  const container = mount(
    <TranscriptContext value={liveTranscript(session).source}>
      <NestedOutputBox call={call} output={null} />
    </TranscriptContext>
  )

  expect(container.querySelector<HTMLElement>(BOX)!.style.getPropertyValue("--box-lines")).toBe(String(NESTED_BOX_LINES))
  expect(boxLines(container)).toContain(`line ${MANY}`)
})

test("Resume gives the keyboard back to the box it resumed", () => {
  const container = mount(<OutputBox text={lines(MANY)} cap={BOX_LINES} status={{ running: true, label: "Running" }} />)
  const scroller = container.querySelector<HTMLElement>('[role="group"]')!
  act(() => scroller.focus())
  act(() => void scroller.dispatchEvent(new KeyboardEvent("keydown", { key: "PageUp", bubbles: true })))
  const resume = Array.from(container.querySelectorAll<HTMLButtonElement>(`${PAUSED_PILL} button`)).find((button) => button.textContent === RESUME)!

  act(() => resume.focus())
  act(() => resume.click())

  expect(container.querySelector(PAUSED_PILL)).toBeNull()
  expect(document.activeElement).toBe(scroller)
})

test.each([
  ["a box the reader clicked into", false],
  ["the side view's box, which takes the keys at once", true],
])("%s pauses only on the reader's own scroll back, never on one the page's layout made", (_, fill) => {
  const container = mount(<OutputBox text={lines(MANY)} cap={fill ? null : BOX_LINES} status={{ running: true, label: "Running" }} />)
  const scroller = container.querySelector<HTMLElement>('[role="group"]')!
  Object.defineProperty(scroller, "scrollHeight", { configurable: true, get: () => SCROLLED_PX * 2 })
  const scrolledBack = () =>
    act(() => {
      scroller.scrollTop = 0
      scroller.dispatchEvent(new Event("scroll"))
    })
  act(() => void scroller.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true })))
  act(() => void window.dispatchEvent(new PointerEvent("pointerup")))

  scrolledBack()
  expect(container.querySelector(PAUSED_PILL)).toBeNull()

  act(() => void scroller.dispatchEvent(new TouchEvent("touchmove", { bubbles: true })))
  scrolledBack()
  expect(container.querySelector(PAUSED_PILL)).not.toBeNull()
})
