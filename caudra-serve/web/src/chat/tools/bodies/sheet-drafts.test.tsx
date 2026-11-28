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
import { liveTranscript } from "@/test/transcript"
import { moreCells, SHOWN_COLUMNS, SHOWN_ROWS, writingTo } from "#web/chat/tools/bodies/sheet-drafts"
import { ToolRow } from "#web/chat/tools/row"

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const CALL_ID = "code"
const PATH = "reports/budget.xlsx"
const ANCHOR = "Q1!A1"
const HANDLE = "handle"
const DRAFT = ".tool-sheet-draft"
const WRITING = `const book = await sheet.open("${PATH}")\nawait sheet.write(book, "${ANCHOR}", \`Item,Cost\nRent,1200`
const { card } = JSON.parse(readFileSync(new URL("../../fixtures/structured/card-code.json", import.meta.url), "utf8")) as { card: CardHints }
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

function drafting(body: string): ChatEvent {
  const preview = { preview: null, size: null, body, roster: null, todos: null, patch: null, delegations: [], complete: false }
  return {
    type: "update",
    update: { sessionUpdate: "tool_call", toolCallId: CALL_ID, title: "", status: "pending", _meta: { caudra: { toolName: "code", card, stage: "drafting", preview } } },
  }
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

function cells(draft: Element): (string | null)[][] {
  return [...draft.querySelectorAll("tr")].map((tableRow) => [...tableRow.querySelectorAll("td")].map((cell) => cell.textContent))
}

describe("a snippet's drafted sheet writes", () => {
  test("a write the model is still writing shows its cells under the snippet, busy", async () => {
    const { container } = await row(drafting(WRITING))
    const draft = container.querySelector(DRAFT)!
    expect(draft.getAttribute("aria-busy")).toBe("true")
    expect(draft.querySelector("figcaption")?.textContent).toBe(writingTo({ path: PATH }, ANCHOR))
    expect(cells(draft)).toEqual([["Item", "Cost"], ["Rent", "1200"]])
    expect(container.querySelector("pre")!.compareDocumentPosition(draft) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()
  })

  test("a write waiting for approval stays drafted, no longer busy", async () => {
    const { container } = await row(drafting(`${WRITING}\`)`), moved("pending", { stage: "awaitingApproval" }))
    const draft = container.querySelector(DRAFT)!
    expect(draft.getAttribute("aria-busy")).toBe("false")
    expect(cells(draft)).toEqual([["Item", "Cost"], ["Rent", "1200"]])
  })

  test.each<[string, ChatEvent]>([
    ["starts running", moved("in_progress", {})],
    ["is cancelled", moved("failed", { outcome: "cancelled" })],
  ])("the drafted cells go once the call %s", async (_name, event) => {
    const { container, next } = await row(drafting(WRITING))
    expect(container.querySelector(DRAFT)).not.toBeNull()
    next(event)
    expect(container.querySelector(DRAFT)).toBeNull()
  })

  test("a handle no line of the snippet binds is named by its variable", async () => {
    const { container } = await row(drafting(`await sheet.write(${HANDLE}, "${ANCHOR}", "a")`))
    expect(container.querySelector(`${DRAFT} figcaption`)?.textContent).toBe(writingTo({ variable: HANDLE }, ANCHOR))
  })

  test("a draft shows its first rows and columns and counts the rest, a wider row it hides included", async () => {
    const extra = { rows: 5, columns: 2 }
    const line = (width: number) => Array.from({ length: width }, (_, column) => `c${column}`).join(",")
    const shown = Array.from({ length: SHOWN_ROWS + extra.rows - 1 }, () => line(SHOWN_COLUMNS + 1))
    const grid = [...shown, line(SHOWN_COLUMNS + extra.columns)].join("\\n")
    const { container } = await row(drafting(`await sheet.write("${PATH}", "${ANCHOR}", "${grid}`))
    const draft = container.querySelector(DRAFT)!
    expect(cells(draft).length).toBe(SHOWN_ROWS)
    expect(cells(draft).every((cellsOfRow) => cellsOfRow.length === SHOWN_COLUMNS)).toBe(true)
    expect(draft.querySelector("p")?.textContent).toBe(moreCells(extra.rows, extra.columns))
  })
})
