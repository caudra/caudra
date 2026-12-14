import { describe, expect, test } from "bun:test"
import { readdirSync, readFileSync } from "node:fs"
import { act } from "react"
import { createRoot } from "react-dom/client"
import { renderToStaticMarkup } from "react-dom/server"

import { toolOutputSchema, structuredEventNotificationSchema, type StructuredTool } from "@/acp/structured"
import { OutputBody } from "#web/chat/tools/bodies/output"
import { emptySession, itemsOf, reduce } from "@/chat/reducer"
import { rowDeriver, type GroupRow } from "@/chat/timeline"
import { DETAILS_TITLE } from "@/chat/row-actions"
import { DETAIL_LABELS, PROVENANCE_LABELS, RESULT_TOKENS, STATE_LABELS, type Tier } from "@/chat/tools/model"
import { REVIEW_APPROVAL, ToolView } from "#web/chat/tools/row"
import { workSummary } from "@/chat/tools/summary"
import type { ChatEvent, ChatSession, Execution, Provenance, ToolCallState, ToolItem } from "@/chat/types"
import { runAt } from "@/test/transcript"

const fixtures = new URL("./fixtures/structured/", import.meta.url)
const card = {
  collapsed: true,
  compact: false,
  write: false,
  row: true,
  live: null,
  label: "Reading"
} as const
const call = (id: string, extra = {}): ChatEvent => ({
  type: "update",
  update: {
    sessionUpdate: "tool_call",
    toolCallId: id,
    title: id,
    status: "in_progress",
    _meta: { caudra: { toolName: "file_read", card, ...extra } }
  }
})

const toolsOf = (session: ChatSession, row: GroupRow) => row.ids.map((id) => session.entities[id] as ToolItem)

