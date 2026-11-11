import { describe, expect, test } from "bun:test"
import { readdirSync, readFileSync } from "node:fs"
import { renderToStaticMarkup } from "react-dom/server"

import { toolOutputSchema, structuredEventNotificationSchema } from "@/acp/structured"
import { StructuredOutput } from "@/chat/cards"
import { emptySession, itemsOf, reduce } from "@/chat/reducer"
import { groupFacts, rowDeriver, type GroupRow } from "@/chat/timeline"
import type { ChatEvent, ChatSession, ToolItem } from "@/chat/types"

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
      const html = renderToStaticMarkup(<StructuredOutput output={output} />)
      expect(html).toContain(`data-card-kind="${kind}"`)
      expect(html).not.toContain("[object Object]")
      expect(html).not.toContain("No output yet")
    })
  }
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
    expect(item.call.decisions?.[0]).toMatchObject({
      type: "decision",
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
    expect(groupFacts(toolsOf(session, before[0] as GroupRow)).summary).toBe("Read 2 files")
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
    expect(groupFacts(toolsOf(next, after[0] as GroupRow))).toMatchObject({ failed: true, active: true, count: 2 })
  })
  test("compaction finishes in place and usage is replaced, not counted twice", () => {
    const notification = (event: unknown) =>
      structuredEventNotificationSchema.parse({ sessionId: "s", runId: 42, event })
    const usage = {
      type: "turnUsage",
      usage: {
        input_tokens: 100,
        output_tokens: 20,
        cache_creation_input_tokens: 0,
        cache_read_input_tokens: 0
      },
      costUsd: 0.01,
      model: "test",
      provider: "test"
    }
    const session = reduce(
      emptySession("s", null),
      [
        notification({ type: "compacting" }),
        notification({ type: "compaction_done" }),
        notification(usage),
        notification(usage)
      ].map((notification) => ({ type: "structured", notification }))
    )
    expect(itemsOf(session)).toHaveLength(2)
    expect(itemsOf(session)[0]).toMatchObject({ type: "compaction", complete: true })
    expect(itemsOf(session)[1]).toMatchObject({ type: "usage", event: usage })
  })
})
