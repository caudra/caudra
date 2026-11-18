import { describe, expect, test } from "bun:test"
import { readFileSync } from "node:fs"
import type { ReactNode } from "react"
import { renderToStaticMarkup } from "react-dom/server"

import type { StructuredTool } from "@/acp/structured"
import { ChildFrame } from "#web/chat/children/delegation-card"
import { CodeBlock } from "#web/chat/code-block"
import { emptySession, reduce } from "@/chat/reducer"
import { deriveRows } from "@/chat/timeline"
import { TimelineItem } from "#web/chat/timeline-row"
import { Details } from "#web/chat/tools/bodies/kit"
import type { Tier } from "@/chat/tools/model"
import { Nest } from "#web/chat/tools/nesting"
import { ToolView } from "#web/chat/tools/row"
import { fixedTranscript, TranscriptContext } from "@/chat/transcript"
import type { ChatEvent, Execution, ToolCallState } from "@/chat/types"
import { runAt } from "@/test/transcript"

const FIXTURES = new URL("../fixtures/structured/", import.meta.url)
const TOOL = '[data-testid="tool-card"]'
const READ_CARD = { collapsed: true, compact: false, write: false, row: true, live: null, label: "Reading", family: "file_read" } as const
const BASE: ToolCallState = { title: "src/main.rs", toolName: null, kind: null, ...runAt("completed"), content: [], rawInput: null, rawOutput: null, subagentId: null }

const fixture = (name: string) => JSON.parse(readFileSync(new URL(`${name}.json`, FIXTURES), "utf8")) as StructuredTool

function shown(node: ReactNode): HTMLElement {
  const host = document.createElement("div")
  host.innerHTML = renderToStaticMarkup(node)
  return host
}

function view(family: string, execution: Execution, structured: StructuredTool = fixture(`card-${family}`), revised?: true) {
  return <ToolView item={{ type: "tool", key: `tool:${family}:${execution}`, id: family, early: null, call: { ...BASE, toolName: family, execution, structured, revised } }} />
}

const failedRead = (id: string): ChatEvent => ({ type: "update", update: { sessionUpdate: "tool_call", toolCallId: id, title: id, status: "failed", _meta: { caudra: { toolName: "file_read", card: READ_CARD } } } })

/** The calls of a turn that made `ids` in a row, as the timeline draws them. */
function turnOf(ids: readonly string[]): HTMLElement {
  const session = reduce(emptySession("s", null), [{ type: "prompt-sent", promptId: "p", text: "Read" }, ...ids.map(failedRead)])
  return shown(<TranscriptContext value={fixedTranscript(session)}>{deriveRows(null, session).rows.map((row) => <TimelineItem key={row.key} row={row} />)}</TranscriptContext>)
}

describe("a row under another row", () => {
  test.each<[string, Execution, Tier]>([
    ["file_write", "succeeded", "card"],
    ["file_read", "failed", "card"],
    ["shell", "running", "window"],
  ])("%s %s: a %s on the timeline, an open row under another row", (family, execution, tier) => {
    const top = shown(view(family, execution)).querySelector<HTMLElement>(TOOL)!
    const under = shown(<Nest>{view(family, execution)}</Nest>).querySelector<HTMLElement>(TOOL)!

    expect([top.dataset.frame, top.dataset.nested]).toEqual([tier, undefined])
    expect([under.dataset.tier, under.dataset.frame, under.dataset.nested, under.dataset.open]).toEqual([tier, "row", "true", "true"])
  })

  test("a running window under another row still follows what it prints", () => {
    const under = shown(<Nest>{view("shell", "running")}</Nest>)

    expect(under.querySelector('[data-testid="tool-window"]')!.hasAttribute("data-live")).toBe(true)
  })

  test("a call alone in its run sits on the timeline, and one of several sits under the run's sentence", () => {
    const alone = turnOf(["a"]).querySelector<HTMLElement>(TOOL)!
    const together = [...turnOf(["a", "b"]).querySelectorAll<HTMLElement>(TOOL)]

    expect([alone.dataset.frame, alone.dataset.nested]).toEqual(["card", undefined])
    expect(together.map((call) => [call.dataset.frame, call.dataset.nested])).toEqual([["row", "true"], ["row", "true"]])
  })

  test("a code block draws its frame on the timeline and none inside a call", () => {
    const top = shown(<CodeBlock text="ls" language="shellscript" />).querySelector<HTMLElement>('[data-testid="code-block"]')!
    const batch = shown(view("batch", "succeeded", fixture("body-batch"), true))
    const inBatch = batch.querySelector<HTMLElement>('[data-testid="nested-call"][data-status="failed"] [data-testid="code-block"]')!

    expect(top.dataset.framedByParent).toBeUndefined()
    expect(inBatch.dataset.framedByParent).toBe("true")
    expect(batch.querySelector<HTMLElement>(TOOL)!.dataset.frame).toBe("card")
  })

  test("each level holds the next one deeper: a call's body, a child's card and what a disclosure opens to", () => {
    const deepest = shown(
      <ChildFrame head={null} tone={null} data-testid="outer">
        <Details title="Calls" open>
          <ChildFrame head={null} tone={null} data-testid="inner">
            {view("file_write", "succeeded")}
          </ChildFrame>
        </Details>
      </ChildFrame>
    )

    expect(deepest.querySelector<HTMLElement>('[data-testid="outer"]')!.dataset.nested).toBeUndefined()
    expect(deepest.querySelector<HTMLElement>('[data-testid="inner"]')!.dataset.nested).toBe("true")
    expect(deepest.querySelector<HTMLElement>(TOOL)!.dataset.frame).toBe("row")
  })
})
