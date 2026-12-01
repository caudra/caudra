import { afterEach, describe, expect, test } from "bun:test"
import { readFileSync } from "node:fs"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import type { CardHints } from "@/acp/structured"
import { emptySession, reduce } from "@/chat/reducer"
import { SNIPPET_LANGUAGE } from "@/chat/tools/nested"
import { TranscriptContext } from "@/chat/transcript"
import type { ChatEvent } from "@/chat/types"
import { loadParser } from "@/highlight/languages"
import { images } from "#web/media/image-store"
import { shownDrawings } from "#web/test/excalidraw"
import { settled } from "#web/test/paste-chips"
import { liveTranscript } from "@/test/transcript"
import { addingTo } from "#web/chat/tools/bodies/drawing-drafts"
import { ToolRow } from "#web/chat/tools/row"

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const CALL_ID = "code"
const DRAFT = '[data-testid="drawing-draft"]'
const SHOWN = `${DRAFT} img:not([hidden])`
const LOADING = `${DRAFT} img[hidden]`
const ADD = 'await drawing.add("docs/flow.excalidraw", [{ type: "rectangle", id: "start", x: 0, y: 0 }, '
const ELEMENTS_COUNT = /^Adding (\d+) elements? to /
const { card } = JSON.parse(readFileSync(new URL("../../fixtures/structured/card-code.json", import.meta.url), "utf8")) as { card: CardHints }
/** The snippet of a `drawing.add` call as the model streams it, in the pieces it arrives in. */
const stream = JSON.parse(readFileSync(new URL("../../fixtures/drawing-draft-stream.json", import.meta.url), "utf8")) as { path: string; chunks: string[] }
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
  shownDrawings.pictures.length = 0
  images.clear()
})

function preview(body: string) {
  return { preview: null, size: null, body, roster: null, todos: null, patch: null, delegations: [], complete: false }
}

function drafting(body: string): ChatEvent {
  return {
    type: "update",
    update: { sessionUpdate: "tool_call", toolCallId: CALL_ID, title: "", status: "pending", _meta: { caudra: { toolName: "code", card, stage: "drafting", preview: preview(body) } } },
  }
}

function written(more: string): ChatEvent {
  return { type: "update", update: { sessionUpdate: "tool_call_update", toolCallId: CALL_ID, _meta: { caudra: { stage: "drafting", preview: preview(more) } } } }
}

function moved(status: "pending" | "in_progress" | "failed", caudra: object): ChatEvent {
  return { type: "update", update: { sessionUpdate: "tool_call_update", toolCallId: CALL_ID, status, _meta: { caudra } } }
}

async function row(...events: ChatEvent[]) {
  let session = reduce(emptySession("s", null), events)
  const live = liveTranscript(session)
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  act(() =>
    root.render(
      <TranscriptContext value={live.source}>
        <ToolRow id={`tool:${CALL_ID}`} />
      </TranscriptContext>
    )
  )
  await act(() => loadParser(SNIPPET_LANGUAGE))
  const next = (...more: ChatEvent[]) =>
    act(() => {
      session = reduce(session, more)
      live.set(session)
    })
  return { container, next }
}

/** How many elements the draft's caption says the call adds, 0 with no draft. */
function counted(container: Element): number {
  const caption = container.querySelector(`${DRAFT} figcaption`)?.textContent ?? ""
  return Number(ELEMENTS_COUNT.exec(caption)?.[1] ?? 0)
}

function source(container: Element, selector: string): string | null {
  return container.querySelector(selector)?.getAttribute("src") ?? null
}

describe("a snippet's drafted drawing elements", () => {
  test("stream in as each one is finished, drawn again only then, the last picture kept until the next loads", async () => {
    const [first, ...rest] = stream.chunks
    const { container, next } = await row(drafting(first))
    const counts: number[] = []
    for (const chunk of rest) {
      next(written(chunk))
      const count = counted(container)
      if (count === (counts.at(-1) ?? 0)) {
        expect(container.querySelector(LOADING), "a piece that finishes no element draws nothing new").toBeNull()
        continue
      }
      counts.push(count)
      const before = source(container, SHOWN)
      await settled(() => container.querySelector(LOADING) !== null)
      expect(source(container, SHOWN), "the last picture shows until the next loads").toBe(before)
      const loaded = source(container, LOADING)
      act(() => void container.querySelector(LOADING)!.dispatchEvent(new Event("load")))
      expect(source(container, SHOWN)).toBe(loaded)
      expect(container.querySelector(LOADING)).toBeNull()
    }
    expect(counts).toEqual([1, 2, 3])
    expect(shownDrawings.pictures, "one picture for each element finished").toHaveLength(counts.length)
    expect(shownDrawings.pictures.at(-1)!.data.elements.map(({ id }) => id).slice(0, 2)).toEqual(["start", "check"])
    expect(container.querySelector(`${DRAFT} figcaption`)?.textContent).toBe(addingTo(stream.path, 3))
    expect(container.querySelector(DRAFT)!.getAttribute("aria-busy")).toBe("true")
  })

  test("a list that stops holding only literals withdraws the draft", async () => {
    const { container, next } = await row(drafting(`${ADD}{ type: "ellipse", x: 1 }, `))
    expect(counted(container)).toBe(2)
    next(written("...more"))
    expect(container.querySelector(DRAFT)).toBeNull()
  })

  test.each<[string, ChatEvent]>([
    ["starts running", moved("in_progress", {})],
    ["is cancelled", moved("failed", { outcome: "cancelled" })],
  ])("the draft goes once the call %s", async (_name, event) => {
    const { container, next } = await row(drafting(`${ADD}{`))
    expect(counted(container)).toBe(1)
    next(event)
    expect(container.querySelector(DRAFT)).toBeNull()
  })

  test("a call the model writes anew drafts only what it writes the second time", async () => {
    const { container, next } = await row(drafting(`${ADD}{ type: "ellipse", x: 1 }, {`))
    expect(counted(container)).toBe(2)
    next(moved("failed", { outcome: "cancelled" }), drafting(`${ADD}{`))
    expect(counted(container)).toBe(1)
  })
})