describe("structured cards", () => {
  for (const name of readdirSync(fixtures).filter((name) => /^[A-Z].*\.json$/.test(name))) {
    test(`renders the Rust ${name} fixture through its own card`, () => {
      const output = toolOutputSchema.parse(
        JSON.parse(readFileSync(new URL(name, fixtures), "utf8")).output
      )
      const kind = name.slice(0, -5)
      const html = renderToStaticMarkup(<OutputBody output={output} scope="fixture" />)
      expect(html).toContain(`data-card-kind="${kind}"`)
      expect(html).not.toContain("[object Object]")
      expect(html).not.toContain("No output yet")
    })
  }
  test("a drawing.slides answer parses and renders through the drawing card", () => {
    const fixture = toolOutputSchema.parse(JSON.parse(readFileSync(new URL("Drawing.json", fixtures), "utf8")).output)
    if (!("Drawing" in fixture)) throw new Error("Drawing.json holds no drawing output")
    const { path, media } = fixture.Drawing
    const slides = toolOutputSchema.parse({ Drawing: { action: "slides", path, media, text: "Read the slides of flow.excalidraw: 2 slides, 1 issue." } })
    expect(renderToStaticMarkup(<OutputBody output={slides} scope="fixture" />)).toContain('data-card-kind="Drawing"')
  })
  test.each([
    [".", false],
    ["packages/web", true],
  ])("a shell body leaves its duration to the header and names workdir %p only when it is not the session's", (workdir, named) => {
    const fixture = toolOutputSchema.parse(JSON.parse(readFileSync(new URL("Shell.json", fixtures), "utf8")).output)
    if (!("Shell" in fixture)) throw new Error("Shell.json holds no shell output")
    const html = renderToStaticMarkup(<OutputBody output={{ Shell: { ...fixture.Shell, relative_workdir: workdir, duration_ms: 1_800 } }} scope="shell" />)

    expect(html).not.toContain("1.8s")
    expect(html.includes(`>${workdir}<`)).toBe(named)
  })
  test("retains live tail, hints and structured output across partial updates", () => {
    const events = structuredEventNotificationSchema
      .array()
      .parse(JSON.parse(readFileSync(new URL("events.json", fixtures), "utf8")))
    let session = reduce(emptySession("session-1", null), [
      call("structured-call"),
      ...events.slice(0, 3).map((notification): ChatEvent => ({ type: "structured", notification }))
    ])
    session = reduce(session, [
      {
        type: "update",
        update: {
          sessionUpdate: "tool_call_update",
          toolCallId: "structured-call",
          status: "completed",
          _meta: { caudra: { output: { Plain: { text: "done" } } } }
        }
      }
    ])
    const item = itemsOf(session)[0] as ToolItem
    expect(item.call.tail).toBe("hello\n")
    expect(item.call.structured?.card).toEqual(card)
    expect(item.call.structured?.annotation).toBe("about 2s")
    expect(item.call.structured?.output).toEqual({ Plain: { text: "done" } })
    expect(item.decisions?.[0]).toMatchObject({
      state: "settled",
      summary: "Read-only command"
    })
  })
  test("a late running update cannot revive a finished call", () => {
    const session = reduce(emptySession("s", null), [
      call("a"),
      {
        type: "update",
        update: { sessionUpdate: "tool_call_update", toolCallId: "a", status: "completed" }
      },
      call("a")
    ])
    expect((itemsOf(session)[0] as ToolItem).call.execution).toBe("succeeded")
  })
  test("an early result keeps its output and acquires the announcement's hints", () => {
    const session = reduce(emptySession("s", null), [
      {
        type: "update",
        update: {
          sessionUpdate: "tool_call_update",
          toolCallId: "a",
          status: "completed",
          _meta: { caudra: { output: { Plain: { text: "early" } } } }
        }
      },
      call("a")
    ])
    expect((itemsOf(session)[0] as ToolItem).call).toMatchObject({
      execution: "succeeded",
      structured: { card, output: { Plain: { text: "early" } } }
    })
  })
  test("out-of-order batch entries retain their indexes and settled state", () => {
    const progress = (index: number, status: "Running" | "Success"): ChatEvent => ({
      type: "structured",
      notification: {
        sessionId: "s",
        runId: 1,
        event: {
          type: "batch_progress",
          id: "a",
          index,
          entry: { tool: `call-${index}`, effect: "read_only", summary: "", status }
        }
      }
    })
    const session = reduce(emptySession("s", null), [
      call("a"),
      progress(2, "Success"),
      progress(0, "Running"),
      progress(2, "Running")
    ])
    const output = (itemsOf(session)[0] as ToolItem).call.structured?.output
    expect(output && "Batch" in output && output.Batch.entries[0].tool).toBe("call-0")
    expect(output && "Batch" in output && output.Batch.entries[2].status).toBe("Success")
  })
  test("background completion keeps the command and updates the existing task", () => {
    const session = reduce(emptySession("s", null), [
      {
        type: "background-task",
        report: { sessionId: "s", taskId: "job", command: "build", toolCallId: "shell" }
      },
      {
        type: "background-task",
        report: { sessionId: "s", taskId: "job", state: "completed", output: "done", exitCode: 0 }
      }
    ])
    expect(itemsOf(session)).toHaveLength(1)
    expect(itemsOf(session)[0]).toMatchObject({
      type: "task",
      task: { command: "build", state: "completed", exitCode: 0 }
    })
  })
  test("groups keep identity when a different message streams and writes stay separate", () => {
    const rows = rowDeriver()
    const session = reduce(emptySession("s", null), [
      call("read-1"),
      call("read-2"),
      call("write", { card: { ...card, write: true } })
    ])
    const before = rows(session)
    const next = reduce(session, [
      {
        type: "update",
        update: {
          sessionUpdate: "agent_message_chunk",
          messageId: "reply",
          content: { type: "text", text: "Done" }
        }
      }
    ])
    const after = rows(next)
    expect(before).toHaveLength(2)
    expect(before[0]).toMatchObject({ kind: "work-group", ids: ["tool:read-1", "tool:read-2"] })
    expect(workSummary(toolsOf(session, before[0] as GroupRow)).text).toBe("Read 2 files · 2 running")
    expect(before[1]).toMatchObject({ kind: "tool", size: "tool:open" })
    expect(after[0]).toBe(before[0])
    expect(after[1]).toBe(before[1])
  })
  test("a grouped live call settles without changing its row or parent", () => {
    const rows = rowDeriver()
    const session = reduce(emptySession("s", null), [call("a"), call("b")])
    const before = rows(session)
    const next = reduce(session, [
      {
        type: "update",
        update: { sessionUpdate: "tool_call_update", toolCallId: "a", status: "failed" }
      }
    ])
    const after = rows(next)
    expect(after).toBe(before)
    expect(workSummary(toolsOf(next, after[0] as GroupRow))).toMatchObject({ failed: 1, open: 1 })
  })
  test("compaction finishes in place, and the usage of each request adds up once in the session", () => {
    const notification = (event: unknown) =>
      structuredEventNotificationSchema.parse({ sessionId: "s", runId: 42, event })
    const usage = structuredEventNotificationSchema.parse(JSON.parse(readFileSync(new URL("live/turn-usage.json", fixtures), "utf8")))
    const session = reduce(
      emptySession("s", null),
      [
        notification({ type: "compacting" }),
        notification({ type: "compaction_done" }),
        usage,
        usage
      ].map((notification) => ({ type: "structured", notification }))
    )
    expect(itemsOf(session)).toHaveLength(2)
    expect(itemsOf(session)[0]).toMatchObject({ type: "compaction", complete: true })
    expect(itemsOf(session)[1]).toMatchObject({ type: "usage", event: { usage: { reasoning_output_tokens: 12 } } })
    expect(session.totals).toMatchObject({ inputTokens: 200, outputTokens: 40, costUsd: 0.02 })
  })
})

describe("a call's header in each state, from the Rust card fixtures", () => {
  const hintsOf = (family: string) => JSON.parse(readFileSync(new URL(`card-${family}.json`, fixtures), "utf8")) as StructuredTool
  const BASE: ToolCallState = { title: "src/main.rs", toolName: null, kind: null, ...runAt("completed"), content: [], rawInput: null, rawOutput: null, subagentId: null }
  const render = (family: string, execution: Execution, provenance: Provenance = "ordinary") =>
    renderToStaticMarkup(<ToolView item={{ type: "tool", key: `tool:${family}:${execution}:${provenance}`, id: family, early: null, call: { ...BASE, toolName: family, execution, provenance, structured: hintsOf(family) } }} />)

  test.each<[string, Execution, Tier]>([
    ["file_read", "running", "row"],
    ["file_read", "succeeded", "row"],
    ["file_read", "failed", "card"],
    ["shell", "running", "window"],
    ["shell", "cancelling", "window"],
    ["shell", "succeeded", "row"],
    ["shell", "cancelled", "row"],
    ["shell", "unknown", "row"],
    ["file_write", "awaitingApproval", "card"],
    ["file_write", "succeeded", "card"],
    ["task", "queued", "window"],
    ["code", "drafting", "window"],
  ])("%s %s takes the %s tier and names its state", (family, execution, tier) => {
    const markup = render(family, execution)

    expect(markup).toContain(`data-tier="${tier}"`)
    expect(markup).toContain(`data-status="${execution}"`)
    expect(markup).toContain(`aria-label="${STATE_LABELS[execution]}"`)
  })

  test.each<[Provenance, string | null, string]>([
    ["early", "early", STATE_LABELS.succeeded],
    ["adopted", null, STATE_LABELS.succeeded],
    ["abandoned", null, PROVENANCE_LABELS.abandoned],
  ])("a call that is %s carries the chip %p and names its state %s", (provenance, chip, state) => {
    const markup = render("shell", "succeeded", provenance)

    expect(markup.match(/data-chip="(\w+)"/)?.[1] ?? null).toBe(chip)
    expect(markup).toContain(`aria-label="${state}"`)
  })

  test("a call waiting for approval marks its header as holding Review, whose state still names the wait", () => {
    const markup = render("shell", "awaitingApproval")

    expect(markup).toContain(`>${REVIEW_APPROVAL}</button>`)
    expect(markup).toContain('data-has-action="true"')
    expect(markup).toContain(`aria-label="${STATE_LABELS.awaitingApproval}"`)
    expect(render("shell", "succeeded")).not.toContain("data-has-action")
  })

  /** The JSON viewer, or what stands in for it until it loads. */
  const JSON_TREE = /Loading JSON…|json-leaf/
  test.each<[string, Execution, unknown, boolean]>([
    ["a result being written draws as JSON", "drafting", null, false],
    ["a returned result draws as a tree", "succeeded", { answer: "42" }, true],
  ])("%s on a card", (_, execution, rawInput, tree) => {
    const structured: StructuredTool = { ...hintsOf("structured_output"), preview: { preview: null, size: null, body: '{\n  "answer": "4', roster: null, todos: null, patch: null, delegations: [], complete: false } }
    const markup = renderToStaticMarkup(<ToolView item={{ type: "tool", key: `tool:returned:${execution}`, id: "returned", early: null, call: { ...BASE, toolName: "structured_output", execution, rawInput, structured } }} />)

    expect(markup).toContain(`data-tier="card"`)
    expect(markup.includes(`data-language="json"`)).toBe(!tree)
    expect(JSON_TREE.test(markup)).toBe(tree)
  })

  test("a running call draws a spinner and a settled one its glyph, in the same slot", () => {
    expect(render("shell", "running")).toContain('class="tool-spinner"')
    expect(render("shell", "succeeded")).not.toContain('class="tool-spinner"')
  })

  test("a result's token estimate leaves the line for the row's details, outside the toggle, which say what it counts", async () => {
    const container = document.createElement("div")
    document.body.append(container)
    const root = createRoot(container)
    act(() => root.render(<ToolView item={{ type: "tool", key: "tool:estimate", id: "estimate", early: null, call: { ...BASE, toolName: "file_read", structured: { ...hintsOf("file_read"), annotation: "209 lines · ~2.1k tokens", resultTokens: 2_134 } } }} />))
    const trigger = container.querySelector<HTMLElement>('[data-testid="row-details"]')!

    await act(async () => trigger.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true })))
    const details = document.querySelector('[data-testid="row-details-panel"]')
    const shown = {
      line: container.querySelector(".tool-header")?.textContent,
      insideToggle: trigger.closest(".tool-toggle") !== null,
      expanded: trigger.getAttribute("aria-expanded"),
      title: details?.querySelector('[data-slot="dropdown-menu-label"]')?.textContent,
      facts: [...(details?.querySelectorAll("dt, dd") ?? [])].map((cell) => cell.textContent),
      notes: [...(details?.querySelectorAll('p') ?? [])].map((note) => note.textContent),
    }
    act(() => root.unmount())
    container.remove()

    expect(shown.line).not.toContain("tokens")
    expect(shown).toMatchObject({
      insideToggle: false,
      expanded: "true",
      title: DETAILS_TITLE,
      facts: [DETAIL_LABELS.result, "~2,134 tokens", DETAIL_LABELS.tool, "file_read", DETAIL_LABELS.call, "estimate"],
      notes: [RESULT_TOKENS],
    })
  })
})
